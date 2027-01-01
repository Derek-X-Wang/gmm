//! Handle-anchored files and directories on local NTFS: identities, exact
//! spelling, exclusive creation and no-overwrite rename. Shared by the indie
//! closed-loop test and the `indie_first_use` example with its test.

// Each including crate uses a different part.
#![allow(dead_code)]

use std::ffi::{c_void, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::mem::{size_of, MaybeUninit};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
use std::path::{Path, PathBuf};
use std::ptr;

use gmm_lib::core::volume::{volume_format, VolumeFormat};
use serde::{de::DeserializeOwned, Serialize};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FileRenameInformation, NtCreateFile, NtSetInformationFile, FILE_CREATE, FILE_DIRECTORY_FILE,
    FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_RENAME_INFORMATION_0,
    FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, HANDLE, INVALID_HANDLE_VALUE, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION, DELETE,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    FILE_WRITE_DATA, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// The most that is ever read from one file into memory. A file that is only
/// digested can be larger; see [`fingerprint_open_regular`].
pub const READ_LIMIT: u64 = 64 * 1024 * 1024;

// Invariant NT/Win32 constants declared locally so no Cargo feature changes.
pub const OBJ_CASE_INSENSITIVE: u32 = 0x40;
pub const FILE_READ_DATA: u32 = 0x0001;
pub const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
pub const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034u32 as i32;
pub const STATUS_OBJECT_NAME_COLLISION: i32 = 0xC000_0035u32 as i32;

pub const DIR_ACCESS: u32 = FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE;
pub const DIR_SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
pub const ALL_SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

#[path = "file_identity.rs"]
pub(super) mod file_identity;
pub use file_identity::{sha256_hex, sha256_of, FileIdentity, Fingerprint};

#[derive(Debug)]
pub enum RenameError {
    SourceRefused(io::Error),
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

pub fn require_simple_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['\\', '/', ':', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid simple entry name: {name:?}"),
        ));
    }
    Ok(())
}

pub fn require_local_ntfs(path: &Path) -> io::Result<String> {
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

pub fn normalized_handle_path(file: &File) -> io::Result<String> {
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

pub fn handle_info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: `file` is live and `info` is valid writable storage.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `GetFileInformationByHandle` succeeded and initialized `info`.
    Ok(unsafe { info.assume_init() })
}

/// Refuse an offline object.
pub fn online(file: &File) -> Result<(), Box<dyn std::error::Error>> {
    if handle_info(file)?.dwFileAttributes & FILE_ATTRIBUTE_OFFLINE != 0 {
        return Err("offline object".into());
    }
    Ok(())
}

pub fn identity_from_info(info: &BY_HANDLE_FILE_INFORMATION) -> FileIdentity {
    FileIdentity {
        volume_serial: info.dwVolumeSerialNumber,
        file_index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    }
}

pub fn regular_identity(file: &File) -> io::Result<FileIdentity> {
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

pub fn directory_identity(file: &File) -> io::Result<FileIdentity> {
    let info = handle_info(file)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
    {
        return Err(io::Error::other("expected a non-reparse directory"));
    }
    Ok(identity_from_info(&info))
}

pub struct AnchoredDir {
    pub path: PathBuf,
    pub canonical: String,
    pub handle: File,
    pub identity: FileIdentity,
}

impl AnchoredDir {
    pub fn open(path: &Path) -> io::Result<Self> {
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

    pub fn nt_open_relative(
        &self,
        name: &str,
        access: u32,
        share: u32,
        options: u32,
    ) -> Result<File, i32> {
        self.nt_relative(name, access, share, FILE_OPEN, options, ptr::null())
    }

    /// `security` is null, or a security descriptor for an object this creates.
    pub fn nt_relative(
        &self,
        name: &str,
        access: u32,
        share: u32,
        disposition: u32,
        options: u32,
        security: *const c_void,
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
            SecurityDescriptor: security.cast(),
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

    pub fn open_child_dir(&self, name: &str) -> io::Result<Self> {
        self.open_child_dir_with_access(name, 0)
    }

    pub fn open_child_dir_with_access(&self, name: &str, extra_access: u32) -> io::Result<Self> {
        let handle = self
            .nt_open_relative(
                name,
                DIR_ACCESS | extra_access,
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

    pub fn create_child_dir(&self, name: &str) -> io::Result<Self> {
        require_simple_name(name)?;
        fs::create_dir(self.path.join(name))?;
        self.open_child_dir(name)
    }

    /// Returns `Ok(true)` ONLY when the kernel reports `STATUS_OBJECT_NAME_NOT_FOUND`.
    pub fn is_proven_absent(&self, name: &str) -> io::Result<bool> {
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

    pub fn attribute_identity(&self, name: &str) -> io::Result<FileIdentity> {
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

    pub fn read_regular(&self, name: &str) -> io::Result<(Fingerprint, Vec<u8>)> {
        let file = self
            .nt_open_relative(
                name,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                ALL_SHARE,
                FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            )
            .map_err(ntstatus_to_io)?;
        read_open_regular(&file)
    }

    pub fn write_new_synced(&self, name: &str, bytes: &[u8]) -> io::Result<Fingerprint> {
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

    pub fn write_new_json<T: Serialize + DeserializeOwned + PartialEq>(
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

    pub fn read_json<T: DeserializeOwned>(&self, name: &str) -> io::Result<T> {
        let (_, bytes) = self.read_regular(name)?;
        serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    /// Handle-anchored same-directory no-overwrite rename via
    /// `NtSetInformationFile(FileRenameInformation, ReplaceIfExists = 0)`.
    pub fn rename_no_overwrite(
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
        .map_err(RenameError::SourceRefused)?;
        if actual_id != expected_source {
            return Err(RenameError::SourceRefused(io::Error::other(
                "source identity changed before native rename",
            )));
        }

        self.rename_held_no_overwrite(&source, to_name)
    }

    /// The same anchored no-replace operation on a caller-held source handle.
    /// The caller must have opened and verified this exact source relative to
    /// this directory, with DELETE access. Keep its write/delete exclusion
    /// across publication and final reopen.
    pub fn rename_held_no_overwrite(
        &self,
        source: &File,
        to_name: &str,
    ) -> Result<(), RenameError> {
        require_simple_name(to_name).expect("valid target name");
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

/// Read an already-open regular file, preserving a caller's handle checks.
pub fn read_open_regular(file: &File) -> io::Result<(Fingerprint, Vec<u8>)> {
    let identity = regular_identity(file)?;
    let mut bytes = Vec::new();
    file.take(READ_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > READ_LIMIT {
        return Err(io::Error::other("file exceeds the read limit"));
    }
    if regular_identity(file)? != identity {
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

/// The length and fingerprint of an already-open regular file from its current
/// position, without keeping its contents. `None` if there are more than
/// `limit` bytes, of which at most one buffer is read.
pub fn fingerprint_open_regular(file: &File, limit: u64) -> io::Result<Option<(u64, Fingerprint)>> {
    let identity = regular_identity(file)?;
    let Some((length, sha256)) = sha256_of(file, limit)? else {
        return Ok(None);
    };
    if regular_identity(file)? != identity {
        return Err(io::Error::other("file identity changed during read"));
    }
    Ok(Some((length, Fingerprint { identity, sha256 })))
}

pub fn ntstatus_to_io(status: i32) -> io::Error {
    // SAFETY: `RtlNtStatusToDosError` has no preconditions.
    let dos = unsafe { RtlNtStatusToDosError(status) };
    io::Error::from_raw_os_error(dos as i32)
}

pub fn ntstatus_rename_error(status: i32) -> RenameError {
    // SAFETY: `RtlNtStatusToDosError` has no preconditions.
    let dos_error = unsafe { RtlNtStatusToDosError(status) };
    RenameError::Other {
        ntstatus: status as u32,
        dos_error,
        io: io::Error::from_raw_os_error(dos_error as i32),
    }
}

/// Create a directory through its parent's handle. The returned handle is to
/// the directory this call created, and denies its rename and deletion.
/// `security` is as for `AnchoredDir::nt_relative`.
pub fn create_dir(
    parent: &AnchoredDir,
    name: &str,
    security: *const c_void,
) -> io::Result<AnchoredDir> {
    let handle = parent
        .nt_relative(
            name,
            DIR_ACCESS,
            DIR_SHARE,
            FILE_CREATE,
            FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            security,
        )
        .map_err(ntstatus_to_io)?;
    let identity = directory_identity(&handle)?;
    let canonical = normalized_handle_path(&handle)?;
    let path = parent.path.join(name);
    if Path::new(&canonical) != path {
        return Err(io::Error::other("created directory path spelling changed"));
    }
    Ok(AnchoredDir {
        path,
        canonical,
        handle,
        identity,
    })
}

/// Create a file through its directory's handle and keep it pinned: from
/// creation on, some handle without delete sharing is always open. The final
/// one also denies writing, and the bytes are verified through it.
pub fn create_pinned(
    dir: &AnchoredDir,
    name: &str,
    bytes: &[u8],
) -> io::Result<(File, Fingerprint)> {
    const READ: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    const OPTIONS: u32 =
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;
    let mut writer = dir
        .nt_relative(
            name,
            FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ,
            FILE_CREATE,
            OPTIONS,
            ptr::null(),
        )
        .map_err(ntstatus_to_io)?;
    let created = regular_identity(&writer)?;
    writer.write_all(bytes)?;
    writer.sync_all()?;
    // A handle that denies writing cannot be opened while the writer is, so
    // this one keeps the name fixed in between.
    let bridge = dir
        .nt_open_relative(name, READ, FILE_SHARE_READ | FILE_SHARE_WRITE, OPTIONS)
        .map_err(ntstatus_to_io)?;
    drop(writer);
    let mut pin = dir
        .nt_open_relative(name, READ, FILE_SHARE_READ, OPTIONS)
        .map_err(ntstatus_to_io)?;
    drop(bridge);
    let mut pinned = Vec::new();
    pin.read_to_end(&mut pinned)?;
    if regular_identity(&pin)? != created || pinned != bytes {
        return Err(io::Error::other("pinned file is not the created file"));
    }
    let fingerprint = Fingerprint {
        identity: created,
        sha256: sha256_hex(&pinned),
    };
    Ok((pin, fingerprint))
}
