//! Generated-file-only adapter for the independent recording guard.
#![cfg(windows)]

#[path = "../src/zip_game_install/archive.rs"]
mod archive;
#[path = "../src/zip_game_install/private.rs"]
#[allow(dead_code)]
mod private;
#[path = "../examples/indie_first_use/reinstall_archive.rs"]
#[allow(dead_code)]
mod reinstall_archive;
#[path = "../examples/indie_first_use/uninstall_archive.rs"]
mod uninstall_archive;
#[path = "../examples/indie_first_use/uninstall_guard.rs"]
mod uninstall_guard;
#[path = "../src/zip_game_install/windows_files.rs"]
mod windows_files;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Write};

use uninstall_archive::{Mode, Phase, SaveSelection};
use uninstall_guard::{Current, Observation, Operation, Save, SaveScope, Session};
use windows_files::{read_open_regular, AnchoredDir, FileIdentity};
use zip::{write::SimpleFileOptions, ZipWriter};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Inventory = BTreeMap<String, (FileIdentity, Option<Vec<u8>>)>;
const GAME: &[u8] = b"generated game\x00\xff";
const INSIDE: &[u8] = b"generated inside save\x01";
const OUTSIDE: &[u8] = b"generated outside save\x02";
const FINAL: &str = "new.zip";

struct Fixture {
    root: AnchoredDir,
    _parent: AnchoredDir,
    _temp: tempfile::TempDir,
    current: Current,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let parent = AnchoredDir::open(temp.path()).unwrap();
        let root = private::create(&parent, "owned-generated").unwrap();
        let game = private::create(&root, "game").unwrap();
        let inside = private::create(&game, "saves").unwrap();
        private::create(&inside, "empty").unwrap();
        let outside = private::create(&root, "external").unwrap();
        private::write_file(&game, "data.bin", GAME).unwrap();
        private::write_file(&inside, "slot.dat", INSIDE).unwrap();
        private::write_file(&outside, "slot.dat", OUTSIDE).unwrap();
        private::create(&root, "archives").unwrap();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("data.bin", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(GAME).unwrap();
        let original = zip.finish().unwrap().into_inner();
        let original = private::write_file(&root, "original.zip", &original).unwrap();
        // Simulate the current authority reading its installation receipt and
        // confirmed save choice while holding its session fence. No launcher,
        // installed game, or production authority is contacted.
        let current = Current {
            owner: root.identity,
            game: game.identity,
            original,
            session: Session::Idle(1),
            save: Save::Inside {
                path: "game/saves".into(),
                identity: inside.identity,
            },
        };
        let fixture = Self {
            root,
            _parent: parent,
            _temp: temp,
            current,
        };
        fixture.write_prior();
        fixture
    }

    fn outside(&self) -> Save {
        Save::Outside {
            path: "external".into(),
            identity: self.root.open_child_dir("external").unwrap().identity,
        }
    }

    fn write_prior(&self) {
        uninstall_archive::write(
            &self.root,
            Mode::GameAndSave,
            SaveSelection::Selected("game/saves"),
            "earlier.zip",
            |_, _, _| Ok(()),
        )
        .unwrap();
    }

    fn begin(&self, current: Current, mode: Option<Mode>) -> Result<Operation<'_>> {
        Operation::begin(&self.root, current, mode, FINAL)
    }

    fn publish(
        &self,
        operation: &mut Operation<'_>,
        mode: Mode,
        save: SaveSelection<'_>,
    ) -> Result<()> {
        uninstall_archive::write(&self.root, mode, save, FINAL, |phase, output, stage| {
            if phase == Phase::StageVerified {
                let before = self.inventory();
                let result = operation.observe_stage(mode, save, output, stage);
                assert_eq!(self.inventory(), before);
                result?;
            }
            Ok(())
        })?;
        Ok(())
    }

    fn inventory(&self) -> Inventory {
        fn collect(dir: &AnchoredDir, prefix: &str, result: &mut Inventory) {
            for entry in fs::read_dir(&dir.path).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name();
                let name = name.to_str().unwrap();
                let path = format!("{prefix}{name}");
                if entry.file_type().unwrap().is_dir() {
                    let child = private::open_directory(dir, name).unwrap();
                    result.insert(path.clone(), (child.identity, None));
                    collect(&child, &format!("{path}/"), result);
                } else {
                    let file = private::open_file(dir, name).unwrap();
                    let (fingerprint, bytes) = read_open_regular(&file).unwrap();
                    result.insert(path, (fingerprint.identity, Some(bytes)));
                }
            }
        }
        let mut result = BTreeMap::new();
        collect(&self.root, "", &mut result);
        result
    }

    fn assert_refused(&self, operation: Operation<'_>, current: impl FnMut() -> Result<Current>) {
        let before = self.inventory();
        let mut records = Vec::new();
        let result = operation.record(current, |observation| records.push(observation));
        assert!(result.is_err());
        assert!(records.is_empty());
        assert_eq!(self.inventory(), before);
    }
}

#[test]
fn both_modes_record_only_exact_current_capture() {
    for (mode, selection, expected) in [
        (
            Mode::GameAndSave,
            "inside",
            Observation::GameAndSaveArchive(SaveScope::InsideGame),
        ),
        (
            Mode::GameAndSave,
            "outside",
            Observation::GameAndSaveArchive(SaveScope::OutsideGamePreserved),
        ),
        (
            Mode::GameAndSave,
            "none",
            Observation::GameAndSaveArchive(SaveScope::ConfirmedNone),
        ),
        (
            Mode::SaveOnly,
            "inside",
            Observation::SavesOnlyArchive(SaveScope::InsideGame),
        ),
        (
            Mode::SaveOnly,
            "outside",
            Observation::SavesOnlyArchive(SaveScope::OutsideGamePreserved),
        ),
    ] {
        let fixture = Fixture::new();
        let before = fixture.inventory();
        let mut current = fixture.current.clone();
        let selection = match selection {
            "inside" => SaveSelection::Selected("game/saves"),
            "outside" => {
                current.save = fixture.outside();
                SaveSelection::Selected("external")
            }
            "none" => {
                current.save = Save::ConfirmedNone;
                SaveSelection::NoSave
            }
            _ => unreachable!(),
        };
        let mut operation = fixture.begin(current.clone(), Some(mode)).unwrap();
        fixture.publish(&mut operation, mode, selection).unwrap();
        let published = fixture.inventory();
        let mut records = Vec::new();
        operation
            .record(
                || Ok(current.clone()),
                |observation| records.push(observation),
            )
            .unwrap();
        assert_eq!(records, vec![expected]);
        assert_eq!(fixture.inventory(), published);
        let mut preserved = published;
        let (archive_identity, archive_bytes) = preserved.remove("archives/new.zip").unwrap();
        let archive_bytes = archive_bytes.unwrap();
        assert_eq!(preserved, before);
        let output = private::open_directory(&fixture.root, "archives").unwrap();
        let file = private::open_file(&output, FINAL).unwrap();
        let (fingerprint, actual) = read_open_regular(&file).unwrap();
        assert_eq!(fingerprint.identity, archive_identity);
        assert_eq!(actual, archive_bytes);
        let verified = reinstall_archive::read(&actual).unwrap();
        assert_eq!(
            verified.payload().contains_key("game"),
            mode == Mode::GameAndSave
        );
        assert_eq!(
            verified.payload().contains_key("save"),
            mode == Mode::SaveOnly || matches!(selection, SaveSelection::Selected("external"))
        );
        println!(
            "{mode:?}: final archive readback {} bytes, sha256 {}, exact inventory",
            actual.len(),
            windows_files::sha256_hex(&actual)
        );
    }
}

#[test]
fn unconfirmed_or_unverified_context_and_occupied_output_refuse_without_recording() {
    let fixture = Fixture::new();
    let before = fixture.inventory();
    let original = fixture.current.clone();
    let mut cases = vec![(original.clone(), None)];
    for session in [Session::Pending, Session::Running, Session::Unverified] {
        cases.push((
            Current {
                session,
                ..original.clone()
            },
            Some(Mode::GameAndSave),
        ));
    }
    for save in [
        Save::Unknown,
        Save::Inside {
            path: "game/missing".into(),
            identity: original.game,
        },
        Save::Outside {
            path: "game/saves".into(),
            identity: original.game,
        },
        Save::Inside {
            path: "game/saves".into(),
            identity: original.game,
        },
    ] {
        cases.push((
            Current {
                save,
                ..original.clone()
            },
            Some(Mode::GameAndSave),
        ));
    }
    cases.push((
        Current {
            save: Save::ConfirmedNone,
            ..original.clone()
        },
        Some(Mode::SaveOnly),
    ));
    cases.push((
        Current {
            owner: original.game,
            ..original.clone()
        },
        Some(Mode::GameAndSave),
    ));
    cases.push((
        Current {
            game: original.owner,
            ..original.clone()
        },
        Some(Mode::SaveOnly),
    ));
    for (current, mode) in cases {
        assert!(fixture.begin(current, mode).is_err());
        assert_eq!(fixture.inventory(), before);
    }
    assert!(Operation::begin(
        &fixture.root,
        original,
        Some(Mode::GameAndSave),
        "earlier.zip"
    )
    .is_err());
    assert_eq!(fixture.inventory(), before);
}

#[test]
fn stale_current_authority_and_pending_session_never_record() {
    for session in [
        Session::Idle(2),
        Session::Pending,
        Session::Running,
        Session::Unverified,
    ] {
        let fixture = Fixture::new();
        let mut operation = fixture
            .begin(fixture.current.clone(), Some(Mode::SaveOnly))
            .unwrap();
        fixture
            .publish(
                &mut operation,
                Mode::SaveOnly,
                SaveSelection::Selected("game/saves"),
            )
            .unwrap();
        let mut calls = 0;
        fixture.assert_refused(operation, || {
            calls += 1;
            if calls == 1 {
                Ok(fixture.current.clone())
            } else {
                Ok(Current {
                    session: session.clone(),
                    ..fixture.current.clone()
                })
            }
        });
        assert_eq!(calls, 2);
    }
    let fixture = Fixture::new();
    let mut operation = fixture
        .begin(fixture.current.clone(), Some(Mode::SaveOnly))
        .unwrap();
    fixture
        .publish(
            &mut operation,
            Mode::SaveOnly,
            SaveSelection::Selected("game/saves"),
        )
        .unwrap();
    fixture.assert_refused(operation, || {
        Ok(Current {
            save: fixture.outside(),
            ..fixture.current.clone()
        })
    });
}

#[test]
fn stale_live_bytes_inventory_and_exact_save_identity_never_record() {
    for change in [
        "game",
        "save",
        "new-file",
        "same-bytes-new-identity",
        "outside",
    ] {
        let fixture = Fixture::new();
        let mut current = fixture.current.clone();
        let selection = if change == "outside" {
            current.save = fixture.outside();
            SaveSelection::Selected("external")
        } else {
            SaveSelection::Selected("game/saves")
        };
        let mut operation = fixture
            .begin(current.clone(), Some(Mode::SaveOnly))
            .unwrap();
        fixture
            .publish(&mut operation, Mode::SaveOnly, selection)
            .unwrap();
        match change {
            "game" => {
                fs::write(fixture.root.path.join("game/data.bin"), b"new game bytes").unwrap()
            }
            "save" => fs::write(
                fixture.root.path.join("game/saves/slot.dat"),
                b"new save bytes",
            )
            .unwrap(),
            "new-file" => {
                let game = private::open_directory(&fixture.root, "game").unwrap();
                private::write_file(&game, "new.dat", b"new entry").unwrap();
            }
            "same-bytes-new-identity" => {
                let game = private::open_directory(&fixture.root, "game").unwrap();
                fs::rename(game.path.join("saves"), game.path.join("old-saves")).unwrap();
                let replacement = private::create(&game, "saves").unwrap();
                private::create(&replacement, "empty").unwrap();
                private::write_file(&replacement, "slot.dat", INSIDE).unwrap();
            }
            "outside" => fs::write(
                fixture.root.path.join("external/slot.dat"),
                b"new outside save",
            )
            .unwrap(),
            _ => unreachable!(),
        }
        fixture.assert_refused(operation, || Ok(current.clone()));
    }
}

#[test]
fn missing_stage_wrong_capture_and_postpublication_replacement_never_record() {
    let fixture = Fixture::new();
    let operation = fixture
        .begin(fixture.current.clone(), Some(Mode::GameAndSave))
        .unwrap();
    uninstall_archive::write(
        &fixture.root,
        Mode::GameAndSave,
        SaveSelection::Selected("game/saves"),
        FINAL,
        |_, _, _| Ok(()),
    )
    .unwrap();
    fixture.assert_refused(operation, || Ok(fixture.current.clone()));

    for (mode, selection) in [
        (Mode::GameAndSave, SaveSelection::Unknown),
        (Mode::SaveOnly, SaveSelection::Selected("game/saves")),
        (Mode::GameAndSave, SaveSelection::Selected("external")),
    ] {
        let fixture = Fixture::new();
        let mut operation = fixture
            .begin(fixture.current.clone(), Some(Mode::GameAndSave))
            .unwrap();
        // The writer may retain a private stage after a failed callback. The
        // guard has made no mutation and cannot record this failed publication.
        assert!(fixture.publish(&mut operation, mode, selection).is_err());
        fixture.assert_refused(operation, || Ok(fixture.current.clone()));
    }

    for replacement in ["identical-copy", "different-bytes", "missing"] {
        let fixture = Fixture::new();
        let mut operation = fixture
            .begin(fixture.current.clone(), Some(Mode::GameAndSave))
            .unwrap();
        fixture
            .publish(
                &mut operation,
                Mode::GameAndSave,
                SaveSelection::Selected("game/saves"),
            )
            .unwrap();
        let output = private::open_directory(&fixture.root, "archives").unwrap();
        let final_path = output.path.join(FINAL);
        if replacement == "different-bytes" {
            fs::write(&final_path, b"changed archive bytes").unwrap();
        } else {
            let bytes = fs::read(&final_path).unwrap();
            fs::rename(&final_path, output.path.join("retained.zip")).unwrap();
            if replacement == "identical-copy" {
                private::write_file(&output, FINAL, &bytes).unwrap();
            }
        }
        fixture.assert_refused(operation, || Ok(fixture.current.clone()));
    }
}

#[test]
fn occupied_file_and_unavailable_authority_fail_closed() {
    let fixture = Fixture::new();
    let mut operation = fixture
        .begin(fixture.current.clone(), Some(Mode::SaveOnly))
        .unwrap();
    fixture
        .publish(
            &mut operation,
            Mode::SaveOnly,
            SaveSelection::Selected("game/saves"),
        )
        .unwrap();
    let before = fixture.inventory();
    let busy = OpenOptions::new()
        .write(true)
        .open(fixture.root.path.join("game/saves/slot.dat"))
        .unwrap();
    let mut records = Vec::new();
    assert!(operation
        .record(|| Ok(fixture.current.clone()), |value| records.push(value))
        .is_err());
    drop(busy);
    assert!(records.is_empty());
    assert_eq!(fixture.inventory(), before);

    let fixture = Fixture::new();
    let mut operation = fixture
        .begin(fixture.current.clone(), Some(Mode::SaveOnly))
        .unwrap();
    fixture
        .publish(
            &mut operation,
            Mode::SaveOnly,
            SaveSelection::Selected("game/saves"),
        )
        .unwrap();
    fixture.assert_refused(operation, || Err("current authority offline".into()));
}

#[test]
fn capture_rejects_a_later_writer_snapshot_and_a_late_inventory_change() {
    let fixture = Fixture::new();
    let mut operation = fixture
        .begin(fixture.current.clone(), Some(Mode::SaveOnly))
        .unwrap();
    fs::write(
        fixture.root.path.join("game/saves/slot.dat"),
        b"after capture",
    )
    .unwrap();
    assert!(fixture
        .publish(
            &mut operation,
            Mode::SaveOnly,
            SaveSelection::Selected("game/saves")
        )
        .is_err());
    fixture.assert_refused(operation, || Ok(fixture.current.clone()));

    let fixture = Fixture::new();
    let mut operation = fixture
        .begin(fixture.current.clone(), Some(Mode::SaveOnly))
        .unwrap();
    fixture
        .publish(
            &mut operation,
            Mode::SaveOnly,
            SaveSelection::Selected("game/saves"),
        )
        .unwrap();
    let mut calls = 0;
    let mut after_change = None;
    let mut records = Vec::new();
    let result = operation.record(
        || {
            calls += 1;
            if calls == 2 {
                let game = private::open_directory(&fixture.root, "game").unwrap();
                private::write_file(&game, "late.dat", b"new generated entry").unwrap();
                after_change = Some(fixture.inventory());
            }
            Ok(fixture.current.clone())
        },
        |value| records.push(value),
    );
    assert!(result.is_err());
    assert!(records.is_empty());
    assert_eq!(calls, 2);
    assert_eq!(fixture.inventory(), after_change.unwrap());
}
