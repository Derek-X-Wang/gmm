//! One synthetic launch on Windows, for exactly
//! `--data-dir ABSENT_DIR launch fixture.json`.
//!
//! The only program it can start is the running example itself, in its inert
//! fixture mode. It creates its own directory, never opens an existing one and
//! has no save handling.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Child, Command, Stdio};

use sha2::{Digest as _, Sha256};
use windows_sys::Win32::Foundation::{SetHandleInformation, FILETIME, HANDLE_FLAG_INHERIT};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, FILE_SHARE_READ};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const FIXTURE: &str = "fixture.json";
const FENCE: &str = "fixture.lock";
/// `DRIVE_FIXED`; its windows-sys module is not an enabled feature.
const DRIVE_FIXED: u32 = 3;

/// The directory of the one supported invocation, or nothing.
pub fn requested(args: &[OsString]) -> Option<&Path> {
    match args {
        [flag, dir, command, fixture]
            if flag == "--data-dir" && command == "launch" && fixture == FIXTURE =>
        {
            Some(Path::new(dir))
        }
        _ => None,
    }
}

pub fn launch(dir: &Path) -> Result<()> {
    // Everything up to `create_dir` refuses without writing.
    check_new_directory(dir)?;
    let (image, _pin, image_sha256) = pin_image()?;
    fs::create_dir(dir)?;

    // Exclusive: while any handle to this file is open, no other open succeeds.
    let fence = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(dir.join(FENCE))?;
    // The open file inside also keeps the directory from being renamed.
    if canonical_local(dir)?.as_os_str() != dir.as_os_str() {
        return Err("created directory is not at the requested path".into());
    }
    let _descriptor = generate(&dir.join(FIXTURE), &image_sha256)?;

    // The child inherits this handle, so the fence outlives a killed launcher.
    // This process has one thread, so no other child can inherit it.
    // SAFETY: the handle is owned by `fence`.
    let ok = unsafe {
        SetHandleInformation(
            fence.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut child = Command::new(&image)
        .arg(crate::fixture::ARGUMENT)
        .env_clear()
        .current_dir(dir)
        .stdin(Stdio::null())
        .spawn()?;
    let identity = confirm(&child, &image);
    if let Ok(created) = &identity {
        // Losing this line must not abandon the child before it exits.
        let _ = writeln!(
            io::stderr(),
            "synthetic fixture pid {} created {created}",
            child.id()
        );
    }
    // Wait even if confirmation failed. Nothing is ever terminated here.
    let status = child.wait()?;
    identity?;
    if !status.success() {
        return Err(format!("synthetic fixture exited {status}").into());
    }
    Ok(())
}

/// Require an exact canonical parent and a plain new name, so that no alias,
/// link, stream, short name or device can be meant.
fn check_new_directory(dir: &Path) -> Result<()> {
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
        return Err("a new absolute directory is required".into());
    };
    let plain = name.to_str().is_some_and(|name| {
        name.len() <= 64
            && !is_device_name(name)
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    });
    if !plain {
        return Err("a plain ASCII directory name is required".into());
    }
    if parent.join(name).as_os_str() != dir.as_os_str()
        || canonical_local(parent)?.as_os_str() != parent.as_os_str()
    {
        return Err("use the exact canonical absolute path spelling".into());
    }
    match fs::symlink_metadata(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => Err("directory already exists".into()),
    }
}

/// Whether Windows may treat this name as a device in any directory.
fn is_device_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let numbered = ["com", "lpt"].iter().any(|device| {
        name.strip_prefix(device)
            .is_some_and(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit())
    });
    numbered || ["con", "prn", "aux", "nul"].contains(&name.as_str())
}

/// The canonical `X:\...` spelling of an existing path on a fixed local drive.
fn canonical_local(path: &Path) -> Result<PathBuf> {
    let canonical = fs::canonicalize(path)?;
    let drive = match canonical.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(drive) => drive,
            _ => return Err("a local drive path is required".into()),
        },
        _ => return Err("a local drive path is required".into()),
    };
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: `root` is NUL-terminated and outlives the call.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
        return Err("a fixed local drive is required".into());
    }
    let plain = canonical
        .to_str()
        .and_then(|path| path.strip_prefix(r"\\?\"))
        .ok_or("a Unicode path is required")?;
    Ok(PathBuf::from(plain))
}

/// The running example's path and digest, with a handle that denies writing,
/// deleting or renaming the file for as long as it is held.
fn pin_image() -> Result<(PathBuf, File, String)> {
    let path = canonical_local(&std::env::current_exe()?)?;
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)?;
    if canonical_local(&path)?.as_os_str() != path.as_os_str() {
        return Err("running image moved".into());
    }
    let mut hasher = Sha256::new();
    io::copy(&mut &file, &mut hasher)?;
    Ok((path, file, hex::encode(hasher.finalize())))
}

/// Write the same descriptor as the Linux experiment and read it back. The
/// returned handle keeps it unchanged while held.
fn generate(path: &Path, image_sha256: &str) -> Result<File> {
    let bytes = serde_json::to_vec(&serde_json::json!({
        "kind": "gmm-synthetic-fixture-v1",
        "image_sha256": image_sha256,
    }))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    if fs::read(path)? != bytes {
        return Err("fixture descriptor readback mismatch".into());
    }
    Ok(file)
}

/// The child's creation time, once its running image is confirmed to be `image`.
fn confirm(child: &Child, image: &Path) -> Result<u64> {
    const ZERO: FILETIME = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (ZERO, ZERO, ZERO, ZERO);
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: the handle is owned by `child`, all outputs are valid and
    // `length` is the capacity of `buffer`.
    let ok = unsafe {
        GetProcessTimes(
            child.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        ) != 0
            && QueryFullProcessImageNameW(
                child.as_raw_handle(),
                PROCESS_NAME_WIN32,
                buffer.as_mut_ptr(),
                &mut length,
            ) != 0
    };
    if !ok {
        return Err(io::Error::last_os_error().into());
    }
    let running = String::from_utf16(&buffer[..length as usize])?;
    if canonical_local(Path::new(&running))?.as_os_str() != image.as_os_str() {
        return Err("launched image is not the running example".into());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}
