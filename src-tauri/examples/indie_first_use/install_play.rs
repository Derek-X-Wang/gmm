//! Separate local ZIP installation receipt and deliberate Play selection.
//! The command path validates the selected image, but cannot execute it.

use super::*;

#[path = "../../src/zip_game_install/receipt.rs"]
mod receipt;
use receipt::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::reinstall_archive::{self, ExternalDestination, Payload, SaveNeed, VerifiedArchive};

#[path = "save_only.rs"]
pub mod save_only;

#[path = "prepare_archive.rs"]
pub mod prepare_archive;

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
    let staged = stage_plain(&source, &parent, &stage_name, &planned)?;
    publish(source, parent, &stage_name, &final_name, staged, None)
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

fn publish(
    source: Source,
    parent: Held,
    stage_name: &str,
    final_name: &str,
    staged: StagedInstall,
    archive: Option<ArchiveSave>,
) -> Result<PathBuf> {
    let installed = receipt::publish(
        source,
        parent,
        stage_name,
        final_name,
        staged,
        archive,
        |phase| {
            if phase == receipt::PublishPhase::BeforeRename && std::env::var_os(INTERRUPT).is_some()
            {
                eprintln!("test switch: ending before installation is published");
                std::process::exit(INTERRUPTED);
            }
            Ok(())
        },
    )?;
    Ok(PathBuf::from(
        installed
            .record
            .root_path
            .strip_prefix(r"\\?\")
            .ok_or("expected local path")?,
    ))
}

fn prepare_play(install: &Installed) -> Result<Pinned> {
    let program = install
        .selection()?
        .ok_or("select an exact EXE before Play")?;
    install.pin(&program)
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
    let selected = prepare_play(&install)?;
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
        let selected = prepare_play(&install)?;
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
            || prepare_play(&current)?.candidate != self.selected.candidate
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
    let selected = prepare_play(&install)?;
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
