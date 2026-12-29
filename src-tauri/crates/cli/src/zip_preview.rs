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
