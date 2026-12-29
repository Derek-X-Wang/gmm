//! Recorded completion and fresh, held archive verification are separate facts.
//! A completion is historical evidence and carries no uninstall authority.

use super::*;
use crate::reinstall_archive::{
    self, ExternalDestination, LocalHistory, LocalSaveOrigin, SaveNeed, VerifiedArchive,
};
use crate::uninstall_guard::open_file;
use serde::de::DeserializeOwned;

pub(super) struct Completed {
    pub(super) record: PendingReceipt,
    pub(super) operation: Ulid,
    pub(super) pending: Fingerprint,
    pub(super) completion: Fingerprint,
    pub(super) _pins: (File, File),
}

// The supported version-1 writer had no completion contract. Recognize its
// exact schema only to exclude historical records from the default decision.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)] // Parse all legacy fields to recognize the schema; never use them as authority.
struct LegacyReceipt {
    version: u32,
    operation: String,
    installation: Fingerprint,
    root: FileIdentity,
    content: FileIdentity,
    original: Fingerprint,
    mode: Mode,
    save: Save,
    archive_name: String,
    archive: Fingerprint,
}

fn record_bytes(output: &AnchoredDir, name: &str) -> Result<(Vec<u8>, Fingerprint, File)> {
    let file = open_file(output, name)?;
    // The writer's fixed-size identities, digests and bounded relative paths
    // need much less than the archive's payload read budget.
    if file.metadata()?.len() > 16 * 1024 {
        return Err("history receipt exceeds its size limit".into());
    }
    let (fingerprint, bytes) = read_open_regular(&file)?;
    Ok((bytes, fingerprint, file))
}

fn record<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<T> {
    let parsed: T = serde_json::from_slice(bytes)?;
    if serde_json::to_vec(&parsed)? != bytes {
        return Err("history differs from the writer schema".into());
    }
    Ok(parsed)
}

pub(super) fn pending(
    output: &AnchoredDir,
    operation: Ulid,
) -> Result<Option<(PendingReceipt, Fingerprint, File)>> {
    let (bytes, fingerprint, file) = record_bytes(output, &format!("prepare-{operation}.json"))?;
    if serde_json::from_slice::<LegacyReceipt>(&bytes)
        .is_ok_and(|legacy| legacy.version == 1 && legacy.operation == operation.to_string())
    {
        return Ok(None);
    }
    let pending: PendingReceipt = record(&bytes)?;
    if pending.version != 2 || pending.completed || pending.operation != operation.to_string() {
        return Err("unknown pending history schema or operation".into());
    }
    Ok(Some((pending, fingerprint, file)))
}

pub(super) fn completed(
    output: &AnchoredDir,
    operation: Ulid,
    pending: &PendingReceipt,
    pending_pin: &Fingerprint,
) -> Result<(Fingerprint, File)> {
    if !output.is_proven_absent(&format!("stage-complete-{operation}.json"))? {
        return Err("completion publication is uncertain".into());
    }
    let (bytes, completion_pin, completion_file) =
        record_bytes(output, &format!("complete-{operation}.json"))?;
    let completion: CompletionReceipt = record(&bytes)?;
    if completion.version != 2
        || !completion.completed
        || completion.operation != operation.to_string()
        || completion.pending != *pending_pin
    {
        return Err("completion does not bind an exact version-2 pending receipt".into());
    }
    archive::check_component(&pending.archive_name)?;
    if !pending.archive_name.ends_with(".zip") {
        return Err("completion does not name a ZIP".into());
    }
    Ok((completion_pin, completion_file))
}

pub(super) fn recorded_selection(save: &Save) -> bool {
    let path = match save {
        Save::Inside { path, .. } if path.starts_with("game/") => path,
        Save::Outside { path, .. } if path == "external" || path.starts_with("external/") => path,
        _ => return false,
    };
    archive::Budget::default().charge(path).is_ok()
        && path
            .split('/')
            .all(|part| archive::check_component(part).is_ok())
}

/// Reopen the exact previously recorded ZIP, pin it against writes or replacement,
/// and independently check the manifest and payload against the recorded mode/scope.
pub(super) fn verified_archive(
    output: &AnchoredDir,
    item: &Completed,
) -> Result<(File, Vec<u8>, VerifiedArchive)> {
    let record = &item.record;
    let file = open_file(output, &record.archive_name)?;
    let (actual, bytes) = read_open_regular(&file)?;
    if actual != record.archive {
        return Err("archive identity or bytes differ from completion".into());
    }
    let (history, expected) = match (&record.mode, &record.save) {
        (Mode::GameAndSave, Save::ConfirmedNone) => (None, SaveNeed::NoSave),
        (Mode::GameAndSave, Save::Inside { path, .. }) => {
            let relative = path
                .strip_prefix("game/")
                .ok_or("missing in-game save scope")?;
            (None, SaveNeed::IncludedInGame(relative.to_owned()))
        }
        (Mode::GameAndSave, Save::Outside { .. }) => (None, SaveNeed::ChooseExternalDestination),
        (Mode::SaveOnly, Save::Inside { path, .. }) => {
            let relative = path
                .strip_prefix("game/")
                .ok_or("missing in-game save scope")?;
            (
                Some(LocalSaveOrigin::InsideGame(relative)),
                SaveNeed::InsideGameFromHistory(relative.to_owned()),
            )
        }
        (Mode::SaveOnly, Save::Outside { .. }) => (
            Some(LocalSaveOrigin::External),
            SaveNeed::ChooseExternalDestination,
        ),
        _ => return Err("completion has no confirmed save scope".into()),
    };
    let (verified, needs) = reinstall_archive::read_saved(
        Some(&record.archive.sha256),
        Some(&bytes),
        history.map(|origin| LocalHistory {
            archive_sha256: &record.archive.sha256,
            origin,
        }),
        ExternalDestination::Unchosen,
    )?;
    if needs.new_game != (record.mode == Mode::GameAndSave) || needs.save != expected {
        return Err("completed archive is not the recorded mode and save payload".into());
    }
    Ok((file, bytes, verified))
}
