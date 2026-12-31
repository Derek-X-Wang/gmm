//! Private generated-data acceptance route for the experimental example.
//! The product readers own all filesystem, archive and layout checks.

use std::path::Path;

use gmm_lib::core::error::SurfaceFailureKind::{ZipReceiptStale, ZipReceiptUnreadable};
use gmm_lib::zip_game_install::{preview_reinstall, preview_save_collisions, SaveChoice};
use serde_json::{json, Value};

struct OlderReview<'a> {
    backup: &'a str,
    backup_digest: &'a str,
    original: &'a str,
    original_digest: &'a str,
    sibling: &'a str,
    relative: &'a str,
}

impl<'a> OlderReview<'a> {
    fn explicit(args: &[&'a str], incoming: &str, installation: &str) -> Option<Self> {
        let ["--review-older", backup, backup_digest, original, original_digest, sibling, relative] =
            *args
        else {
            return None;
        };
        let current = Path::new(installation);
        let proposed = Path::new(sibling);
        let parent = current.parent()?;
        let current_name = current.file_name()?.to_str()?;
        let proposed_name = proposed.file_name()?.to_str()?;
        // For this generated route, both separately named archives must be in
        // the exact parent or one of its ancestors. Never read from the old
        // child. The native reader independently checks exact path spelling,
        // links, archive identities, placement and destination absence.
        let outside = |source: &str| {
            Path::new(source).parent().is_some_and(|source_parent| {
                parent
                    .ancestors()
                    .any(|ancestor| ancestor.as_os_str() == source_parent.as_os_str())
            })
        };
        let pinned = |digest: &str| {
            digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        };
        if proposed.parent()?.as_os_str() != parent.as_os_str()
            || proposed_name.eq_ignore_ascii_case(current_name)
            || backup == incoming
            || !outside(backup)
            || !outside(original)
            || !pinned(backup_digest)
            || !pinned(original_digest)
            || relative.is_empty()
        {
            return None;
        }
        Some(Self {
            backup,
            backup_digest,
            original,
            original_digest,
            sibling,
            relative,
        })
    }

    // Only project the exact matching facts. The native result also contains
    // a writer confirmation digest, which must never leave this function.
    fn project(&self, native: &Value) -> Option<Value> {
        let archive = json!({
            "sourcePath": self.backup,
            "archiveSha256": self.backup_digest.to_ascii_lowercase(),
            "mode": "save_only",
        });
        let facts = json!({
            "originalGameSource": self.original,
            "originalGameSha256": self.original_digest.to_ascii_lowercase(),
            "destination": self.sibling,
            "destinationAssessment": "absentAtInspection",
            "saveDestinationRelative": self.relative,
            "saveAssessment": "explicitRelativePlacement",
            "layoutAssessment": "literalLayoutVerified",
            "scope": "pairedGmmSaveOnlyReinstallV1",
        });
        if !archive
            .as_object()?
            .iter()
            .all(|(key, value)| native["archive"][key] == *value)
            || !facts
                .as_object()?
                .iter()
                .all(|(key, value)| native[key] == *value)
        {
            return None;
        }
        let mut evidence = facts;
        evidence["archive"] = archive;
        evidence["payloadVerified"] = json!(true);
        Some(evidence)
    }
}

/// The example dispatches here directly. A separate, explicit older-archive
/// choice is the only branch that can reach the native reinstall reader.
pub(super) fn run(args: &[&str]) -> Result<Value, &'static str> {
    let [incoming, digest, installation, relative, ref action @ ..] = *args else {
        return Err("expected generated incoming ZIP, digest, paired child and relative placement");
    };
    let refusal = preview_save_collisions(
        Path::new(incoming),
        digest,
        Path::new(installation),
        relative,
    )
    .err();
    let mut outcome = json!({
        "pairedRequest": {
            "archive": incoming,
            "expectedSha256": digest,
            "installation": installation,
            "saveDestinationRelative": relative,
        },
        "refusal": refusal,
        "decision": "keepExistingAndSkip",
        "previewRequests": 0,
        "currentSaveState": "unknown",
        "compatibility": "unknown",
        "readOnly": true,
        "actionable": false,
        "destinationReserved": false,
        "restoreAuthority": false,
        "removalAuthority": false,
    });
    if relative.is_empty()
        || !refusal
            .is_some_and(|error| matches!(error.kind, ZipReceiptStale | ZipReceiptUnreadable))
    {
        return Ok(outcome);
    }
    let Some(selection) = OlderReview::explicit(action, incoming, installation) else {
        return Ok(outcome);
    };
    outcome["previewRequests"] = json!(1);
    match preview_reinstall(
        Path::new(selection.backup),
        Some(Path::new(selection.original)),
        Path::new(selection.sibling),
        SaveChoice::Relative(selection.relative),
        Some(selection.backup_digest),
        Some(selection.original_digest),
    ) {
        Ok(native) => {
            if let Some(evidence) = serde_json::to_value(native)
                .ok()
                .and_then(|value| selection.project(&value))
            {
                outcome["decision"] = json!("previewOnly");
                outcome["preview"] = evidence;
            }
        }
        Err(error) => outcome["previewRefusal"] = json!(error),
    }
    Ok(outcome)
}
