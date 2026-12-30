//! Generated reinstall publication boundary faults, no game execution.

use super::*;
use crate::zip_game_install::reinstall_archive::{Entry, Manifest};
use std::fs;
use std::io::{Cursor, Write as _};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;

struct Fixture {
    _temp: TempDir,
    source: PathBuf,
    original: Option<PathBuf>,
    parent: PathBuf,
    destination: PathBuf,
    external: PathBuf,
    stage: PathBuf,
    attempt: PathBuf,
    confirmation: String,
    bytes: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_mode(Mode::GameAndSave)
    }

    fn with_payload(name: &str) -> Self {
        Self::with_mode_and_payload(Mode::GameAndSave, name)
    }

    fn with_mode(mode: Mode) -> Self {
        Self::with_mode_and_payload(mode, "data.dat")
    }

    fn with_mode_and_payload(mode: Mode, name: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let canonical = fs::canonicalize(temp.path()).unwrap();
        let root = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let source = root.join("backup.zip");
        let external = root.join("outside-save.dat");
        let parent = root.join("parent");
        fs::create_dir(&parent).unwrap();
        fs::write(parent.join("unrelated.txt"), b"keep").unwrap();
        fs::write(&external, b"keep external save").unwrap();
        let destination = parent.join("zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV");
        let payload = b"generated inert payload";
        let paired = mode == Mode::SaveOnly;
        let archive_root = if paired { "save" } else { "game" };
        let archive_file = if paired {
            "save/slot.dat".to_owned()
        } else {
            format!("game/{name}")
        };
        let manifest = Manifest {
            version: 1,
            mode,
            game_root: (!paired).then(|| "game".into()),
            save_root: paired.then(|| "save".into()),
            entries: vec![
                Entry {
                    path: archive_root.into(),
                    bytes: None,
                    sha256: None,
                },
                Entry {
                    path: archive_file.clone(),
                    bytes: Some(payload.len() as u64),
                    sha256: Some(sha256_hex(payload)),
                },
            ],
        };
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("manifest.json", options).unwrap();
        zip.write_all(&serde_json::to_vec(&manifest).unwrap())
            .unwrap();
        zip.add_directory(format!("{archive_root}/"), options)
            .unwrap();
        zip.start_file(archive_file, options).unwrap();
        zip.write_all(payload).unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        fs::write(&source, &bytes).unwrap();
        let original = paired.then(|| {
            let path = root.join("original.zip");
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            zip.start_file("game.exe", options).unwrap();
            zip.write_all(b"generated original game").unwrap();
            fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
            path
        });
        let preview = preview_reinstall(
            &source,
            original.as_deref(),
            &destination,
            if paired {
                SaveChoice::Relative("saves")
            } else {
                SaveChoice::Unchosen
            },
            None,
            None,
        )
        .unwrap();
        let review = preview.confirmation.unwrap();
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
        Self {
            _temp: temp,
            source,
            original,
            parent,
            destination,
            external,
            stage: review.stage_path,
            attempt: review.attempt_path,
            confirmation: review.confirmation_sha256,
            bytes,
        }
    }

    fn apply(
        &self,
        checkpoint: impl FnMut(PublishPhase) -> Result<()>,
    ) -> CommandResult<ReinstalledArchive> {
        if let Some(original) = &self.original {
            confirm_reinstall(
                &self.source,
                Some(original),
                &self.destination,
                SaveChoice::Relative("saves"),
                &self.confirmation,
                checkpoint,
            )
        } else {
            reinstall_confirmed_with_hook(
                &self.source,
                &self.destination,
                &self.confirmation,
                checkpoint,
            )
        }
    }

    fn refuses_replay(&self) {
        let claim = fs::read(&self.attempt).unwrap();
        assert_eq!(
            self.apply(|_| panic!("consumed attempt reached publication"))
                .unwrap_err()
                .kind,
            ZipDestinationOccupied
        );
        assert_eq!(fs::read(&self.attempt).unwrap(), claim);
        assert_eq!(fs::read(&self.source).unwrap(), self.bytes);
        assert_eq!(fs::read(&self.external).unwrap(), b"keep external save");
        assert_eq!(
            fs::read(self.parent.join("unrelated.txt")).unwrap(),
            b"keep"
        );
    }
}

#[test]
fn full_reinstall_interruption_preserves_claim_and_complete_stage_without_replay() {
    let fixture = Fixture::new();
    let error = fixture
        .apply(|phase| {
            assert!(phase == PublishPhase::BeforeRename);
            Err("generated loss before publication".into())
        })
        .unwrap_err();
    assert_eq!(error.kind, ZipInstallUncertain);
    assert!(!fixture.destination.try_exists().unwrap());
    assert_eq!(
        fs::read(fixture.stage.join("archive.zip")).unwrap(),
        fixture.bytes
    );
    assert_eq!(
        fs::read(fixture.stage.join("content/data.dat")).unwrap(),
        b"generated inert payload"
    );
    let receipt = fs::read(fixture.stage.join(INSTALL_RECEIPT)).unwrap();
    fixture.refuses_replay();
    assert_eq!(
        fs::read(fixture.stage.join(INSTALL_RECEIPT)).unwrap(),
        receipt
    );
    assert!(!fixture.destination.try_exists().unwrap());
}

#[test]
fn full_reinstall_late_collision_and_replaced_stage_preserve_both_objects() {
    let fixture = Fixture::new();
    let alias = fixture.destination.with_file_name(
        fixture
            .destination
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_ascii_uppercase(),
    );
    let error = fixture
        .apply(|phase| {
            assert!(phase == PublishPhase::BeforeRename);
            fs::write(&alias, b"generated collision")?;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind, ZipInstallUncertain);
    assert_eq!(fs::read(&alias).unwrap(), b"generated collision");
    assert_eq!(
        fs::read(fixture.stage.join("archive.zip")).unwrap(),
        fixture.bytes
    );
    fixture.refuses_replay();

    let fixture = Fixture::new();
    let retained = fixture.parent.join("retained-stage");
    let error = fixture
        .apply(|phase| {
            assert!(phase == PublishPhase::BeforeRename);
            fs::rename(&fixture.stage, &retained)?;
            fs::create_dir(&fixture.stage)?;
            fs::write(fixture.stage.join("sentinel"), b"replacement stage")?;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind, ZipInstallUncertain);
    assert_eq!(
        fs::read(retained.join("archive.zip")).unwrap(),
        fixture.bytes
    );
    assert_eq!(
        fs::read(fixture.stage.join("sentinel")).unwrap(),
        b"replacement stage"
    );
    assert!(!fixture.destination.try_exists().unwrap());
    fixture.refuses_replay();
}

#[test]
fn full_reinstall_published_but_unverified_result_is_not_success() {
    for corrupt in [false, true] {
        let fixture = Fixture::new();
        let error = fixture
            .apply(|phase| {
                if phase == PublishPhase::BeforeReopen {
                    if corrupt {
                        fs::write(
                            fixture.destination.join("content/data.dat"),
                            b"generated changed payload",
                        )?;
                    } else {
                        return Err("generated loss after publication".into());
                    }
                }
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.kind, ZipInstallUncertain);
        assert!(fixture.destination.metadata().unwrap().is_dir());
        assert_eq!(
            fs::read(fixture.destination.join("archive.zip")).unwrap(),
            fixture.bytes
        );
        assert_eq!(
            fs::read(fixture.destination.join("content/data.dat")).unwrap(),
            if corrupt {
                &b"generated changed payload"[..]
            } else {
                &b"generated inert payload"[..]
            }
        );
        assert!(!fixture.stage.try_exists().unwrap());
        fixture.refuses_replay();
    }
}

#[test]
fn full_reinstall_confirmation_keeps_original_v1_digest_serialization() {
    let fixture = Fixture::new();
    let source = Source::open(&fixture.source).unwrap();
    let parent = Held::open(&fixture.parent).unwrap();
    let stage = fixture.stage.file_name().unwrap().to_str().unwrap();
    let attempt = fixture.attempt.file_name().unwrap().to_str().unwrap();
    let digest = sha256_hex(&source.bytes);
    // The original #580 tuple order and values. This is the one saved on disk
    // by existing installations, before the shared calculation was extracted.
    let bytes = serde_json::to_vec(&(
        FULL_REINSTALL_SCOPE,
        &source.path,
        source.identity,
        &digest,
        &fixture.parent,
        parent.dir.identity,
        &fixture.destination,
        stage,
        attempt,
        ArchiveSave::NoSave,
        Vec::<String>::new(),
        vec!["data.dat".to_owned()],
    ))
    .unwrap();
    assert_eq!(fixture.confirmation, sha256_hex(&bytes));
}

#[test]
fn paired_reinstall_faults_keep_both_archives_claim_and_deny_replay() {
    for fault in [
        "beforeRename",
        "lateCollision",
        "corruptSaveCopy",
        "corruptGameCopy",
    ] {
        let fixture = Fixture::with_mode(Mode::SaveOnly);
        let original = fixture.original.as_ref().unwrap();
        let original_bytes = fs::read(original).unwrap();
        let alias = fixture.destination.with_file_name(
            fixture
                .destination
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_ascii_uppercase(),
        );
        let error = fixture
            .apply(|phase| {
                match (fault, phase) {
                    ("beforeRename", PublishPhase::BeforeRename) => {
                        return Err("generated loss before publication".into())
                    }
                    ("lateCollision", PublishPhase::BeforeRename) => {
                        fs::write(&alias, b"keep late collision")?
                    }
                    ("corruptSaveCopy", PublishPhase::BeforeReopen) => {
                        fs::write(fixture.destination.join(SAVE_ARCHIVE), b"changed copy")?
                    }
                    ("corruptGameCopy", PublishPhase::BeforeReopen) => {
                        fs::write(fixture.destination.join(ARCHIVE), b"changed copy")?
                    }
                    _ => {}
                }
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.kind, ZipInstallUncertain, "{fault}");
        let staged = matches!(fault, "beforeRename" | "lateCollision");
        let retained = if staged {
            &fixture.stage
        } else {
            &fixture.destination
        };
        if fault == "lateCollision" {
            assert_eq!(fs::read(&alias).unwrap(), b"keep late collision");
        }
        assert_eq!(
            fs::read(retained.join(ARCHIVE)).unwrap(),
            if fault == "corruptGameCopy" {
                b"changed copy".as_slice()
            } else {
                original_bytes.as_slice()
            }
        );
        assert_eq!(
            fs::read(retained.join(SAVE_ARCHIVE)).unwrap(),
            if fault == "corruptSaveCopy" {
                b"changed copy".as_slice()
            } else {
                fixture.bytes.as_slice()
            }
        );
        assert_eq!(
            fs::read(retained.join("content/game.exe")).unwrap(),
            b"generated original game"
        );
        assert_eq!(
            fs::read(retained.join("content/saves/slot.dat")).unwrap(),
            b"generated inert payload"
        );
        let receipt = fs::read(retained.join(INSTALL_RECEIPT)).unwrap();
        fixture.refuses_replay();
        assert_eq!(fs::read(retained.join(INSTALL_RECEIPT)).unwrap(), receipt);
        assert_eq!(fs::read(original).unwrap(), original_bytes);
        assert_eq!(fixture.stage.try_exists().unwrap(), staged);
    }
}

#[test]
fn archive_choice_uncertain_after_create_preserves_exact_record_and_denies_replay() {
    use crate::zip_game_install::archive_installed::select_archive_confirmed_with_hook;
    use crate::zip_game_install::{
        inspect_archive_installed, plan_archive_selection, select_archive_confirmed,
    };

    let fixture = Fixture::with_payload("inert.exe");
    fixture.apply(|_| Ok(())).unwrap();
    let choice = plan_archive_selection(&fixture.destination, "inert.exe").unwrap();
    let receipt = fs::read(fixture.destination.join(INSTALL_RECEIPT)).unwrap();
    let attempt = fs::read(&fixture.attempt).unwrap();
    let error = select_archive_confirmed_with_hook(
        &fixture.destination,
        "inert.exe",
        &choice.confirmation_sha256,
        || Err("generated loss after writing choice".into()),
    )
    .unwrap_err();
    assert_eq!(error.kind, ZipSelectionUncertain);
    let selection = fixture.destination.join("zip-archive-selection-v1.json");
    let bytes = fs::read(&selection).unwrap();
    let view =
        serde_json::to_value(inspect_archive_installed(&fixture.destination).unwrap()).unwrap();
    assert_eq!(view["selected"], "inert.exe");
    assert_eq!(
        select_archive_confirmed(
            &fixture.destination,
            "inert.exe",
            &choice.confirmation_sha256
        )
        .unwrap_err()
        .kind,
        ZipSelectionOccupied
    );
    assert_eq!(fs::read(selection).unwrap(), bytes);
    assert_eq!(
        fs::read(fixture.destination.join(INSTALL_RECEIPT)).unwrap(),
        receipt
    );
    assert_eq!(fs::read(&fixture.attempt).unwrap(), attempt);
    assert_eq!(
        fs::read(fixture.destination.join("archive.zip")).unwrap(),
        fixture.bytes
    );
    assert_eq!(
        fs::read(fixture.destination.join("content/inert.exe")).unwrap(),
        b"generated inert payload"
    );
    fixture.refuses_replay();
}

#[test]
fn paired_reinstall_confirmation_keeps_original_v1_digest_serialization() {
    let fixture = Fixture::with_mode(Mode::SaveOnly);
    let backup = Source::open(&fixture.source).unwrap();
    let original = Source::open(fixture.original.as_deref().unwrap()).unwrap();
    let parent = Held::open(&fixture.parent).unwrap();
    let stage = fixture.stage.file_name().unwrap().to_str().unwrap();
    let attempt = fixture.attempt.file_name().unwrap().to_str().unwrap();
    // Exact #586 tuple with source identities and owned hex digests, before
    // sharing the calculation with the reader of an existing installation.
    let bytes = serde_json::to_vec(&(
        PAIRED_REINSTALL_SCOPE,
        (&backup.path, backup.identity, sha256_hex(&backup.bytes)),
        (
            &original.path,
            original.identity,
            sha256_hex(&original.bytes),
        ),
        (&fixture.parent, parent.dir.identity),
        &fixture.destination,
        (stage, attempt),
        "saves",
        (
            &["saves".to_owned()][..],
            &["game.exe".to_owned(), "saves/slot.dat".to_owned()][..],
        ),
    ))
    .unwrap();
    assert_eq!(fixture.confirmation, sha256_hex(&bytes));
}

#[test]
fn full_archive_choice_keeps_original_v1_confirmation_serialization() {
    use crate::zip_game_install::{
        common::Tree, plan_archive_selection, private, receipt::Installed,
        windows_files::read_open_regular,
    };

    let fixture = Fixture::with_payload("inert.exe");
    fixture.apply(|_| Ok(())).unwrap();
    let review = plan_archive_selection(&fixture.destination, "inert.exe").unwrap();
    let installed = Installed::open(&fixture.destination).unwrap();
    let parent = Held::open(&fixture.parent).unwrap();
    let archive_pin = private::open_file(&installed.root.dir, "archive.zip").unwrap();
    let (archive, _) = read_open_regular(&archive_pin).unwrap();
    let attempt_pin = private::open_file(
        &parent.dir,
        fixture.attempt.file_name().unwrap().to_str().unwrap(),
    )
    .unwrap();
    let (attempt, _) = read_open_regular(&attempt_pin).unwrap();
    let content = private::open_directory(&installed.root.dir, "content").unwrap();
    let tree = Tree::hold(&content).unwrap();
    let mut directories: Vec<_> = tree
        .held_directories
        .iter()
        .map(|dir| (dir.canonical.as_str(), dir.identity))
        .collect();
    directories.sort_unstable_by_key(|entry| entry.0);
    let candidate = installed
        .record
        .candidates
        .iter()
        .find(|candidate| candidate.path == "inert.exe")
        .unwrap();
    // Independently reproduce the exact #585 full-choice digest, including
    // its route and original record name, without the new shared helper.
    let original_bytes = serde_json::to_vec(&(
        "fullGmmArchiveInitialSelectionV1",
        "zip-archive-selection-v1.json",
        &fixture.destination,
        &installed.receipt,
        &archive,
        &attempt,
        directories,
        &tree.files,
        candidate,
    ))
    .unwrap();
    assert_eq!(review.confirmation_sha256, sha256_hex(&original_bytes));
}

#[test]
fn paired_choice_same_byte_replacements_invalidate_exact_plan() {
    use crate::zip_game_install::{
        inspect_paired_installed, plan_paired_selection, private, select_paired_confirmed,
    };

    for name in ["archive.zip", "save-archive.zip", INSTALL_RECEIPT] {
        let fixture = Fixture::with_mode(Mode::SaveOnly);
        fixture.apply(|_| Ok(())).unwrap();
        let review = plan_paired_selection(&fixture.destination, "game.exe").unwrap();
        let path = fixture.destination.join(name);
        let bytes = fs::read(&path).unwrap();
        let retained = fixture.parent.join("retained exact old copy");
        fs::rename(&path, &retained).unwrap();
        let root = Held::open(&fixture.destination).unwrap();
        private::write_file(&root.dir, name, &bytes).unwrap();
        drop(root);
        // The current literal view still has the right bytes and private
        // policy. The previously confirmed native identity is now stale.
        let current =
            serde_json::to_value(inspect_paired_installed(&fixture.destination).unwrap()).unwrap();
        assert_eq!(current["selected"], serde_json::Value::Null);
        assert_eq!(
            select_paired_confirmed(
                &fixture.destination,
                "game.exe",
                &review.confirmation_sha256
            )
            .unwrap_err()
            .kind,
            ZipPlanChanged,
            "{name}"
        );
        let new_review = plan_paired_selection(&fixture.destination, "game.exe").unwrap();
        assert_ne!(
            new_review.confirmation_sha256, review.confirmation_sha256,
            "{name}"
        );
        assert!(!fixture
            .destination
            .join("zip-paired-selection-v1.json")
            .try_exists()
            .unwrap());
        assert_eq!(fs::read(path).unwrap(), bytes);
        assert_eq!(fs::read(retained).unwrap(), bytes);
        fixture.refuses_replay();
    }
}

#[test]
fn paired_choice_uncertain_after_create_keeps_record_copies_and_denial() {
    use crate::zip_game_install::{
        archive_installed::select_paired_confirmed_with_hook, inspect_paired_installed,
        plan_paired_selection, select_paired_confirmed,
    };

    let fixture = Fixture::with_mode(Mode::SaveOnly);
    fixture.apply(|_| Ok(())).unwrap();
    let review = plan_paired_selection(&fixture.destination, "game.exe").unwrap();
    let paths = [
        "archive.zip",
        "save-archive.zip",
        INSTALL_RECEIPT,
        "content/game.exe",
        "content/saves/slot.dat",
    ];
    let before: Vec<_> = paths
        .iter()
        .map(|path| fs::read(fixture.destination.join(path)).unwrap())
        .collect();
    let attempt = fs::read(&fixture.attempt).unwrap();
    let error = select_paired_confirmed_with_hook(
        &fixture.destination,
        "game.exe",
        &review.confirmation_sha256,
        || Err("generated loss after writing paired choice".into()),
    )
    .unwrap_err();
    assert_eq!(error.kind, ZipSelectionUncertain);
    let marker = fixture.destination.join("zip-paired-selection-v1.json");
    let bytes = fs::read(&marker).unwrap();
    let view =
        serde_json::to_value(inspect_paired_installed(&fixture.destination).unwrap()).unwrap();
    assert_eq!(view["selected"], "game.exe");
    assert_eq!(
        select_paired_confirmed(
            &fixture.destination,
            "game.exe",
            &review.confirmation_sha256
        )
        .unwrap_err()
        .kind,
        ZipSelectionOccupied
    );
    assert_eq!(fs::read(marker).unwrap(), bytes);
    for (path, expected) in paths.iter().zip(before) {
        assert_eq!(fs::read(fixture.destination.join(path)).unwrap(), expected);
    }
    assert_eq!(fs::read(&fixture.attempt).unwrap(), attempt);
    fixture.refuses_replay();
}
