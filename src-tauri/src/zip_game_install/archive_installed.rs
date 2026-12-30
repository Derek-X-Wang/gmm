//! Read the current folder produced by the confirmed full-archive route.
//! No selection or session witness leaves this inspection.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::common::{refuse_nested, split, Held, Tree, INSTALL_RECEIPT};
use super::receipt::{
    archive_game_entries, candidates, full_archive_save, receipt_failure, ArchiveSave, Installed,
};
use super::reinstall_archive::{self, ExternalDestination, Payload};
use super::reinstall_preview::{
    full_reinstall_confirmation, reinstall_names, FULL_REINSTALL_SCOPE,
};
use super::windows_files::{normalized_handle_path, read_open_regular, AnchoredDir};
use super::{private, reopen_error, sha256_hex, Result, ARCHIVE, CONTENT};
use crate::command_error::CommandResult;
use crate::core::error::SurfaceFailureKind::*;

/// A current consistency observation; deliberately distinct from the ordinary
/// InstallationView that is accepted by selection and Play.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveInstalledView {
    installation: PathBuf,
    install_id: String,
    recorded_source_path: String,
    archive_copy_path: PathBuf,
    archive_sha256: String,
    manifest_version: u32,
    scope: &'static str,
    content_directories: Vec<String>,
    content_files: Vec<String>,
    save_assessment: &'static str,
    save_destination_relative: Option<String>,
    candidates: Vec<String>,
    excluded_save_candidates: Vec<String>,
}

/// Only the exact confirmed full-reinstall folder is supported. The original
/// backup path is recorded evidence and is never opened by this reader.
pub fn inspect_archive_installed(installation: &Path) -> CommandResult<ArchiveInstalledView> {
    read(installation).map_err(reopen_error)
}

fn stale(message: &str) -> Box<dyn std::error::Error> {
    receipt_failure(ZipReceiptStale, message)
}

fn check_root(root: &AnchoredDir) -> Result<()> {
    let names = fs::read_dir(&root.path)?
        .take(4)
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<BTreeSet<_>>>()?;
    let expected: BTreeSet<OsString> = [ARCHIVE, CONTENT, INSTALL_RECEIPT]
        .into_iter()
        .map(Into::into)
        .collect();
    if names != expected {
        return Err(stale(
            "the reinstated folder has missing or unexpected entries",
        ));
    }
    Ok(())
}

fn read_exact_file(parent: &AnchoredDir, name: &str) -> Result<(File, Vec<u8>)> {
    let file = private::open_file(parent, name)?;
    if Path::new(&normalized_handle_path(&file)?) != parent.path.join(name) {
        return Err(stale("the archive or attempt path spelling changed"));
    }
    let (_, bytes) = read_open_regular(&file)?;
    Ok((file, bytes))
}

fn read(installation: &Path) -> Result<ArchiveInstalledView> {
    let installed = Installed::open(installation)?;
    let record = &installed.record;
    let save = record
        .gmm_archive_v1
        .as_ref()
        .filter(|_| record.save_import.is_none())
        .ok_or_else(|| {
            receipt_failure(
                ZipInstallationUnsupported,
                "expected a full GMM archive reinstall receipt",
            )
        })?;
    // The v1 writer's exact serialization, including absence of unused fields.
    // The current receipt is pinned, but no historical receipt fingerprint was persisted.
    if sha256_hex(&serde_json::to_vec(record)?) != installed.receipt.sha256 {
        return Err(receipt_failure(
            ZipReceiptMalformed,
            "receipt differs from the exact installation writer schema",
        ));
    }
    let (parent_path, name) = split(installation)?;
    let (stage, attempt) = reinstall_names(name)?;
    let parent = Held::open(parent_path)?;
    refuse_nested(&parent)?;
    if parent.dir.identity != record.parent || !parent.dir.is_proven_absent(&stage)? {
        return Err(stale("the reviewed parent changed or a stage remains"));
    }
    check_root(&installed.root.dir)?;
    let (_archive_pin, bytes) = read_exact_file(&installed.root.dir, ARCHIVE)?;
    let verified =
        reinstall_archive::read(&bytes).map_err(|error| receipt_failure(ZipReceiptStale, error))?;
    if verified.digest != record.archive_sha256 {
        return Err(stale("the installed archive differs from the receipt"));
    }
    let expected_save =
        full_archive_save(verified.destination_needs(None, ExternalDestination::Unchosen)?)
            .map_err(|error| receipt_failure(ZipInstallationUnsupported, error))?;
    if &expected_save != save {
        return Err(stale(
            "the archive save declaration differs from the receipt",
        ));
    }
    let entries = archive_game_entries(&verified)?;
    let mut directories = Vec::new();
    let mut files = Vec::new();
    let mut digests = Vec::new();
    for (path, payload) in entries {
        match payload {
            Payload::Directory => directories.push(path),
            Payload::File(bytes) => {
                files.push(path);
                digests.push(sha256_hex(bytes));
            }
        }
    }
    if files.is_empty() {
        return Err(stale("the verified game layout contains no files"));
    }
    // Match the retained denial-only claim to the original review inputs.
    // This checks consistency, not completed publication or current ownership.
    let (_attempt_pin, claim) = read_exact_file(&parent.dir, &attempt)?;
    let confirmation = full_reinstall_confirmation(
        (&record.source_path, record.source, &verified.digest),
        (parent_path, parent.dir.identity),
        installation,
        (&stage, &attempt),
        save,
        &directories,
        &files,
    )?;
    if claim != format!("{FULL_REINSTALL_SCOPE}\n{confirmation}\n").as_bytes() {
        return Err(stale(
            "the retained reinstall attempt differs from the reviewed route",
        ));
    }
    let content = private::open_directory(&installed.root.dir, CONTENT)?;
    if content.identity != record.content {
        return Err(stale("installed content directory identity changed"));
    }
    let tree = Tree::hold(&content)?;
    if tree.directories != directories
        || !tree
            .files
            .iter()
            .map(|file| (&file.path, &file.file.sha256))
            .eq(files.iter().zip(&digests))
    {
        return Err(stale(
            "the installed literal payload differs from the verified archive",
        ));
    }
    // The existing receipt convention recorded all literal EXEs, including
    // save-root EXEs. Verify that record, then independently filter candidates.
    // Never call hold_selection or return the receipt's preselected fallback.
    let recorded = candidates(&content, &tree)?;
    let expected_preselection = match recorded.as_slice() {
        [sole] => Some(sole.path.as_str()),
        _ => None,
    };
    if recorded != record.candidates || record.preselected.as_deref() != expected_preselection {
        return Err(stale(
            "the receipt candidate inventory or native identities differ",
        ));
    }
    let (save_assessment, save_relative) = match save {
        ArchiveSave::NoSave => ("noneDeclared", None),
        ArchiveSave::IncludedInGame(relative) => ("includedInGame", Some(relative.clone())),
    };
    let save_prefix = save_relative
        .as_ref()
        .map(|relative| format!("{}/", relative.to_ascii_lowercase()));
    let (excluded, eligible): (Vec<_>, Vec<_>) = recorded
        .into_iter()
        .map(|candidate| candidate.path)
        .partition(|path| {
            save_prefix
                .as_ref()
                .is_some_and(|prefix| path.to_ascii_lowercase().starts_with(prefix))
        });
    // Held listed objects cannot be written or renamed; re-enumerate to catch
    // late added paths. This remains a bounded observation, not a live lease.
    let current = Tree::hold(&content)?;
    if current.directories != tree.directories
        || current.files != tree.files
        || !parent.dir.is_proven_absent(&stage)?
    {
        return Err(stale("the checked installation changed during inspection"));
    }
    check_root(&installed.root.dir)?;
    Ok(ArchiveInstalledView {
        installation: installation.to_owned(),
        install_id: name
            .strip_prefix("zip-install-")
            .ok_or("invalid installation name")?
            .to_owned(),
        recorded_source_path: record.source_path.clone(),
        archive_copy_path: installation.join(ARCHIVE),
        archive_sha256: verified.digest,
        manifest_version: verified.manifest.version,
        scope: FULL_REINSTALL_SCOPE,
        content_directories: directories,
        content_files: files,
        save_assessment,
        save_destination_relative: save_relative,
        candidates: eligible,
        excluded_save_candidates: excluded,
    })
}
