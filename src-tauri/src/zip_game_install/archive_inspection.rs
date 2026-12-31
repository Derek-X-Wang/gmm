//! Inspect one portable GMM archive without consulting installation history.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::common::{split, ReadLimitExceeded, Source};
use super::reinstall_archive::{
    self, ExternalDestination, Mode, Payload, SaveNeed, VerifiedArchive,
};
use crate::command_error::{CommandError, CommandResult};
use crate::core::error::SurfaceFailureKind;

#[cfg(test)]
mod held_read_tests;

/// Verified portable payload and the requirements implied by its manifest.
/// Neither the digest nor the manifest establishes a completed local operation.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveInspection {
    source_path: PathBuf,
    archive_sha256: String,
    manifest_version: u32,
    mode: Mode,
    game_root: Option<String>,
    save_root: Option<String>,
    directories: Vec<String>,
    files: Vec<String>,
    save_origin: &'static str,
    save_origin_evidence: &'static str,
    save_relative_path: Option<String>,
    requires_separate_game_zip: bool,
    reinstall_requirements: &'static str,
}

/// Independently read the exact writer-format archive on a held native file.
/// A retained or exported ZIP is portable; no surrounding receipt is consulted.
pub fn inspect_archive(path: &Path) -> CommandResult<ArchiveInspection> {
    inspect_archive_held(path).map(|(inspection, _, _)| inspection)
}

pub(super) fn inspect_archive_held(
    path: &Path,
) -> CommandResult<(ArchiveInspection, Source, VerifiedArchive)> {
    use SurfaceFailureKind::*;

    let (_, name) = split(path).map_err(|error| CommandError {
        kind: ZipSourceUnavailable,
        message: error.to_string(),
    })?;
    // Reject oversized NTFS components before the relative native open
    // converts their length to a u16. Known incomplete names are never backups.
    if name.encode_utf16().take(256).count() > 255 {
        return Err(CommandError {
            kind: ZipSourceUnavailable,
            message: "unsupported archive filename".into(),
        });
    }
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".zip") || lower.starts_with("gmm-archive-incomplete-") {
        return Err(CommandError {
            kind: ZipArchiveRejected,
            message: "expected a GMM archive ZIP, outside incomplete or receipt names".into(),
        });
    }
    let mut source = Source::open(path).map_err(|error| CommandError {
        kind: if error.is::<ReadLimitExceeded>() {
            ZipArchiveTooLarge
        } else {
            ZipSourceUnavailable
        },
        message: error.to_string(),
    })?;
    let rejected = |message: String| CommandError {
        kind: ZipArchiveRejected,
        message,
    };
    let verified = reinstall_archive::read(&source.bytes).map_err(|e| rejected(e.to_string()))?;
    let needs = verified
        .destination_needs(None, ExternalDestination::Unchosen)
        .map_err(|e| rejected(e.to_string()))?;
    let (origin, relative, requirements) = match needs.save {
        SaveNeed::NoSave => (
            "noneDeclared",
            None,
            "Choose a new installation folder. The archive declares no selected save; check whether other saves need preservation.",
        ),
        SaveNeed::IncludedInGame(relative) => (
            "inGame",
            Some(relative),
            "Choose a new installation folder for the game and its included save. Check game and save compatibility separately.",
        ),
        SaveNeed::ChooseExternalDestination => (
            "external",
            None,
            "Choose a new installation folder and a separate safe save destination. Separate save restoration from a full archive is unsupported by the current reinstall experiment.",
        ),
        SaveNeed::ChooseSaveDestination => (
            "unknown",
            None,
            "Select a separate original game ZIP, a new installation folder and an explicit save destination or skip the save. Check layout, collisions and compatibility separately.",
        ),
        // History and destination evidence are deliberately unavailable here.
        SaveNeed::InsideGameFromHistory(_) | SaveNeed::ExternalNewOnly => {
            return Err(rejected("unexpected destination evidence".into()));
        }
    };
    let mut directories = Vec::new();
    let mut files = Vec::new();
    for (name, payload) in verified.payload() {
        match payload {
            Payload::Directory => directories.push(name.clone()),
            Payload::File(_) => files.push(name.clone()),
        }
    }
    // Repeat the read while the same native source and ancestor handles are
    // held. A later invocation must inspect the supplied file afresh.
    source.check_unchanged().map_err(|error| CommandError {
        kind: ZipSourceChanged,
        message: error.to_string(),
    })?;
    let inspection = ArchiveInspection {
        source_path: path.to_owned(),
        archive_sha256: verified.digest.clone(),
        manifest_version: verified.manifest.version,
        mode: verified.manifest.mode,
        game_root: verified.manifest.game_root.clone(),
        save_root: verified.manifest.save_root.clone(),
        directories,
        files,
        save_origin: origin,
        save_origin_evidence: if needs.new_game {
            "manifestDeclaration"
        } else {
            "unknown"
        },
        save_relative_path: relative,
        requires_separate_game_zip: !needs.new_game,
        reinstall_requirements: requirements,
    };
    Ok((inspection, source, verified))
}
