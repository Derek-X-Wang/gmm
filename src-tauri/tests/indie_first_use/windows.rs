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
fn verified_save_copy_preserves_originals_on_edit_missing_collision_and_retry() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let tmp = TempDir::new().expect("owned directory");
    let root = exact(tmp.path());
    let (inputs, state) = (root.join("inputs"), root.join("state"));
    fs::create_dir(&inputs).expect("inputs directory");
    let zip = inputs.join("generated.zip");
    let save = inputs.join("slot.dat");
    let zip_bytes = game_zip(b"inert generated bytes");
    fs::write(&zip, &zip_bytes).expect("generated ZIP");
    fs::write(&save, FIRST_SAVE).expect("generated save");
    accepted("init", &[&state], &[]);
    accepted("import", &[&state, &zip], &[&sha256_hex(&zip_bytes)]);
    let back_up = || {
        accepted("backup", &[&state, &save], &["main"])[0]
            .strip_prefix("backup ")
            .expect("backup ID")
            .to_owned()
    };
    let first = back_up();
    fs::write(&save, SECOND_SAVE).expect("edit generated save");
    let second = back_up();
    let original_state = snapshot(&state);
    let edited_inputs = snapshot(&inputs);
    let listed = accepted("list", &[&state], &[]);

    let assert_preserved = |before: &Snapshot| {
        let after = snapshot(&state);
        for (path, entry) in before {
            assert_eq!(after.get(path), Some(entry), "preserved {path:?}");
        }
    };
    let copy = |id: &str, bytes: &[u8]| {
        let output = accepted("copy-backup", &[&state], &[id]);
        let relative = format!("copy-{id}/content/slot.dat");
        assert_eq!(
            output,
            [
                format!("copy {relative}"),
                format!("sha256 {}", sha256_hex(bytes))
            ]
        );
        let path = state.join(relative);
        let readback = fs::read(&path).expect("published save copy");
        assert_eq!(readback, bytes);
        let original = fs::File::open(state.join(id).join("content/slot.dat")).unwrap();
        let copied = fs::File::open(&path).unwrap();
        assert_ne!(
            regular_identity(&original).unwrap(),
            regular_identity(&copied).unwrap()
        );
        evidence(&format!(
            "save-copy readback bytes={} hex={} sha256={}",
            readback.len(),
            hex::encode(&readback),
            sha256_hex(&readback)
        ));
    };

    // Select the earlier backup while the live save contains different bytes.
    for invalid in ["game", "../game", "save-main-invalid"] {
        assert!(refused("copy-backup", &[&state], &[invalid]).contains("backup ID"));
    }
    assert_eq!(snapshot(&state), original_state);
    copy(&first, FIRST_SAVE);
    assert_preserved(&original_state);
    assert_eq!(snapshot(&inputs), edited_inputs);
    let after_first = snapshot(&state);
    let stages = count(&state, "stage-");
    let collision = refused("copy-backup", &[&state], &[&first]);
    assert!(
        collision.contains("already exists and was not replaced"),
        "{collision}"
    );
    assert_eq!(count(&state, "stage-"), stages + 1);
    assert_preserved(&after_first);
    assert_eq!(snapshot(&inputs), edited_inputs);

    // The live save is missing. Preserve the generated fixture under another
    // name to establish that the command has no need to read its old path.
    fs::rename(&save, inputs.join("parked.dat")).expect("park fixture");
    let missing_inputs = snapshot(&inputs);
    let before_cut = snapshot(&state);
    let stages = count(&state, "stage-");
    let cut = run(&words("copy-backup", &[&state], &[&second]), true);
    assert_eq!(cut.code, INTERRUPTED);
    assert!(cut.stdout.is_empty());
    assert!(cut.stderr.join("\n").contains("ending before copy-"));
    assert_eq!(count(&state, "stage-"), stages + 1);
    assert!(!state.join(format!("copy-{second}")).exists());
    assert_preserved(&before_cut);
    assert_eq!(snapshot(&inputs), missing_inputs);
    let interrupted = snapshot(&state);
    let staged = interrupted
        .iter()
        .find(|(path, entry)| {
            !before_cut.contains_key(*path)
                && path.file_name() == Some(OsStr::new("slot.dat"))
                && entry.is_some()
        })
        .expect("retained staged save");
    assert_eq!(staged.1.as_ref().unwrap().2, SECOND_SAVE);
    copy(&second, SECOND_SAVE);
    assert_preserved(&interrupted);
    assert_eq!(count(&state, "stage-"), stages + 1);
    assert_eq!(snapshot(&inputs), missing_inputs);
    assert!(!save.exists());
    let finished = snapshot(&state);
    assert_eq!(accepted("list", &[&state], &[]), listed);
    assert!(refused("restore", &[&state], &[&first]).contains("not supported"));
    assert_eq!(snapshot(&state), finished);
    assert_eq!(snapshot(&inputs), missing_inputs);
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
    let changed = snapshot(&state);
    assert!(refused("copy-backup", &[&state], &[&second]).contains("changed"));
    assert_eq!(snapshot(&state), changed);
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

#[test]
fn local_zip_install_and_deliberate_play_use_only_the_selected_image() {
    use super::flow::install_play;

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let tmp = TempDir::new().expect("owned directory");
    let root = exact(tmp.path());
    let inputs = root.join("inputs");
    let parent = root.join("chosen parent");
    fs::create_dir(&inputs).unwrap();
    let program = fs::read(built("indie_cli.exe")).expect("built inert fixture");
    let zip = inputs.join("generated.zip");
    let bytes = game_zip(&program);
    fs::write(&zip, &bytes).unwrap();
    let pristine = snapshot(&inputs);
    let inspected = accepted("inspect", &[&zip], &[]);
    assert_eq!(
        inspected,
        [
            &format!("sha256 {}", sha256_hex(&bytes)),
            "file bin/indie_cli.exe",
            "file data/level.txt",
            "file read-me.txt",
            "nothing was written or started",
        ]
    );
    let hash = inspected[0].strip_prefix("sha256 ").unwrap();
    assert_eq!(snapshot(&inputs), pristine);
    assert_eq!(names(&root), ["inputs"]);
    evidence(&format!("zip-play inspected sha256={hash}"));

    // Explicitly choose a new parent only after inspection.
    fs::create_dir(&parent).unwrap();
    let unrelated = parent.join("existing.txt");
    fs::write(&unrelated, NOTE).unwrap();
    let install_args = |digest: &str| {
        run(
            &[
                OsStr::new("zip-install"),
                zip.as_os_str(),
                OsStr::new(digest),
                parent.as_os_str(),
            ],
            false,
        )
    };
    let refused_import = install_args("wrong digest");
    assert_eq!(refused_import.code, 1);
    assert_eq!(names(&parent), ["existing.txt"]);
    let cut = run(
        &[
            OsStr::new("zip-install"),
            zip.as_os_str(),
            OsStr::new(hash),
            parent.as_os_str(),
        ],
        true,
    );
    assert_eq!(cut.code, INTERRUPTED);
    assert_eq!(count(&parent, "zip-install-"), 0);
    assert_eq!(count(&parent, "stage-zip-install-"), 1);
    let stage = parent.join(
        names(&parent)
            .into_iter()
            .find(|name| name.starts_with("stage-"))
            .unwrap(),
    );
    assert!(refused("zip-play", &[&stage], &[]).contains("published installation"));
    assert_eq!(snapshot(&inputs), pristine);

    let done = install_args(hash);
    assert_eq!(done.code, 0, "{:?}", done.stderr);
    let child = PathBuf::from(done.stdout[0].strip_prefix("installation ").unwrap());
    assert_eq!(child.parent(), Some(parent.as_path()));
    assert!(done.stdout.contains(&format!("source {}", zip.display())));
    assert_eq!(count(&parent, "zip-install-"), 1);
    assert_eq!(snapshot(&inputs), pristine);
    assert_eq!(fs::read(&unrelated).unwrap(), NOTE);
    assert_eq!(
        fs::read(child.join("content").join(PROGRAM)).unwrap(),
        program
    );
    let listed = accepted("zip-candidates", &[&child], &[]);
    assert_eq!(listed, done.stdout[1..]);
    let choices: Vec<_> = listed
        .iter()
        .filter(|line| line.starts_with("candidate ") || line.starts_with("selected "))
        .map(String::as_str)
        .collect();
    assert_eq!(
        choices,
        ["candidate bin/indie_cli.exe", "selected bin/indie_cli.exe"]
    );
    evidence(&format!(
        "zip-play installed under chosen parent; {choices:?}"
    ));
    assert!(refused("zip-play", &[&child], &[]).contains("no trusted execution"));
    assert!(
        refused("zip-select", &[&child], &["bin/INDIE_CLI.EXE"]).contains("exact installed EXE")
    );

    // This separate confirmation is the only successful execution. The normal
    // command refused; the test-only boundary uses its same verified choice.
    let installed = snapshot(&child);
    assert_eq!(fs::read(child.join("archive.zip")).unwrap(), bytes);
    evidence(&format!("zip-play confirmed selected={PROGRAM}"));
    install_play::play_generated_fixture(&child).expect("deliberate fixture Play");
    assert_eq!(
        snapshot(&inputs),
        pristine,
        "original ZIP preserved through Play"
    );
    assert_eq!(
        snapshot(&child),
        installed,
        "Play changed no installed files"
    );
    evidence(&format!("zip-play original ZIP preserved sha256={hash}"));

    // The ordinary Play validation still does not depend on either ZIP or
    // unrelated installed files. Temporarily move the generated ZIPs aside.
    let archived = child.join("archive.zip");
    let held_zip = root.join("held-original.zip");
    let held_copy = root.join("held-copy.zip");
    fs::rename(&zip, &held_zip).unwrap();
    fs::rename(&archived, &held_copy).unwrap();
    fs::write(
        child.join("content/data/level.txt"),
        b"changed since install",
    )
    .unwrap();
    assert!(refused("zip-play", &[&child], &[]).contains("no trusted execution"));
    fs::rename(&held_zip, &zip).unwrap();
    fs::rename(&held_copy, &archived).unwrap();
    let selected = child.join("content").join(PROGRAM);
    fs::write(&selected, b"changed generated fixture").unwrap();
    assert!(refused("zip-play", &[&child], &[]).contains("identity or bytes changed"));
    assert!(install_play::play_generated_fixture(&child).is_err());
    assert_eq!(snapshot(&inputs), pristine);
    assert_eq!(fs::read(&archived).unwrap(), bytes);
    assert_eq!(fs::read(&unrelated).unwrap(), NOTE);
}

#[test]
fn local_zip_install_lists_exact_candidates_and_persists_only_deliberate_selection() {
    use super::flow::install_play;

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let tmp = TempDir::new().expect("owned directory");
    let root = exact(tmp.path());
    let zip = root.join("generated.zip");
    let parent = root.join("parent");
    fs::create_dir(&parent).unwrap();
    let bytes = generated_zip(&[
        ("bin/One.EXE", b"inert text"),
        ("Two.exe", b"inert text"),
        ("other.exe/readme.txt", NOTE),
    ]);
    fs::write(&zip, &bytes).unwrap();
    let hash = sha256_hex(&bytes);
    let child = install_play::install(&zip, &hash, &parent).unwrap();
    let listed = accepted("zip-candidates", &[&child], &[]);
    assert_eq!(
        listed
            .iter()
            .filter(|line| line.starts_with("candidate "))
            .collect::<Vec<_>>(),
        ["candidate Two.exe", "candidate bin/One.EXE"]
    );
    assert!(listed.iter().all(|line| !line.starts_with("selected ")));
    assert!(refused("zip-play", &[&child], &[]).contains("select an exact EXE"));
    assert!(refused("zip-select", &[&child], &["bin/one.exe"]).contains("exact installed EXE"));
    accepted("zip-select", &[&child], &["bin/One.EXE"]);
    assert!(accepted("zip-candidates", &[&child], &[]).contains(&"selected bin/One.EXE".to_owned()));
    assert!(refused("zip-select", &[&child], &["Two.exe"]).contains("already has a selection"));
    assert!(refused("zip-play", &[&child], &[]).contains("no trusted execution"));
    assert!(install_play::play_generated_fixture(&child).is_err());
    // Reinstall is deliberately absent; another fresh install has a distinct
    // child and no inherited selection. Moving the original invalidates it.
    let second = install_play::install(&zip, &hash, &parent).unwrap();
    assert_ne!(child, second);
    assert!(refused("zip-play", &[&second], &[]).contains("select an exact EXE"));
    let name = child.file_name().unwrap();
    let other_parent = root.join("other parent");
    fs::create_dir(&other_parent).unwrap();
    let moved = other_parent.join(name);
    fs::rename(&child, &moved).unwrap();
    assert!(refused("zip-play", &[&moved], &[]).contains("ownership changed"));
    assert_eq!(fs::read(&zip).unwrap(), bytes);

    let parent_before = snapshot(&parent);
    let invalid = generated_zip(&[("../escape.exe", b"inert text")]);
    fs::write(&zip, &invalid).unwrap();
    assert!(install_play::install(&zip, &sha256_hex(&invalid), &parent).is_err());
    assert_eq!(snapshot(&parent), parent_before);
    assert!(!root.join("escape.exe").exists());

    let none = generated_zip(&[("readme.txt", NOTE)]);
    fs::write(&zip, &none).unwrap();
    let child = install_play::install(&zip, &sha256_hex(&none), &parent).unwrap();
    assert!(accepted("zip-candidates", &[&child], &[])
        .iter()
        .all(|line| !line.starts_with("candidate ")));
    assert!(refused("zip-play", &[&child], &[]).contains("select an exact EXE"));
}

#[test]
fn full_gmm_archive_reinstall_preserves_inventory_and_requires_confirmation() {
    use super::private;
    use super::uninstall_archive::{self, Mode, SaveSelection};
    use super::windows_files::AnchoredDir;

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let temporary = TempDir::new().unwrap();
    let root = exact(temporary.path());
    let owned = private::create(&AnchoredDir::open(&root).unwrap(), "owned").unwrap();
    let game = private::create(&owned, "game").unwrap();
    let outer = private::create(&game, "Outer").unwrap();
    let bin = private::create(&outer, "bin").unwrap();
    let saves = private::create(&outer, "saves").unwrap();
    private::create(&saves, "empty").unwrap();
    private::create(&outer, "EmptyDirectory").unwrap();
    private::write_file(&bin, "One.EXE", b"inert generated text").unwrap();
    private::write_file(&bin, "Two.exe", b"more inert generated text").unwrap();
    private::write_file(&saves, "Slot.dat", FIRST_SAVE).unwrap();
    private::write_file(&outer, "Thumbs.db", NOTE).unwrap();
    private::write_file(&outer, "zero.dat", b"").unwrap();
    let external = private::create(&owned, "external").unwrap();
    private::write_file(&external, "Save.dat", SECOND_SAVE).unwrap();
    private::create(&owned, "archives").unwrap();
    drop((bin, saves, outer, game, external));
    for (name, mode, selection) in [
        (
            "inside.zip",
            Mode::GameAndSave,
            SaveSelection::Selected("game/Outer/saves"),
        ),
        ("no-save.zip", Mode::GameAndSave, SaveSelection::NoSave),
        (
            "external.zip",
            Mode::GameAndSave,
            SaveSelection::Selected("external"),
        ),
        (
            "save-only.zip",
            Mode::SaveOnly,
            SaveSelection::Selected("game/Outer/saves"),
        ),
    ] {
        uninstall_archive::write(&owned, mode, selection, name, |_, _, _| Ok(())).unwrap();
    }
    drop(owned);
    let owned = root.join("owned");
    let game = owned.join("game");
    let archives = owned.join("archives");
    let archive = archives.join("inside.zip");
    let no_save = archives.join("no-save.zip");
    // Commands require the native spelling of the held NTFS entry. Keep the
    // previously supplied forward-slash spelling as a negative fixture.
    let alias = owned.join("archives/inside.zip");
    assert_eq!(archive.as_os_str(), exact(&archive).as_os_str());
    assert_eq!(no_save.as_os_str(), exact(&no_save).as_os_str());
    assert_ne!(alias.as_os_str(), archive.as_os_str());
    assert_eq!(
        regular_identity(&fs::File::open(&alias).unwrap()).unwrap(),
        regular_identity(&fs::File::open(&archive).unwrap()).unwrap()
    );
    let parent = root.join("installations");
    fs::create_dir(&parent).unwrap();
    let original_zip = root.join("original.zip");
    fs::write(
        &original_zip,
        generated_zip(&[("old.exe", NOTE), ("saves/Slot.dat", FIRST_SAVE)]),
    )
    .unwrap();
    let original_hash = sha256_hex(&fs::read(&original_zip).unwrap());
    let installed = run(
        &[
            OsStr::new("zip-install"),
            original_zip.as_os_str(),
            OsStr::new(&original_hash),
            parent.as_os_str(),
        ],
        false,
    );
    assert_eq!(installed.code, 0, "{:?}", installed.stderr);
    let previous = PathBuf::from(installed.stdout[0].strip_prefix("installation ").unwrap());
    // The prior installation and the source game may contain newer data.
    fs::write(previous.join("content/saves/Slot.dat"), SECOND_SAVE).unwrap();
    let archived_game: BTreeMap<_, _> = snapshot(&game)
        .into_iter()
        .map(|(path, file)| {
            (
                path.strip_prefix(&game).unwrap().to_path_buf(),
                file.map(|(_, _, bytes)| bytes),
            )
        })
        .collect();
    fs::write(game.join("Outer/saves/Slot.dat"), SECOND_SAVE).unwrap();
    let pristine = snapshot(&owned);
    let old_install = snapshot(&previous);
    let original = fs::read(&original_zip).unwrap();
    let original_identity = regular_identity(&fs::File::open(&original_zip).unwrap()).unwrap();
    let before = snapshot(&parent);
    let destination = parent.join(format!("zip-install-{}", ulid::Ulid::new()));
    assert!(refused("archive-inspect", &[&alias], &[])
        .contains("expected the full path of one file or directory"));
    let inspect = accepted("archive-inspect", &[&archive], &[]);
    let digest = inspect[0].strip_prefix("sha256 ").unwrap();
    assert_eq!(digest, sha256_hex(&fs::read(&archive).unwrap()));
    assert!(inspect.contains(&"archive includes in-game save Outer/saves".into()));
    assert!(inspect.contains(&"file game/Outer/Thumbs.db".into()));
    assert!(inspect.contains(&"directory game/Outer/EmptyDirectory".into()));
    assert_eq!(snapshot(&parent), before);
    let invoke = |package: &Path, digest: &str, target: &Path, interrupt| {
        run(
            &[
                OsStr::new("archive-reinstall"),
                package.as_os_str(),
                OsStr::new(digest),
                target.as_os_str(),
            ],
            interrupt,
        )
    };
    let refused_install = |package: &Path, digest: &str, target: &Path| {
        let output = invoke(package, digest, target, false);
        assert_eq!(output.code, 1, "{:?}", output.stderr);
        assert!(output.stdout.is_empty());
        output.stderr.join("\n")
    };
    assert!(refused("archive-reinstall", &[&archive, &destination], &[]).contains("usage"));
    assert!(refused_install(&alias, digest, &destination)
        .contains("expected the full path of one file or directory"));
    assert!(refused_install(&archive, "", &destination).contains("differs from selected"));
    assert!(refused_install(&no_save, digest, &destination).contains("differs from selected"));
    let changed = root.join("changed.zip");
    fs::write(&changed, fs::read(&archive).unwrap()).unwrap();
    let changed_inspect = accepted("archive-inspect", &[&changed], &[]);
    let changed_digest = changed_inspect[0].strip_prefix("sha256 ").unwrap();
    let replacement = fs::read(&no_save).unwrap();
    fs::write(&changed, &replacement).unwrap();
    assert!(
        refused_install(&changed, changed_digest, &destination).contains("differs from selected")
    );
    assert_eq!(fs::read(&changed).unwrap(), replacement);
    let bad = root.join("bad.zip");
    let bad_bytes = generated_zip(&[
        ("manifest.json", b"{}"),
        ("game/", b""),
        ("game/data.bin", NOTE),
    ]);
    fs::write(&bad, &bad_bytes).unwrap();
    refused("archive-inspect", &[&bad], &[]);
    refused_install(&bad, &sha256_hex(&bad_bytes), &destination);
    assert!(refused("inspect", &[&archive], &[]).contains("GMM package envelope"));
    let plain = run(
        &[
            OsStr::new("zip-install"),
            archive.as_os_str(),
            OsStr::new(digest),
            parent.as_os_str(),
        ],
        false,
    );
    assert_eq!(plain.code, 1);
    assert!(plain.stderr.join("\n").contains("GMM package envelope"));
    for (name, error) in [
        ("external.zip", "separate save restoration"),
        ("save-only.zip", "save-only archive"),
    ] {
        let unsupported = owned.join("archives").join(name);
        assert!(refused("archive-inspect", &[&unsupported], &[]).contains(error));
        assert!(refused_install(
            &unsupported,
            &sha256_hex(&fs::read(&unsupported).unwrap()),
            &destination
        )
        .contains(error));
    }
    assert!(refused_install(&archive, digest, &previous).contains("already exists"));
    assert_eq!(snapshot(&parent), before);
    assert_eq!(snapshot(&owned), pristine);
    assert_eq!(fs::read(&bad).unwrap(), bad_bytes);

    let cut = invoke(&archive, digest, &destination, true);
    assert_eq!(cut.code, INTERRUPTED, "{:?}", cut.stderr);
    assert!(!destination.try_exists().unwrap());
    assert_eq!(count(&parent, "stage-zip-install-"), 1);
    assert_eq!(count(&parent, "zip-install-"), 1);
    let stage = parent.join(
        names(&parent)
            .into_iter()
            .find(|name| name.starts_with("stage-zip-install-"))
            .unwrap(),
    );
    assert!(refused("zip-candidates", &[&stage], &[]).contains("published installation"));
    let stage_before = snapshot(&stage);
    let done = invoke(&archive, digest, &destination, false);
    assert_eq!(done.code, 0, "{:?}", done.stderr);
    assert_eq!(
        done.stdout[0],
        format!("installation {}", destination.display())
    );
    assert!(done.stdout.contains(&"source format GMM archive v1".into()));
    assert!(done.stdout.contains(&format!("archive sha256 {digest}")));
    assert!(done
        .stdout
        .contains(&"archive includes in-game save Outer/saves".into()));
    assert!(done
        .stdout
        .iter()
        .all(|line| !line.starts_with("selected ")));
    assert_eq!(count(&parent, "zip-install-"), 2);
    assert_eq!(snapshot(&stage), stage_before);
    let inventory = |path: &Path| -> BTreeMap<_, _> {
        snapshot(path)
            .into_iter()
            .map(|(entry, file)| {
                (
                    entry.strip_prefix(path).unwrap().to_path_buf(),
                    file.map(|(_, _, bytes)| bytes),
                )
            })
            .collect()
    };
    assert_eq!(inventory(&destination.join("content")), archived_game);
    assert_eq!(
        fs::read(destination.join("archive.zip")).unwrap(),
        fs::read(&archive).unwrap()
    );
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(destination.join("zip-install-v1.json")).unwrap())
            .unwrap();
    assert_eq!(receipt["archive_sha256"], digest);
    assert_eq!(receipt["source_path"], archive.to_str().unwrap());
    assert_eq!(receipt["gmm_archive_v1"]["included_in_game"], "Outer/saves");
    assert_eq!(
        accepted("zip-candidates", &[&destination], &[]),
        done.stdout[1..]
    );
    assert!(refused("zip-play", &[&destination], &[]).contains("select an exact EXE"));
    accepted("zip-select", &[&destination], &["Outer/bin/One.EXE"]);
    assert!(refused("zip-play", &[&destination], &[]).contains("no trusted execution"));
    let after = snapshot(&destination);
    assert!(refused_install(&archive, digest, &destination).contains("already exists"));
    assert_eq!(snapshot(&destination), after);

    // An explicit no-save manifest also supplies the entire recorded game tree.
    let no_save_destination = parent.join(format!("zip-install-{}", ulid::Ulid::new()));
    let inspect_no_save = accepted("archive-inspect", &[&no_save], &[]);
    let no_save_digest = inspect_no_save[0].strip_prefix("sha256 ").unwrap();
    assert!(inspect_no_save.contains(&"archive declares no save".into()));
    let done = invoke(&no_save, no_save_digest, &no_save_destination, false);
    assert_eq!(done.code, 0, "{:?}", done.stderr);
    assert!(done.stdout.contains(&"archive declares no save".into()));
    assert!(done
        .stdout
        .iter()
        .all(|line| !line.starts_with("selected ")));
    assert_eq!(
        inventory(&no_save_destination.join("content")),
        archived_game
    );
    assert_eq!(count(&parent, "zip-install-"), 3);
    assert_eq!(snapshot(&owned), pristine);
    assert_eq!(snapshot(&previous), old_install);
    assert_eq!(fs::read(&original_zip).unwrap(), original);
    assert_eq!(
        regular_identity(&fs::File::open(&original_zip).unwrap()).unwrap(),
        original_identity
    );
}

#[test]
fn original_game_and_save_only_reinstall_requires_an_exact_confirmed_plan() {
    use super::private;
    use super::uninstall_archive::{self, Mode, SaveSelection};
    use super::windows_files::AnchoredDir;

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let temporary = TempDir::new().unwrap();
    let root = exact(temporary.path());
    let owned = private::create(&AnchoredDir::open(&root).unwrap(), "owned").unwrap();
    let game = private::create(&owned, "game").unwrap();
    let saves = private::create(&game, "Saved").unwrap();
    private::create(&saves, "Empty").unwrap();
    private::write_file(&saves, "Slot.dat", FIRST_SAVE).unwrap();
    private::write_file(&saves, "zero.dat", b"").unwrap();
    private::write_file(&saves, "Thumbs.db", NOTE).unwrap();
    private::write_file(&saves, "not-a-candidate.exe", NOTE).unwrap();
    private::create(&owned, "archives").unwrap();
    drop((saves, game));
    uninstall_archive::write(
        &owned,
        Mode::SaveOnly,
        SaveSelection::Selected("game/Saved"),
        "arbitrary-name.zip",
        |_, _, _| Ok(()),
    )
    .unwrap();
    fs::write(root.join("owned/game/Saved/Slot.dat"), SECOND_SAVE).unwrap();
    uninstall_archive::write(
        &owned,
        Mode::SaveOnly,
        SaveSelection::Selected("game/Saved"),
        "changed.zip",
        |_, _, _| Ok(()),
    )
    .unwrap();
    uninstall_archive::write(
        &owned,
        Mode::GameAndSave,
        SaveSelection::NoSave,
        "full.zip",
        |_, _, _| Ok(()),
    )
    .unwrap();
    drop(owned);

    let owned = root.join("owned");
    let inputs = root.join("inputs");
    fs::create_dir(&inputs).unwrap();
    let parent = root.join("installations");
    fs::create_dir(&parent).unwrap();
    let game = inputs.join("original.zip");
    let original = generated_zip(&[
        ("Outer/bin/One.exe", NOTE),
        ("Outer/data/level.txt", LEVEL),
        ("Outer/empty/", b""),
        ("Outer/Thumbs.db", NOTE),
    ]);
    fs::write(&game, &original).unwrap();
    let different_game = inputs.join("different.zip");
    fs::write(
        &different_game,
        generated_zip(&[("Outer/bin/One.exe", LEVEL)]),
    )
    .unwrap();
    let archive = owned.join("archives").join("arbitrary-name.zip");
    let changed_archive = owned.join("archives").join("changed.zip");
    let full = owned.join("archives").join("full.zip");
    assert_eq!(game.as_os_str(), exact(&game).as_os_str());
    assert_eq!(archive.as_os_str(), exact(&archive).as_os_str());

    let save_location = "Outer/Profile/Slot";
    let choice = ["--save", archive.to_str().unwrap(), save_location];
    let new_child = || parent.join(format!("zip-install-{}", ulid::Ulid::new()));
    let confirmation = |output: &[String]| {
        output
            .last()
            .unwrap()
            .strip_prefix("confirmation sha256 ")
            .unwrap()
            .to_owned()
    };
    let plan = |game: &Path, target: &Path, choice: &[&str]| {
        accepted("zip-reinstall-plan", &[game, target], choice)
    };
    let invoke = |game: &Path, target: &Path, digest: &str, choice: &[&str], interrupt| {
        let mut extra = vec![digest];
        extra.extend_from_slice(choice);
        run(&words("zip-reinstall", &[game, target], &extra), interrupt)
    };
    let refusal = |game: &Path, target: &Path, digest: &str, choice: &[&str]| {
        let output = invoke(game, target, digest, choice, false);
        assert_eq!(output.code, 1, "{:?}", output.stderr);
        assert!(output.stdout.is_empty());
        output.stderr.join("\n")
    };

    let first = new_child();
    let before = snapshot(&parent);
    let source_before = snapshot(&owned);
    let input_before = snapshot(&inputs);
    assert!(refused("zip-reinstall-plan", &[&game, &first], &[]).contains("explicitly choose"));
    assert!(refused(
        "zip-reinstall-plan",
        &[&game, &first],
        &["--save", full.to_str().unwrap(), save_location]
    )
    .contains("save-only"));
    assert!(
        refused("zip-reinstall-plan", &[&full, &first], &["--without-save"])
            .contains("GMM package envelope")
    );
    for path in [
        "",
        "../Saved",
        "C:/Saved",
        "/Saved",
        "Outer\\Saved",
        "Outer/NUL",
        "Outer/Slot.",
    ] {
        refused(
            "zip-reinstall-plan",
            &[&game, &first],
            &["--save", archive.to_str().unwrap(), path],
        );
    }
    let preview = plan(&game, &first, &choice);
    assert!(preview.contains(&format!("game sha256 {}", sha256_hex(&original))));
    assert!(preview.contains(&format!(
        "save archive sha256 {}",
        sha256_hex(&fs::read(&archive).unwrap())
    )));
    assert!(preview.contains(&format!("save destination content/{save_location}")));
    assert!(preview.contains(&"save destination chosen by explicit selection".into()));
    assert!(preview.contains(&format!("file {save_location}/Slot.dat")));
    let digest = confirmation(&preview);
    assert_eq!(digest.len(), 64);
    assert!(refusal(&game, &first, "", &choice).contains("plan changed"));
    assert!(refusal(&game, &first, &digest, &["--without-save"]).contains("plan changed"));
    assert!(refusal(
        &game,
        &first,
        &digest,
        &["--save", archive.to_str().unwrap(), "Other"]
    )
    .contains("plan changed"));
    assert!(refusal(&different_game, &first, &digest, &choice).contains("plan changed"));
    assert!(refusal(&game, &new_child(), &digest, &choice).contains("plan changed"));
    assert_eq!(snapshot(&parent), before);

    let replaceable = inputs.join("selected-save.zip");
    fs::write(&replaceable, fs::read(&archive).unwrap()).unwrap();
    let replaceable_choice = ["--save", replaceable.to_str().unwrap(), save_location];
    let changed_target = new_child();
    let selected_digest = confirmation(&plan(&game, &changed_target, &replaceable_choice));
    let replacement = fs::read(&changed_archive).unwrap();
    fs::write(&replaceable, &replacement).unwrap();
    assert!(refusal(
        &game,
        &changed_target,
        &selected_digest,
        &replaceable_choice
    )
    .contains("plan changed"));
    assert_eq!(fs::read(&replaceable).unwrap(), replacement);
    let replaceable_before = snapshot(&inputs);
    for (path, data) in &input_before {
        assert_eq!(replaceable_before.get(path), Some(data));
    }

    // Interruption leaves the complete owned stage, but publishes nothing.
    let cut = invoke(&game, &first, &digest, &choice, true);
    assert_eq!(cut.code, INTERRUPTED, "{:?}", cut.stderr);
    assert!(!first.try_exists().unwrap());
    assert_eq!(count(&parent, "zip-install-"), 0);
    assert_eq!(count(&parent, "stage-zip-install-"), 1);
    let stage = parent.join(names(&parent).into_iter().next().unwrap());
    let staged = snapshot(&stage);
    assert!(refused("zip-candidates", &[&stage], &[]).contains("published installation"));
    assert!(refused(
        "zip-reinstall-plan",
        &[&game, &new_child()],
        &[
            "--history",
            archive.to_str().unwrap(),
            stage.to_str().unwrap()
        ]
    )
    .contains("published installation"));
    let installed = invoke(&game, &first, &digest, &choice, false);
    assert_eq!(installed.code, 0, "{:?}", installed.stderr);
    assert!(installed
        .stdout
        .contains(&format!("imported save content/{save_location}")));
    assert!(installed
        .stdout
        .contains(&"selected Outer/bin/One.exe".into()));
    assert!(!installed
        .stdout
        .iter()
        .any(|line| line.contains("not-a-candidate.exe")));
    assert!(refused("zip-play", &[&first], &[]).contains("no trusted execution"));
    assert_eq!(count(&parent, "zip-install-"), 1);
    assert_eq!(snapshot(&stage), staged);

    let inventory = |path: &Path| -> BTreeMap<_, _> {
        snapshot(path)
            .into_iter()
            .map(|(entry, file)| {
                (
                    entry.strip_prefix(path).unwrap().to_path_buf(),
                    file.map(|(_, _, bytes)| bytes),
                )
            })
            .collect()
    };
    let expected_game = BTreeMap::from([
        (PathBuf::from("Outer"), None),
        (PathBuf::from("Outer/bin"), None),
        (PathBuf::from("Outer/bin/One.exe"), Some(NOTE.to_vec())),
        (PathBuf::from("Outer/data"), None),
        (PathBuf::from("Outer/data/level.txt"), Some(LEVEL.to_vec())),
        (PathBuf::from("Outer/empty"), None),
        (PathBuf::from("Outer/Thumbs.db"), Some(NOTE.to_vec())),
    ]);
    let mut expected = expected_game.clone();
    expected.extend([
        (PathBuf::from("Outer/Profile"), None),
        (PathBuf::from(save_location), None),
        (PathBuf::from(format!("{save_location}/Empty")), None),
        (
            PathBuf::from(format!("{save_location}/Slot.dat")),
            Some(FIRST_SAVE.to_vec()),
        ),
        (
            PathBuf::from(format!("{save_location}/zero.dat")),
            Some(Vec::new()),
        ),
        (
            PathBuf::from(format!("{save_location}/Thumbs.db")),
            Some(NOTE.to_vec()),
        ),
        (
            PathBuf::from(format!("{save_location}/not-a-candidate.exe")),
            Some(NOTE.to_vec()),
        ),
    ]);
    assert_eq!(inventory(&first.join("content")), expected);
    assert_eq!(fs::read(first.join("archive.zip")).unwrap(), original);
    assert_eq!(
        fs::read(first.join("save-archive.zip")).unwrap(),
        fs::read(&archive).unwrap()
    );
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(first.join("zip-install-v1.json")).unwrap()).unwrap();
    assert_eq!(receipt["archive_sha256"], sha256_hex(&original));
    assert_eq!(
        receipt["save_import"]["imported"]["archive_sha256"],
        sha256_hex(&fs::read(&archive).unwrap())
    );
    assert_eq!(
        receipt["save_import"]["imported"]["destination"],
        save_location
    );

    // A genuine completed receipt binds both exact archive digests and the
    // destination. Newer live save bytes in the old installation stay there.
    fs::write(
        first.join("content").join(save_location).join("Slot.dat"),
        SECOND_SAVE,
    )
    .unwrap();
    let old_before = snapshot(&first);
    let nested = first.join(format!("zip-install-{}", ulid::Ulid::new()));
    assert!(refused("zip-reinstall-plan", &[&game, &nested], &choice)
        .contains("outside previous installations"));
    let matching = new_child();
    let history = [
        "--history",
        archive.to_str().unwrap(),
        first.to_str().unwrap(),
    ];
    let preview = plan(&game, &matching, &history);
    assert!(preview.contains(&format!("save destination content/{save_location}")));
    assert!(preview.contains(&"save destination chosen by checked local history".into()));
    let matching_digest = confirmation(&preview);
    assert!(refused(
        "zip-reinstall-plan",
        &[&different_game, &matching],
        &history
    )
    .contains("does not match both"));
    assert!(refused(
        "zip-reinstall-plan",
        &[&game, &matching],
        &[
            "--history",
            changed_archive.to_str().unwrap(),
            first.to_str().unwrap()
        ]
    )
    .contains("does not match both"));
    assert!(refusal(&game, &matching, &matching_digest, &choice).contains("plan changed"));
    let installed = invoke(&game, &matching, &matching_digest, &history, false);
    assert_eq!(installed.code, 0, "{:?}", installed.stderr);
    assert_eq!(inventory(&matching.join("content")), expected);
    let restored = fs::read(
        matching
            .join("content")
            .join(save_location)
            .join("Slot.dat"),
    )
    .unwrap();
    assert_eq!(restored, FIRST_SAVE);
    evidence(&format!(
        "save-only readback bytes={} hex={} sha256={}",
        restored.len(),
        restored
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(""),
        sha256_hex(&restored)
    ));
    assert!(refusal(&game, &first, &digest, &choice).contains("already exists"));
    assert_eq!(snapshot(&first), old_before);

    // Existing paths (including empty directories, implicit parents, case
    // aliases and normally filtered files) refuse without starting a stage.
    let conflict = inputs.join("conflict.zip");
    fs::write(
        &conflict,
        generated_zip(&[
            ("Outer/bin/One.exe", NOTE),
            ("Outer/Profile/Slot/Slot.dat", SECOND_SAVE),
            ("Outer/Empty/", b""),
            ("Outer/Thumbs.db", NOTE),
        ]),
    )
    .unwrap();
    let conflict_target = new_child();
    let before_collision = snapshot(&parent);
    for path in [
        save_location,
        "outer/profile/slot",
        "Outer/Profile",
        "Outer/Empty",
        "Outer/Thumbs.db",
    ] {
        assert!(refused(
            "zip-reinstall-plan",
            &[&conflict, &conflict_target],
            &["--save", archive.to_str().unwrap(), path]
        )
        .contains("already supplies"));
    }
    assert!(refused(
        "zip-reinstall-plan",
        &[&conflict, &conflict_target],
        &[
            "--save",
            archive.to_str().unwrap(),
            "Outer/bin/One.exe/child"
        ]
    )
    .contains("file above"));
    assert!(refused(
        "zip-reinstall-plan",
        &[&conflict, &conflict_target],
        &["--save", archive.to_str().unwrap(), "outer/Other"]
    )
    .contains("case-insensitive collision"));
    assert!(
        refusal(&conflict, &conflict_target, &matching_digest, &choice)
            .contains("already supplies")
    );
    assert_eq!(snapshot(&parent), before_collision);
    let conflict_before = snapshot(&inputs);
    let skip = ["--without-save"];
    let preview = plan(&conflict, &conflict_target, &skip);
    assert!(preview.contains(&"install without importing a save".into()));
    let skipped = invoke(
        &conflict,
        &conflict_target,
        &confirmation(&preview),
        &skip,
        false,
    );
    assert_eq!(skipped.code, 0, "{:?}", skipped.stderr);
    assert!(skipped
        .stdout
        .contains(&"installed without importing a save".into()));
    assert_eq!(
        fs::read(
            conflict_target
                .join("content")
                .join(save_location)
                .join("Slot.dat")
        )
        .unwrap(),
        SECOND_SAVE
    );
    assert!(!conflict_target
        .join("save-archive.zip")
        .try_exists()
        .unwrap());
    assert!(refused(
        "zip-reinstall-plan",
        &[&game, &new_child()],
        &[
            "--history",
            archive.to_str().unwrap(),
            conflict_target.to_str().unwrap()
        ]
    )
    .contains("no completed save import"));
    let no_save = new_child();
    let skipped = invoke(
        &game,
        &no_save,
        &confirmation(&plan(&game, &no_save, &skip)),
        &skip,
        false,
    );
    assert_eq!(skipped.code, 0, "{:?}", skipped.stderr);
    assert_eq!(inventory(&no_save.join("content")), expected_game);
    assert_eq!(count(&parent, "zip-install-"), 4);
    assert_eq!(count(&parent, "stage-zip-install-"), 1);
    assert_eq!(snapshot(&stage), staged);
    assert_eq!(snapshot(&first), old_before);
    assert_eq!(snapshot(&owned), source_before);
    assert_eq!(snapshot(&inputs), conflict_before);
}

#[test]
fn prepare_archive_uses_the_ordinary_install_receipt_and_held_generated_session() {
    use super::flow::install_play::prepare_archive::{
        generated_command, Checkpoint, GeneratedSession,
    };
    use super::private;
    use super::reinstall_archive::{self, Payload};
    use super::uninstall_guard::Session;
    use super::windows_files::{read_open_regular, AnchoredDir};

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let temp = TempDir::new().unwrap();
    let root = exact(temp.path());
    let parent = root.join("installs");
    fs::create_dir(&parent).unwrap();
    let source = root.join("game.zip");
    let original = generated_zip(&[
        ("bin/game.exe", b"inert generated game"),
        ("saves/Slot.dat", FIRST_SAVE),
        ("saves/empty/", b""),
        ("data/level.txt", LEVEL),
    ]);
    fs::write(&source, &original).unwrap();
    let hash = sha256_hex(&original);
    let installed = run(
        &[
            OsStr::new("zip-install"),
            source.as_os_str(),
            OsStr::new(&hash),
            parent.as_os_str(),
        ],
        false,
    );
    assert_eq!(installed.code, 0, "{:?}", installed.stderr);
    let child = PathBuf::from(installed.stdout[0].strip_prefix("installation ").unwrap());
    let output = child.join("archives");
    let owned = AnchoredDir::open(&child).unwrap();
    // This sibling is outside the game's content, and is never written by prepare.
    let external = private::create(&owned, "external").unwrap();
    private::write_file(&external, "Outside.dat", SECOND_SAVE).unwrap();
    drop(external);
    let receipt_path = child.join("zip-install-v1.json");
    let receipt = private::open_file(&owned, "zip-install-v1.json").unwrap();
    let (install_fingerprint, _) = read_open_regular(&receipt).unwrap();
    drop(receipt);
    let pristine = snapshot(&child);
    let source_before = fs::read(&source).unwrap();

    // The ordinary built command is isolated in a job and always fails closed
    // because this install system has no compatible real session fence.
    assert!(refused(
        "zip-prepare-uninstall-archive",
        &[&child],
        &["game-and-save", "normal.zip", "--no-save"]
    )
    .contains("no trusted ZIP installation session fence"));
    assert_eq!(snapshot(&child), pristine);
    let session = Mutex::new(GeneratedSession::new(Session::Pending));
    let gate = session.lock().unwrap();
    let prepare = |mode, name, choice: &[&str]| {
        generated_command(&child, mode, name, choice, &gate, |_, _| Ok(()))
    };
    assert!(prepare("game-and-save", "pending.zip", &["--no-save"]).is_err());
    gate.set(Session::Unverified);
    assert!(prepare("game-and-save", "uncertain.zip", &["--no-save"]).is_err());
    gate.set(Session::Idle(1));
    for (mode, choice) in [
        ("", vec!["--no-save"]),
        ("game-and-save", vec![]),
        ("save-only", vec!["--no-save"]),
        ("game-and-save", vec!["--save", "content/SAVES"]),
        ("game-and-save", vec!["--save", "content/../external"]),
        ("game-and-save", vec!["--save", "C:/outside"]),
    ] {
        assert!(prepare(mode, "bad.zip", &choice).is_err());
    }
    assert_eq!(snapshot(&child), pristine);

    for (name, mode, choice, payload_path, expected) in [
        (
            "full.zip",
            "game-and-save",
            vec!["--save", "content/saves"],
            "game/saves/Slot.dat",
            FIRST_SAVE,
        ),
        (
            "only.zip",
            "save-only",
            vec!["--save", "external"],
            "save/Outside.dat",
            SECOND_SAVE,
        ),
        (
            "no-save.zip",
            "game-and-save",
            vec!["--no-save"],
            "game/data/level.txt",
            LEVEL,
        ),
    ] {
        generated_command(&child, mode, name, &choice, &gate, |phase, _| {
            if matches!(
                phase,
                Checkpoint::BeforePersist
                    | Checkpoint::BeforeReadback
                    | Checkpoint::BeforeFinalRecheck
            ) {
                // The guard has reopened and holds the final exact archive across
                // durable receipt write AND readback. A competing write cannot open.
                assert!(OpenOptions::new()
                    .write(true)
                    .open(output.join(name))
                    .is_err());
                assert!(OpenOptions::new().write(true).open(&receipt_path).is_err());
            }
            Ok(())
        })
        .unwrap();
        let archive = fs::read(output.join(name)).unwrap();
        let verified = reinstall_archive::read(&archive).unwrap();
        assert_eq!(
            verified.payload().get(payload_path),
            Some(&Payload::File(expected.to_vec()))
        );
        assert_eq!(
            verified.payload().contains_key("game"),
            mode == "game-and-save"
        );
        let dir = private::open_directory(&owned, "archives").unwrap();
        let actual = read_open_regular(&private::open_file(&dir, name).unwrap())
            .unwrap()
            .0;
        let records: Vec<serde_json::Value> = names(&output)
            .iter()
            .filter(|n| n.starts_with("prepare-"))
            .map(|n| serde_json::from_slice(&fs::read(output.join(n)).unwrap()).unwrap())
            .filter(|value: &serde_json::Value| value["archive_name"] == name)
            .collect();
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record["version"], 2);
        assert_eq!(record["completed"], false);
        assert_eq!(record["idle_generation"], 1);
        assert_eq!(
            record["output"],
            serde_json::to_value(dir.identity).unwrap()
        );
        assert_eq!(record["archive"], serde_json::to_value(actual).unwrap());
        assert_eq!(
            record["installation"],
            serde_json::to_value(&install_fingerprint).unwrap()
        );
        assert_eq!(record["mode"], mode.replace('-', "_"));
        assert_eq!(record["original"]["sha256"], hash);
        let operation = record["operation"].as_str().unwrap();
        assert!(ulid::Ulid::from_string(operation).is_ok());
        let pending = private::open_file(&dir, &format!("prepare-{operation}.json")).unwrap();
        let (pending_fingerprint, pending_bytes) = read_open_regular(&pending).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&pending_bytes).unwrap(),
            *record
        );
        let completion: serde_json::Value = serde_json::from_slice(
            &fs::read(output.join(format!("complete-{operation}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(
            completion,
            serde_json::json!({
                "version": 2,
                "completed": true,
                "operation": operation,
                "pending": pending_fingerprint,
            })
        );
        assert!(!output
            .join(format!("stage-complete-{operation}.json"))
            .exists());
        match name {
            "full.zip" => assert_eq!(record["save"]["inside"]["path"], "game/saves"),
            "only.zip" => assert_eq!(record["save"]["outside"]["path"], "external"),
            _ => assert_eq!(record["save"], "confirmed_none"),
        }
        if name == "full.zip" {
            // An old-format receipt with real captured evidence has no
            // completion. Preserve it as history across subsequent prepares.
            let legacy_operation = ulid::Ulid::new().to_string();
            let mut legacy = record.clone();
            legacy["operation"] = serde_json::json!(legacy_operation);
            legacy["version"] = serde_json::json!(1);
            let fields = legacy.as_object_mut().unwrap();
            fields.remove("completed");
            fields.remove("idle_generation");
            fields.remove("output");
            private::write_file(
                &dir,
                &format!("prepare-{legacy_operation}.json"),
                &serde_json::to_vec(&legacy).unwrap(),
            )
            .unwrap();
            assert!(!output
                .join(format!("complete-{legacy_operation}.json"))
                .exists());
        }
        evidence(&format!(
            "prepared generated archive {name}: sha256={} payload={}",
            sha256_hex(&archive),
            expected
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join("")
        ));
    }
    assert_eq!(count(&output, "complete-"), 3);
    let prior = snapshot(&output);
    assert!(prepare("game-and-save", "full.zip", &["--no-save"]).is_err());
    assert_eq!(snapshot(&output), prior);

    // A session generation change after publication leaves the archive but
    // no new receipt and no successful result.
    let error = generated_command(
        &child,
        "save-only",
        "changed.zip",
        &["--save", "content/saves"],
        &gate,
        |phase, _| {
            if phase == Checkpoint::Published {
                gate.set(Session::Idle(2));
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("incomplete"));
    assert!(output.join("changed.zip").is_file());
    assert_eq!(count(&output, "prepare-"), 4);
    assert_eq!(count(&output, "complete-"), 3);

    // A real create-only receipt collision, then an actual readback mismatch.
    let mut collision = None;
    let error = generated_command(
        &child,
        "game-and-save",
        "persist-fail.zip",
        &["--no-save"],
        &gate,
        |phase, name| {
            if phase == Checkpoint::BeforePersist {
                let dir = private::open_directory(&owned, "archives")?;
                private::write_file(&dir, name, b"prior generated receipt")?;
                collision = Some(output.join(name));
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("incomplete"));
    assert_eq!(
        fs::read(collision.unwrap()).unwrap(),
        b"prior generated receipt"
    );
    let mut corrupt = None;
    let error = generated_command(
        &child,
        "save-only",
        "readback-fail.zip",
        &["--save", "content/saves"],
        &gate,
        |phase, name| {
            if phase == Checkpoint::BeforeReadback {
                let path = output.join(name);
                fs::write(&path, b"changed generated receipt")?;
                corrupt = Some(path);
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("receipt readback differs"));
    assert_eq!(
        fs::read(corrupt.unwrap()).unwrap(),
        b"changed generated receipt"
    );
    assert_eq!(count(&output, "complete-"), 3);

    // The pending record and synced completion stage exist before the final
    // authority check. Neither an interrupted callback nor a changed idle
    // generation may publish the stage. A collision must retain its bytes.
    for (mode, choice) in [
        ("game-and-save", ["--save", "content/saves"]),
        ("save-only", ["--save", "external"]),
    ] {
        for failure in ["final-recheck", "interrupted", "completion-collision"] {
            let archive_name = format!("{mode}-{failure}.zip");
            let mut record_names = None;
            let error = generated_command(
                &child,
                mode,
                &archive_name,
                &choice,
                &gate,
                |phase, name| {
                    if phase == Checkpoint::BeforeFinalRecheck {
                        let operation = name
                            .strip_prefix("complete-")
                            .unwrap()
                            .strip_suffix(".json")
                            .unwrap();
                        let pending_name = format!("prepare-{operation}.json");
                        let stage_name = format!("stage-complete-{operation}.json");
                        let pending: serde_json::Value =
                            serde_json::from_slice(&fs::read(output.join(&pending_name))?)?;
                        assert_eq!(pending["completed"], false);
                        assert_eq!(pending["archive_name"], archive_name);
                        assert!(output.join(&stage_name).is_file());
                        assert!(OpenOptions::new()
                            .write(true)
                            .open(output.join(&pending_name))
                            .is_err());
                        assert!(OpenOptions::new()
                            .write(true)
                            .open(output.join(&stage_name))
                            .is_err());
                        record_names = Some((pending_name, stage_name, name.to_owned()));
                        match failure {
                            "final-recheck" => gate.set(Session::Pending),
                            "interrupted" => return Err("interrupted before completion".into()),
                            "completion-collision" => {
                                let dir = private::open_directory(&owned, "archives")?;
                                private::write_file(&dir, name, b"prior completion-name occupant")?;
                            }
                            _ => unreachable!(),
                        }
                    }
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(error.to_string().contains("incomplete"));
            let (pending, stage, completion) = record_names.unwrap();
            assert!(output.join(pending).is_file());
            assert!(output.join(stage).is_file());
            if failure == "completion-collision" {
                assert_eq!(
                    fs::read(output.join(completion)).unwrap(),
                    b"prior completion-name occupant"
                );
            } else {
                assert!(!output.join(completion).exists());
            }
            assert!(reinstall_archive::read(&fs::read(output.join(archive_name)).unwrap()).is_ok());
            gate.set(Session::Idle(2));
        }
    }
    for name in ["changed.zip", "persist-fail.zip", "readback-fail.zip"] {
        assert!(reinstall_archive::read(&fs::read(output.join(name)).unwrap()).is_ok());
    }
    let after = snapshot(&output);
    for (path, contents) in prior {
        assert_eq!(after.get(&path), Some(&contents));
    }
    let mut final_install = snapshot(&child);
    final_install.retain(|p, _| !p.starts_with(&output) || p == &output);
    assert_eq!(final_install, pristine);
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert_eq!(
        fs::read(receipt_path).unwrap(),
        pristine[&child.join("zip-install-v1.json")]
            .as_ref()
            .unwrap()
            .2
    );
}

#[test]
fn reinstall_suggestion_reopens_completed_save_history_without_writes() {
    use super::flow::install_play::{
        install,
        prepare_archive::{
            generated_command,
            reinstall_suggestion::{suggest, Destination, HistoryStatus},
            Checkpoint, GeneratedSession,
        },
    };
    use super::private;
    use super::uninstall_guard::Session;
    use super::windows_files::AnchoredDir;

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let temp = TempDir::new().unwrap();
    let root = exact(temp.path());
    let parent = root.join("installs");
    fs::create_dir(&parent).unwrap();
    let source = root.join("original.zip");
    let original = generated_zip(&[
        ("Outer/bin/game.exe", b"inert generated game"),
        ("readme.txt", NOTE),
    ]);
    fs::write(&source, &original).unwrap();
    let child = install(&source, &sha256_hex(&original), &parent).unwrap();
    let content = child.join("content");
    let output = child.join("archives");
    let save = content.join("Outer").join("Saves");
    fs::create_dir(&save).unwrap();
    fs::write(save.join("Slot.dat"), FIRST_SAVE).unwrap();
    let session = Mutex::new(GeneratedSession::new(Session::Idle(1)));
    let gate = session.lock().unwrap();
    let read = || {
        let before = snapshot(&root);
        let result = suggest(&child, &source);
        assert_eq!(
            snapshot(&root),
            before,
            "suggestion modified generated inputs"
        );
        result
    };
    let prepare = |mode, name, path| {
        generated_command(&child, mode, name, &["--save", path], &gate, |_, _| Ok(())).unwrap();
    };
    assert!(read().unwrap().is_none());
    prepare("game-and-save", "full.zip", "content/Outer/Saves");
    let mut pending_name = String::new();
    assert!(generated_command(
        &child,
        "save-only",
        "unfinished.zip",
        &["--save", "content/Outer/Saves"],
        &gate,
        |phase, name| {
            if phase == Checkpoint::BeforePersist {
                pending_name = name.to_owned();
            }
            if phase == Checkpoint::BeforeFinalRecheck {
                return Err("generated interruption before completion".into());
            }
            Ok(())
        },
    )
    .is_err());
    assert!(output.join("unfinished.zip").is_file());
    assert!(output.join(&pending_name).is_file());
    assert!(read().unwrap().is_none());

    // A legacy record with a readable ZIP remains historical, even if a
    // final-name completion is present and points at its actual fingerprint.
    let owned = AnchoredDir::open(&child).unwrap();
    let archives = private::open_directory(&owned, "archives").unwrap();
    let operation = ulid::Ulid::new().to_string();
    let mut legacy: serde_json::Value =
        serde_json::from_slice(&fs::read(output.join(&pending_name)).unwrap()).unwrap();
    legacy["version"] = serde_json::json!(1);
    legacy["operation"] = serde_json::json!(operation);
    let fields = legacy.as_object_mut().unwrap();
    fields.remove("completed");
    fields.remove("idle_generation");
    fields.remove("output");
    let legacy_pin = private::write_file(
        &archives,
        &format!("prepare-{operation}.json"),
        &serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();
    private::write_file(
        &archives,
        &format!("complete-{operation}.json"),
        format!(
            r#"{{"version":2,"completed":true,"operation":"{operation}","pending":{}}}"#,
            serde_json::to_string(&legacy_pin).unwrap()
        )
        .as_bytes(),
    )
    .unwrap();
    assert!(read().unwrap().is_none());

    // Ensure the known incomplete attempt is strictly older than the first
    // completed candidate even on a millisecond-resolution clock.
    let incomplete_time = ulid::Ulid::from_string(
        pending_name
            .strip_prefix("prepare-")
            .unwrap()
            .strip_suffix(".json")
            .unwrap(),
    )
    .unwrap()
    .timestamp_ms();
    for _ in 0..100 {
        if ulid::Ulid::new().timestamp_ms() > incomplete_time {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(ulid::Ulid::new().timestamp_ms() > incomplete_time);
    prepare("save-only", "z-first.zip", "content/Outer/Saves");
    let first = read().unwrap().unwrap();
    assert_eq!(first.archive_name, "z-first.zip");
    assert!(first.history.permits_default());
    assert_eq!(
        first.destination,
        Destination::InsideContent("Outer/Saves".into())
    );
    assert_eq!(read().unwrap().unwrap(), first);
    let first_time = ulid::Ulid::from_string(&first.operation)
        .unwrap()
        .timestamp_ms();
    // The recorded time has millisecond precision. Distinct operation times
    // are needed for the newest eligible test; random ULID suffixes cannot order it.
    for _ in 0..100 {
        if ulid::Ulid::new().timestamp_ms() > first_time {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(ulid::Ulid::new().timestamp_ms() > first_time);
    fs::write(save.join("Slot.dat"), SECOND_SAVE).unwrap();
    gate.set(Session::Idle(2));
    prepare("save-only", "a-later.zip", "content/Outer/Saves");
    let later = read().unwrap().unwrap();
    assert_eq!(later.archive_name, "a-later.zip");
    assert!(later.history.permits_default());
    assert_eq!(later.destination, first.destination);
    assert_eq!(
        later.archive.sha256,
        sha256_hex(&fs::read(output.join("a-later.zip")).unwrap())
    );
    assert_eq!(read().unwrap().unwrap(), later);

    // The old candidate remains independently verified, but its default
    // eligibility distinguishes missing publication/metadata from a bound
    // newer completion whose archive cannot be used. Equality after clearing
    // the diagnostic checks all original candidate fields and receipt pins.
    let assert_fallback = |newer_unavailable, ordering_uncertain| {
        let mut fallback = read().unwrap().unwrap();
        assert_eq!(
            fallback.history,
            HistoryStatus {
                newer_unavailable,
                ordering_uncertain,
            }
        );
        assert!(!fallback.history.permits_default());
        fallback.history = HistoryStatus::default();
        assert_eq!(fallback, first);
    };
    let completion = output.join(format!("complete-{}.json", later.operation));
    let moved_completion = output.join("moved-completion.json");
    fs::rename(&completion, &moved_completion).unwrap();
    assert_fallback(false, true);
    fs::rename(&moved_completion, &completion).unwrap();
    let pending = output.join(format!("prepare-{}.json", later.operation));
    let archive = output.join("a-later.zip");
    for (path, newer) in [(&completion, false), (&pending, false), (&archive, true)] {
        let bytes = fs::read(path).unwrap();
        fs::write(path, b"generated corrupt bytes").unwrap();
        assert_fallback(newer, !newer);
        fs::write(path, bytes).unwrap();
        assert_eq!(read().unwrap().unwrap(), later);
    }
    // A transient sharing violation also leaves a verified older option.
    // The generated fixture's writer is held without changing any bytes.
    {
        let _writer = OpenOptions::new()
            .write(true)
            .share_mode(7)
            .open(&archive)
            .unwrap();
        assert_fallback(true, false);
    }
    assert_eq!(read().unwrap().unwrap(), later);
    let stage_name = format!("stage-complete-{}.json", later.operation);
    private::write_file(&archives, &stage_name, &fs::read(&completion).unwrap()).unwrap();
    assert_fallback(false, true);
    fs::rename(output.join(stage_name), output.join("moved-stage.json")).unwrap();
    assert_eq!(read().unwrap().unwrap(), later);
    let moved_archive = output.join("moved-save.zip");
    fs::rename(&archive, &moved_archive).unwrap();
    assert_fallback(true, false);
    // Even equal bytes at a new identity are insufficient.
    private::write_file(&archives, "a-later.zip", &fs::read(&moved_archive).unwrap()).unwrap();
    assert_fallback(true, false);
    fs::rename(&archive, output.join("replacement-save.zip")).unwrap();
    fs::rename(&moved_archive, &archive).unwrap();
    assert_eq!(read().unwrap().unwrap(), later);

    // A present but unavailable older archive does not disqualify the clean
    // later candidate when its recorded scope and order are established.
    let older_archive = output.join("z-first.zip");
    let moved_older = output.join("moved-older.zip");
    fs::rename(&older_archive, &moved_older).unwrap();
    assert_eq!(read().unwrap().unwrap(), later);
    fs::rename(&moved_older, &older_archive).unwrap();

    // Same recorded millisecond with a different suffix is ambiguous. Build
    // a generated receipt pair from the later archive's exact writer schema,
    // keeping its identity distinct from the first archive's.
    let tied_operation = ulid::Ulid::from_parts(first_time, 0);
    let tied_operation = if tied_operation.to_string() == first.operation {
        ulid::Ulid::from_parts(first_time, 1)
    } else {
        tied_operation
    };
    let tied_pending_name = format!("prepare-{tied_operation}.json");
    let tied_completion_name = format!("complete-{tied_operation}.json");
    let tied_bytes = fs::read_to_string(&pending)
        .unwrap()
        .replace(&later.operation, &tied_operation.to_string());
    let moved_pending = output.join("moved-pending.json");
    fs::rename(&pending, &moved_pending).unwrap();
    fs::rename(&completion, &moved_completion).unwrap();
    let tied_pin =
        private::write_file(&archives, &tied_pending_name, tied_bytes.as_bytes()).unwrap();
    private::write_file(
        &archives,
        &tied_completion_name,
        format!(
            r#"{{"version":2,"completed":true,"operation":"{tied_operation}","pending":{}}}"#,
            serde_json::to_string(&tied_pin).unwrap()
        )
        .as_bytes(),
    )
    .unwrap();
    assert!(read()
        .unwrap_err()
        .to_string()
        .contains("latest operation time"));
    fs::rename(&archive, &moved_archive).unwrap();
    assert_fallback(false, true);
    fs::rename(&moved_archive, &archive).unwrap();
    fs::rename(
        output.join(tied_pending_name),
        output.join("tied-pending.json"),
    )
    .unwrap();
    fs::rename(
        output.join(tied_completion_name),
        output.join("tied-completion.json"),
    )
    .unwrap();
    fs::rename(&moved_pending, &pending).unwrap();
    fs::rename(&moved_completion, &completion).unwrap();
    assert_eq!(read().unwrap().unwrap(), later);

    // A newer game-and-save record is outside the save-only suggestion,
    // including when its archive is unavailable.
    prepare("game-and-save", "newer-full.zip", "content/Outer/Saves");
    fs::rename(output.join("newer-full.zip"), output.join("moved-full.zip")).unwrap();
    assert_eq!(read().unwrap().unwrap(), later);

    // Canonical receipt names alone do not establish relevant history or a
    // newer recorded time. An unsupported schema with such a name is unknown.
    let unknown = ulid::Ulid::from_parts(first_time.saturating_sub(1), 0);
    let unknown_name = format!("prepare-{unknown}.json");
    private::write_file(&archives, &unknown_name, br#"{"version":99}"#).unwrap();
    let mut uncertain = read().unwrap().unwrap();
    assert_eq!(
        uncertain.history,
        HistoryStatus {
            newer_unavailable: false,
            ordering_uncertain: true
        }
    );
    assert!(!uncertain.history.permits_default());
    uncertain.history = HistoryStatus::default();
    assert_eq!(uncertain, later);
    fs::rename(
        output.join(unknown_name),
        output.join("unknown-schema.json"),
    )
    .unwrap();

    // Same original bytes at a different source, or a changed private
    // original copy, cannot establish the installation's original evidence.
    let other = root.join("other.zip");
    fs::write(&other, &original).unwrap();
    let before = snapshot(&root);
    assert!(suggest(&child, &other).is_err());
    assert_eq!(snapshot(&root), before);
    fs::write(child.join("archive.zip"), b"changed original copy").unwrap();
    assert!(read().is_err());
    fs::write(child.join("archive.zip"), &original).unwrap();
    assert_eq!(read().unwrap().unwrap(), later);
    let moved_save = content.join("Outer").join("Moved");
    fs::rename(&save, &moved_save).unwrap();
    assert!(read().is_err());
    fs::rename(&moved_save, &save).unwrap();
    assert_eq!(read().unwrap().unwrap(), later);

    // Exact current-format history from a different ordinary installation
    // must not warn about this installation, even when its archive is absent.
    let unrelated = install(&source, &sha256_hex(&original), &parent).unwrap();
    let unrelated_save = unrelated.join("content/Outer/Saves");
    fs::create_dir(&unrelated_save).unwrap();
    fs::write(unrelated_save.join("Slot.dat"), FIRST_SAVE).unwrap();
    generated_command(
        &unrelated,
        "save-only",
        "unrelated.zip",
        &["--save", "content/Outer/Saves"],
        &gate,
        |_, _| Ok(()),
    )
    .unwrap();
    let before = snapshot(&root);
    let unrelated_suggestion = suggest(&unrelated, &source).unwrap().unwrap();
    assert_eq!(snapshot(&root), before);
    for prefix in ["prepare", "complete"] {
        let name = format!("{prefix}-{}.json", unrelated_suggestion.operation);
        fs::rename(unrelated.join("archives").join(&name), output.join(&name)).unwrap();
    }
    assert_eq!(read().unwrap().unwrap(), later);

    // A second confirmed save scope is ambiguous, even in the same game.
    let other_save = content.join("Other");
    fs::create_dir(&other_save).unwrap();
    fs::write(other_save.join("Slot.dat"), FIRST_SAVE).unwrap();
    assert!(
        ulid::Ulid::new().timestamp_ms()
            > ulid::Ulid::from_string(&later.operation)
                .unwrap()
                .timestamp_ms()
    );
    prepare("save-only", "conflicting.zip", "content/Other");
    assert!(read()
        .unwrap_err()
        .to_string()
        .contains("conflicting save selections"));
    fs::rename(
        output.join("conflicting.zip"),
        output.join("moved-conflicting.zip"),
    )
    .unwrap();
    let mut uncertain = read().unwrap().unwrap();
    assert_eq!(
        uncertain.history,
        HistoryStatus {
            newer_unavailable: true,
            ordering_uncertain: true
        }
    );
    assert!(!uncertain.history.permits_default());
    uncertain.history = HistoryStatus::default();
    assert_eq!(uncertain, later);

    // Moving the whole private history to another ordinary install of the
    // same original preserves its files and output ID, but not its owner.
    drop((archives, owned));
    let second = install(&source, &sha256_hex(&original), &parent).unwrap();
    let second_output = second.join("archives");
    let reserved = second.join("reserved-archives");
    fs::rename(&second_output, &reserved).unwrap();
    fs::rename(&output, &second_output).unwrap();
    let before = snapshot(&root);
    assert!(suggest(&second, &source).unwrap().is_none());
    assert_eq!(snapshot(&root), before);
    fs::rename(&second_output, &output).unwrap();
    fs::rename(&reserved, &second_output).unwrap();
    evidence("reinstall suggestion: verified fallback discloses unavailable newer history and uncertainty; clean history allows default; generated inputs unchanged");
}

#[test]
fn reinstall_suggestion_checks_destination_and_proves_external_preservation() {
    use super::flow::install_play::{
        install,
        prepare_archive::{
            generated_command,
            reinstall_suggestion::{suggest, Destination},
            GeneratedSession,
        },
    };
    use super::private;
    use super::uninstall_guard::Session;
    use super::windows_files::AnchoredDir;

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let temp = TempDir::new().unwrap();
    let root = exact(temp.path());
    let parent = root.join("installs");
    fs::create_dir(&parent).unwrap();
    let source = root.join("game.zip");
    let original = generated_zip(&[
        ("bin/game.exe", b"inert game"),
        ("saves/default.dat", FIRST_SAVE),
    ]);
    fs::write(&source, &original).unwrap();
    let session = Mutex::new(GeneratedSession::new(Session::Idle(1)));
    let gate = session.lock().unwrap();
    let setup = || install(&source, &sha256_hex(&original), &parent).unwrap();
    let prepare = |child: &Path, name, path| {
        generated_command(
            child,
            "save-only",
            name,
            &["--save", path],
            &gate,
            |_, _| Ok(()),
        )
        .unwrap();
    };
    let read = |child: &Path| {
        let before = snapshot(&root);
        let result = suggest(child, &source);
        assert_eq!(snapshot(&root), before);
        result
    };
    let collision = setup();
    prepare(&collision, "inside.zip", "content/saves");
    assert!(read(&collision)
        .unwrap_err()
        .to_string()
        .contains("already supplies"));

    // Ordinary installation flattens a sole wrapper. The existing original
    // ZIP reinstall instead preserves literal names. There is no recorded
    // correspondence from the captured save path to that other layout.
    let wrapped_source = root.join("wrapped.zip");
    let wrapped = generated_zip(&[("Wrapper/bin/game.exe", b"inert wrapped game")]);
    fs::write(&wrapped_source, &wrapped).unwrap();
    let flattened = install(&wrapped_source, &sha256_hex(&wrapped), &parent).unwrap();
    let flattened_save = flattened.join("content").join("Saves");
    fs::create_dir(&flattened_save).unwrap();
    fs::write(flattened_save.join("Slot.dat"), FIRST_SAVE).unwrap();
    prepare(&flattened, "flattened.zip", "content/Saves");
    let before = snapshot(&root);
    assert!(suggest(&flattened, &wrapped_source)
        .unwrap_err()
        .to_string()
        .contains("no durable save path mapping"));
    assert_eq!(snapshot(&root), before);

    let outside = setup();
    let owned = AnchoredDir::open(&outside).unwrap();
    let external = private::create(&owned, "external").unwrap();
    let selected = private::create(&external, "Profiles").unwrap();
    private::write_file(&selected, "Slot.dat", SECOND_SAVE).unwrap();
    drop((selected, external, owned));
    assert!(read(&outside).unwrap().is_none());
    prepare(&outside, "outside.zip", "external/Profiles");
    let preserved = read(&outside).unwrap().unwrap();
    assert!(preserved.history.permits_default());
    assert_eq!(
        preserved.destination,
        Destination::ExistingExternal("external/Profiles".into())
    );
    assert_eq!(read(&outside).unwrap().unwrap(), preserved);
    let live = outside.join("external").join("Profiles");
    fs::write(live.join("Slot.dat"), FIRST_SAVE).unwrap();
    assert!(read(&outside).is_err());
    fs::write(live.join("Slot.dat"), SECOND_SAVE).unwrap();
    assert_eq!(read(&outside).unwrap().unwrap(), preserved);
    let moved = outside.join("external").join("Moved");
    fs::rename(&live, &moved).unwrap();
    assert!(read(&outside).is_err());
    fs::rename(&moved, &live).unwrap();
    assert_eq!(read(&outside).unwrap().unwrap(), preserved);
    evidence("reinstall suggestion: original payload collision refused; matching external identity and payload need no import; changed or missing external stays unknown");
}

#[test]
fn export_completed_archives_copies_exact_bytes_with_no_new_authority() {
    use super::flow::install_play::{
        install,
        prepare_archive::{
            archive_export::{export, generated_export, plan, ExportCheckpoint},
            generated_command, Checkpoint, GeneratedSession,
        },
    };
    use super::uninstall_guard::Session;
    use super::windows_files::{read_open_regular, AnchoredDir};

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let temp = TempDir::new().unwrap();
    let root = exact(temp.path());
    let parent = root.join("installs");
    let destination = root.join("exports");
    fs::create_dir(&parent).unwrap();
    fs::create_dir(&destination).unwrap();
    let original_path = root.join("source.zip");
    let original = generated_zip(&[
        ("bin/game.exe", b"generated inert program"),
        ("saves/Slot.dat", FIRST_SAVE),
    ]);
    fs::write(&original_path, &original).unwrap();
    let child = install(&original_path, &sha256_hex(&original), &parent).unwrap();
    let archives = child.join("archives");
    let session = Mutex::new(GeneratedSession::new(Session::Idle(1)));
    let gate = session.lock().unwrap();
    let prepare = |mode, name, complete: bool| {
        let mut operation = None;
        let result = generated_command(
            &child,
            mode,
            name,
            &["--save", "content/saves"],
            &gate,
            |phase, receipt| {
                if phase == Checkpoint::BeforePersist {
                    operation = Some(
                        ulid::Ulid::from_string(
                            receipt
                                .strip_prefix("prepare-")
                                .unwrap()
                                .strip_suffix(".json")
                                .unwrap(),
                        )
                        .unwrap(),
                    );
                }
                if !complete && phase == Checkpoint::BeforeFinalRecheck {
                    return Err("generated interruption".into());
                }
                Ok(())
            },
        );
        assert_eq!(result.is_ok(), complete, "{result:?}");
        operation.unwrap()
    };
    let full = prepare("game-and-save", "human-full.zip", true);
    let saves = prepare("save-only", "human-saves.zip", true);
    let incomplete = prepare("save-only", "incomplete.zip", false);
    // A completed archive captures historical bytes. Changing the live save
    // afterwards must neither rewrite it nor substitute it into the copy.
    fs::write(child.join("content/saves/Slot.dat"), SECOND_SAVE).unwrap();
    let before = snapshot(&child);
    for (operation, archive_name, expected_game) in [
        (full, "human-full.zip", true),
        (saves, "human-saves.zip", false),
    ] {
        let source_path = archives.join(archive_name);
        let (source_fingerprint, source_bytes) =
            read_open_regular(&fs::File::open(&source_path).unwrap()).unwrap();
        let selected = plan(&child, operation, &destination).unwrap();
        let expected = destination.join(format!("gmm-archive-{operation}.zip"));
        assert_eq!(selected.destination(), expected);
        assert!(!expected.exists());
        let mut stage_pin = None;
        let copied = generated_export(selected, |phase, path| {
            match phase {
                ExportCheckpoint::StagePartial => {
                    assert_eq!(path.extension().unwrap(), "partial");
                    assert!(!expected.exists());
                }
                ExportCheckpoint::BeforePublish => {
                    assert_eq!(path.extension().unwrap(), "partial");
                    assert!(!expected.exists());
                    assert!(fs::rename(path, destination.join("moved-stage.partial")).is_err());
                    assert!(OpenOptions::new().write(true).open(path).is_err());
                    let (fingerprint, staged_bytes) = read_open_regular(&fs::File::open(path)?)?;
                    assert_eq!(staged_bytes, source_bytes);
                    stage_pin = Some(fingerprint);
                }
                ExportCheckpoint::Published => {
                    assert_eq!(path, expected);
                    assert!(fs::rename(&destination, root.join("moved-during-copy")).is_err());
                    assert!(fs::rename(path, destination.join("moved.zip")).is_err());
                    assert!(OpenOptions::new().write(true).open(path).is_err());
                    assert!(OpenOptions::new().write(true).open(&source_path).is_err());
                }
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(copied, expected);
        let output = AnchoredDir::open(&destination).unwrap();
        let file =
            super::private::open_file(&output, expected.file_name().unwrap().to_str().unwrap())
                .unwrap();
        let (copied_fingerprint, copied_bytes) = read_open_regular(&file).unwrap();
        assert_ne!(source_fingerprint.identity, copied_fingerprint.identity);
        assert_eq!(stage_pin.unwrap(), copied_fingerprint);
        assert_eq!(source_fingerprint.sha256, copied_fingerprint.sha256);
        assert_eq!(source_bytes, copied_bytes);
        let verified = super::reinstall_archive::read(&copied_bytes).unwrap();
        assert_eq!(verified.payload().contains_key("game"), expected_game);
        let save = if expected_game {
            "game/saves/Slot.dat"
        } else {
            "save/Slot.dat"
        };
        assert_eq!(
            verified.payload().get(save),
            Some(&super::reinstall_archive::Payload::File(
                FIRST_SAVE.to_vec()
            ))
        );
        assert!(export(plan(&child, operation, &destination).unwrap()).is_err());
        assert_eq!(fs::read(&copied).unwrap(), copied_bytes);
    }
    assert_eq!(names(&destination).len(), 2);
    assert!(plan(&child, incomplete, &destination).is_err());
    assert!(plan(&child, ulid::Ulid::new(), &destination).is_err());
    for dir in [
        &child,
        &archives,
        &child.join("content"),
        &root.join("missing"),
    ] {
        assert!(plan(&child, saves, dir).is_err());
    }
    let occupied = root.join("occupied");
    fs::create_dir(&occupied).unwrap();
    let occupied_plan = plan(&child, saves, &occupied).unwrap();
    let occupied_path = occupied_plan.destination();
    fs::write(&occupied_path, b"existing unrelated bytes").unwrap();
    assert!(export(occupied_plan).is_err());
    assert_eq!(
        fs::read(&occupied_path).unwrap(),
        b"existing unrelated bytes"
    );
    let stage = root.join("stage-zip-install-generated");
    fs::create_dir(&stage).unwrap();
    assert!(plan(&child, saves, &stage).is_err());
    let alias = root.join("alias");
    gmm_lib::core::junction::create(&alias, &destination).unwrap();
    assert!(plan(&child, saves, &alias).is_err());
    let renamed = root.join("renamed-exports");
    let stale_destination = plan(&child, saves, &destination).unwrap();
    fs::rename(&destination, &renamed).unwrap();
    fs::create_dir(&destination).unwrap();
    assert!(export(stale_destination).is_err());
    assert!(names(&destination).is_empty());
    assert_eq!(names(&renamed).len(), 2);
    assert_eq!(snapshot(&child), before);
    assert_eq!(fs::read(&original_path).unwrap(), original);
}

#[test]
fn export_rejects_stale_or_bad_source_and_uncertain_final_observation() {
    use super::flow::install_play::{
        install,
        prepare_archive::{
            archive_export::{export, generated_export, plan, ExportCheckpoint},
            generated_command, Checkpoint, GeneratedSession,
        },
    };
    use super::uninstall_guard::Session;
    use super::windows_files::AnchoredDir;

    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let temp = TempDir::new().unwrap();
    let root = exact(temp.path());
    let parent = root.join("installs");
    let destination = root.join("exports");
    fs::create_dir(&parent).unwrap();
    fs::create_dir(&destination).unwrap();
    let original_path = root.join("source.zip");
    let original = generated_zip(&[("bin/game.exe", b"generated inert program")]);
    fs::write(&original_path, &original).unwrap();
    let child = install(&original_path, &sha256_hex(&original), &parent).unwrap();
    let archives = child.join("archives");
    let session = Mutex::new(GeneratedSession::new(Session::Idle(1)));
    let gate = session.lock().unwrap();
    let mut operation = None;
    generated_command(
        &child,
        "game-and-save",
        "human.zip",
        &["--no-save"],
        &gate,
        |phase, receipt| {
            if phase == Checkpoint::BeforePersist {
                operation = Some(
                    ulid::Ulid::from_string(
                        receipt
                            .strip_prefix("prepare-")
                            .unwrap()
                            .strip_suffix(".json")
                            .unwrap(),
                    )
                    .unwrap(),
                );
            }
            Ok(())
        },
    )
    .unwrap();
    let operation = operation.unwrap();
    let archive = archives.join("human.zip");
    let (archive_pin, bytes) =
        super::windows_files::read_open_regular(&fs::File::open(&archive).unwrap()).unwrap();
    // An actual partial write to a newly created private stage cannot create
    // the final backup name. Retry publishes a new stage and retains the bad one.
    let interrupted = root.join("interrupted");
    fs::create_dir(&interrupted).unwrap();
    let selected = plan(&child, operation, &interrupted).unwrap();
    let expected = selected.destination();
    let before = snapshot(&child);
    let mut partial = None;
    let error = generated_export(selected, |phase, path| {
        assert!(phase == ExportCheckpoint::StagePartial);
        assert_eq!(path.extension().unwrap(), "partial");
        assert!(!expected.exists());
        partial = Some(path.to_owned());
        Err("generated interrupted write".into())
    })
    .unwrap_err();
    assert!(error.to_string().contains("generated interrupted write"));
    let partial = partial.unwrap();
    assert!(!expected.exists());
    assert_eq!(names(&interrupted).len(), 1);
    assert_eq!(fs::read(&partial).unwrap(), bytes[..bytes.len() / 2]);
    let partial_before = snapshot(&interrupted);
    assert_eq!(
        export(plan(&child, operation, &interrupted).unwrap()).unwrap(),
        expected
    );
    assert_eq!(fs::read(&expected).unwrap(), bytes);
    let mut after_retry = snapshot(&interrupted);
    assert!(after_retry.remove(&expected).is_some());
    assert_eq!(after_retry, partial_before);
    assert_eq!(snapshot(&child), before);

    // A collision appearing after the verified stage is held must be refused
    // by the native no-replace publication, preserving the exact existing file.
    let collision = root.join("late-collision");
    fs::create_dir(&collision).unwrap();
    let selected = plan(&child, operation, &collision).unwrap();
    let expected = selected.destination();
    let mut stage_path = None;
    let mut collision_before = None;
    let error = generated_export(selected, |phase, path| {
        if phase == ExportCheckpoint::BeforePublish {
            assert!(!expected.exists());
            stage_path = Some(path.to_owned());
            fs::write(&expected, b"generated pre-existing final bytes")?;
            collision_before = Some(snapshot(&collision));
        }
        assert!(phase != ExportCheckpoint::Published);
        Ok(())
    })
    .unwrap_err();
    assert!(error.to_string().contains("publication failed"));
    assert!(error.to_string().contains("Collision"));
    assert_eq!(snapshot(&collision), collision_before.unwrap());
    assert_eq!(names(&collision).len(), 2);
    assert_eq!(fs::read(stage_path.unwrap()).unwrap(), bytes);
    assert_eq!(
        fs::read(&expected).unwrap(),
        b"generated pre-existing final bytes"
    );
    assert_eq!(snapshot(&child), before);

    // A final uncertainty reports failure even though the copy is readable.
    let selected = plan(&child, operation, &destination).unwrap();
    let final_path = selected.destination();
    let archive_dir = AnchoredDir::open(&archives).unwrap();
    let marker = format!("stage-complete-{operation}.json");
    let before = snapshot(&child);
    assert!(generated_export(selected, |phase, _| {
        if phase == ExportCheckpoint::Published {
            super::private::write_file(&archive_dir, &marker, b"generated uncertainty")?;
        }
        Ok(())
    })
    .is_err());
    assert_eq!(fs::read(&final_path).unwrap(), bytes);
    assert!(plan(&child, operation, &destination).is_err());
    // Only the synthetic fault injection changed the source tree.
    let mut after = snapshot(&child);
    assert!(after.remove(&archives.join(&marker)).is_some());
    assert_eq!(after, before);
    // Retain the generated marker at another name; the writer never removes it.
    fs::rename(
        archives.join(&marker),
        archives.join("generated-marker.json"),
    )
    .unwrap();
    let second = root.join("second");
    fs::create_dir(&second).unwrap();
    let selected = plan(&child, operation, &second).unwrap();
    fs::write(&archive, b"changed archive").unwrap();
    let corrupt = snapshot(&child);
    assert!(export(selected).is_err());
    // Recorded completion can still be observed despite a stale archive;
    // the fresh verification is what refuses the actual copy.
    assert!(export(plan(&child, operation, &second).unwrap()).is_err());
    assert_eq!(snapshot(&child), corrupt);
    assert!(names(&second).is_empty());
    fs::write(&archive, &bytes).unwrap();
    let stale = plan(&child, operation, &second).unwrap();
    fs::rename(&archive, archives.join("retained-human.zip")).unwrap();
    super::private::write_file(&archive_dir, "human.zip", &bytes).unwrap();
    assert!(export(stale).is_err());
    assert!(names(&second).is_empty());
    assert_eq!(
        fs::read(archives.join("retained-human.zip")).unwrap(),
        bytes
    );
    // A fresh matching receipt pair and file fingerprint alone cannot make
    // malformed ZIP bytes verified. Use the exact generated writer schema.
    let bad_operation = ulid::Ulid::new();
    let bad_archive =
        super::private::write_file(&archive_dir, "bad.zip", b"generated non-ZIP bytes").unwrap();
    let bad_pending = fs::read_to_string(archives.join(format!("prepare-{operation}.json")))
        .unwrap()
        .replace(&operation.to_string(), &bad_operation.to_string())
        .replace("human.zip", "bad.zip")
        .replace(
            &serde_json::to_string(&archive_pin).unwrap(),
            &serde_json::to_string(&bad_archive).unwrap(),
        );
    let bad_pin = super::private::write_file(
        &archive_dir,
        &format!("prepare-{bad_operation}.json"),
        bad_pending.as_bytes(),
    )
    .unwrap();
    super::private::write_file(
        &archive_dir,
        &format!("complete-{bad_operation}.json"),
        format!(
            r#"{{"version":2,"completed":true,"operation":"{bad_operation}","pending":{}}}"#,
            serde_json::to_string(&bad_pin).unwrap()
        )
        .as_bytes(),
    )
    .unwrap();
    let bad_selection = plan(&child, bad_operation, &second).unwrap();
    let before_bad_export = snapshot(&child);
    assert!(export(bad_selection).is_err());
    assert!(names(&second).is_empty());
    assert_eq!(snapshot(&child), before_bad_export);
    assert_eq!(fs::read(&original_path).unwrap(), original);
}
