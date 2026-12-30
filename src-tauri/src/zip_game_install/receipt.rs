//! Shared private install publication and receipt-bound EXE selection.
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gmm_lib::command_error::CommandError;
use gmm_lib::core::{error::SurfaceFailureKind, zip_import};
use serde::{Deserialize, Serialize};
use ulid::Ulid;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_SHARE_READ, SYNCHRONIZE};

use super::common::*;
use super::reinstall_archive::{
    DestinationNeeds, ExternalDestination, Mode, Payload, SaveNeed, VerifiedArchive,
};
use super::{archive, private, windows_files, Result, ARCHIVE, CONTENT};
use windows_files::{
    normalized_handle_path, ntstatus_to_io, read_open_regular, sha256_hex, AnchoredDir,
    FileIdentity, Fingerprint, RenameError, FILE_READ_DATA,
};

// Keep failure classification at the read that establishes it. The shared
// example and GUI still receive the original diagnostic text.
pub(super) fn receipt_failure(
    kind: SurfaceFailureKind,
    error: impl std::fmt::Display,
) -> Box<dyn std::error::Error> {
    CommandError {
        kind,
        message: error.to_string(),
    }
    .into()
}

pub(super) fn receipt_io(
    error: io::Error,
    missing: SurfaceFailureKind,
) -> Box<dyn std::error::Error> {
    let kind = if error.kind() == io::ErrorKind::NotFound {
        missing
    } else {
        SurfaceFailureKind::ZipReceiptUnreadable
    };
    receipt_failure(kind, error)
}

pub(super) const SELECTION: &str = "zip-selection-v1.json";
pub(super) const SAVE_ARCHIVE: &str = "save-archive.zip";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Candidate {
    pub(super) path: String,
    pub(super) file: Fingerprint,
    // Identities of the exact directory components below content, in order.
    pub(super) parents: Vec<FileIdentity>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Installation {
    pub(super) source_path: String,
    pub(super) source: FileIdentity,
    pub(super) archive_sha256: String,
    pub(super) parent_path: String,
    pub(super) parent: FileIdentity,
    pub(super) root_path: String,
    pub(super) root: FileIdentity,
    pub(super) content: FileIdentity,
    pub(super) candidates: Vec<Candidate>,
    pub(super) preselected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) gmm_archive_v1: Option<ArchiveSave>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) save_import: Option<SaveImport>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ArchiveSave {
    NoSave,
    IncludedInGame(String),
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SaveImport {
    Skipped,
    Imported {
        source_path: String,
        source: FileIdentity,
        archive_sha256: String,
        destination: String,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Selection {
    installation: Fingerprint,
    program: String,
}

/// A selection read while its explicit record (if any) remains pinned.
/// An absent record is only evidence for the receipt's preselection or unset
/// choice, and must be checked again at a later ownership boundary.
pub(super) struct HeldSelection {
    pub(super) program: Option<String>,
    #[allow(dead_code)] // The example's legacy selection reader uses only the path.
    pub(super) fingerprint: Option<Fingerprint>,
    pub(super) _file: Option<File>,
}

pub(super) fn is_exe(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
}

pub(super) fn components(path: &str) -> Result<Vec<&str>> {
    archive::Budget::default().charge(path)?;
    let parts: Vec<_> = path.split('/').collect();
    parts
        .iter()
        .try_for_each(|part| archive::check_component(part))?;
    if !is_exe(path) {
        return Err("expected an exact EXE candidate".into());
    }
    Ok(parts)
}

pub(super) fn candidates(content: &AnchoredDir, tree: &Tree) -> Result<Vec<Candidate>> {
    tree.files
        .iter()
        .filter(|file| is_exe(&file.path))
        .map(|file| {
            let parts = components(&file.path)?;
            let mut path = content.path.clone();
            let mut parents = Vec::new();
            for part in &parts[..parts.len() - 1] {
                path.push(part);
                let dir = tree
                    .held_directories
                    .iter()
                    .find(|dir| dir.path == path)
                    .ok_or("candidate directory was not verified")?;
                parents.push(dir.identity);
            }
            Ok(Candidate {
                path: file.path.clone(),
                file: file.file.clone(),
                parents,
            })
        })
        .collect()
}

/// The portable payload may contain saves. Use the existing explicit private
/// file policy, then hold and recheck the exact created file until staging is
/// verified. A new name or changed content cannot stand in for that write.
pub(super) fn write_archive_file(
    dir: &AnchoredDir,
    name: &str,
    bytes: &[u8],
) -> Result<(File, Fingerprint)> {
    let written = private::write_file(dir, name, bytes)?;
    let pin = private::open_file(dir, name)?;
    let (actual, readback) = read_open_regular(&pin)?;
    if actual != written || readback != bytes {
        return Err("staged archive file differs from its verified write".into());
    }
    Ok((pin, actual))
}

/// Stage an ordinary ZIP only after the caller has confirmed its input and destination.
pub(super) fn stage_plain(
    source: &Source,
    parent: &Held,
    stage_name: &str,
    planned: &(Vec<String>, Vec<String>),
) -> Result<StagedInstall> {
    let stage = private::create(&parent.dir, stage_name)?;
    let content = private::create(&stage, CONTENT)?;
    let (pin, _) = write_archive_file(&stage, ARCHIVE, &source.bytes)?;
    // Reserve a private archive output directory during the ordinary install.
    private::create(&stage, "archives")?;
    let copy = stage.path.join(ARCHIVE);
    if plan(&copy)? != *planned {
        return Err("the copied ZIP has a different plan".into());
    }
    zip_import::extract(&copy, &content.path, ZIP_OPTIONS)?;
    let tree = Tree::hold(&content)?;
    if tree.directories != planned.0 || !tree.files.iter().map(|f| &f.path).eq(&planned.1) {
        return Err("the extracted files are not the planned ones".into());
    }
    Ok(StagedInstall {
        stage,
        content,
        pin,
        tree,
        save: None,
    })
}

/// Preserve the existing full-archive scope: a full game with no declared
/// save or its own included save. External and paired routes require their
/// own explicit decisions and are outside this entry.
pub(super) fn full_archive_save(needs: DestinationNeeds) -> Result<ArchiveSave> {
    if !needs.new_game {
        return Err("save-only archive is unsupported; nothing restored".into());
    }
    let save = match needs.save {
        SaveNeed::NoSave => ArchiveSave::NoSave,
        SaveNeed::IncludedInGame(path) => ArchiveSave::IncludedInGame(path),
        _ => return Err("separate save restoration is unsupported; nothing restored".into()),
    };
    Ok(save)
}

/// Stage a verified full archive at the caller's exact, create-only stage.
/// The portable backup is retained as the installation's existing archive copy.
pub(super) fn stage_full_archive(
    source: &Source,
    parent: &Held,
    stage_name: &str,
    verified: &VerifiedArchive,
) -> Result<StagedInstall> {
    full_archive_save(verified.destination_needs(None, ExternalDestination::Unchosen)?)?;
    if verified.digest != sha256_hex(&source.bytes) {
        return Err("verified full archive differs from the held source".into());
    }
    let stage = private::create(&parent.dir, stage_name)?;
    let content = private::create(&stage, CONTENT)?;
    let (pin, _) = write_archive_file(&stage, ARCHIVE, &source.bytes)?;
    let tree = stage_archive_game(&content, verified)?;
    Ok(StagedInstall {
        stage,
        content,
        pin,
        tree,
        save: None,
    })
}

/// The reader already verified every entry, including explicit parents.
/// Strip exactly the game root and create every entry once, using those bytes.
fn stage_archive_game(content: &AnchoredDir, verified: &VerifiedArchive) -> Result<Tree> {
    stage_payload(content, archive_game_entries(verified)?)
}

pub(super) fn archive_game_entries(
    verified: &VerifiedArchive,
) -> Result<BTreeMap<String, &Payload>> {
    verified
        .payload()
        .iter()
        .filter(|(path, payload)| !(path.as_str() == "game" && **payload == Payload::Directory))
        .map(|(path, payload)| {
            Ok((
                path.strip_prefix("game/")
                    .ok_or("unexpected non-game payload")?
                    .to_owned(),
                payload,
            ))
        })
        .collect()
}

pub(super) fn stage_payload(
    content: &AnchoredDir,
    entries: BTreeMap<String, &Payload>,
) -> Result<Tree> {
    let mut directories = BTreeMap::new();
    let mut files = Vec::new();
    let mut pins = Vec::new();
    for (relative, payload) in entries {
        let (parent, name) = relative.rsplit_once('/').unwrap_or(("", &relative));
        let parent = if parent.is_empty() {
            content
        } else {
            directories
                .get(parent)
                .ok_or("verified parent directory is missing")?
        };
        match payload {
            Payload::Directory => {
                let dir = private::create(parent, name)?;
                directories.insert(relative, dir);
            }
            Payload::File(bytes) => {
                let (pin, file) = write_archive_file(parent, name, bytes)?;
                pins.push(pin);
                files.push(GameFile {
                    path: relative,
                    file,
                });
            }
        }
    }
    let tree = Tree::hold(content)?;
    if !tree.directories.iter().eq(directories.keys()) || tree.files != files {
        return Err("staged game differs from verified archive inventory or bytes".into());
    }
    Ok(tree)
}

/// The shared original-game and optional save staging path. The literal
/// combined inventory is checked before any new directory is created.
pub(super) fn stage_original_and_save(
    game: &Source,
    parent: &Held,
    stage_name: &str,
    payload: &BTreeMap<String, Payload>,
    save: Option<(Source, VerifiedArchive, String)>,
) -> Result<StagedInstall> {
    if let Some((source, verified, destination)) = &save {
        if verified.manifest.mode != Mode::SaveOnly || verified.digest != sha256_hex(&source.bytes)
        {
            return Err("expected the exact held save-only archive".into());
        }
        archive::Budget::default().charge(destination)?;
        destination
            .split('/')
            .try_for_each(archive::check_component)?;
    }
    let entries = super::reinstall_layout::combined_payload(
        payload,
        save.as_ref()
            .map(|(_, verified, destination)| (destination.as_str(), verified)),
    )?;
    let stage = private::create(&parent.dir, stage_name)?;
    let content = private::create(&stage, CONTENT)?;
    let (pin, _) = write_archive_file(&stage, ARCHIVE, &game.bytes)?;
    let tree = stage_payload(&content, entries)?;
    let save = match save {
        Some((source, _, destination)) => {
            let (pin, _) = write_archive_file(&stage, SAVE_ARCHIVE, &source.bytes)?;
            StagedSave::Imported {
                source: Box::new(source),
                pin,
                destination,
            }
        }
        None => StagedSave::Skipped,
    };
    Ok(StagedInstall {
        stage,
        content,
        pin,
        tree,
        save: Some(save),
    })
}

pub(super) struct StagedInstall {
    pub(super) stage: AnchoredDir,
    pub(super) content: AnchoredDir,
    pub(super) pin: File,
    pub(super) tree: Tree,
    pub(super) save: Option<StagedSave>,
}

pub(super) enum StagedSave {
    Skipped,
    Imported {
        source: Box<Source>,
        pin: File,
        destination: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PublishPhase {
    BeforeRename,
    BeforeReopen,
}

pub(super) fn publish(
    mut source: Source,
    parent: Held,
    stage_name: &str,
    final_name: &str,
    staged: StagedInstall,
    gmm_archive_v1: Option<ArchiveSave>,
    mut checkpoint: impl FnMut(PublishPhase) -> Result<()>,
) -> Result<Installed> {
    let StagedInstall {
        stage,
        content,
        pin,
        tree,
        save,
    } = staged;
    let (save_import, mut save_source, save_pin) = match save {
        None => (None, None, None),
        Some(StagedSave::Skipped) => (Some(SaveImport::Skipped), None, None),
        Some(StagedSave::Imported {
            source,
            pin,
            destination,
        }) => (
            Some(SaveImport::Imported {
                source_path: source.path.clone(),
                source: source.identity,
                archive_sha256: sha256_hex(&source.bytes),
                destination,
            }),
            Some(source),
            Some(pin),
        ),
    };
    let mut candidates = candidates(&content, &tree)?;
    if let Some(SaveImport::Imported { destination, .. }) = &save_import {
        let prefix = format!("{destination}/");
        candidates.retain(|candidate| !candidate.path.starts_with(&prefix));
    }
    let preselected = match candidates.as_slice() {
        [sole] => Some(sole.path.clone()),
        _ => None,
    };
    let root_path = parent.dir.path.join(final_name);
    let installation = Installation {
        source_path: source.path.clone(),
        source: source.identity,
        archive_sha256: sha256_hex(&source.bytes),
        parent_path: parent.dir.canonical.clone(),
        parent: parent.dir.identity,
        root_path: root_path.to_str().ok_or("non-Unicode install path")?.into(),
        root: stage.identity,
        content: content.identity,
        candidates,
        preselected,
        gmm_archive_v1,
        save_import,
    };
    source.check_unchanged()?;
    if let Some(save_source) = &mut save_source {
        save_source.check_unchanged()?;
    }
    let bytes = serde_json::to_vec(&installation)?;
    let receipt = private::write_file(&stage, INSTALL_RECEIPT, &bytes)?;
    let directories = tree.directories.clone();
    let files = tree.files.clone();
    drop((tree, pin, save_pin, content, stage));

    checkpoint(PublishPhase::BeforeRename)?;

    // A failed attempt leaves its private stage for inspection. Never replace
    // an existing child, even if its name happens to match this fresh token.
    for attempt in 1.. {
        match parent
            .dir
            .rename_no_overwrite(stage_name, installation.root, true, final_name)
        {
            Ok(()) => break,
            Err(RenameError::Collision { .. }) => {
                return Err("installation child already exists".into())
            }
            Err(RenameError::Other { dos_error, .. })
                if attempt < 20
                    && [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION].contains(&dos_error) =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(RenameError::Other { io, .. } | RenameError::SourceRefused(io)) => {
                return Err(io.into())
            }
        }
    }
    let path = PathBuf::from(
        installation
            .root_path
            .strip_prefix(r"\\?\")
            .ok_or("expected local path")?,
    );
    checkpoint(PublishPhase::BeforeReopen)?;
    let opened = Installed::open(&path)?;
    if opened.record != installation || opened.receipt != receipt {
        return Err("the published installation changed".into());
    }
    let archive_copy = private::open_file(&opened.root.dir, ARCHIVE)?;
    let (_, archive_bytes) = read_open_regular(&archive_copy)?;
    if archive_bytes != source.bytes {
        return Err("published archive copy differs from verified source".into());
    }
    if let Some(save_source) = &save_source {
        let save_copy = private::open_file(&opened.root.dir, SAVE_ARCHIVE)?;
        let (_, save_bytes) = read_open_regular(&save_copy)?;
        if save_bytes != save_source.bytes {
            return Err("published save archive differs from verified source".into());
        }
    }
    let content = private::open_directory(&opened.root.dir, CONTENT)?;
    let tree = Tree::hold(&content)?;
    if content.identity != installation.content
        || tree.directories != directories
        || tree.files != files
    {
        return Err("published game differs from verified archive inventory or bytes".into());
    }
    Ok(opened)
}

pub(super) fn installation_name(name: &str) -> Result<()> {
    let token = name
        .strip_prefix("zip-install-")
        .ok_or("expected a published installation child")?;
    if !Ulid::from_string(token).is_ok_and(|parsed| parsed.to_string() == token) {
        return Err("expected a published installation child".into());
    }
    Ok(())
}

pub(super) struct Installed {
    pub(super) root: Held,
    pub(super) record: Installation,
    pub(super) receipt: Fingerprint,
    #[allow(dead_code)] // Held throughout receipt use; the example also reads the handle.
    pub(super) receipt_handle: File,
}

impl Installed {
    pub(super) fn open(path: &Path) -> Result<Self> {
        use SurfaceFailureKind::*;
        let (parent_path, name) =
            split(path).map_err(|error| receipt_failure(ZipInstallationPathRejected, error))?;
        installation_name(name)
            .map_err(|error| receipt_failure(ZipInstallationPathRejected, error))?;
        let root = Held::open(path).map_err(|error| {
            let kind = if error
                .downcast_ref::<io::Error>()
                .is_some_and(|io| io.kind() == io::ErrorKind::NotFound)
            {
                ZipInstallationMissing
            } else {
                ZipInstallationUnavailable
            };
            receipt_failure(kind, error)
        })?;
        private::verify(&root.dir)
            .map_err(|error| receipt_failure(ZipInstallationUnavailable, error))?;
        let receipt_handle = private::open_file(&root.dir, INSTALL_RECEIPT)
            .map_err(|error| receipt_io(error, ZipReceiptMissing))?;
        if Path::new(
            &normalized_handle_path(&receipt_handle)
                .map_err(|error| receipt_failure(ZipReceiptUnreadable, error))?,
        ) != root.dir.path.join(INSTALL_RECEIPT)
        {
            return Err(receipt_failure(
                ZipReceiptStale,
                "installation receipt spelling changed",
            ));
        }
        let (receipt, bytes) = read_open_regular(&receipt_handle)
            .map_err(|error| receipt_failure(ZipReceiptUnreadable, error))?;
        let record: Installation = serde_json::from_slice(&bytes)
            .map_err(|error| receipt_failure(ZipReceiptMalformed, error))?;
        let parent = root.above.first().ok_or("missing installation parent")?;
        if record.root_path != root.dir.canonical
            || record.root != root.dir.identity
            || record.parent_path != parent.canonical
            || record.parent != parent.identity
            || parent_path
                != Path::new(
                    record.parent_path.strip_prefix(r"\\?\").ok_or_else(|| {
                        receipt_failure(ZipReceiptMalformed, "expected local parent")
                    })?,
                )
        {
            return Err(receipt_failure(
                ZipReceiptStale,
                "installation ownership changed",
            ));
        }
        Ok(Self {
            root,
            record,
            receipt,
            receipt_handle,
        })
    }

    pub(super) fn selection(&self) -> Result<Option<String>> {
        Ok(self.hold_selection()?.program)
    }

    pub(super) fn hold_selection(&self) -> Result<HeldSelection> {
        use SurfaceFailureKind::*;
        let expected = match self.record.candidates.as_slice() {
            [sole] => Some(sole.path.as_str()),
            _ => None,
        };
        if self.record.preselected.as_deref() != expected {
            return Err(receipt_failure(
                ZipReceiptMalformed,
                "invalid installation selection",
            ));
        }
        if self
            .root
            .dir
            .is_proven_absent(SELECTION)
            .map_err(|error| receipt_failure(ZipReceiptUnreadable, error))?
        {
            return Ok(HeldSelection {
                program: self.record.preselected.clone(),
                fingerprint: None,
                _file: None,
            });
        }
        let file = private::open_file(&self.root.dir, SELECTION)
            .map_err(|error| receipt_failure(ZipReceiptUnreadable, error))?;
        if Path::new(
            &normalized_handle_path(&file)
                .map_err(|error| receipt_failure(ZipReceiptUnreadable, error))?,
        ) != self.root.dir.path.join(SELECTION)
        {
            return Err(receipt_failure(
                ZipReceiptStale,
                "selection record spelling changed",
            ));
        }
        let (fingerprint, bytes) = read_open_regular(&file)
            .map_err(|error| receipt_failure(ZipReceiptUnreadable, error))?;
        let selection: Selection = serde_json::from_slice(&bytes)
            .map_err(|error| receipt_failure(ZipReceiptMalformed, error))?;
        if self.record.candidates.len() < 2 || selection.installation != self.receipt {
            return Err(receipt_failure(
                ZipReceiptStale,
                "selection does not belong to this installation",
            ));
        }
        Ok(HeldSelection {
            program: Some(selection.program),
            fingerprint: Some(fingerprint),
            _file: Some(file),
        })
    }

    pub(super) fn pin(&self, program: &str) -> Result<Pinned> {
        use SurfaceFailureKind::*;
        let candidate = self
            .record
            .candidates
            .iter()
            .find(|candidate| candidate.path == program)
            .ok_or_else(|| {
                receipt_failure(ZipReceiptStale, "not an exact installed EXE candidate")
            })?;
        let parts =
            components(program).map_err(|error| receipt_failure(ZipReceiptMalformed, error))?;
        if parts.len() != candidate.parents.len() + 1 {
            return Err(receipt_failure(
                ZipReceiptMalformed,
                "invalid candidate directory record",
            ));
        }
        let content = private::open_directory(&self.root.dir, CONTENT)
            .map_err(|error| receipt_io(error, ZipReceiptStale))?;
        if content.identity != self.record.content {
            return Err(receipt_failure(
                ZipReceiptStale,
                "installed directory ownership changed",
            ));
        }
        let mut dirs = vec![content];
        for (name, identity) in parts.iter().zip(&candidate.parents) {
            let dir = dirs
                .last()
                .ok_or("missing content directory")?
                .open_child_dir(name)
                .map_err(|error| receipt_io(error, ZipReceiptStale))?;
            if dir.identity != *identity {
                return Err(receipt_failure(
                    ZipReceiptStale,
                    "selected directory ownership changed",
                ));
            }
            dirs.push(dir);
        }
        let dir = dirs.last().ok_or("missing selected directory")?;
        let name = parts.last().ok_or("missing selected file")?;
        let file = dir
            .nt_open_relative(
                name,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ,
                OPEN_FILE,
            )
            .map_err(|status| receipt_io(ntstatus_to_io(status), ZipReceiptStale))?;
        if Path::new(
            &normalized_handle_path(&file)
                .map_err(|error| receipt_failure(ZipReceiptUnreadable, error))?,
        ) != dir.path.join(name)
        {
            return Err(receipt_failure(
                ZipReceiptStale,
                "selected EXE spelling changed",
            ));
        }
        let (actual, _) = read_open_regular(&file)
            .map_err(|error| receipt_failure(ZipReceiptUnreadable, error))?;
        if actual != candidate.file {
            return Err(receipt_failure(
                ZipReceiptStale,
                "selected EXE identity or bytes changed",
            ));
        }
        Ok(Pinned {
            _dirs: dirs,
            _file: file,
            candidate: candidate.clone(),
        })
    }

    pub(super) fn select(&self, program: &str) -> Result<()> {
        let _pin = self.pin(program)?;
        if let Some(selected) = self.selection()? {
            if selected == program {
                return Ok(());
            }
            return Err("this experimental installation already has a selection".into());
        }
        let selection = Selection {
            installation: self.receipt.clone(),
            program: program.into(),
        };
        private::write_file(&self.root.dir, SELECTION, &serde_json::to_vec(&selection)?)?;
        if self.selection()?.as_deref() != Some(program) {
            return Err("selection readback changed".into());
        }
        Ok(())
    }
}

/// The exact candidate file and its ancestor directories are held. Unrelated
/// installed files, original ZIP, backups and saves are not read.
pub(super) struct Pinned {
    pub(super) _dirs: Vec<AnchoredDir>,
    pub(super) _file: File,
    pub(super) candidate: Candidate,
}
