//! Narrow Windows capability checks: launch a harmless fixture from a
//! directory the test owns, by its exact path, and confirm what ran.
//!
//! The first fixture is a copy of the existing `concurrency-probe` helper in its
//! `hold-process` mode, which opens no database or Library: it prints one
//! readiness line, waits for stdin to close, and exits.
//!
//! Limits: the helper does not echo its arguments and silently accepts unknown
//! `--name value` pairs, so this does not prove the child received *only* what
//! the parent passed. A wrong path is refused by the OS because nothing is
//! there; this is not a policy against a different executable at another path.
//! No environment scrubbing or restore is covered.
//!
//! The second is a copy of the `indie_cli` example, which on Windows runs only
//! its inert `--synthetic-fixture` mode. It prints only when that is its sole
//! argument, so its output is the confirmation that it received exactly that.
//! The directory checks see test-owned directories only; they are not a trace
//! of every file the process could open.
//!
//! The same copy also performs its one supported launch, of itself in that
//! inert mode. The launched process is only ever observed: it ends by itself.

#![cfg(windows)]

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead as _, BufReader, Read};
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle, FromRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};
use tempfile::TempDir;
use windows_sys::Win32::Foundation::{ERROR_SHARING_VIOLATION, FILETIME, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
    WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};

const HELPER: &str = "concurrency-probe.exe";
/// Same bound as the probe harness in `tests/concurrency.rs`.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Same post-termination bound as that harness.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

fn creation_time(process: &impl AsRawHandle) -> io::Result<u64> {
    const ZERO: FILETIME = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (ZERO, ZERO, ZERO, ZERO);
    // SAFETY: the handle is owned by `process` and all four outputs are valid.
    let ok = unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

fn image_path(process: &impl AsRawHandle) -> PathBuf {
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: the handle is owned by `process`; `length` is the buffer capacity.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    assert_ne!(ok, 0, "image path: {}", io::Error::last_os_error());
    PathBuf::from(String::from_utf16(&buffer[..length as usize]).expect("UTF-16 image path"))
}

/// Whether the process behind an owned handle exited within `bound`.
fn exited_within(process: &impl AsRawHandle, bound: Duration) -> bool {
    let millis = u32::try_from(bound.as_millis()).expect("bound fits in u32");
    // SAFETY: the handle is owned by `process` for the duration of the call.
    unsafe { WaitForSingleObject(process.as_raw_handle(), millis) == WAIT_OBJECT_0 }
}

/// Lines from a child's stream. Never joined: every receive is bounded instead.
fn lines(stream: impl Read + Send + 'static) -> Receiver<String> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    receive
}

/// A child this test spawned. It is guarded from the moment `spawn` returns and
/// identified by its handle, PID and creation time.
struct Owned {
    child: Child,
    identity: Option<(u32, u64)>,
    stdout: Option<Receiver<String>>,
}

impl Owned {
    /// Only `spawn` itself returns an error; every later failure panics with
    /// the guard already in place.
    fn spawn(
        exe: &Path,
        cwd: &Path,
        args: &[impl AsRef<OsStr>],
        stderr: Stdio,
    ) -> io::Result<Self> {
        let child = Command::new(exe)
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()?;
        let mut owned = Self {
            child,
            identity: None,
            stdout: None,
        };
        let pid = owned.child.id();
        let created = creation_time(&owned.child).expect("start identity");
        owned.identity = Some((pid, created));
        println!("owned fixture pid {pid} created {created}");
        let stdout = owned.child.stdout.take().expect("piped stdout");
        owned.stdout = Some(lines(stdout));
        Ok(owned)
    }

    fn receive(&self, bound: Duration) -> Result<String, RecvTimeoutError> {
        self.stdout
            .as_ref()
            .expect("stdout reader")
            .recv_timeout(bound)
    }

    fn line(&self) -> serde_json::Value {
        let line = self.receive(TIMEOUT).expect("fixture output");
        serde_json::from_str(&line).expect("fixture JSON")
    }

    /// Stdout end-of-file then process exit, both within one `TIMEOUT`.
    fn exit_code(&mut self) -> Option<i32> {
        let deadline = Instant::now() + TIMEOUT;
        assert_eq!(
            self.receive(TIMEOUT),
            Err(RecvTimeoutError::Disconnected),
            "fixture must close stdout without further output"
        );
        assert!(
            exited_within(
                &self.child,
                deadline.saturating_duration_since(Instant::now())
            ),
            "fixture did not exit in time"
        );
        let status = self.child.try_wait().expect("exit status");
        status.expect("fixture has exited").code()
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        // Closing stdin releases a held fixture even if identity is unknown.
        drop(self.child.stdin.take());
        // Terminate only through our own handle, after re-reading identity.
        let now = creation_time(&self.child)
            .ok()
            .map(|created| (self.child.id(), created));
        if self.identity.is_some() && self.identity == now {
            if let Err(error) = self.child.kill() {
                eprintln!("owned fixture termination failed: {error}");
            }
        }
        if !exited_within(&self.child, CLEANUP_TIMEOUT) {
            eprintln!("owned fixture pid {} still running", self.child.id());
        }
    }
}

#[test]
fn owned_fixture_launches_by_exact_path_and_confirms_readiness_and_exit() {
    let built = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/debug")
        .join(HELPER);
    let owned = TempDir::new().expect("owned directory");
    let exe = owned.path().join(HELPER);
    fs::copy(&built, &exe).expect("run `cargo build --workspace` before this test");
    let data = owned.path().join("data");
    let library = owned.path().join("library");
    let args = [
        "--data-dir",
        data.to_str().expect("UTF-8 temp path"),
        "--db",
        "sqlite://unused",
        "--library",
        library.to_str().expect("UTF-8 temp path"),
        "hold-process",
    ];

    let wrong = owned.path().join("wrong").join(HELPER);
    // An unexpected success is guarded like any other child.
    match Owned::spawn(&wrong, owned.path(), &args, Stdio::inherit()) {
        Ok(_unexpected) => panic!("a wrong path must not launch"),
        Err(error) => assert_eq!(error.kind(), io::ErrorKind::NotFound),
    }

    let mut fixture =
        Owned::spawn(&exe, owned.path(), &args, Stdio::inherit()).expect("spawn owned fixture");
    assert_eq!(fixture.line()["ok"], true, "readiness");
    assert!(
        fixture.child.try_wait().expect("poll").is_none(),
        "fixture must be held until stdin closes"
    );
    let running = fs::canonicalize(image_path(&fixture.child)).expect("running image");
    assert_eq!(running, fs::canonicalize(&exe).expect("owned copy"));
    assert_ne!(running, fs::canonicalize(&built).expect("build output"));
    drop(fixture.child.stdin.take());
    assert_eq!(fixture.exit_code(), Some(0));

    let mut extra = args.to_vec();
    extra.push("unexpected");
    let mut refused =
        Owned::spawn(&exe, owned.path(), &extra, Stdio::inherit()).expect("spawn owned fixture");
    assert_eq!(refused.line()["ok"], false, "extra argument");
    assert_eq!(refused.exit_code(), Some(1));

    for untouched in [data, library] {
        let error = fs::symlink_metadata(untouched).expect_err("fixture must not create state");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}

#[test]
fn owned_indie_example_runs_only_for_the_exact_fixture_argument() {
    // `cargo test --workspace` builds examples; `cargo build --workspace` does not.
    let built =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/examples/indie_cli.exe");
    let owned = TempDir::new().expect("owned directory");
    let outputs = TempDir::new().expect("owned outputs");
    let exe = owned.path().join("indie_cli.exe");
    fs::copy(&built, &exe).expect("run `cargo build --example indie_cli` before this test");
    let stderr = outputs.path().join("stderr.txt");
    let spawn = |args: &[OsString]| {
        let file = fs::File::create(&stderr).expect("owned stderr file");
        Owned::spawn(&exe, owned.path(), args, file.into()).expect("spawn owned fixture")
    };
    let exact = OsString::from("--synthetic-fixture");

    let mut fixture = spawn(std::slice::from_ref(&exact));
    assert_eq!(
        fixture.receive(TIMEOUT).expect("readiness"),
        "synthetic fixture running"
    );
    assert!(
        fixture.child.try_wait().expect("poll").is_none(),
        "fixture must still be running at readiness"
    );
    let running = fs::canonicalize(image_path(&fixture.child)).expect("running image");
    assert_eq!(running, fs::canonicalize(&exe).expect("owned copy"));
    assert_eq!(
        fixture.receive(TIMEOUT).expect("completion"),
        "synthetic fixture finished"
    );
    assert_eq!(fixture.exit_code(), Some(0));
    assert_eq!(fs::read_to_string(&stderr).expect("stderr"), "");

    let data = outputs.path().join("data");
    let word = |text: &str| OsString::from(text);
    let refused = [
        vec![],
        vec![word("")],
        vec![word("--synthetic-fixtur")],
        vec![word("--Synthetic-Fixture")],
        vec![word("--synthetic-fixture ")],
        vec![word("--synthetic-fixture=1")],
        // An unpaired surrogate: not valid Unicode.
        vec![OsString::from_wide(&[0xD800])],
        vec![exact.clone(), word("")],
        vec![exact.clone(), word("extra")],
        vec![exact.clone(), exact.clone()],
        vec![word("extra"), exact.clone()],
        vec![word("--data-dir"), data.clone().into(), word("init")],
    ];
    for args in refused {
        let mut child = spawn(&args);
        // `exit_code` also requires that nothing was written to stdout.
        assert_eq!(child.exit_code(), Some(1), "{args:?}");
        assert_eq!(
            fs::read_to_string(&stderr).expect("stderr"),
            "indie experiment: Linux only; no operation performed\n",
            "{args:?}"
        );
    }

    let error = fs::symlink_metadata(&data).expect_err("no data directory");
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    let left: Vec<OsString> = fs::read_dir(owned.path())
        .expect("owned directory")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(left, [OsString::from("indie_cli.exe")]);
}

/// A fresh owned directory holding only a copy of the example.
fn owned_example() -> (TempDir, PathBuf) {
    let built =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/examples/indie_cli.exe");
    let owned = TempDir::new().expect("owned directory");
    let exe = owned.path().join("indie_cli.exe");
    fs::copy(built, &exe).expect("run `cargo build --example indie_cli` before this test");
    (owned, exe)
}

/// The spelling the example requires: canonical, without the `\\?\` prefix.
fn canonical(path: &Path) -> PathBuf {
    let path = fs::canonicalize(path).expect("canonical path");
    let text = path.to_str().expect("Unicode temp path");
    PathBuf::from(text.strip_prefix(r"\\?\").expect("verbatim drive path"))
}

fn names(dir: &Path) -> Vec<OsString> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .expect("directory")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    names.sort();
    names
}

fn launch_args(dir: impl Into<OsString>) -> [OsString; 4] {
    [
        "--data-dir".into(),
        dir.into(),
        "launch".into(),
        "fixture.json".into(),
    ]
}

fn open_exclusive(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
}

fn assert_fenced(fence: &Path, fixture: &OwnedHandle, when: &str) {
    let error = open_exclusive(fence).expect_err(when);
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_SHARING_VIOLATION as i32),
        "{when}: {error}"
    );
    // Checked afterwards, so the refusal happened during its lifetime.
    assert!(
        !exited_within(fixture, Duration::ZERO),
        "{when}: fixture must still be running"
    );
}

fn indie_launch(kill_launcher: bool) {
    let (owned, exe) = owned_example();
    let outputs = TempDir::new().expect("owned outputs");
    let data = canonical(outputs.path()).join("data");
    let fence = data.join("fixture.lock");
    let args = launch_args(&data);
    let mut launcher =
        Owned::spawn(&exe, owned.path(), &args, Stdio::piped()).expect("spawn owned launcher");
    let stderr = lines(launcher.child.stderr.take().expect("piped stderr"));

    let report = stderr.recv_timeout(TIMEOUT).expect("fixture identity");
    let (pid, created) = report
        .strip_prefix("synthetic fixture pid ")
        .and_then(|rest| rest.split_once(" created "))
        .unwrap_or_else(|| panic!("unexpected report {report:?}"));
    let pid: u32 = pid.parse().expect("pid");
    let created: u64 = created.parse().expect("creation time");
    assert_ne!(pid, launcher.child.id());
    // Observation rights only: this handle cannot terminate the fixture.
    // SAFETY: OpenProcess takes no pointers.
    let handle = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
    assert!(
        !handle.is_null(),
        "open fixture: {}",
        io::Error::last_os_error()
    );
    // SAFETY: a fresh, valid handle that nothing else owns.
    let fixture = unsafe { OwnedHandle::from_raw_handle(handle) };
    // The creation time rules out a reused PID.
    assert_eq!(creation_time(&fixture).expect("start identity"), created);
    assert_eq!(
        fs::canonicalize(image_path(&fixture)).expect("running image"),
        fs::canonicalize(&exe).expect("owned copy")
    );
    assert_eq!(
        launcher.receive(TIMEOUT).expect("readiness"),
        "synthetic fixture running"
    );
    assert_fenced(&fence, &fixture, "launcher and fixture running");
    assert!(
        launcher.child.try_wait().expect("poll").is_none(),
        "launcher must wait for its fixture"
    );

    if kill_launcher {
        let now = creation_time(&launcher.child).expect("start identity");
        assert_eq!(launcher.identity, Some((launcher.child.id(), now)));
        launcher.child.kill().expect("terminate owned launcher");
        assert!(exited_within(&launcher.child, CLEANUP_TIMEOUT));
        assert_fenced(&fence, &fixture, "launcher killed, fixture running");
    }

    assert_eq!(
        launcher.receive(TIMEOUT).expect("completion"),
        "synthetic fixture finished"
    );
    assert!(exited_within(&fixture, TIMEOUT), "fixture exit");
    let mut code = u32::MAX;
    // SAFETY: the handle is live and `code` is a valid output.
    let ok = unsafe { GetExitCodeProcess(fixture.as_raw_handle(), &mut code) };
    assert_ne!(ok, 0, "exit code: {}", io::Error::last_os_error());
    assert_eq!(code, 0, "fixture exit code");
    let launcher_code = launcher.exit_code();
    if kill_launcher {
        assert_ne!(launcher_code, Some(0));
    } else {
        assert_eq!(launcher_code, Some(0));
    }
    assert_eq!(
        stderr.recv_timeout(TIMEOUT),
        Err(RecvTimeoutError::Disconnected),
        "no further diagnostics"
    );
    drop(open_exclusive(&fence).expect("fence is released once both have exited"));

    assert_eq!(names(&data), ["fixture.json", "fixture.lock"]);
    let descriptor: serde_json::Value =
        serde_json::from_slice(&fs::read(data.join("fixture.json")).expect("descriptor"))
            .expect("descriptor JSON");
    let image = Sha256::digest(fs::read(&exe).expect("owned copy"));
    assert_eq!(
        descriptor,
        serde_json::json!({
            "kind": "gmm-synthetic-fixture-v1",
            "image_sha256": hex::encode(image),
        })
    );
    assert_eq!(names(owned.path()), ["indie_cli.exe"]);
    println!("indie launch exercised: fixture pid {pid}, launcher killed: {kill_launcher}");
}

#[test]
fn owned_indie_example_launches_its_generated_fixture_and_exits_cleanly() {
    indie_launch(false);
}

#[test]
fn launched_fixture_keeps_its_fence_after_the_launcher_is_killed() {
    indie_launch(true);
}

#[test]
fn owned_indie_example_refuses_every_other_command_and_ambiguous_directories() {
    let (owned, exe) = owned_example();
    let outputs = TempDir::new().expect("owned outputs");
    let base = canonical(outputs.path());
    let stderr = TempDir::new().expect("owned stderr directory");
    let stderr = stderr.path().join("stderr.txt");
    let refuse = |args: &[OsString]| {
        let file = fs::File::create(&stderr).expect("owned stderr file");
        let mut child =
            Owned::spawn(&exe, owned.path(), args, file.into()).expect("spawn owned example");
        // `exit_code` also requires that nothing was written to stdout, so no
        // fixture ran.
        assert_eq!(child.exit_code(), Some(1), "{args:?}");
        fs::read_to_string(&stderr).expect("stderr")
    };

    let data = base.join("data");
    let save = base.join("save").into_os_string();
    let save = save.to_str().expect("Unicode temp path");
    let commands: &[&[&str]] = &[
        &[],
        &["launch"],
        &["launch", "other.json"],
        &["launch", "FIXTURE.JSON"],
        &["launch", "fixture.json", ""],
        &["launch", "fixture.json", "--synthetic-fixture"],
        &["init"],
        &["generate-zip", save],
        &["add", save],
        &["select", "fixture.json"],
        &["generate-save", save],
        &["set-save-dir", save],
        &["backup", "slot.dat"],
        &["restore", "backup-0", "--confirm"],
        &["preserve-edited-save", "backup-0"],
        &["keep-live-save", "backup-0", "--confirm"],
        &["copy-backup", "backup-0"],
    ];
    for command in commands {
        let mut args = vec![OsString::from("--data-dir"), data.clone().into()];
        args.extend(command.iter().map(OsString::from));
        assert_eq!(
            refuse(&args),
            "indie experiment: Linux only; no operation performed\n",
            "{args:?}"
        );
    }

    fs::create_dir(base.join("existing")).expect("existing directory");
    fs::write(base.join("file"), b"generated").expect("existing file");
    fs::create_dir(base.join("target")).expect("junction target");
    junction::create(base.join("target"), base.join("link")).expect("junction");
    let before = names(&base);
    let text = base.to_str().expect("Unicode temp path");
    let mut directories = vec![
        String::new(),
        "data".into(),
        r".\data".into(),
        format!("{}data", &text[..2]),
        text[..3].to_owned(),
        text[2..].to_owned() + r"\data",
        format!(r"{text}\data\"),
        format!(r"{text}\\data"),
        format!("{text}/data"),
        format!(r"{text}\.\data"),
        format!(r"{text}\target\..\data"),
        format!(r"{}\data", text.replace('\\', "/")),
        format!(r"{}\data", text.to_uppercase()),
        format!(r"\\?\{text}\data"),
        format!(r"\\.\{text}\data"),
        format!(r"{text}\missing\data"),
        format!(r"{text}\link\data"),
        format!(r"{text}\file\data"),
        format!(r"{text}\existing"),
        format!(r"{text}\file"),
        format!(r"{text}\link"),
        format!(r"{text}\data."),
        format!(r"{text}\data "),
        format!(r"{text}\data:stream"),
        format!(r"{text}\DATA~1"),
        format!(r"{text}\NUL"),
        format!(r"{text}\com1"),
    ];
    // Hosted runners spell the temp directory with a short name.
    if outputs.path() != base {
        let alias = outputs.path().to_str().expect("Unicode temp path");
        directories.push(format!(r"{alias}\data"));
    }
    for directory in directories {
        let message = refuse(&launch_args(&directory));
        assert!(
            message.starts_with("indie experiment: ") && !message.contains("Linux only"),
            "{directory:?}: {message}"
        );
    }

    assert_eq!(names(&base), before);
    for empty in ["existing", "target"] {
        assert_eq!(names(&base.join(empty)), [""; 0]);
    }
    assert_eq!(names(owned.path()), ["indie_cli.exe"]);
}
