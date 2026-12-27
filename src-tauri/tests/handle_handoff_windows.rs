//! Windows capability check: can an exclusive-share file handle, opened by a
//! launcher and inherited by its child, keep denying other opens after the
//! launcher is gone, before the child has run any code of its own?
//!
//! The file is generated here. It is not GMM's instance lock. The child is a
//! copy of `concurrency-probe` in `hold-process` mode, without `--take-lock`,
//! and is never told the file's path. A control run without inheritance shows
//! that the child does not hold the file by any other means.
//!
//! A second generated file is open and inheritable in the launcher too.
//! Ordinary creation hands the child both. Creation with an explicit handle
//! list hands it only the listed ones, so the second file is free as soon as
//! the launcher is gone, while the first stays denied.
//!
//! Limits: nothing here kills the launcher *during* process creation, so no
//! claim is made about that interval. This says nothing about product restart
//! behaviour, games or saves.
//!
//! Containment: the launcher is put into a kill-on-close job before it is told
//! to create anything, so the child is born inside the job. Only this process
//! holds the job handle; closing it, including by exiting, ends both.

#![cfg(windows)]

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Read, Write as _};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use windows_sys::Win32::Foundation::{
    SetHandleInformation, ERROR_SHARING_VIOLATION, FILETIME, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, Thread32First, Thread32Next,
    PROCESSENTRY32W, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::Threading::{
    DeleteProcThreadAttributeList, GetExitCodeProcess, GetProcessIdOfThread, GetProcessTimes,
    InitializeProcThreadAttributeList, OpenProcess, OpenThread, QueryFullProcessImageNameW,
    ResumeThread, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    CREATE_SUSPENDED, EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};

const HELPER: &str = "concurrency-probe.exe";
const CAPABILITY: &str = "capability.bin";
const UNLISTED: &str = "unlisted.bin";
const ROLE_TEST: &str = "handoff_launcher_role";
const ROLE_MODE: &str = "GMM_HANDOFF_MODE";
const ROLE_DIR: &str = "GMM_HANDOFF_DIR";
const REPORT: &str = "handoff-child ";
const TIMEOUT: Duration = Duration::from_secs(30);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

// Job objects and `CreateProcessW` are declared here so that no Cargo feature
// or dependency changes.
const KILL_ON_JOB_CLOSE: u32 = 0x2000;
const EXTENDED_LIMIT_INFORMATION: i32 = 9;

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
    fn CreateProcessW(
        application: *const u16,
        command_line: *mut u16,
        process_attributes: *const c_void,
        thread_attributes: *const c_void,
        inherit_handles: i32,
        flags: u32,
        environment: *const c_void,
        directory: *const u16,
        startup: *const c_void,
        information: *mut PROCESS_INFORMATION,
    ) -> i32;
}

/// Evidence for the CI log. Writing to the handle bypasses libtest's capture.
fn evidence(text: &str) {
    let _ = writeln!(io::stderr(), "handoff-evidence {text}");
}

fn owned(handle: HANDLE, what: &str) -> OwnedHandle {
    assert!(
        !handle.is_null() && handle != INVALID_HANDLE_VALUE,
        "{what}: {}",
        io::Error::last_os_error()
    );
    // SAFETY: a fresh, valid handle that nothing else owns.
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

struct Job(OwnedHandle);

impl Job {
    fn new() -> Self {
        // SAFETY: null attributes give an unnamed, non-inheritable job.
        let job = owned(
            unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) },
            "create job",
        );
        // SAFETY: all fields are integers, so zero is valid.
        let mut limits: ExtendedLimits = unsafe { std::mem::zeroed() };
        limits.basic.limit_flags = KILL_ON_JOB_CLOSE;
        // SAFETY: the buffer and its length describe `limits`.
        let ok = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                EXTENDED_LIMIT_INFORMATION,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of::<ExtendedLimits>() as u32,
            )
        };
        assert_ne!(ok, 0, "job limits: {}", io::Error::last_os_error());
        Self(job)
    }

    fn assign(&self, process: HANDLE) {
        // SAFETY: both handles are live.
        let ok = unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) };
        assert_ne!(ok, 0, "assign to job: {}", io::Error::last_os_error());
    }

    fn contains(&self, process: HANDLE) -> bool {
        let mut inside = 0;
        // SAFETY: both handles are live and `inside` is a valid output.
        let ok = unsafe { IsProcessInJob(process, self.0.as_raw_handle(), &mut inside) };
        assert_ne!(ok, 0, "job membership: {}", io::Error::last_os_error());
        inside != 0
    }
}

fn creation_time(process: HANDLE) -> io::Result<u64> {
    const ZERO: FILETIME = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (ZERO, ZERO, ZERO, ZERO);
    // SAFETY: the caller keeps `process` open; all four outputs are valid.
    let ok = unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

fn image_path(process: HANDLE) -> io::Result<PathBuf> {
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: `length` is the capacity of `buffer`.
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

fn wait(process: HANDLE, bound: Duration) -> u32 {
    let millis = u32::try_from(bound.as_millis()).expect("bound fits in u32");
    // SAFETY: the caller keeps `process` open.
    unsafe { WaitForSingleObject(process, millis) }
}

fn parent_of(pid: u32) -> Option<u32> {
    // SAFETY: a process snapshot takes no pointers.
    let snapshot = owned(
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) },
        "process snapshot",
    );
    // SAFETY: all fields are integers or integer arrays.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: the snapshot is live and `entry` has its size set.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while more != 0 {
        if entry.th32ProcessID == pid {
            return Some(entry.th32ParentProcessID);
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    None
}

fn threads_of(pid: u32) -> Vec<u32> {
    // SAFETY: a thread snapshot takes no pointers.
    let snapshot = owned(
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) },
        "thread snapshot",
    );
    // SAFETY: all fields are integers.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut threads = Vec::new();
    // SAFETY: the snapshot is live and `entry` has its size set.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while more != 0 {
        if entry.th32OwnerProcessID == pid {
            threads.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    threads
}

fn probe_args(dir: &Path) -> [std::ffi::OsString; 7] {
    [
        "--data-dir".into(),
        dir.join("data").into(),
        "--db".into(),
        "sqlite://unused".into(),
        "--library".into(),
        dir.join("library").into(),
        "hold-process".into(),
    ]
}

fn exclusive(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
}

fn assert_denied(path: &Path, when: &str) {
    let error = exclusive(path).expect_err(when);
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_SHARING_VIOLATION as i32),
        "{when}: {error}"
    );
    evidence(&format!("competing open denied (os error 32): {when}"));
}

fn assert_opens(path: &Path, when: &str) {
    drop(exclusive(path).unwrap_or_else(|error| panic!("{when}: {error}")));
    evidence(&format!("competing open succeeded: {when}"));
}

fn create_exclusive(path: &Path) -> File {
    OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
        .expect("create generated file")
}

fn mark_inheritable(handle: HANDLE) {
    // SAFETY: the caller keeps `handle` open.
    let ok = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    assert_ne!(ok, 0, "mark inheritable: {}", io::Error::last_os_error());
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Create the suspended helper so that it receives exactly this process's
/// stdin and stdout and `capability`, whatever else is inheritable here.
fn spawn_listed(dir: &Path, capability: HANDLE) -> (OwnedHandle, u32) {
    let (stdin, stdout) = (io::stdin().as_raw_handle(), io::stdout().as_raw_handle());
    let listed: [HANDLE; 3] = [stdin, stdout, capability];
    for handle in listed {
        mark_inheritable(handle);
    }

    let exe = dir.join(HELPER);
    let mut command_line = std::ffi::OsString::new();
    for word in std::iter::once(exe.clone().into_os_string()).chain(probe_args(dir)) {
        let text = word.to_str().expect("Unicode argument");
        assert!(!text.contains('"') && !text.ends_with('\\'), "{text:?}");
        command_line.push(format!("\"{text}\" "));
    }
    let mut command_line = wide(&command_line);

    let mut size = 0;
    // SAFETY: a null list only asks for the size; this call reports failure.
    unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size) };
    let mut buffer = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
    let list = buffer.as_mut_ptr().cast();
    // SAFETY: `buffer` has the requested size and pointer alignment.
    let ok = unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) };
    assert_ne!(ok, 0, "handle list: {}", io::Error::last_os_error());
    // SAFETY: `list` is initialized and `listed` outlives its use below.
    let ok = unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            listed.as_ptr().cast(),
            std::mem::size_of_val(&listed),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert_ne!(ok, 0, "handle list: {}", io::Error::last_os_error());

    // SAFETY: all fields are integers or pointers, so zero is valid.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdin;
    startup.StartupInfo.hStdOutput = stdout;
    startup.lpAttributeList = list;
    // SAFETY: as above.
    let mut information: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: strings are NUL-terminated, the command line is writable, and
    // the startup information with its list outlives the call.
    let ok = unsafe {
        CreateProcessW(
            wide(exe.as_os_str()).as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
            std::ptr::null(),
            wide(dir.as_os_str()).as_ptr(),
            std::ptr::from_ref(&startup).cast(),
            &mut information,
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: `list` is initialized and no longer used.
    unsafe { DeleteProcThreadAttributeList(list) };
    assert_ne!(ok, 0, "spawn suspended child: {error}");
    drop(owned(information.hThread, "child thread"));
    (
        owned(information.hProcess, "child process"),
        information.dwProcessId,
    )
}

/// The launching process. A no-op unless this test binary was re-run for it.
#[test]
fn handoff_launcher_role() {
    let Some(mode) = std::env::var_os(ROLE_MODE) else {
        return;
    };
    let dir = PathBuf::from(std::env::var_os(ROLE_DIR).expect("role directory"));
    // Nothing is created until the parent has put this process in its job.
    // End-of-file means the parent gave up.
    let mut go = String::new();
    io::stdin().read_line(&mut go).expect("go line");
    if go.trim() != "go" {
        return;
    }
    let file = create_exclusive(&dir.join(CAPABILITY));
    let unlisted = create_exclusive(&dir.join(UNLISTED));
    if mode != "private" {
        mark_inheritable(file.as_raw_handle());
        mark_inheritable(unlisted.as_raw_handle());
    }
    let (child, pid) = if mode == "listed" {
        spawn_listed(&dir, file.as_raw_handle())
    } else {
        let child = Command::new(dir.join(HELPER))
            .args(probe_args(&dir))
            .current_dir(&dir)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::null())
            .creation_flags(CREATE_SUSPENDED)
            .spawn()
            .expect("spawn suspended child");
        let pid = child.id();
        (OwnedHandle::from(child), pid)
    };
    let created = creation_time(child.as_raw_handle()).expect("child start identity");
    eprintln!("{REPORT}{pid} {created}");
    // Only a bound on an abandoned run: the parent terminates this process.
    std::thread::sleep(TIMEOUT * 4);
    // SAFETY: our own handle to the child created above.
    unsafe { TerminateProcess(child.as_raw_handle(), 1) };
    wait(child.as_raw_handle(), CLEANUP_TIMEOUT);
    drop((file, unlisted));
}

fn lines(stream: impl Read + Send + 'static) -> Receiver<String> {
    let (send, receive) = mpsc::channel();
    // Never joined: every receive is bounded instead.
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    receive
}

/// Next line containing `wanted`, skipping libtest's own output.
fn line_with(stream: &Receiver<String>, wanted: &str) -> String {
    let deadline = Instant::now() + TIMEOUT;
    let mut seen = Vec::new();
    loop {
        match stream.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(line) if line.contains(wanted) => return line,
            Ok(line) => seen.push(line),
            Err(error) => panic!("no line with {wanted:?} ({error}); saw {seen:?}"),
        }
    }
}

struct Launcher {
    child: Child,
    identity: Option<(u64, PathBuf)>,
    /// Shared with the grandchild. Kept apart from `child`, whose `wait`
    /// would close it.
    stdin: Option<ChildStdin>,
    stdout: Receiver<String>,
    stderr: Receiver<String>,
}

impl Launcher {
    fn spawn(mode: &str, dir: &Path) -> Self {
        let mut child = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", ROLE_TEST, "--nocapture"])
            .env(ROLE_MODE, mode)
            .env(ROLE_DIR, dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn launcher");
        let stdin = child.stdin.take();
        let stdout = lines(child.stdout.take().expect("piped stdout"));
        let stderr = lines(child.stderr.take().expect("piped stderr"));
        let mut launcher = Self {
            child,
            identity: None,
            stdin,
            stdout,
            stderr,
        };
        let handle = launcher.child.as_raw_handle();
        launcher.identity = Some((
            creation_time(handle).expect("launcher start identity"),
            image_path(handle).expect("launcher image"),
        ));
        launcher
    }

    fn still_itself(&self) -> bool {
        let handle = self.child.as_raw_handle();
        let now = creation_time(handle).ok().zip(image_path(handle).ok());
        now.is_some() && now == self.identity
    }

    /// Terminate through our own handle and confirm the exit.
    fn kill(&mut self) {
        assert!(
            self.child.try_wait().expect("poll launcher").is_none(),
            "launcher must be alive until it is killed"
        );
        assert!(self.still_itself(), "launcher identity changed");
        self.child.kill().expect("terminate launcher");
        assert_eq!(
            wait(self.child.as_raw_handle(), CLEANUP_TIMEOUT),
            WAIT_OBJECT_0,
            "launcher exit"
        );
        let status = self.child.try_wait().expect("launcher status");
        assert!(!status.expect("launcher has exited").success());
        evidence("launcher exit confirmed");
    }
}

impl Drop for Launcher {
    fn drop(&mut self) {
        // End-of-file stops a launcher that was never told to go.
        drop(self.stdin.take());
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        if self.still_itself() {
            if let Err(error) = self.child.kill() {
                eprintln!("launcher termination failed: {error}");
            }
        }
        if wait(self.child.as_raw_handle(), CLEANUP_TIMEOUT) != WAIT_OBJECT_0 {
            eprintln!("launcher still running; job close will end it");
        }
    }
}

/// The grandchild, adopted only after its identity and origin are confirmed.
struct Contained {
    handle: OwnedHandle,
    pid: u32,
    created: u64,
    image: PathBuf,
}

impl Contained {
    fn adopt(launcher: &mut Launcher, job: &Job, exe: &Path) -> Self {
        let report = line_with(&launcher.stderr, REPORT);
        let mut words = report[report.find(REPORT).expect("prefix") + REPORT.len()..].split(' ');
        let pid: u32 = words.next().expect("pid").parse().expect("pid");
        let created: u64 = words.next().expect("time").parse().expect("time");
        // The live launcher still holds the child's handle, so the PID cannot
        // have been reused when we open it.
        assert!(launcher.child.try_wait().expect("poll launcher").is_none());
        // SAFETY: OpenProcess takes no pointers.
        let handle = owned(
            unsafe {
                OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    pid,
                )
            },
            "open child",
        );
        let raw = handle.as_raw_handle();
        let image = fs::canonicalize(exe).expect("owned copy");
        assert_eq!(creation_time(raw).expect("child start identity"), created);
        assert_eq!(image_path(raw).expect("child image"), image);
        assert!(job.contains(raw), "child must be inside the job");
        assert_eq!(parent_of(pid), Some(launcher.child.id()), "child parent");
        assert_eq!(wait(raw, Duration::ZERO), WAIT_TIMEOUT, "child is alive");
        evidence(&format!(
            "child adopted: pid {pid} created {created} parent {} in job",
            launcher.child.id()
        ));
        Self {
            handle,
            pid,
            created,
            image,
        }
    }

    fn alive(&self) -> bool {
        wait(self.handle.as_raw_handle(), Duration::ZERO) == WAIT_TIMEOUT
    }

    /// A previous suspend count of one means the thread had been suspended
    /// since creation and is now running for the first time.
    fn resume(&self) {
        let threads = threads_of(self.pid);
        assert_eq!(threads.len(), 1, "a never-run process has one thread");
        // SAFETY: OpenThread takes no pointers.
        let thread = owned(
            unsafe {
                OpenThread(
                    THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    threads[0],
                )
            },
            "open thread",
        );
        // SAFETY: the thread handle is live.
        let owner = unsafe { GetProcessIdOfThread(thread.as_raw_handle()) };
        assert_eq!(owner, self.pid, "thread owner");
        // SAFETY: the thread handle is live.
        let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
        assert_eq!(previous, 1, "child must have been suspended exactly once");
        evidence("child resumed: previous suspend count 1");
    }

    fn exit_code(&self) -> u32 {
        let handle = self.handle.as_raw_handle();
        assert_eq!(wait(handle, TIMEOUT), WAIT_OBJECT_0, "child exit");
        let mut code = 0;
        // SAFETY: the handle is live and `code` is a valid output.
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        assert_ne!(ok, 0, "exit code: {}", io::Error::last_os_error());
        code
    }
}

impl Drop for Contained {
    fn drop(&mut self) {
        if !self.alive() {
            return;
        }
        // A suspended child ignores closed stdin, so terminate it, but only
        // after re-reading who is behind the handle.
        let handle = self.handle.as_raw_handle();
        if creation_time(handle).ok() == Some(self.created)
            && image_path(handle).ok().as_ref() == Some(&self.image)
        {
            // SAFETY: our own handle, opened with terminate access.
            if unsafe { TerminateProcess(handle, 1) } == 0 {
                eprintln!("child termination failed: {}", io::Error::last_os_error());
            }
        }
        if wait(handle, CLEANUP_TIMEOUT) != WAIT_OBJECT_0 {
            eprintln!("child still running; job close will end it");
        }
    }
}

fn owned_directory() -> (TempDir, PathBuf) {
    let built = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/debug")
        .join(HELPER);
    let dir = TempDir::new().expect("owned directory");
    let exe = dir.path().join(HELPER);
    fs::copy(built, &exe).expect("run `cargo build --workspace` before this test");
    (dir, exe)
}

/// Contain a launcher, then let it create the file and the suspended child.
fn start(mode: &str, dir: &Path, job: &Job) -> Launcher {
    let mut launcher = Launcher::spawn(mode, dir);
    job.assign(launcher.child.as_raw_handle());
    assert!(job.contains(launcher.child.as_raw_handle()));
    let stdin = launcher.stdin.as_mut().expect("launcher stdin");
    writeln!(stdin, "go").expect("send go");
    launcher
}

fn handoff(mode: &str) {
    let (dir, exe) = owned_directory();
    let file = dir.path().join(CAPABILITY);
    let unlisted = dir.path().join(UNLISTED);
    // Declared in this order so that cleanup runs child, launcher, job, files.
    let job = Job::new();
    let mut launcher = start(mode, dir.path(), &job);
    let child = Contained::adopt(&mut launcher, &job, &exe);
    evidence(&format!("case {mode}"));
    let expect = |when: &str| {
        for (path, name, held) in [
            (&file, "listed file", mode != "private"),
            (&unlisted, "unlisted file", mode == "inherit"),
        ] {
            let when = format!("{mode}: {name}: {when}");
            if held {
                assert_denied(path, &when);
            } else {
                assert_opens(path, &when);
            }
        }
        // Checked afterwards, so all of the above happened in its lifetime.
        assert!(
            child.alive(),
            "{mode}: child must outlive the checks: {when}"
        );
    };

    assert_denied(&file, &format!("{mode}: launcher alive, child never run"));
    assert_denied(&unlisted, &format!("{mode}: unlisted file: launcher alive"));
    launcher.kill();
    assert!(child.alive());
    expect("launcher gone, child never run");

    child.resume();
    let ready = line_with(&launcher.stdout, "\"ok\":");
    assert!(ready.contains("\"ok\":true"), "child readiness: {ready}");
    assert!(child.alive());
    expect("launcher gone, child ready");

    drop(launcher.stdin.take());
    assert_eq!(child.exit_code(), 0);
    assert_opens(&file, &format!("{mode}: child exited"));
    assert_opens(&unlisted, &format!("{mode}: unlisted file: child exited"));

    for untouched in ["data", "library"] {
        let error = fs::symlink_metadata(dir.path().join(untouched)).expect_err("no child state");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}

#[test]
fn inherited_handle_alone_denies_opens_from_before_the_child_runs_until_it_exits() {
    handoff("inherit");
}

#[test]
fn without_inheritance_the_file_opens_as_soon_as_the_launcher_is_gone() {
    handoff("private");
}

#[test]
fn an_explicit_handle_list_withholds_another_inheritable_handle_from_the_child() {
    handoff("listed");
}

/// The backstop for any failure that leaves a suspended child without a
/// cooperative way out: closing the job ends it.
#[test]
fn closing_the_job_ends_the_launcher_and_a_never_run_child() {
    let (dir, exe) = owned_directory();
    let job = Job::new();
    let mut launcher = start("inherit", dir.path(), &job);
    let child = Contained::adopt(&mut launcher, &job, &exe);
    drop(job);
    assert_eq!(
        wait(child.handle.as_raw_handle(), CLEANUP_TIMEOUT),
        WAIT_OBJECT_0,
        "job close must end the suspended child"
    );
    assert_eq!(
        wait(launcher.child.as_raw_handle(), CLEANUP_TIMEOUT),
        WAIT_OBJECT_0,
        "job close must end the launcher"
    );
    evidence("job close ended the launcher and the suspended child");
    assert_opens(&dir.path().join(CAPABILITY), "job closed");
}
