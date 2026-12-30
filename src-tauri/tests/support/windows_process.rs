//! Owned Windows processes: a kill-on-close job, identity by handle, and a
//! child that is resumed only as the pinned program. Shared by the indie
//! closed-loop test and the `indie_first_use` example with its test.
//!
//! Not covered: a caller killed between child creation and job assignment.

// Each including crate uses a different part.
#![allow(dead_code)]

use std::ffi::{c_void, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::mem::{size_of, size_of_val};
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, QueryFullProcessImageNameW, ResumeThread,
    TerminateProcess, WaitForSingleObject, PROCESS_NAME_NATIVE, PROCESS_NAME_WIN32,
};

use super::windows_files::{regular_identity, AnchoredDir, FileIdentity, ALL_SHARE};
use super::windows_spawn::spawn_suspended;

const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const KILL_ON_JOB_CLOSE: u32 = 0x2000;
const EXTENDED_LIMIT_INFORMATION: i32 = 9;
const BASIC_ACCOUNTING_INFORMATION: i32 = 1;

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
    fn QueryInformationJobObject(
        job: *mut c_void,
        class: i32,
        information: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

/// Unbuffered evidence line visible in CI logs.
pub fn evidence(text: &str) {
    let _ = writeln!(io::stderr(), "save-proof-evidence {text}");
}

pub fn owned_handle(handle: HANDLE, what: &str) -> OwnedHandle {
    assert!(
        !handle.is_null() && handle != INVALID_HANDLE_VALUE,
        "{what}: {}",
        io::Error::last_os_error()
    );
    // SAFETY: a fresh, valid handle owned exclusively by this test.
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

pub struct Job(OwnedHandle);

#[repr(C)]
struct BasicAccounting {
    times: [i64; 4],
    page_faults: u32,
    total: u32,
    active: u32,
    terminated: u32,
}

impl Job {
    pub fn create_owned() -> Self {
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

    pub fn assign_and_verify(&self, process: HANDLE) {
        // SAFETY: both handles are live and owned by this process.
        let ok = unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) };
        assert_ne!(ok, 0, "assign child to job: {}", io::Error::last_os_error());
        assert!(self.contains(process).expect("verify job membership"));
    }

    pub fn handle(&self) -> HANDLE {
        self.0.as_raw_handle()
    }

    pub fn contains(&self, process: HANDLE) -> io::Result<bool> {
        let mut inside = 0;
        // SAFETY: both handles are live and `inside` is writable.
        if unsafe { IsProcessInJob(process, self.handle(), &mut inside) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(inside != 0)
    }

    #[cfg(test)]
    fn fixture_limits(&self) -> io::Result<ExtendedLimits> {
        // SAFETY: every field is an integer and the output has the required
        // size and alignment for JobObjectExtendedLimitInformation.
        let mut limits: ExtendedLimits = unsafe { std::mem::zeroed() };
        // SAFETY: the Job is held and the extended information buffer is valid.
        let ok = unsafe {
            QueryInformationJobObject(
                self.handle(),
                EXTENDED_LIMIT_INFORMATION,
                ptr::from_mut(&mut limits).cast(),
                size_of_val(&limits) as u32,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(limits)
    }

    /// A temporary query-only duplicate from the independently launched
    /// fixture owner. The observer must close it before the owner exits.
    #[cfg(test)]
    pub fn fixture_observation(handle: OwnedHandle) -> Self {
        Self(handle)
    }

    #[cfg(test)]
    pub fn verify_fixture_creation_cleanup(&self) -> io::Result<()> {
        if self.fixture_limits()?.basic.limit_flags != KILL_ON_JOB_CLOSE {
            return Err(io::Error::other("fixture creation cleanup is not armed"));
        }
        Ok(())
    }

    /// The owner-loss fixtures use a separate Job. The creation safety net
    /// is disabled only after independent exact fixture cleanup is qualified.
    /// The caller must establish that boundary before changing the limits.
    #[cfg(test)]
    pub fn disarm_fixture_creation_cleanup(&self) -> io::Result<()> {
        let mut limits = self.fixture_limits()?;
        if limits.basic.limit_flags != KILL_ON_JOB_CLOSE {
            return Err(io::Error::other("unexpected fixture creation limits"));
        }
        limits.basic.limit_flags = 0;
        // SAFETY: the private Job handle is held, and `limits` is the exact
        // extended information read from it above.
        let ok = unsafe {
            SetInformationJobObject(
                self.handle(),
                EXTENDED_LIMIT_INFORMATION,
                ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        self.verify_fixture_non_killing()
    }

    #[cfg(test)]
    pub fn verify_fixture_non_killing(&self) -> io::Result<()> {
        if self.fixture_limits()?.basic.limit_flags != 0 {
            return Err(io::Error::other("fixture Job is not non-killing"));
        }
        Ok(())
    }

    fn accounting(&self) -> io::Result<BasicAccounting> {
        // SAFETY: every field is an integer.
        let mut accounting: BasicAccounting = unsafe { std::mem::zeroed() };
        // SAFETY: the buffer has the size and alignment of this class.
        let ok = unsafe {
            QueryInformationJobObject(
                self.handle(),
                BASIC_ACCOUNTING_INFORMATION,
                ptr::from_mut(&mut accounting).cast(),
                size_of_val(&accounting) as u32,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(accounting)
    }

    /// Every process that was ever in this job, including exited ones.
    pub fn total_processes(&self) -> u32 {
        self.accounting().expect("job accounting").total
    }

    /// A fresh count of processes still active in this job.
    pub fn active_processes(&self) -> io::Result<u32> {
        Ok(self.accounting()?.active)
    }

    pub fn process_counts(&self) -> io::Result<(u32, u32)> {
        let accounting = self.accounting()?;
        Ok((accounting.total, accounting.active))
    }
}

pub fn process_creation_time(process: HANDLE) -> io::Result<u64> {
    pub const ZERO: FILETIME = FILETIME {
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

pub fn process_image_path(process: HANDLE) -> io::Result<PathBuf> {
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

pub fn wait_handle(process: HANDLE, bound: Duration) -> u32 {
    let millis = u32::try_from(bound.as_millis()).expect("bound fits u32");
    // SAFETY: caller keeps `process` open for the duration of the wait.
    unsafe { WaitForSingleObject(process, millis) }
}

pub fn spawn_line_reader(stream: impl io::Read + Send + 'static) -> Receiver<String> {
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

/// NTFS identity of the file behind the image the kernel reports, by device
/// name, so that no drive letter is involved.
pub fn image_identity(process: &OwnedHandle) -> io::Result<FileIdentity> {
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: `process` is live and `length` is the capacity of `buffer`.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_NATIVE,
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let native = String::from_utf16(&buffer[..length as usize])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "image name is not UTF-16"))?;
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(ALL_SHARE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(format!(r"\\?\GLOBALROOT{native}"))?;
    regular_identity(&file)
}

/// A child created suspended by this process, guarded from creation.
pub struct Fixture {
    pub process: OwnedHandle,
    thread: OwnedHandle,
    pub pid: u32,
    /// Creation time and image path.
    identity: Option<(u64, PathBuf)>,
    pub stdout: Receiver<String>,
}

impl Fixture {
    /// Create `dir\exe` suspended, with NUL, one pipe and `fence` as its only
    /// inherited handles and an empty environment.
    pub fn create_suspended(
        job: &Job,
        dir: &AnchoredDir,
        exe: &str,
        args: &[OsString],
        fence: &File,
    ) -> Self {
        let (reader, writer) = io::pipe().expect("fixture stdout pipe");
        let nul = File::open("NUL").expect("NUL");
        // Process creation gets the drive form of the canonical path.
        let drive_form = dir.canonical.strip_prefix(r"\\?\").expect("verbatim path");
        let dir = Path::new(drive_form);
        let child = spawn_suspended(
            &dir.join(exe),
            args,
            dir,
            [nul.as_raw_handle(), writer.as_raw_handle()],
            fence.as_raw_handle(),
            true,
        );
        drop((nul, writer));
        let mut fixture = Self {
            process: child.process,
            thread: child.thread,
            pid: child.pid,
            identity: None,
            stdout: spawn_line_reader(reader),
        };
        fixture.identity = fixture.current_identity();
        // Contain it before anything can fail: then either our own handle or
        // closing the job ends it.
        job.assign_and_verify(fixture.process.as_raw_handle());
        let (created, image) = fixture.identity.as_ref().expect("child identity");
        evidence(&format!(
            "fixture-created suspended parent_pid={} pid={} handle=0x{:x} created={created} \
             image={image:?} in_job=true",
            std::process::id(),
            fixture.pid,
            fixture.process.as_raw_handle() as usize,
        ));
        fixture
    }

    pub fn current_identity(&self) -> Option<(u64, PathBuf)> {
        let handle = self.process.as_raw_handle();
        process_creation_time(handle)
            .ok()
            .zip(process_image_path(handle).ok())
    }

    /// The only way to let the child run. The caller must still hold the pins
    /// on the file and on every directory above it.
    pub fn resume_if_image_is(&self, pinned: FileIdentity) -> io::Result<()> {
        let image = image_identity(&self.process)?;
        if image != pinned {
            return Err(io::Error::other(format!(
                "suspended image {image:?} is not the pinned file {pinned:?}"
            )));
        }
        // SAFETY: the thread handle came from this child's creation.
        let previous = unsafe { ResumeThread(self.thread.as_raw_handle()) };
        assert_eq!(previous, 1, "child must have been suspended exactly once");
        evidence(&format!(
            "fixture-resumed pid={} after image identity {image:?} matched",
            self.pid
        ));
        Ok(())
    }

    pub fn alive(&self) -> bool {
        wait_handle(self.process.as_raw_handle(), Duration::ZERO) == WAIT_TIMEOUT
    }

    pub fn exit_code(&self, bound: Duration) -> u32 {
        let handle = self.process.as_raw_handle();
        assert_eq!(wait_handle(handle, bound), WAIT_OBJECT_0, "fixture exit");
        let mut code = 0;
        // SAFETY: the handle is live and `code` is a valid output.
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        assert_ne!(ok, 0, "exit code: {}", io::Error::last_os_error());
        code
    }

    /// Terminate through our own handle, only after re-reading its identity.
    pub fn terminate(&self, code: u32) -> io::Result<()> {
        if self.identity.is_none() || self.current_identity() != self.identity {
            return Err(io::Error::other("identity uncertain; not terminated"));
        }
        // SAFETY: our own handle, from this child's creation.
        if unsafe { TerminateProcess(self.process.as_raw_handle(), code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !self.alive() {
            return;
        }
        let outcome = self.terminate(1);
        let waited = wait_handle(self.process.as_raw_handle(), CLEANUP_TIMEOUT);
        evidence(&format!(
            "fixture-cleanup pid={} terminate={outcome:?} exited={}",
            self.pid,
            waited == WAIT_OBJECT_0
        ));
    }
}
