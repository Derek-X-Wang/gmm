//! Read-only directory suitability for optional native ZIP picker hints.

use std::path::{Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN,
};

use super::common::{refuse_nested, Held};
use super::windows_files::{handle_info, AnchoredDir};
use super::Result;

/// Return the original spelling only when it names an ordinary local NTFS
/// directory outside installations and stages. No handles or identities escape:
/// the picker and the subsequently confirmed operation must validate anew.
pub(crate) fn validated_directory(path: PathBuf) -> Option<PathBuf> {
    open_directory(&path).ok()?;
    Some(path)
}

/// Retain the exact local, non-reparse directory and all ancestors for a
/// separately confirmed operation.
pub(super) fn open_directory(path: &Path) -> Result<Held> {
    let text = path.to_str().ok_or("non-Unicode picker hint")?;
    let bytes = text.as_bytes();
    // Refuse relative, UNC, device and verbatim paths before touching the disk.
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || &bytes[1..3] != b":\\" {
        return Err("expected an absolute DOS drive path".into());
    }
    let root = &text[..3];
    let components = &text[3..];
    if !components.is_empty() {
        for name in components.split('\\') {
            super::windows_files::require_simple_name(name)?;
            // NTFS components are limited to 255 UTF-16 code units. Check
            // before an anchored open converts the name length to a u16.
            if name.encode_utf16().take(256).count() > 255
                || name.ends_with(['.', ' '])
                || name.contains(['<', '>', '"', '|', '?', '*'])
                || name.chars().any(char::is_control)
                || (name.is_ascii() && super::archive::check_component(name).is_err())
            {
                return Err("unsupported directory spelling".into());
            }
        }
    }
    let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: wide is a live, NUL-terminated DOS drive root.
    let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
    // DRIVE_REMOVABLE (2) or DRIVE_FIXED (3). AnchoredDir also requires NTFS.
    if !matches!(kind, 2 | 3) {
        return Err("expected a local drive".into());
    }
    // Walk from the root using existing no-reparse child opens. This avoids
    // following a persisted hint through a junction or network redirect.
    let mut dir = AnchoredDir::open(Path::new(root))?;
    if dir.canonical != format!(r"\\?\{root}") {
        return Err("drive spelling differs".into());
    }
    check_online(&dir)?;
    let mut above = Vec::new();
    if !components.is_empty() {
        for name in components.split('\\') {
            let child = dir.open_child_dir(name)?;
            check_online(&child)?;
            above.push(dir);
            dir = child;
        }
    }
    if dir.canonical != format!(r"\\?\{text}") {
        return Err("directory spelling differs".into());
    }
    above.reverse();
    let held = Held { dir, above };
    refuse_nested(&held)?;
    Ok(held)
}

fn check_online(directory: &AnchoredDir) -> Result<()> {
    let attributes = handle_info(&directory.handle)?.dwFileAttributes;
    if attributes
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
            | FILE_ATTRIBUTE_RECALL_ON_OPEN)
        != 0
    {
        return Err("directory is offline".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlong_unicode_components_are_rejected_before_drive_probe() {
        // Exercise the UTF-16 limit (including surrogate pairs) and the old
        // u16-byte-length overflow directly, without a worker catching a panic.
        for name in ["😀".repeat(128), "界".repeat(32_768)] {
            let path = PathBuf::from(format!(r"C:\{name}"));
            let Err(error) = open_directory(&path) else {
                panic!("overlong Unicode directory component was accepted");
            };
            assert_eq!(error.to_string(), "unsupported directory spelling");
        }
    }
}
