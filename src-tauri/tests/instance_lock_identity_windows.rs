//! Narrow Windows capability probe for reading `instance.lock` identity while
//! `gmm_lib::core::instance_lock::acquire` holds its exclusive `share_mode(0)`
//! handle.
//!
//! What this proves on native Windows (NTFS, ordinary user-style flags):
//! - A competing data-read open (`read(true)`) against the locked pathname
//!   fails with `ERROR_SHARING_VIOLATION` (32), matching the blocker noted in
//!   the feasibility analysis.
//! - An attribute-only open (`FILE_READ_ATTRIBUTES`, `FILE_FLAG_OPEN_REPARSE_POINT`,
//!   sharing read/write/delete) and `std::fs::symlink_metadata` succeed against
//!   the same pathname without releasing the lock and observe the same volume
//!   serial, file index, creation time, single link count, and non-reparse
//!   regular-file attributes.
//! - A competing `instance_lock::acquire` is still refused with
//!   `InstanceLockError::AlreadyRunning` while both the original guard and the
//!   attribute-only probe handle are live, and succeeds again only after the
//!   original guard drops.
//!
//! What this explicitly does NOT prove:
//! - Metadata visibility on a fresh pathname open is **not** a kernel guarantee
//!   against pathname rebinding, rename, or ancestor/reparse substitution
//!   between `acquire` and the probe, because `InstanceLock` does not expose
//!   its held handle and the probe resolves the pathname independently.
//! - Windows-only; compiles away on non-Windows hosts.

#![cfg(windows)]

use std::fs::{self, File, OpenOptions};
use std::io;
use std::mem::MaybeUninit;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::Path;
use std::time::SystemTime;

use gmm_lib::core::instance_lock::{self, InstanceLockError};
use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

const ERROR_SHARING_VIOLATION: i32 = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileIdentity {
    volume_serial: u32,
    file_index: u64,
    created: SystemTime,
    links: u32,
    is_reparse: bool,
    is_dir: bool,
}

fn open_for_attributes(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn read_identity(handle: &File) -> io::Result<FileIdentity> {
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: `handle` is live and `info` is valid writable storage.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `GetFileInformationByHandle` succeeded and initialized `info`.
    let info = unsafe { info.assume_init() };
    let created = handle.metadata()?.created()?;
    Ok(FileIdentity {
        volume_serial: info.dwVolumeSerialNumber,
        file_index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        created,
        links: info.nNumberOfLinks,
        is_reparse: info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0,
        is_dir: info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
    })
}

fn normalized_handle_path(handle: &File) -> io::Result<String> {
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: `handle` is live and `buffer` is valid for its full UTF-16 length.
    // Flag 0 requests the normalized DOS path (`\\?\...`).
    let length = unsafe {
        GetFinalPathNameByHandleW(
            handle.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length >= buffer.len() {
        return Err(io::Error::other("normalized handle path exceeded buffer"));
    }
    String::from_utf16(&buffer[..length])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-16 path"))
}

#[test]
fn instance_lock_allows_attribute_only_identity_probe_while_refusing_data_and_competing_lock() {
    let tmp = TempDir::new().expect("create isolated temporary directory");
    let lock_path = tmp.path().join(instance_lock::LOCK_FILE_NAME);

    // Seed `instance.lock` with ordinary user flags and capture baseline
    // identity before acquiring GMM's real instance lock.
    {
        let seeded = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .expect("create baseline instance.lock");
        seeded.sync_all().expect("sync baseline instance.lock");
    }
    let baseline = {
        let probe = open_for_attributes(&lock_path).expect("baseline attribute-only open");
        read_identity(&probe).expect("baseline identity")
    };
    assert!(!baseline.is_dir, "lock file must be a regular file");
    assert!(
        !baseline.is_reparse,
        "lock file must not be a reparse point"
    );
    assert_eq!(baseline.links, 1, "lock file must have link count 1");

    // Acquire GMM's real `share_mode(0)` instance lock.
    let guard = instance_lock::acquire(tmp.path()).expect("acquire GMM instance lock");
    assert_eq!(guard.path(), lock_path);

    // Data-read access against the locked pathname must fail with
    // ERROR_SHARING_VIOLATION (32).
    let data_read_err = OpenOptions::new()
        .read(true)
        .open(&lock_path)
        .expect_err("data-read open must be refused while share_mode(0) lock is held");
    assert_eq!(
        data_read_err.raw_os_error(),
        Some(ERROR_SHARING_VIOLATION),
        "expected ERROR_SHARING_VIOLATION (32), got {data_read_err:?}",
    );

    // Metadata/identity visibility via an ordinary attribute-only open and
    // `symlink_metadata` succeeds without releasing `guard`. Note: this checks
    // metadata visibility at the pathname, not a kernel guarantee against
    // pathname rebinding or reparse substitution between `acquire` and here.
    let attr_handle = open_for_attributes(&lock_path)
        .expect("attribute-only open must succeed while instance lock is held");
    let while_locked = read_identity(&attr_handle).expect("read identity while locked");
    assert_eq!(
        while_locked, baseline,
        "attribute-only identity while locked must match pre-lock baseline",
    );
    let normalized =
        normalized_handle_path(&attr_handle).expect("query normalized path on attribute handle");
    assert!(
        normalized.starts_with(r"\\?\")
            && normalized
                .to_ascii_lowercase()
                .ends_with(instance_lock::LOCK_FILE_NAME),
        "unexpected normalized lock handle path: {normalized:?}",
    );
    let sym_meta =
        fs::symlink_metadata(&lock_path).expect("symlink_metadata must succeed while locked");
    assert!(sym_meta.is_file(), "symlink_metadata should see a file");

    // Independently assert a competing `instance_lock::acquire` is still
    // refused while both `guard` and `attr_handle` are held.
    match instance_lock::acquire(tmp.path()) {
        Err(InstanceLockError::AlreadyRunning { path }) => {
            assert_eq!(path, lock_path);
        }
        other => {
            panic!("expected AlreadyRunning while lock and attribute probe are live, got {other:?}")
        }
    }

    drop(attr_handle);

    // Confirm competing acquire is still refused after dropping the probe
    // handle and before dropping the original guard.
    assert!(
        matches!(
            instance_lock::acquire(tmp.path()),
            Err(InstanceLockError::AlreadyRunning { .. })
        ),
        "competing acquire must remain refused until the original guard drops",
    );

    // Drop the original guard and verify both data-read and re-acquisition
    // succeed again against the same file identity.
    drop(guard);

    let post_drop_read = OpenOptions::new()
        .read(true)
        .open(&lock_path)
        .expect("data-read open must succeed after guard drops");
    let post_drop_identity = read_identity(&post_drop_read).expect("post-drop identity");
    assert_eq!(post_drop_identity, baseline);
    drop(post_drop_read);

    let reacquired =
        instance_lock::acquire(tmp.path()).expect("re-acquire must succeed after guard drops");
    assert_eq!(reacquired.path(), lock_path);
    drop(reacquired);
}
