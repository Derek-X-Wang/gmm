//! Library relocation publishes verified copies before changing authority.
//! The journal is committed before publishing any staged copy. Its phase is
//! changed atomically with the setting and Mod rows. Recovery then finishes
//! the deployment projections before it can reclaim any original bytes.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection};
use ulid::Ulid;

use super::filesystem::{library_namespace, library_path_within, symlink_metadata_if_exists};
use super::library_audit::is_link_or_reparse_point;
use super::library_identity::{DirectoryIdentity, IdentifiedDirectory};
use super::library_mutation::{LibraryMutation, LibraryMutationFence};
use super::library_ownership::{LibraryDirectoryOwner, LibraryOwnershipSnapshot};
use super::{
    crash_points, junction, settings, volume, Core, Error, GameCode, JunctionRestoreFailure,
    MoveReport, Result,
};

pub(super) const JOURNAL_KEY: &str = "library.relocationJournal";
const OUTCOME_KEY: &str = "library.relocationOutcome";

/// Token and phase of the exact recovery request displayed in Settings.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingLibraryMove {
    pub game: Option<GameCode>,
    pub path: Option<String>,
    pub token: String,
    pub can_cancel: bool,
}

/// Keep the last terminal result so an in-flight caller cannot confuse a
/// cancelled journal with a successful recovery performed by another caller.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase", deny_unknown_fields)]
enum MoveOutcome {
    Cancelled {
        token: String,
    },
    Completed {
        token: String,
        setting: String,
        value: Option<String>,
        report: MoveReport,
    },
}

type ResumedMove = (String, Option<String>, MoveReport);

pub(super) struct LibraryMoveRequestSnapshot {
    pub(super) resumed: Option<ResumedMove>,
    pub(super) expected_outcome: Option<String>,
}

impl MoveOutcome {
    async fn load(connection: &mut SqliteConnection) -> Result<Option<Self>> {
        let Some(json) = settings::get(connection, OUTCOME_KEY).await? else {
            return Ok(None);
        };
        serde_json::from_str(&json)
            .map(Some)
            .map_err(|e| uncertain(Path::new(OUTCOME_KEY), &e.to_string()))
    }

    async fn store(&self, connection: &mut SqliteConnection) -> Result<()> {
        let json = serde_json::to_string(self)
            .map_err(|e| uncertain(Path::new(OUTCOME_KEY), &e.to_string()))?;
        settings::put(connection, OUTCOME_KEY, Some(&json)).await
    }
}

async fn library_settings(
    fence: &mut LibraryMutationFence,
) -> Result<Vec<(String, Option<String>)>> {
    let keys = std::iter::once(settings::keys::library_root().to_string()).chain(
        super::games::GAME_PROFILES
            .iter()
            .map(|profile| settings::keys::library_root_for_game(profile.code)),
    );
    let mut values = Vec::new();
    for key in keys {
        let value = settings::get(&mut *fence.transaction, &key).await?;
        values.push((key, value));
    }
    Ok(values)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MoveJournal {
    token: String,
    setting: String,
    value: Option<String>,
    changes: Vec<ModRewrite>,
    overrides: Vec<(String, PathBuf)>,
    report: MoveReport,
    links: Vec<Deployment>,
    copies: Vec<CopyEntry>,
    trees: Vec<SourceTree>,
    committed: bool,
    // Older prepared journals do not have this snapshot. Their effective
    // authority can still be checked against the recorded game tree paths.
    #[serde(default)]
    previous_settings: Option<Vec<(String, Option<String>)>>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModRewrite {
    id: String,
    old: PathBuf,
    new: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Deployment {
    id: String,
    game: GameCode,
    link: PathBuf,
    install_identity: String,
    parent_identity: Option<String>,
    old_target: PathBuf,
    new_target: PathBuf,
    mod_missing_before_move: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyEntry {
    source: PathBuf,
    destination: PathBuf,
    stage: PathBuf,
    source_identity: String,
    stage_identity: String,
    staging_parent_identity: String,
    digest: String,
    alias: bool,
    retain_alias: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceTree {
    from: PathBuf,
    to: PathBuf,
    source_identity: Option<String>,
    destination_identity: Option<String>,
    children: Option<Vec<PathBuf>>,
    root_alias: bool,
    // A shared root has a complete entry snapshot, but only the uniquely
    // owned children in `children` are copied and later reclaimed. Older
    // journals and exclusive roots use `children` for both purposes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_source: Option<SharedSource>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedSource {
    entries: Vec<PathBuf>,
    root_is_alias: bool,
    other_roots: Vec<PathBuf>,
}

impl SourceTree {
    fn verify_before_commit(&self) -> Result<()> {
        if existing_directory_identity(&self.from)? != self.source_identity {
            return Err(uncertain(&self.from, "the original game directory changed"));
        }
        if let Some(children) = &self.children {
            let snapshot = if let Some(shared) = &self.shared_source {
                self.verify_shared_source(shared)?;
                &shared.entries
            } else {
                children
            };
            if !self.root_alias && entries(&self.from)? != *snapshot {
                return Err(uncertain(&self.from, "the original game's entries changed"));
            }
        }
        if self.root_alias && entry_metadata(&self.to)?.is_none() {
            return Ok(());
        }
        self.verify_destination()
    }

    fn verify_cleanup_root(&self) -> Result<()> {
        if self.children.is_some() && !self.root_alias {
            if let Some(current) = existing_directory_identity(&self.from)? {
                // A selective move can start from a configured alias, but
                // never reclaims that alias; each selected child has its own
                // identity and content proof before cleanup.
                if let Some(shared) = &self.shared_source {
                    self.verify_shared_source(shared)?;
                } else {
                    ordinary(&self.from)?;
                }
                if self.source_identity.as_ref() != Some(&current) {
                    return Err(uncertain(
                        &self.from,
                        "the original game directory changed before cleanup",
                    ));
                }
            }
        }
        Ok(())
    }

    fn verify_shared_source(&self, shared: &SharedSource) -> Result<()> {
        let metadata = fs::symlink_metadata(&self.from).map_err(|e| io_error(&self.from, e))?;
        if is_link_or_reparse_point(&metadata) != shared.root_is_alias {
            return Err(uncertain(
                &self.from,
                "the shared Library root entry changed",
            ));
        }
        if !shared.root_is_alias {
            ordinary(&self.from)?;
        }
        for path in &shared.other_roots {
            if existing_directory_identity(path)? != self.source_identity {
                return Err(uncertain(
                    path,
                    "another configured Library no longer resolves to the shared root",
                ));
            }
        }
        Ok(())
    }

    fn verify_destination(&self) -> Result<()> {
        if existing_directory_identity(&self.to)? != self.destination_identity {
            return Err(uncertain(
                &self.to,
                "the destination game directory changed",
            ));
        }
        Ok(())
    }
}

fn io_error(path: &Path, source: io::Error) -> Error {
    Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn uncertain(path: &Path, reason: &str) -> Error {
    io_error(path, io::Error::other(format!("Library move stopped: {reason}. Keep the original and destination files, resolve the path, then retry the Library move.")))
}

fn entry_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    symlink_metadata_if_exists(path).map_err(|e| io_error(path, e))
}

fn ordinary(path: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path).map_err(|e| io_error(path, e))?;
    if is_link_or_reparse_point(&metadata) || !(metadata.is_dir() || metadata.is_file()) {
        return Err(uncertain(
            path,
            "a link or special entry cannot be copied safely",
        ));
    }
    Ok(metadata)
}

fn identity(path: &Path) -> Result<String> {
    ordinary(path)?;
    Ok(IdentifiedDirectory::open(path)
        .map_err(|e| io_error(path, e))?
        .identity()
        .durable_key())
}

fn alias_target(path: &Path) -> Result<(PathBuf, String)> {
    let metadata = fs::symlink_metadata(path).map_err(|e| io_error(path, e))?;
    if !is_link_or_reparse_point(&metadata) {
        return Err(uncertain(path, "the recorded alias is no longer a link"));
    }
    fs::read_link(path).map_err(|e| io_error(path, e))?;
    let target = fs::canonicalize(path).map_err(|e| io_error(path, e))?;
    if !ordinary(&target)?.is_dir() {
        return Err(uncertain(
            path,
            "only a directory alias can be relocated safely",
        ));
    }
    let target_identity = identity(&target)?;
    Ok((target, target_identity))
}

fn copy_identity(path: &Path, alias: bool) -> Result<String> {
    if !alias {
        return identity(path);
    }
    alias_target(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(path).map_err(|e| io_error(path, e))?;
        Ok(format!("{:016x}:{:016x}", metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    {
        Ok(IdentifiedDirectory::open(path)
            .map_err(|e| io_error(path, e))?
            .identity()
            .durable_key())
    }
}

fn copy_digest(path: &Path, alias: bool) -> Result<String> {
    if !alias {
        return digest(path);
    }
    let (target, target_identity) = alias_target(path)?;
    let mut hash = Sha256::new();
    hash.update(target.as_os_str().as_encoded_bytes());
    hash.update(target_identity.as_bytes());
    Ok(hex::encode(hash.finalize()))
}

fn existing_directory_identity(path: &Path) -> Result<Option<String>> {
    if entry_metadata(path)?.is_none() {
        return Ok(None);
    }
    // Canonicalize before opening the directory identity: Windows' identity
    // helper intentionally opens a reparse point itself, not its target.
    let canonical = fs::canonicalize(path).map_err(|e| io_error(path, e))?;
    if !ordinary(&canonical)?.is_dir() {
        return Err(uncertain(path, "the Library path is not a directory"));
    }
    identity(&canonical).map(Some)
}

fn paths_overlap(a: &Path, b: &Path) -> Result<bool> {
    Ok(library_path_within(a, b)? || library_path_within(b, a)?)
}

/// A missing original is still a known namespace if its existing ancestors
/// can be resolved. Even an empty relocation must not create its own source
/// or switch authority to an ancestor. Preserve the existing off-line drive
/// repair for a genuinely unavailable original spelling.
fn missing_source_overlaps(from: &Path, to: &Path) -> Result<bool> {
    let destination = library_namespace(to)?;
    match library_namespace(from) {
        // Unlike equal existing directories, two spellings of one missing
        // directory cannot be reconciled by creating the destination.
        Ok(source) => Ok(source.starts_with(&destination) || destination.starts_with(&source)),
        Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => Ok(from != to
            && (super::relocation_suffix(from, to).is_some()
                || super::relocation_suffix(to, from).is_some())),
        Err(error) => Err(error),
    }
}

fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(path).map_err(|e| io_error(path, e))? {
        paths.push(entry.map_err(|e| io_error(path, e))?.path());
    }
    paths.sort();
    Ok(paths)
}

/// Select only whole immediate Mod directories whose global ownership is
/// uniquely proved. In a shared root an unreferenced entry belongs to no
/// particular Game. It must stay where the user left it.
fn shared_children(
    from: &Path,
    to: &Path,
    all_children: &[PathBuf],
    changes: &[ModRewrite],
    ownership: &LibraryOwnershipSnapshot,
) -> Result<Vec<(PathBuf, String)>> {
    let mut selected = Vec::new();
    for change in changes {
        let source = from.join(&change.id);
        if Ulid::from_string(&change.id).is_err() || change.new != to.join(&change.id) {
            return Err(uncertain(
                &change.old,
                "the shared Library Mod is not a whole directory with its recorded ID",
            ));
        }
        let old_present = entry_metadata(&change.old)?.is_some();
        let source_present = entry_metadata(&source)?.is_some();
        if !old_present && !source_present {
            // The ordinary relocation classifier already validated a
            // possible manually moved destination. There is nothing to copy.
            continue;
        }
        if !old_present
            || !source_present
            || !all_children.contains(&source)
            || !ordinary(&source)?.is_dir()
        {
            return Err(uncertain(
                &source,
                "the shared Library Mod directory cannot be identified safely",
            ));
        }
        let directory = IdentifiedDirectory::open(&source).map_err(|e| io_error(&source, e))?;
        let identity = directory.identity();
        let key = identity.durable_key();
        if existing_directory_identity(&change.old)?.as_deref() != Some(key.as_str())
            || ownership.owner_of(identity) != Some(LibraryDirectoryOwner::Mod)
            || !matches!(ownership.mod_ids_for(identity), [id] if id == &change.id)
        {
            return Err(uncertain(
                &source,
                "the shared Library Mod does not have one verified owner",
            ));
        }
        selected.push((source, key));
    }
    selected.sort();
    Ok(selected)
}

// Hash names, directory boundaries, lengths and the exact bytes. A second
// traversal of each tree detects incomplete copies as well as empty folders.
fn digest(path: &Path) -> Result<String> {
    fn visit(path: &Path, hash: &mut Sha256) -> Result<()> {
        let metadata = ordinary(path)?;
        if metadata.is_dir() {
            hash.update(b"D");
            for child in entries(path)? {
                let name = child
                    .file_name()
                    .expect("directory entry name")
                    .as_encoded_bytes();
                hash.update((name.len() as u64).to_le_bytes());
                hash.update(name);
                visit(&child, hash)?;
            }
            hash.update(b"E");
        } else {
            hash.update(b"F");
            hash.update(metadata.len().to_le_bytes());
            let mut file = File::open(path).map_err(|e| io_error(path, e))?;
            let mut buffer = [0; 64 * 1024];
            loop {
                let count = file.read(&mut buffer).map_err(|e| io_error(path, e))?;
                if count == 0 {
                    break;
                }
                hash.update(&buffer[..count]);
            }
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    visit(path, &mut hash)?;
    Ok(hex::encode(hash.finalize()))
}

fn copy_exclusive(source: &Path, destination: &Path) -> Result<()> {
    let metadata = ordinary(source)?;
    if metadata.is_dir() {
        fs::create_dir(destination).map_err(|e| io_error(destination, e))?;
        for child in entries(source)? {
            copy_exclusive(
                &child,
                &destination.join(child.file_name().expect("directory entry name")),
            )?;
        }
    } else {
        let mut input = File::open(source).map_err(|e| io_error(source, e))?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)
            .map_err(|e| io_error(destination, e))?;
        io::copy(&mut input, &mut output).map_err(|e| io_error(destination, e))?;
        output.flush().map_err(|e| io_error(destination, e))?;
        output.sync_all().map_err(|e| io_error(destination, e))?;
    }
    Ok(())
}

// Existing content at the destination must never be replaced, including a
// name created by an external process after the preflight check.
#[cfg(unix)]
fn publish_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let result = -1;
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn publish_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let from_parent = fs::canonicalize(
        from.parent()
            .ok_or_else(|| io::Error::other("missing stage parent"))?,
    )?;
    let from = from_parent.join(
        from.file_name()
            .ok_or_else(|| io::Error::other("missing stage name"))?,
    );
    let parent = fs::canonicalize(
        to.parent()
            .ok_or_else(|| io::Error::other("missing destination parent"))?,
    )?;
    let to = parent.join(
        to.file_name()
            .ok_or_else(|| io::Error::other("missing destination name"))?,
    );
    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    let result = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) };
    if result != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn is_identical_subset(source: &Path, destination: &Path) -> Result<bool> {
    if entry_metadata(destination)?.is_none() {
        return Ok(false);
    }
    let left = ordinary(source)?;
    let right = ordinary(destination)?;
    if left.is_dir() && right.is_dir() {
        for child in entries(source)? {
            if !is_identical_subset(
                &child,
                &destination.join(child.file_name().expect("directory entry name")),
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    } else if left.is_file() && right.is_file() {
        Ok(digest(source)? == digest(destination)?)
    } else {
        Ok(false)
    }
}

impl CopyEntry {
    fn verify(&self, path: &Path, expected_identity: &str) -> Result<()> {
        if copy_identity(path, self.alias)? != expected_identity
            || copy_digest(path, self.alias)? != self.digest
        {
            return Err(uncertain(
                path,
                "the recorded copy identity or contents changed",
            ));
        }
        Ok(())
    }

    fn publish(&self) -> Result<()> {
        self.verify(&self.source, &self.source_identity)?;
        if entry_metadata(&self.destination)?.is_some() {
            // A restart after publication may find the exact staged object at
            // its final name. A collision with any other object is a refusal.
            if entry_metadata(&self.stage)?.is_some() {
                return Err(uncertain(&self.destination, "the destination is occupied"));
            }
            return self.verify(&self.destination, &self.stage_identity);
        }
        self.verify(&self.stage, &self.stage_identity)?;
        let parent = self.stage.parent().expect("private stage parent");
        if identity(parent)? != self.staging_parent_identity {
            return Err(uncertain(parent, "the private staging directory changed"));
        }
        publish_without_replacing(&self.stage, &self.destination)
            .map_err(|e| io_error(&self.destination, e))?;
        self.verify(&self.destination, &self.stage_identity)
    }

    fn clean_source(&self, _fence: &mut LibraryMutationFence) -> Result<()> {
        self.verify(&self.destination, &self.stage_identity)?;
        if entry_metadata(&self.source)?.is_none() {
            return Ok(());
        }
        if self.alias {
            // An unaffected row or configured root can still depend on this
            // spelling even when it currently resolves to the same target.
            // Keeping an alias costs no duplicate content.
            if self.retain_alias {
                return Ok(());
            }
            // Reclaim only the verified link entry. Its external target has
            // never been a copy or cleanup source.
            self.verify(&self.source, &self.source_identity)?;
            return junction::remove(&self.source);
        }
        // A previous cleanup may have removed only some entries. Only a
        // surviving subset whose bytes still match the verified destination
        // can be reclaimed; changed or newly added bytes remain in place.
        if identity(&self.source)? != self.source_identity
            || !is_identical_subset(&self.source, &self.destination)?
        {
            return Err(uncertain(
                &self.source,
                "the original copy changed during recovery",
            ));
        }
        let metadata = ordinary(&self.source)?;
        if metadata.is_dir() {
            let directory =
                IdentifiedDirectory::open(&self.source).map_err(|e| io_error(&self.source, e))?;
            if directory.identity().durable_key() != self.source_identity {
                return Err(uncertain(&self.source, "the original directory changed"));
            }
            #[cfg(windows)]
            super::windows_directory_delete::HandleAnchoredDirectoryRemoval::new(directory)
                .and_then(|removal| removal.remove(false, None))
                .map_err(|e| io_error(&self.source, e))?;
            #[cfg(not(windows))]
            fs::remove_dir_all(&self.source).map_err(|e| io_error(&self.source, e))?;
        } else {
            fs::remove_file(&self.source).map_err(|e| io_error(&self.source, e))?;
        }
        Ok(())
    }

    fn clean_stage(&self, _fence: &mut LibraryMutationFence) -> Result<()> {
        let parent = self.stage.parent().expect("private stage parent");
        if entry_metadata(parent)?.is_none() {
            return Ok(());
        }
        if identity(parent)? != self.staging_parent_identity {
            return Err(uncertain(parent, "the private staging directory changed"));
        }
        fs::remove_dir(parent).map_err(|e| io_error(parent, e))
    }
}

impl Deployment {
    fn preflight(&self) -> Result<()> {
        let parent = self.link.parent().expect("deployment parent");
        let install = parent.parent().expect("game install parent");
        if existing_directory_identity(install)?.as_ref() != Some(&self.install_identity) {
            return Err(uncertain(
                install,
                "the game installation directory changed",
            ));
        }
        if entry_metadata(parent)?.is_some() {
            ordinary(parent)?;
        }
        if let Some(expected) = &self.parent_identity {
            if existing_directory_identity(parent)?.as_ref() != Some(expected) {
                return Err(uncertain(parent, "the deployment parent changed"));
            }
        }
        if entry_metadata(&self.link)?.is_some() {
            let actual = fs::read_link(&self.link).map_err(|e| io_error(&self.link, e))?;
            if !super::same_path(&actual, &self.old_target)
                && !super::same_path(&actual, &self.new_target)
                && !(library_path_within(&actual, &self.old_target)?
                    && library_path_within(&self.old_target, &actual)?)
            {
                return Err(uncertain(
                    &self.link,
                    "the deployment entry has an unexpected target",
                ));
            }
        }
        Ok(())
    }

    fn restore(&self, core: &Core) -> Result<()> {
        self.preflight()?;
        if existing_directory_identity(&self.new_target)?.is_none() {
            if self.mod_missing_before_move {
                // Both projected Mod roots were already absent before the
                // move. Withdraw the proven stale link so a returning old
                // drive cannot unexpectedly deploy it. There is no original
                // tree to reclaim or deployment target to invent.
                if entry_metadata(&self.link)?.is_some() {
                    junction::remove(&self.link)?;
                }
                return Ok(());
            }
            return Err(uncertain(
                &self.new_target,
                "the committed deployment target is missing",
            ));
        }
        if entry_metadata(&self.link)?.is_some() {
            let actual = fs::read_link(&self.link).map_err(|e| io_error(&self.link, e))?;
            if actual == self.new_target
                || fs::canonicalize(&self.new_target).map_err(|e| io_error(&self.new_target, e))?
                    == actual
            {
                return Ok(());
            }
            junction::remove(&self.link)?;
        }
        let parent = self.link.parent().expect("deployment parent");
        fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
        volume::require_ntfs_pair(parent, &self.new_target)?;
        junction::create(&self.link, &self.new_target)?;
        core.crash_point(crash_points::RELOCATE_AFTER_JUNCTION_RESTORE);
        Ok(())
    }
}

impl MoveJournal {
    pub(super) async fn prepare(
        core: &Core,
        setting: String,
        value: Option<String>,
        moves: &[(PathBuf, PathBuf)],
        changes: Vec<(String, PathBuf)>,
        overrides: Vec<(String, PathBuf)>,
        fence: &mut LibraryMutationFence,
    ) -> Result<Self> {
        let mut journal = Self {
            token: Ulid::new().to_string(),
            setting,
            value,
            changes: Vec::new(),
            overrides,
            report: MoveReport::default(),
            links: Vec::new(),
            copies: Vec::new(),
            trees: Vec::new(),
            committed: false,
            previous_settings: Some(library_settings(fence).await?),
        };
        // Only affected deployments participate. Preflight them while the old
        // Library and its links are still authoritative.
        for (id, new_path) in changes {
            let row = sqlx::query("SELECT m.game_code, m.library_path, m.enabled, m.junction_dir_name, g.install_path FROM mods m JOIN games g ON g.code = m.game_code WHERE m.id = ?")
                .bind(&id).fetch_one(&mut *fence.transaction).await?;
            let old_path = PathBuf::from(row.try_get::<String, _>("library_path")?);
            journal.changes.push(ModRewrite {
                id: id.clone(),
                old: old_path.clone(),
                new: new_path.clone(),
            });
            if row.try_get::<i64, _>("enabled")? == 0 {
                continue;
            }
            let Some(install) = row.try_get::<Option<String>, _>("install_path")? else {
                continue;
            };
            let game = row.try_get::<String, _>("game_code")?.parse()?;
            let install = PathBuf::from(install);
            let mods_dir = install.join("Mods");
            let install_identity = existing_directory_identity(&install)?
                .ok_or_else(|| uncertain(&install, "the game installation directory is missing"))?;
            let parent_identity = existing_directory_identity(&mods_dir)?;
            let link = mods_dir.join(row.try_get::<String, _>("junction_dir_name")?);
            let old_target = core
                .junction_target_for(&id, &old_path, &mut *fence.transaction)
                .await?;
            let new_target = core
                .junction_target_for(&id, &new_path, &mut *fence.transaction)
                .await?;
            let mod_missing_before_move =
                entry_metadata(&old_path)?.is_none() && entry_metadata(&new_path)?.is_none();
            if !mod_missing_before_move
                && entry_metadata(&old_target)?.is_none()
                && entry_metadata(&new_target)?.is_none()
            {
                return Err(uncertain(&old_target, "the selected deployment target is missing; repair the Mod's Variant or reinstall before moving"));
            }
            let deployment = Deployment {
                id: id.clone(),
                game,
                link,
                install_identity,
                parent_identity,
                old_target,
                new_target,
                mod_missing_before_move,
            };
            deployment.preflight()?;
            journal.links.push(deployment);
        }

        let game_scope = journal.game_scope()?;
        // Collect the unaffected configured roots once, under the same
        // writer fence that protects Mod ownership and the copy plan.
        let mut configured_roots = Vec::new();
        for profile in super::games::GAME_PROFILES {
            let key = settings::keys::library_root_for_game(profile.code);
            if key == journal.setting
                || journal.overrides.iter().any(|(changed, _)| changed == &key)
            {
                continue;
            }
            let custom = settings::get(&mut *fence.transaction, &key).await?;
            let path = if let Some(custom) = custom {
                PathBuf::from(custom)
            } else if game_scope.is_none() {
                continue;
            } else {
                core.configured_library_root_for_in_mutation(profile.code, fence)
                    .await?
            };
            configured_roots.push(path);
        }

        // Plan every copy before writing anything. Comparing followed root
        // identities first prevents self-copy through a symlink, Junction,
        // drive spelling, or an alias in an ancestor of either path.
        let mut planned = Vec::new();
        let mut shared_roots = Vec::new();
        for (from, to) in moves {
            let source_identity = existing_directory_identity(from)?;
            let destination_identity = existing_directory_identity(to)?;
            let mut tree = SourceTree {
                from: from.clone(),
                to: to.clone(),
                source_identity,
                destination_identity,
                children: None,
                root_alias: false,
                shared_source: None,
            };
            if game_scope.is_some()
                && tree.source_identity.is_none()
                && missing_source_overlaps(from, to)?
            {
                return Err(uncertain(to, "the source and destination overlap"));
            }
            if tree.source_identity.is_none() || tree.source_identity == tree.destination_identity {
                journal.trees.push(tree);
                continue;
            }
            if game_scope.is_some() {
                for path in &configured_roots {
                    match existing_directory_identity(path) {
                        Ok(identity) if identity == tree.source_identity => {
                            shared_roots.push(path.clone())
                        }
                        Ok(_) => {}
                        Err(error) => {
                            // An invalid but demonstrably disjoint setting
                            // cannot make this Game's ordinary move unsafe.
                            if paths_overlap(path, from)? {
                                return Err(error);
                            }
                        }
                    }
                }
            }
            let shared = !shared_roots.is_empty();
            let root_is_alias =
                entry_metadata(from)?.is_some_and(|metadata| is_link_or_reparse_point(&metadata));
            if !shared && root_is_alias {
                if tree.destination_identity.is_some() {
                    return Err(uncertain(to, "the alias destination is occupied"));
                }
                let alias = true;
                planned.push((
                    from.clone(),
                    to.clone(),
                    copy_identity(from, alias)?,
                    copy_digest(from, alias)?,
                    alias,
                ));
                tree.children = Some(vec![from.clone()]);
                tree.root_alias = true;
                tree.destination_identity = tree.source_identity.clone();
                journal.trees.push(tree);
                journal.report.moved_directories.push(to.clone());
                continue;
            }
            if paths_overlap(from, to)? {
                return Err(uncertain(to, "the source and destination overlap"));
            }
            if !shared {
                ordinary(from)?;
            }
            if entry_metadata(to)?.is_some() {
                ordinary(to)?;
            }
            for (other_from, other_to) in moves {
                if other_from == from {
                    continue;
                }
                for other in [other_from, other_to] {
                    if paths_overlap(from, other)? || paths_overlap(to, other)? {
                        return Err(uncertain(to, "two game Library trees overlap"));
                    }
                }
            }
            let mut children = entries(from)?;
            let verified_children = if shared {
                let ownership = LibraryOwnershipSnapshot::load(&mut fence.transaction).await?;
                let selected = shared_children(from, to, &children, &journal.changes, &ownership)?;
                tree.shared_source = Some(SharedSource {
                    entries: children,
                    root_is_alias,
                    other_roots: shared_roots.clone(),
                });
                children = selected.iter().map(|(path, _)| path.clone()).collect();
                selected
            } else {
                Vec::new()
            };
            for source in &children {
                let destination = to.join(source.file_name().expect("Library entry name"));
                if entry_metadata(&destination)?.is_some() {
                    return Err(uncertain(&destination, "the destination is occupied"));
                }
                let alias = entry_metadata(source)?
                    .is_some_and(|metadata| is_link_or_reparse_point(&metadata));
                let source_identity = copy_identity(source, alias)?;
                if shared
                    && (alias
                        || !verified_children
                            .iter()
                            .any(|(path, key)| path == source && key == &source_identity))
                {
                    return Err(uncertain(source, "the shared Library Mod identity changed"));
                }
                planned.push((
                    source.clone(),
                    destination,
                    source_identity,
                    copy_digest(source, alias)?,
                    alias,
                ));
            }
            if !shared || !children.is_empty() {
                journal.report.moved_directories.push(to.clone());
            }
            tree.children = Some(children);
            journal.trees.push(tree);
        }
        for (source, destination, _, _, alias) in &planned {
            if !alias {
                continue;
            }
            let (target, _) = alias_target(source)?;
            if paths_overlap(&target, destination)? {
                return Err(uncertain(
                    destination,
                    "the planned alias would overlap its own target",
                ));
            }
            for (other_source, other_destination, _, _, other_alias) in &planned {
                if !other_alias
                    && (paths_overlap(&target, other_source)?
                        || paths_overlap(&target, other_destination)?)
                {
                    return Err(uncertain(
                        source,
                        "the alias target would be copied or reclaimed by another part of the move",
                    ));
                }
            }
        }
        // A custom or other game's configured root must not be silently
        // included in a copy or later reclaimed by cleanup.
        let mut retained_aliases = std::collections::HashSet::new();
        for path in configured_roots {
            for (source, destination, _, _, alias) in &planned {
                let overlaps_source = paths_overlap(&path, source)?;
                if *alias && overlaps_source {
                    retained_aliases.insert(source.clone());
                }
                // For a proven shared root only, the source copies were
                // restricted to uniquely owned Mods of the moving Game.
                // Other overlapping roots and all destination conflicts
                // retain the ordinary protection.
                if (!alias && overlaps_source && !shared_roots.contains(&path))
                    || paths_overlap(&path, destination)?
                {
                    return Err(uncertain(
                        &path,
                        "another configured Library owns part of the planned move",
                    ));
                }
            }
        }

        let all_rows = sqlx::query("SELECT id, library_path FROM mods")
            .fetch_all(&mut *fence.transaction)
            .await?;
        for row in all_rows {
            let id: String = row.try_get("id")?;
            if journal.changes.iter().any(|change| change.id == id) {
                continue;
            }
            let path = PathBuf::from(row.try_get::<String, _>("library_path")?);
            for (source, destination, _, _, alias) in &planned {
                let overlaps_source = paths_overlap(&path, source)?;
                if *alias && overlaps_source {
                    retained_aliases.insert(source.clone());
                }
                if (!alias && overlaps_source) || paths_overlap(&path, destination)? {
                    return Err(uncertain(
                        &path,
                        "an unaffected Mod owns part of the planned move",
                    ));
                }
            }
        }
        for (source, destination, source_identity, expected, alias) in planned {
            let parent = destination.parent().expect("destination parent");
            fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
            let root_alias = journal
                .trees
                .iter()
                .any(|tree| tree.root_alias && tree.to == destination);
            let staging_parent = if root_alias {
                parent
            } else {
                parent.parent().unwrap_or(parent)
            };
            let stage_dir = staging_parent.join(format!(".gmm-relocation-{}", Ulid::new()));
            fs::create_dir(&stage_dir).map_err(|e| io_error(&stage_dir, e))?;
            let staging_parent_identity = identity(&stage_dir)?;
            let stage = stage_dir.join("payload");
            if alias {
                let (target, _) = alias_target(&source)?;
                junction::create(&stage, &target)?;
            } else {
                copy_exclusive(&source, &stage)?;
            }
            let retain_alias = retained_aliases.contains(&source);
            let copy = CopyEntry {
                source,
                destination,
                stage_identity: copy_identity(&stage, alias)?,
                staging_parent_identity,
                stage,
                source_identity,
                digest: expected,
                alias,
                retain_alias,
            };
            copy.verify(&copy.source, &copy.source_identity)?;
            copy.verify(&copy.stage, &copy.stage_identity)?;
            journal.copies.push(copy);
            core.crash_point(crash_points::RELOCATE_AFTER_STAGED_COPY);
        }
        let destination_root = if journal.game_scope()?.is_none() {
            moves
                .first()
                .and_then(|(_, to)| to.parent())
                .expect("global move has Game roots")
        } else {
            &moves.first().expect("per-game move has one root").1
        };
        if !journal
            .trees
            .iter()
            .any(|tree| tree.root_alias && tree.to == destination_root)
        {
            fs::create_dir_all(destination_root).map_err(|e| io_error(destination_root, e))?;
        }
        for tree in &mut journal.trees {
            if (tree.children.is_some() || tree.to == destination_root)
                && tree.destination_identity.is_none()
            {
                fs::create_dir_all(&tree.to).map_err(|e| io_error(&tree.to, e))?;
                tree.destination_identity = existing_directory_identity(&tree.to)?;
            }
            tree.verify_before_commit()?;
        }
        journal.report.relocated = journal
            .changes
            .iter()
            .map(|change| change.id.clone())
            .collect();
        Ok(journal)
    }

    fn game_scope(&self) -> Result<Option<GameCode>> {
        if self.setting == settings::keys::library_root() {
            return Ok(None);
        }
        let game = self
            .setting
            .strip_prefix("library.")
            .ok_or_else(|| uncertain(Path::new(JOURNAL_KEY), "the recorded move scope is invalid"))?
            .parse::<GameCode>()?;
        Ok(Some(game))
    }

    fn validate_structure(&self) -> Result<()> {
        let game_scope = self.game_scope()?;
        if Ulid::from_string(&self.token).is_err() {
            return Err(uncertain(
                Path::new(JOURNAL_KEY),
                "the recorded move token is invalid",
            ));
        }
        for tree in &self.trees {
            if let Some(shared) = &tree.shared_source {
                if game_scope.is_none()
                    || tree.root_alias
                    || tree.source_identity.is_none()
                    || shared.other_roots.is_empty()
                    || shared.other_roots.iter().any(|path| !path.is_absolute())
                    || shared
                        .entries
                        .iter()
                        .any(|path| path.parent() != Some(tree.from.as_path()))
                    || !tree.children.as_ref().is_some_and(|children| {
                        children.iter().all(|child| shared.entries.contains(child))
                    })
                {
                    return Err(uncertain(
                        &tree.from,
                        "the recorded shared Library plan is invalid",
                    ));
                }
            }
        }
        let expected_count: usize = self
            .trees
            .iter()
            .filter_map(|tree| tree.children.as_ref())
            .map(Vec::len)
            .sum();
        if expected_count != self.copies.len() {
            return Err(uncertain(
                Path::new(JOURNAL_KEY),
                "the copy plan is incomplete",
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for copy in &self.copies {
            let owner = self.trees.iter().find(|tree| {
                tree.children
                    .as_ref()
                    .is_some_and(|children| children.contains(&copy.source))
            });
            let Some(tree) = owner else {
                return Err(uncertain(
                    &copy.source,
                    "the copy has no recorded game tree",
                ));
            };
            let stage_parent = copy
                .stage
                .parent()
                .ok_or_else(|| uncertain(&copy.stage, "the stage parent is invalid"))?;
            let root_alias = tree.root_alias
                && copy.alias
                && copy.source == tree.from
                && copy.destination == tree.to;
            let ordinary_entry = !tree.root_alias
                && copy.source.parent() == Some(tree.from.as_path())
                && copy.destination.parent() == Some(tree.to.as_path())
                && copy.source.file_name() == copy.destination.file_name();
            let shared_entry = tree.shared_source.is_none()
                || (!copy.alias
                    && self.changes.iter().any(|change| {
                        change.new == copy.destination
                            && copy.destination.file_name()
                                == Some(std::ffi::OsStr::new(&change.id))
                            && Ulid::from_string(&change.id).is_ok()
                    }));
            if !copy.source.is_absolute()
                || !copy.destination.is_absolute()
                || !copy.stage.is_absolute()
                || !(root_alias || ordinary_entry)
                || !shared_entry
                || copy.stage.file_name() != Some(std::ffi::OsStr::new("payload"))
                || stage_parent.parent() != Some(tree.to.parent().unwrap_or(&tree.to))
                || !stage_parent
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix(".gmm-relocation-"))
                    .is_some_and(|token| Ulid::from_string(token).is_ok())
                || DirectoryIdentity::from_durable_key(&copy.source_identity).is_none()
                || DirectoryIdentity::from_durable_key(&copy.stage_identity).is_none()
                || DirectoryIdentity::from_durable_key(&copy.staging_parent_identity).is_none()
                || copy.source_identity == copy.stage_identity
                || (copy.retain_alias && !copy.alias)
                || !seen.insert(&copy.source)
            {
                return Err(uncertain(
                    &copy.source,
                    "the recorded copy ownership is invalid",
                ));
            }
        }
        Ok(())
    }

    async fn verify_rows(&self, connection: &mut SqliteConnection) -> Result<()> {
        for change in &self.changes {
            let expected = if self.committed {
                &change.new
            } else {
                &change.old
            };
            let current: Option<String> =
                sqlx::query_scalar("SELECT library_path FROM mods WHERE id = ?")
                    .bind(&change.id)
                    .fetch_optional(&mut *connection)
                    .await?;
            if current.as_deref().map(Path::new) != Some(expected.as_path()) {
                return Err(uncertain(
                    expected,
                    "a recorded Mod path changed during relocation",
                ));
            }
        }
        Ok(())
    }

    async fn verify_precommit_authority(
        &self,
        core: &Core,
        fence: &mut LibraryMutationFence,
    ) -> Result<()> {
        self.verify_rows(&mut fence.transaction).await?;
        if let Some(previous) = &self.previous_settings {
            if library_settings(fence).await? != *previous {
                return Err(uncertain(
                    Path::new(JOURNAL_KEY),
                    "the original Library settings changed",
                ));
            }
        }
        let global = core.configured_library_root_in_mutation(fence).await?;
        let moves: Vec<_> = match self.game_scope()? {
            Some(game) => {
                let from = core
                    .configured_library_root_for_in_mutation(game, fence)
                    .await?;
                let to = self
                    .value
                    .as_ref()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| global.join(game.as_str()));
                vec![(from, to)]
            }
            None => {
                let next = self
                    .value
                    .as_ref()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| core.default_library_root.clone());
                super::games::GAME_PROFILES
                    .iter()
                    .map(|profile| {
                        (
                            global.join(profile.code.as_str()),
                            next.join(profile.code.as_str()),
                        )
                    })
                    .collect()
            }
        };
        if moves.len() != self.trees.len()
            || !moves
                .iter()
                .zip(&self.trees)
                .all(|((from, to), tree)| from == &tree.from && to == &tree.to)
        {
            return Err(uncertain(
                Path::new(JOURNAL_KEY),
                "the recorded authoritative Library paths changed",
            ));
        }
        // A legacy journal has no raw setting snapshot. Only verify moved
        // overrides whose current old spelling maps literally to the recorded
        // destination; no disk access is needed to cancel a prepared move.
        if self.previous_settings.is_none() {
            for (key, destination) in &self.overrides {
                let current = settings::get(&mut *fence.transaction, key)
                    .await?
                    .map(PathBuf::from);
                let matches = current.as_ref().is_some_and(|current| {
                    moves.iter().any(|(from, to)| {
                        super::relocation_suffix(current, from)
                            .is_some_and(|suffix| to.join(suffix) == *destination)
                    })
                });
                if !matches {
                    return Err(uncertain(
                        Path::new(JOURNAL_KEY),
                        "the original Library override cannot be verified",
                    ));
                }
            }
        }
        Ok(())
    }

    async fn store(&self, connection: &mut SqliteConnection) -> Result<()> {
        let json = serde_json::to_string(self)
            .map_err(|e| uncertain(Path::new(JOURNAL_KEY), &e.to_string()))?;
        settings::put(connection, JOURNAL_KEY, Some(&json)).await
    }
}

fn decode_journal(json: &str) -> Result<MoveJournal> {
    serde_json::from_str(json).map_err(|e| uncertain(Path::new(JOURNAL_KEY), &e.to_string()))
}

impl Core {
    /// The exact pending request can be retried or, before authority switches,
    /// explicitly cancelled through the normal Settings API.
    pub async fn pending_library_move(&self) -> Result<Option<PendingLibraryMove>> {
        let Some(json) = settings::get(&self.pool, JOURNAL_KEY).await? else {
            return Ok(None);
        };
        let journal = decode_journal(&json)?;
        Ok(Some(PendingLibraryMove {
            game: journal.game_scope()?,
            path: journal.value,
            token: journal.token,
            can_cancel: !journal.committed,
        }))
    }

    pub async fn cancel_library_move(&self, token: &str) -> Result<()> {
        let mut fence = self
            .begin_library_mutation(LibraryMutation::ResumeLibraryMove)
            .await?;
        let Some(json) = settings::get(&mut *fence.transaction, JOURNAL_KEY).await? else {
            return match MoveOutcome::load(&mut fence.transaction).await? {
                Some(MoveOutcome::Cancelled { token: cancelled }) if cancelled == token => Ok(()),
                Some(MoveOutcome::Completed {
                    token: completed, ..
                }) if completed == token => Err(Error::LibraryRelocationAlreadyCommitted),
                _ => Err(Error::LibraryRelocationRequestChanged),
            };
        };
        let journal = decode_journal(&json)?;
        if journal.token != token {
            return Err(Error::LibraryRelocationRequestChanged);
        }
        if journal.committed {
            return Err(Error::LibraryRelocationAlreadyCommitted);
        }
        journal.validate_structure()?;
        journal.verify_precommit_authority(self, &mut fence).await?;
        // Prepared moves never change originals, authority or links. Retire
        // only the bookkeeping, atomically with a cancellation receipt. Do
        // not inspect, reclaim or publish any destination or staged entry.
        MoveOutcome::Cancelled {
            token: journal.token,
        }
        .store(&mut fence.transaction)
        .await?;
        settings::put(&mut *fence.transaction, JOURNAL_KEY, None).await?;
        fence.commit().await
    }

    pub async fn retry_library_move(&self, token: &str) -> Result<MoveReport> {
        self.resume_library_move_for(token)
            .await
            .map(|(_, _, report)| report)
    }

    pub(super) async fn commit_prepared_library_move(
        &self,
        journal: MoveJournal,
        mut fence: LibraryMutationFence,
    ) -> Result<MoveReport> {
        journal.validate_structure()?;
        journal.store(&mut fence.transaction).await?;
        fence.commit().await?;
        self.crash_point(crash_points::RELOCATE_AFTER_PREPARED_JOURNAL);
        let report = self.retry_library_move(&journal.token).await?;
        if report.failed_junction_restores.is_empty() {
            self.crash_point(crash_points::RELOCATE_AFTER_FENCE_COMMIT);
        }
        Ok(report)
    }

    pub(super) async fn resume_library_move(
        &self,
    ) -> Result<Option<(String, Option<String>, MoveReport)>> {
        self.snapshot_library_move_request()
            .await
            .map(|snapshot| snapshot.resumed)
    }

    /// Bind even a fresh request to the journal and last terminal outcome
    /// observed before it waits for the writer fence. A request queued before
    /// a cancellation cannot silently become a new move after cancellation.
    pub(super) async fn snapshot_library_move_request(&self) -> Result<LibraryMoveRequestSnapshot> {
        let mut snapshot = self.pool.begin().await?;
        let json = settings::get(&mut *snapshot, JOURNAL_KEY).await?;
        let outcome = settings::get(&mut *snapshot, OUTCOME_KEY).await?;
        snapshot.commit().await?;
        let Some(json) = json else {
            return Ok(LibraryMoveRequestSnapshot {
                resumed: None,
                expected_outcome: outcome,
            });
        };
        let journal = decode_journal(&json)?;
        let (setting, value, report) = self.resume_library_move_for(&journal.token).await?;
        // A successful recovery can be followed by a different explicit
        // setting request, but only while its completion is still current.
        let expected_outcome = if report.failed_junction_restores.is_empty() {
            Some(
                serde_json::to_string(&MoveOutcome::Completed {
                    token: journal.token,
                    setting: setting.clone(),
                    value: value.clone(),
                    report: report.clone(),
                })
                .map_err(|e| uncertain(Path::new(OUTCOME_KEY), &e.to_string()))?,
            )
        } else {
            outcome
        };
        Ok(LibraryMoveRequestSnapshot {
            resumed: Some((setting, value, report)),
            expected_outcome,
        })
    }

    pub(super) async fn verify_library_move_request(
        &self,
        expected_outcome: &Option<String>,
        fence: &mut LibraryMutationFence,
    ) -> Result<()> {
        if settings::get(&mut *fence.transaction, OUTCOME_KEY).await? != *expected_outcome {
            return Err(Error::LibraryRelocationRequestChanged);
        }
        Ok(())
    }

    async fn resume_library_move_for(
        &self,
        expected_token: &str,
    ) -> Result<(String, Option<String>, MoveReport)> {
        let mut fence = self
            .begin_library_mutation(LibraryMutation::ResumeLibraryMove)
            .await?;
        let journal = settings::get(&mut *fence.transaction, JOURNAL_KEY)
            .await?
            .map(|json| decode_journal(&json))
            .transpose()?;
        let Some(mut journal) = journal.filter(|journal| journal.token == expected_token) else {
            return match MoveOutcome::load(&mut fence.transaction).await? {
                Some(MoveOutcome::Completed {
                    token,
                    setting,
                    value,
                    report,
                }) if token == expected_token => Ok((setting, value, report)),
                Some(MoveOutcome::Cancelled { token }) if token == expected_token => {
                    Err(Error::LibraryRelocationCancelled)
                }
                _ => Err(Error::LibraryRelocationRequestChanged),
            };
        };
        journal.validate_structure()?;
        if !journal.committed && journal.previous_settings.is_some() {
            journal.verify_precommit_authority(self, &mut fence).await?;
        } else {
            journal.verify_rows(&mut fence.transaction).await?;
        }
        if !journal.committed {
            for tree in &journal.trees {
                tree.verify_before_commit()?;
            }
            for copy in &journal.copies {
                copy.publish()?;
            }
            for copy in &journal.copies {
                copy.verify(&copy.source, &copy.source_identity)?;
                copy.verify(&copy.destination, &copy.stage_identity)?;
            }
            for tree in &journal.trees {
                tree.verify_before_commit()?;
                tree.verify_destination()?;
            }
            for change in &journal.changes {
                sqlx::query("UPDATE mods SET library_path = ? WHERE id = ?")
                    .bind(change.new.to_string_lossy().as_ref())
                    .bind(&change.id)
                    .execute(&mut *fence.transaction)
                    .await?;
            }
            for (key, destination) in &journal.overrides {
                settings::put(
                    &mut *fence.transaction,
                    key,
                    Some(destination.to_string_lossy().as_ref()),
                )
                .await?;
            }
            settings::put(
                &mut *fence.transaction,
                &journal.setting,
                journal.value.as_deref(),
            )
            .await?;
            journal.committed = true;
            journal.store(&mut fence.transaction).await?;
            fence.commit().await?;
            self.crash_point(crash_points::RELOCATE_AFTER_AUTHORITY_COMMIT);
            // The journal blocks Library writers and game launches across the
            // commit boundary. Reacquire it before any link or cleanup work.
            return Box::pin(self.resume_library_move_for(&journal.token)).await;
        }
        for tree in &journal.trees {
            tree.verify_destination()?;
        }
        for copy in &journal.copies {
            copy.verify(&copy.destination, &copy.stage_identity)?;
        }
        let mut report = journal.report.clone();
        for deployment in &journal.links {
            if let Err(error) = deployment.restore(self) {
                report
                    .failed_junction_restores
                    .push(JunctionRestoreFailure {
                        mod_id: deployment.id.clone(),
                        game: deployment.game,
                        kind: error.surface_failure_kind(),
                        error: error.to_string(),
                    });
            }
        }
        if report.failed_junction_restores.is_empty() {
            for tree in &journal.trees {
                tree.verify_cleanup_root()?;
            }
            for copy in &journal.copies {
                copy.clean_source(&mut fence)?;
                copy.clean_stage(&mut fence)?;
            }
            MoveOutcome::Completed {
                token: journal.token.clone(),
                setting: journal.setting.clone(),
                value: journal.value.clone(),
                report: report.clone(),
            }
            .store(&mut fence.transaction)
            .await?;
            settings::put(&mut *fence.transaction, JOURNAL_KEY, None).await?;
        }
        fence.commit().await?;
        Ok((journal.setting, journal.value, report))
    }
}
