//! Restricted, repeatable reads of the four profile input files.

use super::{configuration, valid_component, Error, Game};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

const MAX_INI: u64 = 256 * 1024;
const MAX_LIST: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    volume: u64,
    identity: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Capture {
    root: PathBuf,
    config: Vec<u8>,
    pub game: Game,
    pub mods: Option<Vec<u8>>,
    pub plugins: Option<Vec<u8>>,
    pub load_order: Option<Vec<u8>>,
    stamps: Vec<Stamp>,
}

struct Directory {
    path: PathBuf,
    file: File,
    stamp: Stamp,
}

fn io_error(error: io::Error) -> Error {
    Error::Io(error.kind())
}

#[cfg(unix)]
fn stamp(file: &File, directory: bool) -> Result<Stamp, Error> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata().map_err(io_error)?;
    if (directory && !metadata.is_dir())
        || (!directory && (!metadata.is_file() || metadata.nlink() != 1))
    {
        return Err(Error::UnsafePath);
    }
    Ok(Stamp {
        volume: metadata.dev(),
        identity: metadata.ino(),
        size: metadata.len(),
        modified: (metadata.mtime(), metadata.mtime_nsec()),
        changed: (metadata.ctime(), metadata.ctime_nsec()),
    })
}

#[cfg(windows)]
fn stamp(file: &File, directory: bool) -> Result<Stamp, Error> {
    use std::mem::MaybeUninit;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_BASIC_INFO,
    };
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: the live file handle and writable output storage are valid.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io_error(io::Error::last_os_error()));
    }
    // SAFETY: the successful call initialized the output structure.
    let info = unsafe { info.assume_init() };
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
        || (!directory && info.nNumberOfLinks != 1)
    {
        return Err(Error::UnsafePath);
    }
    let mut basic = MaybeUninit::<FILE_BASIC_INFO>::uninit();
    // SAFETY: the output is writable storage for the requested information class.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            basic.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(io_error(io::Error::last_os_error()));
    }
    // SAFETY: the successful call initialized the basic information.
    let basic = unsafe { basic.assume_init() };
    Ok(Stamp {
        volume: u64::from(info.dwVolumeSerialNumber),
        identity: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        modified: (basic.LastWriteTime, 0),
        changed: (basic.ChangeTime, 0),
    })
}

#[cfg(unix)]
fn open(parent: Option<&Directory>, path: &Path, directory: bool) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let name = match parent {
        Some(_) => path.file_name().ok_or(io::ErrorKind::InvalidInput)?,
        None => path.as_os_str(),
    };
    let name = CString::new(name.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let parent_fd = parent.map_or(libc::AT_FDCWD, |dir| dir.file.as_raw_fd());
    // O_NONBLOCK also prevents a replaced FIFO from blocking the reader.
    let mut flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
    if directory {
        flags |= libc::O_DIRECTORY;
    }
    // SAFETY: the parent descriptor remains open, the C string is valid, and
    // the flags request read-only access without following the final link.
    let fd = unsafe { libc::openat(parent_fd, name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(windows)]
fn open(_parent: Option<&Directory>, path: &Path, directory: bool) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ,
    };
    let mut options = OpenOptions::new();
    // Directory handles are retained for identity checks. Attribute-only
    // opens do not establish a rename exclusion guarantee; normalized handle
    // paths and the second capture provide additional change detection.
    // File opens request read sharing only during the bounded read.
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    if directory {
        options
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ);
    } else {
        options.read(true).share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

#[cfg(windows)]
fn exact_spelling(file: &File, path: &Path) -> Result<(), Error> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    // Compare the opened object's normalized DOS path, not a second lookup of
    // its name. An ancestor redirected during open cannot redirect this check.
    let mut buffer = vec![0u16; 32768];
    // SAFETY: the file handle is live and the buffer is valid for the stated
    // number of UTF-16 units. Zero requests the normalized DOS path.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    } as usize;
    if length == 0 {
        return Err(io_error(io::Error::last_os_error()));
    }
    if length >= buffer.len() {
        return Err(Error::UnsafePath);
    }
    let canonical = String::from_utf16(&buffer[..length]).map_err(|_| Error::UnsafePath)?;
    let canonical = canonical.strip_prefix(r"\\?\").ok_or(Error::UnsafePath)?;
    if path.to_str() != Some(canonical) {
        return Err(Error::UnsafePath);
    }
    Ok(())
}

#[cfg(unix)]
fn exact_spelling(_file: &File, _path: &Path) -> Result<(), Error> {
    Ok(())
}

fn directory(
    parent: Option<&Directory>,
    path: PathBuf,
    missing: Error,
) -> Result<Directory, Error> {
    let file = open(parent, &path, true).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            missing
        } else {
            io_error(error)
        }
    })?;
    let stamp = stamp(&file, true)?;
    exact_spelling(&file, &path)?;
    Ok(Directory { path, file, stamp })
}

fn instance_chain(path: &Path) -> Result<Vec<Directory>, Error> {
    let raw = path.to_str().ok_or(Error::UnsafePath)?;
    #[cfg(windows)]
    let normalized = raw.replace('/', "\\");
    #[cfg(unix)]
    let normalized = raw.to_owned();
    let path = Path::new(&normalized);
    if !path.is_absolute() {
        return Err(Error::UnsafePath);
    }
    let mut chain = Vec::new();
    let mut prefix = PathBuf::new();
    for component in path.components() {
        match component {
            #[cfg(windows)]
            Component::Prefix(value) if matches!(value.kind(), std::path::Prefix::Disk(_)) => {
                prefix.push(component);
                continue;
            }
            Component::RootDir => (),
            Component::Normal(value) if value.to_str().is_some_and(valid_component) => (),
            _ => return Err(Error::UnsafePath),
        }
        prefix.push(component);
        chain.push(directory(
            chain.last(),
            prefix.clone(),
            Error::MissingInstance,
        )?);
    }
    // Path::components normalizes repeated separators and interior dots.
    // Reject that syntax instead of accepting a second spelling of the root.
    if prefix.as_os_str() != path.as_os_str() || chain.len() < 2 {
        return Err(Error::UnsafePath);
    }
    Ok(chain)
}

fn child_directory(parent: &Directory, name: &str) -> Result<Directory, Error> {
    let child = directory(Some(parent), parent.path.join(name), Error::MissingProfile)?;
    if child.stamp.volume != parent.stamp.volume {
        return Err(Error::UnsafePath);
    }
    Ok(child)
}

fn bounded_file(
    parent: &Directory,
    name: &str,
    limit: u64,
    stamps: &mut Vec<Stamp>,
) -> Result<Option<Vec<u8>>, Error> {
    let path = parent.path.join(name);
    let mut file = match open(Some(parent), &path, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(error)),
    };
    let before = stamp(&file, false)?;
    if before.volume != parent.stamp.volume {
        return Err(Error::UnsafePath);
    }
    exact_spelling(&file, &path)?;
    if before.size > limit {
        return Err(Error::TooLarge);
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() as u64 > limit {
        return Err(Error::TooLarge);
    }
    if bytes.len() as u64 != before.size || stamp(&file, false)? != before {
        return Err(Error::ChangedInputs);
    }
    stamps.push(before);
    Ok(Some(bytes))
}

pub(super) fn capture(instance: &Path, profile: &str) -> Result<Capture, Error> {
    let mut chain = instance_chain(instance)?;
    let root = chain.last().ok_or(Error::UnsafePath)?;
    let mut stamps = Vec::new();
    let config = bounded_file(root, "ModOrganizer.ini", MAX_INI, &mut stamps)?
        .ok_or(Error::MissingConfig)?;
    // Refuse redirected discovery before opening even the default profile.
    let game = configuration(&config, &root.path)?;
    let root_path = root.path.clone();
    let profiles = child_directory(root, "profiles")?;
    let selected = child_directory(&profiles, profile)?;
    let mods = bounded_file(&selected, "modlist.txt", MAX_LIST, &mut stamps)?;
    let plugins = bounded_file(&selected, "plugins.txt", MAX_LIST, &mut stamps)?;
    let load_order = bounded_file(&selected, "loadorder.txt", MAX_LIST, &mut stamps)?;
    let root_index = chain.len() - 1;
    chain.extend([profiles, selected]);
    for (index, dir) in chain.into_iter().enumerate() {
        let after = stamp(&dir.file, true)?;
        if index < root_index {
            // Other users of the ancestor may change its directory entries.
            // Only its identity is relevant to the explicitly owned root.
            stamps.push(Stamp {
                size: 0,
                modified: (0, 0),
                changed: (0, 0),
                ..after
            });
        } else {
            if dir.stamp != after {
                return Err(Error::ChangedInputs);
            }
            stamps.push(after);
        }
    }
    Ok(Capture {
        root: root_path,
        config,
        game,
        mods,
        plugins,
        load_order,
        stamps,
    })
}
