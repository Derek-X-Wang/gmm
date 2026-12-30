//! Shared literal game/save payload and collision checks for reinstall review.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use super::reinstall_archive::{Payload, VerifiedArchive};
use super::{archive, check_plain_zip, Result, Source, READ_LIMIT};

/// Preserve the original game's literal relative paths, including its outer
/// directory and normally filtered files. Every accepted file is read from
/// the checked held ZIP, bounded and CRC-checked before any staging.
pub(super) fn game_payload(source: &Source) -> Result<BTreeMap<String, Payload>> {
    game_payload_bytes(&source.bytes)
}

/// Read the same literal layout from a held, verified retained archive copy.
pub(super) fn game_payload_bytes(bytes: &[u8]) -> Result<BTreeMap<String, Payload>> {
    check_plain_zip(bytes)?;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    let mut entries = BTreeMap::new();
    let mut remaining = READ_LIMIT;
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let path = entry.name().trim_end_matches('/').to_owned();
        let directory = entry.is_dir();
        let size = entry.size();
        if size > remaining {
            return Err("game payload exceeds byte limit".into());
        }
        let mut bytes = Vec::new();
        Read::take(entry, size + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size {
            return Err("game ZIP entry byte count differs".into());
        }
        remaining -= size;
        for (slash, _) in path.match_indices('/') {
            entries
                .entry(path[..slash].to_owned())
                .or_insert(Payload::Directory);
        }
        let payload = if directory {
            Payload::Directory
        } else {
            Payload::File(bytes)
        };
        entries.insert(path, payload);
    }
    if !entries
        .values()
        .any(|payload| matches!(payload, Payload::File(_)))
    {
        return Err("the game archive has no files to install".into());
    }
    Ok(entries)
}

pub(super) fn combined_payload<'a>(
    game: &'a BTreeMap<String, Payload>,
    save: Option<(&str, &'a VerifiedArchive)>,
) -> Result<BTreeMap<String, &'a Payload>> {
    let mut entries: BTreeMap<_, _> = game
        .iter()
        .map(|(path, payload)| (path.clone(), payload))
        .collect();
    if let Some((destination, save)) = save {
        let lower = destination.to_ascii_lowercase();
        let prefix = format!("{lower}/");
        if game.keys().any(|path| {
            let path = path.to_ascii_lowercase();
            path == lower || path.starts_with(&prefix)
        }) {
            return Err("game ZIP already supplies the chosen save path; choose install without save to continue".into());
        }
        for (slash, _) in destination.match_indices('/') {
            let parent = &destination[..slash];
            if let Some(payload) = game.get(parent) {
                if *payload != Payload::Directory {
                    return Err("game ZIP supplies a file above the chosen save path".into());
                }
            } else {
                entries.insert(parent.to_owned(), &Payload::Directory);
            }
        }
        for (path, payload) in save.payload() {
            let path = if path == "save" {
                destination.to_owned()
            } else {
                format!(
                    "{destination}/{}",
                    path.strip_prefix("save/")
                        .ok_or("unexpected non-save payload")?
                )
            };
            if entries.insert(path, payload).is_some() {
                return Err("save destination collides with game payload".into());
            }
        }
    }
    // The combined inventory must fit the same limits as its disk readback.
    // Refuse case aliases also between implied ancestors and across packages.
    let mut budget = archive::Budget::default();
    let mut seen = BTreeSet::new();
    let mut remaining = READ_LIMIT;
    for (path, payload) in &entries {
        budget.charge(path)?;
        if !seen.insert(path.to_ascii_lowercase()) {
            return Err("game or save path has a case-insensitive collision".into());
        }
        if let Payload::File(bytes) = payload {
            remaining = remaining
                .checked_sub(bytes.len() as u64)
                .ok_or("combined payload exceeds byte limit")?;
        }
    }
    Ok(entries)
}
