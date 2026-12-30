//! Read-only, operation-local experiment. The integration adapter must hold
//! the current installation/session authority through pending recording and completion
//! and supply the writer's successful stage observation from this operation.
//! The normal install adapter can run only under a truthful session fence.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Seek as _;
use std::path::Path;

use crate::reinstall_archive::{self, ExternalDestination, Payload, SaveNeed};
use crate::uninstall_archive::{self, Layout, Mode, SaveSelection};
use crate::windows_files::{
    directory_identity, normalized_handle_path, read_open_regular, AnchoredDir, FileIdentity,
    Fingerprint, READ_LIMIT,
};
use crate::{archive, private};
use serde::{Deserialize, Serialize};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Caller-confirmed scope. The path is relative to the owned fixture root,
/// with an exact directory identity from the current save selection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Save {
    Unknown,
    ConfirmedNone,
    Inside {
        path: String,
        identity: FileIdentity,
    },
    Outside {
        path: String,
        identity: FileIdentity,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Production has no session provider yet.
pub enum Session {
    Idle(u64),
    Pending,
    Running,
    Unverified,
}

/// Supplied by the current authority, rather than inferred from a ZIP or a
/// path discovered on disk. The idle generation changes across sessions and
/// installation/selection changes, even if all paths later match again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Current {
    pub owner: FileIdentity,
    pub game: FileIdentity,
    pub original: Fingerprint,
    pub session: Session,
    pub save: Save,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SaveScope {
    ConfirmedNone,
    InsideGame,
    OutsideGamePreserved,
}

/// Historical observation only. No path, handle, or deletion authority.
#[derive(Debug, PartialEq, Eq)]
pub enum Observation {
    GameAndSaveArchive(SaveScope),
    SavesOnlyArchive(SaveScope),
}

pub(crate) use crate::windows_files::online;

pub(crate) fn open_dir(parent: &AnchoredDir, name: &str) -> Result<AnchoredDir> {
    archive::check_component(name)?;
    let dir = private::open_directory(parent, name)?;
    online(&dir.handle)?;
    Ok(dir)
}

pub(crate) fn open_file(parent: &AnchoredDir, name: &str) -> Result<File> {
    archive::check_component(name)?;
    let file = private::open_file(parent, name)?;
    online(&file)?;
    if Path::new(&normalized_handle_path(&file)?) != parent.path.join(name) {
        return Err("file spelling differs".into());
    }
    Ok(file)
}

#[derive(Debug, PartialEq, Eq)]
struct Node {
    identity: FileIdentity,
    payload: Payload,
}

#[derive(Default)]
struct Snapshot {
    nodes: BTreeMap<String, Node>,
    ancestors: Vec<FileIdentity>,
    dirs: Vec<AnchoredDir>,
    files: Vec<File>,
    budget: archive::Budget,
    bytes: u64,
}

impl Snapshot {
    fn insert(&mut self, path: String, node: Node) -> Result<()> {
        self.budget.charge(&path)?;
        if self.nodes.len() >= archive::MAX_ENTRIES - 1 || self.nodes.insert(path, node).is_some() {
            return Err("source inventory exceeds the limit or repeats a path".into());
        }
        Ok(())
    }

    fn collect(&mut self, dir: AnchoredDir, path: &str, private_source: bool) -> Result<()> {
        self.insert(
            path.to_owned(),
            Node {
                identity: dir.identity,
                payload: Payload::Directory,
            },
        )?;
        for entry in fs::read_dir(&dir.path)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or("non-Unicode source name")?;
            let path = format!("{path}/{name}");
            if entry.file_type()?.is_dir() {
                let child = uninstall_archive::source_dir(&dir, name, private_source)?;
                online(&child.handle)?;
                self.collect(child, &path, private_source)?;
            } else {
                let file = uninstall_archive::source_file(&dir, name, private_source)?;
                online(&file)?;
                if file.metadata()?.len() > READ_LIMIT - self.bytes {
                    return Err("source bytes exceed the limit".into());
                }
                let (fingerprint, bytes) = read_open_regular(&file)?;
                self.bytes += bytes.len() as u64;
                if self.bytes > READ_LIMIT {
                    return Err("source bytes exceed the limit".into());
                }
                self.insert(
                    path,
                    Node {
                        identity: fingerprint.identity,
                        payload: Payload::File(bytes),
                    },
                )?;
                self.files.push(file);
            }
        }
        self.dirs.push(dir);
        Ok(())
    }

    fn selected_external(
        &mut self,
        root: &AnchoredDir,
        path: &str,
        identity: FileIdentity,
    ) -> Result<()> {
        archive::Budget::default().charge(path)?;
        let mut parts = path.split('/');
        if parts.next() != Some("external") {
            return Err("save scope is not outside the game".into());
        }
        let mut dir = open_dir(root, "external")?;
        for name in parts {
            let child = open_dir(&dir, name)?;
            self.ancestors.push(dir.identity);
            self.dirs.push(dir);
            dir = child;
        }
        if dir.identity != identity {
            return Err("selected external save identity differs".into());
        }
        self.collect(dir, path, true)
    }
}

/// A historical external selection is still present only when its exact
/// directory identity and current payload can be independently read back.
#[allow(dead_code)] // Only the isolated reinstall suggestion consumes this.
pub(crate) fn external_save_matches(
    root: &AnchoredDir,
    path: &str,
    identity: FileIdentity,
    payload: &BTreeMap<String, Payload>,
) -> Result<bool> {
    let mut current = Snapshot::default();
    current.selected_external(root, path, identity)?;
    Ok(current.nodes.len() == payload.len()
        && payload
            .values()
            .any(|node| matches!(node, Payload::File(_)))
        && current.nodes.iter().all(|(name, node)| {
            name.strip_prefix(path)
                .is_some_and(|suffix| payload.get(&format!("save{suffix}")) == Some(&node.payload))
        }))
}

struct Live {
    original: Vec<u8>,
    _original_file: File,
    snapshot: Snapshot,
    output: AnchoredDir,
}

fn open_output(root: &AnchoredDir, selected: Option<&AnchoredDir>) -> Result<AnchoredDir> {
    let Some(selected) = selected else {
        return open_dir(root, "archives");
    };
    let reopened = AnchoredDir::open(&selected.path)?;
    if reopened.identity != selected.identity || reopened.canonical != selected.canonical {
        return Err("selected archive directory changed".into());
    }
    private::verify(&reopened)?;
    online(&reopened.handle)?;
    Ok(reopened)
}

fn live(
    root: &AnchoredDir,
    layout: Layout,
    current: &Current,
    selected_output: Option<&AnchoredDir>,
) -> Result<Live> {
    if !matches!(current.session, Session::Idle(_))
        || current.owner != root.identity
        || directory_identity(&root.handle)? != root.identity
        || normalized_handle_path(&root.handle)? != root.canonical
    {
        return Err("current owned idle installation is unverified".into());
    }
    private::verify(root)?;
    online(&root.handle)?;
    let game = open_dir(root, layout.game())?;
    if game.identity != current.game {
        return Err("current game identity differs".into());
    }
    let original_file = open_file(root, layout.original())?;
    let (fingerprint, original) = read_open_regular(&original_file)?;
    if fingerprint != current.original {
        return Err("original ZIP identity or bytes differ".into());
    }
    let mut snapshot = Snapshot::default();
    snapshot.collect(game, "game", layout.private_children(true))?;
    match &current.save {
        Save::Unknown => return Err("save selection is unknown".into()),
        Save::ConfirmedNone => {}
        Save::Inside { path, identity } => {
            if !path.starts_with("game/")
                || !snapshot.nodes.get(path).is_some_and(|node| {
                    node.identity == *identity && node.payload == Payload::Directory
                })
            {
                return Err("selected in-game save identity or scope differs".into());
            }
        }
        Save::Outside { path, identity } => snapshot.selected_external(root, path, *identity)?,
    }
    Ok(Live {
        original,
        _original_file: original_file,
        snapshot,
        output: open_output(root, selected_output)?,
    })
}

struct Capture {
    original: Vec<u8>,
    nodes: BTreeMap<String, Node>,
    ancestors: Vec<FileIdentity>,
    output: FileIdentity,
    prior_names: BTreeSet<String>,
}

struct Stage {
    fingerprint: Fingerprint,
    bytes: Vec<u8>,
}

/// A single capture and its single publication. No public constructor for
/// its evidence, and recording consumes it even when validation fails.
pub struct Operation<'a> {
    root: &'a AnchoredDir,
    layout: Layout,
    current: Current,
    mode: Mode,
    name: String,
    capture: Capture,
    stage: Option<Stage>,
    selected_output: Option<&'a AnchoredDir>,
}

impl<'a> Operation<'a> {
    #[allow(dead_code)] // Standalone generated fixture entry point.
    pub fn begin(
        root: &'a AnchoredDir,
        current: Current,
        mode: Option<Mode>,
        name: &str,
    ) -> Result<Self> {
        Self::begin_in(root, Layout::Fixture, current, mode, name)
    }

    pub fn begin_in(
        root: &'a AnchoredDir,
        layout: Layout,
        current: Current,
        mode: Option<Mode>,
        name: &str,
    ) -> Result<Self> {
        Self::begin_at(root, layout, current, mode, name, None)
    }

    pub(crate) fn begin_at(
        root: &'a AnchoredDir,
        layout: Layout,
        current: Current,
        mode: Option<Mode>,
        name: &str,
        selected_output: Option<&'a AnchoredDir>,
    ) -> Result<Self> {
        let mode = mode.ok_or("archive mode is unconfirmed")?;
        if mode == Mode::SaveOnly && current.save == Save::ConfirmedNone {
            return Err("save-only requires a confirmed selected save".into());
        }
        archive::check_component(name)?;
        if !name.ends_with(".zip") {
            return Err("expected an explicit new ZIP name".into());
        }
        let live = live(root, layout, &current, selected_output)?;
        if !live.output.is_proven_absent(name)? {
            return Err("archive destination occupied".into());
        }
        let mut prior_names = BTreeSet::new();
        for entry in fs::read_dir(&live.output.path)? {
            let name = entry?
                .file_name()
                .into_string()
                .map_err(|_| "non-Unicode archive name")?;
            if prior_names.len() >= archive::MAX_PATHS {
                return Err("archive directory inventory exceeds the limit".into());
            }
            prior_names.insert(name.to_ascii_lowercase());
        }
        let capture = Capture {
            original: live.original,
            nodes: live.snapshot.nodes,
            ancestors: live.snapshot.ancestors,
            output: live.output.identity,
            prior_names,
        };
        Ok(Self {
            root,
            layout,
            current,
            mode,
            name: name.to_owned(),
            capture,
            stage: None,
            selected_output,
        })
    }

    /// Check the new stage from the writer's verified-stage callback. Its
    /// handle closes before the writer can publish it by identity-preserving
    /// rename. The adapter must propagate all writer failures.
    pub fn observe_stage(
        &mut self,
        mode: Mode,
        save: SaveSelection<'_>,
        output: &AnchoredDir,
        name: &str,
    ) -> Result<()> {
        // The adapter passes the actual selection supplied to this invocation
        // of the writer. Equal save bytes alone cannot establish its origin.
        let same_selection = match (&self.current.save, save) {
            (Save::ConfirmedNone, SaveSelection::NoSave) => true,
            (
                Save::Inside { path, .. } | Save::Outside { path, .. },
                SaveSelection::Selected(actual),
            ) => path == actual,
            _ => false,
        };
        if mode != self.mode || !same_selection {
            return Err("writer mode or selected save differs from capture".into());
        }
        let stage_id = name
            .strip_prefix("stage-")
            .ok_or("missing writer stage name")?;
        if !ulid::Ulid::from_string(stage_id).is_ok_and(|id| id.to_string() == stage_id) {
            return Err("invalid writer stage name".into());
        }
        let current_output = open_output(self.root, self.selected_output)?;
        if self.stage.is_some()
            || output.identity != self.capture.output
            || current_output.identity != output.identity
            || current_output.canonical != output.canonical
            || self
                .capture
                .prior_names
                .contains(&name.to_ascii_lowercase())
            || !output.is_proven_absent(&self.name)?
        {
            return Err("stage is not a new publication for this capture".into());
        }
        let file = open_file(output, name)?;
        let (fingerprint, bytes) = read_open_regular(&file)?;
        self.verify_archive(&bytes)?;
        self.compare_live(&live(
            self.root,
            self.layout,
            &self.current,
            self.selected_output,
        )?)?;
        self.stage = Some(Stage { fingerprint, bytes });
        Ok(())
    }

    fn verify_archive(&self, bytes: &[u8]) -> Result<()> {
        let verified = reinstall_archive::read(bytes)?;
        let needs = verified.destination_needs(None, ExternalDestination::Unchosen)?;
        let expected_save = match (&self.mode, &self.current.save) {
            (Mode::GameAndSave, Save::ConfirmedNone) => SaveNeed::NoSave,
            (Mode::GameAndSave, Save::Inside { path, .. }) => SaveNeed::IncludedInGame(
                path.strip_prefix("game/")
                    .ok_or("invalid save scope")?
                    .to_owned(),
            ),
            (Mode::GameAndSave, Save::Outside { .. }) => SaveNeed::ChooseExternalDestination,
            (Mode::SaveOnly, Save::Inside { .. } | Save::Outside { .. }) => {
                SaveNeed::ChooseSaveDestination
            }
            _ => return Err("invalid mode or save scope".into()),
        };
        if needs.new_game != (self.mode == Mode::GameAndSave) || needs.save != expected_save {
            return Err("archive mode or save root differs".into());
        }
        let mut count = 0;
        for (path, node) in &self.capture.nodes {
            let save_root = match &self.current.save {
                Save::Outside { path, .. } => Some(path),
                Save::Inside { path, .. } if self.mode == Mode::SaveOnly => Some(path),
                _ => None,
            };
            let archive_path = if self.mode == Mode::GameAndSave
                && (path == "game" || path.starts_with("game/"))
            {
                path.clone()
            } else if let Some(suffix) = save_root
                .and_then(|root| path.strip_prefix(root))
                .filter(|suffix| suffix.is_empty() || suffix.starts_with('/'))
            {
                format!("save{suffix}")
            } else {
                continue;
            };
            if verified.payload().get(&archive_path) != Some(&node.payload) {
                return Err("archive payload differs from operation capture".into());
            }
            count += 1;
        }
        if verified.payload().len() != count {
            return Err("archive inventory differs from operation capture".into());
        }
        Ok(())
    }

    fn compare_live(&self, live: &Live) -> Result<()> {
        if live.original != self.capture.original
            || live.snapshot.nodes != self.capture.nodes
            || live.snapshot.ancestors != self.capture.ancestors
            || live.output.identity != self.capture.output
        {
            return Err("live identities or bytes changed since capture".into());
        }
        Ok(())
    }

    /// Reobserve the exact live capture under the caller's retained fence.
    #[cfg(test)]
    #[allow(dead_code)] // The sealed generated composition consumes this.
    pub(crate) fn recheck(&self, current: Current) -> Result<()> {
        self.checked_live(current).map(drop)
    }

    #[cfg(test)]
    fn checked_live(&self, current: Current) -> Result<Live> {
        if current != self.current {
            return Err("current authority changed".into());
        }
        let live = live(self.root, self.layout, &current, self.selected_output)?;
        self.compare_live(&live)?;
        Ok(live)
    }

    #[cfg(test)]
    #[allow(dead_code)] // The sealed generated composition consumes this.
    pub(crate) fn with_completed_live(
        &self,
        current: Current,
        fingerprint: &Fingerprint,
        bytes: &[u8],
        finish: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let stage = self
            .stage
            .as_ref()
            .ok_or("missing operation stage evidence")?;
        if *fingerprint != stage.fingerprint || bytes != stage.bytes {
            return Err("completed archive differs from captured stage".into());
        }
        self.verify_archive(bytes)?;
        // The exact original ZIP and every listed source file are opened
        // read-share-only. Retain the handles from the successful comparison
        // itself through the continuation, including the synthetic sink.
        // Directory handles do not exclude creation of new children.
        let live = self.checked_live(current)?;
        let result = finish();
        drop(live);
        result
    }

    /// Reopen the final name under the captured output directory. Keep it and
    /// the live snapshots held through pending recording and completion. The authority
    /// adapter must report fresh state under the same session fence each time.
    #[allow(dead_code)] // Standalone observation-only regression tests.
    pub fn record(
        self,
        current: impl FnMut() -> Result<Current>,
        record: impl FnOnce(Observation),
    ) -> Result<()> {
        self.record_verified(
            current,
            |observation, _| Ok(observation),
            |observation, _| {
                record(observation);
                Ok(())
            },
        )
    }

    /// Prepare only incomplete evidence in `pending`. Publish completion in
    /// `complete`, which is called once, after all final checks, while the
    /// same archive and live handles and the caller's fence are still held.
    pub fn record_verified<T>(
        self,
        current: impl FnMut() -> Result<Current>,
        pending: impl FnOnce(Observation, &Fingerprint) -> Result<T>,
        complete: impl FnOnce(T, &Self) -> Result<()>,
    ) -> Result<()> {
        self.record_verified_then(current, pending, complete, |_, ()| Ok(()))
    }

    /// Continue the single consumed operation after closing every final file
    /// handle. The continuation borrows the original capture; it cannot renew
    /// it from serialized history or construct another operation.
    pub(crate) fn record_verified_then<T, U>(
        self,
        mut current: impl FnMut() -> Result<Current>,
        pending: impl FnOnce(Observation, &Fingerprint) -> Result<T>,
        complete: impl FnOnce(T, &Self) -> Result<U>,
        after_close: impl FnOnce(&Self, U) -> Result<()>,
    ) -> Result<()> {
        let stage = self
            .stage
            .as_ref()
            .ok_or("missing operation stage evidence")?;
        if current()? != self.current {
            return Err("current authority changed".into());
        }
        let first = live(self.root, self.layout, &self.current, self.selected_output)?;
        self.compare_live(&first)?;
        let mut file = open_file(&first.output, &self.name)?;
        let (fingerprint, bytes) = read_open_regular(&file)?;
        if fingerprint != stage.fingerprint || bytes != stage.bytes {
            return Err("final archive identity or bytes differ from stage".into());
        }
        self.verify_archive(&bytes)?;
        if current()? != self.current {
            return Err("current authority changed before recording".into());
        }
        let last = live(self.root, self.layout, &self.current, self.selected_output)?;
        self.compare_live(&last)?;
        file.rewind()?;
        let (fingerprint, bytes) = read_open_regular(&file)?;
        if fingerprint != stage.fingerprint
            || bytes != stage.bytes
            || Path::new(&normalized_handle_path(&file)?) != last.output.path.join(&self.name)
        {
            return Err("archive or current authority changed before recording".into());
        }
        let scope = match self.current.save {
            Save::ConfirmedNone => SaveScope::ConfirmedNone,
            Save::Inside { .. } => SaveScope::InsideGame,
            Save::Outside { .. } => SaveScope::OutsideGamePreserved,
            Save::Unknown => return Err("save selection is unknown".into()),
        };
        let pending = pending(
            match self.mode {
                Mode::GameAndSave => Observation::GameAndSaveArchive(scope),
                Mode::SaveOnly => Observation::SavesOnlyArchive(scope),
            },
            &fingerprint,
        )?;
        if current()? != self.current {
            return Err("current authority changed during recording".into());
        }
        self.compare_live(&live(
            self.root,
            self.layout,
            &self.current,
            self.selected_output,
        )?)?;
        // The exact archive remains held against writes and replacement until
        // recording and its readback complete. Verify it again on that handle.
        file.rewind()?;
        let (after, after_bytes) = read_open_regular(&file)?;
        if after != stage.fingerprint
            || after_bytes != stage.bytes
            || Path::new(&normalized_handle_path(&file)?) != last.output.path.join(&self.name)
        {
            return Err("archive changed during recording".into());
        }
        let result = complete(pending, &self)?;
        drop((file, first, last));
        after_close(&self, result)
    }
}
