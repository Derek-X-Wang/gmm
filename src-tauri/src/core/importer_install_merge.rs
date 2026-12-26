//! Add-only publication of installer examples into an existing Mods tree.
//!
//! Keep the destination directories open, descend without following a link,
//! and publish each absent child relative to its parent handle. The staged
//! tree is on the game volume, so no fallback copy is necessary.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use super::{
    install_root_conflict, Error, Result, MODS_BEFORE_DESCEND_TEST_SEAM,
    MODS_BEFORE_PUBLISH_TEST_SEAM,
};
use crate::core::{library_audit::is_link_or_reparse_point, CrashHook};

struct Directory {
    path: PathBuf,
    handle: File,
}

impl Directory {
    fn new(path: PathBuf, handle: File) -> io::Result<Self> {
        let metadata = handle.metadata()?;
        if !metadata.is_dir() || is_link_or_reparse_point(&metadata) {
            return Err(io::Error::other(
                "Mods directory changed to a link or non-directory",
            ));
        }
        Ok(Self { path, handle })
    }

    fn open_root(path: &Path) -> io::Result<Self> {
        let path = fs::canonicalize(path)?;
        Self::new(path.clone(), platform::open_root(&path)?)
    }

    fn open_child(&self, name: &OsStr) -> io::Result<Self> {
        Self::new(
            self.path.join(name),
            platform::open_child(&self.handle, name)?,
        )
    }

    fn ensure_current(&self) -> Result<()> {
        platform::ensure_current(&self.path, &self.handle).map_err(|source| Error::Importer(format!(
            "Mods directory {} changed while installing: {source}; GMM preserved the affected entries, inspect the path before retrying recovery",
            self.path.display()
        )))
    }

    fn merge(&self, staging: &Path, hook: Option<&CrashHook>) -> Result<()> {
        for entry in fs::read_dir(staging).map_err(|source| Error::Io {
            path: staging.to_path_buf(),
            source,
        })? {
            let entry = entry.map_err(|source| Error::Io {
                path: staging.to_path_buf(),
                source,
            })?;
            let name = entry.file_name();
            let from = entry.path();
            let to = self.path.join(&name);
            let source_type = entry.file_type().map_err(|source| Error::Io {
                path: from.clone(),
                source,
            })?;
            // A path lookup is only a hint to skip an occupied entry or try
            // descending. No filesystem write uses the looked-up pathname.
            let destination =
                crate::core::filesystem::symlink_metadata_if_exists(&to).map_err(|source| {
                    Error::Io {
                        path: to.clone(),
                        source,
                    }
                })?;
            if let Some(destination) = destination {
                if source_type.is_dir()
                    && destination.is_dir()
                    && !is_link_or_reparse_point(&destination)
                {
                    if let Some(hook) = hook {
                        hook(MODS_BEFORE_DESCEND_TEST_SEAM);
                    }
                    self.ensure_current()?;
                    self.open_child(&name)
                        .map_err(|source| Error::Importer(format!(
                            "could not safely open the Mods directory {}: {source}; GMM preserved it, inspect the path before retrying recovery",
                            to.display()
                        )))?
                        .merge(&from, hook)?;
                }
                continue;
            }
            if let Some(hook) = hook {
                hook(MODS_BEFORE_PUBLISH_TEST_SEAM);
            }
            self.ensure_current()?;
            if let Err(source) = platform::publish(&from, &self.handle, &name) {
                // A competing file or junction is user-owned. Report the
                // conflict without copying into it or deleting it.
                if source.kind() == io::ErrorKind::AlreadyExists
                    || crate::core::filesystem::symlink_metadata_if_exists(&to)
                        .map_err(|source| Error::Io {
                            path: to.clone(),
                            source,
                        })?
                        .is_some()
                {
                    return Err(install_root_conflict(&to));
                }
                return Err(Error::Io { path: to, source });
            }
        }
        Ok(())
    }
}

pub(super) fn merge_staged_mods(
    staging: &Path,
    game_dir: &Path,
    name: &OsStr,
    hook: Option<&CrashHook>,
) -> Result<()> {
    let root = Directory::open_root(game_dir).map_err(|source| Error::Io {
        path: game_dir.to_path_buf(),
        source,
    })?;
    let mods = root.open_child(name).map_err(|source| Error::Io {
        path: game_dir.join(name),
        source,
    })?;
    mods.merge(staging, hook)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod platform {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawFd, FromRawFd},
    };

    pub(super) fn open_root(path: &Path) -> io::Result<File> {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    }

    pub(super) fn open_child(parent: &File, name: &OsStr) -> io::Result<File> {
        let name = CString::new(name.as_bytes())?;
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn ensure_current(path: &Path, handle: &File) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let live = fs::symlink_metadata(path)?;
        let held = handle.metadata()?;
        if live.is_dir()
            && !is_link_or_reparse_point(&live)
            && (live.dev(), live.ino()) == (held.dev(), held.ino())
        {
            Ok(())
        } else {
            Err(io::Error::other("directory identity changed"))
        }
    }

    pub(super) fn publish(from: &Path, parent: &File, name: &OsStr) -> io::Result<()> {
        let from = CString::new(from.as_os_str().as_bytes())?;
        let name = CString::new(name.as_bytes())?;
        #[cfg(target_os = "linux")]
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                from.as_ptr(),
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        #[cfg(target_os = "macos")]
        let result = unsafe {
            libc::renameatx_np(
                libc::AT_FDCWD,
                from.as_ptr(),
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::RENAME_EXCL,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::mem::{size_of, MaybeUninit};
    use std::os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    };
    use std::ptr;
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FileRenameInformation, NtOpenFile, NtSetInformationFile, FILE_DIRECTORY_FILE,
        FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_RENAME_INFORMATION_0,
        FILE_SYNCHRONOUS_IO_NONALERT,
    };
    use windows_sys::Win32::Foundation::{
        RtlNtStatusToDosError, HANDLE, INVALID_HANDLE_VALUE, UNICODE_STRING,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    // The native rename opens the target parent for the actual write. Keep
    // the anchor itself traversal/read-attributes only, following the
    // native API's documented sharing-safe access pattern.
    const DIRECTORY_ACCESS: u32 = FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE;
    // Exclude directory deletion/renaming while the merge holds the parent.
    const DIRECTORY_SHARING: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

    pub(super) fn open_root(path: &Path) -> io::Result<File> {
        fs::OpenOptions::new()
            .access_mode(DIRECTORY_ACCESS)
            .share_mode(DIRECTORY_SHARING)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    pub(super) fn open_child(parent: &File, name: &OsStr) -> io::Result<File> {
        let name: Vec<u16> = name.encode_wide().collect();
        let length = u16::try_from(name.len() * size_of::<u16>()).map_err(io::Error::other)?;
        let unicode = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: name.as_ptr().cast_mut(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: parent.as_raw_handle(),
            ObjectName: &unicode,
            Attributes: 0x40, // OBJ_CASE_INSENSITIVE, consistent with NTFS lookup
            SecurityDescriptor: ptr::null(),
            SecurityQualityOfService: ptr::null(),
        };
        let mut raw: HANDLE = ptr::null_mut();
        let mut status_block = MaybeUninit::<IO_STATUS_BLOCK>::zeroed();
        let status = unsafe {
            NtOpenFile(
                &mut raw,
                DIRECTORY_ACCESS,
                &attributes,
                status_block.as_mut_ptr(),
                DIRECTORY_SHARING,
                FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            )
        };
        if status < 0 {
            return Err(io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(status) } as i32,
            ));
        }
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::other(
                "opening Mods directory returned no handle",
            ));
        }
        Ok(unsafe { File::from_raw_handle(raw) })
    }

    pub(super) fn ensure_current(path: &Path, handle: &File) -> io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let live = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let identity = |file: &File| -> io::Result<(u32, u32, u32)> {
            let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let info = unsafe { info.assume_init() };
            Ok((
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
            ))
        };
        let metadata = live.metadata()?;
        if metadata.is_dir()
            && !is_link_or_reparse_point(&metadata)
            && identity(&live)? == identity(handle)?
        {
            Ok(())
        } else {
            Err(io::Error::other("directory identity changed"))
        }
    }

    pub(super) fn publish(from: &Path, parent: &File, name: &OsStr) -> io::Result<()> {
        // Open synchronously (no FILE_FLAG_OVERLAPPED), with DELETE access
        // for the rename. This is a staged entry, not the guarded parent.
        let source = fs::OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(from)
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("open staged entry for rename: {error}"),
                )
            })?;
        let name: Vec<u16> = name.encode_wide().collect();
        let bytes = name.len() * size_of::<u16>();
        let length = u32::try_from(bytes).map_err(io::Error::other)?;
        // FILE_RENAME_INFORMATION has a trailing variable-length name.
        // The native API requires at least sizeof(struct) + name bytes.
        let buffer_len = size_of::<FILE_RENAME_INFORMATION>() + bytes;
        let mut buffer = vec![0u64; buffer_len.div_ceil(size_of::<u64>())];
        let information = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        // Use the native FileRenameInformation class, not Win32
        // SetFileInformationByHandle(FileRenameInfo), whose directory-
        // relative form can return ERROR_INVALID_PARAMETER (WinError 87).
        // The native interface explicitly supports a simple name relative
        // to a directory handle and ReplaceIfExists = FALSE.
        unsafe {
            (*information).Anonymous = FILE_RENAME_INFORMATION_0 { ReplaceIfExists: 0 };
            (*information).RootDirectory = parent.as_raw_handle();
            (*information).FileNameLength = length;
            ptr::copy_nonoverlapping(
                name.as_ptr(),
                ptr::addr_of_mut!((*information).FileName).cast::<u16>(),
                name.len(),
            );
        }
        let mut io_status = MaybeUninit::<IO_STATUS_BLOCK>::zeroed();
        let status = unsafe {
            NtSetInformationFile(
                source.as_raw_handle(),
                io_status.as_mut_ptr(),
                information.cast::<c_void>(),
                u32::try_from(buffer_len).map_err(io::Error::other)?,
                FileRenameInformation,
            )
        };
        if status < 0 {
            let error =
                io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32);
            Err(io::Error::new(
                error.kind(),
                format!(
                    "NtSetInformationFile(FileRenameInformation), NTSTATUS 0x{:08X}: {error}",
                    status as u32
                ),
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod platform {
    use super::*;
    pub(super) fn open_root(_path: &Path) -> io::Result<File> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    pub(super) fn open_child(_parent: &File, _name: &OsStr) -> io::Result<File> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    pub(super) fn ensure_current(_path: &Path, _handle: &File) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    pub(super) fn publish(_from: &Path, _parent: &File, _name: &OsStr) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::junction;
    use tempfile::TempDir;

    #[test]
    fn anchored_publication_moves_files_and_directories_without_replacing() {
        let temp = TempDir::new().unwrap();
        let staging = temp.path().join("staging");
        let game = temp.path().join("game");
        let mods = game.join("Mods");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&mods).unwrap();
        let root = Directory::open_root(&game).unwrap();
        let destination = root.open_child(OsStr::new("Mods")).unwrap();

        // A non-ASCII name also exercises the native UTF-16 byte length on
        // Windows. Both the file and a whole directory must publish normally.
        let name = OsStr::new("example-配置-🎮.ini");
        let source = staging.join("file");
        fs::write(&source, b"shipped bytes").unwrap();
        platform::publish(&source, &destination.handle, name).expect("publish new file");
        assert!(!super::super::entry_present(&source).unwrap());
        assert_eq!(fs::read(mods.join(name)).unwrap(), b"shipped bytes");
        fs::write(&source, b"second file").unwrap();
        platform::publish(&source, &destination.handle, name).expect_err("refuse occupied file");
        assert_eq!(fs::read(&source).unwrap(), b"second file");
        assert_eq!(fs::read(mods.join(name)).unwrap(), b"shipped bytes");

        let name = OsStr::new("Examples");
        let source = staging.join("directory");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("shipped.ini"), b"example").unwrap();
        platform::publish(&source, &destination.handle, name).expect("publish new directory");
        assert!(!super::super::entry_present(&source).unwrap());
        assert_eq!(
            fs::read(mods.join(name).join("shipped.ini")).unwrap(),
            b"example"
        );
        fs::create_dir(&source).unwrap();
        fs::write(source.join("different.ini"), b"second directory").unwrap();
        platform::publish(&source, &destination.handle, name)
            .expect_err("refuse occupied directory");
        assert_eq!(
            fs::read(source.join("different.ini")).unwrap(),
            b"second directory"
        );
        assert_eq!(
            fs::read(mods.join(name).join("shipped.ini")).unwrap(),
            b"example"
        );
        assert!(!super::super::entry_present(&mods.join(name).join("different.ini")).unwrap());
    }

    #[test]
    fn anchored_publication_refuses_an_occupied_link_without_following_it() {
        let temp = TempDir::new().unwrap();
        let staging = temp.path().join("staging");
        let mods = temp.path().join("Mods");
        let outside = temp.path().join("outside");
        for dir in [&staging, &mods, &outside] {
            fs::create_dir(dir).unwrap();
        }
        fs::write(staging.join("existing.ini"), b"shipped bytes").unwrap();
        fs::write(outside.join("existing.ini"), b"user bytes").unwrap();
        let name = OsStr::new("Example");
        let link = mods.join(name);
        let destination = Directory::open_root(&mods).unwrap();
        junction::create(&link, &outside).unwrap();
        platform::publish(&staging, &destination.handle, name).expect_err("refuse late link");
        assert!(is_link_or_reparse_point(
            &fs::symlink_metadata(&link).unwrap()
        ));
        assert_eq!(
            fs::read(staging.join("existing.ini")).unwrap(),
            b"shipped bytes"
        );
        assert_eq!(
            fs::read(outside.join("existing.ini")).unwrap(),
            b"user bytes"
        );
        junction::remove(&link).unwrap();
    }
}
