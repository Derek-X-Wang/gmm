//! Separate local ZIP installation receipt and deliberate Play selection.
//! The command path validates the selected image, but cannot execute it.

use super::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::reinstall_archive::{self, ExternalDestination, Payload, SaveNeed, VerifiedArchive};

const INSTALL_RECEIPT: &str = "zip-install-v1.json";
const SELECTION: &str = "zip-selection-v1.json";
const SAVE_ARCHIVE: &str = "save-archive.zip";

#[path = "save_only.rs"]
pub mod save_only;

#[path = "prepare_archive.rs"]
pub mod prepare_archive;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Candidate {
    path: String,
    file: Fingerprint,
    // Identities of the exact directory components below content, in order.
    parents: Vec<FileIdentity>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Installation {
    source_path: String,
    source: FileIdentity,
    archive_sha256: String,
    parent_path: String,
    parent: FileIdentity,
    root_path: String,
    root: FileIdentity,
    content: FileIdentity,
    candidates: Vec<Candidate>,
    preselected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gmm_archive_v1: Option<ArchiveSave>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    save_import: Option<SaveImport>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ArchiveSave {
    NoSave,
    IncludedInGame(String),
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SaveImport {
    Skipped,
    Imported {
        source_path: String,
        source: FileIdentity,
        archive_sha256: String,
        destination: String,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Selection {
    installation: Fingerprint,
    program: String,
}

fn is_exe(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
}

fn components(path: &str) -> Result<Vec<&str>> {
    archive::Budget::default().charge(path)?;
    let parts: Vec<_> = path.split('/').collect();
    parts
        .iter()
        .try_for_each(|part| archive::check_component(part))?;
    if !is_exe(path) {
        return Err("expected an exact EXE candidate".into());
    }
    Ok(parts)
}

fn candidates(content: &AnchoredDir, tree: &Tree) -> Result<Vec<Candidate>> {
    tree.files
        .iter()
        .filter(|file| is_exe(&file.path))
        .map(|file| {
            let parts = components(&file.path)?;
            let mut path = content.path.clone();
            let mut parents = Vec::new();
            for part in &parts[..parts.len() - 1] {
                path.push(part);
                let dir = tree
                    .held_directories
                    .iter()
                    .find(|dir| dir.path == path)
                    .ok_or("candidate directory was not verified")?;
                parents.push(dir.identity);
            }
            Ok(Candidate {
                path: file.path.clone(),
                file: file.file.clone(),
                parents,
            })
        })
        .collect()
}

/// Install a verified, explicit local ZIP into a fresh private child of the
/// selected parent. This is the reusable ZIP install entry point. No archive
/// format or save location is inferred here.
pub fn install(zip: &Path, expected_sha256: &str, parent: &Path) -> Result<PathBuf> {
    let source = Source::open(zip)?;
    let archive_sha256 = sha256_hex(&source.bytes);
    if archive_sha256 != expected_sha256 {
        return Err("this is not the inspected ZIP".into());
    }
    check_plain_zip(&source.bytes)?;
    let planned = plan(zip)?;
    let parent = Held::open(parent)?;
    let token = Ulid::new();
    let stage_name = format!("stage-zip-install-{token}");
    let final_name = format!("zip-install-{token}");
    let stage = private::create(&parent.dir, &stage_name)?;
    let content = private::create(&stage, CONTENT)?;
    let (pin, _) = write_archive_file(&stage, ARCHIVE, &source.bytes)?;
    // Reserve a private archive output directory during the ordinary install.
    private::create(&stage, "archives")?;
    let copy = stage.path.join(ARCHIVE);
    if plan(&copy)? != planned {
        return Err("the copied ZIP has a different plan".into());
    }
    zip_import::extract(&copy, &content.path, ZIP_OPTIONS)?;
    let tree = Tree::hold(&content)?;
    if tree.directories != planned.0 || !tree.files.iter().map(|f| &f.path).eq(&planned.1) {
        return Err("the extracted files are not the planned ones".into());
    }
    publish(
        source,
        parent,
        &stage_name,
        &final_name,
        StagedInstall {
            stage,
            content,
            pin,
            tree,
            save: None,
        },
        None,
    )
}

/// Inspect the held bytes using the archive reader. This command only prints
/// a confirmable digest for the supported full-package modes.
pub fn inspect_archive(zip: &Path) -> Result<()> {
    let source = Source::open(zip)?;
    let (verified, save) = full_archive(&source, &sha256_hex(&source.bytes))?;
    println!("sha256 {}", sha256_hex(&source.bytes));
    print_save(&save);
    for (path, payload) in verified.payload() {
        let kind = match payload {
            Payload::Directory => "directory",
            Payload::File(_) => "file",
        };
        println!("{kind} {path}");
    }
    Ok(())
}

fn full_archive(source: &Source, expected_sha256: &str) -> Result<(VerifiedArchive, ArchiveSave)> {
    let (verified, needs) = reinstall_archive::read_saved(
        Some(expected_sha256),
        Some(&source.bytes),
        None,
        ExternalDestination::Unchosen,
    )?;
    if !needs.new_game {
        return Err("save-only archive is unsupported; nothing restored".into());
    }
    let save = match needs.save {
        SaveNeed::NoSave => ArchiveSave::NoSave,
        SaveNeed::IncludedInGame(path) => ArchiveSave::IncludedInGame(path),
        _ => return Err("separate save restoration is unsupported; nothing restored".into()),
    };
    Ok((verified, save))
}

fn print_save(save: &ArchiveSave) {
    match save {
        ArchiveSave::NoSave => println!("archive declares no save"),
        ArchiveSave::IncludedInGame(path) => println!("archive includes in-game save {path}"),
    }
}

/// The output is explicitly chosen, absent, and uses the same receipt and
/// published-child naming contract as an ordinary fresh ZIP installation.
pub fn reinstall(zip: &Path, expected_sha256: &str, destination: &Path) -> Result<PathBuf> {
    let source = Source::open(zip)?;
    let (verified, save) = full_archive(&source, expected_sha256)?;
    let (parent, final_name) = split(destination)?;
    installation_name(final_name)?;
    let parent = Held::open(parent)?;
    if !parent.dir.is_proven_absent(final_name)? {
        return Err("installation child already exists".into());
    }
    let stage_name = format!("stage-zip-install-{}", Ulid::new());
    let stage = private::create(&parent.dir, &stage_name)?;
    let content = private::create(&stage, CONTENT)?;
    let (pin, _) = write_archive_file(&stage, ARCHIVE, &source.bytes)?;
    let tree = stage_archive_game(&content, &verified)?;
    publish(
        source,
        parent,
        &stage_name,
        final_name,
        StagedInstall {
            stage,
            content,
            pin,
            tree,
            save: None,
        },
        Some(save),
    )
}

/// The portable payload may contain saves. Use the existing explicit private
/// file policy, then hold and recheck the exact created file until staging is
/// verified. A new name or changed content cannot stand in for that write.
fn write_archive_file(dir: &AnchoredDir, name: &str, bytes: &[u8]) -> Result<(File, Fingerprint)> {
    let written = private::write_file(dir, name, bytes)?;
    let pin = private::open_file(dir, name)?;
    let (actual, readback) = read_open_regular(&pin)?;
    if actual != written || readback != bytes {
        return Err("staged archive file differs from its verified write".into());
    }
    Ok((pin, actual))
}

/// The reader already verified every entry, including explicit parents.
/// Strip exactly the game root and create every entry once, using those bytes.
fn stage_archive_game(content: &AnchoredDir, verified: &VerifiedArchive) -> Result<Tree> {
    let entries = verified
        .payload()
        .iter()
        .filter(|(path, payload)| !(path.as_str() == "game" && **payload == Payload::Directory))
        .map(|(path, payload)| {
            Ok((
                path.strip_prefix("game/")
                    .ok_or("unexpected non-game payload")?
                    .to_owned(),
                payload,
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    stage_payload(content, entries)
}

fn stage_payload(content: &AnchoredDir, entries: BTreeMap<String, &Payload>) -> Result<Tree> {
    let mut directories = BTreeMap::new();
    let mut files = Vec::new();
    let mut pins = Vec::new();
    for (relative, payload) in entries {
        let (parent, name) = relative.rsplit_once('/').unwrap_or(("", &relative));
        let parent = if parent.is_empty() {
            content
        } else {
            directories
                .get(parent)
                .ok_or("verified parent directory is missing")?
        };
        match payload {
            Payload::Directory => {
                let dir = private::create(parent, name)?;
                directories.insert(relative, dir);
            }
            Payload::File(bytes) => {
                let (pin, file) = write_archive_file(parent, name, bytes)?;
                pins.push(pin);
                files.push(GameFile {
                    path: relative,
                    file,
                });
            }
        }
    }
    let tree = Tree::hold(content)?;
    if !tree.directories.iter().eq(directories.keys()) || tree.files != files {
        return Err("staged game differs from verified archive inventory or bytes".into());
    }
    Ok(tree)
}

struct StagedInstall {
    stage: AnchoredDir,
    content: AnchoredDir,
    pin: File,
    tree: Tree,
    save: Option<StagedSave>,
}

enum StagedSave {
    Skipped,
    Imported {
        source: Box<Source>,
        pin: File,
        destination: String,
    },
}

fn publish(
    mut source: Source,
    parent: Held,
    stage_name: &str,
    final_name: &str,
    staged: StagedInstall,
    gmm_archive_v1: Option<ArchiveSave>,
) -> Result<PathBuf> {
    let StagedInstall {
        stage,
        content,
        pin,
        tree,
        save,
    } = staged;
    let (save_import, mut save_source, save_pin) = match save {
        None => (None, None, None),
        Some(StagedSave::Skipped) => (Some(SaveImport::Skipped), None, None),
        Some(StagedSave::Imported {
            source,
            pin,
            destination,
        }) => (
            Some(SaveImport::Imported {
                source_path: source.path.clone(),
                source: source.identity,
                archive_sha256: sha256_hex(&source.bytes),
                destination,
            }),
            Some(source),
            Some(pin),
        ),
    };
    let mut candidates = candidates(&content, &tree)?;
    if let Some(SaveImport::Imported { destination, .. }) = &save_import {
        let prefix = format!("{destination}/");
        candidates.retain(|candidate| !candidate.path.starts_with(&prefix));
    }
    let preselected = match candidates.as_slice() {
        [sole] => Some(sole.path.clone()),
        _ => None,
    };
    let root_path = parent.dir.path.join(final_name);
    let installation = Installation {
        source_path: source.path.clone(),
        source: source.identity,
        archive_sha256: sha256_hex(&source.bytes),
        parent_path: parent.dir.canonical.clone(),
        parent: parent.dir.identity,
        root_path: root_path.to_str().ok_or("non-Unicode install path")?.into(),
        root: stage.identity,
        content: content.identity,
        candidates,
        preselected,
        gmm_archive_v1,
        save_import,
    };
    source.check_unchanged()?;
    if let Some(save_source) = &mut save_source {
        save_source.check_unchanged()?;
    }
    let bytes = serde_json::to_vec(&installation)?;
    let receipt = private::write_file(&stage, INSTALL_RECEIPT, &bytes)?;
    let expected_tree = (installation.gmm_archive_v1.is_some()
        || installation.save_import.is_some())
    .then(|| (tree.directories.clone(), tree.files.clone()));
    drop((tree, pin, save_pin, content, stage));

    if std::env::var_os(INTERRUPT).is_some() {
        eprintln!("test switch: ending before installation is published");
        std::process::exit(INTERRUPTED);
    }

    // A failed attempt leaves its private stage for inspection. Never replace
    // an existing child, even if its name happens to match this fresh token.
    for attempt in 1.. {
        match parent
            .dir
            .rename_no_overwrite(stage_name, installation.root, true, final_name)
        {
            Ok(()) => break,
            Err(RenameError::Collision { .. }) => {
                return Err("installation child already exists".into())
            }
            Err(RenameError::Other { dos_error, .. })
                if attempt < 20
                    && [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION].contains(&dos_error) =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(RenameError::Other { io, .. }) => return Err(io.into()),
        }
    }
    let path = PathBuf::from(
        installation
            .root_path
            .strip_prefix(r"\\?\")
            .ok_or("expected local path")?,
    );
    let opened = Installed::open(&path)?;
    if opened.record != installation || opened.receipt != receipt {
        return Err("the published installation changed".into());
    }
    if let Some((directories, files)) = expected_tree {
        let archive_copy = private::open_file(&opened.root.dir, ARCHIVE)?;
        let (_, archive_bytes) = read_open_regular(&archive_copy)?;
        if archive_bytes != source.bytes {
            return Err("published archive copy differs from verified source".into());
        }
        if let Some(save_source) = &save_source {
            let save_copy = private::open_file(&opened.root.dir, SAVE_ARCHIVE)?;
            let (_, save_bytes) = read_open_regular(&save_copy)?;
            if save_bytes != save_source.bytes {
                return Err("published save archive differs from verified source".into());
            }
        }
        let content = private::open_directory(&opened.root.dir, CONTENT)?;
        let tree = Tree::hold(&content)?;
        if content.identity != installation.content
            || tree.directories != directories
            || tree.files != files
        {
            return Err("published game differs from verified archive inventory or bytes".into());
        }
    }
    Ok(path)
}

fn installation_name(name: &str) -> Result<()> {
    let token = name
        .strip_prefix("zip-install-")
        .ok_or("expected a published installation child")?;
    if !Ulid::from_string(token).is_ok_and(|parsed| parsed.to_string() == token) {
        return Err("expected a published installation child".into());
    }
    Ok(())
}

struct Installed {
    root: Held,
    record: Installation,
    receipt: Fingerprint,
    receipt_handle: File,
}

impl Installed {
    fn open(path: &Path) -> Result<Self> {
        let (parent_path, name) = split(path)?;
        installation_name(name)?;
        let root = Held::open(path)?;
        private::verify(&root.dir)?;
        let receipt_handle = private::open_file(&root.dir, INSTALL_RECEIPT)?;
        let (receipt, bytes) = read_open_regular(&receipt_handle)?;
        let record: Installation = serde_json::from_slice(&bytes)?;
        let parent = root.above.first().ok_or("missing installation parent")?;
        if record.root_path != root.dir.canonical
            || record.root != root.dir.identity
            || record.parent_path != parent.canonical
            || record.parent != parent.identity
            || parent_path
                != Path::new(
                    record
                        .parent_path
                        .strip_prefix(r"\\?\")
                        .ok_or("expected local parent")?,
                )
        {
            return Err("installation ownership changed".into());
        }
        Ok(Self {
            root,
            record,
            receipt,
            receipt_handle,
        })
    }

    fn selection(&self) -> Result<Option<String>> {
        let expected = match self.record.candidates.as_slice() {
            [sole] => Some(sole.path.as_str()),
            _ => None,
        };
        if self.record.preselected.as_deref() != expected {
            return Err("invalid installation selection".into());
        }
        if self.root.dir.is_proven_absent(SELECTION)? {
            return Ok(self.record.preselected.clone());
        }
        let file = private::open_file(&self.root.dir, SELECTION)?;
        let (_, bytes) = read_open_regular(&file)?;
        let selection: Selection = serde_json::from_slice(&bytes)?;
        if self.record.candidates.len() < 2 || selection.installation != self.receipt {
            return Err("selection does not belong to this installation".into());
        }
        Ok(Some(selection.program))
    }

    fn pin(&self, program: &str) -> Result<Pinned> {
        let candidate = self
            .record
            .candidates
            .iter()
            .find(|candidate| candidate.path == program)
            .ok_or("not an exact installed EXE candidate")?;
        let parts = components(program)?;
        if parts.len() != candidate.parents.len() + 1 {
            return Err("invalid candidate directory record".into());
        }
        let content = private::open_directory(&self.root.dir, CONTENT)?;
        if content.identity != self.record.content {
            return Err("installed directory ownership changed".into());
        }
        let mut dirs = vec![content];
        for (name, identity) in parts.iter().zip(&candidate.parents) {
            let dir = dirs
                .last()
                .ok_or("missing content directory")?
                .open_child_dir(name)?;
            if dir.identity != *identity {
                return Err("selected directory ownership changed".into());
            }
            dirs.push(dir);
        }
        let dir = dirs.last().ok_or("missing selected directory")?;
        let name = parts.last().ok_or("missing selected file")?;
        let file = dir
            .nt_open_relative(
                name,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ,
                OPEN_FILE,
            )
            .map_err(ntstatus_to_io)?;
        if Path::new(&normalized_handle_path(&file)?) != dir.path.join(name) {
            return Err("selected EXE spelling changed".into());
        }
        let (actual, _) = read_open_regular(&file)?;
        if actual != candidate.file {
            return Err("selected EXE identity or bytes changed".into());
        }
        Ok(Pinned {
            _dirs: dirs,
            _file: file,
            candidate: candidate.clone(),
        })
    }

    fn select(&self, program: &str) -> Result<()> {
        let _pin = self.pin(program)?;
        if let Some(selected) = self.selection()? {
            if selected == program {
                return Ok(());
            }
            return Err("this experimental installation already has a selection".into());
        }
        let selection = Selection {
            installation: self.receipt.clone(),
            program: program.into(),
        };
        private::write_file(&self.root.dir, SELECTION, &serde_json::to_vec(&selection)?)?;
        if self.selection()?.as_deref() != Some(program) {
            return Err("selection readback changed".into());
        }
        Ok(())
    }

    fn prepare_play(&self) -> Result<Pinned> {
        let program = self.selection()?.ok_or("select an exact EXE before Play")?;
        self.pin(&program)
    }
}

/// Only the selected file and its ancestor directories are held. Unrelated
/// installed files, original ZIP, backups and saves are not read at Play.
struct Pinned {
    _dirs: Vec<AnchoredDir>,
    _file: File,
    candidate: Candidate,
}

pub fn list(path: &Path) -> Result<()> {
    let install = Installed::open(path)?;
    println!("source {}", install.record.source_path);
    if let Some(save) = &install.record.gmm_archive_v1 {
        println!("source format GMM archive v1");
        println!("archive sha256 {}", install.record.archive_sha256);
        print_save(save);
    }
    match &install.record.save_import {
        Some(SaveImport::Skipped) => println!("installed without importing a save"),
        Some(SaveImport::Imported {
            archive_sha256,
            destination,
            ..
        }) => {
            println!("save archive sha256 {archive_sha256}");
            println!("imported save content/{destination}");
        }
        None => {}
    }
    println!("parent {}", install.record.parent_path);
    println!(
        "installed {}",
        install.root.dir.path.join(CONTENT).display()
    );
    for candidate in &install.record.candidates {
        println!("candidate {}", candidate.path);
    }
    if let Some(program) = install.selection()? {
        println!("selected {program}");
    }
    Ok(())
}

pub fn select(path: &Path, program: &str) -> Result<()> {
    Installed::open(path)?.select(program)
}

pub fn play(path: &Path) -> Result<()> {
    let install = Installed::open(path)?;
    let selected = install.prepare_play()?;
    // Keep the receipt pinned with the selection. No command can pass the
    // private synthetic-test execution boundary.
    let _receipt = &install.receipt_handle;
    Err(format!(
        "Play refused for {}: experimental build has no trusted execution entry point",
        selected.candidate.path
    )
    .into())
}

/// Holds the ordinary install receipt and selected image from deliberate
/// fixture Play through subsequent archive preparation. Execution remains
/// in the native test's fixed root/helper protocol.
#[cfg(test)]
#[allow(dead_code)]
pub struct GeneratedPlay {
    install: Installed,
    selected: Pinned,
}

#[cfg(test)]
#[allow(dead_code)]
impl GeneratedPlay {
    pub fn open(path: &Path) -> Result<Self> {
        let install = Installed::open(path)?;
        let selected = install.prepare_play()?;
        std::io::Seek::rewind(&mut &selected._file)?;
        let (actual, bytes) = read_open_regular(&selected._file)?;
        if selected.candidate.path != "session-fixture.exe"
            || actual != selected.candidate.file
            || bytes != fs::read(std::env::current_exe()?)?
        {
            return Err("not the source-built session fixture".into());
        }
        Ok(Self { install, selected })
    }

    pub fn root(&self) -> &AnchoredDir {
        &self.install.root.dir
    }

    pub fn content(&self) -> &AnchoredDir {
        &self.selected._dirs[0]
    }

    pub fn parent_identity(&self) -> FileIdentity {
        self.install.record.parent
    }

    pub fn receipt(&self) -> &Fingerprint {
        &self.install.receipt
    }

    pub fn image(&self) -> &Fingerprint {
        &self.selected.candidate.file
    }

    pub fn recheck(&self, path: &Path) -> Result<()> {
        let current = Installed::open(path)?;
        if current.record != self.install.record
            || current.receipt != self.install.receipt
            || current.prepare_play()?.candidate != self.selected.candidate
        {
            return Err("held Play installation or selection changed".into());
        }
        Ok(())
    }
}

// The integration test constructs the entire fixture ZIP in its own TempDir.
// This boundary is absent from a normal example build, and accepts only the
// exact built inert example bytes and its fixed fixture argument.
#[cfg(test)]
#[allow(dead_code)] // Called by the Windows integration test, not the example.
pub fn play_generated_fixture(path: &Path) -> Result<()> {
    use std::os::windows::io::AsRawHandle as _;
    use std::sync::mpsc::RecvTimeoutError;

    let install = Installed::open(path)?;
    let selected = install.prepare_play()?;
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/examples/indie_cli.exe");
    if selected.candidate.path != "bin/indie_cli.exe"
        || selected.candidate.file.sha256 != sha256_hex(&fs::read(built)?)
    {
        return Err("not the generated inert fixture".into());
    }
    let directory = selected._dirs.last().ok_or("missing fixture directory")?;
    let job = Job::create_owned();
    let child = Fixture::create_suspended(
        &job,
        directory,
        "indie_cli.exe",
        &[OsString::from("--synthetic-fixture")],
        &install.receipt_handle,
    );
    child.resume_if_image_is(selected.candidate.file.identity)?;
    let timeout = Duration::from_secs(30);
    assert_eq!(
        child.stdout.recv_timeout(timeout)?,
        "synthetic fixture running"
    );
    assert_eq!(
        child.stdout.recv_timeout(timeout)?,
        "synthetic fixture finished"
    );
    let code = child.exit_code(timeout);
    assert_eq!(code, 0);
    assert_eq!(
        child.stdout.recv_timeout(timeout),
        Err(RecvTimeoutError::Disconnected)
    );
    let processes = job.total_processes();
    assert_eq!(processes, 1);
    crate::windows_process::evidence(&format!(
        "fixture-play-exited pid={} handle=0x{:x} code={code} processes={processes}",
        child.pid,
        child.process.as_raw_handle() as usize
    ));
    Ok(())
}
