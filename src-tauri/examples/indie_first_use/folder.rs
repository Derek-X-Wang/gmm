//! Explorer adapter for the verified directory handoff.

use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_CLASSNAME, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Like the app opener's Windows folder fallback, use the native `explore`
/// verb on the directory. Force the folder class and supply no parameters.
/// The caller holds the verified directory and its ancestors during this call.
pub fn explore(folder: &Path) -> crate::flow::Result<()> {
    let path: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    // The Shell's ordinary paths have a different length limit from NTFS.
    if path.len() > 260 {
        return Err("the verified folder path is too long for this Explorer handoff".into());
    }
    // SAFETY: called on the CLI thread, with no reserved argument.
    let hr = unsafe {
        CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    if hr < 0 {
        return Err(format!("could not initialize Explorer handoff: HRESULT {hr:#x}").into());
    }
    // SAFETY: the structure is a C input/output record whose unused fields
    // must be zero. The path and fixed strings live through the call.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_CLASSNAME | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.lpClass = windows_sys::w!("Folder");
    info.lpVerb = windows_sys::w!("explore");
    info.lpFile = path.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    // SAFETY: `info` contains valid pointers and writable output storage.
    let result = if unsafe { ShellExecuteExW(&mut info) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    };
    // SAFETY: balance the successful initialization on this same thread.
    unsafe { CoUninitialize() };
    result.map_err(|error| format!("could not open the verified game folder: {error}").into())
}
