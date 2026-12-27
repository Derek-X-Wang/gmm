//! A directory only the current user can open: owner is that user, and the
//! access list is protected from inheritance and holds one full-access entry
//! for them. Children inherit that entry.
//!
//! Administrators and backup tools can still override it, and other processes
//! of the same user are not kept out.

use std::ffi::{c_void, OsStr};
use std::fs::OpenOptions;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::ptr;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, READ_CONTROL,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::windows_files::{create_dir, directory_identity, AnchoredDir, ALL_SHARE};

const TOKEN_QUERY: u32 = 0x8;
const TOKEN_USER: i32 = 1;
const SDDL_REVISION: u32 = 1;
const SE_FILE_OBJECT: i32 = 1;
const OWNER_AND_DACL: u32 = 0x1 | 0x4;

// Declared here so that no Cargo feature or dependency changes.
#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: HANDLE, access: u32, token: *mut HANDLE) -> i32;
    fn GetTokenInformation(
        token: HANDLE,
        class: i32,
        information: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: *const c_void, text: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        text: *const u16,
        revision: u32,
        descriptor: *mut *mut c_void,
        size: *mut u32,
    ) -> i32;
    fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
        descriptor: *const c_void,
        revision: u32,
        information: u32,
        text: *mut *mut u16,
        length: *mut u32,
    ) -> i32;
    fn GetSecurityInfo(
        handle: HANDLE,
        object_type: i32,
        information: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        descriptor: *mut *mut c_void,
    ) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
}

/// Memory that a security function allocated for us.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: allocated by the system with `LocalAlloc` and freed once.
        unsafe { LocalFree(self.0) };
    }
}

impl Local {
    /// Read the NUL-terminated string this holds.
    fn text(&self) -> io::Result<String> {
        let start = self.0.cast::<u16>().cast_const();
        // SAFETY: the callers below store only NUL-terminated strings.
        let units = unsafe {
            let length = (0..).take_while(|&i| *start.add(i) != 0).count();
            std::slice::from_raw_parts(start, length)
        };
        String::from_utf16(units).map_err(io::Error::other)
    }
}

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The user this process runs as, not the token's default owner, which is the
/// Administrators group in an elevated process.
fn current_user() -> io::Result<String> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the pseudo-handle is always valid and `token` is an output.
    checked(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
    // SAFETY: the call succeeded, so this is a fresh handle that we own.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // TOKEN_USER starts with a pointer to the SID, which follows in the buffer.
    let mut buffer = [0usize; 64];
    let mut needed = 0;
    // SAFETY: `buffer` is writable, pointer-aligned and of the given length.
    checked(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TOKEN_USER,
            buffer.as_mut_ptr().cast(),
            std::mem::size_of_val(&buffer) as u32,
            &mut needed,
        )
    })?;
    let mut text = ptr::null_mut();
    // SAFETY: the first word is the SID pointer, valid while `buffer` lives.
    checked(unsafe { ConvertSidToStringSidW(buffer[0] as *const c_void, &mut text) })?;
    Local(text.cast()).text()
}

fn descriptor(sddl: &str) -> io::Result<Local> {
    let wide: Vec<u16> = OsStr::new(sddl).encode_wide().chain([0]).collect();
    let mut raw = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated and `raw` is an output.
    checked(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION,
            &mut raw,
            ptr::null_mut(),
        )
    })?;
    Ok(Local(raw))
}

/// Owner and access list in the system's own spelling.
fn describe(descriptor: &Local) -> io::Result<String> {
    let mut text = ptr::null_mut();
    // SAFETY: `descriptor` holds a valid security descriptor.
    checked(unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor.0,
            SDDL_REVISION,
            OWNER_AND_DACL,
            &mut text,
            ptr::null_mut(),
        )
    })?;
    // "AI" only records how the list was assigned. It grants nothing.
    Ok(Local(text.cast()).text()?.replacen("D:PAI(", "D:P(", 1))
}

fn owner_only() -> io::Result<Local> {
    let user = current_user()?;
    descriptor(&format!("O:{user}D:P(A;OICI;FA;;;{user})"))
}

/// Create a new private directory. It never exists with other permissions.
pub fn create(parent: &AnchoredDir, name: &str) -> io::Result<AnchoredDir> {
    let security = owner_only()?;
    let dir = create_dir(parent, name, security.0)?;
    verify(&dir)?;
    Ok(dir)
}

/// Refuse a directory whose owner or access list is not exactly the above.
pub fn verify(dir: &AnchoredDir) -> io::Result<()> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .share_mode(ALL_SHARE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&dir.canonical)?;
    if directory_identity(&file)? != dir.identity {
        return Err(io::Error::other("directory changed while it was checked"));
    }
    let mut raw = ptr::null_mut();
    // SAFETY: the handle is live with READ_CONTROL, unused outputs may be null
    // and `raw` receives an allocation that we own.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_AND_DACL,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut raw,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let actual = describe(&Local(raw))?;
    if actual != describe(&owner_only()?)? {
        return Err(io::Error::other(format!(
            "the state directory is not private to the current user: {actual}"
        )));
    }
    Ok(())
}
