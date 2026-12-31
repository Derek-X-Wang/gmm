//! The four steps on Windows: import a ZIP, launch a program from it, and back
//! up a save, each as its own command on one private state directory.
//!
//! Every write goes to a new stage inside the state directory. It is verified
//! there and then published under its final name by a rename that cannot
//! replace anything. Stages of failed or interrupted runs stay for inspection;
//! nothing is deleted. The ZIP and the save are opened for reading only.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::path::Path;
use std::ptr;
use std::time::Duration;

use gmm_lib::core::instance_lock::{self, InstanceLock, LOCK_FILE_NAME};
use gmm_lib::core::zip_import;
use serde::{Deserialize, Serialize};
use ulid::Ulid;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_WRITE_DATA, SYNCHRONIZE};

use crate::windows_files::{
    create_dir, create_pinned, normalized_handle_path, ntstatus_to_io, read_open_regular,
    regular_identity, sha256_hex, AnchoredDir, FileIdentity, Fingerprint, RenameError,
    FILE_READ_DATA, READ_LIMIT,
};
use crate::windows_process::{Fixture, Job};
use crate::{archive, private, reinstall_archive, stream, windows_files};

#[path = "../../src/zip_game_install/common.rs"]
mod common;
use common::*;

#[path = "../../src/zip_game_install/reinstall_layout.rs"]
mod reinstall_layout;

#[path = "../../src/zip_game_install/picker_locations.rs"]
#[allow(dead_code)] // The example only uses the held directory boundary.
mod picker_locations;

#[path = "../../src/zip_game_install/verified_export.rs"]
mod verified_export;

#[path = "install_play.rs"]
pub mod install_play;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const STATE: &str = "first-use-state-v1.json";
const FENCE: &str = "running.lock";
const GAME: &str = "game";
const CONTENT: &str = "content";
const ARCHIVE: &str = "archive.zip";
const RECEIPT: &str = "receipt.json";
const SAVE_PREFIX: &str = "save-";
const COPY_PREFIX: &str = "copy-";
/// Test switch: end the process after a stage is complete, before its publish.
const INTERRUPT: &str = "GMM_FIRST_USE_TEST_INTERRUPT_BEFORE_PUBLISH";
const INTERRUPTED: i32 = 77;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Owner {
    path: String,
    directory: FileIdentity,
    lock: FileIdentity,
    fence: FileIdentity,
    token: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Game {
    owner: Owner,
    directory: FileIdentity,
    content: FileIdentity,
    archive_sha256: String,
    directories: Vec<String>,
    files: Vec<GameFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Save {
    owner: Owner,
    directory: FileIdentity,
    content: FileIdentity,
    id: String,
    source_path: String,
    source: FileIdentity,
    name: String,
    size: u64,
    file: Fingerprint,
}

/// Verified bytes and the read-only handles that keep their source in place.
struct HeldSave {
    record: Save,
    bytes: Vec<u8>,
    _directory: AnchoredDir,
    _content: AnchoredDir,
    _receipt: File,
    _file: File,
}

fn backup_id(id: &str) -> Result<()> {
    let (label, token) = id
        .strip_prefix(SAVE_PREFIX)
        .and_then(|rest| rest.split_once('-'))
        .ok_or("expected a backup ID")?;
    if label.is_empty()
        || label.len() > 32
        || !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        || token.len() != 26
        || !Ulid::from_string(token).is_ok_and(|parsed| parsed.to_string() == token)
    {
        return Err("expected a backup ID".into());
    }
    Ok(())
}

/// Read and check a ZIP. Writes nothing.
pub fn inspect(zip: &Path) -> Result<()> {
    let source = Source::open(zip)?;
    check_plain_zip(&source.bytes)?;
    // The source cannot change while it is held, so opening it again is safe.
    let (_, files) = plan(zip)?;
    println!("sha256 {}", sha256_hex(&source.bytes));
    for file in files {
        println!("file {file}");
    }
    println!("nothing was written or started");
    Ok(())
}

/// Create the private state directory. It must not exist yet.
pub fn init(path: &Path) -> Result<()> {
    let (parent, name) = split(path)?;
    archive::check_component(name)?;
    let parent = Held::open(parent)?;
    let root = private::create(&parent.dir, name)?;
    let owner = Owner {
        path: root.canonical.clone(),
        directory: root.identity,
        lock: root.write_new_synced(LOCK_FILE_NAME, b"")?.identity,
        fence: root.write_new_synced(FENCE, b"")?.identity,
        token: Ulid::new().to_string(),
    };
    root.write_new_json(STATE, &owner)?;
    println!("created private state directory");
    Ok(())
}

/// The opened state directory. Only one command holds it at a time, and none
/// can while a launched program runs.
pub struct State {
    fence: File,
    _lock: InstanceLock,
    owner: Owner,
    held: Held,
}

impl State {
    pub fn open(path: &Path) -> Result<Self> {
        let held = Held::open(path)?;
        let root = &held.dir;
        private::verify(root)?;
        let owner: Owner = root
            .read_json(STATE)
            .map_err(|error| format!("not a first-use state directory: {error}"))?;
        let recorded = owner.path == root.canonical
            && owner.directory == root.identity
            && owner.lock == root.attribute_identity(LOCK_FILE_NAME)?
            && owner.fence == root.attribute_identity(FENCE)?;
        if !recorded {
            return Err("the state directory was moved, copied or changed".into());
        }
        let lock = instance_lock::acquire(&root.path)?;
        let fence = root
            .nt_open_relative(
                FENCE,
                FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                0,
                OPEN_FILE,
            )
            .map_err(|status| {
                let error = ntstatus_to_io(status);
                format!("a launched program may still be running: {error}")
            })?;
        if regular_identity(&fence)? != owner.fence {
            return Err("the state directory was changed".into());
        }
        Ok(Self {
            fence,
            _lock: lock,
            owner,
            held,
        })
    }

    fn root(&self) -> &AnchoredDir {
        &self.held.dir
    }

    fn stage(&self) -> Result<(String, AnchoredDir, AnchoredDir)> {
        let name = format!("stage-{}", Ulid::new());
        let stage = create_dir(self.root(), &name, ptr::null())?;
        let content = create_dir(&stage, CONTENT, ptr::null())?;
        Ok((name, stage, content))
    }

    /// Give a finished stage its final name, never replacing anything. The
    /// caller has closed every handle inside it.
    fn publish(&self, stage: &str, directory: FileIdentity, name: &str) -> Result<()> {
        if std::env::var_os(INTERRUPT).is_some() {
            eprintln!("test switch: ending before {name} is published");
            std::process::exit(INTERRUPTED);
        }
        let root = self.root();
        for attempt in 1.. {
            match root.rename_no_overwrite(stage, directory, true, name) {
                Ok(()) => break,
                Err(RenameError::Collision { .. }) => {
                    return Err(format!("{name} already exists and was not replaced").into())
                }
                // A virus scanner can hold a new file for a moment.
                Err(RenameError::Other { dos_error, .. })
                    if attempt < 20
                        && [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION].contains(&dos_error) =>
                {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(RenameError::Other { io, .. } | RenameError::SourceRefused(io)) => {
                    return Err(format!("could not publish {name}: {io}").into())
                }
            }
        }
        if root.open_child_dir(name)?.identity != directory {
            return Err("the published directory is not the staged one".into());
        }
        Ok(())
    }

    /// Import the ZIP whose digest `inspect` printed. Starts nothing.
    pub fn import(&self, zip: &Path, expected_sha256: &str) -> Result<()> {
        if !self.root().is_proven_absent(GAME)? {
            return Err("this state directory already has a game; it was not changed".into());
        }
        let mut source = Source::open(zip)?;
        let archive_sha256 = sha256_hex(&source.bytes);
        if archive_sha256 != expected_sha256 {
            return Err(format!("this is not the inspected ZIP: sha256 {archive_sha256}").into());
        }
        check_plain_zip(&source.bytes)?;
        plan(zip)?;

        let (stage_name, stage, content) = self.stage()?;
        let (pin, _) = create_pinned(&stage, ARCHIVE, &source.bytes)?;
        let copy = stage.path.join(ARCHIVE);
        let (directories, files) = plan(&copy)?;
        zip_import::extract(&copy, &content.path, ZIP_OPTIONS)?;
        let tree = Tree::hold(&content)?;
        if tree.directories != directories || !tree.files.iter().map(|f| &f.path).eq(&files) {
            return Err("the extracted files are not the planned ones".into());
        }
        let game = Game {
            owner: self.owner.clone(),
            directory: stage.identity,
            content: content.identity,
            archive_sha256,
            directories,
            files: tree.files.clone(),
        };
        stage.write_new_json(RECEIPT, &game)?;
        source.check_unchanged()?;
        drop((tree, pin, content, stage));
        self.publish(&stage_name, game.directory, GAME)?;
        if self.game()?.0 != game {
            return Err("the imported game changed while it was published".into());
        }
        println!("imported {} files; nothing was started", game.files.len());
        Ok(())
    }

    /// The imported game, with everything it contains verified and held.
    fn game(&self) -> Result<(Game, AnchoredDir, Tree)> {
        if self.root().is_proven_absent(GAME)? {
            return Err("no game has been imported".into());
        }
        let dir = self.root().open_child_dir(GAME)?;
        let game: Game = dir.read_json(RECEIPT)?;
        let content = dir.open_child_dir(CONTENT)?;
        let tree = Tree::hold(&content)?;
        if game.owner != self.owner
            || game.directory != dir.identity
            || game.content != content.identity
            || game.directories != tree.directories
            || game.files != tree.files
            || game.archive_sha256 != dir.read_regular(ARCHIVE)?.0.sha256
        {
            return Err("the imported game changed; it will not be used".into());
        }
        Ok((game, content, tree))
    }

    /// Start `program` only if the caller trusts this exact set of files. The
    /// command line tool has no such set, so there it always refuses.
    pub fn start(&self, program: &str, trusted: Option<(&Job, &Trusted)>) -> Result<Running> {
        let (game, content, tree) = self.game()?;
        let file = game
            .files
            .iter()
            .find(|file| file.path == program)
            .ok_or("no such program in the imported game")?;
        let (job, trusted) = trusted.ok_or(
            "launch refused: this build trusts no program, and running an unknown one \
             has not been shown to be safe; nothing was started",
        )?;
        // Also covers libraries, which Windows would load from this directory.
        let same_files = game
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.file.sha256.as_str()))
            .eq(trusted
                .files
                .iter()
                .map(|(path, sha256)| (path.as_str(), sha256.as_str())));
        if !same_files || trusted.program != program {
            return Err("launch refused: these are not the trusted files".into());
        }
        let (directory, name) = program.rsplit_once('/').unwrap_or(("", program));
        let directory = match directory {
            "" => &content,
            below => {
                let path = content.path.join(below.replace('/', r"\"));
                tree.held_directories
                    .iter()
                    .find(|dir| dir.path == path)
                    .ok_or("the program's directory is not held")?
            }
        };
        let child =
            Fixture::create_suspended(job, directory, name, &trusted.arguments, &self.fence);
        child.resume_if_image_is(file.file.identity)?;
        Ok(Running {
            child,
            _tree: tree,
            _content: content,
        })
    }

    /// Copy one save file into a new, verified backup. The save is only read.
    pub fn backup(&self, save: &Path, label: &str) -> Result<()> {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        if label.is_empty() || label.len() > 32 || !label.bytes().all(plain) {
            return Err("a label is 1 to 32 lower-case letters or digits".into());
        }
        let mut source = Source::open(save)?;
        if source.held.is_or_is_below(self.root().identity)
            || self.held.is_or_is_below(source.held.dir.identity)
        {
            return Err("the save and the state directory must be separate".into());
        }
        if source.bytes.is_empty() {
            return Err("the save is empty; it was not backed up".into());
        }
        // The backup is read back within the same limits.
        archive::Budget::default().charge(&source.name)?;

        let id = format!("{SAVE_PREFIX}{label}-{}", Ulid::new());
        let stage_name = format!("stage-{}", Ulid::new());
        let stage = private::create(self.root(), &stage_name)?;
        let content = private::create(&stage, CONTENT)?;
        let file = private::write_file(&content, &source.name, &source.bytes)?;
        let record = Save {
            owner: self.owner.clone(),
            directory: stage.identity,
            content: content.identity,
            id: id.clone(),
            source_path: source.path.clone(),
            source: source.identity,
            name: source.name.clone(),
            size: source.bytes.len() as u64,
            file,
        };
        private::write_file(&stage, RECEIPT, &serde_json::to_vec(&record)?)?;
        source.check_unchanged()?;
        drop((content, stage));
        if self.save_at(&stage_name, &id)?.record != record {
            return Err("the backup changed while it was staged".into());
        }
        self.publish(&stage_name, record.directory, &id)?;
        if self.save(&id)? != record {
            return Err("the backup changed while it was published".into());
        }
        println!("backup {id}");
        println!("sha256 {}", record.file.sha256);
        Ok(())
    }

    /// Verify one backup from disk.
    fn save(&self, id: &str) -> Result<Save> {
        self.save_at(id, id)
            .map(|held| held.record)
            .map_err(|error| format!("backup {id}: {error}").into())
    }

    fn save_at(&self, name: &str, id: &str) -> Result<HeldSave> {
        let dir = private::open_directory(self.root(), name)?;
        let receipt_file = private::open_file(&dir, RECEIPT)?;
        let (_, receipt) = read_open_regular(&receipt_file)?;
        let save: Save = serde_json::from_slice(&receipt)?;
        let content = private::open_directory(&dir, CONTENT)?;
        if save.owner != self.owner
            || save.id != id
            || save.directory != dir.identity
            || save.content != content.identity
        {
            return Err(format!("backup {id} changed").into());
        }
        // A backup has exactly one save file. Check the name before opening
        // it, and refuse unexpected entries without reading any of their bytes.
        archive::Budget::default().charge(&save.name)?;
        let mut entries = fs::read_dir(&content.path)?;
        let entry = entries.next().transpose()?.ok_or("the backup is empty")?;
        if entry.file_name() != std::ffi::OsStr::new(&save.name) || entries.next().is_some() {
            return Err(format!("backup {id} changed").into());
        }
        let held_file = private::open_file(&content, &save.name)?;
        let (file, bytes) = read_open_regular(&held_file)?;
        if file != save.file || bytes.len() as u64 != save.size {
            return Err(format!("backup {id} changed").into());
        }
        Ok(HeldSave {
            record: save,
            bytes,
            _directory: dir,
            _content: content,
            _receipt: receipt_file,
            _file: held_file,
        })
    }

    /// Make a separate private save copy using only a verified backup. Its
    /// original live path is historical metadata; we never open that path.
    pub fn copy_backup(&self, id: &str) -> Result<()> {
        backup_id(id)?;
        let source = self.save_at(id, id)?;
        let destination = format!("{COPY_PREFIX}{id}");
        let stage_name = format!("stage-{}", Ulid::new());
        let stage = private::create(self.root(), &stage_name)?;
        let content = private::create(&stage, CONTENT)?;
        let file = private::write_file(&content, &source.record.name, &source.bytes)?;
        let record = Save {
            directory: stage.identity,
            content: content.identity,
            id: destination.clone(),
            file,
            ..source.record.clone()
        };
        private::write_file(&stage, RECEIPT, &serde_json::to_vec(&record)?)?;
        drop((content, stage));
        let verify_copy = |name: &str| -> Result<()> {
            let copy = self.save_at(name, &destination)?;
            if copy.record != record || copy.bytes != source.bytes {
                return Err("save copy readback mismatch".into());
            }
            Ok(())
        };
        verify_copy(&stage_name)?;
        self.publish(&stage_name, record.directory, &destination)?;
        verify_copy(&destination)?;
        println!("copy {destination}/content/{}", record.name);
        println!("sha256 {}", record.file.sha256);
        Ok(())
    }

    /// Verify and print every backup. Writes nothing.
    pub fn list(&self) -> Result<()> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.root().path)? {
            let name = entry?.file_name();
            ids.extend(
                name.to_str()
                    .filter(|n| n.starts_with(SAVE_PREFIX))
                    .map(str::to_owned),
            );
        }
        ids.sort();
        for id in ids {
            let save = self.save(&id)?;
            println!(
                "verified {id} {} {} bytes {}",
                save.file.sha256, save.size, save.source_path
            );
        }
        Ok(())
    }
}

/// The exact files a caller vouches for, sorted by path, and what to run.
pub struct Trusted {
    pub program: String,
    pub arguments: Vec<OsString>,
    /// Path and SHA-256.
    pub files: Vec<(String, String)>,
}

/// A started program. Its files stay held until it is gone.
pub struct Running {
    // Read only by the test, the one caller that can start anything.
    #[allow(dead_code)]
    pub child: Fixture,
    _tree: Tree,
    _content: AnchoredDir,
}

#[cfg(test)]
mod tests {
    use super::*;
    use private::fixtures;

    #[test]
    fn inherited_backups_remain_valid_and_restrictive_policy_is_not_repaired() {
        let scratch = tempfile::tempdir().unwrap();
        let exact = fs::canonicalize(scratch.path()).unwrap();
        let base = Path::new(exact.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let root = base.join("state");
        let inputs = base.join("inputs");
        fs::create_dir(&inputs).unwrap();
        let source = inputs.join("slot.dat");
        let original = b"generated legacy save";
        fs::write(&source, original).unwrap();
        init(&root).unwrap();
        let state = State::open(&root).unwrap();

        // Construct the old receipt layout with genuine inherited permissions.
        let legacy = |id: &str, restricted: bool| {
            let source = Source::open(&source).unwrap();
            let dir = fixtures::inherited_dir(state.root(), id);
            let content = fixtures::inherited_dir(&dir, CONTENT);
            let record = Save {
                owner: state.owner.clone(),
                directory: dir.identity,
                content: content.identity,
                id: id.into(),
                source_path: source.path,
                source: source.identity,
                name: source.name,
                size: source.bytes.len() as u64,
                file: fixtures::file(&content, "slot.dat", &source.bytes, restricted),
            };
            fixtures::file(&dir, RECEIPT, &serde_json::to_vec(&record).unwrap(), false);
            record
        };
        let old_id = format!("save-legacy-{}", Ulid::new());
        let old = legacy(&old_id, false);
        assert_eq!(state.save(&old_id).unwrap(), old);
        let old_file = root.join(&old_id).join(CONTENT).join("slot.dat");
        let old_receipt = fs::read(root.join(&old_id).join(RECEIPT)).unwrap();
        let updated = b"generated newer save";
        fs::write(&source, updated).unwrap();
        state.backup(&source, "new").unwrap();
        state.list().unwrap();
        assert_eq!(fs::read(&old_file).unwrap(), original);
        assert_eq!(
            fs::read(root.join(&old_id).join(RECEIPT)).unwrap(),
            old_receipt
        );
        assert_eq!(fs::read(&source).unwrap(), updated);

        // A worker-owned generated backup with a narrower grant is refused.
        // It was born with that descriptor; no existing ACL is ever edited.
        let refused_id = format!("save-refused-{}", Ulid::new());
        legacy(&refused_id, true);
        let dir = private::open_directory(state.root(), &refused_id).unwrap();
        let content = private::open_directory(&dir, CONTENT).unwrap();
        let policy = fixtures::file_policy(&content, "slot.dat");
        let receipt = fs::read(dir.path.join(RECEIPT)).unwrap();
        let refusal = state.save(&refused_id).unwrap_err().to_string();
        assert!(refusal.contains("not private"), "{refusal}");
        let refusal = state.copy_backup(&refused_id).unwrap_err().to_string();
        assert!(refusal.contains("not private"), "{refusal}");
        assert!(!root.join(format!("copy-{refused_id}")).exists());
        assert!(state.list().unwrap_err().to_string().contains(&refused_id));
        assert_eq!(fixtures::file_policy(&content, "slot.dat"), policy);
        assert_eq!(fs::read(content.path.join("slot.dat")).unwrap(), updated);
        assert_eq!(fs::read(dir.path.join(RECEIPT)).unwrap(), receipt);
        assert_eq!(fs::read(old_file).unwrap(), original);
        assert_eq!(fs::read(source).unwrap(), updated);
    }
}
