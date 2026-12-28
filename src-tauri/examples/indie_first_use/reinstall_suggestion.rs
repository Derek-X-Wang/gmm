//! Historical suggestion only. Reopen on every request; the result conveys
//! no authority to import or to skip confirmation. The caller must present
//! explicit skip and pass any accepted inside destination to the existing
//! separately confirmed reinstall plan.

use super::*;
use crate::reinstall_archive::{
    self, ExternalDestination, LocalHistory, LocalSaveOrigin, Payload, SaveNeed, VerifiedArchive,
};
use crate::uninstall_guard::{self, open_dir, open_file};
use serde::de::DeserializeOwned;

#[derive(Debug, PartialEq, Eq)]
pub enum Destination {
    /// Exact path below the fresh installation's content directory.
    InsideContent(String),
    /// The same selected private external tree was independently read back.
    ExistingExternal(String),
}

/// Evidence quality for the independently verified candidate. The flags are
/// path-free and can both be true. A caller may offer a flagged candidate for
/// explicit selection, but must not preselect it as the latest save.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HistoryStatus {
    /// A matching completed save-only receipt has a later recorded operation
    /// time, but its archive could not be independently verified.
    pub newer_unavailable: bool,
    /// Relevant incomplete evidence, conflicting scope, tied recorded times,
    /// or unreadable metadata prevent a confident default.
    pub ordering_uncertain: bool,
}

impl HistoryStatus {
    pub fn permits_default(&self) -> bool {
        !self.newer_unavailable && !self.ordering_uncertain
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub operation: String,
    pub archive_name: String,
    pub archive: Fingerprint,
    pub destination: Destination,
    pub history: HistoryStatus,
    pending: Fingerprint,
    completion: Fingerprint,
}

struct Completed {
    record: PendingReceipt,
    operation: Ulid,
    pending: Fingerprint,
    completion: Fingerprint,
    _pins: (File, File),
}

// The supported version-1 writer had no completion contract. Recognize its
// exact schema only to exclude historical records from the default decision.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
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

fn pending(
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

fn completed(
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

fn history_operation(name: &str) -> Option<Ulid> {
    let token = name
        .strip_prefix("prepare-")
        .or_else(|| name.strip_prefix("complete-"))
        .or_else(|| name.strip_prefix("stage-complete-"))?
        .strip_suffix(".json")?;
    let operation = Ulid::from_string(token).ok()?;
    (operation.to_string() == token).then_some(operation)
}

fn names(output: &AnchoredDir) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(&output.path)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| "non-Unicode history name")?;
        if names.len() >= archive::MAX_PATHS {
            return Err("history inventory exceeds the limit".into());
        }
        names.insert(name);
    }
    Ok(names)
}

fn recorded_selection(save: &Save) -> bool {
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

fn verified_save(output: &AnchoredDir, item: &Completed) -> Result<(File, VerifiedArchive)> {
    let record = &item.record;
    let file = open_file(output, &record.archive_name)?;
    let (actual, bytes) = read_open_regular(&file)?;
    if actual != record.archive {
        return Err("archive identity or bytes differ from completion".into());
    }
    let (origin, expected) = match &record.save {
        Save::Inside { path, .. } => {
            let relative = path
                .strip_prefix("game/")
                .ok_or("missing in-game save scope")?;
            (
                LocalSaveOrigin::InsideGame(relative),
                SaveNeed::InsideGameFromHistory(relative.to_owned()),
            )
        }
        Save::Outside { .. } => (
            LocalSaveOrigin::External,
            SaveNeed::ChooseExternalDestination,
        ),
        _ => return Err("save-only completion has no selected save".into()),
    };
    let (verified, needs) = reinstall_archive::read_saved(
        Some(&record.archive.sha256),
        Some(&bytes),
        Some(LocalHistory {
            archive_sha256: &record.archive.sha256,
            origin,
        }),
        ExternalDestination::Unchosen,
    )?;
    if needs.new_game || needs.save != expected {
        return Err("completed archive is not the recorded save-only payload".into());
    }
    Ok((file, verified))
}

/// Read a suggestion for this exact ordinary installation and selected original
/// game source. None means no eligible completed save-only history. Errors
/// mean evidence is unavailable or ambiguous; both outcomes offer explicit
/// skip/manual selection. Ordering uses the operation's recorded ULID time,
/// never its random suffix (nor a ZIP name or file modification time).
/// A returned candidate is independently verified, but its history status
/// must permit a default before the caller preselects it. The caller must
/// rerun this read before using a previous suggestion, including its status. A
/// cooperating owner must keep history stable during the read; this reader
/// does not create a lock, assert idle, or grant restore authority.
pub fn suggest(installation: &Path, original_game: &Path) -> Result<Option<Suggestion>> {
    let install = Installed::open(installation)?;
    if install.record.gmm_archive_v1.is_some() || install.record.save_import.is_some() {
        return Err("no ordinary original-game installation receipt".into());
    }
    let mut game = Source::open(original_game)?;
    uninstall_guard::online(&game.file)?;
    let root = &install.root.dir;
    uninstall_guard::online(&root.handle)?;
    let content = open_dir(root, CONTENT)?;
    let original_file = open_file(root, ARCHIVE)?;
    let (original, original_bytes) = read_open_regular(&original_file)?;
    if content.identity != install.record.content
        || game.path != install.record.source_path
        || game.identity != install.record.source
        || original.sha256 != install.record.archive_sha256
        || original_bytes != game.bytes
    {
        return Err(
            "installation content or exact original game source/copy evidence differs".into(),
        );
    }
    let game_payload = super::super::save_only::game_payload(&game)?;
    let output = open_dir(root, "archives")?;
    let initial_names = names(&output)?;
    let operations: BTreeSet<_> = initial_names
        .iter()
        .filter_map(|name| history_operation(name))
        .collect();
    let mut history = HistoryStatus::default();
    let mut records = Vec::new();
    let mut incomplete = Vec::new();
    for operation in operations {
        let (record, pending_pin, pending_file) = match pending(&output, operation) {
            Ok(Some(evidence)) => evidence,
            Ok(None) => continue, // Known legacy history.
            Err(_) => {
                // A receipt name alone cannot establish scope or precedence.
                history.ordering_uncertain = true;
                continue;
            }
        };
        if record.installation != install.receipt
            || record.root != root.identity
            || record.content != content.identity
            || record.original != original
            || record.output != output.identity
        {
            continue;
        }
        match completed(&output, operation, &record, &pending_pin) {
            Ok((completion, completion_file)) => records.push(Completed {
                record,
                operation,
                pending: pending_pin,
                completion,
                _pins: (pending_file, completion_file),
            }),
            Err(_) if record.mode == Mode::SaveOnly => {
                // The pending record establishes a matching attempt, but
                // there is no proof of its completed publication.
                incomplete.push((operation, record.save, pending_file));
            }
            Err(_) => {} // Known non-save-only history.
        }
    }

    let mut seen_names = BTreeSet::new();
    let mut seen_identities = Vec::new();
    let mut latest: Option<(&Completed, VerifiedArchive)> = None;
    let mut archive_pins = Vec::new();
    let mut tied = false;
    let mut rejected = Vec::new();
    for item in &records {
        let record = &item.record;
        if !seen_names.insert(record.archive_name.to_ascii_lowercase())
            || seen_identities.contains(&record.archive.identity)
        {
            return Err("conflicting completed archive identities or names".into());
        }
        seen_identities.push(record.archive.identity);
        if record.mode != Mode::SaveOnly {
            continue;
        }
        let Ok((pin, verified)) = verified_save(&output, item) else {
            rejected.push(item);
            continue;
        };
        archive_pins.push(pin);
        if let Some((previous, _)) = &latest {
            if previous.record.save != record.save {
                return Err("completed save-only history has conflicting save selections".into());
            }
            let previous_time = previous.operation.timestamp_ms();
            let time = item.operation.timestamp_ms();
            if time <= previous_time {
                tied |= time == previous_time;
                continue;
            }
        }
        latest = Some((item, verified));
        tied = false;
    }
    if tied {
        return Err("latest operation time is ambiguous; no durable completion sequence".into());
    }
    let Some((item, verified)) = latest else {
        return Ok(None);
    };
    let selected_time = item.operation.timestamp_ms();
    for skipped in rejected {
        let time = skipped.operation.timestamp_ms();
        // A completed, matching save-only operation establishes recorded
        // precedence even when its archive is missing or fails verification.
        // Unknown save selection metadata is only uncertainty.
        if recorded_selection(&skipped.record.save) {
            history.newer_unavailable |= time > selected_time;
        }
        history.ordering_uncertain |=
            time == selected_time || skipped.record.save != item.record.save;
    }
    for (operation, save, _pin) in &incomplete {
        history.ordering_uncertain |=
            operation.timestamp_ms() >= selected_time || *save != item.record.save;
    }
    let destination = match &item.record.save {
        Save::Inside { path, .. } => {
            let relative = path
                .strip_prefix("game/")
                .ok_or("missing in-game save scope")?;
            if confirmed_save(root, Scope::Selected(&format!("content/{relative}")))?
                != item.record.save
            {
                return Err("selected in-game directory identity changed".into());
            }
            // The ordinary importer can flatten a wrapper directory and drop
            // files. Reinstall preserves literal ZIP paths. A captured path
            // below extracted content is only transferable when those layouts
            // agree; the durable receipt does not map between them.
            let (directories, files) = plan(original_game)?;
            if !directories.iter().eq(game_payload
                .iter()
                .filter_map(|(path, entry)| matches!(entry, Payload::Directory).then_some(path)))
                || !files.iter().eq(game_payload
                    .iter()
                    .filter_map(|(path, entry)| matches!(entry, Payload::File(_)).then_some(path)))
            {
                return Err("original extraction and literal reinstall layouts differ; no durable save path mapping".into());
            }
            // Apply exactly the existing reinstall plan's collision and budget checks.
            super::super::save_only::combined_payload(&game_payload, Some((relative, &verified)))?;
            Destination::InsideContent(relative.to_owned())
        }
        Save::Outside { path, identity } => {
            if !uninstall_guard::external_save_matches(root, path, *identity, verified.payload())
                .map_err(|_| "current external save identity or payload is unknown")?
            {
                return Err("current external save payload is unknown; no import suggested".into());
            }
            Destination::ExistingExternal(path.clone())
        }
        _ => return Err("no confirmed save scope".into()),
    };
    game.check_unchanged()?;
    if names(&output)? != initial_names {
        return Err("archive history changed during suggestion".into());
    }
    Ok(Some(Suggestion {
        operation: item.record.operation.clone(),
        archive_name: item.record.archive_name.clone(),
        archive: item.record.archive.clone(),
        destination,
        history,
        pending: item.pending.clone(),
        completion: item.completion.clone(),
    }))
}
