//! Narrow Windows capability check: launch one harmless fixture from a
//! directory the test owns, by its exact path, and confirm what ran.
//!
//! The fixture is a copy of the existing `concurrency-probe` helper in its
//! `hold-process` mode, which opens no database or Library: it prints one
//! readiness line, waits for stdin to close, and exits.
//!
//! Limits: the helper does not echo its arguments and silently accepts unknown
//! `--name value` pairs, so this does not prove the child received *only* what
//! the parent passed. A wrong path is refused by the OS because nothing is
//! there; this is not a policy against a different executable at another path.
//! No environment scrubbing, restore or indie runtime is covered.

#![cfg(windows)]

use std::fs;
use std::io::{self, BufRead as _, BufReader};
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use tempfile::TempDir;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
};

const HELPER: &str = "concurrency-probe.exe";
/// Same bound as the probe harness in `tests/concurrency.rs`.
const TIMEOUT: Duration = Duration::from_secs(30);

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

/// A child this test spawned, identified by its handle and creation time.
struct Owned {
    child: Child,
    created: u64,
    stdout: Receiver<String>,
}

impl Owned {
    fn spawn(exe: &Path, cwd: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(exe)
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn owned fixture");
        let stdout = child.stdout.take().expect("piped stdout");
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let created = creation_time(&child).expect("start identity");
        println!("owned fixture pid {} created {created}", child.id());
        Self {
            child,
            created,
            stdout: receive,
        }
    }

    fn line(&self) -> serde_json::Value {
        let line = self.stdout.recv_timeout(TIMEOUT).expect("fixture output");
        serde_json::from_str(&line).expect("fixture JSON")
    }

    /// Stdout reaching end-of-file is the exit signal; then reap.
    fn exit_code(&mut self) -> Option<i32> {
        assert_eq!(
            self.stdout.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected),
            "fixture must close stdout without further output"
        );
        self.child.wait().expect("reap owned fixture").code()
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        // Only ever act through our own handle, after re-reading identity.
        if creation_time(&self.child).ok() == Some(self.created) {
            let _ = self.child.kill();
            let _ = self.child.wait();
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
    let error = Command::new(&wrong)
        .args(args)
        .spawn()
        .expect_err("a wrong path must not launch");
    assert_eq!(error.kind(), io::ErrorKind::NotFound);

    let mut fixture = Owned::spawn(&exe, owned.path(), &args);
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
    let mut refused = Owned::spawn(&exe, owned.path(), &extra);
    assert_eq!(refused.line()["ok"], false, "extra argument");
    assert_eq!(refused.exit_code(), Some(1));

    for untouched in [data, library] {
        let error = fs::symlink_metadata(untouched).expect_err("fixture must not create state");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
