//! A directory only the current user can open: owner is that user, and the
//! access list is protected from inheritance and holds one full-access entry
//! for them. Children inherit that entry.
//!
//! Administrators and backup tools can still override it, and other processes
//! of the same user are not kept out.

use std::ffi::{c_void, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{self, Seek as _, Write as _};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::ptr;

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_WRITE_DATA, READ_CONTROL, SYNCHRONIZE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::windows_files::{
    create_dir, directory_identity, normalized_handle_path, ntstatus_to_io, read_open_regular,
    regular_identity, require_simple_name, AnchoredDir, FileIdentity, Fingerprint, ALL_SHARE,
    FILE_NON_DIRECTORY_FILE, FILE_READ_DATA,
};

const OPEN_FILE: u32 =
    FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;
const READ_FILE: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE;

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

/// Compare the complete owner and DACL. Old children have the same single
/// grant as their parent, with the inherited ACE flag and an unprotected DACL.
fn matches_policy(actual: &str, user: &str, directory: bool, child: bool) -> io::Result<bool> {
    let flags = if directory { "OICI" } else { "" };
    let expected = |dacl: &str, ace_flags: &str| {
        describe(&descriptor(&format!(
            "O:{user}D:{dacl}(A;{ace_flags};FA;;;{user})"
        ))?)
    };
    if actual == expected("P", flags)? {
        return Ok(true);
    }
    let inherited = format!("{flags}ID");
    Ok(child && (actual == expected("AI", &inherited)? || actual == expected("", &inherited)?))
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
    verify_handle(&file, true, false)
}

fn security_of(file: &File) -> io::Result<String> {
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
    describe(&Local(raw))
}

fn verify_handle(file: &File, directory: bool, child: bool) -> io::Result<()> {
    if !matches_policy(&security_of(file)?, &current_user()?, directory, child)? {
        return Err(io::Error::other(
            "the object is not private to the current user",
        ));
    }
    Ok(())
}

/// The security descriptor is read through the same anchored directory handle.
pub fn open_directory(parent: &AnchoredDir, name: &str) -> io::Result<AnchoredDir> {
    let dir = parent.open_child_dir_with_access(name, READ_CONTROL)?;
    verify_handle(&dir.handle, true, true)?;
    Ok(dir)
}

/// Hold a regular file against writing and deletion. Verify its owner and
/// DACL before the caller reads any bytes through this handle.
pub fn open_file(parent: &AnchoredDir, name: &str) -> io::Result<File> {
    open_file_with(parent, name, READ_FILE, FILE_SHARE_READ)
}

fn open_file_with(parent: &AnchoredDir, name: &str, access: u32, share: u32) -> io::Result<File> {
    require_simple_name(name)?;
    let file = parent
        .nt_open_relative(name, access, share, OPEN_FILE)
        .map_err(ntstatus_to_io)?;
    regular_identity(&file)?;
    verify_handle(&file, false, true)?;
    Ok(file)
}

/// Reopen a closed private stage with the access needed for the native rename.
/// Its share mode excludes competing writers and deleters through publication.
#[allow(dead_code)] // Used by the archive export experiment.
pub fn open_for_publish(parent: &AnchoredDir, name: &str) -> io::Result<File> {
    open_file_with(parent, name, READ_FILE | DELETE, FILE_SHARE_READ)
}

/// Reopen the final name while the publishing handle is still held. It has
/// DELETE access, so this reader must share deletion; the publisher's own
/// share mode continues to exclude competing writers and deleters.
#[allow(dead_code)] // Used by the archive export experiment.
pub fn reopen_published(parent: &AnchoredDir, name: &str) -> io::Result<File> {
    open_file_with(parent, name, READ_FILE, FILE_SHARE_READ | FILE_SHARE_DELETE)
}

/// New backups have an explicit owner and owner-only DACL from creation.
/// Verify it before writing the first byte, then read back on that same handle.
pub fn write_file(parent: &AnchoredDir, name: &str, bytes: &[u8]) -> io::Result<Fingerprint> {
    write_file_with(parent, name, bytes, |file| file.write_all(bytes))
}

/// The same create-only private writer, with a write seam for generated
/// interrupted-copy tests. Every successful write must read back exact bytes.
pub fn write_file_with(
    parent: &AnchoredDir,
    name: &str,
    bytes: &[u8],
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<Fingerprint> {
    let mut file = create_and_write(parent, name, write)?;
    file.rewind()?;
    let (fingerprint, readback) = read_open_regular(&file)?;
    if readback != bytes {
        return Err(io::Error::other("write readback mismatch"));
    }
    Ok(fingerprint)
}

/// The same create-only private writer for a file of any size. The caller
/// must reopen the closed file and verify its identity and contents.
#[allow(dead_code)] // Only crates with the fresh installer use it.
pub fn write_new(
    parent: &AnchoredDir,
    name: &str,
    write: impl FnOnce(&mut File) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<FileIdentity, Box<dyn std::error::Error>> {
    Ok(regular_identity(&create_and_write(parent, name, write)?)?)
}

fn create_and_write<E: From<io::Error>>(
    parent: &AnchoredDir,
    name: &str,
    write: impl FnOnce(&mut File) -> Result<(), E>,
) -> Result<File, E> {
    let user = current_user()?;
    let security = descriptor(&format!("O:{user}D:P(A;;FA;;;{user})"))?;
    require_simple_name(name)?;
    let mut file = parent
        .nt_relative(
            name,
            READ_FILE | FILE_WRITE_DATA,
            FILE_SHARE_READ,
            FILE_CREATE,
            OPEN_FILE,
            security.0,
        )
        .map_err(ntstatus_to_io)?;
    regular_identity(&file)?;
    verify_handle(&file, false, true)?;
    write(&mut file)?;
    file.sync_all()?;
    Ok(file)
}

/// Create a private, exact, non-inherited, zero-share file in a held root.
/// Its name is never reused or opened for takeover. A failed creation may
/// leave evidence behind, which callers must preserve.
#[allow(dead_code)] // Some experimental crates include only the receipt helpers.
pub(super) fn create_exclusive(parent: &AnchoredDir, name: &str) -> io::Result<File> {
    let user = current_user()?;
    let security = descriptor(&format!("O:{user}D:P(A;;FA;;;{user})"))?;
    require_simple_name(name)?;
    let file = parent
        .nt_relative(
            name,
            READ_FILE | FILE_WRITE_DATA,
            0,
            FILE_CREATE,
            OPEN_FILE,
            security.0,
        )
        .map_err(ntstatus_to_io)?;
    regular_identity(&file)?;
    verify_handle(&file, false, false)?;
    if std::path::Path::new(&normalized_handle_path(&file)?) != parent.path.join(name) {
        return Err(io::Error::other("exclusive file spelling changed"));
    }
    let mut flags = 0;
    // SAFETY: the file is held and flags points to a valid output.
    checked(unsafe { GetHandleInformation(file.as_raw_handle(), &mut flags) })?;
    if flags & HANDLE_FLAG_INHERIT != 0 {
        return Err(io::Error::other("exclusive file handle is inheritable"));
    }
    Ok(file)
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    /// Create a private, non-inherited, zero-share file in a pinned root.
    #[allow(dead_code)] // Only the native session integration test uses it.
    pub fn create_exclusive(parent: &AnchoredDir, name: &str) -> io::Result<File> {
        super::create_exclusive(parent, name)
    }

    /// Pin a copy of the source-built test executable, whose size need not
    /// fit the experiment's ordinary data-file limit.
    #[allow(dead_code)]
    pub fn pin_executable(parent: &AnchoredDir, name: &str, bytes: &[u8]) -> io::Result<File> {
        use std::io::Read as _;

        let mut file = create_exclusive(parent, name)?;
        let identity = regular_identity(&file)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        let pinned = open_file(parent, name)?;
        let mut readback = Vec::new();
        (&pinned)
            .take(bytes.len() as u64 + 1)
            .read_to_end(&mut readback)?;
        if readback != bytes || regular_identity(&pinned)? != identity {
            return Err(io::Error::other("generated executable readback mismatch"));
        }
        Ok(pinned)
    }

    #[allow(dead_code)]
    pub fn verify_private_file(file: &File) -> io::Result<()> {
        verify_handle(file, false, false)
    }

    // Supply only the owner at creation so NTFS inherits the old DACL. This
    // also works when the test worker's default owner is an administrator group.
    #[allow(dead_code)] // The standalone experiment exercises this fixture.
    pub fn inherited_dir(parent: &AnchoredDir, name: &str) -> AnchoredDir {
        let security = descriptor(&format!("O:{}", current_user().unwrap())).unwrap();
        let dir = create_dir(parent, name, security.0).unwrap();
        let checked = open_directory(parent, name).unwrap();
        assert!(security_of(&checked.handle).unwrap().contains("ID;FA;"));
        dir
    }

    #[allow(dead_code)] // The standalone experiment exercises this fixture.
    pub fn file(parent: &AnchoredDir, name: &str, bytes: &[u8], restricted: bool) -> Fingerprint {
        let user = current_user().unwrap();
        let sddl = if restricted {
            // A narrower grant to the worker only. No other principal receives access.
            format!("O:{user}D:P(A;;FRFW;;;{user})")
        } else {
            format!("O:{user}")
        };
        let security = descriptor(&sddl).unwrap();
        let mut file = parent
            .nt_relative(
                name,
                READ_FILE | FILE_WRITE_DATA,
                FILE_SHARE_READ,
                FILE_CREATE,
                OPEN_FILE,
                security.0,
            )
            .map_err(ntstatus_to_io)
            .unwrap();
        let actual = security_of(&file).unwrap();
        if restricted {
            assert_eq!(actual, describe(&security).unwrap());
        } else {
            assert!(actual.contains("ID;FA;"));
            verify_handle(&file, false, true).unwrap();
        }
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
        file.rewind().unwrap();
        read_open_regular(&file).unwrap().0
    }

    #[allow(dead_code)] // The standalone experiment exercises this fixture.
    pub fn file_policy(parent: &AnchoredDir, name: &str) -> String {
        let file = parent
            .nt_open_relative(name, READ_FILE, FILE_SHARE_READ, OPEN_FILE)
            .map_err(ntstatus_to_io)
            .unwrap();
        security_of(&file).unwrap()
    }

    #[test]
    fn owner_only_policy_refuses_mismatched_ownership_and_permissions() {
        // Generated policy values, no real accounts or permission changes.
        let user = "S-1-5-21-100-200-300-1001";
        let other = "S-1-5-21-100-200-300-1002";
        let check = |sddl: String, directory: bool, child: bool| {
            matches_policy(
                &describe(&descriptor(&sddl).unwrap()).unwrap(),
                user,
                directory,
                child,
            )
            .unwrap()
        };
        assert!(check(
            format!("O:{user}D:P(A;OICI;FA;;;{user})"),
            true,
            false
        ));
        assert!(check(
            format!("O:{user}D:AI(A;OICIID;FA;;;{user})"),
            true,
            true
        ));
        assert!(check(
            format!("O:{user}D:AI(A;ID;FA;;;{user})"),
            false,
            true
        ));
        assert!(check(format!("O:{user}D:(A;ID;FA;;;{user})"), false, true));
        assert!(check(format!("O:{user}D:P(A;;FA;;;{user})"), false, true));
        assert!(!check(format!("O:{other}D:P(A;;FA;;;{user})"), false, true));
        assert!(!check(
            format!("O:{user}D:P(A;;FRFW;;;{user})"),
            false,
            true
        ));
        assert!(!check(
            format!("O:{user}D:AI(A;ID;FA;;;{other})"),
            false,
            true
        ));
        assert!(!check(
            format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FR;;;{other})"),
            true,
            true
        ));
        assert!(!check(
            format!("O:{other}D:P(A;OICI;FA;;;{user})"),
            true,
            true
        ));
        assert!(!check(
            format!("O:{user}D:AI(A;OICIID;FA;;;{user})"),
            true,
            false
        ));
    }
}
