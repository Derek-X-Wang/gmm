//! Review and confirm explicitly selected supported full and paired restores.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::archive_inspection::{inspect_archive_held, ArchiveInspection};
use super::common::{refuse_nested, split, Held, ReadLimitExceeded, Source, INSTALL_RECEIPT};
use super::receipt::{
    full_archive_save, installation_name, publish, stage_full_archive, stage_original_and_save,
    write_archive_file, ArchiveSave, PublishPhase, SAVE_ARCHIVE,
};
use super::reinstall_archive::{ExternalDestination, Mode, Payload, VerifiedArchive};
use super::reinstall_layout::{combined_payload, game_payload};
use super::{archive, open_parent, sha256_hex, Result, ARCHIVE};
use crate::command_error::{CommandError, CommandResult};
use crate::core::error::SurfaceFailureKind::*;

/// The caller explicitly chooses a relative path or skips an optional save.
/// An external save may require separate handling, which this route cannot prove.
#[derive(Clone, Copy)]
pub enum SaveChoice<'a> {
    Unchosen,
    Relative(&'a str),
    Skip,
    External,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReinstallPreview {
    archive: ArchiveInspection,
    original_game_source: Option<PathBuf>,
    original_game_sha256: Option<String>,
    destination: PathBuf,
    destination_assessment: &'static str,
    content_directories: Vec<String>,
    content_files: Vec<String>,
    layout_assessment: &'static str,
    save_assessment: &'static str,
    save_destination_relative: Option<String>,
    requirements: &'static str,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    confirmation: Option<ReinstallReview>,
}

pub(super) const FULL_REINSTALL_SCOPE: &str = "fullGmmArchiveReinstallV1";

pub(super) const PAIRED_REINSTALL_SCOPE: &str = "pairedGmmSaveOnlyReinstallV1";

/// The native identities, route and literal layout are rebuilt at confirmation time.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReinstallReview {
    scope: &'static str,
    requires_confirmation: bool,
    confirmation_sha256: String,
    stage_path: PathBuf,
    attempt_path: PathBuf,
}

struct PreparedReinstall {
    preview: ReinstallPreview,
    source: Source,
    verified: VerifiedArchive,
    parent: Held,
    final_name: String,
    stage_name: String,
    attempt_name: String,
    route: Option<ReinstallRoute>,
}

enum ReinstallRoute {
    Full(ArchiveSave),
    Paired(Box<PairedReinstall>),
}

struct PairedReinstall {
    game: Source,
    payload: BTreeMap<String, Payload>,
    relative: String,
}

/// Result only after publication and full receipt, archive and tree readback.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReinstalledArchive {
    installation: PathBuf,
    receipt_path: PathBuf,
    archive_sha256: String,
    scope: &'static str,
    content_directories: Vec<String>,
    content_files: Vec<String>,
    save_assessment: &'static str,
    save_destination_relative: Option<String>,
    attempt_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_game_source: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_game_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retained_game_archive_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retained_save_archive_path: Option<PathBuf>,
}

fn rejected(message: &str) -> CommandError {
    CommandError {
        kind: ZipArchiveRejected,
        message: message.into(),
    }
}

fn check_digest(expected: Option<&str>, actual: &str) -> CommandResult<()> {
    if expected.is_some_and(|digest| !digest.eq_ignore_ascii_case(actual)) {
        return Err(CommandError {
            kind: ZipSourceChanged,
            message: "The selected source differs from the supplied digest.".into(),
        });
    }
    Ok(())
}

fn recheck(source: &mut Source) -> CommandResult<()> {
    source.check_unchanged().map_err(|_| CommandError {
        kind: ZipSourceChanged,
        message: "The selected source could not be rechecked.".into(),
    })
}

fn open_original(path: &Path) -> CommandResult<Source> {
    let unavailable = || CommandError {
        kind: ZipSourceUnavailable,
        message: "Supply the exact full local NTFS path of a separate original game ZIP.".into(),
    };
    let (_, name) = split(path).map_err(|_| unavailable())?;
    if name.encode_utf16().take(256).count() > 255 {
        return Err(unavailable());
    }
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".zip") || lower.starts_with("gmm-archive-incomplete-") {
        return Err(rejected(
            "The original game source must be a complete ordinary ZIP.",
        ));
    }
    Source::open(path).map_err(|error| {
        if error.is::<ReadLimitExceeded>() {
            rejected("The original game ZIP exceeds the 64 MiB file size limit.")
        } else {
            unavailable()
        }
    })
}

/// Inspect both held sources, derive the literal content inventory and observe
/// the exact new child's absence. The observation reserves no name or authority.
/// Compatibility, current saves and session state require independent evidence.
pub fn preview_reinstall(
    backup: &Path,
    original: Option<&Path>,
    destination: &Path,
    choice: SaveChoice<'_>,
    expected_backup: Option<&str>,
    expected_original: Option<&str>,
) -> CommandResult<ReinstallPreview> {
    prepare_reinstall(
        backup,
        original,
        destination,
        choice,
        expected_backup,
        expected_original,
    )
    .map(|prepared| prepared.preview)
}

fn prepare_reinstall(
    backup: &Path,
    original: Option<&Path>,
    destination: &Path,
    choice: SaveChoice<'_>,
    expected_backup: Option<&str>,
    expected_original: Option<&str>,
) -> CommandResult<PreparedReinstall> {
    let (inspection, mut backup_source, verified) =
        inspect_archive_held(backup).map_err(|error| match error.kind {
            ZipArchiveRejected => rejected(
                "Choose a supported complete-format GMM backup with matching manifest and payload.",
            ),
            ZipSourceChanged => {
                error.map_message(|_| "The selected backup could not be rechecked.".into())
            }
            _ => error,
        })?;
    check_digest(expected_backup, &verified.digest)?;
    let (parent_path, name) = split(destination).map_err(|_| destination_rejected())?;
    let (stage, attempt) = reinstall_names(name).map_err(|_| destination_rejected())?;
    let parent = open_parent(parent_path).map_err(|_| destination_rejected())?;
    let check_destination = || -> CommandResult<()> {
        refuse_nested(&parent).map_err(|_| destination_rejected())?;
        for entry in [name, stage.as_str(), attempt.as_str()] {
            if !parent
                .dir
                .is_proven_absent(entry)
                .map_err(|_| destination_rejected())?
            {
                return Err(CommandError {
                    kind: ZipDestinationOccupied,
                    message: "The proposed installation child, corresponding stage or attempt is occupied. Preserve its existing contents.".into(),
                });
            }
        }
        Ok(())
    };
    check_destination()?;

    let mut preview = ReinstallPreview {
        archive: inspection,
        original_game_source: None,
        original_game_sha256: None,
        destination: destination.to_owned(),
        destination_assessment: "absentAtInspection",
        content_directories: Vec::new(),
        content_files: Vec::new(),
        layout_assessment: "literalLayoutVerified",
        save_assessment: "noneDeclared",
        save_destination_relative: None,
        requirements:
            "Game and save compatibility and current save locations need independent verification.",
        confirmation: None,
    };
    let mut add = |path: &str, payload: &Payload| match payload {
        Payload::Directory => preview.content_directories.push(path.to_owned()),
        Payload::File(_) => preview.content_files.push(path.to_owned()),
    };
    let mut original_source = match verified.manifest.mode {
        Mode::GameAndSave => {
            if original.is_some()
                || expected_original.is_some()
                || !matches!(choice, SaveChoice::Unchosen)
            {
                return Err(rejected("A full backup supplies its own game and declared save layout; separate game or save options are unsupported."));
            }
            for (path, payload) in verified.payload() {
                if let Some(relative) = path.strip_prefix("game/") {
                    add(relative, payload);
                }
            }
            match verified.manifest.save_root.as_deref() {
                Some("save") => {
                    preview.layout_assessment = "externalSaveUnsupported";
                    preview.save_assessment = "externalDeclared";
                    preview.requirements = "The game inventory is verified. Separate external save restoration from a full backup is unsupported; preserve externally managed saves and establish their destination independently.";
                }
                Some(path) => {
                    preview.save_assessment = "includedInGame";
                    preview.save_destination_relative =
                        path.strip_prefix("game/").map(str::to_owned);
                }
                None => {}
            }
            None
        }
        Mode::SaveOnly => {
            let original = original.ok_or_else(|| {
                rejected(
                    "A save-only backup requires a separately supplied original ordinary game ZIP.",
                )
            })?;
            let game = open_original(original)?;
            if game.identity == backup_source.identity {
                return Err(rejected(
                    "Choose two separate original game and save-only ZIP files.",
                ));
            }
            let digest = sha256_hex(&game.bytes);
            check_digest(expected_original, &digest)?;
            let payload = game_payload(&game.bytes).map_err(|_| {
                rejected("The original game ZIP lacks a supported, unambiguous literal payload.")
            })?;
            let selected = match choice {
                SaveChoice::Relative(relative) => {
                    archive::Budget::default().charge(relative).map_err(|_| {
                        rejected("The chosen relative save destination exceeds path limits.")
                    })?;
                    relative.split('/').try_for_each(archive::check_component).map_err(|_| rejected("Choose a safe relative save path within the new content directory."))?;
                    Some((relative, &verified))
                }
                _ => None,
            };
            let combined = combined_payload(&payload, selected).map_err(|_| rejected("The literal game and save layout collides or exceeds the supported combined limits. Preserve existing saves."))?;
            for (path, payload) in combined {
                add(&path, payload);
            }
            preview.original_game_source = Some(original.to_owned());
            preview.original_game_sha256 = Some(digest);
            match choice {
                SaveChoice::Relative(relative) => {
                    preview.save_assessment = "explicitRelativePlacement";
                    preview.save_destination_relative = Some(relative.to_owned());
                    preview.requirements = "The explicit relative placement is free of literal payload collisions. Save provenance and compatibility remain unknown; verify the game's actual save location, including externally managed saves.";
                }
                SaveChoice::Skip => {
                    preview.save_assessment = "skipped";
                    preview.requirements = "Only the original game layout is described; preserve the selected backup and any externally managed saves.";
                }
                SaveChoice::Unchosen => {
                    preview.layout_assessment = "saveChoiceRequired";
                    preview.save_assessment = "unknown";
                    preview.requirements = "Save origin is unknown. Choose an explicit relative save placement or explicitly skip importing the backup. Externally managed saves require separate evidence.";
                }
                SaveChoice::External => {
                    preview.layout_assessment = "externalSaveUnsupported";
                    preview.save_assessment = "externalRequested";
                    preview.requirements = "Save origin is unknown. External save restoration is unsupported; preserve externally managed saves. An explicit skip is available.";
                }
            }
            Some((game, payload))
        }
    };
    if preview.content_files.is_empty() {
        return Err(rejected("The selected game layout contains no files."));
    }
    recheck(&mut backup_source)?;
    if let Some((game, _)) = &mut original_source {
        recheck(game)?;
    }
    check_destination()?;
    let route = if verified.manifest.mode == Mode::GameAndSave
        && verified.manifest.save_root.as_deref() != Some("save")
    {
        let needs = verified
            .destination_needs(None, ExternalDestination::Unchosen)
            .map_err(|error| rejected(&error.to_string()))?;
        let save = full_archive_save(needs).map_err(|error| rejected(&error.to_string()))?;
        let confirmation = full_reinstall_confirmation(
            (
                &backup_source.path,
                backup_source.identity,
                &verified.digest,
            ),
            (parent_path, parent.dir.identity),
            destination,
            (&stage, &attempt),
            &save,
            &preview.content_directories,
            &preview.content_files,
        )
        .map_err(|error| CommandError::other(error.to_string()))?;
        preview.confirmation = Some(ReinstallReview {
            scope: FULL_REINSTALL_SCOPE,
            requires_confirmation: true,
            confirmation_sha256: confirmation,
            stage_path: parent_path.join(&stage),
            attempt_path: parent_path.join(&attempt),
        });
        Some(ReinstallRoute::Full(save))
    } else if let (Some((game, payload)), SaveChoice::Relative(relative)) =
        (original_source, choice)
    {
        let confirmation = paired_reinstall_confirmation(
            (
                &backup_source.path,
                backup_source.identity,
                &sha256_hex(&backup_source.bytes),
            ),
            (&game.path, game.identity, &sha256_hex(&game.bytes)),
            (parent_path, parent.dir.identity),
            destination,
            (&stage, &attempt),
            relative,
            (&preview.content_directories, &preview.content_files),
        )
        .map_err(|error| CommandError::other(error.to_string()))?;
        preview.confirmation = Some(ReinstallReview {
            scope: PAIRED_REINSTALL_SCOPE,
            requires_confirmation: true,
            confirmation_sha256: confirmation,
            stage_path: parent_path.join(&stage),
            attempt_path: parent_path.join(&attempt),
        });
        Some(ReinstallRoute::Paired(Box::new(PairedReinstall {
            game,
            payload,
            relative: relative.to_owned(),
        })))
    } else {
        None
    };
    Ok(PreparedReinstall {
        preview,
        source: backup_source,
        verified,
        parent,
        final_name: name.to_owned(),
        stage_name: stage,
        attempt_name: attempt,
        route,
    })
}

/// The existing exact #580 destination and denial-only attempt names.
pub(super) fn reinstall_names(name: &str) -> Result<(String, String)> {
    installation_name(name)?;
    let token = name
        .strip_prefix("zip-install-")
        .ok_or("invalid installation name")?;
    Ok((
        format!("stage-{name}"),
        format!("zip-install-attempt-{token}.claim"),
    ))
}

/// Preserve the v1 confirmation serialization. A read-only inspection may
/// rederive it from the receipt and verified archive copy, never as authority.
pub(super) fn full_reinstall_confirmation(
    source: (&str, super::FileIdentity, &str),
    parent: (&Path, super::FileIdentity),
    destination: &Path,
    names: (&str, &str),
    save: &ArchiveSave,
    directories: &[String],
    files: &[String],
) -> Result<String> {
    let bytes = serde_json::to_vec(&(
        FULL_REINSTALL_SCOPE,
        source.0,
        source.1,
        source.2,
        parent.0,
        parent.1,
        destination,
        names.0,
        names.1,
        save,
        directories,
        files,
    ))?;
    Ok(sha256_hex(&bytes))
}

/// Keep the paired v1 tuple unchanged when rebuilding it from the held copies.
pub(super) fn paired_reinstall_confirmation(
    backup: (&str, super::FileIdentity, &str),
    game: (&str, super::FileIdentity, &str),
    parent: (&Path, super::FileIdentity),
    destination: &Path,
    names: (&str, &str),
    relative: &str,
    layout: (&[String], &[String]),
) -> Result<String> {
    let bytes = serde_json::to_vec(&(
        PAIRED_REINSTALL_SCOPE,
        backup,
        game,
        parent,
        destination,
        names,
        relative,
        layout,
    ))?;
    Ok(sha256_hex(&bytes))
}

/// Rebuild the read-only preview for one exact full backup and new child.
/// The explicit hash binds consent to held inputs but creates no authority
/// over any existing installation, save or destination.
pub fn reinstall_confirmed(
    backup: &Path,
    destination: &Path,
    confirmation: &str,
) -> CommandResult<ReinstalledArchive> {
    reinstall_confirmed_with_hook(backup, destination, confirmation, |_| Ok(()))
}

fn reinstall_confirmed_with_hook(
    backup: &Path,
    destination: &Path,
    confirmation: &str,
    checkpoint: impl FnMut(PublishPhase) -> Result<()>,
) -> CommandResult<ReinstalledArchive> {
    confirm_reinstall(
        backup,
        None,
        destination,
        SaveChoice::Unchosen,
        confirmation,
        checkpoint,
    )
}

/// Confirm an explicitly paired original game ZIP and save-only backup.
/// The save is placed at the reviewed relative path in the new child only.
pub fn reinstall_pair_confirmed(
    backup: &Path,
    original: &Path,
    destination: &Path,
    relative: &str,
    confirmation: &str,
) -> CommandResult<ReinstalledArchive> {
    confirm_reinstall(
        backup,
        Some(original),
        destination,
        SaveChoice::Relative(relative),
        confirmation,
        |_| Ok(()),
    )
}

fn confirm_reinstall(
    backup: &Path,
    original: Option<&Path>,
    destination: &Path,
    choice: SaveChoice<'_>,
    confirmation: &str,
    checkpoint: impl FnMut(PublishPhase) -> Result<()>,
) -> CommandResult<ReinstalledArchive> {
    let changed = || {
        CommandError {
        kind: ZipPlanChanged,
        message: "The selected sources, relative placement, destination or confirmation differs from the reviewed reinstall plan. Review the exact inputs again.".into(),
    }
    };
    if confirmation.len() != 64 || !confirmation.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(changed());
    }
    let PreparedReinstall {
        preview,
        source,
        verified,
        parent,
        final_name,
        stage_name,
        attempt_name,
        route,
    } = prepare_reinstall(backup, original, destination, choice, None, None)?;
    let (Some(review), Some(route)) = (preview.confirmation, route) else {
        return Err(rejected("Choose a supported full backup or explicitly pair a save-only backup, original game ZIP and relative save placement. External saves remain untouched."));
    };
    if !confirmation.eq_ignore_ascii_case(&review.confirmation_sha256) {
        return Err(changed());
    }
    let archive_digest = verified.digest.clone();
    // A claim is denial-only. Create exclusively, hold the exact record and
    // leave it even on partial failure so replay cannot publish again.
    let result = (|| -> Result<ReinstalledArchive> {
        let claim = format!("{}\n{}\n", review.scope, confirmation.to_ascii_lowercase());
        let _attempt = write_archive_file(&parent.dir, &attempt_name, claim.as_bytes())?;
        let (source, staged, full_save) = match route {
            ReinstallRoute::Full(save) => {
                let staged = stage_full_archive(&source, &parent, &stage_name, &verified)?;
                (source, staged, Some(save))
            }
            ReinstallRoute::Paired(pair) => {
                let PairedReinstall {
                    game,
                    payload,
                    relative,
                } = *pair;
                let staged = stage_original_and_save(
                    &game,
                    &parent,
                    &stage_name,
                    &payload,
                    Some((source, verified, relative)),
                )?;
                (game, staged, None)
            }
        };
        let _installed = publish(
            source,
            parent,
            &stage_name,
            &final_name,
            staged,
            full_save,
            checkpoint,
        )?;
        // Publish independently reopens the exact receipt, both retained
        // archives for a pair, and the complete literal content tree.
        let paired = review.scope == PAIRED_REINSTALL_SCOPE;
        Ok(ReinstalledArchive {
            installation: preview.destination,
            receipt_path: destination.join(INSTALL_RECEIPT),
            archive_sha256: archive_digest,
            scope: review.scope,
            content_directories: preview.content_directories,
            content_files: preview.content_files,
            save_assessment: preview.save_assessment,
            save_destination_relative: preview.save_destination_relative,
            attempt_path: review.attempt_path,
            original_game_source: preview.original_game_source,
            original_game_sha256: preview.original_game_sha256,
            retained_game_archive_path: paired.then(|| destination.join(ARCHIVE)),
            retained_save_archive_path: paired.then(|| destination.join(SAVE_ARCHIVE)),
        })
    })();
    result.map_err(|error| CommandError {
        kind: ZipInstallUncertain,
        message: error.to_string(),
    })
}

fn destination_rejected() -> CommandError {
    CommandError {
        kind: ZipParentRejected,
        message: "Choose an exact full local NTFS zip-install-<canonical ULID> child under an existing parent outside installations and stages. Destination absence must be verifiable.".into(),
    }
}

#[cfg(test)]
mod tests;
