//! Drive the built example through the whole flow, one process per command.
//!
//! Each command runs in its own job, whose accounting must show exactly one
//! process ever: so importing, for example, started nothing. The program in
//! the generated ZIP includes the inert `indie_cli` example and a marker
//! fixture compiled only for this test. Only this test vouches for them, and
//! they are started through the same function that refuses in the tool.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::os::windows::fs::{symlink_file, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use windows_sys::Win32::Foundation::{ERROR_SHARING_VIOLATION, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{TerminateProcess, CREATE_SUSPENDED, DETACHED_PROCESS};

use super::flow::{State, Trusted};
use super::windows_files::{regular_identity, sha256_hex, AnchoredDir, FileIdentity};
use super::windows_process::{
    evidence, process_creation_time, process_image_path, spawn_line_reader, wait_handle, Job,
};
use super::{generated_zip, limit_archives, position, refused_archives, with_byte};

const TIMEOUT: Duration = Duration::from_secs(30);
const INTERRUPT: &str = "GMM_FIRST_USE_TEST_INTERRUPT_BEFORE_PUBLISH";
const INTERRUPTED: i32 = 77;

const PROGRAM: &str = "bin/indie_cli.exe";
const MARKER_PROGRAM: &str = "bin/marker_fixture.exe";
const LEVEL: &[u8] = b"generated level\n";
const NOTE: &[u8] = b"generated note\n";
const FIRST_SAVE: &[u8] = b"generated save, first\0";
const SECOND_SAVE: &[u8] = b"generated save, second version\xFF";

/// The launched fixture gets an inheritable file. Tests in this process must
/// not start other children meanwhile, or those would receive it as well.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

#[link(name = "ntdll")]
extern "system" {
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// `cargo test --workspace` builds examples; `cargo build --workspace` does not.
fn built(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/debug/examples")
        .join(name)
}

/// The one spelling the tool accepts.
fn exact(path: &Path) -> PathBuf {
    let canonical = fs::canonicalize(path).expect("canonical path");
    let text = canonical.to_str().expect("Unicode path");
    PathBuf::from(text.strip_prefix(r"\\?\").expect("verbatim path"))
}

/// One owned command. If it does not finish, its own handle ends it after an
/// identity recheck; otherwise closing its private job does.
struct Owned {
    child: Child,
    identity: Option<(u64, PathBuf)>,
}

impl Owned {
    fn current_identity(&self) -> Option<(u64, PathBuf)> {
        let handle = self.child.as_raw_handle();
        process_creation_time(handle)
            .ok()
            .zip(process_image_path(handle).ok())
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        if self.identity.is_none() || self.current_identity() != self.identity {
            evidence(&format!(
                "cleanup-uncertain pid={}; not terminated by handle",
                self.child.id()
            ));
            return;
        }
        // SAFETY: our own handle, with its identity just rechecked.
        let ok = unsafe { TerminateProcess(self.child.as_raw_handle(), 1) };
        evidence(&format!("cleanup pid={} ok={ok}", self.child.id()));
    }
}

struct Output {
    code: i32,
    stdout: Vec<String>,
    stderr: Vec<String>,
}

fn collect(lines: &Receiver<String>) -> Vec<String> {
    let mut all = Vec::new();
    loop {
        match lines.recv_timeout(TIMEOUT) {
            Ok(line) => all.push(line),
            Err(RecvTimeoutError::Disconnected) => return all,
            Err(RecvTimeoutError::Timeout) => panic!("output did not end: {all:?}"),
        }
    }
}

fn run(args: &[&OsStr], interrupt: bool) -> Output {
    run_built(&built("indie_first_use.exe"), args, interrupt)
}

fn run_built(exe: &Path, args: &[&OsStr], interrupt: bool) -> Output {
    let job = Job::create_owned();
    let mut command = Command::new(exe);
    command
        .args(args)
        .env_remove(INTERRUPT)
        // Without a console, so no console host joins the job.
        .creation_flags(CREATE_SUSPENDED | DETACHED_PROCESS)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if interrupt {
        command.env(INTERRUPT, "1");
    }
    let child = command.spawn().expect("run the built example");
    let mut owned = Owned {
        child,
        identity: None,
    };
    owned.identity = owned.current_identity();
    let handle = owned.child.as_raw_handle();
    job.assign_and_verify(handle);
    let (created, image) = owned.identity.clone().expect("child identity");
    assert_eq!(image, fs::canonicalize(exe).expect("example path"));
    // SAFETY: our own handle to the child we created suspended.
    assert_eq!(unsafe { NtResumeProcess(handle) }, 0, "resume");
    let stdout = spawn_line_reader(owned.child.stdout.take().expect("stdout"));
    let stderr = spawn_line_reader(owned.child.stderr.take().expect("stderr"));
    let output = Output {
        stdout: collect(&stdout),
        stderr: collect(&stderr),
        code: {
            assert_eq!(wait_handle(handle, TIMEOUT), WAIT_OBJECT_0, "exit");
            let status = owned.child.try_wait().expect("status").expect("exited");
            status.code().expect("exit code")
        },
    };
    assert_eq!(job.total_processes(), 1, "a command must not start another");
    evidence(&format!(
        "command {:?} pid={} handle=0x{:x} created={created} image={image:?} exit={} stderr={:?} processes=1",
        args[0],
        owned.child.id(),
        handle as usize,
        output.code,
        output.stderr
    ));
    output
}

fn words<'a>(command: &'a str, paths: &[&'a Path], rest: &'a [&'a str]) -> Vec<&'a OsStr> {
    std::iter::once(OsStr::new(command))
        .chain(paths.iter().map(|path| path.as_os_str()))
        .chain(rest.iter().map(OsStr::new))
        .collect()
}

fn accepted(command: &str, paths: &[&Path], rest: &[&str]) -> Vec<String> {
    let output = run(&words(command, paths, rest), false);
    assert_eq!(output.code, 0, "{command}: {:?}", output.stderr);
    output.stdout
}

/// A refusal says why, and reports no success.
fn refused(command: &str, paths: &[&Path], rest: &[&str]) -> String {
    let output = run(&words(command, paths, rest), false);
    assert_eq!(output.code, 1, "{command} {paths:?}: {:?}", output.stderr);
    assert_eq!(output.stdout, Vec::<String>::new());
    output.stderr.join("\n")
}

type Snapshot = BTreeMap<PathBuf, Option<(FileIdentity, SystemTime, Vec<u8>)>>;

/// Names, identities, write times and bytes below `path`; directories by name.
fn snapshot(path: &Path) -> Snapshot {
    let mut all = Snapshot::new();
    let mut pending = vec![path.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("list") {
            let path = entry.expect("entry").path();
            let metadata = fs::symlink_metadata(&path).expect("metadata");
            if metadata.is_dir() {
                pending.push(path.clone());
                all.insert(path, None);
            } else {
                let file = fs::File::open(&path).expect("open");
                let identity = regular_identity(&file).expect("identity");
                let modified = metadata.modified().expect("write time");
                let bytes = fs::read(&path).expect("read");
                all.insert(path, Some((identity, modified, bytes)));
            }
        }
    }
    all
}

fn names(path: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(path)
        .expect("list")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("name")
        })
        .collect();
    names.sort();
    names
}

fn count(path: &Path, prefix: &str) -> usize {
    names(path).iter().filter(|n| n.starts_with(prefix)).count()
}

fn icacls(args: &[&OsStr]) -> String {
    let output = Command::new("icacls.exe").args(args).output();
    let output = output.expect("run icacls");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn game_zip(program: &[u8]) -> Vec<u8> {
    generated_zip(&[
        ("Generated Game/bin/indie_cli.exe", program),
        ("Generated Game/data/level.txt", LEVEL),
        ("Generated Game/read-me.txt", NOTE),
    ])
}

/// Build the std-only test harness in an owned scratch directory using the
/// runner's existing Rust toolchain. There is no marker mode in either example.
fn build_marker_fixture(scratch: &AnchoredDir, data: &AnchoredDir) -> Vec<u8> {
    let build = super::private::create(scratch, "fixture-build").expect("private build directory");
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/indie_first_use/marker_fixture.rs");
    let exe = exact(&build.path).join("marker_fixture.exe");
    let output = Command::new("rustc")
        .arg("--test")
        .arg("--edition=2021")
        .args(["-D", "warnings"])
        .arg(source)
        .arg("-o")
        .arg(&exe)
        .env("GMM_TEST_ZIP_MARKER_DIRECTORY", &data.path)
        .env(
            "GMM_TEST_ZIP_MARKER_VOLUME",
            data.identity.volume_serial.to_string(),
        )
        .env(
            "GMM_TEST_ZIP_MARKER_INDEX",
            data.identity.file_index.to_string(),
        )
        .output()
        .expect("compile test-only marker fixture");
    assert!(output.status.success(), "{output:?}");
    build
        .read_regular("marker_fixture.exe")
        .expect("fresh fixture")
        .1
}

#[test]
fn a_generated_zip_is_imported_then_launched_then_its_save_is_backed_up() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let tmp = TempDir::new().expect("owned directory");
    let root = exact(tmp.path());
    let (inputs, state) = (root.join("inputs"), root.join("state"));
    let (zip, save) = (inputs.join("generated.zip"), inputs.join("slot 1.dat"));
    let program = fs::read(built("indie_cli.exe")).expect("fixture built by `cargo test`");
    let scratch = AnchoredDir::open(&root).expect("owned scratch root");
    let data = super::private::create(&scratch, "fixture-data").expect("private data directory");
    let marker_program = build_marker_fixture(&scratch, &data);
    for mode in [
        "--synthetic-fixture-write-first",
        "--synthetic-fixture-write-second",
    ] {
        let output = run_built(
            &built("indie_cli.exe"),
            &[OsStr::new(mode), data.path.as_os_str()],
            false,
        );
        assert_eq!(
            output.code, 1,
            "example must refuse the old marker argument"
        );
        assert!(output.stdout.is_empty());
        assert!(output.stderr.join("\n").contains("no operation performed"));
        assert!(names(&data.path).is_empty());
    }
    fs::create_dir(&inputs).expect("inputs directory");
    fs::write(
        &zip,
        generated_zip(&[
            ("Generated Game/bin/indie_cli.exe", &program),
            ("Generated Game/bin/marker_fixture.exe", &marker_program),
            ("Generated Game/data/level.txt", LEVEL),
            ("Generated Game/read-me.txt", NOTE),
        ]),
    )
    .expect("generated ZIP");
    fs::write(&save, FIRST_SAVE).expect("generated save");
    let sha256 = sha256_hex(&fs::read(&zip).expect("ZIP bytes"));
    let inputs_before = snapshot(&inputs);

    // Select and inspect: nothing is written.
    let listed = accepted("inspect", &[&zip], &[]);
    let expected = [
        &format!("sha256 {sha256}"),
        "file bin/indie_cli.exe",
        "file bin/marker_fixture.exe",
        "file data/level.txt",
        "file read-me.txt",
        "nothing was written or started",
    ];
    assert_eq!(listed, expected);
    assert_eq!(names(&root), ["fixture-build", "fixture-data", "inputs"]);

    accepted("init", &[&state], &[]);
    // A second opinion on the permissions: one entry, not inherited.
    let access = icacls(&[state.as_os_str()]);
    evidence(&format!("icacls {access:?}"));
    assert_eq!(access.matches(":(").count(), 1, "{access}");
    assert!(access.contains(":(OI)(CI)(F)"), "{access}");

    // Import: only the inspected bytes; an interrupted one leaves no game.
    let fresh = snapshot(&state);
    let other = sha256_hex(b"another ZIP");
    assert!(refused("import", &[&state, &zip], &[&other]).contains("not the inspected ZIP"));
    assert_eq!(snapshot(&state), fresh, "a refused import writes nothing");
    let cut = run(&words("import", &[&state, &zip], &[&sha256]), true);
    assert_eq!(cut.code, INTERRUPTED);
    assert_eq!((count(&state, "stage-"), count(&state, "game")), (1, 0));
    assert!(refused("launch", &[&state], &[PROGRAM]).contains("no game"));
    let done = accepted("import", &[&state, &zip], &[&sha256]);
    assert_eq!(done, ["imported 4 files; nothing was started"]);
    let content = state.join("game").join("content");
    let read = |name: &str| fs::read(content.join(name)).expect("imported file");
    assert_eq!(names(&content), ["bin", "data", "read-me.txt"]);
    assert_eq!(read(PROGRAM), program);
    assert_eq!(read(MARKER_PROGRAM), marker_program);
    assert_eq!(read("data/level.txt"), LEVEL);
    assert_eq!(read("read-me.txt"), NOTE);
    assert_eq!(snapshot(&inputs), inputs_before);

    // Launch is separate, and the tool itself refuses it.
    let imported = snapshot(&state);
    assert!(refused("import", &[&state, &zip], &[&sha256]).contains("already has a game"));
    assert!(refused("launch", &[&state], &[PROGRAM]).contains("trusts no program"));
    let mut trusted = Trusted {
        program: PROGRAM.into(),
        arguments: vec![OsString::from("--synthetic-fixture")],
        files: vec![
            (PROGRAM.into(), sha256_hex(&program)),
            (MARKER_PROGRAM.into(), sha256_hex(&marker_program)),
            ("data/level.txt".into(), sha256_hex(NOTE)),
            ("read-me.txt".into(), sha256_hex(NOTE)),
        ],
    };
    let job = Job::create_owned();
    let start = |program: &str, trusted: &Trusted| {
        let state = State::open(&state).expect("open state");
        state.start(program, Some((&job, trusted)))
    };
    let refusal = start(PROGRAM, &trusted).err().expect("one untrusted file");
    assert!(refusal.to_string().contains("not the trusted files"));
    assert_eq!(
        job.total_processes(),
        0,
        "refused before creating a process"
    );

    trusted.files[2].1 = sha256_hex(LEVEL);
    let running = start(PROGRAM, &trusted).expect("start the trusted fixture");
    let line = || running.child.stdout.recv_timeout(TIMEOUT);
    assert_eq!(line().expect("readiness"), "synthetic fixture running");
    // Only the fixture's inherited file keeps the state busy now.
    assert!(refused("backup", &[&state, &save], &["main"]).contains("still be running"));
    for result in [
        fs::rename(content.join(PROGRAM), content.join("bin/moved.exe")),
        fs::rename(content.join("bin"), content.join("moved")),
        OpenOptions::new()
            .write(true)
            .open(content.join("data/level.txt"))
            .map(drop),
    ] {
        let error = result.expect_err("held while the program runs");
        assert_eq!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
    }
    assert!(running.child.alive());
    assert_eq!(line().expect("completion"), "synthetic fixture finished");
    assert_eq!(running.child.exit_code(TIMEOUT), 0);
    assert_eq!(line(), Err(RecvTimeoutError::Disconnected));
    evidence(&format!("fixture-exited pid={} code=0", running.child.pid));
    drop(running);
    let started = job.total_processes();
    assert_eq!(snapshot(&state), imported, "launching changes no state");
    assert_eq!(
        snapshot(&inputs),
        inputs_before,
        "launching changes no save"
    );

    // Back up, edit the save, and back up again next to the first.
    let back_up = || {
        let output = accepted("backup", &[&state, &save], &["main"]);
        let id = output[0]
            .strip_prefix("backup ")
            .expect("backup ID")
            .to_owned();
        (id, output[1].clone())
    };
    let kept = |id: &str| fs::read(state.join(id).join("content/slot 1.dat")).expect("backup");
    let (first, digest) = back_up();
    assert_eq!(digest, format!("sha256 {}", sha256_hex(FIRST_SAVE)));
    assert_eq!(kept(&first), FIRST_SAVE);
    assert_eq!(
        snapshot(&inputs),
        inputs_before,
        "a backup only reads the save"
    );
    let first_before = snapshot(&state.join(&first));

    fs::write(&save, SECOND_SAVE).expect("edit the generated save");
    let inputs_edited = snapshot(&inputs);
    let cut = run(&words("backup", &[&state, &save], &["main"]), true);
    assert_eq!(cut.code, INTERRUPTED);
    assert_eq!(
        count(&state, "save-"),
        1,
        "an interrupted backup is not listed"
    );
    {
        // As a running game would hold it.
        let _writer = OpenOptions::new()
            .write(true)
            .share_mode(7)
            .open(&save)
            .expect("hold the save");
        assert!(refused("backup", &[&state, &save], &["main"]).contains("in use"));
    }
    let (second, _) = back_up();
    assert_ne!(first, second);
    assert_eq!(
        (kept(&first), kept(&second)),
        (FIRST_SAVE.into(), SECOND_SAVE.into())
    );
    assert_eq!(snapshot(&state.join(&first)), first_before);
    assert_eq!(snapshot(&inputs), inputs_edited);

    let before_list = snapshot(&state);
    let mut listed = accepted("list", &[&state], &[]);
    listed.sort();
    let mut expected = [(&first, FIRST_SAVE), (&second, SECOND_SAVE)].map(|(id, bytes)| {
        let (digest, size) = (sha256_hex(bytes), bytes.len());
        format!("verified {id} {digest} {size} bytes {}", save.display())
    });
    expected.sort();
    assert_eq!(listed, expected);
    assert!(refused("restore", &[&state], &[&first]).contains("not supported"));
    assert_eq!(snapshot(&state), before_list);

    // One incremental compatibility check: the fixture itself can write
    // outside the verified tree, then launch again with that data retained.
    // The scratch-owned sibling is private from creation and held by handle.
    assert!(names(&data.path).is_empty());
    let refusal = start(MARKER_PROGRAM, &trusted)
        .err()
        .expect("unconfirmed program");
    assert!(refusal.to_string().contains("not the trusted files"));
    assert_eq!(job.total_processes(), started);
    let mut markers = Snapshot::new();
    for (index, (test, name)) in [
        ("first_marker", "first-marker.txt"),
        ("second_marker", "second-marker.txt"),
    ]
    .into_iter()
    .enumerate()
    {
        super::private::verify(&data).expect("data directory ownership");
        assert!(data.is_proven_absent(name).expect("marker absent"));
        let marker_trusted = Trusted {
            program: MARKER_PROGRAM.into(),
            arguments: ["--exact", test, "--nocapture"]
                .map(OsString::from)
                .to_vec(),
            files: trusted.files.clone(),
        };
        let running =
            start(MARKER_PROGRAM, &marker_trusted).expect("start exact test-only fixture");
        let identity = running
            .child
            .current_identity()
            .expect("owned fixture identity");
        assert_eq!(
            identity.1,
            fs::canonicalize(content.join(MARKER_PROGRAM)).unwrap()
        );
        assert!((0..8).any(|_| running
            .child
            .stdout
            .recv_timeout(TIMEOUT)
            .expect("marker readiness")
            == "synthetic fixture running"));
        let (marker, bytes) = data.read_regular(name).expect("fixture-written marker");
        assert_eq!(bytes, b"synthetic ZIP fixture marker\n");
        assert_eq!(running.child.current_identity().as_ref(), Some(&identity));
        assert_eq!(running.child.exit_code(TIMEOUT), 0);
        let output = collect(&running.child.stdout);
        assert!(output
            .iter()
            .any(|line| line == "synthetic fixture finished"));
        assert!(output
            .iter()
            .any(|line| line.contains("1 passed; 0 failed")));
        let pid = running.child.pid;
        drop(running);
        assert_eq!(job.total_processes(), started + index as u32 + 1);
        assert_eq!(
            scratch.open_child_dir("fixture-data").unwrap().identity,
            data.identity
        );
        super::private::verify(&data).expect("data directory ownership unchanged");
        let after = snapshot(&data.path);
        assert_eq!(after.len(), markers.len() + 1);
        for (path, previous) in &markers {
            assert_eq!(after.get(path), Some(previous), "earlier marker unchanged");
        }
        assert_eq!(
            data.read_regular(name).unwrap(),
            (marker.clone(), bytes.clone())
        );
        markers = after;
        assert_eq!(
            snapshot(&state),
            before_list,
            "import and earlier backups unchanged"
        );
        assert_eq!(
            snapshot(&inputs),
            inputs_edited,
            "original ZIP and save unchanged"
        );
        let mut verified = accepted("list", &[&state], &[]);
        verified.sort();
        assert_eq!(verified, expected);
        evidence(&format!(
            "fixture-marker run={} pid={pid} created={} exit=0 directory={:?} marker={name} fingerprint={marker:?} bytes={} ZIP={sha256} program={} save={} backups=2 verified; original inputs and complete state unchanged",
            index + 1, identity.0, data.identity, bytes.len(), sha256_hex(&marker_program), sha256_hex(SECOND_SAVE)
        ));
    }
    assert!(refused("launch", &[&state], &[PROGRAM]).contains("trusts no program"));
    assert!(refused("launch", &[&state], &[MARKER_PROGRAM]).contains("trusts no program"));
    assert!(refused("restore", &[&state], &[&first]).contains("not supported"));
    assert_eq!(snapshot(&state), before_list);
    assert_eq!(snapshot(&inputs), inputs_edited);
    assert_eq!(snapshot(&data.path), markers);
    let started = job.total_processes();

    // A changed copy is never used or reported as good.
    fs::write(content.join("data/level.txt"), NOTE).expect("change an imported file");
    let refusal = start(PROGRAM, &trusted).err().expect("changed game");
    assert!(refusal.to_string().contains("changed"), "{refusal}");
    assert_eq!(job.total_processes(), started);
    fs::write(state.join(&second).join("content/slot 1.dat"), b"x").expect("change a backup");
    let output = run(&words("list", &[&state], &[]), false);
    assert_eq!(output.code, 1);
    assert!(
        output.stderr.join("\n").contains(&second),
        "{:?}",
        output.stderr
    );
}

#[test]
fn unsafe_or_ambiguous_inputs_are_refused_without_changing_them() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let tmp = TempDir::new().expect("owned directory");
    let root = exact(tmp.path());
    let (inputs, state) = (root.join("inputs"), root.join("state"));
    fs::create_dir(&inputs).expect("inputs directory");
    accepted("init", &[&state], &[]);
    let fresh = snapshot(&state);
    let digest = |path: &Path| sha256_hex(&fs::read(path).expect("ZIP bytes"));

    // Archives that must not reach the extractor.
    for (index, (what, bytes)) in refused_archives().into_iter().enumerate() {
        let zip = inputs.join(format!("refused-{index}.zip"));
        fs::write(&zip, bytes).expect("generated ZIP");
        let before = snapshot(&inputs);
        let reason = refused("inspect", &[&zip], &[]);
        assert_eq!(refused("import", &[&state, &zip], &[&digest(&zip)]), reason);
        evidence(&format!("refused archive {what:?}: {reason}"));
        assert_eq!(snapshot(&inputs), before);
    }
    assert_eq!(snapshot(&state), fresh, "refused archives write nothing");

    // Other names for the same file, and links.
    let zip = inputs.join("generated.zip");
    let good = game_zip(b"never run");
    fs::write(&zip, &good).expect("generated ZIP");
    let save = inputs.join("slot.dat");
    fs::write(&save, FIRST_SAVE).expect("generated save");
    let text = |path: &Path| path.to_str().expect("Unicode path").to_owned();
    let linked = root.join("linked");
    junction::create(&inputs, &linked).expect("junction");
    let hard = inputs.join("hard");
    let soft = inputs.join("soft.zip");
    fs::create_dir(&hard).expect("directory");
    fs::write(hard.join("one.zip"), &good).expect("generated ZIP");
    fs::hard_link(hard.join("one.zip"), hard.join("two.zip")).expect("hard link");
    symlink_file(&zip, &soft).expect("symbolic link");
    let aliases = |file: &Path| {
        let (dir, name) = (text(file.parent().unwrap()), file.file_name().unwrap());
        let name = name.to_str().unwrap();
        vec![
            PathBuf::from(format!(r"{dir}\{}", name.to_uppercase())),
            PathBuf::from(format!(r"{}\{name}", dir.replace("inputs", "INPUTS"))),
            PathBuf::from(format!(r"\\?\{dir}\{name}")),
            PathBuf::from(format!(r"{dir}\.\{name}")),
            PathBuf::from(format!(r"{dir}\..\inputs\{name}")),
            PathBuf::from(format!("{dir}/{name}")),
            PathBuf::from(format!(r"{dir}\{name}\")),
            PathBuf::from(format!(r"{dir}\{name}.")),
            PathBuf::from(format!(r"{dir}\{name}:stream")),
            PathBuf::from(name),
            linked.join(name),
            inputs.clone(),
        ]
    };
    let mut zips = aliases(&zip);
    zips.extend([hard.join("one.zip"), hard.join("two.zip"), soft.clone()]);
    if tmp.path() != root {
        evidence("the temporary directory has a second spelling, also refused");
        zips.push(tmp.path().join("inputs").join("generated.zip"));
    }
    for path in zips {
        refused("inspect", &[&path], &[]);
        refused("import", &[&state, &path], &[&digest(&zip)]);
    }
    for path in aliases(&save) {
        refused("backup", &[&state, &path], &["main"]);
    }
    fs::hard_link(&save, inputs.join("slot-link.dat")).expect("hard link");
    assert!(refused("backup", &[&state, &save], &["main"]).contains("single-link"));
    fs::remove_file(inputs.join("slot-link.dat")).expect("remove own link");

    // Saves that overlap the state, and unusable ones.
    let inside = state.join("first-use-state-v1.json");
    assert!(refused("backup", &[&state, &inside], &["main"]).contains("separate"));
    let above = root.join("above.dat");
    fs::write(&above, FIRST_SAVE).expect("generated save");
    assert!(refused("backup", &[&state, &above], &["main"]).contains("separate"));
    let empty = inputs.join("empty.dat");
    fs::write(&empty, b"").expect("empty save");
    assert!(refused("backup", &[&state, &empty], &["main"]).contains("empty"));
    for label in ["", "Main", "a-b", r"..\x"] {
        assert!(refused("backup", &[&state, &save], &[label]).contains("label"));
    }
    assert_eq!(snapshot(&state), fresh, "refused inputs write nothing");

    // Damaged data is only found while extracting. The stage stays, nothing is
    // published, and a good ZIP can still be imported.
    let second = 4 + position(&good[4..], b"PK\x03\x04");
    let data = second + 30 + "Generated Game/data/level.txt".len();
    let damaged = inputs.join("damaged.zip");
    fs::write(&damaged, with_byte(&good, data + 2, !good[data + 2])).expect("damaged ZIP");
    let damaged_bytes = fs::read(&damaged).expect("damaged ZIP");
    refused("import", &[&state, &damaged], &[&digest(&damaged)]);
    assert_eq!((count(&state, "stage-"), count(&state, "game")), (1, 0));
    accepted("import", &[&state, &zip], &[&digest(&zip)]);
    assert_eq!(fs::read(&zip).expect("ZIP"), good);
    assert_eq!(fs::read(&damaged).expect("damaged ZIP"), damaged_bytes);

    // The longest and the deepest accepted paths can be imported and read back.
    for (index, bytes) in limit_archives(0).into_iter().enumerate().skip(1).take(2) {
        let (zip, state) = (
            inputs.join(format!("limit-{index}.zip")),
            root.join(format!("limit-{index}")),
        );
        fs::write(&zip, &bytes).expect("generated ZIP");
        accepted("init", &[&state], &[]);
        accepted("import", &[&state, &zip], &[&digest(&zip)]);
        let refusal = refused("launch", &[&state], &["short"]);
        assert!(refusal.contains("trusts no program"), "{refusal}");
        assert_eq!(fs::read(&zip).expect("ZIP"), bytes);
    }
    // A deeper tree on disk is refused by its limit, before it is compared.
    let deeper = state.join("game/content").join("d/".repeat(17));
    fs::create_dir_all(&deeper).expect("deeper directories");
    let refusal = refused("launch", &[&state], &[PROGRAM]);
    assert!(refusal.contains("more than 16 levels"), "{refusal}");

    // An existing directory is not adopted, and wider permissions are refused.
    let existing = root.join("existing");
    fs::create_dir(&existing).expect("directory");
    refused("init", &[&existing], &[]);
    refused("init", &[&state], &[]);
    refused("list", &[&existing], &[]);
    assert_eq!(names(&existing), Vec::<String>::new());
    accepted("list", &[&state], &[]);
    icacls(&[
        state.as_os_str(),
        "/grant".as_ref(),
        "*S-1-1-0:(R)".as_ref(),
    ]);
    assert!(refused("list", &[&state], &[]).contains("not private"));
    assert!(refused("backup", &[&state, &save], &["main"]).contains("not private"));
}
