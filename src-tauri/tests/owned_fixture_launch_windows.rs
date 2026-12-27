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

#![cfg(windows)]

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead as _, BufReader};
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use windows_sys::Win32::Foundation::{FILETIME, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_NAME_WIN32,
};

const HELPER: &str = "concurrency-probe.exe";
/// Same bound as the probe harness in `tests/concurrency.rs`.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Same post-termination bound as that harness.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

fn creation_time(child: &Child) -> io::Result<u64> {
    const ZERO: FILETIME = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (ZERO, ZERO, ZERO, ZERO);
    // SAFETY: the handle is owned by `child` and all four outputs are valid.
    let ok = unsafe {
        GetProcessTimes(
            child.as_raw_handle(),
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

fn image_path(child: &Child) -> PathBuf {
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: the handle is owned by `child`; `length` is the buffer capacity.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            child.as_raw_handle(),
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    assert_ne!(ok, 0, "image path: {}", io::Error::last_os_error());
    PathBuf::from(String::from_utf16(&buffer[..length as usize]).expect("UTF-16 image path"))
}

/// Whether the process behind our own handle exited within `bound`.
fn exited_within(child: &Child, bound: Duration) -> bool {
    let millis = u32::try_from(bound.as_millis()).expect("bound fits in u32");
    // SAFETY: the handle is owned by `child` for the duration of the call.
    unsafe { WaitForSingleObject(child.as_raw_handle(), millis) == WAIT_OBJECT_0 }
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
        let (send, receive) = mpsc::channel();
        // Never joined: every receive below is bounded instead.
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        owned.stdout = Some(receive);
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
    let mut refused = vec![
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
    // Launching and every save command stay refused on Windows.
    for command in [
        &["launch", "fixture.json"][..],
        &["select", "fixture.json"],
        &["generate-save", "save"],
        &["set-save-dir", "save"],
        &["backup", "slot.dat"],
        &["restore", "backup-0", "--confirm"],
        &["preserve-edited-save", "backup-0"],
        &["keep-live-save", "backup-0", "--confirm"],
        &["copy-backup", "backup-0"],
    ] {
        let mut args = vec![word("--data-dir"), data.clone().into()];
        args.extend(command.iter().copied().map(word));
        refused.push(args);
    }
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
