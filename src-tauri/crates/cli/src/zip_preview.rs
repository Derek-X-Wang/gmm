//! Standalone ordinary ZIP commands. An explicit confirmed review is rebuilt
//! by the backend; neither preview JSON nor a profile grants write authority.

use gmm_lib::command_error::{CommandError, CommandResult};
use gmm_lib::core::error::SurfaceFailureKind;
use serde_json::Value;

use super::Args;

#[cfg(not(windows))]
pub(super) fn execute(args: &Args) -> CommandResult<Value> {
    Err(CommandError {
        kind: SurfaceFailureKind::UnsupportedPlatform,
        message: if args.command == "zip-install" {
            "Ordinary ZIP installation requires Windows and local NTFS paths."
        } else if args.command == "zip-archive-show" {
            "GMM archive inspection requires Windows and local NTFS paths."
        } else if args.command == "zip-paired-save-collisions" {
            "GMM paired save collision inspection requires Windows and local NTFS paths."
        } else if args.command == "zip-reinstall-plan" {
            "GMM reinstall preview requires Windows and local NTFS paths."
        } else if args.command == "zip-reinstall" {
            "GMM reinstall requires Windows and local NTFS paths."
        } else if matches!(args.command.as_str(), "zip-archive-installed-show" | "zip-paired-installed-show") {
            "GMM restored installation inspection requires Windows and local NTFS paths."
        } else if args.command == "zip-show" {
            "Ordinary ZIP installation receipt inspection requires Windows and local NTFS paths."
        } else if matches!(args.command.as_str(), "zip-archive-select-plan" | "zip-archive-select" | "zip-paired-select-plan" | "zip-paired-select") {
            "GMM archive initial selection requires Windows and local NTFS paths."
        } else if matches!(args.command.as_str(), "zip-select-plan" | "zip-select") {
            "Ordinary ZIP initial selection requires Windows and local NTFS paths."
        } else {
            "Ordinary ZIP inspection and installation planning require Windows and local NTFS paths."
        }
        .into(),
    })
}

#[cfg(windows)]
pub(super) fn execute(args: &Args) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::{install_confirmed, STANDALONE_SCOPE};
    use serde_json::json;
    use std::path::Path;

    if args.command == "zip-archive-show" {
        return archive_show(Path::new(args.value("--archive")));
    }
    if args.command == "zip-paired-save-collisions" {
        return save_collisions(args);
    }
    if args.command == "zip-reinstall-plan" {
        return reinstall_preview(args);
    }
    if args.command == "zip-reinstall" {
        return reinstall_execution(args);
    }
    if args.command == "zip-archive-installed-show" {
        return archive_installed(Path::new(args.value("--installation")));
    }
    if args.command == "zip-paired-installed-show" {
        return paired_installed(Path::new(args.value("--installation")));
    }
    if matches!(
        args.command.as_str(),
        "zip-archive-select-plan" | "zip-archive-select"
    ) {
        return archive_selection(args, Path::new(args.value("--installation")));
    }
    if matches!(
        args.command.as_str(),
        "zip-paired-select-plan" | "zip-paired-select"
    ) {
        return paired_selection(args, Path::new(args.value("--installation")));
    }
    if args.command == "zip-show" {
        return installed(Path::new(args.value("--installation")));
    }
    if matches!(args.command.as_str(), "zip-select-plan" | "zip-select") {
        return selection(args, Path::new(args.value("--installation")));
    }
    let source = Path::new(args.value("--archive"));
    if !full_dos_path(source) {
        return Err(source_unavailable());
    }
    if args.command == "zip-install" {
        let parent = Path::new(args.value("--parent"));
        if !full_dos_path(parent) {
            return Err(parent_rejected());
        }
        let install_id = args.value("--install-id");
        let installation =
            install_confirmed(source, parent, install_id, args.value("--confirm-plan"))
                .map_err(install_error)?;
        let mut result = serde_json::to_value(installation).map_err(|_| uncertain())?;
        result["installId"] = json!(install_id);
        result["scope"] = json!(STANDALONE_SCOPE);
        result["assessment"] = json!("installedAndReopened");
        result["readOnly"] = json!(false);
        result["payloadVerified"] = json!(true);
        Ok(result)
    } else {
        preview(args, source)
    }
}

#[cfg(windows)]
fn archive_show(path: &std::path::Path) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::inspect_archive;
    use serde_json::json;
    use SurfaceFailureKind::*;

    if !full_dos_path(path) {
        return Err(source_unavailable());
    }
    let inspection = inspect_archive(path).map_err(|error| match error.kind {
        ZipSourceUnavailable => source_unavailable(),
        ZipSourceChanged => error.map_message(|_| {
            "The GMM archive could not be rechecked. Inspect the exact selected archive again."
                .into()
        }),
        ZipArchiveTooLarge => CommandError {
            kind: ZipArchiveRejected,
            message: "The GMM archive exceeds the 64 MiB file size limit. Preserve it and choose a smaller supported archive (at most 67,108,864 bytes).".into(),
        },
        _ => CommandError {
            kind: ZipArchiveRejected,
            message: "Choose a supported, complete-format GMM archive ZIP with matching manifest and payload. Preserve incomplete or uncertain evidence.".into(),
        },
    })?;
    let mut result = serde_json::to_value(inspection)
        .map_err(|_| CommandError::other("could not describe the inspected GMM archive"))?;
    result["assessment"] = json!("archivePayloadVerified");
    result["readOnly"] = json!(true);
    result["payloadVerified"] = json!(true);
    result["provenance"] = json!("artifactOnly");
    result["completionEvidence"] = json!("notAssessed");
    result["currentSaveState"] = json!("unknown");
    result["compatibility"] = json!("unknown");
    result["sessionState"] = json!("notAssessed");
    result["removalAuthority"] = json!(false);
    result["destinationAssessment"] = json!("notChecked");
    Ok(result)
}

#[cfg(windows)]
fn save_collisions(args: &Args) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::preview_save_collisions;
    use serde_json::json;
    use std::path::Path;
    use SurfaceFailureKind::*;
    let backup = Path::new(args.value("--archive"));
    let installation = Path::new(args.value("--installation"));
    if !full_dos_path(backup) {
        return Err(source_unavailable());
    }
    if !full_dos_path(installation) {
        return Err(receipt_error(ZipInstallationPathRejected));
    }
    let preview = preview_save_collisions(
        backup,
        args.value("--expected-sha256"),
        installation,
        args.value("--save-destination"),
    )
    .map_err(|error| {
        let message = match error.kind {
            ZipSourceUnavailable => return source_unavailable(),
            ZipSourceChanged => "The selected backup no longer matches the reviewed digest or could not be rechecked. Inspect the exact selected backup again.",
            ZipArchiveTooLarge => return CommandError {
                kind: ZipArchiveRejected,
                message: "The GMM archive exceeds the 64 MiB file size limit. Preserve it and choose a smaller supported archive (at most 67,108,864 bytes).".into(),
            },
            ZipArchiveRejected => "Choose a separate complete-format GMM save-only ZIP with matching manifest and payload and the exact recorded relative save destination. Keep the proposed paths and sizes within the supported layout limits. Preserve uncertain evidence.",
            ZipInstallationUnsupported => "Choose the exact new folder from a confirmed paired save-only reinstall.",
            ZipInstallationPathRejected | ZipInstallationMissing | ZipInstallationUnavailable => return receipt_error(error.kind),
            ZipReceiptMissing => "The installation receipt is missing. Preserve the folder, both archives and attempt.",
            _ => "The paired folder, both retained archives, receipt, attempt or literal payload could not be verified together. Preserve the reviewed paths and close any writer before another inspection.",
        };
        error.map_message(|_| message.into())
    })?;
    let mut result = serde_json::to_value(preview)
        .map_err(|_| CommandError::other("could not describe save collision evidence"))?;
    result["scope"] = json!("pairedGmmSaveCollisionObservationV1");
    result["assessment"] = json!("existingPathsObserved");
    result["readOnly"] = json!(true);
    result["incomingPayloadVerified"] = json!(true);
    result["targetConsistency"] = json!("exactPairedReceiptAndHeldPayload");
    result["restoreAuthority"] = json!(false);
    result["overwriteSupported"] = json!(false);
    result["externalSaveAccess"] = json!("notAccessed");
    result["unobservedPaths"] = json!("notAssessedForFutureWrites");
    result["choices"] = json!(["keepExistingAndSkip", "chooseAnotherSupportedDestination"]);
    Ok(result)
}

#[cfg(windows)]
fn reinstall_preview(args: &Args) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::{preview_reinstall, SaveChoice};
    use serde_json::json;
    use std::path::Path;
    use SurfaceFailureKind::*;

    let backup = Path::new(args.value("--archive"));
    let original = args.values.get("--game-archive").map(Path::new);
    let destination = Path::new(args.value("--destination"));
    if !full_dos_path(backup) || original.is_some_and(|path| !full_dos_path(path)) {
        return Err(source_unavailable());
    }
    if !full_dos_path(destination) {
        return Err(CommandError {
            kind: ZipParentRejected,
            message: "Supply the exact full local NTFS path of a proposed new installation child."
                .into(),
        });
    }
    let choice = match args.values.get("--save-choice").map(String::as_str) {
        Some("skip") => SaveChoice::Skip,
        Some("external") => SaveChoice::External,
        _ => args
            .values
            .get("--save-destination")
            .map_or(SaveChoice::Unchosen, |path| SaveChoice::Relative(path)),
    };
    let preview = preview_reinstall(
        backup,
        original,
        destination,
        choice,
        args.values.get("--expected-sha256").map(String::as_str),
        args.values
            .get("--expected-game-sha256")
            .map(String::as_str),
    )
    .map_err(|error| match error.kind {
        ZipSourceUnavailable => source_unavailable(),
        ZipArchiveTooLarge => CommandError {
            kind: ZipArchiveRejected,
            message: "The GMM backup exceeds the 64 MiB file size limit.".into(),
        },
        _ => error,
    })?;
    let mut result = serde_json::to_value(preview)
        .map_err(|_| CommandError::other("could not describe the reinstall preview"))?;
    result["executionSupported"] = json!(result.get("confirmationSha256").is_some());
    result["assessment"] = json!("reinstallPreviewOnly");
    result["readOnly"] = json!(true);
    result["payloadVerified"] = json!(true);
    result["provenance"] = json!("artifactOnly");
    result["completionEvidence"] = json!("notAssessed");
    result["currentSaveState"] = json!("unknown");
    result["compatibility"] = json!("unknown");
    result["sessionState"] = json!("notAssessed");
    result["destinationReserved"] = json!(false);
    result["restoreAuthority"] = json!(false);
    result["removalAuthority"] = json!(false);
    result["actionable"] = json!(false);
    Ok(result)
}

#[cfg(windows)]
fn reinstall_execution(args: &Args) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::{reinstall_confirmed, reinstall_pair_confirmed};
    use serde_json::json;
    use std::path::Path;
    use SurfaceFailureKind::*;

    let backup = Path::new(args.value("--archive"));
    let destination = Path::new(args.value("--destination"));
    let original = args.values.get("--game-archive").map(Path::new);
    if !full_dos_path(backup) || original.is_some_and(|path| !full_dos_path(path)) {
        return Err(source_unavailable());
    }
    if !full_dos_path(destination) {
        return Err(parent_rejected());
    }
    let confirmation = args.value("--confirm-plan");
    let installed = match original {
        Some(original) => reinstall_pair_confirmed(
            backup, original, destination, args.value("--save-destination"), confirmation,
        ),
        None => reinstall_confirmed(backup, destination, confirmation),
    }
        .map_err(|error| match error.kind {
            ZipPlanChanged => error.map_message(|_| "The confirmation no longer matches the reviewed archive inputs, explicit placement, destination identity or scope. Review the exact inputs again.".into()),
            ZipDestinationOccupied => error.map_message(|_| "The reviewed installation, stage or attempt name is occupied. Preserve and inspect all reviewed paths; do not automatically retry.".into()),
            ZipInstallUncertain => reinstall_uncertain(),
            ZipSourceUnavailable => source_unavailable(),
            ZipSourceChanged => source_changed(),
            ZipArchiveTooLarge => CommandError {
                kind: ZipArchiveRejected,
                message: "Choose a complete GMM backup within the supported archive size limit.".into(),
            },
            _ => error,
        })?;
    let mut result = serde_json::to_value(installed).map_err(|_| reinstall_uncertain())?;
    result["assessment"] = json!("reinstalledAndReopened");
    result["readOnly"] = json!(false);
    result["payloadVerified"] = json!(true);
    result["receiptReopened"] = json!(true);
    result["destinationAssessment"] = json!("publishedAndReopened");
    result["provenance"] = json!("artifactOnly");
    result["completionEvidence"] = json!("notAssessed");
    result["currentSaveState"] = json!("unknown");
    result["compatibility"] = json!("unknown");
    result["sessionState"] = json!("notAssessed");
    result["externalSaveAccess"] = json!("notAccessed");
    result["removalAuthority"] = json!(false);
    if original.is_some() {
        result["saveOrigin"] = json!("unknown");
        result["playSupported"] = json!(false);
        result["replayAuthority"] = json!(false);
        result["restoreAuthority"] = json!(false);
        result["actionable"] = json!(false);
    }
    Ok(result)
}

#[cfg(windows)]
fn reinstall_uncertain() -> CommandError {
    CommandError {
        kind: SurfaceFailureKind::ZipInstallUncertain,
        message: "The reinstall attempt did not return verified success. The reviewed attempt, stage or new installation may exist. Preserve and inspect all reviewed paths before any new review; no alternative destination was attempted.".into(),
    }
}

#[cfg(windows)]
fn archive_installed(path: &std::path::Path) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::inspect_archive_installed;
    use SurfaceFailureKind::*;

    if !full_dos_path(path) {
        return Err(receipt_error(ZipInstallationPathRejected));
    }
    let view = inspect_archive_installed(path).map_err(|error| {
        let message = match error.kind {
            ZipInstallationUnsupported => "Choose the exact new folder from a confirmed full GMM reinstall. Ordinary and paired save-only installs are outside this view.",
            ZipInstallationPathRejected | ZipInstallationMissing | ZipInstallationUnavailable => return receipt_error(error.kind),
            ZipReceiptMissing => "The installation receipt is missing. Preserve the folder, stage and attempt.",
            _ => "The restored folder, retained attempt, receipt or literal payload could not be verified together. Preserve the reviewed paths and close any writer before another inspection.",
        };
        error.map_message(|_| message.into())
    })?;
    archive_view_json(view, true)
}

#[cfg(windows)]
fn archive_view_json(
    view: gmm_lib::zip_game_install::ArchiveInstalledView,
    read_only: bool,
) -> CommandResult<Value> {
    use serde_json::json;
    use SurfaceFailureKind::*;
    let mut result = serde_json::to_value(view).map_err(|_| receipt_error(ZipReceiptUnreadable))?;
    result["assessment"] = json!(if read_only {
        "archiveInstallationVerified"
    } else {
        "archiveSelectionVerified"
    });
    result["readOnly"] = json!(read_only);
    archive_consistency_fields(&mut result);
    archive_selection_fields(&mut result);
    Ok(result)
}

#[cfg(windows)]
fn archive_selection_fields(result: &mut Value) {
    use serde_json::json;
    let unset = result["selected"].is_null();
    result["selectionState"] = json!(if unset { "unset" } else { "recorded" });
    result["selectionSupported"] = json!(
        unset
            && result["candidates"]
                .as_array()
                .is_some_and(|paths| !paths.is_empty())
    );
}

#[cfg(windows)]
fn archive_consistency_fields(result: &mut Value) {
    use serde_json::json;
    result["receiptReopened"] = json!(true);
    result["payloadVerified"] = json!(true);
    result["provenance"] = json!("artifactAndMatchingReceipt");
    result["completionEvidence"] = json!("notAssessed");
    result["attemptMatched"] = json!(true);
    result["historicalIdentityVerified"] = json!(false);
    result["originalSourceState"] = json!("notAssessed");
    result["candidateAssessment"] = json!("eligiblePathsOnly");
    result["actionable"] = json!(false);
    result["playSupported"] = json!(false);
    result["replayAuthority"] = json!(false);
    result["currentSaveState"] = json!("unknown");
    result["compatibility"] = json!("unknown");
    result["sessionState"] = json!("notAssessed");
    result["externalSaveAccess"] = json!("notAccessed");
    result["removalAuthority"] = json!(false);
}

#[cfg(windows)]
fn paired_installed(path: &std::path::Path) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::inspect_paired_installed;
    use SurfaceFailureKind::*;

    if !full_dos_path(path) {
        return Err(receipt_error(ZipInstallationPathRejected));
    }
    let view = inspect_paired_installed(path).map_err(|error| {
        let message = match error.kind {
            ZipInstallationUnsupported => "Choose the exact new folder from a confirmed paired save-only reinstall.",
            ZipInstallationPathRejected | ZipInstallationMissing | ZipInstallationUnavailable => return receipt_error(error.kind),
            ZipReceiptMissing => "The installation receipt is missing. Preserve the folder, both archives and attempt.",
            _ => "The paired folder, both retained archives, receipt, attempt or literal payload could not be verified together. Preserve the reviewed paths and close any writer before another inspection.",
        };
        error.map_message(|_| message.into())
    })?;
    paired_view_json(view, true)
}

#[cfg(windows)]
fn paired_consistency_fields(result: &mut Value) {
    use serde_json::json;
    archive_consistency_fields(result);
    result["saveAssessment"] = json!("explicitRelativePlacement");
    result["saveOrigin"] = json!("unknown");
    result["restoreAuthority"] = json!(false);
}

#[cfg(windows)]
fn paired_view_json(
    view: gmm_lib::zip_game_install::PairedInstalledView,
    read_only: bool,
) -> CommandResult<Value> {
    use serde_json::json;
    use SurfaceFailureKind::*;
    let mut result = serde_json::to_value(view).map_err(|_| receipt_error(ZipReceiptUnreadable))?;
    paired_consistency_fields(&mut result);
    result["assessment"] = json!(if read_only {
        "pairedInstallationVerified"
    } else {
        "pairedSelectionVerified"
    });
    result["readOnly"] = json!(read_only);
    archive_selection_fields(&mut result);
    Ok(result)
}

#[cfg(windows)]
fn installed(path: &std::path::Path) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::{historical_session_end, reopen};
    use serde_json::json;
    use SurfaceFailureKind::*;

    if !full_dos_path(path) {
        return Err(receipt_error(ZipInstallationPathRejected));
    }
    let view = reopen(path).map_err(|error| receipt_error(error.kind))?;
    let id = view
        .installation()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("zip-install-"))
        .ok_or_else(|| receipt_error(ZipReceiptMalformed))?;
    let selection_state = match (view.selected(), view.candidates().len()) {
        (None, _) => "unset",
        (Some(_), 1) => "preselected",
        (Some(_), _) => "recorded",
    };
    let mut result =
        serde_json::to_value(&view).map_err(|_| receipt_error(ZipReceiptUnreadable))?;
    result["installId"] = json!(id);
    result["assessment"] = json!("receiptReopened");
    result["selectionState"] = json!(selection_state);
    result["readOnly"] = json!(true);
    result["payloadVerified"] = json!(false);
    result["historicalSessionEnd"] = serde_json::to_value(historical_session_end(&view))
        .map_err(|_| receipt_error(ZipReceiptUnreadable))?;
    Ok(result)
}

#[cfg(windows)]
fn archive_selection(args: &Args, path: &std::path::Path) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::{plan_archive_selection, select_archive_confirmed};
    use serde_json::json;
    use SurfaceFailureKind::*;

    if !full_dos_path(path) {
        return Err(receipt_error(ZipInstallationPathRejected));
    }
    let program = args.value("--candidate");
    if args.command == "zip-archive-select-plan" {
        let review = plan_archive_selection(path, program).map_err(archive_selection_error)?;
        let mut result =
            serde_json::to_value(review).map_err(|_| receipt_error(ZipReceiptUnreadable))?;
        result["assessment"] = json!("archiveInitialSelectionAvailable");
        result["selectionState"] = json!("unset");
        result["readOnly"] = json!(true);
        result["payloadVerified"] = json!(true);
        result["playSupported"] = json!(false);
        result["replayAuthority"] = json!(false);
        result["sessionState"] = json!("notAssessed");
        result["removalAuthority"] = json!(false);
        Ok(result)
    } else {
        let view = select_archive_confirmed(path, program, args.value("--confirm-plan"))
            .map_err(archive_selection_error)?;
        archive_view_json(view, false).map_err(|error| {
            archive_selection_error(CommandError {
                kind: ZipSelectionUncertain,
                message: error.message,
            })
        })
    }
}

#[cfg(windows)]
fn archive_selection_error(error: CommandError) -> CommandError {
    use SurfaceFailureKind::*;
    let message = match error.kind {
        ZipInstallationUnsupported => "Choose a verified full GMM archive reinstall; other installation types are outside this choice.",
        ZipPlanChanged => "The confirmation no longer matches the exact restored folder and chosen EXE. Review the current installation again.",
        ZipReceiptStale => "Choose an exact eligible EXE outside the declared save subtree. If the current receipt or payload changed, preserve the folder and attempt.",
        ZipSelectionOccupied => "An archive choice is already recorded. Inspect it with zip-archive-installed-show; another choice cannot be written.",
        ZipSelectionUncertain => "Publication did not return a verified archive choice. Preserve all files and the attempt. Inspect with zip-archive-installed-show; do not retry the write.",
        _ => return receipt_error(error.kind),
    };
    error.map_message(|_| message.into())
}

#[cfg(windows)]
fn paired_selection(args: &Args, path: &std::path::Path) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::{plan_paired_selection, select_paired_confirmed};
    use serde_json::json;
    use SurfaceFailureKind::*;

    if !full_dos_path(path) {
        return Err(receipt_error(ZipInstallationPathRejected));
    }
    let program = args.value("--candidate");
    if args.command == "zip-paired-select-plan" {
        let review = plan_paired_selection(path, program).map_err(paired_selection_error)?;
        let mut result =
            serde_json::to_value(review).map_err(|_| receipt_error(ZipReceiptUnreadable))?;
        paired_consistency_fields(&mut result);
        result["assessment"] = json!("pairedInitialSelectionAvailable");
        result["selected"] = Value::Null;
        result["selectionState"] = json!("unset");
        result["selectionSupported"] = json!(true);
        result["readOnly"] = json!(true);
        Ok(result)
    } else {
        let view = select_paired_confirmed(path, program, args.value("--confirm-plan"))
            .map_err(paired_selection_error)?;
        paired_view_json(view, false).map_err(|error| {
            paired_selection_error(CommandError {
                kind: ZipSelectionUncertain,
                message: error.message,
            })
        })
    }
}

#[cfg(windows)]
fn paired_selection_error(error: CommandError) -> CommandError {
    use SurfaceFailureKind::*;
    let message = match error.kind {
        ZipInstallationUnsupported => "Choose a verified paired save-only reinstall; other installation types are outside this choice.",
        ZipSelectionOccupied => "A paired choice is already recorded. Inspect it with zip-paired-installed-show; another choice cannot be written.",
        ZipSelectionUncertain => "Publication did not return a verified paired choice. Preserve all files and the attempt. Inspect with zip-paired-installed-show; do not retry the write.",
        _ => return archive_selection_error(error),
    };
    error.map_message(|_| message.into())
}

#[cfg(windows)]
fn selection(args: &Args, path: &std::path::Path) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::{plan_selection, select_confirmed};
    use serde_json::json;
    use SurfaceFailureKind::*;

    if !full_dos_path(path) {
        return Err(receipt_error(ZipInstallationPathRejected));
    }
    let program = args.value("--candidate");
    let mut result = if args.command == "zip-select-plan" {
        let review = plan_selection(path, program).map_err(selection_error)?;
        let mut result =
            serde_json::to_value(review).map_err(|_| receipt_error(ZipReceiptUnreadable))?;
        result["assessment"] = json!("initialSelectionAvailable");
        result["selectionState"] = json!("unset");
        result["readOnly"] = json!(true);
        result
    } else {
        let view = select_confirmed(path, program, args.value("--confirm-plan"))
            .map_err(selection_error)?;
        let mut result = serde_json::to_value(view)
            .map_err(|_| selection_error(CommandError::other("selection serialization failed")))?;
        result["assessment"] = json!("selectionVerified");
        result["selectionState"] = json!("recorded");
        result["readOnly"] = json!(false);
        result
    };
    result["payloadVerified"] = json!(false);
    Ok(result)
}

#[cfg(windows)]
fn selection_error(error: CommandError) -> CommandError {
    use SurfaceFailureKind::*;
    match error.kind {
        ZipPlanChanged => error.map_message(|_| {
            "The confirmation no longer matches the exact installation, receipt, candidate and unset selection. Review the current installation again.".into()
        }),
        ZipReceiptStale => error.map_message(|_| {
            "The candidate is not an exact recorded EXE, or the receipt, content or selected EXE no longer matches the recorded identity or bytes. Preserve the installation.".into()
        }),
        ZipSelectionOccupied => error.map_message(|_| {
            "This installation already has a verified selection. Use zip-show to inspect it; the first-choice command refuses another write.".into()
        }),
        ZipSelectionUncertain | Other => CommandError {
            kind: ZipSelectionUncertain,
            message: "The selection attempt did not return a verified result. Preserve the installation and use zip-show to inspect the current selection before any new review.".into(),
        },
        _ => receipt_error(error.kind),
    }
}

#[cfg(windows)]
fn receipt_error(kind: SurfaceFailureKind) -> CommandError {
    use SurfaceFailureKind::*;
    let message = match kind {
        ZipInstallationPathRejected => "Supply the exact full local NTFS path of a published zip-install-<ID> child.",
        ZipInstallationMissing => "The supplied installation child could not be found. Publication is unconfirmed; preserve any attempt or stage.",
        ZipInstallationUnavailable => "The supplied child could not be opened with the required exact local NTFS spelling, directory identity and private access. Its state is uncertain.",
        ZipInstallationUnsupported => "This receipt describes an archive or save import, outside ordinary ZIP inspection.",
        ZipReceiptMissing => "The installation receipt is missing. Publication is unconfirmed; preserve the child and any attempt or stage.",
        ZipReceiptMalformed => "The installation or selection receipt is malformed. Preserve it; the current selection is uncertain.",
        ZipReceiptStale => "The recorded installation, content or selected EXE no longer matches the checked identity or bytes. The current selection is uncertain; preserve the installation.",
        _ => "The installation or selection evidence could not be read or verified. Its state is uncertain; preserve the installation and close any writer before retrying.",
    };
    CommandError {
        kind,
        message: message.into(),
    }
}

#[cfg(windows)]
fn preview(args: &Args, source: &std::path::Path) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::{inspect, plan_standalone};
    use serde_json::json;
    use std::path::Path;

    let inspection = inspect(source).map_err(safe_error)?;
    let mut review = json!({
        "sourcePath": source,
        "archiveSha256": inspection.archive_sha256(),
        "directories": inspection.directories(),
        "files": inspection.files(),
        "candidates": inspection.candidates(),
        "assessment": "inventoryValidated",
        "readOnly": true,
        "payloadVerified": false,
    });
    if args.command == "zip-install-plan" {
        if args
            .values
            .get("--expected-sha256")
            .is_some_and(|digest| !digest.eq_ignore_ascii_case(inspection.archive_sha256()))
        {
            return Err(source_changed());
        }
        let parent = Path::new(args.value("--parent"));
        if !full_dos_path(parent) {
            return Err(parent_rejected());
        }
        let plan = plan_standalone(&inspection, parent).map_err(safe_error)?;
        let Value::Object(fields) = serde_json::to_value(plan)
            .map_err(|_| safe_error(CommandError::other("could not describe standalone review")))?
        else {
            return Err(safe_error(CommandError::other(
                "expected standalone review object",
            )));
        };
        review
            .as_object_mut()
            .expect("review object")
            .extend(fields);
        review["parentPath"] = json!(parent);
        review["assessment"] = json!("freshDestinationAvailable");
    }
    Ok(review)
}

#[cfg(windows)]
fn install_error(error: CommandError) -> CommandError {
    match error.kind {
        SurfaceFailureKind::ZipDestinationOccupied => error.map_message(|_| {
            "The reviewed installation, stage or attempt name is occupied. The attempt may have completed or been interrupted. Preserve all reviewed paths; do not automatically request another plan.".into()
        }),
        SurfaceFailureKind::ZipPlanChanged => error.map_message(|_| {
            "The confirmation does not match the current ZIP, parent, installation ID or scope. Preserve and inspect the previously reviewed paths before confirming any new attempt.".into()
        }),
        SurfaceFailureKind::ZipInstallUncertain => uncertain(),
        _ => safe_error(error),
    }
}

#[cfg(windows)]
fn uncertain() -> CommandError {
    CommandError {
        kind: SurfaceFailureKind::ZipInstallUncertain,
        message: "The installation attempt did not return a verified result. The reviewed attempt, stage or installation may exist. Preserve those paths and inspect them before any new plan; no alternative destination was attempted.".into(),
    }
}

#[cfg(windows)]
fn full_dos_path(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
}

// Backend messages may include canonical paths behind refused aliases. The
// CLI reports stable failure kinds and remediation without disclosing them.
#[cfg(windows)]
fn safe_error(error: CommandError) -> CommandError {
    match error.kind {
        SurfaceFailureKind::ZipSourceUnavailable => source_unavailable(),
        SurfaceFailureKind::ZipSourceChanged => source_changed(),
        SurfaceFailureKind::ZipParentRejected => parent_rejected(),
        SurfaceFailureKind::ZipArchiveTooLarge => CommandError {
            kind: SurfaceFailureKind::ZipArchiveRejected,
            message: "The ZIP exceeds the 64 MiB file size limit. Choose a smaller ordinary ZIP (at most 67,108,864 bytes).".into(),
        },
        SurfaceFailureKind::ZipArchiveRejected => error.map_message(|_| {
            "The archive was rejected. Choose an ordinary ZIP with safe, unambiguous entry names, supported compression and sizes within the limits.".into()
        }),
        SurfaceFailureKind::ZipDestinationOccupied => error.map_message(|_| {
            "The proposed installation, staging or attempt name is occupied. Request a fresh plan; preserve existing contents.".into()
        }),
        _ => error.map_message(|_| "ZIP preview failed. Check the supplied paths and retry.".into()),
    }
}

#[cfg(windows)]
fn source_unavailable() -> CommandError {
    CommandError {
        kind: SurfaceFailureKind::ZipSourceUnavailable,
        message: "Use the exact full local NTFS path of an existing regular ZIP file and close any program writing it.".into(),
    }
}

#[cfg(windows)]
fn source_changed() -> CommandError {
    CommandError {
        kind: SurfaceFailureKind::ZipSourceChanged,
        message: "The ZIP no longer matches the inspection or could not be rechecked. Inspect it again before requesting a fresh plan.".into(),
    }
}

#[cfg(windows)]
fn parent_rejected() -> CommandError {
    CommandError {
        kind: SurfaceFailureKind::ZipParentRejected,
        message: "Choose the exact full local NTFS path of an existing directory outside previous installations and stages, with accessible directory entries.".into(),
    }
}
