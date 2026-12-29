//! Shared read-only ZIP planning and held filesystem inventory.
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read as _, Seek as _};
use std::path::Path;

use gmm_lib::core::zip_import::{self, ImportZipOptions};
use serde::{Deserialize, Serialize};
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_SHARE_READ, SYNCHRONIZE};

use super::{archive, windows_files, Result};
use windows_files::{
    normalized_handle_path, ntstatus_to_io, regular_identity, sha256_hex, AnchoredDir,
    FileIdentity, Fingerprint, FILE_NON_DIRECTORY_FILE, FILE_READ_DATA, READ_LIMIT,
};

pub(super) const INSTALL_RECEIPT: &str = "zip-install-v1.json";

pub(super) const ZIP_OPTIONS: ImportZipOptions = ImportZipOptions {
    max_uncompressed_bytes: READ_LIMIT,
    max_entries: archive::MAX_ENTRIES as u32,
};
pub(super) const OPEN_FILE: u32 =
    FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;

/// One extracted file, by its path below the content directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct GameFile {
    pub(super) path: String,
    pub(super) file: Fingerprint,
}

/// A directory and everything above it, held against rename and deletion.
pub(super) struct Held {
    pub(super) dir: AnchoredDir,
    pub(super) above: Vec<AnchoredDir>,
}

impl Held {
    /// Open a caller's directory. Only its one exact spelling is accepted: a
    /// link, short name, other case or mapped drive has a different one.
    pub(super) fn open(path: &Path) -> Result<Self> {
        let text = path.to_str().ok_or("the path is not valid Unicode")?;
        let dir = AnchoredDir::open(path)?;
        if dir.canonical != format!(r"\\?\{text}") {
            return Err(format!(
                "refusing {text:?}: use the exact full path {:?}",
                dir.canonical.trim_start_matches(r"\\?\")
            )
            .into());
        }
        let above = dir
            .path
            .ancestors()
            .skip(1)
            .map(AnchoredDir::open)
            .collect::<std::io::Result<Vec<_>>>()?;
        if normalized_handle_path(&dir.handle)? != dir.canonical {
            return Err("a directory moved while it was opened".into());
        }
        Ok(Self { dir, above })
    }

    #[allow(dead_code)] // Used by the separate first-use state flow.
    pub(super) fn is_or_is_below(&self, directory: FileIdentity) -> bool {
        self.dir.identity == directory || self.above.iter().any(|dir| dir.identity == directory)
    }
}

pub(super) fn split(path: &Path) -> Result<(&Path, &str)> {
    let name = path.file_name().and_then(|name| name.to_str());
    match (path.parent(), name) {
        // `file_name` ignores trailing separators and dots, so compare spelling.
        (Some(parent), Some(name)) if parent.join(name).as_os_str() == path.as_os_str() => {
            Ok((parent, name))
        }
        _ => Err("expected the full path of one file or directory".into()),
    }
}

/// A caller's file, open for reading. Nobody can write, rename or delete it
/// while this lives, and a file that is already open for writing is refused.
pub(super) struct Source {
    #[allow(dead_code)] // Keeps the source ancestors held; the state flow also inspects them.
    pub(super) held: Held,
    pub(super) file: File,
    pub(super) identity: FileIdentity,
    pub(super) path: String,
    #[allow(dead_code)] // The separate first-use state flow uses the source name.
    pub(super) name: String,
    pub(super) bytes: Vec<u8>,
}

impl Source {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let (parent, name) = split(path)?;
        let held = Held::open(parent)?;
        windows_files::require_simple_name(name)?;
        let file = held
            .dir
            .nt_open_relative(
                name,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ,
                OPEN_FILE,
            )
            .map_err(|status| {
                let error = ntstatus_to_io(status);
                match error.raw_os_error() {
                    Some(code) if code == ERROR_SHARING_VIOLATION as i32 => {
                        format!("{name:?} is in use; close the program that has it open")
                    }
                    _ => format!("cannot open {name:?}: {error}"),
                }
            })?;
        let identity = regular_identity(&file)?;
        let canonical = normalized_handle_path(&file)?;
        if Path::new(&canonical) != held.dir.path.join(name) {
            return Err(format!("refusing {name:?}: use the file's exact name").into());
        }
        let bytes = read_all(&file, READ_LIMIT)?;
        Ok(Self {
            path: path.to_str().ok_or("the path is not valid Unicode")?.into(),
            name: name.into(),
            held,
            file,
            identity,
            bytes,
        })
    }

    /// Read the still open file again and compare.
    pub(super) fn check_unchanged(&mut self) -> Result<()> {
        self.file.rewind()?;
        if regular_identity(&self.file)? != self.identity
            || read_all(&self.file, READ_LIMIT)? != self.bytes
        {
            return Err("the source file changed while it was used".into());
        }
        Ok(())
    }
}

/// Preserve the read-budget reason through the shared boxed-error boundary.
#[derive(Debug, thiserror::Error)]
#[error("larger than the limit of {} bytes", READ_LIMIT)]
pub(super) struct ReadLimitExceeded;

fn read_all(mut file: &File, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(ReadLimitExceeded.into());
    }
    Ok(bytes)
}

/// Every file and directory below a content directory, all held open: no
/// listed file can be written, and nothing listed can be renamed or deleted.
/// What is on disk is held to the limits of an archive: its paths and depth by
/// `budget`, and the bytes of all files together by `READ_LIMIT`.
#[derive(Default)]
pub(super) struct Tree {
    pub(super) directories: Vec<String>,
    pub(super) files: Vec<GameFile>,
    held_files: Vec<File>,
    pub(super) held_directories: Vec<AnchoredDir>,
    budget: archive::Budget,
    bytes: u64,
}

impl Tree {
    pub(super) fn hold(content: &AnchoredDir) -> Result<Self> {
        let mut tree = Self::default();
        tree.add(content, "")?;
        tree.directories.sort();
        tree.files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(tree)
    }

    fn add(&mut self, dir: &AnchoredDir, prefix: &str) -> Result<()> {
        for entry in fs::read_dir(&dir.path)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or("an extracted name is not Unicode")?;
            let path = format!("{prefix}{name}");
            self.budget.charge(&path)?;
            if entry.file_type()?.is_dir() {
                let child = dir.open_child_dir(name)?;
                self.add(&child, &format!("{path}/"))?;
                self.directories.push(path);
                self.held_directories.push(child);
            } else {
                let file = dir
                    .nt_open_relative(
                        name,
                        FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                        FILE_SHARE_READ,
                        OPEN_FILE,
                    )
                    .map_err(ntstatus_to_io)?;
                let identity = regular_identity(&file)?;
                // The rest of the total, which each read stays within.
                let bytes = read_all(&file, READ_LIMIT - self.bytes)?;
                self.bytes += bytes.len() as u64;
                let file_record = Fingerprint {
                    identity,
                    sha256: sha256_hex(&bytes),
                };
                self.files.push(GameFile {
                    path,
                    file: file_record,
                });
                self.held_files.push(file);
            }
        }
        Ok(())
    }
}

/// The portable GMM package envelope is reserved for the verified reader.
/// Refuse it before the ordinary importer can normalize or filter its entries.
pub(super) fn check_plain_zip(bytes: &[u8]) -> Result<()> {
    archive::check(bytes)?;
    let zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    let has_manifest = zip.file_names().any(|name| name == "manifest.json");
    let has_root = zip
        .file_names()
        .any(|name| name == "game/" || name == "save/");
    if has_manifest && has_root {
        return Err("GMM package envelope requires archive-inspect and archive-reinstall".into());
    }
    Ok(())
}

/// What an archive will create: directories, then files, sorted. Its caller has
/// run `archive::check`, so the entries read here are few and short.
pub(super) fn plan(zip: &Path) -> Result<(Vec<String>, Vec<String>)> {
    let (mut directories, mut files) = (BTreeSet::new(), Vec::new());
    let mut budget = archive::Budget::default();
    for entry in zip_import::entry_names(zip, ZIP_OPTIONS)? {
        let parts: Vec<&str> = entry
            .path
            .components()
            .map(|part| part.as_os_str().to_str().ok_or("a name is not Unicode"))
            .collect::<std::result::Result<_, _>>()?;
        let parents = parts.len() - usize::from(!entry.is_dir);
        for end in 1..=parents {
            let directory = parts[..end].join("/");
            if !directories.contains(&directory) {
                budget.charge(&directory)?;
                directories.insert(directory);
            }
        }
        if !entry.is_dir {
            let file = parts.join("/");
            budget.charge(&file)?;
            files.push(file);
        }
    }
    files.sort();
    if files.is_empty() {
        return Err("the archive has no files to import".into());
    }
    Ok((directories.into_iter().collect(), files))
}

pub(super) fn refuse_nested(parent: &Held) -> Result<()> {
    for directory in std::iter::once(&parent.dir).chain(&parent.above) {
        let reserved = directory.path.file_name().is_some_and(|name| {
            let name = name.to_string_lossy().to_ascii_lowercase();
            name.starts_with("zip-install-") || name.starts_with("stage-zip-install-")
        });
        if reserved
            || !directory.is_proven_absent(INSTALL_RECEIPT)?
            || !directory.is_proven_absent("first-use-state-v1.json")?
        {
            return Err("choose a parent outside previous installations and stages".into());
        }
    }
    Ok(())
}
