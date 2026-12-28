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
use std::io::{Read as _, Seek as _};
use std::path::Path;
use std::ptr;
use std::time::Duration;

use gmm_lib::core::instance_lock::{self, InstanceLock, LOCK_FILE_NAME};
use gmm_lib::core::zip_import::{self, ImportZipOptions};
use serde::{Deserialize, Serialize};
use ulid::Ulid;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_WRITE_DATA, SYNCHRONIZE,
};

use crate::windows_files::{
    create_dir, create_pinned, normalized_handle_path, ntstatus_to_io, read_open_regular,
    regular_identity, sha256_hex, AnchoredDir, FileIdentity, Fingerprint, RenameError,
    FILE_NON_DIRECTORY_FILE, FILE_READ_DATA, READ_LIMIT,
};
use crate::windows_process::{Fixture, Job};
use crate::{archive, private};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The explicit save choice for a folder handoff.
pub enum FolderSave<'a> {
    Backup(&'a str),
    NoSaveYet,
}

const STATE: &str = "first-use-state-v1.json";
const FENCE: &str = "running.lock";
const GAME: &str = "game";
const CONTENT: &str = "content";
const ARCHIVE: &str = "archive.zip";
const RECEIPT: &str = "receipt.json";
const SAVE_PREFIX: &str = "save-";
const COPY_PREFIX: &str = "copy-";
const FOLDER_SAVE_REQUIRED: &str = "folder-save-required-v1";
/// Test switch: end the process after a stage is complete, before its publish.
const INTERRUPT: &str = "GMM_FIRST_USE_TEST_INTERRUPT_BEFORE_PUBLISH";
const INTERRUPTED: i32 = 77;
const ZIP_OPTIONS: ImportZipOptions = ImportZipOptions {
    max_uncompressed_bytes: READ_LIMIT,
    max_entries: archive::MAX_ENTRIES as u32,
};
const OPEN_FILE: u32 =
    FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Owner {
    path: String,
    directory: FileIdentity,
    lock: FileIdentity,
    fence: FileIdentity,
    token: String,
}

/// One extracted file, by its path below the content directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct GameFile {
    path: String,
    file: Fingerprint,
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

/// A directory and everything above it, held against rename and deletion.
struct Held {
    dir: AnchoredDir,
    above: Vec<AnchoredDir>,
}

impl Held {
    /// Open a caller's directory. Only its one exact spelling is accepted: a
    /// link, short name, other case or mapped drive has a different one.
    fn open(path: &Path) -> Result<Self> {
        let text = path.to_str().ok_or("the path is not valid Unicode")?;
        let dir = AnchoredDir::open(path)?;
        if dir.canonical != format!(r"\\?\{text}") {
            return Err(format!(
                "refusing {text:?}: use the exact full path {:?}",
                dir.canonical.trim_start_matches(r"\\?\")
            )
            .into());
        }
        let above = dir
            .path
            .ancestors()
            .skip(1)
            .map(AnchoredDir::open)
            .collect::<std::io::Result<Vec<_>>>()?;
        if normalized_handle_path(&dir.handle)? != dir.canonical {
            return Err("a directory moved while it was opened".into());
        }
        Ok(Self { dir, above })
    }

    fn is_or_is_below(&self, directory: FileIdentity) -> bool {
        self.dir.identity == directory || self.above.iter().any(|dir| dir.identity == directory)
    }
}

fn split(path: &Path) -> Result<(&Path, &str)> {
    let name = path.file_name().and_then(|name| name.to_str());
    match (path.parent(), name) {
        // `file_name` ignores trailing separators and dots, so compare spelling.
        (Some(parent), Some(name)) if parent.join(name).as_os_str() == path.as_os_str() => {
            Ok((parent, name))
        }
        _ => Err("expected the full path of one file or directory".into()),
    }
}

/// A caller's file, open for reading. Nobody can write, rename or delete it
/// while this lives, and a file that is already open for writing is refused.
struct Source {
    held: Held,
    file: File,
    identity: FileIdentity,
    path: String,
    name: String,
    bytes: Vec<u8>,
}

impl Source {
    fn open(path: &Path) -> Result<Self> {
        let (parent, name) = split(path)?;
        let held = Held::open(parent)?;
        crate::windows_files::require_simple_name(name)?;
        let file = held
            .dir
            .nt_open_relative(
                name,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ,
                OPEN_FILE,
            )
            .map_err(|status| {
                let error = ntstatus_to_io(status);
                match error.raw_os_error() {
                    Some(code) if code == ERROR_SHARING_VIOLATION as i32 => {
                        format!("{name:?} is in use; close the program that has it open")
                    }
                    _ => format!("cannot open {name:?}: {error}"),
                }
            })?;
        let identity = regular_identity(&file)?;
        let canonical = normalized_handle_path(&file)?;
        if Path::new(&canonical) != held.dir.path.join(name) {
            return Err(format!("refusing {name:?}: use the file's exact name").into());
        }
        let bytes = read_all(&file, READ_LIMIT)?;
        Ok(Self {
            path: path.to_str().ok_or("the path is not valid Unicode")?.into(),
            name: name.into(),
            held,
            file,
            identity,
            bytes,
        })
    }

    /// Read the still open file again and compare.
    fn check_unchanged(&mut self) -> Result<()> {
        self.file.rewind()?;
        if regular_identity(&self.file)? != self.identity
            || read_all(&self.file, READ_LIMIT)? != self.bytes
        {
            return Err("the source file changed while it was used".into());
        }
        Ok(())
    }
}

fn read_all(mut file: &File, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(format!("larger than the limit of {READ_LIMIT} bytes").into());
    }
    Ok(bytes)
}

/// Every file and directory below a content directory, all held open: no
/// listed file can be written, and nothing listed can be renamed or deleted.
/// What is on disk is held to the limits of an archive: its paths and depth by
/// `budget`, and the bytes of all files together by `READ_LIMIT`.
#[derive(Default)]
struct Tree {
    directories: Vec<String>,
    files: Vec<GameFile>,
    held_files: Vec<File>,
    held_directories: Vec<AnchoredDir>,
    budget: archive::Budget,
    bytes: u64,
}

impl Tree {
    fn hold(content: &AnchoredDir) -> Result<Self> {
        let mut tree = Self::default();
        tree.add(content, "")?;
        tree.directories.sort();
        tree.files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(tree)
    }

    fn add(&mut self, dir: &AnchoredDir, prefix: &str) -> Result<()> {
        for entry in fs::read_dir(&dir.path)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or("an extracted name is not Unicode")?;
            let path = format!("{prefix}{name}");
            self.budget.charge(&path)?;
            if entry.file_type()?.is_dir() {
                let child = dir.open_child_dir(name)?;
                self.add(&child, &format!("{path}/"))?;
                self.directories.push(path);
                self.held_directories.push(child);
            } else {
                let file = dir
                    .nt_open_relative(
                        name,
                        FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                        FILE_SHARE_READ,
                        OPEN_FILE,
                    )
                    .map_err(ntstatus_to_io)?;
                let identity = regular_identity(&file)?;
                // The rest of the total, which each read stays within.
                let bytes = read_all(&file, READ_LIMIT - self.bytes)?;
                self.bytes += bytes.len() as u64;
                let file_record = Fingerprint {
                    identity,
                    sha256: sha256_hex(&bytes),
                };
                self.files.push(GameFile {
                    path,
                    file: file_record,
                });
                self.held_files.push(file);
            }
        }
        Ok(())
    }
}

/// What an archive will create: directories, then files, sorted. Its caller has
/// run `archive::check`, so the entries read here are few and short.
fn plan(zip: &Path) -> Result<(Vec<String>, Vec<String>)> {
    let (mut directories, mut files) = (BTreeSet::new(), Vec::new());
    let mut budget = archive::Budget::default();
    for entry in zip_import::entry_names(zip, ZIP_OPTIONS)? {
        let parts: Vec<&str> = entry
            .path
            .components()
            .map(|part| part.as_os_str().to_str().ok_or("a name is not Unicode"))
            .collect::<std::result::Result<_, _>>()?;
        let parents = parts.len() - usize::from(!entry.is_dir);
        for end in 1..=parents {
            let directory = parts[..end].join("/");
            if !directories.contains(&directory) {
                budget.charge(&directory)?;
                directories.insert(directory);
            }
        }
        if !entry.is_dir {
            let file = parts.join("/");
            budget.charge(&file)?;
            files.push(file);
        }
    }
    files.sort();
    if files.is_empty() {
        return Err("the archive has no files to import".into());
    }
    Ok((directories.into_iter().collect(), files))
}

/// Read and check a ZIP. Writes nothing.
pub fn inspect(zip: &Path) -> Result<()> {
    let source = Source::open(zip)?;
    archive::check(&source.bytes)?;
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
                Err(RenameError::Other { io, .. }) => {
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
        archive::check(&source.bytes)?;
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

    /// Verify the import before backing up the user's one selected save.
    /// The backup ID printed by `backup` is the input to a later handoff.
    pub fn prepare_folder(&self, save: &Path) -> Result<()> {
        let _game = self.game()?;
        // Once a save was selected, a failed backup must not make the
        // no-save choice available. Keep the marker even when backup fails.
        if self.root().is_proven_absent(FOLDER_SAVE_REQUIRED)? {
            private::write_file(self.root(), FOLDER_SAVE_REQUIRED, b"save required\n")?;
        }
        self.backup(save, "folder").map_err(|error| {
            format!(
                "selected save could not be backed up (one file outside state required): {error}"
            )
            .into()
        })
    }

    /// Recheck the selected save and imported game immediately before sending
    /// the exact content directory to the folder opener. Keep their handles
    /// alive through the call. The opener never receives a ZIP entry name.
    pub fn open_folder(
        &self,
        selection: FolderSave<'_>,
        open: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let save_required = !self.root().is_proven_absent(FOLDER_SAVE_REQUIRED)?;
        let protected = match selection {
            FolderSave::Backup(id) => {
                if !save_required {
                    return Err("select and prepare a save before opening the folder".into());
                }
                backup_id(id)?;
                let backup = self.save_at(id, id)?;
                let source = Source::open(Path::new(&backup.record.source_path))?;
                if source.held.is_or_is_below(self.root().identity)
                    || self.held.is_or_is_below(source.held.dir.identity)
                    || source.identity != backup.record.source
                    || source.bytes != backup.bytes
                {
                    return Err(
                        "selected save does not match its verified backup; prepare a new backup"
                            .into(),
                    );
                }
                Some((backup, source))
            }
            FolderSave::NoSaveYet => {
                if save_required {
                    return Err(
                        "a save was selected; prepare a verified backup before opening the folder"
                            .into(),
                    );
                }
                None
            }
        };

        let game_dir = self.root().open_child_dir(GAME)?;
        let (game, content, _tree) = self.game()?;
        if game_dir.identity != game.directory {
            return Err("the imported game directory changed".into());
        }
        let folder = content
            .canonical
            .strip_prefix(r"\\?\")
            .ok_or("expected a local game folder")?;
        // Explorer takes an ordinary DOS path. Confirm that spelling opens
        // the very same directory before handing it to the native API.
        let folder = Path::new(folder);
        let exact = Held::open(folder)?;
        if exact.dir.identity != content.identity {
            return Err("the Explorer path does not identify the verified game folder".into());
        }
        open(folder)?;
        if protected.is_some() {
            println!("selected save backed up and verified");
        } else {
            println!("no save yet; no save protection for this handoff");
        }
        Ok(())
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
