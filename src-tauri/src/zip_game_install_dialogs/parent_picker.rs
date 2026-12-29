//! Optional starting-folder setup for the dormant ZIP parent picker. Unlike
//! the plugin's Option-valued callback, the native COM calls distinguish a
//! failed hint before Show from a cancellation of the shown dialog.

use std::marker::PhantomData;
use std::path::{Component, Path, PathBuf, Prefix};
use std::rc::Rc;

use tauri::{Runtime, WebviewWindow};
use windows::core::{w, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};

use super::{prompt_owner, Ticket};
use crate::command_error::{CommandError, CommandResult};

const CANCELLED: HRESULT = HRESULT(0x800704c7_u32 as i32); // HRESULT_FROM_WIN32(ERROR_CANCELLED)
const MAX_PATH_UNITS: usize = 32_768;

/// Called only in NativeDialogs' main-thread dispatch, just like confirmation.
/// Neither COM objects nor the apartment guard leave the owning thread.
pub(super) fn pick<R: Runtime>(
    window: &WebviewWindow<R>,
    ticket: Ticket,
    directory: &Path,
) -> CommandResult<Option<PathBuf>> {
    prompt_owner(window, ticket)?;
    let _apartment = Apartment::initialize()?;
    choose(directory, NativeParentDialog::new, || {
        prompt_owner(window, ticket).map(HWND)
    })
}

struct Apartment(PhantomData<Rc<()>>);

impl Apartment {
    fn initialize() -> CommandResult<Self> {
        // SAFETY: called on the checked main window's thread. Both S_OK and
        // S_FALSE require a matching CoUninitialize; an error never does.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                .ok()
                .map_err(|error| native_error("initialize", error.code()))?;
        }
        Ok(Self(PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: successful initialization is balanced on this same thread,
        // after choose has released all of its native dialog interfaces.
        unsafe { CoUninitialize() }
    }
}

trait ParentDialog {
    fn set_starting_directory(&self, directory: &Path) -> CommandResult<()>;
    fn show(&self, owner: HWND) -> Result<(), HRESULT>;
    fn result(&self) -> CommandResult<PathBuf>;
}

fn choose<D: ParentDialog>(
    directory: &Path,
    mut create: impl FnMut() -> CommandResult<D>,
    mut check_owner: impl FnMut() -> CommandResult<HWND>,
) -> CommandResult<Option<PathBuf>> {
    check_owner()?;
    let mut dialog = create()?;
    if dialog.set_starting_directory(directory).is_err() {
        // Only this optional setup may fail silently. Discard any partially
        // configured dialog before constructing a fresh unhinted one. Both
        // are still unshown. Keep the typed backend for the fallback so its
        // Show errors also remain distinguishable from actual cancellation.
        drop(dialog);
        check_owner()?;
        dialog = create()?;
    }

    let owner = check_owner()?;
    let shown = dialog.show(owner);
    check_owner()?;
    match shown {
        Ok(()) => {
            let result = dialog.result();
            check_owner()?;
            result.map(Some)
        }
        Err(code) if code == CANCELLED => Ok(None),
        Err(code) => Err(native_error("show", code)),
    }
}

struct NativeParentDialog(IFileOpenDialog);

impl NativeParentDialog {
    fn new() -> CommandResult<Self> {
        // SAFETY: the caller holds an STA initialization for this thread, and
        // the typed COM interface owns its reference until it is dropped.
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
                .map_err(|error| native_error("create", error.code()))?;
        // SAFETY: the dialog is live and has not been shown. Preserve the
        // normal open dialog options while requiring a filesystem folder.
        unsafe {
            let options = dialog
                .GetOptions()
                .map_err(|error| native_error("read options for", error.code()))?;
            dialog
                .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
                .map_err(|error| native_error("configure", error.code()))?;
            dialog
                .SetTitle(w!("Choose the parent of the new installation folder"))
                .map_err(|error| native_error("title", error.code()))?;
        }
        Ok(Self(dialog))
    }
}

impl ParentDialog for NativeParentDialog {
    fn set_starting_directory(&self, directory: &Path) -> CommandResult<()> {
        let text = super::display_path(directory)?;
        let mut wide: Vec<u16> = text.encode_utf16().take(MAX_PATH_UNITS).collect();
        if wide.is_empty() || wide.len() >= MAX_PATH_UNITS || wide.contains(&0) {
            return Err(CommandError::other("invalid ZIP parent picker hint"));
        }
        wide.push(0);
        // SAFETY: wide is bounded and NUL-terminated; the Shell item is owned
        // locally and remains alive through SetFolder on the unshown dialog.
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)
                .map_err(|error| native_error("parse the starting folder for", error.code()))?;
            // SetFolder only navigates to the initial directory, consistently
            // with the plugin's existing starting-directory behavior. It
            // supplies neither a filename nor an accepted selection.
            self.0
                .SetFolder(&item)
                .map_err(|error| native_error("set the starting folder for", error.code()))
        }
    }

    fn show(&self, owner: HWND) -> Result<(), HRESULT> {
        // SAFETY: choose checked the original owner on its own main thread
        // immediately before this owned modal call. Show is called only once.
        unsafe { self.0.Show(Some(owner)) }.map_err(|error| error.code())
    }

    fn result(&self) -> CommandResult<PathBuf> {
        // SAFETY: choose calls GetResult only after a successful Show. Both
        // the Shell item and its allocated path are released on this STA.
        let item = unsafe { self.0.GetResult() }
            .map_err(|error| native_error("read the choice from", error.code()))?;
        let path = ShellPath {
            value: unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
                .map_err(|error| native_error("read the filesystem path from", error.code()))?,
        };
        path.to_path_buf()
    }
}

struct ShellPath {
    value: PWSTR,
}

impl ShellPath {
    fn to_path_buf(&self) -> CommandResult<PathBuf> {
        let pointer = self.value.0;
        if pointer.is_null() {
            return Err(CommandError::other(
                "the ZIP parent picker returned no path",
            ));
        }
        // SAFETY: successful GetDisplayName returns an allocated NUL-terminated
        // UTF-16 string. Read only through its terminator, bounded by the same
        // path capacity used by the ZIP filesystem checks; the guard owns it.
        for len in 0..MAX_PATH_UNITS {
            if unsafe { *pointer.add(len) } == 0 {
                let units = unsafe { std::slice::from_raw_parts(pointer, len) };
                return local_selection(units);
            }
        }
        Err(CommandError::other(
            "the ZIP parent picker path is too long",
        ))
    }
}

impl Drop for ShellPath {
    fn drop(&mut self) {
        // SAFETY: GetDisplayName allocated this pointer with the COM task
        // allocator. This private guard releases it once, including on error.
        unsafe { CoTaskMemFree(Some(self.value.0.cast_const().cast())) }
    }
}

fn local_selection(units: &[u16]) -> CommandResult<PathBuf> {
    let text = String::from_utf16(units)
        .map_err(|_| CommandError::other("the ZIP parent picker path is not valid Unicode"))?;
    let path = PathBuf::from(text);
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    {
        return Err(CommandError::other("choose a local filesystem path"));
    }
    // Return the exact selected spelling to the original ZIP plan checks.
    Ok(path)
}

fn native_error(action: &str, code: HRESULT) -> CommandError {
    CommandError::other(format!(
        "could not {action} ZIP parent picker (HRESULT 0x{:08X})",
        code.0 as u32
    ))
}

#[cfg(test)]
mod tests;
