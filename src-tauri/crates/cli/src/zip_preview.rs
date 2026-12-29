//! Read-only ordinary ZIP commands. Return only the review information from
//! the backend; both opaque witnesses are dropped before returning.

use gmm_lib::command_error::{CommandError, CommandResult};
use gmm_lib::core::error::SurfaceFailureKind;
use serde_json::Value;

use super::Args;

#[cfg(not(windows))]
pub(super) fn execute(_args: &Args) -> CommandResult<Value> {
    Err(CommandError {
        kind: SurfaceFailureKind::UnsupportedPlatform,
        message: "Ordinary ZIP inspection and installation planning require Windows and local NTFS paths.".into(),
    })
}

#[cfg(windows)]
pub(super) fn execute(args: &Args) -> CommandResult<Value> {
    use gmm_lib::zip_game_install::{inspect, plan_install};
    use serde_json::json;
    use std::path::Path;

    let source = Path::new(args.value("--archive"));
    if !full_dos_path(source) {
        return Err(source_unavailable());
    }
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
        let plan = plan_install(&inspection, parent).map_err(safe_error)?;
        review["parentPath"] = json!(parent);
        review["destination"] = json!(plan.destination());
        review["assessment"] = json!("freshDestinationAvailable");
    }
    Ok(review)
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
            "The proposed installation or staging name is occupied. Request a fresh plan; preserve existing contents.".into()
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
