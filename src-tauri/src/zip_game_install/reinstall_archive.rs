//! Read-only complement to the version-1 uninstall archive experiment.
//! Returns verified relative payload and destination requirements. The caller
//! must supply its own archive selection, local history, and destination proof.

use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use zip::ZipArchive;

use serde::{Deserialize, Serialize};

use super::archive;
use super::windows_files::{sha256_hex, READ_LIMIT};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MANIFEST: &str = "manifest.json";
// The writer's plain-ASCII paths cannot contain JSON escapes. Bound the
// remaining per-entry schema overhead (including the digest) before parsing.
const MANIFEST_LIMIT: u64 = (archive::MAX_PATH_BYTES + 160 * archive::MAX_ENTRIES + 1024) as u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    GameAndSave,
    SaveOnly,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub mode: Mode,
    pub game_root: Option<String>,
    pub save_root: Option<String>,
    pub entries: Vec<Entry>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    // Both absent for a directory, including an empty directory.
    pub bytes: Option<u64>,
    pub sha256: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Payload {
    Directory,
    File(Vec<u8>),
}

#[derive(Debug)]
pub struct VerifiedArchive {
    pub(super) manifest: Manifest,
    pub(super) digest: String,
    payload: BTreeMap<String, Payload>,
}

#[derive(Clone, Copy)]
#[allow(dead_code)] // Explicit local-history inputs belong to the separate reinstall experiment.
pub enum LocalSaveOrigin<'a> {
    InsideGame(&'a str),
    External,
}

/// Local history is supplied by the caller after its own identity checks. Its
/// digest must identify the exact selected archive. No local path is persisted
/// in the portable archive or returned as a writable destination.
#[derive(Clone, Copy)]
pub struct LocalHistory<'a> {
    pub archive_sha256: &'a str,
    pub origin: LocalSaveOrigin<'a>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Only the reinstall experiment supplies destination observations.
pub enum ExternalDestination {
    Unchosen,
    ProvenAbsent,
    OccupiedOrUncertain,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SaveNeed {
    NoSave,
    IncludedInGame(String),
    InsideGameFromHistory(String),
    ChooseSaveDestination,
    ChooseExternalDestination,
    ExternalNewOnly,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DestinationNeeds {
    /// True when this archive contains a game payload requiring a new root.
    /// Save-only archives cannot supply a game source.
    pub new_game: bool,
    pub save: SaveNeed,
}

fn relative(path: &str) -> Result<()> {
    archive::Budget::default().charge(path)?;
    for component in path.split('/') {
        archive::check_component(component)?;
    }
    Ok(())
}

fn directory(entry: &Entry) -> bool {
    entry.bytes.is_none() && entry.sha256.is_none()
}

fn under(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn inventory(manifest: &Manifest, remaining: u64) -> Result<BTreeMap<&str, &Entry>> {
    if manifest.version != 1 {
        return Err("unsupported archive version".into());
    }
    match (
        manifest.mode,
        manifest.game_root.as_deref(),
        manifest.save_root.as_deref(),
    ) {
        (Mode::GameAndSave, Some("game"), None | Some("save")) => {}
        (Mode::GameAndSave, Some("game"), Some(save)) if save.starts_with("game/") => {
            relative(save)?
        }
        (Mode::SaveOnly, None, Some("save")) => {}
        _ => return Err("invalid archive mode or roots".into()),
    }
    if manifest.entries.len() >= archive::MAX_ENTRIES {
        return Err("too many manifest entries".into());
    }
    let mut expected = BTreeMap::new();
    let mut budget = archive::Budget::default();
    let mut bytes = 0u64;
    let mut previous: Option<&str> = None;
    for entry in &manifest.entries {
        let path = entry.path.as_str();
        relative(path)?;
        budget.charge(path)?;
        if previous.is_some_and(|before| before >= path) {
            return Err("manifest entries are not in unique writer order".into());
        }
        previous = Some(path);
        if !manifest
            .game_root
            .as_deref()
            .is_some_and(|root| under(path, root))
            && !manifest
                .save_root
                .as_deref()
                .is_some_and(|root| under(path, root))
        {
            return Err("entry outside manifest payload roots".into());
        }
        match (entry.bytes, entry.sha256.as_deref()) {
            (None, None) => {}
            (Some(size), Some(digest))
                if digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
            {
                bytes = bytes
                    .checked_add(size)
                    .filter(|total| *total <= remaining)
                    .ok_or("manifest payload exceeds byte limit")?;
            }
            _ => return Err("invalid manifest entry kind or digest".into()),
        }
        expected.insert(path, entry);
    }
    for root in [manifest.game_root.as_deref(), manifest.save_root.as_deref()]
        .into_iter()
        .flatten()
    {
        if !expected.get(root).is_some_and(|entry| directory(entry)) {
            return Err("manifest root directory missing".into());
        }
    }
    for path in expected.keys() {
        if let Some((parent, _)) = path.rsplit_once('/') {
            if !expected.get(parent).is_some_and(|entry| directory(entry)) {
                return Err("manifest parent directory missing".into());
            }
        }
    }
    Ok(expected)
}

fn read_exact_entry(entry: impl Read, expected: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    entry.take(expected + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != expected {
        return Err("archive entry byte count differs".into());
    }
    Ok(bytes)
}

/// Independent verification of the exact manifest and payload representation
/// the writer produces. A manifest digest checks consistency, not provenance.
pub fn read(bytes: &[u8]) -> Result<VerifiedArchive> {
    if bytes.len() as u64 > READ_LIMIT {
        return Err("archive exceeds read limit".into());
    }
    archive::check(bytes)?;
    let mut zip = ZipArchive::new(Cursor::new(bytes))?;
    let manifest_file = zip.by_name(MANIFEST)?;
    let size = manifest_file.size();
    if manifest_file.is_dir() || size > MANIFEST_LIMIT {
        return Err("invalid manifest entry size or kind".into());
    }
    let raw_manifest = read_exact_entry(manifest_file, size)?;
    let manifest: Manifest = serde_json::from_slice(&raw_manifest)?;
    // Enforce the exact writer schema, including explicit nulls, every field,
    // ordering and no unknown fields or trailing data. This is v1-only.
    if serde_json::to_vec(&manifest)? != raw_manifest {
        return Err("manifest differs from version-1 writer schema".into());
    }
    let expected = inventory(&manifest, READ_LIMIT - size)?;
    if zip.len() != expected.len() + 1 {
        return Err("archive inventory length differs".into());
    }
    let mut payload = BTreeMap::new();
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        if entry.name() == MANIFEST {
            continue;
        }
        let path = entry.name().trim_end_matches('/').to_owned();
        let record = expected
            .get(path.as_str())
            .ok_or("unexpected archive payload path")?;
        let content = if directory(record) {
            if !entry.is_dir() || entry.size() != 0 {
                return Err("archive directory kind differs".into());
            }
            read_exact_entry(entry, 0)?;
            Payload::Directory
        } else {
            let size = record.bytes.ok_or("missing manifest size")?;
            if entry.is_dir() || entry.size() != size {
                return Err("archive file kind or size differs".into());
            }
            let data = read_exact_entry(entry, size)?;
            if record.sha256.as_deref() != Some(sha256_hex(&data).as_str()) {
                return Err("archive file digest differs".into());
            }
            Payload::File(data)
        };
        if payload.insert(path, content).is_some() {
            return Err("duplicate payload entry".into());
        }
    }
    if payload.len() != expected.len() {
        return Err("archive payload missing entries".into());
    }
    Ok(VerifiedArchive {
        manifest,
        digest: sha256_hex(bytes),
        payload,
    })
}

/// A remembered archive must still be present and match its caller-held pin.
/// A failure here must be surfaced as a new explicit selection, never a
/// fallback to an original game ZIP or an implicit fresh install.
#[allow(dead_code)] // A saved selection is checked by the separate reinstall experiment.
pub fn read_saved(
    expected_sha256: Option<&str>,
    bytes: Option<&[u8]>,
    history: Option<LocalHistory<'_>>,
    external: ExternalDestination,
) -> Result<(VerifiedArchive, DestinationNeeds)> {
    let expected = expected_sha256.ok_or("no saved archive selection")?;
    let bytes = bytes.ok_or("saved archive is absent")?;
    if bytes.len() as u64 > READ_LIMIT || sha256_hex(bytes) != expected {
        return Err("saved archive differs from selected archive".into());
    }
    let archive = read(bytes)?;
    let needs = archive.destination_needs(history, external)?;
    Ok((archive, needs))
}

impl VerifiedArchive {
    pub fn payload(&self) -> &BTreeMap<String, Payload> {
        &self.payload
    }

    pub fn destination_needs(
        &self,
        history: Option<LocalHistory<'_>>,
        external: ExternalDestination,
    ) -> Result<DestinationNeeds> {
        let external_need = || -> Result<SaveNeed> {
            match external {
                ExternalDestination::Unchosen => Ok(SaveNeed::ChooseExternalDestination),
                ExternalDestination::ProvenAbsent => Ok(SaveNeed::ExternalNewOnly),
                ExternalDestination::OccupiedOrUncertain => {
                    Err("external save destination is occupied or uncertain".into())
                }
            }
        };
        let save = match (self.manifest.mode, self.manifest.save_root.as_deref()) {
            (Mode::GameAndSave, None) => SaveNeed::NoSave,
            (Mode::GameAndSave, Some("save")) => external_need()?,
            (Mode::GameAndSave, Some(path)) => SaveNeed::IncludedInGame(
                path.strip_prefix("game/")
                    .ok_or("invalid in-game root")?
                    .to_owned(),
            ),
            (Mode::SaveOnly, _) => match history
                .filter(|record| record.archive_sha256 == self.digest)
                .map(|record| record.origin)
            {
                Some(LocalSaveOrigin::InsideGame(path)) => {
                    relative(&format!("game/{path}"))?;
                    SaveNeed::InsideGameFromHistory(path.to_owned())
                }
                Some(LocalSaveOrigin::External) => external_need()?,
                None => {
                    if external == ExternalDestination::OccupiedOrUncertain {
                        return Err("external save destination is occupied or uncertain".into());
                    }
                    SaveNeed::ChooseSaveDestination
                }
            },
        };
        Ok(DestinationNeeds {
            new_game: self.manifest.mode == Mode::GameAndSave,
            save,
        })
    }
}
