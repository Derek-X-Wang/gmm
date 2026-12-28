//! Compiled only by the Windows ZIP integration test, once per scratch tree.
//! The destination is fixed at compilation from the test-owned directory.
//! Neither test takes a runtime path or filename.

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
use std::path::Path;
use std::time::Duration;

// The standalone fixture is std-only, so it does not link GMM or even the
// Windows bindings. This is BY_HANDLE_FILE_INFORMATION from the Windows SDK.
#[repr(C)]
struct FileInformation {
    attributes: u32,
    _times: [u32; 6],
    volume_serial: u32,
    _size: [u32; 2],
    _links: u32,
    index_high: u32,
    index_low: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetFileInformationByHandle(
        handle: std::os::windows::io::RawHandle,
        info: *mut FileInformation,
    ) -> i32;
}

fn hold_directory(directory: &Path) -> File {
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_SHARE_READ_WRITE: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

    let held = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(directory)
        .expect("the compiled-in test directory");
    let mut info = std::mem::MaybeUninit::<FileInformation>::uninit();
    // SAFETY: the file stays open and the buffer is the SDK structure.
    let ok = unsafe { GetFileInformationByHandle(held.as_raw_handle(), info.as_mut_ptr()) };
    assert_ne!(ok, 0, "{}", io::Error::last_os_error());
    // SAFETY: the successful call initialized the entire structure.
    let info = unsafe { info.assume_init() };
    assert_eq!(
        info.attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT),
        FILE_ATTRIBUTE_DIRECTORY
    );
    assert_eq!(
        info.volume_serial,
        env!("GMM_TEST_ZIP_MARKER_VOLUME").parse::<u32>().unwrap()
    );
    let index = (u64::from(info.index_high) << 32) | u64::from(info.index_low);
    assert_eq!(
        index,
        env!("GMM_TEST_ZIP_MARKER_INDEX").parse::<u64>().unwrap()
    );
    held
}

fn write_marker(name: &str) {
    let directory = Path::new(env!("GMM_TEST_ZIP_MARKER_DIRECTORY"));
    let _held = hold_directory(directory);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(name))
        .expect("new marker in the test directory");
    file.write_all(b"synthetic ZIP fixture marker\n").unwrap();
    file.sync_all().unwrap();
    drop(file);
    // The test harness may have printed a partial line before the test ran.
    println!("\nsynthetic fixture running");
    std::thread::sleep(Duration::from_secs(5));
    println!("synthetic fixture finished");
}

#[test]
fn first_marker() {
    write_marker("first-marker.txt");
}

#[test]
fn second_marker() {
    write_marker("second-marker.txt");
}
