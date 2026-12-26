//! Linux-only, descriptor-relative filesystem operations. Directory descriptors
//! pin the objects even if their names are moved. All caller-selected paths
//! must be absolute and free of symlinks, including their ancestors.

use super::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

pub const SAVE_LIMIT: u64 = 64 * 1024;
pub const ZIP_LIMIT: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    device: u64,
    inode: u64,
    created_seconds: u64,
    created_nanos: u32,
}

impl Identity {
    fn of(meta: &Metadata) -> Result<Self> {
        // An inode number can be reused after deletion. Require filesystem
        // birth time as well, or refuse this experimental filesystem.
        let created = meta.created()?.duration_since(std::time::UNIX_EPOCH)?;
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
            created_seconds: created.as_secs(),
            created_nanos: created.subsec_nanos(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub path: PathBuf,
    pub identity: Identity,
}

pub struct Dir(File);

impl Dir {
    pub fn open(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            return Err("absolute path required".into());
        }
        let mut dir = Self(File::open("/")?);
        let mut cleaned = PathBuf::from("/");
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    dir = dir.child(Path::new(name))?;
                    cleaned.push(name);
                }
                _ => return Err("ambiguous path component".into()),
            }
        }
        if path.as_os_str() != cleaned.as_os_str() {
            return Err("use the exact absolute path spelling".into());
        }
        Ok(dir)
    }

    pub fn child(&self, name: &Path) -> Result<Self> {
        Ok(Self(
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(self.path().join(name))?,
        ))
    }

    pub fn path(&self) -> PathBuf {
        fd_path(&self.0)
    }

    pub fn identity(&self) -> Result<Identity> {
        Identity::of(&self.0.metadata()?)
    }

    pub fn private(&self) -> Result<()> {
        let meta = self.0.metadata()?;
        // SAFETY: geteuid has no arguments or memory access.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err("experiment directories must be private to the current user".into());
        }
        Ok(())
    }

    pub fn location(&self, path: &Path) -> Result<Location> {
        let location = Location {
            path: path.to_owned(),
            identity: self.identity()?,
        };
        self.check_location(&location)?;
        Ok(location)
    }

    pub fn check_location(&self, location: &Location) -> Result<()> {
        self.private()?;
        if self.identity()? != location.identity
            || Self::open(&location.path)?.identity()? != location.identity
        {
            return Err("directory identity or spelling changed".into());
        }
        Ok(())
    }

    pub fn create(&self, name: &Path) -> Result<Self> {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(self.path().join(name))?;
        let dir = self.child(name)?;
        dir.private()?;
        self.sync()?;
        Ok(dir)
    }

    pub fn create_absolute(path: &Path) -> Result<Self> {
        let (parent, name) = parent_and_name(path)?;
        let dir = parent.create(name)?;
        dir.location(path)?;
        Ok(dir)
    }

    pub fn file(&self, name: &str) -> Result<File> {
        regular(
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(self.path().join(name))?,
        )
    }

    pub fn new_file(&self, name: &str) -> Result<File> {
        Ok(OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.path().join(name))?)
    }

    pub fn write(&self, name: &str, bytes: &[u8]) -> Result<()> {
        let mut file = self.new_file(name)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        if read(self.file(name)?, bytes.len() as u64)? != bytes {
            return Err("write readback mismatch".into());
        }
        self.sync()
    }

    pub fn sync(&self) -> Result<()> {
        self.0.sync_all()?;
        Ok(())
    }

    pub fn present(&self, name: &str) -> Result<bool> {
        match fs::symlink_metadata(self.path().join(name)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn names(&self) -> Result<Vec<String>> {
        fs::read_dir(self.path())?
            .map(|entry| {
                Ok(entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| "non-UTF8 entry")?)
            })
            .collect()
    }

    pub fn publish(&self, stage: &str, name: &str) -> Result<()> {
        self.rename(stage, name, libc::RENAME_NOREPLACE)?;
        self.sync()
    }

    pub fn exchange(&self, first: &str, second: &str) -> Result<()> {
        self.rename(first, second, libc::RENAME_EXCHANGE)?;
        self.sync()
    }

    fn rename(&self, first: &str, second: &str, flags: u32) -> Result<()> {
        let first = CString::new(first)?;
        let second = CString::new(second)?;
        // SAFETY: valid directory descriptors and NUL-terminated names.
        let result = unsafe {
            libc::renameat2(
                self.0.as_raw_fd(),
                first.as_ptr(),
                self.0.as_raw_fd(),
                second.as_ptr(),
                flags,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}

pub fn parent_and_name(path: &Path) -> Result<(Dir, &Path)> {
    let parent = Dir::open(path.parent().ok_or("missing parent")?)?;
    let name = Path::new(path.file_name().ok_or("missing name")?);
    if path.as_os_str() != path.parent().unwrap().join(name).as_os_str() {
        return Err("ambiguous path spelling".into());
    }
    Ok((parent, name))
}

pub fn regular(file: File) -> Result<File> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err("expected one regular, non-linked file".into());
    }
    Ok(file)
}

pub fn identity(file: &File) -> Result<Identity> {
    Identity::of(&file.metadata()?)
}

pub fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

pub fn read(file: File, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("file exceeds experiment size limit".into());
    }
    Ok(bytes)
}

pub fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn hash(file: File, limit: u64) -> Result<String> {
    let mut remaining = file.take(limit + 1);
    let mut hasher = Sha256::new();
    let count = std::io::copy(&mut remaining, &mut hasher)?;
    if count > limit {
        return Err("file exceeds experiment size limit".into());
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn flock(file: &File) -> Result<()> {
    // SAFETY: file is open throughout the call.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("another synthetic fixture or command is active".into());
    }
    Ok(())
}

pub fn inherit(file: &File) -> Result<OwnedFd> {
    // SAFETY: F_DUPFD duplicates a valid file descriptor without CLOEXEC.
    // The child shares the flock even if its launching parent is killed.
    let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 3) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: successful fcntl returns a new descriptor owned by this caller.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
