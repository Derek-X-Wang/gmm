//! Read the current folder produced by a supported confirmed archive reinstall.
//! Archive choices are separate evidence and grant no session authority.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::archive_inspection::inspect_archive_held;
use super::common::{refuse_nested, split, Held, Tree, INSTALL_RECEIPT};
use super::receipt::{
    archive_game_entries, candidates, full_archive_save, receipt_failure, write_archive_file,
    ArchiveSave, Candidate, Installed, SaveImport, SAVE_ARCHIVE,
};
use super::reinstall_archive::{self, ExternalDestination, Mode, Payload};
use super::reinstall_layout::{combined_payload, game_payload_bytes};
use super::reinstall_preview::{
    full_reinstall_confirmation, paired_reinstall_confirmation, reinstall_names,
    FULL_REINSTALL_SCOPE, PAIRED_REINSTALL_SCOPE,
};
use super::windows_files::{
    normalized_handle_path, read_open_regular, AnchoredDir, FileIdentity, Fingerprint,
};
use super::{archive, private, reopen_error, sha256_hex, Result, ARCHIVE, CONTENT};
use crate::command_error::{CommandError, CommandResult};
use crate::core::error::SurfaceFailureKind::*;

/// A current consistency observation; deliberately distinct from the ordinary
/// InstallationView that is accepted by selection and Play.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveInstalledView {
    installation: PathBuf,
    install_id: String,
    recorded_source_path: String,
    archive_copy_path: PathBuf,
    archive_sha256: String,
    manifest_version: u32,
    scope: &'static str,
    content_directories: Vec<String>,
    content_files: Vec<String>,
    save_assessment: &'static str,
    save_destination_relative: Option<String>,
    candidates: Vec<String>,
    excluded_save_candidates: Vec<String>,
    selected: Option<String>,
}

/// Only the exact confirmed full-reinstall folder is supported. The original
/// backup path is recorded evidence and is never opened by this reader.
pub fn inspect_archive_installed(installation: &Path) -> CommandResult<ArchiveInstalledView> {
    read(installation)
        .map(|held| held.view)
        .map_err(reopen_error)
}

fn stale(message: &str) -> Box<dyn std::error::Error> {
    receipt_failure(ZipReceiptStale, message)
}

const CHOICE: &str = "zip-archive-selection-v1.json";
const CHOICE_SCOPE: &str = "fullGmmArchiveInitialSelectionV1";
const PAIRED_CHOICE: &str = "zip-paired-selection-v1.json";
const PAIRED_CHOICE_SCOPE: &str = "pairedGmmSaveOnlyInitialSelectionV1";

#[derive(Clone, Copy)]
enum ChoiceRoute {
    Full,
    Paired,
}

impl ChoiceRoute {
    fn record(self) -> (&'static str, &'static str) {
        match self {
            Self::Full => (CHOICE_SCOPE, CHOICE),
            Self::Paired => (PAIRED_CHOICE_SCOPE, PAIRED_CHOICE),
        }
    }
}

fn check_root(root: &AnchoredDir, route: ChoiceRoute) -> Result<bool> {
    let mut expected: BTreeSet<OsString> = [ARCHIVE, CONTENT, INSTALL_RECEIPT]
        .into_iter()
        .map(Into::into)
        .collect();
    if matches!(route, ChoiceRoute::Paired) {
        expected.insert(SAVE_ARCHIVE.into());
    }
    // Read one more entry than the largest permitted set. The paired route
    // has two retained ZIPs and may now also have its own choice record.
    let names = fs::read_dir(&root.path)?
        .take(expected.len() + 2)
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<BTreeSet<_>>>()?;
    let choice_name = OsString::from(route.record().1);
    let choice = names.contains(&choice_name);
    if choice {
        expected.insert(choice_name);
    }
    if names != expected {
        return Err(stale(match route {
            ChoiceRoute::Full => "the reinstated folder has missing or unexpected entries",
            ChoiceRoute::Paired => "the paired folder has missing or unexpected entries",
        }));
    }
    Ok(choice)
}

fn read_exact_file(parent: &AnchoredDir, name: &str) -> Result<(File, Fingerprint, Vec<u8>)> {
    let file = private::open_file(parent, name)?;
    if Path::new(&normalized_handle_path(&file)?) != parent.path.join(name) {
        return Err(stale("the evidence path spelling changed"));
    }
    let (fingerprint, bytes) = read_open_regular(&file)?;
    Ok((file, fingerprint, bytes))
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ArchiveChoice {
    scope: String,
    installation: Fingerprint,
    candidate: Candidate,
    confirmation_sha256: String,
}

struct HeldArchive<V> {
    view: V,
    evidence: HeldEvidence,
}

struct HeldRecord {
    _pin: File,
    fingerprint: Fingerprint,
    program: String,
}

/// Keep every checked object held through publication and the complete fresh
/// readback. A paired archive has an additional independently verified copy.
struct HeldEvidence {
    installation: PathBuf,
    eligible: Vec<String>,
    installed: Installed,
    _parent: Held,
    _content: AnchoredDir,
    tree: Tree,
    _archive_pin: File,
    archive: Fingerprint,
    save: Option<(File, Fingerprint)>,
    _attempt_pin: File,
    attempt: Fingerprint,
    choice: Option<HeldRecord>,
}

fn directory_identities(tree: &Tree) -> Vec<(&str, FileIdentity)> {
    let mut directories: Vec<_> = tree
        .held_directories
        .iter()
        .map(|dir| (dir.canonical.as_str(), dir.identity))
        .collect();
    directories.sort_unstable_by_key(|entry| entry.0);
    directories
}

impl HeldEvidence {
    fn route(&self) -> ChoiceRoute {
        if self.save.is_some() {
            ChoiceRoute::Paired
        } else {
            ChoiceRoute::Full
        }
    }

    fn choice_for(&self, program: &str) -> Result<ArchiveChoice> {
        if !self.eligible.iter().any(|path| path == program) {
            return Err(stale(
                "choose an exact eligible EXE outside the declared save subtree",
            ));
        }
        let candidate = self
            .installed
            .record
            .candidates
            .iter()
            .find(|candidate| candidate.path == program)
            .ok_or_else(|| stale("candidate evidence is missing"))?;
        let (scope, name) = self.route().record();
        // Preserve the existing full-archive digest exactly. Only the paired
        // scope adds the independently held save archive fingerprint.
        let bytes = match &self.save {
            None => serde_json::to_vec(&(
                scope,
                name,
                &self.installation,
                &self.installed.receipt,
                &self.archive,
                &self.attempt,
                directory_identities(&self.tree),
                &self.tree.files,
                candidate,
            ))?,
            Some((_, save)) => serde_json::to_vec(&(
                scope,
                name,
                &self.installation,
                &self.installed.receipt,
                &self.archive,
                save,
                &self.attempt,
                directory_identities(&self.tree),
                &self.tree.files,
                candidate,
            ))?,
        };
        Ok(ArchiveChoice {
            scope: scope.into(),
            installation: self.installed.receipt.clone(),
            candidate: candidate.clone(),
            confirmation_sha256: sha256_hex(&bytes),
        })
    }

    fn initial_choice(&self, program: &str) -> Result<ArchiveChoice> {
        if self.choice.is_some() {
            return Err(receipt_failure(
                ZipSelectionOccupied,
                "archive choice already recorded",
            ));
        }
        self.choice_for(program)
    }

    fn read_choice(&mut self, choice_present: bool) -> Result<Option<String>> {
        if choice_present {
            let (_, name) = self.route().record();
            let (pin, fingerprint, bytes) = read_exact_file(&self.installed.root.dir, name)?;
            let choice: ArchiveChoice = serde_json::from_slice(&bytes)
                .map_err(|error| receipt_failure(ZipReceiptMalformed, error))?;
            if choice != self.choice_for(&choice.candidate.path)?
                || serde_json::to_vec(&choice)? != bytes
            {
                return Err(stale(
                    "archive choice differs from the exact current evidence",
                ));
            }
            self.choice = Some(HeldRecord {
                _pin: pin,
                fingerprint,
                program: choice.candidate.path,
            });
        }
        if check_root(&self.installed.root.dir, self.route())? != choice_present {
            return Err(stale("archive choice changed during inspection"));
        }
        Ok(self.choice.as_ref().map(|choice| choice.program.clone()))
    }
}

// The exact writer schema includes absence of unused fields. This checks the
// current receipt, since no historical receipt fingerprint was persisted.
fn check_receipt_schema(installed: &Installed) -> Result<()> {
    if sha256_hex(&serde_json::to_vec(&installed.record)?) != installed.receipt.sha256 {
        return Err(receipt_failure(
            ZipReceiptMalformed,
            "receipt differs from the exact installation writer schema",
        ));
    }
    Ok(())
}

fn reviewed_parent(path: &Path, identity: FileIdentity, stage: &str) -> Result<Held> {
    let parent = Held::open(path)?;
    refuse_nested(&parent)?;
    if parent.dir.identity != identity || !parent.dir.is_proven_absent(stage)? {
        return Err(stale("the reviewed parent changed or a stage remains"));
    }
    Ok(parent)
}

struct LiteralInventory {
    directories: Vec<String>,
    files: Vec<String>,
    digests: Vec<String>,
}

impl LiteralInventory {
    fn from_entries(entries: BTreeMap<String, &Payload>) -> Result<Self> {
        let mut inventory = Self {
            directories: Vec::new(),
            files: Vec::new(),
            digests: Vec::new(),
        };
        for (path, payload) in entries {
            match payload {
                Payload::Directory => inventory.directories.push(path),
                Payload::File(bytes) => {
                    inventory.files.push(path);
                    inventory.digests.push(sha256_hex(bytes));
                }
            }
        }
        if inventory.files.is_empty() {
            return Err(stale("the verified game layout contains no files"));
        }
        Ok(inventory)
    }

    fn hold(&self, installed: &Installed) -> Result<(AnchoredDir, Tree)> {
        let content = private::open_directory(&installed.root.dir, CONTENT)?;
        if content.identity != installed.record.content {
            return Err(stale("installed content directory identity changed"));
        }
        let tree = Tree::hold(&content)?;
        if tree.directories != self.directories
            || !tree
                .files
                .iter()
                .map(|file| (&file.path, &file.file.sha256))
                .eq(self.files.iter().zip(&self.digests))
        {
            return Err(stale(
                "the installed literal payload differs from the verified archive",
            ));
        }
        Ok((content, tree))
    }
}

fn check_recorded_candidates(installed: &Installed, recorded: &[Candidate]) -> Result<()> {
    let expected_preselection = match recorded {
        [sole] => Some(sole.path.as_str()),
        _ => None,
    };
    if recorded != installed.record.candidates
        || installed.record.preselected.as_deref() != expected_preselection
    {
        return Err(stale(
            "the receipt candidate inventory or native identities differ",
        ));
    }
    Ok(())
}

fn partition_candidates(
    recorded: Vec<Candidate>,
    save_relative: Option<&str>,
) -> (Vec<Candidate>, Vec<Candidate>) {
    let prefix = save_relative.map(|relative| format!("{}/", relative.to_ascii_lowercase()));
    recorded.into_iter().partition(|candidate| {
        prefix
            .as_ref()
            .is_some_and(|prefix| candidate.path.to_ascii_lowercase().starts_with(prefix))
    })
}

// Held listed objects cannot be written or renamed; enumerate again to catch
// late added paths. This remains a bounded observation, not a live lease.
fn recheck_tree(content: &AnchoredDir, tree: &Tree, parent: &Held, stage: &str) -> Result<()> {
    let current = Tree::hold(content)?;
    if current.directories != tree.directories
        || current.files != tree.files
        || directory_identities(&current) != directory_identities(tree)
        || !parent.dir.is_proven_absent(stage)?
    {
        return Err(stale("the checked installation changed during inspection"));
    }
    Ok(())
}

fn read(installation: &Path) -> Result<HeldArchive<ArchiveInstalledView>> {
    let installed = Installed::open(installation)?;
    let record = &installed.record;
    let save = record
        .gmm_archive_v1
        .as_ref()
        .filter(|_| record.save_import.is_none())
        .ok_or_else(|| {
            receipt_failure(
                ZipInstallationUnsupported,
                "expected a full GMM archive reinstall receipt",
            )
        })?;
    check_receipt_schema(&installed)?;
    let (parent_path, name) = split(installation)?;
    let (stage, attempt) = reinstall_names(name)?;
    let parent = reviewed_parent(parent_path, record.parent, &stage)?;
    let choice_present = check_root(&installed.root.dir, ChoiceRoute::Full)?;
    let (archive_pin, archive, bytes) = read_exact_file(&installed.root.dir, ARCHIVE)?;
    let verified =
        reinstall_archive::read(&bytes).map_err(|error| receipt_failure(ZipReceiptStale, error))?;
    if verified.digest != record.archive_sha256 {
        return Err(stale("the installed archive differs from the receipt"));
    }
    let expected_save =
        full_archive_save(verified.destination_needs(None, ExternalDestination::Unchosen)?)
            .map_err(|error| receipt_failure(ZipInstallationUnsupported, error))?;
    if &expected_save != save {
        return Err(stale(
            "the archive save declaration differs from the receipt",
        ));
    }
    let inventory = LiteralInventory::from_entries(archive_game_entries(&verified)?)?;
    // Match the retained denial-only claim to the original review inputs.
    // This checks consistency, not completed publication or current ownership.
    let (attempt_pin, attempt_fingerprint, claim) = read_exact_file(&parent.dir, &attempt)?;
    let confirmation = full_reinstall_confirmation(
        (&record.source_path, record.source, &verified.digest),
        (parent_path, parent.dir.identity),
        installation,
        (&stage, &attempt),
        save,
        &inventory.directories,
        &inventory.files,
    )?;
    if claim != format!("{FULL_REINSTALL_SCOPE}\n{confirmation}\n").as_bytes() {
        return Err(stale(
            "the retained reinstall attempt differs from the reviewed route",
        ));
    }
    let (content, tree) = inventory.hold(&installed)?;
    // The full receipt records every literal EXE, including save-root EXEs.
    let recorded = candidates(&content, &tree)?;
    check_recorded_candidates(&installed, &recorded)?;
    let (save_assessment, save_relative) = match save {
        ArchiveSave::NoSave => ("noneDeclared", None),
        ArchiveSave::IncludedInGame(relative) => ("includedInGame", Some(relative.clone())),
    };
    let (excluded, eligible) = partition_candidates(recorded, save_relative.as_deref());
    recheck_tree(&content, &tree, &parent, &stage)?;
    let view = ArchiveInstalledView {
        installation: installation.to_owned(),
        install_id: name
            .strip_prefix("zip-install-")
            .ok_or("invalid installation name")?
            .to_owned(),
        recorded_source_path: record.source_path.clone(),
        archive_copy_path: installation.join(ARCHIVE),
        archive_sha256: verified.digest,
        manifest_version: verified.manifest.version,
        scope: FULL_REINSTALL_SCOPE,
        content_directories: inventory.directories,
        content_files: inventory.files,
        save_assessment,
        save_destination_relative: save_relative,
        candidates: eligible
            .into_iter()
            .map(|candidate| candidate.path)
            .collect(),
        excluded_save_candidates: excluded
            .into_iter()
            .map(|candidate| candidate.path)
            .collect(),
        selected: None,
    };
    let mut evidence = HeldEvidence {
        installation: installation.to_owned(),
        eligible: view.candidates.clone(),
        installed,
        _parent: parent,
        _content: content,
        tree,
        _archive_pin: archive_pin,
        archive,
        save: None,
        _attempt_pin: attempt_pin,
        attempt: attempt_fingerprint,
        choice: None,
    };
    let mut view = view;
    view.selected = evidence.read_choice(choice_present)?;
    Ok(HeldArchive { view, evidence })
}

/// Current consistency of the explicit original-game and save-only route.
/// File origins below refer only to the independently verified retained ZIPs.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedInstalledView {
    installation: PathBuf,
    install_id: String,
    scope: &'static str,
    recorded_game_source_path: String,
    recorded_save_source_path: String,
    retained_game_archive_path: PathBuf,
    retained_save_archive_path: PathBuf,
    original_game_sha256: String,
    save_archive_sha256: String,
    manifest_version: u32,
    save_destination_relative: String,
    content_directories: Vec<String>,
    content_files: Vec<String>,
    game_files: Vec<String>,
    imported_save_files: Vec<String>,
    candidates: Vec<String>,
    excluded_save_candidates: Vec<String>,
    selected: Option<String>,
}

pub fn inspect_paired_installed(installation: &Path) -> CommandResult<PairedInstalledView> {
    read_paired(installation)
        .map(|held| held.view)
        .map_err(reopen_error)
}

fn read_paired(installation: &Path) -> Result<HeldArchive<PairedInstalledView>> {
    let installed = Installed::open(installation)?;
    let record = &installed.record;
    let Some(SaveImport::Imported {
        source_path,
        source,
        archive_sha256,
        destination,
    }) = &record.save_import
    else {
        return Err(receipt_failure(
            ZipInstallationUnsupported,
            "expected a paired save-only reinstall receipt",
        ));
    };
    if record.gmm_archive_v1.is_some() {
        return Err(receipt_failure(
            ZipInstallationUnsupported,
            "expected only the paired reinstall receipt",
        ));
    }
    check_receipt_schema(&installed)?;
    archive::Budget::default()
        .charge(destination)
        .and_then(|_| {
            destination
                .split('/')
                .try_for_each(archive::check_component)
        })
        .map_err(|error| receipt_failure(ZipReceiptMalformed, error))?;
    if record.source == *source {
        return Err(stale(
            "the recorded original game and save source must be distinct",
        ));
    }
    let (parent_path, name) = split(installation)?;
    let (stage, attempt) = reinstall_names(name)?;
    let parent = reviewed_parent(parent_path, record.parent, &stage)?;
    let choice_present = check_root(&installed.root.dir, ChoiceRoute::Paired)?;

    let (game_pin, game, game_bytes) = read_exact_file(&installed.root.dir, ARCHIVE)?;
    let (save_pin, save, save_bytes) = read_exact_file(&installed.root.dir, SAVE_ARCHIVE)?;
    if game.sha256 != record.archive_sha256
        || save.sha256 != *archive_sha256
        || game.identity == save.identity
    {
        return Err(stale(
            "the retained game or save archive differs from the recorded digest",
        ));
    }
    let game_entries =
        game_payload_bytes(&game_bytes).map_err(|error| receipt_failure(ZipReceiptStale, error))?;
    let verified = reinstall_archive::read(&save_bytes)
        .map_err(|error| receipt_failure(ZipReceiptStale, error))?;
    if verified.manifest.mode != Mode::SaveOnly || verified.digest != save.sha256 {
        return Err(stale(
            "expected an independently verified save-only archive",
        ));
    }
    let combined = combined_payload(&game_entries, Some((destination, &verified)))
        .map_err(|error| receipt_failure(ZipReceiptStale, error))?;
    let inventory = LiteralInventory::from_entries(combined)?;
    let (attempt_pin, attempt_fingerprint, claim) = read_exact_file(&parent.dir, &attempt)?;
    let confirmation = paired_reinstall_confirmation(
        (source_path, *source, archive_sha256),
        (&record.source_path, record.source, &record.archive_sha256),
        (parent_path, parent.dir.identity),
        installation,
        (&stage, &attempt),
        destination,
        (&inventory.directories, &inventory.files),
    )?;
    if claim != format!("{PAIRED_REINSTALL_SCOPE}\n{confirmation}\n").as_bytes() {
        return Err(stale("the retained attempt differs from the paired review"));
    }
    let (content, tree) = inventory.hold(&installed)?;
    let (excluded, eligible) =
        partition_candidates(candidates(&content, &tree)?, Some(destination));
    // The paired writer records only candidates outside the imported subtree.
    // A sole legacy preselection is checked, but never exposed as a choice.
    check_recorded_candidates(&installed, &eligible)?;
    recheck_tree(&content, &tree, &parent, &stage)?;

    let (game_files, imported_save_files) = inventory
        .files
        .iter()
        .cloned()
        .partition(|path| game_entries.contains_key(path));
    let mut view = PairedInstalledView {
        installation: installation.to_owned(),
        install_id: name
            .strip_prefix("zip-install-")
            .ok_or("invalid installation name")?
            .to_owned(),
        scope: PAIRED_REINSTALL_SCOPE,
        recorded_game_source_path: record.source_path.clone(),
        recorded_save_source_path: source_path.clone(),
        retained_game_archive_path: installation.join(ARCHIVE),
        retained_save_archive_path: installation.join(SAVE_ARCHIVE),
        original_game_sha256: game.sha256.clone(),
        save_archive_sha256: save.sha256.clone(),
        manifest_version: verified.manifest.version,
        save_destination_relative: destination.clone(),
        content_directories: inventory.directories,
        content_files: inventory.files,
        game_files,
        imported_save_files,
        candidates: eligible
            .into_iter()
            .map(|candidate| candidate.path)
            .collect(),
        excluded_save_candidates: excluded
            .into_iter()
            .map(|candidate| candidate.path)
            .collect(),
        selected: None,
    };
    let mut evidence = HeldEvidence {
        installation: installation.to_owned(),
        eligible: view.candidates.clone(),
        installed,
        _parent: parent,
        _content: content,
        tree,
        _archive_pin: game_pin,
        archive: game,
        save: Some((save_pin, save)),
        _attempt_pin: attempt_pin,
        attempt: attempt_fingerprint,
        choice: None,
    };
    view.selected = evidence.read_choice(choice_present)?;
    Ok(HeldArchive { view, evidence })
}

/// A read-only comparison against the exact current imported save subtree.
/// The observation names existing paths only; an unobserved path is not a
/// proven available destination for a future write.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveCollisionPreview {
    installation: PathBuf,
    incoming_archive_sha256: String,
    retained_save_archive_sha256: String,
    save_destination_relative: String,
    incoming_entry_count: usize,
    observed_paths: Vec<SavePathObservation>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SavePathObservation {
    incoming_relative: String,
    existing_relative: String,
    assessment: &'static str,
}

/// Require the caller to explicitly select a backup digest, exact paired
/// installation and its recorded relative save destination. Both archives
/// and every listed current file stay held during the comparison. There is
/// no user-selected external tree, writer handoff or import authority.
pub fn preview_save_collisions(
    backup: &Path,
    expected_sha256: &str,
    installation: &Path,
    destination: &str,
) -> CommandResult<SaveCollisionPreview> {
    let (_, mut source, incoming) = inspect_archive_held(backup)?;
    if incoming.manifest.mode != Mode::SaveOnly {
        return Err(CommandError {
            kind: ZipArchiveRejected,
            message: "Choose a verified save-only backup.".into(),
        });
    }
    if !incoming.digest.eq_ignore_ascii_case(expected_sha256) {
        return Err(CommandError {
            kind: ZipSourceChanged,
            message: "The selected backup differs from the reviewed digest.".into(),
        });
    }
    let held = read_paired(installation).map_err(reopen_error)?;
    if destination != held.view.save_destination_relative {
        return Err(CommandError {
            kind: ZipArchiveRejected,
            message:
                "Choose the exact relative save destination recorded in this paired reinstall."
                    .into(),
        });
    }
    let evidence = &held.evidence;
    if source
        .held
        .is_or_is_below(evidence.installed.root.dir.identity)
    {
        return Err(CommandError {
            kind: ZipArchiveRejected,
            message: "Choose a separate backup outside the checked installation.".into(),
        });
    }
    let observations =
        observe_save_paths(&evidence.tree, destination, &incoming).map_err(|_| CommandError {
            kind: ZipArchiveRejected,
            message: "The proposed save paths exceed the supported literal layout limits.".into(),
        })?;
    source.check_unchanged().map_err(|_| CommandError {
        kind: ZipSourceChanged,
        message: "The selected backup could not be rechecked.".into(),
    })?;
    let (_, name) = split(installation).map_err(reopen_error)?;
    let (stage, _) = reinstall_names(name).map_err(reopen_error)?;
    recheck_tree(
        &evidence._content,
        &evidence.tree,
        &evidence._parent,
        &stage,
    )
    .map_err(reopen_error)?;
    if check_root(&evidence.installed.root.dir, ChoiceRoute::Paired).map_err(reopen_error)?
        != evidence.choice.is_some()
    {
        return Err(reopen_error(stale(
            "the paired folder changed during inspection",
        )));
    }
    let incoming_entry_count = incoming.payload().len() - 1;
    Ok(SaveCollisionPreview {
        installation: installation.to_owned(),
        incoming_archive_sha256: incoming.digest,
        retained_save_archive_sha256: held.view.save_archive_sha256,
        save_destination_relative: destination.to_owned(),
        incoming_entry_count,
        observed_paths: observations,
    })
}

fn observe_save_paths(
    tree: &Tree,
    destination: &str,
    incoming: &reinstall_archive::VerifiedArchive,
) -> Result<Vec<SavePathObservation>> {
    let existing: BTreeMap<_, _> = tree
        .directories
        .iter()
        .map(|path| (path.to_ascii_lowercase(), (path.as_str(), None)))
        .chain(tree.files.iter().map(|file| {
            (
                file.path.to_ascii_lowercase(),
                (file.path.as_str(), Some(file.file.sha256.as_str())),
            )
        }))
        .collect();
    let mut observed = Vec::new();
    let mut budget = archive::Budget::default();
    for (incoming_path, payload) in incoming.payload() {
        if incoming_path == "save" {
            continue;
        }
        let relative = incoming_path
            .strip_prefix("save/")
            .ok_or("unexpected save path")?;
        let target = format!("{destination}/{relative}");
        budget.charge(&target)?;
        let observation = if let Some(&(path, digest)) = existing.get(&target.to_ascii_lowercase())
        {
            let assessment = if path != target {
                "caseAlias"
            } else {
                match (payload, digest) {
                    (Payload::Directory, None) => "existingDirectory",
                    (Payload::File(bytes), Some(digest)) if sha256_hex(bytes) == digest => {
                        "matchingFileDigest"
                    }
                    (Payload::File(_), Some(_)) => "differentFileDigest",
                    _ => "fileDirectoryConflict",
                }
            };
            Some((path, assessment))
        } else {
            target.match_indices('/').find_map(|(slash, _)| {
                let ancestor = &target[..slash];
                let &(path, digest) = existing.get(&ancestor.to_ascii_lowercase())?;
                if digest.is_some() {
                    Some((path, "ancestorFile"))
                } else if path != ancestor {
                    Some((path, "ancestorCaseAlias"))
                } else {
                    None
                }
            })
        };
        if let Some((path, assessment)) = observation {
            observed.push(SavePathObservation {
                incoming_relative: relative.to_owned(),
                existing_relative: path.to_owned(),
                assessment,
            });
        }
    }
    Ok(observed)
}

/// Consent preview for one explicit eligible path. It carries no live authority.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveSelectionReview {
    installation: PathBuf,
    candidate: String,
    scope: &'static str,
    requires_confirmation: bool,
    pub(super) confirmation_sha256: String,
    selection_path: PathBuf,
    archive_sha256: String,
}

pub fn plan_archive_selection(
    installation: &Path,
    program: &str,
) -> CommandResult<ArchiveSelectionReview> {
    let held = read(installation).map_err(reopen_error)?;
    let choice = held
        .evidence
        .initial_choice(program)
        .map_err(reopen_error)?;
    Ok(ArchiveSelectionReview {
        installation: installation.to_owned(),
        candidate: program.into(),
        scope: CHOICE_SCOPE,
        requires_confirmation: true,
        confirmation_sha256: choice.confirmation_sha256,
        selection_path: installation.join(CHOICE),
        archive_sha256: held.view.archive_sha256,
    })
}

/// Consent preview for one explicit game candidate in a paired reinstall.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedSelectionReview {
    installation: PathBuf,
    candidates: Vec<String>,
    candidate: String,
    scope: &'static str,
    requires_confirmation: bool,
    pub(super) confirmation_sha256: String,
    selection_path: PathBuf,
    original_game_sha256: String,
    save_archive_sha256: String,
}

pub fn plan_paired_selection(
    installation: &Path,
    program: &str,
) -> CommandResult<PairedSelectionReview> {
    let held = read_paired(installation).map_err(reopen_error)?;
    let choice = held
        .evidence
        .initial_choice(program)
        .map_err(reopen_error)?;
    Ok(PairedSelectionReview {
        installation: installation.to_owned(),
        candidates: held.view.candidates,
        candidate: program.into(),
        scope: PAIRED_CHOICE_SCOPE,
        requires_confirmation: true,
        confirmation_sha256: choice.confirmation_sha256,
        selection_path: installation.join(PAIRED_CHOICE),
        original_game_sha256: held.view.original_game_sha256,
        save_archive_sha256: held.view.save_archive_sha256,
    })
}

/// Create one isolated archive choice while the exact reconstructed evidence
/// remains held. Any failure after attempting publication is uncertain.
pub fn select_archive_confirmed(
    installation: &Path,
    program: &str,
    confirmation: &str,
) -> CommandResult<ArchiveInstalledView> {
    select_archive_confirmed_with_hook(installation, program, confirmation, || Ok(()))
}

pub(super) fn select_archive_confirmed_with_hook(
    installation: &Path,
    program: &str,
    confirmation: &str,
    after_write: impl FnOnce() -> Result<()>,
) -> CommandResult<ArchiveInstalledView> {
    confirm_choice(installation, program, confirmation, read, after_write)
}

pub fn select_paired_confirmed(
    installation: &Path,
    program: &str,
    confirmation: &str,
) -> CommandResult<PairedInstalledView> {
    select_paired_confirmed_with_hook(installation, program, confirmation, || Ok(()))
}

pub(super) fn select_paired_confirmed_with_hook(
    installation: &Path,
    program: &str,
    confirmation: &str,
    after_write: impl FnOnce() -> Result<()>,
) -> CommandResult<PairedInstalledView> {
    confirm_choice(
        installation,
        program,
        confirmation,
        read_paired,
        after_write,
    )
}

fn confirm_choice<V>(
    installation: &Path,
    program: &str,
    confirmation: &str,
    read: impl Fn(&Path) -> Result<HeldArchive<V>>,
    after_write: impl FnOnce() -> Result<()>,
) -> CommandResult<V> {
    let held = read(installation).map_err(reopen_error)?;
    let choice = held
        .evidence
        .initial_choice(program)
        .map_err(reopen_error)?;
    if !confirmation.eq_ignore_ascii_case(&choice.confirmation_sha256) {
        return Err(CommandError {
            kind: ZipPlanChanged,
            message: "the archive choice confirmation no longer matches".into(),
        });
    }
    let bytes =
        serde_json::to_vec(&choice).map_err(|error| CommandError::other(error.to_string()))?;
    let uncertain = |error: Box<dyn std::error::Error>| CommandError {
        kind: ZipSelectionUncertain,
        message: error.to_string(),
    };
    let (_, name) = held.evidence.route().record();
    let (_pin, fingerprint) =
        write_archive_file(&held.evidence.installed.root.dir, name, &bytes).map_err(uncertain)?;
    after_write().map_err(uncertain)?;
    let current = read(installation).map_err(uncertain)?;
    if current
        .evidence
        .choice
        .as_ref()
        .map(|record| (&record.fingerprint, record.program.as_str()))
        != Some((&fingerprint, program))
    {
        return Err(uncertain(
            "the created archive choice could not be verified".into(),
        ));
    }
    Ok(current.view)
}
