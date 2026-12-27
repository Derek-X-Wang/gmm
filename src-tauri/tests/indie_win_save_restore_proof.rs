//! One isolated native Windows flow over generated data: a generated ZIP, one
//! launch of the inert fixture, then a witnessed two-step, same-directory,
//! no-overwrite NTFS restore of a generated save.
//!
//! The launch phase, its checks and its own limits are in
//! `indie_win_save_restore_proof/launch.rs`. It runs after the backup is taken
//! and must leave the state and save trees unchanged.
//!
//! What this proves on native Windows (local NTFS, generated temporary files only):
//! - A synced, process-restart-durable witness (`receipt.json` + independent
//!   `pre_copy`) published by handle-anchored no-overwrite rename before the live
//!   slot moves.
//! - Real first same-directory no-overwrite rename (`NtSetInformationFile` with
//!   `FileRenameInformation` and `ReplaceIfExists = 0` relative to an opened
//!   non-reparse directory handle) parking `slot.dat` to a distinct name.
//! - Positive stdout/stdin handshake at the vacant-name boundary followed by
//!   identity-verified abrupt `TerminateProcess` of the owned child.
//! - A fresh child process acquiring `instance.lock` after the dead child's
//!   handles close, proving `slot.dat` is vacant (`STATUS_OBJECT_NAME_NOT_FOUND`),
//!   and pausing positively before the second native rename.
//! - Late synthetic file creation at `slot.dat` during that pause, followed by
//!   exact native collision refusal (`STATUS_OBJECT_NAME_COLLISION` /
//!   `ERROR_ALREADY_EXISTS`, distinguished from unrelated errors) leaving all
//!   three NTFS identities and byte sets (`old`/parked + `pre_copy`,
//!   `new`/staged + backup, and late colliding live file) completely unchanged.
//! - Verified continuation in a fresh process once the test moves its own
//!   colliding file aside, publishing `slot.dat` and `complete.json`, followed
//!   by an idempotent fresh-process reread verifying exact bytes and zero writes.
//!
//! What this explicitly does NOT claim:
//! - No NTFS ACL / user-privacy isolation (`0o700`/`0o600` equivalent).
//! - No directory `fsync` or power-loss / hardware write-cache durability.
//! - No real game, no player restore implementation, and no `indie_cli` launch
//!   or restore command: those stay refused on Windows.
//! - No defense against concurrent hostile writers or unprivileged AV/desktop
//!   interference (`windows-latest` runs elevated).
//! - Windows-only; compiles away on non-Windows hosts.

#![cfg(windows)]

#[path = "indie_win_save_restore_proof/launch.rs"]
mod launch;
#[path = "support/windows_spawn.rs"]
mod windows_spawn;

use std::collections::BTreeMap;
use std::ffi::{c_void, OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::mem::{size_of, MaybeUninit};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::ptr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use gmm_lib::core::instance_lock::{self, LOCK_FILE_NAME};
use gmm_lib::core::volume::{volume_format, VolumeFormat};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use ulid::Ulid;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FileRenameInformation, NtCreateFile, NtSetInformationFile, FILE_DIRECTORY_FILE, FILE_OPEN,
    FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_RENAME_INFORMATION_0,
    FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, FILETIME, HANDLE, INVALID_HANDLE_VALUE, UNICODE_STRING, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION, DELETE,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    PROCESS_NAME_WIN32,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

const TEST_NAME: &str =
    "windows_pinned_fixture_launch_then_no_overwrite_restore_preserves_every_save_version";
const ENV_MODE: &str = "GMM_WIN_SAVE_PROOF_MODE";
const ENV_STATE: &str = "GMM_WIN_SAVE_PROOF_STATE";
const ENV_SAVE: &str = "GMM_WIN_SAVE_PROOF_SAVE";
const ENV_BACKUP: &str = "GMM_WIN_SAVE_PROOF_BACKUP";

const SAVE_LIMIT: u64 = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

const STATE_FILE: &str = "indie-win-state-v1.json";
const GENERATED_FILE: &str = "indie-win-generated-save-v1.json";
const SLOT: &str = "slot.dat";
const RECEIPT: &str = "receipt.json";
const COMPLETE: &str = "complete.json";
const PROTOCOL_VERSION: &str = "indie-win-restore-proof-v1";

const ORIGINAL: &[u8] = b"original backup bytes\0";
const PREDECESSOR: &[u8] = b"predecessor bytes before restore\xFF";
const COLLIDING: &[u8] = b"late synthetic arrival in vacant slot window\n";

const READY_PARKED_PREFIX: &str = "save-proof-ready parked ";
const READY_BEFORE_PUBLISH: &str = "save-proof-ready before-second-rename";
const COLLISION_PREFIX: &str = "save-proof-collision ";
const COMPLETED_LINE: &str = "save-proof-completed";
const REREAD_LINE: &str = "save-proof-reread-ok";

const EXIT_TERMINATED_PARKED: u32 = 77;
const EXIT_COLLISION: i32 = 42;
const EXIT_UNEXPECTED: i32 = 99;

// Invariant NT/Win32 constants declared locally so no Cargo feature changes.
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const FILE_READ_DATA: u32 = 0x0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034u32 as i32;
const STATUS_OBJECT_NAME_COLLISION: i32 = 0xC000_0035u32 as i32;
const ERROR_ALREADY_EXISTS: u32 = 183;
const KILL_ON_JOB_CLOSE: u32 = 0x2000;
const EXTENDED_LIMIT_INFORMATION: i32 = 9;

const DIR_ACCESS: u32 = FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE;
const DIR_SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
const ALL_SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

#[repr(C)]
#[allow(dead_code)]
struct BasicLimits {
    per_process_user_time: i64,
    per_job_user_time: i64,
    limit_flags: u32,
    minimum_working_set: usize,
    maximum_working_set: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[allow(dead_code)]
struct ExtendedLimits {
    basic: BasicLimits,
    io_counters: [u64; 6],
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory: usize,
    peak_job_memory: usize,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(
        job: *mut c_void,
        class: i32,
        information: *const c_void,
        length: u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    fn IsProcessInJob(process: *mut c_void, job: *mut c_void, result: *mut i32) -> i32;
}

/// Unbuffered evidence line visible in CI logs.
fn evidence(text: &str) {
    let _ = writeln!(io::stderr(), "save-proof-evidence {text}");
}

fn owned_handle(handle: HANDLE, what: &str) -> OwnedHandle {
    assert!(
        !handle.is_null() && handle != INVALID_HANDLE_VALUE,
        "{what}: {}",
        io::Error::last_os_error()
    );
    // SAFETY: a fresh, valid handle owned exclusively by this test.
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

struct Job(OwnedHandle);

impl Job {
    fn create_owned() -> Self {
        // SAFETY: null attributes create an unnamed, non-inheritable job.
        let handle = owned_handle(
            unsafe { CreateJobObjectW(ptr::null(), ptr::null()) },
            "create isolated job object",
        );
        // SAFETY: all fields are integers, so zero-initialization is valid.
        let mut limits: ExtendedLimits = unsafe { std::mem::zeroed() };
        limits.basic.limit_flags = KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` is valid for its full byte length.
        let ok = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                EXTENDED_LIMIT_INFORMATION,
                ptr::from_ref(&limits).cast(),
                size_of::<ExtendedLimits>() as u32,
            )
        };
        assert_ne!(ok, 0, "set job limits: {}", io::Error::last_os_error());
        evidence(&format!(
            "job created handle=0x{:x} limit=KILL_ON_JOB_CLOSE",
            handle.as_raw_handle() as usize
        ));
        Self(handle)
    }

    fn assign_and_verify(&self, process: HANDLE) {
        // SAFETY: both handles are live and owned by this process.
        let ok = unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) };
        assert_ne!(ok, 0, "assign child to job: {}", io::Error::last_os_error());
        let mut inside = 0;
        // SAFETY: both handles are live and `inside` is valid output storage.
        let checked = unsafe { IsProcessInJob(process, self.0.as_raw_handle(), &mut inside) };
        assert_ne!(
            checked,
            0,
            "verify job membership: {}",
            io::Error::last_os_error()
        );
        assert_ne!(inside, 0, "child must be verified inside isolated job");
    }
}

fn process_creation_time(process: HANDLE) -> io::Result<u64> {
    const ZERO: FILETIME = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (ZERO, ZERO, ZERO, ZERO);
    // SAFETY: `process` is a live handle and all four outputs are valid.
    let ok = unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

fn process_image_path(process: HANDLE) -> io::Result<PathBuf> {
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: `process` is live and `length` is `buffer`'s capacity in UTF-16 units.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    fs::canonicalize(String::from_utf16_lossy(&buffer[..length as usize]))
}

fn wait_handle(process: HANDLE, bound: Duration) -> u32 {
    let millis = u32::try_from(bound.as_millis()).expect("bound fits u32");
    // SAFETY: caller keeps `process` open for the duration of the wait.
    unsafe { WaitForSingleObject(process, millis) }
}

fn spawn_line_reader(stream: impl io::Read + Send + 'static) -> Receiver<String> {
    let (send, receive) = mpsc::channel();
    // Never joined; every read below is bounded by TIMEOUT.
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    receive
}

struct OwnedChild {
    phase: &'static str,
    child: Child,
    pid: u32,
    handle_addr: usize,
    created: u64,
    image: PathBuf,
    stdin: Option<ChildStdin>,
    stdout: Receiver<String>,
    stderr: Receiver<String>,
}

impl OwnedChild {
    fn spawn(
        job: &Job,
        phase: &'static str,
        mode: &str,
        state_dir: &Path,
        save_dir: &Path,
        backup_id: &str,
    ) -> Self {
        let exe = std::env::current_exe().expect("test binary path");
        let expected_image = fs::canonicalize(&exe).expect("canonical test binary path");
        let mut child = Command::new(&exe)
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(ENV_MODE, mode)
            .env(ENV_STATE, state_dir)
            .env(ENV_SAVE, save_dir)
            .env(ENV_BACKUP, backup_id)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn save-proof child");
        let raw = child.as_raw_handle();
        let pid = child.id();
        let handle_addr = raw as usize;
        let created = process_creation_time(raw).expect("child start time");
        let image = process_image_path(raw).expect("child image path");
        assert_eq!(image, expected_image, "child image mismatch at launch");
        job.assign_and_verify(raw);
        let parent_pid = std::process::id();
        evidence(&format!(
            "child-launch phase={phase} mode={mode} parent_pid={parent_pid} \
             pid={pid} handle=0x{handle_addr:x} created={created} image={image:?} in_job=true"
        ));
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = spawn_line_reader(child.stdout.take().expect("piped stdout"));
        let stderr = spawn_line_reader(child.stderr.take().expect("piped stderr"));
        writeln!(stdin, "go").expect("release contained child");
        stdin.flush().expect("flush go");
        Self {
            phase,
            child,
            pid,
            handle_addr,
            created,
            image,
            stdin: Some(stdin),
            stdout,
            stderr,
        }
    }

    fn verify_same_identity(&self) -> bool {
        let raw = self.child.as_raw_handle();
        self.child.id() == self.pid
            && raw as usize == self.handle_addr
            && process_creation_time(raw).ok() == Some(self.created)
            && process_image_path(raw).ok().as_ref() == Some(&self.image)
    }

    fn send_line(&mut self, text: &str) {
        let stdin = self.stdin.as_mut().expect("child stdin open");
        writeln!(stdin, "{text}").expect("write control line");
        stdin.flush().expect("flush control line");
    }

    fn drain_stderr_bounded(&mut self, wait_exit: bool) -> (Option<i32>, Vec<String>) {
        const MAX_STDERR_LINES: usize = 64;
        let mut errs = Vec::new();
        if wait_exit {
            let deadline = Instant::now() + CLEANUP_TIMEOUT;
            let _ = wait_handle(self.child.as_raw_handle(), CLEANUP_TIMEOUT);
            while errs.len() < MAX_STDERR_LINES {
                match self
                    .stderr
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    Ok(line) => errs.push(line),
                    Err(_) => break,
                }
            }
        } else {
            while errs.len() < MAX_STDERR_LINES {
                match self.stderr.try_recv() {
                    Ok(line) => errs.push(line),
                    Err(_) => break,
                }
            }
        }
        let exit_code = self
            .child
            .try_wait()
            .ok()
            .flatten()
            .and_then(|status| status.code());
        (exit_code, errs)
    }

    fn expect_stdout_line(&mut self, prefix: &str) -> String {
        let deadline = Instant::now() + TIMEOUT;
        let mut seen = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.stdout.recv_timeout(remaining) {
                Ok(line) if line.starts_with(prefix) => return line,
                Ok(line) => seen.push(line),
                Err(error) => {
                    let disconnected = error == RecvTimeoutError::Disconnected;
                    let (exit_code, stderr_lines) = self.drain_stderr_bounded(disconnected);
                    panic!(
                        "phase {}: no line starting with {prefix:?} ({error}); \
                         exit_code={exit_code:?}; stdout={seen:?}; stderr={stderr_lines:?}",
                        self.phase
                    );
                }
            }
        }
    }

    fn terminate_verified(&mut self, exit_code: u32) {
        assert!(
            self.child.try_wait().expect("poll child").is_none(),
            "child {} must still be alive before abrupt termination",
            self.phase
        );
        assert!(
            self.verify_same_identity(),
            "child {} identity changed before termination",
            self.phase
        );
        // SAFETY: our own verified process handle, opened by `spawn`.
        let ok = unsafe { TerminateProcess(self.child.as_raw_handle(), exit_code) };
        assert_ne!(
            ok,
            0,
            "TerminateProcess({}): {}",
            self.phase,
            io::Error::last_os_error()
        );
        assert_eq!(
            wait_handle(self.child.as_raw_handle(), CLEANUP_TIMEOUT),
            WAIT_OBJECT_0,
            "child {} did not exit after TerminateProcess",
            self.phase
        );
        let status = self
            .child
            .try_wait()
            .expect("reap terminated child")
            .expect("terminated child has status");
        assert_eq!(status.code(), Some(exit_code as i32));
        evidence(&format!(
            "child-terminated phase={} pid={} handle=0x{:x} exit_code={exit_code}",
            self.phase, self.pid, self.handle_addr
        ));
    }

    fn wait_exit_code(&mut self) -> i32 {
        drop(self.stdin.take());
        assert_eq!(
            wait_handle(self.child.as_raw_handle(), TIMEOUT),
            WAIT_OBJECT_0,
            "child {} did not exit within timeout",
            self.phase
        );
        let status = self
            .child
            .try_wait()
            .expect("read child status")
            .expect("child has exited");
        let code = status.code().expect("Windows exit code");
        if code != 0 && code != EXIT_COLLISION {
            let mut errs = Vec::new();
            while let Ok(line) = self.stderr.try_recv() {
                errs.push(line);
            }
            evidence(&format!(
                "child-stderr phase={} code={code} lines={errs:?}",
                self.phase
            ));
        }
        code
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        if !self.verify_same_identity() {
            evidence(&format!(
                "cleanup-uncertain phase={} pid={} handle=0x{:x}; reporting without termination",
                self.phase, self.pid, self.handle_addr
            ));
            return;
        }
        // SAFETY: identity rechecked against our own held handle immediately above.
        if unsafe { TerminateProcess(self.child.as_raw_handle(), 1) } == 0 {
            evidence(&format!(
                "cleanup-terminate-failed phase={} pid={} error={}",
                self.phase,
                self.pid,
                io::Error::last_os_error()
            ));
            return;
        }
        if wait_handle(self.child.as_raw_handle(), CLEANUP_TIMEOUT) != WAIT_OBJECT_0 {
            evidence(&format!(
                "cleanup-wait-timeout phase={} pid={}; isolated job close will end it",
                self.phase, self.pid
            ));
        }
    }
}

/// Stable NTFS object identity across renames (`dwVolumeSerialNumber` + 64-bit
/// `nFileIndex`). Deliberately excludes `ftCreationTime`, which NTFS filename
/// tunneling (KB 172190 / MS-FSA) can copy from a recent occupant when renaming
/// onto a recently vacated name; full SHA-256/byte checks and single-link /
/// non-reparse checks remain enforced on every read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct FileIdentity {
    volume_serial: u32,
    file_index: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Fingerprint {
    identity: FileIdentity,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StateOwner {
    root_path: String,
    root_identity: FileIdentity,
    lock_identity: FileIdentity,
    token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct GeneratedSave {
    owner: StateOwner,
    save_path: String,
    save_identity: FileIdentity,
    initial_slot: FileIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BackupReceipt {
    save: GeneratedSave,
    directory: FileIdentity,
    generation: String,
    bytes: Fingerprint,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RestoreWitness {
    protocol_version: String,
    save: GeneratedSave,
    directory: FileIdentity,
    generation: String,
    old: Fingerprint,
    new: Fingerprint,
    pre_copy: Fingerprint,
    external_stage: String,
    external_park: String,
}

#[derive(Debug)]
enum RenameError {
    Collision {
        ntstatus: u32,
        dos_error: u32,
    },
    Other {
        ntstatus: u32,
        dos_error: u32,
        io: io::Error,
    },
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn canonical_digest(value: &str) -> bool {
    let mut raw = [0u8; 32];
    hex::decode_to_slice(value, &mut raw).is_ok() && hex::encode(raw) == value
}

fn require_simple_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['\\', '/', ':', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid simple entry name: {name:?}"),
        ));
    }
    Ok(())
}

fn require_local_ntfs(path: &Path) -> io::Result<String> {
    let canonical = fs::canonicalize(path)?;
    let text = canonical
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 canonical path"))?
        .to_owned();
    let dos_path = text
        .strip_prefix(r"\\?\")
        .ok_or_else(|| io::Error::other(format!("expected verbatim path, got {text:?}")))?;
    if dos_path.starts_with("UNC\\") {
        return Err(io::Error::other("UNC paths are refused"));
    }
    let format = volume_format(Path::new(dos_path));
    if format != VolumeFormat::Ntfs {
        return Err(io::Error::other(format!(
            "local NTFS volume required, got {format:?}"
        )));
    }
    Ok(text)
}

fn normalized_handle_path(file: &File) -> io::Result<String> {
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: `file` is live and `buffer` holds `buffer.len()` UTF-16 units.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    if len >= buffer.len() {
        return Err(io::Error::other("normalized handle path exceeded buffer"));
    }
    String::from_utf16(&buffer[..len])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-16 handle path"))
}

fn handle_info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: `file` is live and `info` is valid writable storage.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `GetFileInformationByHandle` succeeded and initialized `info`.
    Ok(unsafe { info.assume_init() })
}

fn identity_from_info(info: &BY_HANDLE_FILE_INFORMATION) -> FileIdentity {
    FileIdentity {
        volume_serial: info.dwVolumeSerialNumber,
        file_index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    }
}

fn regular_identity(file: &File) -> io::Result<FileIdentity> {
    let info = handle_info(file)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0
        || info.nNumberOfLinks != 1
    {
        return Err(io::Error::other(
            "expected one regular, non-reparse, single-link file",
        ));
    }
    Ok(identity_from_info(&info))
}

fn directory_identity(file: &File) -> io::Result<FileIdentity> {
    let info = handle_info(file)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
    {
        return Err(io::Error::other("expected a non-reparse directory"));
    }
    Ok(identity_from_info(&info))
}

struct AnchoredDir {
    path: PathBuf,
    canonical: String,
    handle: File,
    identity: FileIdentity,
}

impl AnchoredDir {
    fn open(path: &Path) -> io::Result<Self> {
        let canonical = require_local_ntfs(path)?;
        let handle = OpenOptions::new()
            .access_mode(DIR_ACCESS)
            .share_mode(DIR_SHARE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&canonical)?;
        let identity = directory_identity(&handle)?;
        if normalized_handle_path(&handle)? != canonical {
            return Err(io::Error::other("directory path spelling changed"));
        }
        Ok(Self {
            path: PathBuf::from(&canonical),
            canonical,
            handle,
            identity,
        })
    }

    fn nt_open_relative(
        &self,
        name: &str,
        access: u32,
        share: u32,
        options: u32,
    ) -> Result<File, i32> {
        self.nt_relative(name, access, share, FILE_OPEN, options)
    }

    fn nt_relative(
        &self,
        name: &str,
        access: u32,
        share: u32,
        disposition: u32,
        options: u32,
    ) -> Result<File, i32> {
        require_simple_name(name).expect("simple relative name");
        let wide: Vec<u16> = OsStr::new(name).encode_wide().collect();
        let len = u16::try_from(wide.len() * size_of::<u16>()).expect("name length fits u16");
        let unicode = UNICODE_STRING {
            Length: len,
            MaximumLength: len,
            Buffer: wide.as_ptr().cast_mut(),
        };
        let attrs = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: self.handle.as_raw_handle(),
            ObjectName: &unicode,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: ptr::null(),
            SecurityQualityOfService: ptr::null(),
        };
        let mut raw: HANDLE = ptr::null_mut();
        let mut status_block = MaybeUninit::<IO_STATUS_BLOCK>::zeroed();
        // SAFETY: `self.handle`, `attrs`, and `unicode` stay valid for the call.
        let status = unsafe {
            NtCreateFile(
                &mut raw,
                access,
                &attrs,
                status_block.as_mut_ptr(),
                ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                share,
                disposition,
                options,
                ptr::null(),
                0,
            )
        };
        if status < 0 {
            return Err(status);
        }
        assert!(
            !raw.is_null() && raw != INVALID_HANDLE_VALUE,
            "NtCreateFile succeeded without returning a handle"
        );
        // SAFETY: `NtCreateFile` returned a fresh handle owned by this caller.
        Ok(unsafe { File::from_raw_handle(raw) })
    }

    fn open_child_dir(&self, name: &str) -> io::Result<Self> {
        let handle = self
            .nt_open_relative(
                name,
                DIR_ACCESS,
                DIR_SHARE,
                FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            )
            .map_err(ntstatus_to_io)?;
        let identity = directory_identity(&handle)?;
        let canonical = normalized_handle_path(&handle)?;
        let expected = self.path.join(name);
        if Path::new(&canonical) != expected {
            return Err(io::Error::other("child directory path spelling changed"));
        }
        Ok(Self {
            path: expected,
            canonical,
            handle,
            identity,
        })
    }

    fn create_child_dir(&self, name: &str) -> io::Result<Self> {
        require_simple_name(name)?;
        fs::create_dir(self.path.join(name))?;
        self.open_child_dir(name)
    }

    /// Returns `Ok(true)` ONLY when the kernel reports `STATUS_OBJECT_NAME_NOT_FOUND`.
    fn is_proven_absent(&self, name: &str) -> io::Result<bool> {
        match self.nt_open_relative(
            name,
            FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            ALL_SHARE,
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        ) {
            Ok(_present) => Ok(false),
            Err(STATUS_OBJECT_NAME_NOT_FOUND) => Ok(true),
            Err(other) => Err(ntstatus_to_io(other)),
        }
    }

    fn attribute_identity(&self, name: &str) -> io::Result<FileIdentity> {
        let file = self
            .nt_open_relative(
                name,
                FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                ALL_SHARE,
                FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            )
            .map_err(ntstatus_to_io)?;
        regular_identity(&file)
    }

    fn read_regular(&self, name: &str) -> io::Result<(Fingerprint, Vec<u8>)> {
        let file = self
            .nt_open_relative(
                name,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                ALL_SHARE,
                FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            )
            .map_err(ntstatus_to_io)?;
        let identity = regular_identity(&file)?;
        let mut bytes = Vec::new();
        (&file).take(SAVE_LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > SAVE_LIMIT {
            return Err(io::Error::other("file exceeds synthetic save size limit"));
        }
        if regular_identity(&file)? != identity {
            return Err(io::Error::other("file identity changed during read"));
        }
        Ok((
            Fingerprint {
                identity,
                sha256: sha256_hex(&bytes),
            },
            bytes,
        ))
    }

    fn write_new_synced(&self, name: &str, bytes: &[u8]) -> io::Result<Fingerprint> {
        require_simple_name(name)?;
        if !self.is_proven_absent(name)? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("refusing to overwrite existing {name:?}"),
            ));
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path.join(name))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        let (fingerprint, readback) = self.read_regular(name)?;
        if readback != bytes {
            return Err(io::Error::other("write readback mismatch"));
        }
        Ok(fingerprint)
    }

    fn write_new_json<T: Serialize + DeserializeOwned + PartialEq>(
        &self,
        name: &str,
        value: &T,
    ) -> io::Result<Fingerprint> {
        let bytes = serde_json::to_vec(value)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let fingerprint = self.write_new_synced(name, &bytes)?;
        if self.read_json::<T>(name)? != *value {
            return Err(io::Error::other("JSON readback mismatch"));
        }
        Ok(fingerprint)
    }

    fn read_json<T: DeserializeOwned>(&self, name: &str) -> io::Result<T> {
        let (_, bytes) = self.read_regular(name)?;
        serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    /// Handle-anchored same-directory no-overwrite rename via
    /// `NtSetInformationFile(FileRenameInformation, ReplaceIfExists = 0)`.
    fn rename_no_overwrite(
        &self,
        from_name: &str,
        expected_source: FileIdentity,
        is_dir: bool,
        to_name: &str,
    ) -> Result<(), RenameError> {
        require_simple_name(from_name).expect("valid source name");
        require_simple_name(to_name).expect("valid target name");
        let type_flag = if is_dir {
            FILE_DIRECTORY_FILE
        } else {
            FILE_NON_DIRECTORY_FILE
        };
        let source = self
            .nt_open_relative(
                from_name,
                DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                ALL_SHARE,
                type_flag | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            )
            .map_err(ntstatus_rename_error)?;
        let actual_id = if is_dir {
            directory_identity(&source)
        } else {
            regular_identity(&source)
        }
        .expect("read source identity before native rename");
        assert_eq!(
            actual_id, expected_source,
            "source identity changed before native rename {from_name:?} -> {to_name:?}"
        );

        let target_wide: Vec<u16> = OsStr::new(to_name).encode_wide().collect();
        let name_bytes = target_wide.len() * size_of::<u16>();
        let name_len = u32::try_from(name_bytes).expect("target name length fits u32");
        let buffer_len = size_of::<FILE_RENAME_INFORMATION>() + name_bytes;
        let mut buffer = vec![0u64; buffer_len.div_ceil(size_of::<u64>())];
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        // SAFETY: `buffer` is aligned and large enough for `FILE_RENAME_INFORMATION`
        // plus the trailing UTF-16 `target_wide` name.
        unsafe {
            (*info).Anonymous = FILE_RENAME_INFORMATION_0 { ReplaceIfExists: 0 };
            (*info).RootDirectory = self.handle.as_raw_handle();
            (*info).FileNameLength = name_len;
            ptr::copy_nonoverlapping(
                target_wide.as_ptr(),
                ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
                target_wide.len(),
            );
        }
        let mut io_status = MaybeUninit::<IO_STATUS_BLOCK>::zeroed();
        // SAFETY: `source` and `self.handle` are live and `info` has size `buffer_len`.
        let status = unsafe {
            NtSetInformationFile(
                source.as_raw_handle(),
                io_status.as_mut_ptr(),
                info.cast::<c_void>(),
                u32::try_from(buffer_len).expect("buffer length fits u32"),
                FileRenameInformation,
            )
        };
        if status == STATUS_OBJECT_NAME_COLLISION {
            // SAFETY: `RtlNtStatusToDosError` has no preconditions.
            let dos_error = unsafe { RtlNtStatusToDosError(status) };
            return Err(RenameError::Collision {
                ntstatus: status as u32,
                dos_error,
            });
        }
        if status < 0 {
            return Err(ntstatus_rename_error(status));
        }
        Ok(())
    }
}

fn ntstatus_to_io(status: i32) -> io::Error {
    // SAFETY: `RtlNtStatusToDosError` has no preconditions.
    let dos = unsafe { RtlNtStatusToDosError(status) };
    io::Error::from_raw_os_error(dos as i32)
}

fn ntstatus_rename_error(status: i32) -> RenameError {
    // SAFETY: `RtlNtStatusToDosError` has no preconditions.
    let dos_error = unsafe { RtlNtStatusToDosError(status) };
    RenameError::Other {
        ntstatus: status as u32,
        dos_error,
        io: io::Error::from_raw_os_error(dos_error as i32),
    }
}

fn verify_store_and_save(
    state_dir: &AnchoredDir,
    save_dir: &AnchoredDir,
    backup_id: &str,
) -> (GeneratedSave, BackupReceipt, Vec<u8>) {
    let owner: StateOwner = state_dir.read_json(STATE_FILE).expect("read state owner");
    assert_eq!(owner.root_path, state_dir.canonical);
    assert_eq!(owner.root_identity, state_dir.identity);
    assert_eq!(
        state_dir
            .attribute_identity(LOCK_FILE_NAME)
            .expect("attribute-only lock identity under active share_mode(0)"),
        owner.lock_identity
    );

    let save: GeneratedSave = save_dir
        .read_json(GENERATED_FILE)
        .expect("read generated save receipt");
    assert_eq!(save.owner, owner);
    assert_eq!(save.save_path, save_dir.canonical);
    assert_eq!(save.save_identity, save_dir.identity);

    let backup_dir = state_dir
        .open_child_dir(backup_id)
        .expect("open backup directory");
    let backup: BackupReceipt = backup_dir.read_json(RECEIPT).expect("read backup receipt");
    assert_eq!(backup.save, save);
    assert_eq!(backup.directory, backup_dir.identity);
    assert_eq!(backup.generation, backup_id);
    assert!(canonical_digest(&backup.bytes.sha256));
    let (backup_fp, backup_bytes) = backup_dir.read_regular(SLOT).expect("read backup bytes");
    assert_eq!(backup_fp, backup.bytes);
    (save, backup, backup_bytes)
}

fn load_and_verify_witness(
    state_dir: &AnchoredDir,
    save: &GeneratedSave,
    backup_id: &str,
    backup_bytes: &[u8],
) -> (AnchoredDir, RestoreWitness) {
    let tx_name = format!("restore-{backup_id}");
    let tx_dir = state_dir
        .open_child_dir(&tx_name)
        .expect("open restore witness directory");
    let witness: RestoreWitness = tx_dir.read_json(RECEIPT).expect("read restore witness");
    assert_eq!(witness.protocol_version, PROTOCOL_VERSION);
    assert_eq!(witness.save, *save);
    assert_eq!(witness.directory, tx_dir.identity);
    assert_eq!(witness.generation, backup_id);
    assert_ne!(witness.external_stage, witness.external_park);
    assert!(canonical_digest(&witness.old.sha256));
    assert!(canonical_digest(&witness.new.sha256));
    assert!(canonical_digest(&witness.pre_copy.sha256));
    assert_eq!(witness.new.sha256, sha256_hex(backup_bytes));
    assert_eq!(witness.pre_copy.sha256, witness.old.sha256);
    let (pre_copy_fp, _) = tx_dir.read_regular(SLOT).expect("read pre_copy");
    assert_eq!(pre_copy_fp, witness.pre_copy);
    (tx_dir, witness)
}

fn read_stdin_command() -> Option<String> {
    let mut line = String::new();
    match io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim().to_owned()),
    }
}

fn run_child_role(mode: &str) {
    if read_stdin_command().as_deref() != Some("go") {
        return;
    }
    let state_path = PathBuf::from(std::env::var_os(ENV_STATE).expect("state path"));
    let save_path = PathBuf::from(std::env::var_os(ENV_SAVE).expect("save path"));
    let backup_id = std::env::var(ENV_BACKUP).expect("backup id");

    let _lock = instance_lock::acquire(&state_path).expect("acquire instance lock");
    let state_dir = AnchoredDir::open(&state_path).expect("open state dir");
    let save_dir = AnchoredDir::open(&save_path).expect("open save dir");
    let (save, _backup, backup_bytes) = verify_store_and_save(&state_dir, &save_dir, &backup_id);

    match mode {
        "park-and-pause" => {
            let tx_name = format!("restore-{backup_id}");
            assert!(
                state_dir.is_proven_absent(&tx_name).expect("tx absent"),
                "witness must not exist yet"
            );
            let (old_fp, old_bytes) = save_dir.read_regular(SLOT).expect("read live slot");
            assert_eq!(old_fp.identity, save.initial_slot);

            let stage_dir_name = format!("stage-{}", Ulid::new());
            let stage_dir = state_dir
                .create_child_dir(&stage_dir_name)
                .expect("create witness stage dir");
            let stage_dir_id = stage_dir.identity;
            let pre_copy = stage_dir
                .write_new_synced(SLOT, &old_bytes)
                .expect("write synced pre_copy");
            assert_eq!(pre_copy.sha256, old_fp.sha256);

            let external_stage = format!(".indie-restore-stage-{}", Ulid::new());
            let external_park = format!(".indie-restore-park-{}", Ulid::new());
            assert_ne!(external_stage, external_park);
            let new_fp = save_dir
                .write_new_synced(&external_stage, &backup_bytes)
                .expect("stage backup bytes inside save dir");
            assert!(
                save_dir
                    .is_proven_absent(&external_park)
                    .expect("verify park name absent"),
                "park name must be absent before witness commit"
            );

            let witness = RestoreWitness {
                protocol_version: PROTOCOL_VERSION.to_owned(),
                save,
                directory: stage_dir_id,
                generation: backup_id,
                old: old_fp,
                new: new_fp,
                pre_copy,
                external_stage,
                external_park,
            };
            stage_dir
                .write_new_json(RECEIPT, &witness)
                .expect("write synced witness receipt");
            // Drop handle on stage dir before renaming it (DIR_SHARE omits DELETE).
            drop(stage_dir);

            // Re-verify live slot immediately before witness publish.
            assert_eq!(
                save_dir.read_regular(SLOT).expect("recheck live").0,
                witness.old
            );
            state_dir
                .rename_no_overwrite(&stage_dir_name, stage_dir_id, true, &tx_name)
                .expect("publish witness directory without overwrite");

            // Step 1: real same-directory no-overwrite rename parking slot.dat.
            save_dir
                .rename_no_overwrite(SLOT, witness.old.identity, false, &witness.external_park)
                .expect("Step 1 same-directory park rename");

            // Positive handshake at the vacant-name boundary, then block until
            // parent terminates this process (or closes stdin on parent failure).
            println!(
                "{READY_PARKED_PREFIX}{} {}",
                witness.external_park, witness.external_stage
            );
            io::stdout().flush().expect("flush parked handshake");
            let _ = read_stdin_command();
        }
        "pause-before-publish" => {
            let (tx_dir, witness) =
                load_and_verify_witness(&state_dir, &save, &backup_id, &backup_bytes);
            assert!(
                tx_dir.is_proven_absent(COMPLETE).expect("complete absent"),
                "completion receipt must not exist yet"
            );
            assert!(
                save_dir.is_proven_absent(SLOT).expect("vacant slot check"),
                "slot.dat must be proven vacant before Step 2"
            );
            assert_eq!(
                save_dir
                    .read_regular(&witness.external_stage)
                    .expect("verify staged")
                    .0,
                witness.new
            );
            assert_eq!(
                save_dir
                    .read_regular(&witness.external_park)
                    .expect("verify parked")
                    .0,
                witness.old
            );

            println!("{READY_BEFORE_PUBLISH}");
            io::stdout()
                .flush()
                .expect("flush before-publish handshake");
            if read_stdin_command().as_deref() != Some("resume") {
                return;
            }

            // Step 2: must hit exact native STATUS_OBJECT_NAME_COLLISION after
            // parent planted a late synthetic file at slot.dat.
            match save_dir.rename_no_overwrite(
                &witness.external_stage,
                witness.new.identity,
                false,
                SLOT,
            ) {
                Err(RenameError::Collision {
                    ntstatus,
                    dos_error,
                }) => {
                    println!("{COLLISION_PREFIX}ntstatus=0x{ntstatus:08x} dos={dos_error}");
                    let _ = io::stdout().flush();
                    let _ = io::stderr().flush();
                    std::process::exit(EXIT_COLLISION);
                }
                Err(RenameError::Other {
                    ntstatus,
                    dos_error,
                    io,
                }) => {
                    eprintln!(
                        "unexpected native error ntstatus=0x{ntstatus:08x} dos={dos_error}: {io}"
                    );
                    let _ = io::stderr().flush();
                    std::process::exit(EXIT_UNEXPECTED);
                }
                Ok(()) => {
                    eprintln!("second rename unexpectedly succeeded over late colliding file");
                    let _ = io::stderr().flush();
                    std::process::exit(EXIT_UNEXPECTED);
                }
            }
        }
        "finish" => {
            let (tx_dir, witness) =
                load_and_verify_witness(&state_dir, &save, &backup_id, &backup_bytes);
            assert!(tx_dir.is_proven_absent(COMPLETE).expect("complete absent"));
            assert!(
                save_dir.is_proven_absent(SLOT).expect("vacant slot check"),
                "slot.dat must be vacant after collision was moved aside"
            );
            assert_eq!(
                save_dir
                    .read_regular(&witness.external_stage)
                    .expect("verify staged")
                    .0,
                witness.new
            );
            assert_eq!(
                save_dir
                    .read_regular(&witness.external_park)
                    .expect("verify parked")
                    .0,
                witness.old
            );

            // Step 2: real same-directory no-overwrite publish to slot.dat.
            save_dir
                .rename_no_overwrite(&witness.external_stage, witness.new.identity, false, SLOT)
                .expect("Step 2 same-directory publish rename");

            assert!(save_dir
                .is_proven_absent(&witness.external_stage)
                .expect("stage absent after Step 2"));
            let (live_fp, live_bytes) = save_dir.read_regular(SLOT).expect("read restored slot");
            assert_eq!(live_fp, witness.new);
            assert_eq!(live_bytes, backup_bytes);
            assert_eq!(
                save_dir
                    .read_regular(&witness.external_park)
                    .expect("recheck parked")
                    .0,
                witness.old
            );

            // Stage and publish complete.json via handle-anchored no-overwrite rename.
            let temp_complete = format!("stage-record-{}", Ulid::new());
            let temp_fp = tx_dir
                .write_new_json(&temp_complete, &witness)
                .expect("stage complete.json");
            tx_dir
                .rename_no_overwrite(&temp_complete, temp_fp.identity, false, COMPLETE)
                .expect("publish complete.json without overwrite");
            assert_eq!(
                tx_dir
                    .read_json::<RestoreWitness>(COMPLETE)
                    .expect("read complete.json"),
                witness
            );

            println!("{COMPLETED_LINE}");
            io::stdout().flush().expect("flush completed line");
        }
        "reread" => {
            let (tx_dir, witness) =
                load_and_verify_witness(&state_dir, &save, &backup_id, &backup_bytes);
            let completed: RestoreWitness = tx_dir
                .read_json(COMPLETE)
                .expect("read published complete.json");
            assert_eq!(completed, witness);
            assert!(save_dir
                .is_proven_absent(&witness.external_stage)
                .expect("stage stays absent"));
            let (live_fp, live_bytes) = save_dir.read_regular(SLOT).expect("reread live slot");
            assert_eq!(live_fp, witness.new);
            assert_eq!(live_bytes, backup_bytes);
            let (park_fp, park_bytes) = save_dir
                .read_regular(&witness.external_park)
                .expect("reread parked original");
            assert_eq!(park_fp, witness.old);
            assert_eq!(park_bytes, PREDECESSOR);
            let (pre_fp, pre_bytes) = tx_dir.read_regular(SLOT).expect("reread pre_copy");
            assert_eq!(pre_fp, witness.pre_copy);
            assert_eq!(pre_bytes, PREDECESSOR);

            println!("{REREAD_LINE}");
            io::stdout().flush().expect("flush reread line");
        }
        other => panic!("unknown save-proof role mode: {other:?}"),
    }
}

type TreeSnapshot = BTreeMap<PathBuf, (FileIdentity, Vec<u8>)>;

fn snapshot_tree(dir: &AnchoredDir, prefix: &Path, out: &mut TreeSnapshot) {
    let mut entries: Vec<_> = fs::read_dir(&dir.path)
        .expect("list directory")
        .map(|entry| entry.expect("dir entry"))
        .collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().into_string().expect("UTF-8 name");
        let rel = prefix.join(&name);
        let file_type = entry.file_type().expect("entry file type");
        if file_type.is_dir() {
            let child = dir.open_child_dir(&name).expect("open child dir");
            snapshot_tree(&child, &rel, out);
        } else {
            let (fp, bytes) = dir.read_regular(&name).expect("snapshot regular file");
            out.insert(rel, (fp.identity, bytes));
        }
    }
}

fn dir_names(path: &Path) -> Vec<OsString> {
    let mut names: Vec<_> = fs::read_dir(path)
        .expect("read dir names")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    names.sort();
    names
}

#[test]
fn windows_pinned_fixture_launch_then_no_overwrite_restore_preserves_every_save_version() {
    if let Some(mode) = std::env::var_os(ENV_MODE) {
        run_child_role(mode.to_str().expect("UTF-8 mode"));
        return;
    }

    let tmp = TempDir::new().expect("isolated temporary directory");
    let state_path = tmp.path().join("state");
    let save_path = tmp.path().join("save");
    fs::create_dir(&state_path).expect("create state dir");
    fs::create_dir(&save_path).expect("create save dir");

    let state_dir = AnchoredDir::open(&state_path).expect("anchor state dir on NTFS");
    let save_dir = AnchoredDir::open(&save_path).expect("anchor save dir on NTFS");

    // Seed instance.lock and state owner receipt.
    let lock_fp = state_dir
        .write_new_synced(LOCK_FILE_NAME, b"")
        .expect("seed instance.lock");
    let owner = StateOwner {
        root_path: state_dir.canonical.clone(),
        root_identity: state_dir.identity,
        lock_identity: lock_fp.identity,
        token: Ulid::new().to_string(),
    };
    state_dir
        .write_new_json(STATE_FILE, &owner)
        .expect("write state owner receipt");

    // Generate synthetic external save (ORIGINAL), record an immutable backup,
    // then edit slot.dat in place to PREDECESSOR (keeping the same NTFS file ID).
    let initial_fp = save_dir
        .write_new_synced(SLOT, ORIGINAL)
        .expect("write synthetic initial slot");
    let generated_save = GeneratedSave {
        owner,
        save_path: save_dir.canonical.clone(),
        save_identity: save_dir.identity,
        initial_slot: initial_fp.identity,
    };
    save_dir
        .write_new_json(GENERATED_FILE, &generated_save)
        .expect("write generated save binding");

    let backup_id = format!("backup-{}", Ulid::new());
    let backup_dir = state_dir
        .create_child_dir(&backup_id)
        .expect("create backup dir");
    let backup_file_fp = backup_dir
        .write_new_synced(SLOT, ORIGINAL)
        .expect("write immutable backup bytes");
    let backup_receipt = BackupReceipt {
        save: generated_save,
        directory: backup_dir.identity,
        generation: backup_id.clone(),
        bytes: backup_file_fp.clone(),
    };
    backup_dir
        .write_new_json(RECEIPT, &backup_receipt)
        .expect("write backup receipt");
    drop(backup_dir);

    let job = Job::create_owned();

    // Launch the fixture selected by a generated ZIP. It must exit before the
    // save is edited or restored, and must not touch either tree.
    {
        let snapshot = || {
            let mut tree = TreeSnapshot::new();
            snapshot_tree(&state_dir, Path::new("state"), &mut tree);
            snapshot_tree(&save_dir, Path::new("save"), &mut tree);
            tree
        };
        let before = snapshot();
        launch::generated_zip_to_fixture_exit(tmp.path(), &job);
        assert_eq!(snapshot(), before, "launch must not change state or save");
        evidence("verified-launch-left-state-and-save-unchanged");
    }

    // Edit slot.dat in place to PREDECESSOR while keeping initial_slot identity.
    {
        let mut slot_edit = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(save_dir.path.join(SLOT))
            .expect("edit slot.dat in place");
        slot_edit.write_all(PREDECESSOR).expect("write predecessor");
        slot_edit.sync_all().expect("sync predecessor");
    }
    let (predecessor_fp, predecessor_bytes) = save_dir.read_regular(SLOT).expect("read edited");
    assert_eq!(predecessor_fp.identity, initial_fp.identity);
    assert_eq!(predecessor_bytes, PREDECESSOR);
    assert_ne!(predecessor_fp.sha256, initial_fp.sha256);

    // Drop parent dir handles before child work; open fresh handles for assertions.
    drop(save_dir);
    drop(state_dir);

    // 1. Child 1 commits synced witness, executes Step 1 park rename, signals
    //    readiness at the vacant-name boundary, then is abruptly terminated.
    let mut child1 = OwnedChild::spawn(
        &job,
        "step1-park",
        "park-and-pause",
        &state_path,
        &save_path,
        &backup_id,
    );
    let ready = child1.expect_stdout_line(READY_PARKED_PREFIX);
    let mut parts = ready
        .strip_prefix(READY_PARKED_PREFIX)
        .expect("parked prefix")
        .split_whitespace();
    let park_name = parts.next().expect("park name").to_owned();
    let stage_name = parts.next().expect("stage name").to_owned();
    assert!(
        parts.next().is_none(),
        "unexpected trailing handshake tokens"
    );
    evidence(&format!(
        "handshake-parked park={park_name} stage={stage_name}"
    ));

    // Confirm slot.dat is vacant before terminating Child 1.
    {
        let save_check = AnchoredDir::open(&save_path).expect("open save dir during pause");
        assert!(
            save_check.is_proven_absent(SLOT).expect("vacant check"),
            "slot.dat must already be vacant at parked handshake"
        );
    }
    child1.terminate_verified(EXIT_TERMINATED_PARKED);

    // Verify post-termination vacant-window state on disk.
    let (staged_fp, pre_copy_fp) = {
        let state_check = AnchoredDir::open(&state_path).expect("open state after kill");
        let save_check = AnchoredDir::open(&save_path).expect("open save after kill");
        let tx_check = state_check
            .open_child_dir(&format!("restore-{backup_id}"))
            .expect("witness survived abrupt termination");
        assert!(tx_check.is_proven_absent(COMPLETE).expect("no complete"));
        assert!(save_check.is_proven_absent(SLOT).expect("slot vacant"));
        let (park_fp, park_bytes) = save_check.read_regular(&park_name).expect("read parked");
        assert_eq!(park_fp, predecessor_fp);
        assert_eq!(park_bytes, PREDECESSOR);
        let (stage_fp, stage_bytes) = save_check.read_regular(&stage_name).expect("read staged");
        assert_eq!(stage_bytes, ORIGINAL);
        assert_ne!(stage_fp.identity, predecessor_fp.identity);
        let (pre_fp, pre_bytes) = tx_check.read_regular(SLOT).expect("read pre_copy");
        assert_eq!(pre_bytes, PREDECESSOR);
        assert_eq!(pre_fp.sha256, predecessor_fp.sha256);
        (stage_fp, pre_fp)
    };

    // 2. Child 2 verifies vacant slot.dat, pauses positively BEFORE Step 2,
    //    parent plants late colliding slot.dat, Child 2 hits exact native
    //    STATUS_OBJECT_NAME_COLLISION (0xC0000035 / DOS 183).
    let mut child2 = OwnedChild::spawn(
        &job,
        "step2-collision",
        "pause-before-publish",
        &state_path,
        &save_path,
        &backup_id,
    );
    let _ = child2.expect_stdout_line(READY_BEFORE_PUBLISH);
    evidence("handshake-before-second-rename");

    // Plant late synthetic colliding file while Child 2 is paused after vacant check.
    let colliding_fp = {
        let save_late = AnchoredDir::open(&save_path).expect("open save for late collision");
        let fp = save_late
            .write_new_synced(SLOT, COLLIDING)
            .expect("create late colliding slot.dat");
        assert_ne!(fp.identity, predecessor_fp.identity);
        assert_ne!(fp.identity, staged_fp.identity);
        fp
    };

    child2.send_line("resume");
    let collision_line = child2.expect_stdout_line(COLLISION_PREFIX);
    let collision_code = child2.wait_exit_code();
    assert_eq!(
        collision_code, EXIT_COLLISION,
        "expected dedicated collision exit code {EXIT_COLLISION}, got {collision_code}"
    );
    let expected_collision = format!(
        "{COLLISION_PREFIX}ntstatus=0x{:08x} dos={ERROR_ALREADY_EXISTS}",
        STATUS_OBJECT_NAME_COLLISION as u32
    );
    assert_eq!(
        collision_line, expected_collision,
        "collision must be exact STATUS_OBJECT_NAME_COLLISION / ERROR_ALREADY_EXISTS"
    );
    evidence(&format!("verified-native-collision line={collision_line}"));

    // Assert ALL THREE identities and byte sets survived the refused rename unchanged.
    {
        let state_check = AnchoredDir::open(&state_path).expect("open state after collision");
        let save_check = AnchoredDir::open(&save_path).expect("open save after collision");
        let tx_check = state_check
            .open_child_dir(&format!("restore-{backup_id}"))
            .expect("open tx after collision");
        assert!(
            tx_check.is_proven_absent(COMPLETE).expect("no complete"),
            "refused collision must never write complete.json"
        );
        let (live_fp, live_bytes) = save_check.read_regular(SLOT).expect("read colliding live");
        assert_eq!(live_fp, colliding_fp);
        assert_eq!(live_bytes, COLLIDING);
        let (park_fp, park_bytes) = save_check.read_regular(&park_name).expect("read parked");
        assert_eq!(park_fp, predecessor_fp);
        assert_eq!(park_bytes, PREDECESSOR);
        let (stage_fp, stage_bytes) = save_check.read_regular(&stage_name).expect("read staged");
        assert_eq!(stage_fp, staged_fp);
        assert_eq!(stage_bytes, ORIGINAL);
        let (pre_fp, pre_bytes) = tx_check.read_regular(SLOT).expect("read pre_copy");
        assert_eq!(pre_fp, pre_copy_fp);
        assert_eq!(pre_bytes, PREDECESSOR);
        let backup_check = state_check
            .open_child_dir(&backup_id)
            .expect("open backup dir");
        let (bak_fp, bak_bytes) = backup_check.read_regular(SLOT).expect("read backup");
        assert_eq!(bak_fp, backup_file_fp);
        assert_eq!(bak_bytes, ORIGINAL);
    }

    // 3. Test moves its own colliding file aside (preserving its identity/bytes),
    //    then Child 3 completes Step 2 and publishes complete.json.
    let moved_collision = "moved-collision.dat";
    {
        let save_move = AnchoredDir::open(&save_path).expect("open save to move collision aside");
        save_move
            .rename_no_overwrite(SLOT, colliding_fp.identity, false, moved_collision)
            .expect("move test-created collision aside");
        assert!(save_move.is_proven_absent(SLOT).expect("slot vacant again"));
    }

    let mut child3 = OwnedChild::spawn(
        &job,
        "step2-continue",
        "finish",
        &state_path,
        &save_path,
        &backup_id,
    );
    let _ = child3.expect_stdout_line(COMPLETED_LINE);
    assert_eq!(
        child3.wait_exit_code(),
        0,
        "continuation child must succeed"
    );
    evidence("verified-continuation-completed");

    // Verify final post-completion state and capture full snapshot before reread.
    let mut state_before = TreeSnapshot::new();
    let mut save_before = TreeSnapshot::new();
    let state_names_before = dir_names(&state_path);
    let save_names_before = dir_names(&save_path);
    {
        let state_check = AnchoredDir::open(&state_path).expect("open state after finish");
        let save_check = AnchoredDir::open(&save_path).expect("open save after finish");
        let tx_check = state_check
            .open_child_dir(&format!("restore-{backup_id}"))
            .expect("open tx after finish");
        assert!(!tx_check
            .is_proven_absent(COMPLETE)
            .expect("complete exists"));
        assert!(save_check
            .is_proven_absent(&stage_name)
            .expect("stage consumed into slot.dat"));
        let (live_fp, live_bytes) = save_check.read_regular(SLOT).expect("read restored slot");
        assert_eq!(live_fp, staged_fp);
        assert_eq!(live_bytes, ORIGINAL);
        let (park_fp, park_bytes) = save_check.read_regular(&park_name).expect("read parked");
        assert_eq!(park_fp, predecessor_fp);
        assert_eq!(park_bytes, PREDECESSOR);
        let (moved_fp, moved_bytes) = save_check
            .read_regular(moved_collision)
            .expect("read moved collision");
        assert_eq!(moved_fp, colliding_fp);
        assert_eq!(moved_bytes, COLLIDING);
        snapshot_tree(&state_check, Path::new("state"), &mut state_before);
        snapshot_tree(&save_check, Path::new("save"), &mut save_before);
    }

    // 4. Child 4 performs an idempotent fresh-process reread verifying exact
    //    bytes/identities and leaving both trees completely unchanged.
    let mut child4 = OwnedChild::spawn(
        &job,
        "idempotent-reread",
        "reread",
        &state_path,
        &save_path,
        &backup_id,
    );
    let _ = child4.expect_stdout_line(REREAD_LINE);
    assert_eq!(child4.wait_exit_code(), 0, "idempotent reread must succeed");
    evidence("verified-idempotent-reread");

    let mut state_after = TreeSnapshot::new();
    let mut save_after = TreeSnapshot::new();
    {
        let state_check = AnchoredDir::open(&state_path).expect("open state after reread");
        let save_check = AnchoredDir::open(&save_path).expect("open save after reread");
        snapshot_tree(&state_check, Path::new("state"), &mut state_after);
        snapshot_tree(&save_check, Path::new("save"), &mut save_after);
    }
    assert_eq!(state_after, state_before, "reread must not mutate state");
    assert_eq!(save_after, save_before, "reread must not mutate save");
    assert_eq!(dir_names(&state_path), state_names_before);
    assert_eq!(dir_names(&save_path), save_names_before);
}
