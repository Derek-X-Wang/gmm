//! Create one suspended Windows child that inherits only the listed handles.
//! Shared by the handle handoff check and the indie closed-loop test.

use std::ffi::{c_void, OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{FromRawHandle as _, OwnedHandle};
use std::path::Path;

use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
use windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_JOB_LIST;
use windows_sys::Win32::System::Threading::{
    DeleteProcThreadAttributeList, InitializeProcThreadAttributeList, UpdateProcThreadAttribute,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

// Declared here so that no Cargo feature or dependency changes.
#[link(name = "kernel32")]
extern "system" {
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

/// A child that has not run yet, by the handles its creation returned.
pub struct Suspended {
    pub process: OwnedHandle,
    pub thread: OwnedHandle,
    pub pid: u32,
}

pub fn mark_inheritable(handle: HANDLE) {
    // SAFETY: the caller keeps `handle` open.
    let ok = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    assert_ne!(ok, 0, "mark inheritable: {}", io::Error::last_os_error());
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Create the suspended child so that it receives exactly `stdin`, `stdout`
/// and `capability`, whatever else is inheritable in this process. It gets
/// either this process's environment or an empty one.
pub fn spawn_suspended(
    exe: &Path,
    args: &[OsString],
    dir: &Path,
    [stdin, stdout]: [HANDLE; 2],
    capability: HANDLE,
    empty_environment: bool,
) -> Suspended {
    spawn(
        exe,
        args,
        dir,
        [stdin, stdout],
        capability,
        SpawnOptions {
            empty_environment,
            job: None,
            redirect_stderr: false,
        },
    )
}

/// The native session root needs containment at creation, including on an
/// unwind before the caller can inspect the suspended process. Both roles use
/// ordinary inherited-console creation, just like the existing inert fixture.
#[cfg(test)]
#[allow(dead_code)] // Only the native session integration test uses this path.
pub fn spawn_session_fixture(
    exe: &Path,
    args: &[OsString],
    dir: &Path,
    streams: [HANDLE; 2],
    capability: HANDLE,
    job: Option<HANDLE>,
) -> Suspended {
    spawn(
        exe,
        args,
        dir,
        streams,
        capability,
        SpawnOptions {
            empty_environment: true,
            job,
            redirect_stderr: true,
        },
    )
}

struct SpawnOptions {
    empty_environment: bool,
    job: Option<HANDLE>,
    redirect_stderr: bool,
}

fn spawn(
    exe: &Path,
    args: &[OsString],
    dir: &Path,
    [stdin, stdout]: [HANDLE; 2],
    capability: HANDLE,
    options: SpawnOptions,
) -> Suspended {
    let listed: [HANDLE; 3] = [stdin, stdout, capability];
    for handle in listed {
        mark_inheritable(handle);
    }

    let mut command_line = OsString::new();
    for word in std::iter::once(exe.as_os_str()).chain(args.iter().map(OsString::as_os_str)) {
        let text = word.to_str().expect("Unicode argument");
        assert!(!text.contains('"') && !text.ends_with('\\'), "{text:?}");
        command_line.push(format!("\"{text}\" "));
    }
    let mut command_line = wide(&command_line);

    let mut size = 0;
    // SAFETY: a null list only asks for the size; this call reports failure.
    let count = if options.job.is_some() { 2 } else { 1 };
    unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), count, 0, &mut size) };
    let mut buffer = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
    let list = buffer.as_mut_ptr().cast();
    // SAFETY: `buffer` has the requested size and pointer alignment.
    let ok = unsafe { InitializeProcThreadAttributeList(list, count, 0, &mut size) };
    assert_ne!(ok, 0, "handle list: {}", io::Error::last_os_error());
    if let Some(job) = options.job.as_ref() {
        // SAFETY: the one-element job handle array lives through CreateProcessW.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                std::ptr::from_ref(job).cast(),
                std::mem::size_of::<HANDLE>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: the initialized list is no longer used.
            unsafe { DeleteProcThreadAttributeList(list) };
            panic!("job list unavailable: {error}");
        }
    }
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

    // An empty UTF-16 environment block is two terminators.
    let empty = [0u16; 2];
    let (block, unicode) = if options.empty_environment {
        (empty.as_ptr().cast(), CREATE_UNICODE_ENVIRONMENT)
    } else {
        (std::ptr::null(), 0)
    };
    // SAFETY: all fields are integers or pointers, so zero is valid.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdin;
    startup.StartupInfo.hStdOutput = stdout;
    if options.redirect_stderr {
        startup.StartupInfo.hStdError = stdout;
    }
    startup.lpAttributeList = list;
    // SAFETY: as above.
    let mut information: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: strings are NUL-terminated, the command line is writable, and
    // the environment and startup information with its list outlive the call.
    let ok = unsafe {
        CreateProcessW(
            wide(exe.as_os_str()).as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT | unicode,
            block,
            wide(dir.as_os_str()).as_ptr(),
            std::ptr::from_ref(&startup).cast(),
            &mut information,
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: `list` is initialized and no longer used.
    unsafe { DeleteProcThreadAttributeList(list) };
    assert_ne!(ok, 0, "spawn suspended child: {error}");
    // SAFETY: creation succeeded, so both are fresh handles that we own.
    unsafe {
        Suspended {
            process: OwnedHandle::from_raw_handle(information.hProcess),
            thread: OwnedHandle::from_raw_handle(information.hThread),
            pid: information.dwProcessId,
        }
    }
}
