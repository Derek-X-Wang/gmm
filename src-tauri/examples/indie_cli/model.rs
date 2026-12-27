//! Explicit, single-fixture state. Receipts bind each operation to its
//! directory and file identities. All published generations are retained.

use super::fs::{self as disk, Dir, Identity, Location, SAVE_LIMIT, ZIP_LIMIT};
use super::Result;
use gmm_lib::core::{instance_lock, zip_import};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use ulid::Ulid;

const STATE: &str = "indie-state-v1.json";
const GENERATED: &str = "indie-generated-save-v1.json";
const GAME: &str = "game";
const FIXTURE: &str = "fixture.json";
const SLOT: &str = "slot.dat";
const ACTIVE: &str = "fixture.lock";
const RECEIPT: &str = "receipt.json";
const SELECTION: &str = "selection.json";
const SAVE_SELECTION: &str = "save-selection.json";
const COMPLETE: &str = "complete.json";
const KEPT_LIVE: &str = "kept-live.json";
const KEPT_LIVE_OUTCOME: &str = "closed without completing the restore; live save kept";
const NOTE: &[u8] = b"GMM synthetic indie fixture v1\n";
const EXE: &str = "/proc/self/exe";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Owner {
    root: Location,
    token: String,
    instance: Identity,
    active: Identity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SaveDir {
    owner: Owner,
    directory: Location,
    initial_slot: Identity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Fingerprint {
    identity: Identity,
    sha256: String,
}

impl Fingerprint {
    fn of(dir: &Dir, name: &str, limit: u64) -> Result<Self> {
        let file = dir.file(name)?;
        Ok(Self {
            identity: disk::identity(&file)?,
            sha256: disk::hash(file, limit)?,
        })
    }

    fn matches(&self, dir: &Dir, name: &str, limit: u64) -> Result<()> {
        if Self::of(dir, name, limit)? != *self {
            return Err(format!("{name}: identity or digest changed").into());
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Game {
    owner: Owner,
    directory: Identity,
    content: Identity,
    fixture: Fingerprint,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Backup {
    save: SaveDir,
    directory: Identity,
    generation: String,
    bytes: Fingerprint,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Restore {
    save: SaveDir,
    directory: Identity,
    generation: String,
    old: Fingerprint,
    new: Fingerprint,
    pre_copy: Fingerprint,
    external_stage: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct EditedSave {
    restore: Restore,
    directory: Identity,
    name: String,
    live: Fingerprint,
    bytes: Fingerprint,
}

/// The terminal receipt of an interrupted restore that was closed, not
/// completed. The live digest is the one seen when it was closed; the save may
/// be edited afterwards.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct KeptLive {
    outcome: String,
    restore: Restore,
    live: Fingerprint,
}

pub struct Store {
    root: Dir,
    owner: Owner,
    _lock: instance_lock::InstanceLock,
    active: File,
}

impl Store {
    pub fn init(path: &Path) -> Result<()> {
        let root = Dir::create_absolute(path)?;
        let instance = root.new_file(instance_lock::LOCK_FILE_NAME)?;
        let active = root.new_file(ACTIVE)?;
        instance.sync_all()?;
        active.sync_all()?;
        let owner = Owner {
            root: root.location(path)?,
            token: Ulid::new().to_string(),
            instance: disk::identity(&instance)?,
            active: disk::identity(&active)?,
        };
        write_json(&root, STATE, &owner)?;
        println!("initialized synthetic indie state");
        Ok(())
    }

    pub fn open(path: &Path) -> Result<Self> {
        let root = Dir::open(path)?;
        root.private()?;
        let owner: Owner = json(&root, STATE)?;
        if owner.root.path != path {
            return Err("state alias refused".into());
        }
        root.check_location(&owner.root)?;
        if disk::identity(&root.file(instance_lock::LOCK_FILE_NAME)?)? != owner.instance {
            return Err("instance lock identity changed".into());
        }
        let lock = instance_lock::acquire(&root.path())?;
        let active = root.file(ACTIVE)?;
        disk::flock(&active)?;
        let store = Self {
            root,
            owner,
            _lock: lock,
            active,
        };
        store.check()?;
        Ok(store)
    }

    fn check(&self) -> Result<()> {
        self.root.check_location(&self.owner.root)?;
        if json::<Owner>(&self.root, STATE)? != self.owner
            || disk::identity(&self.root.file(instance_lock::LOCK_FILE_NAME)?)?
                != self.owner.instance
            || disk::identity(&self.root.file(ACTIVE)?)? != self.owner.active
            || disk::identity(&self.active)? != self.owner.active
        {
            return Err("state or lock ownership changed".into());
        }
        Ok(())
    }

    fn stage(&self) -> Result<(String, Dir)> {
        self.check()?;
        let name = format!("stage-{}", Ulid::new());
        let dir = self.root.create(Path::new(&name))?;
        Ok((name, dir))
    }

    fn publish(&self, stage: &str, dir: &Dir, name: &str) -> Result<()> {
        self.check()?;
        let id = dir.identity()?;
        if self.root.child(Path::new(stage))?.identity()? != id {
            return Err("stage ownership changed".into());
        }
        dir.sync()?;
        self.root.publish(stage, name)?;
        if self.root.child(Path::new(name))?.identity()? != id {
            return Err("published directory identity changed".into());
        }
        self.check()
    }

    fn record<T: Serialize + DeserializeOwned + PartialEq>(
        &self,
        dir: &Dir,
        name: &str,
        record: &T,
    ) -> Result<()> {
        let temp = format!("stage-record-{}", Ulid::new());
        write_json(dir, &temp, record)?;
        if json::<T>(dir, &temp)? != *record {
            return Err("record readback mismatch".into());
        }
        self.check()?;
        dir.publish(&temp, name)?;
        if json::<T>(dir, name)? != *record {
            return Err("published record mismatch".into());
        }
        Ok(())
    }

    pub fn generate_zip(&self, path: &Path) -> Result<()> {
        let (parent, name) = disk::parent_and_name(path)?;
        let name = name.to_str().ok_or("UTF-8 name required")?;
        let file = parent.new_file(name)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file(FIXTURE, options)?;
        zip.write_all(&trusted_descriptor()?)?;
        zip.start_file("fixture.txt", options)?;
        zip.write_all(NOTE)?;
        zip.finish()?.sync_all()?;
        parent.sync()?;
        println!("generated synthetic ZIP");
        Ok(())
    }

    pub fn generate_save(&self, path: &Path) -> Result<()> {
        self.require_external(path)?;
        let dir = Dir::create_absolute(path)?;
        self.check_external_identity(&dir)?;
        dir.write(SLOT, b"synthetic initial save\n")?;
        let save = SaveDir {
            owner: self.owner.clone(),
            directory: dir.location(path)?,
            initial_slot: disk::identity(&dir.file(SLOT)?)?,
        };
        write_json(&dir, GENERATED, &save)?;
        println!("generated external synthetic save directory");
        Ok(())
    }

    fn require_external(&self, path: &Path) -> Result<()> {
        let root = &self.owner.root.path;
        if path.starts_with(root) || root.starts_with(path) {
            return Err("save directory must be separate from the state directory".into());
        }
        // The generated directory must also be outside the state by
        // filesystem identity, even if an alternate spelling is supplied.
        for ancestor in path.ancestors().skip(1) {
            if Dir::open(ancestor)?.identity()? == self.owner.root.identity {
                return Err("save directory has a state-directory ancestor".into());
            }
        }
        Ok(())
    }

    fn check_external_identity(&self, dir: &Dir) -> Result<()> {
        for ancestor in self.owner.root.path.ancestors() {
            if Dir::open(ancestor)?.identity()? == dir.identity()? {
                return Err("save directory aliases state or its ancestor".into());
            }
        }
        Ok(())
    }

    pub fn add(&self, path: &Path) -> Result<()> {
        if self.root.present(GAME)? {
            return Err("this slice supports one added fixture per data directory".into());
        }
        let (parent, name) = disk::parent_and_name(path)?;
        let source = disk::read(
            parent.file(name.to_str().ok_or("UTF-8 name required")?)?,
            ZIP_LIMIT,
        )?;
        let (stage_name, stage) = self.stage()?;
        // Snapshot the input before the shared validator opens it twice.
        stage.write("archive.zip", &source)?;
        let archive = stage.file("archive.zip")?;
        let archive_path = disk::fd_path(&archive);
        let opts = zip_import::ImportZipOptions {
            max_uncompressed_bytes: ZIP_LIMIT,
            max_entries: 4,
        };
        let entries = zip_import::entry_names(&archive_path, opts)?;
        let mut names: Vec<_> = entries
            .iter()
            .map(|entry| (entry.path.as_path(), entry.is_dir))
            .collect();
        names.sort();
        if names
            != [
                (Path::new(FIXTURE), false),
                (Path::new("fixture.txt"), false),
            ]
        {
            return Err("expected exactly the two synthetic fixture entries".into());
        }
        let content = stage.create(Path::new("content"))?;
        zip_import::extract(&archive_path, &content.path(), opts)?;
        let fixture = Fingerprint::of(&content, FIXTURE, ZIP_LIMIT)?;
        if disk::read(content.file(FIXTURE)?, SAVE_LIMIT)? != trusted_descriptor()?
            || disk::read(content.file("fixture.txt")?, SAVE_LIMIT)? != NOTE
        {
            return Err("ZIP does not match this source-built fixture".into());
        }
        content.file(FIXTURE)?.sync_all()?;
        content.file("fixture.txt")?.sync_all()?;
        content.sync()?;
        let game = Game {
            owner: self.owner.clone(),
            directory: stage.identity()?,
            content: content.identity()?,
            fixture,
        };
        write_json(&stage, RECEIPT, &game)?;
        self.publish(&stage_name, &stage, GAME)?;
        self.game()?;
        println!("added verified synthetic ZIP");
        Ok(())
    }

    fn game(&self) -> Result<Game> {
        let dir = self.root.child(Path::new(GAME))?;
        dir.private()?;
        let game: Game = json(&dir, RECEIPT)?;
        let content = dir.child(Path::new("content"))?;
        content.private()?;
        if game.owner != self.owner
            || game.directory != dir.identity()?
            || game.content != content.identity()?
        {
            return Err("game ownership changed".into());
        }
        game.fixture.matches(&content, FIXTURE, ZIP_LIMIT)?;
        if disk::read(content.file(FIXTURE)?, SAVE_LIMIT)? != trusted_descriptor()? {
            return Err("fixture descriptor differs from the running source build".into());
        }
        Ok(game)
    }

    pub fn select(&self) -> Result<()> {
        let game = self.game()?;
        self.record(&self.root, SELECTION, &game)?;
        println!("selected fixture.json");
        Ok(())
    }

    pub fn launch(&self) -> Result<()> {
        let game = self.game()?;
        if json::<Game>(&self.root, SELECTION)? != game {
            return Err("explicit fixture selection missing or changed".into());
        }
        self.check()?;
        // Never use the ZIP path as a program, even after verification.
        // /proc/self/exe names the kernel-pinned running source build.
        // The inherited independent flock survives a killed launcher.
        let inherited = disk::inherit(&self.active)?;
        let status = Command::new(EXE)
            .arg("--synthetic-fixture")
            .env_clear()
            .current_dir("/")
            .status()?;
        drop(inherited);
        if !status.success() {
            return Err(format!("synthetic fixture exited {status}").into());
        }
        self.check()
    }

    pub fn set_save_dir(&self, path: &Path) -> Result<()> {
        self.require_external(path)?;
        let dir = Dir::open(path)?;
        let save: SaveDir = json(&dir, GENERATED)?;
        if save.owner != self.owner || save.directory.path != path {
            return Err("directory was not generated for this state and exact path".into());
        }
        dir.check_location(&save.directory)?;
        self.check_external_identity(&dir)?;
        if read_slot(&dir)?.0.identity != save.initial_slot {
            return Err("generated slot identity changed".into());
        }
        self.record(&self.root, SAVE_SELECTION, &save)?;
        println!("selected external synthetic save directory");
        Ok(())
    }

    fn save(&self) -> Result<(SaveDir, Dir)> {
        let save: SaveDir = json(&self.root, SAVE_SELECTION)?;
        if save.owner != self.owner {
            return Err("save ownership changed".into());
        }
        self.require_external(&save.directory.path)?;
        let dir = Dir::open(&save.directory.path)?;
        self.check_save(&save, &dir)?;
        Ok((save, dir))
    }

    fn check_save(&self, save: &SaveDir, dir: &Dir) -> Result<()> {
        self.check()?;
        dir.check_location(&save.directory)?;
        self.require_external(&save.directory.path)?;
        self.check_external_identity(dir)?;
        if json::<SaveDir>(dir, GENERATED)? != *save {
            return Err("external directory ownership changed".into());
        }
        Ok(())
    }

    pub fn backup(&self) -> Result<()> {
        let (save, dir) = self.save()?;
        let expected = self.live_identity(&save, None)?;
        let (live, bytes) = read_slot(&dir)?;
        if live.identity != expected {
            return Err("live save file was replaced".into());
        }
        let (stage_name, stage, receipt) = self.stage_backup(save, &bytes, &live.sha256)?;
        self.check_save(&receipt.save, &dir)?;
        live.matches(&dir, SLOT, SAVE_LIMIT)?;
        self.publish(&stage_name, &stage, &receipt.generation)?;
        self.read_backup(&receipt.generation, &receipt.save)?;
        println!("{}", receipt.generation);
        Ok(())
    }

    // Stage a complete, uniquely named generation. The caller repeats its own
    // source checks before publishing it.
    fn stage_backup(
        &self,
        save: SaveDir,
        bytes: &[u8],
        sha256: &str,
    ) -> Result<(String, Dir, Backup)> {
        let (stage_name, stage) = self.stage()?;
        stage.write(SLOT, bytes)?;
        let receipt = Backup {
            save,
            directory: stage.identity()?,
            generation: format!("backup-{}", Ulid::new()),
            bytes: Fingerprint::of(&stage, SLOT, SAVE_LIMIT)?,
        };
        if receipt.bytes.sha256 != sha256 {
            return Err("backup content mismatch".into());
        }
        write_json(&stage, RECEIPT, &receipt)?;
        Ok((stage_name, stage, receipt))
    }

    fn read_backup(&self, generation: &str, save: &SaveDir) -> Result<Vec<u8>> {
        backup_id(generation)?;
        let dir = self.root.child(Path::new(generation))?;
        dir.private()?;
        let backup: Backup = json(&dir, RECEIPT)?;
        if backup.save != *save
            || backup.directory != dir.identity()?
            || backup.generation != generation
        {
            return Err("backup ownership changed".into());
        }
        let (fingerprint, bytes) = read_slot(&dir)?;
        if fingerprint != backup.bytes {
            return Err("backup readback mismatch".into());
        }
        Ok(bytes)
    }

    // A generated slot can change inode only through our verified exchanges.
    // Reconstruct the chain from immutable terminal receipts, refusing forks,
    // gaps, and any unfinished transaction other than the explicit retry. A
    // restore closed by keeping the live save did exchange the slot, so it is
    // a link in the chain even though it never completed.
    fn live_identity(&self, save: &SaveDir, allowed: Option<&str>) -> Result<Identity> {
        let mut transitions = Vec::new();
        for name in self.root.names()? {
            if let Some(id) = name.strip_prefix("restore-") {
                backup_id(id)?;
                let dir = self.root.child(Path::new(&name))?;
                let restore: Restore = json(&dir, RECEIPT)?;
                if restore.save != *save
                    || restore.directory != dir.identity()?
                    || restore.generation != id
                {
                    return Err("ambiguous restore ownership".into());
                }
                if kept_live(&dir, &restore)?.is_some() || completed(&dir, &restore)? {
                    transitions.push((restore.old.identity, restore.new.identity));
                } else if allowed != Some(id) {
                    return Err(format!("retry unfinished restore {id} --confirm first").into());
                }
            }
        }
        let mut current = save.initial_slot;
        while !transitions.is_empty() {
            let mut matches = transitions
                .iter()
                .enumerate()
                .filter(|(_, pair)| pair.0 == current);
            let (index, &(_, next)) = matches.next().ok_or("disconnected restore chain")?;
            if matches.next().is_some() {
                return Err("ambiguous restore chain".into());
            }
            transitions.swap_remove(index);
            current = next;
        }
        Ok(current)
    }

    fn witness(&self, generation: &str, save: &SaveDir, bytes: &[u8]) -> Result<(Dir, Restore)> {
        let transaction = self
            .root
            .child(Path::new(&format!("restore-{generation}")))?;
        transaction.private()?;
        let restore: Restore = json(&transaction, RECEIPT)?;
        if restore.save != *save
            || restore.directory != transaction.identity()?
            || restore.generation != generation
            || restore.new.sha256 != disk::digest(bytes)
            || restore.pre_copy.sha256 != restore.old.sha256
        {
            return Err("restore witness changed".into());
        }
        canonical_id(
            restore
                .external_stage
                .strip_prefix(".indie-restore-")
                .ok_or("invalid restore stage name")?,
        )?;
        restore.pre_copy.matches(&transaction, SLOT, SAVE_LIMIT)?;
        Ok((transaction, restore))
    }

    pub fn restore(&self, generation: &str) -> Result<()> {
        backup_id(generation)?;
        let (save, dir) = self.save()?;
        let expected = self.live_identity(&save, Some(generation))?;
        let bytes = self.read_backup(generation, &save)?;
        let transaction_name = format!("restore-{generation}");
        if !self.root.present(&transaction_name)? {
            let (old, old_bytes) = read_slot(&dir)?;
            if old.identity != expected {
                return Err("live save file was replaced".into());
            }
            let (stage_name, stage) = self.stage()?;
            // Store an independent, verified pre-restore copy before touching
            // the live slot. Stage the replacement within the external directory.
            stage.write(SLOT, &old_bytes)?;
            let pre_copy = Fingerprint::of(&stage, SLOT, SAVE_LIMIT)?;
            if pre_copy.sha256 != old.sha256 {
                return Err("pre-restore copy mismatch".into());
            }
            self.check_save(&save, &dir)?;
            let external_stage = format!(".indie-restore-{}", Ulid::new());
            dir.write(&external_stage, &bytes)?;
            let new = Fingerprint::of(&dir, &external_stage, SAVE_LIMIT)?;
            if new.sha256 != disk::digest(&bytes) {
                return Err("restore stage mismatch".into());
            }
            let restore = Restore {
                save: save.clone(),
                directory: stage.identity()?,
                generation: generation.to_owned(),
                old,
                new,
                pre_copy,
                external_stage,
            };
            write_json(&stage, RECEIPT, &restore)?;
            self.check_save(&save, &dir)?;
            restore.old.matches(&dir, SLOT, SAVE_LIMIT)?;
            self.publish(&stage_name, &stage, &transaction_name)?;
        }
        let (transaction, restore) = self.witness(generation, &save, &bytes)?;
        if kept_live(&transaction, &restore)?.is_some() {
            return Err(format!(
                "restore of {generation} was closed without completing and cannot be retried; \
                 use copy-backup {generation} for a new restorable backup"
            )
            .into());
        }
        let external_stage = &restore.external_stage;
        self.check_save(&save, &dir)?;
        let live = Fingerprint::of(&dir, SLOT, SAVE_LIMIT)?;
        let staged = Fingerprint::of(&dir, external_stage, SAVE_LIMIT)?;
        let complete = completed(&transaction, &restore)?;
        if complete {
            if live != restore.new || staged != restore.old || expected != restore.new.identity {
                return Err("completed restore changed; this backup can be restored once".into());
            }
        } else if expected != restore.old.identity {
            return Err("pending restore is disconnected from the live save chain".into());
        } else if live == restore.old && staged == restore.new {
            // The exchange is atomic on supported Linux filesystems. The old
            // live inode survives at external_stage even if the process dies.
            self.check_save(&save, &dir)?;
            restore.old.matches(&dir, SLOT, SAVE_LIMIT)?;
            restore.new.matches(&dir, external_stage, SAVE_LIMIT)?;
            dir.exchange(SLOT, external_stage)?;
            if std::env::var_os("GMM_INDIE_TEST_INTERRUPT_AFTER_EXCHANGE").as_deref()
                == Some(std::ffi::OsStr::new("1"))
            {
                // SAFETY: SIGKILL is directed only at this experiment process.
                unsafe { libc::raise(libc::SIGKILL) };
            }
        } else if live != restore.new || staged != restore.old {
            return Err("ambiguous restore state; both copies retained".into());
        }
        self.check_save(&save, &dir)?;
        restore.new.matches(&dir, SLOT, SAVE_LIMIT)?;
        restore.old.matches(&dir, external_stage, SAVE_LIMIT)?;
        if read_slot(&dir)?.1 != bytes {
            return Err("restored bytes do not match backup".into());
        }
        if !completed(&transaction, &restore)? {
            self.record(&transaction, COMPLETE, &restore)?;
        }
        println!("restored and verified {generation}; pre-restore bytes retained");
        Ok(())
    }

    // Accept only a witnessed exchange without a completion record, where the
    // restored file is still live but its content was edited in place.
    fn edited_live(&self, generation: &str) -> Result<(Restore, Fingerprint, Vec<u8>)> {
        backup_id(generation)?;
        let (save, dir) = self.save()?;
        let expected = self.live_identity(&save, Some(generation))?;
        let backup = self.read_backup(generation, &save)?;
        let (transaction, restore) = self.witness(generation, &save, &backup)?;
        if completed(&transaction, &restore)? || expected != restore.old.identity {
            return Err("no unfinished restore of this backup".into());
        }
        restore
            .old
            .matches(&dir, &restore.external_stage, SAVE_LIMIT)?;
        let (live, bytes) = read_slot(&dir)?;
        if live.identity != restore.new.identity {
            return Err("live save file was replaced or not yet exchanged".into());
        }
        if live.sha256 == restore.new.sha256 {
            return Err("live save was not edited; retry the restore instead".into());
        }
        self.check_save(&save, &dir)?;
        Ok((restore, live, bytes))
    }

    /// Add a verified copy of the edited live save to the owned state. The
    /// restore stays unfinished, and no existing file is changed.
    pub fn preserve_edited_save(&self, generation: &str) -> Result<()> {
        let (restore, live, contents) = self.edited_live(generation)?;
        let (stage_name, stage) = self.stage()?;
        stage.write(SLOT, &contents)?;
        let bytes = Fingerprint::of(&stage, SLOT, SAVE_LIMIT)?;
        if bytes.sha256 != live.sha256 {
            return Err("edited save copy mismatch".into());
        }
        let name = format!("edited-{}", Ulid::new());
        let receipt = EditedSave {
            restore,
            directory: stage.identity()?,
            name: name.clone(),
            live,
            bytes,
        };
        write_json(&stage, RECEIPT, &receipt)?;
        // Repeat every check, including the live bytes, before publication.
        let (restore, live, _) = self.edited_live(generation)?;
        if restore != receipt.restore || live != receipt.live {
            return Err("live save or restore witness changed while copying".into());
        }
        self.publish(&stage_name, &stage, &name)?;
        let copy = self.root.child(Path::new(&name))?;
        copy.private()?;
        if json::<EditedSave>(&copy, RECEIPT)? != receipt || read_slot(&copy)?.0 != receipt.bytes {
            return Err("edited save copy readback mismatch".into());
        }
        println!(
            "saved verified copy {name}/{SLOT} sha256 {}; restore still unfinished",
            receipt.bytes.sha256
        );
        Ok(())
    }

    // Read a restore that was closed by keeping the live save, verifying the
    // chain, the original backup and the restore witness. None means that no
    // such receipt exists; an invalid one is an error.
    fn closed(&self, generation: &str) -> Result<Option<(Dir, KeptLive, Vec<u8>)>> {
        backup_id(generation)?;
        let (save, _) = self.save()?;
        self.live_identity(&save, Some(generation))?;
        let bytes = self.read_backup(generation, &save)?;
        if !self.root.present(&format!("restore-{generation}"))? {
            return Ok(None);
        }
        let (transaction, restore) = self.witness(generation, &save, &bytes)?;
        Ok(kept_live(&transaction, &restore)?.map(|kept| (transaction, kept, bytes)))
    }

    /// Close an interrupted restore whose live save was edited, leaving that
    /// save as it is. This only adds a receipt to the owned transaction. It
    /// never writes to the save directory and never records a completion.
    pub fn keep_live_save(&self, generation: &str) -> Result<()> {
        if let Some((transaction, kept, _)) = self.closed(generation)? {
            // An earlier request may have died after publishing the receipt.
            transaction.sync()?;
            println!(
                "already closed {generation} without completing it; \
                 sha256 recorded when closed {}",
                kept.live.sha256
            );
            return Ok(());
        }
        let (restore, live, _) = self.edited_live(generation)?;
        let kept = KeptLive {
            outcome: KEPT_LIVE_OUTCOME.to_owned(),
            restore,
            live,
        };
        // Repeat every check, including the live bytes, before publication.
        let (restore, live, _) = self.edited_live(generation)?;
        if restore != kept.restore || live != kept.live {
            return Err("live save or restore witness changed while closing".into());
        }
        let transaction = self
            .root
            .child(Path::new(&format!("restore-{generation}")))?;
        if transaction.identity()? != kept.restore.directory {
            return Err("restore witness changed".into());
        }
        // The exclusive rename in record is the only commitment point.
        self.record(&transaction, KEPT_LIVE, &kept)?;
        match self.closed(generation)? {
            Some((_, read, _)) if read == kept => {}
            _ => return Err("closed restore readback mismatch".into()),
        }
        println!(
            "closed {generation} without completing it; live save kept, sha256 {}; \
             use copy-backup {generation} for a new restorable backup",
            kept.live.sha256
        );
        Ok(())
    }

    /// Publish the original bytes of a closed restore's backup as a new,
    /// independent backup. The closed attempt stays closed, and the live save
    /// is not touched until someone explicitly restores the new backup.
    pub fn copy_backup(&self, generation: &str) -> Result<()> {
        let closed = || -> Result<(Dir, KeptLive, Vec<u8>)> {
            self.closed(generation)?
                .ok_or_else(|| "no restore of this backup was closed by keep-live-save".into())
        };
        let (_, kept, bytes) = closed()?;
        let (stage_name, stage, receipt) =
            self.stage_backup(kept.restore.save.clone(), &bytes, &kept.restore.new.sha256)?;
        // Repeat every check of the source before publication.
        let (_, again, bytes_again) = closed()?;
        if again != kept || bytes_again != bytes {
            return Err("closed restore or original backup changed while copying".into());
        }
        self.publish(&stage_name, &stage, &receipt.generation)?;
        if self.read_backup(&receipt.generation, &receipt.save)? != bytes {
            return Err("backup copy readback mismatch".into());
        }
        println!("{}", receipt.generation);
        Ok(())
    }
}

fn trusted_descriptor() -> Result<Vec<u8>> {
    // The source build can be very large with debug information. Hash it
    // directly, bounded by GMM's existing ZIP byte cap, and put only the
    // generated descriptor in the archive. Never write executable bytes.
    let image_sha256 = disk::hash(
        File::open(EXE)?,
        zip_import::ImportZipOptions::default().max_uncompressed_bytes,
    )?;
    Ok(serde_json::to_vec(&serde_json::json!({
        "kind": "gmm-synthetic-fixture-v1",
        "image_sha256": image_sha256,
    }))?)
}

fn read_slot(dir: &Dir) -> Result<(Fingerprint, Vec<u8>)> {
    let file = dir.file(SLOT)?;
    let identity = disk::identity(&file)?;
    let bytes = disk::read(file, SAVE_LIMIT)?;
    let fingerprint = Fingerprint {
        identity,
        sha256: disk::digest(&bytes),
    };
    fingerprint.matches(dir, SLOT, SAVE_LIMIT)?;
    Ok((fingerprint, bytes))
}

fn backup_id(name: &str) -> Result<()> {
    let id = name
        .strip_prefix("backup-")
        .ok_or("expected backup identifier")?;
    canonical_id(id)
}

fn canonical_id(id: &str) -> Result<()> {
    if Ulid::from_string(id)?.to_string() != id {
        return Err("noncanonical backup identifier".into());
    }
    Ok(())
}

// The form disk::digest writes: 64 lowercase hexadecimal characters.
fn canonical_digest(sha256: &str) -> bool {
    let mut bytes = [0; 32];
    hex::decode_to_slice(sha256, &mut bytes).is_ok() && hex::encode(bytes) == sha256
}

fn completed(dir: &Dir, receipt: &Restore) -> Result<bool> {
    if !dir.present(COMPLETE)? {
        return Ok(false);
    }
    if json::<Restore>(dir, COMPLETE)? != *receipt {
        return Err("ambiguous completion receipt".into());
    }
    Ok(true)
}

// A restore ends either completed or closed with the live save kept. Refuse a
// receipt that fits neither, or evidence of both. The live digest is history:
// check its form, but never compare it with a save that may have moved on.
fn kept_live(dir: &Dir, receipt: &Restore) -> Result<Option<KeptLive>> {
    if !dir.present(KEPT_LIVE)? {
        return Ok(None);
    }
    let kept: KeptLive = json(dir, KEPT_LIVE)?;
    if dir.present(COMPLETE)?
        || kept.outcome != KEPT_LIVE_OUTCOME
        || kept.restore != *receipt
        || kept.live.identity != receipt.new.identity
        || !canonical_digest(&kept.live.sha256)
        || kept.live.sha256 == receipt.new.sha256
    {
        return Err("ambiguous kept-live receipt".into());
    }
    Ok(Some(kept))
}

fn json<T: DeserializeOwned>(dir: &Dir, name: &str) -> Result<T> {
    Ok(serde_json::from_slice(&disk::read(
        dir.file(name)?,
        SAVE_LIMIT,
    )?)?)
}

fn write_json<T: Serialize>(dir: &Dir, name: &str, value: &T) -> Result<()> {
    dir.write(name, &serde_json::to_vec(value)?)
}
