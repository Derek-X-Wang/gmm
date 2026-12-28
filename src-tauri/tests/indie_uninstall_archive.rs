//! The archive experiment is intentionally reachable only from synthetic tests.
#![cfg(windows)]

#[path = "../src/zip_game_install/archive.rs"]
mod archive;
#[path = "../src/zip_game_install/private.rs"]
#[allow(dead_code)]
mod private;
#[path = "../examples/indie_first_use/reinstall_archive.rs"]
mod reinstall_archive;
#[path = "../examples/indie_first_use/uninstall_archive.rs"]
mod uninstall_archive;
#[path = "../src/zip_game_install/windows_files.rs"]
mod windows_files;

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read, Write};

use gmm_lib::core::zip_import::{self, ImportZipOptions};
use uninstall_archive::{Manifest, Mode, Phase, SaveSelection};
use windows_files::AnchoredDir;
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

const GAME: &[u8] = b"generated game\x00\xff";
const INSIDE: &[u8] = b"inside save\x01\xff";
const OUTSIDE: &[u8] = b"outside save\x02\xff";

struct Fixture {
    root: AnchoredDir,
    _temp: tempfile::TempDir,
    original: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let parent = AnchoredDir::open(temp.path()).unwrap();
        let root = private::create(&parent, "owned-generated").unwrap();
        let game = private::create(&root, "game").unwrap();
        let inside = private::create(&game, "saves").unwrap();
        let outside = private::create(&root, "external").unwrap();
        private::create(&inside, "empty").unwrap();
        private::write_file(&game, "data.bin", GAME).unwrap();
        private::write_file(&inside, "slot.dat", INSIDE).unwrap();
        private::write_file(&outside, "slot.dat", OUTSIDE).unwrap();
        private::create(&root, "archives").unwrap();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("data.bin", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(GAME).unwrap();
        let original = zip.finish().unwrap().into_inner();
        private::write_file(&root, "original.zip", &original).unwrap();
        Self {
            root,
            _temp: temp,
            original,
        }
    }

    fn unchanged(&self) {
        for (path, bytes) in [
            ("game/data.bin", GAME),
            ("game/saves/slot.dat", INSIDE),
            ("external/slot.dat", OUTSIDE),
            ("original.zip", self.original.as_slice()),
        ] {
            assert_eq!(fs::read(self.root.path.join(path)).unwrap(), bytes);
        }
        assert!(fs::metadata(self.root.path.join("game/saves/empty"))
            .unwrap()
            .is_dir());
    }

    fn output(&self, name: &str) -> Vec<u8> {
        fs::read(self.root.path.join("archives").join(name)).unwrap()
    }

    fn absent(&self, name: &str) {
        let output = private::open_directory(&self.root, "archives").unwrap();
        assert!(output.is_proven_absent(name).unwrap());
    }
}

fn readback(bytes: &[u8]) -> (Manifest, BTreeMap<String, Vec<u8>>) {
    archive::check(bytes).unwrap();
    let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
    let manifest = serde_json::from_reader(zip.by_name("manifest.json").unwrap()).unwrap();
    let mut files = BTreeMap::new();
    for index in 0..zip.len() {
        let mut file = zip.by_index(index).unwrap();
        if file.name() == "manifest.json" {
            continue;
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert!(files.insert(file.name().to_owned(), bytes).is_none());
    }
    (manifest, files)
}

#[test]
fn modes_have_exact_relative_inventory_and_bytes() {
    let fixture = Fixture::new();
    for (name, mode, save, expected_root, expected) in [
        (
            "inside.zip",
            Mode::GameAndSave,
            SaveSelection::Selected("game/saves"),
            Some("game/saves"),
            vec![
                ("game/", &b""[..]),
                ("game/data.bin", GAME),
                ("game/saves/", &b""[..]),
                ("game/saves/empty/", &b""[..]),
                ("game/saves/slot.dat", INSIDE),
            ],
        ),
        (
            "outside.zip",
            Mode::GameAndSave,
            SaveSelection::Selected("external"),
            Some("save"),
            vec![
                ("game/", &b""[..]),
                ("game/data.bin", GAME),
                ("game/saves/", &b""[..]),
                ("game/saves/empty/", &b""[..]),
                ("game/saves/slot.dat", INSIDE),
                ("save/", &b""[..]),
                ("save/slot.dat", OUTSIDE),
            ],
        ),
        (
            "inside-only.zip",
            Mode::SaveOnly,
            SaveSelection::Selected("game/saves"),
            Some("save"),
            vec![
                ("save/", &b""[..]),
                ("save/empty/", &b""[..]),
                ("save/slot.dat", INSIDE),
            ],
        ),
        (
            "outside-only.zip",
            Mode::SaveOnly,
            SaveSelection::Selected("external"),
            Some("save"),
            vec![("save/", &b""[..]), ("save/slot.dat", OUTSIDE)],
        ),
        (
            "no-save.zip",
            Mode::GameAndSave,
            SaveSelection::NoSave,
            None,
            vec![
                ("game/", &b""[..]),
                ("game/data.bin", GAME),
                ("game/saves/", &b""[..]),
                ("game/saves/empty/", &b""[..]),
                ("game/saves/slot.dat", INSIDE),
            ],
        ),
    ] {
        let ready =
            uninstall_archive::write(&fixture.root, mode, save, name, |_, _, _| Ok(())).unwrap();
        let (manifest, actual) = readback(&fixture.output(name));
        assert_eq!(ready, manifest);
        assert_eq!(manifest.version, 1);
        assert_eq!(manifest.mode, mode);
        assert_eq!(manifest.save_root.as_deref(), expected_root);
        assert_eq!(
            manifest.game_root.as_deref(),
            (mode == Mode::GameAndSave).then_some("game")
        );
        let expected: BTreeMap<_, _> = expected
            .into_iter()
            .map(|(path, bytes)| (path.to_owned(), bytes.to_vec()))
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(manifest.entries.len(), actual.len());
        for entry in &manifest.entries {
            if let Some(size) = entry.bytes {
                let bytes = &actual[&entry.path];
                assert_eq!(size, bytes.len() as u64);
                assert_eq!(
                    entry.sha256.as_deref(),
                    Some(windows_files::sha256_hex(bytes).as_str())
                );
            } else {
                assert_eq!(entry.sha256, None);
                assert!(actual[&format!("{}/", entry.path)].is_empty());
            }
        }
        // Existing importer can parse this envelope. Its payload roots and
        // manifest are preserved, so a later restore must interpret the format.
        let output = fixture.root.path.join("archives").join(name);
        let plan = zip_import::entry_names(&output, ImportZipOptions::default()).unwrap();
        let planned: BTreeMap<_, _> = plan
            .into_iter()
            .map(|entry| {
                (
                    entry.path.to_string_lossy().replace('\\', "/"),
                    entry.is_dir,
                )
            })
            .collect();
        let mut expected_plan: BTreeMap<_, _> = expected
            .keys()
            .map(|path| (path.trim_end_matches('/').to_owned(), path.ends_with('/')))
            .collect();
        expected_plan.insert("manifest.json".to_owned(), false);
        assert_eq!(planned, expected_plan);
        fixture.unchanged();
        println!("{name}: {} entries, exact bytes verified", actual.len());
        for (name, bytes) in actual.iter().filter(|(name, _)| !name.ends_with('/')) {
            println!("{name}: {}", hex::encode(bytes));
        }
    }
}

#[test]
fn failure_and_interruption_do_not_authorize_cleanup() {
    let fixture = Fixture::new();
    let mode = Mode::GameAndSave;
    let save = SaveSelection::Selected("external");
    let mut ready_count = 0;
    let ready =
        uninstall_archive::write(&fixture.root, mode, save, "last-good.zip", |_, _, _| Ok(()));
    if ready.is_ok() {
        ready_count += 1;
    }
    ready.unwrap();
    let good = fixture.output("last-good.zip");
    for (name, mode, invalid) in [
        ("unknown.zip", mode, SaveSelection::Unknown),
        (
            "missing.zip",
            mode,
            SaveSelection::Selected("external/missing"),
        ),
        ("unselected.zip", Mode::SaveOnly, SaveSelection::NoSave),
        ("last-good.zip", mode, save),
    ] {
        let result = uninstall_archive::write(&fixture.root, mode, invalid, name, |_, _, _| Ok(()));
        if result.is_ok() {
            ready_count += 1;
        }
        assert!(result.is_err(), "{name}");
        if name != "last-good.zip" {
            fixture.absent(name);
        }
        assert_eq!(fixture.output("last-good.zip"), good);
        fixture.unchanged();
    }
    let interrupted = uninstall_archive::write(
        &fixture.root,
        mode,
        save,
        "interrupted.zip",
        |phase, _, _| {
            if phase == Phase::StageVerified {
                return Err("simulated interruption before publish".into());
            }
            Ok(())
        },
    );
    assert!(interrupted.is_err());
    fixture.absent("interrupted.zip");
    let corrupt = uninstall_archive::write(
        &fixture.root,
        mode,
        save,
        "corrupt.zip",
        |phase, output, stage| {
            if phase == Phase::StageWritten {
                fs::write(output.path.join(stage), b"truncated generated ZIP")?;
            }
            Ok(())
        },
    );
    assert!(corrupt.is_err());
    fixture.absent("corrupt.zip");
    for (name, rename) in [
        ("changed-bytes.zip", false),
        ("changed-inventory.zip", true),
    ] {
        let altered =
            uninstall_archive::write(&fixture.root, mode, save, name, |phase, output, stage| {
                if phase == Phase::StageWritten {
                    let staged = fs::read(output.path.join(stage))?;
                    let mut old = ZipArchive::new(Cursor::new(staged))?;
                    let mut new = ZipWriter::new(Cursor::new(Vec::new()));
                    let options = SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored);
                    for index in 0..old.len() {
                        let mut entry = old.by_index(index)?;
                        if entry.is_dir() {
                            new.add_directory(entry.name(), options)?;
                        } else {
                            let mut bytes = Vec::new();
                            entry.read_to_end(&mut bytes)?;
                            let path = if entry.name() == "save/slot.dat" {
                                if rename {
                                    "save/other.dat"
                                } else {
                                    bytes[0] ^= 1;
                                    entry.name()
                                }
                            } else {
                                entry.name()
                            };
                            new.start_file(path, options)?;
                            new.write_all(&bytes)?;
                        }
                    }
                    let bytes = new.finish()?.into_inner();
                    archive::check(&bytes)?;
                    fs::write(output.path.join(stage), bytes)?;
                }
                Ok(())
            });
        let error = altered.expect_err("valid but wrong archive").to_string();
        assert!(
            error.contains(if rename {
                "unexpected archive file"
            } else {
                "entry bytes differ"
            }),
            "{error}"
        );
        fixture.absent(name);
        fixture.unchanged();
        assert_eq!(fixture.output("last-good.zip"), good);
    }
    let collision = uninstall_archive::write(
        &fixture.root,
        mode,
        save,
        "collision.zip",
        |phase, output, _| {
            if phase == Phase::StageVerified {
                private::write_file(output, "collision.zip", b"existing destination")?;
            }
            Ok(())
        },
    );
    assert!(collision.is_err());
    assert_eq!(fixture.output("collision.zip"), b"existing destination");
    assert_eq!(fixture.output("last-good.zip"), good);
    fixture.unchanged();
    assert_eq!(ready_count, 1);
    assert_eq!(
        fs::read_dir(fixture.root.path.join("archives"))
            .unwrap()
            .filter(|entry| entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("stage-"))
            .count(),
        5
    );
}

#[test]
fn reinstall_reader_roundtrips_writer_outputs_without_writing_destinations() {
    use reinstall_archive::{
        ExternalDestination as External, LocalHistory, LocalSaveOrigin, Payload, SaveNeed,
    };

    let fixture = Fixture::new();
    let external = private::open_directory(&fixture.root, "external").unwrap();
    // Generic mod import intentionally drops platform junk. The archive reader
    // has to preserve every recorded file, even a name that importer drops.
    private::write_file(&external, "Thumbs.db", b"generated payload").unwrap();
    private::write_file(&external, "zero.dat", b"").unwrap();
    drop(external);
    for (name, mode, selection, expected_save, new_game) in [
        (
            "full-inside.zip",
            Mode::GameAndSave,
            SaveSelection::Selected("game/saves"),
            SaveNeed::IncludedInGame("saves".into()),
            true,
        ),
        (
            "full-external.zip",
            Mode::GameAndSave,
            SaveSelection::Selected("external"),
            SaveNeed::ChooseExternalDestination,
            true,
        ),
        (
            "full-no-save.zip",
            Mode::GameAndSave,
            SaveSelection::NoSave,
            SaveNeed::NoSave,
            true,
        ),
        (
            "save-inside.zip",
            Mode::SaveOnly,
            SaveSelection::Selected("game/saves"),
            SaveNeed::ChooseSaveDestination,
            false,
        ),
        (
            "save-external.zip",
            Mode::SaveOnly,
            SaveSelection::Selected("external"),
            SaveNeed::ChooseSaveDestination,
            false,
        ),
    ] {
        uninstall_archive::write(&fixture.root, mode, selection, name, |_, _, _| Ok(())).unwrap();
        let bytes = fixture.output(name);
        let digest = windows_files::sha256_hex(&bytes);
        let (verified, needs) =
            reinstall_archive::read_saved(Some(&digest), Some(&bytes), None, External::Unchosen)
                .unwrap();
        assert_eq!(needs.new_game, new_game);
        assert_eq!(needs.save, expected_save);

        // Compare to an independent direct ZIP read, with no filtered entries.
        let (_, actual) = readback(&bytes);
        let expected: BTreeMap<_, _> = actual
            .into_iter()
            .map(|(name, data)| {
                let payload = if name.ends_with('/') {
                    Payload::Directory
                } else {
                    Payload::File(data)
                };
                (name.trim_end_matches('/').to_owned(), payload)
            })
            .collect();
        assert_eq!(verified.payload(), &expected);
        if new_game {
            assert_eq!(
                verified.payload()["game/data.bin"],
                Payload::File(GAME.to_vec())
            );
            assert_eq!(
                verified.payload()["game/saves/slot.dat"],
                Payload::File(INSIDE.to_vec())
            );
            if selection_is_external(selection) {
                assert_eq!(
                    verified.payload()["save/slot.dat"],
                    Payload::File(OUTSIDE.to_vec())
                );
                assert!(reinstall_archive::read_saved(
                    Some(&digest),
                    Some(&bytes),
                    None,
                    External::OccupiedOrUncertain
                )
                .is_err());
                assert_eq!(
                    verified
                        .destination_needs(None, External::ProvenAbsent)
                        .unwrap()
                        .save,
                    SaveNeed::ExternalNewOnly
                );
            } else {
                assert!(!verified.payload().contains_key("save"));
            }
        } else {
            assert!(!verified.payload().contains_key("game"));
            let external = selection_is_external(selection);
            assert_eq!(
                verified.payload()["save/slot.dat"],
                Payload::File(if external { OUTSIDE } else { INSIDE }.to_vec())
            );
            let origin = if external {
                LocalSaveOrigin::External
            } else {
                LocalSaveOrigin::InsideGame("saves")
            };
            let history = LocalHistory {
                archive_sha256: &digest,
                origin,
            };
            let expected = if external {
                SaveNeed::ChooseExternalDestination
            } else {
                SaveNeed::InsideGameFromHistory("saves".into())
            };
            assert_eq!(
                verified
                    .destination_needs(Some(history), External::Unchosen)
                    .unwrap()
                    .save,
                expected
            );
            assert_eq!(
                verified
                    .destination_needs(
                        Some(LocalHistory {
                            archive_sha256: "different archive",
                            origin
                        }),
                        External::Unchosen
                    )
                    .unwrap()
                    .save,
                SaveNeed::ChooseSaveDestination
            );
            if external {
                assert!(reinstall_archive::read_saved(
                    Some(&digest),
                    Some(&bytes),
                    Some(history),
                    External::OccupiedOrUncertain
                )
                .is_err());
                assert_eq!(
                    verified
                        .destination_needs(Some(history), External::ProvenAbsent)
                        .unwrap()
                        .save,
                    SaveNeed::ExternalNewOnly
                );
            }
        }
        assert!(
            reinstall_archive::read_saved(None, Some(&bytes), None, External::Unchosen).is_err()
        );
        assert!(
            reinstall_archive::read_saved(Some(&digest), None, None, External::Unchosen).is_err()
        );
        assert!(reinstall_archive::read_saved(
            Some("different archive"),
            Some(&bytes),
            None,
            External::Unchosen
        )
        .is_err());
        if selection_is_external(selection) {
            assert_eq!(
                verified.payload()["save/Thumbs.db"],
                Payload::File(b"generated payload".to_vec())
            );
            assert_eq!(
                verified.payload()["save/zero.dat"],
                Payload::File(Vec::new())
            );
        }
        assert_eq!(fixture.output(name), bytes);
        fixture.unchanged();
        assert_eq!(
            fs::read(fixture.root.path.join("external/Thumbs.db")).unwrap(),
            b"generated payload"
        );
        assert!(fs::read(fixture.root.path.join("external/zero.dat"))
            .unwrap()
            .is_empty());
    }
}

fn selection_is_external(selection: SaveSelection<'_>) -> bool {
    matches!(selection, SaveSelection::Selected("external"))
}

/// Build generated variants of a verified archive without touching its file.
fn reader_variant(manifest: &[u8], payload: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("manifest.json", options).unwrap();
    zip.write_all(manifest).unwrap();
    for (name, bytes) in payload {
        if name.ends_with('/') {
            zip.add_directory(name, options).unwrap();
        } else {
            zip.start_file(name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn reinstall_reader_refuses_inconsistent_generated_archives_and_preserves_originals() {
    let fixture = Fixture::new();
    uninstall_archive::write(
        &fixture.root,
        Mode::SaveOnly,
        SaveSelection::Selected("game/saves"),
        "good.zip",
        |_, _, _| Ok(()),
    )
    .unwrap();
    let good = fixture.output("good.zip");
    let (manifest, payload) = readback(&good);
    let raw = serde_json::to_vec(&manifest).unwrap();
    assert!(reinstall_archive::read(&reader_variant(&raw, &payload)).is_ok());

    let mut wrong_version: Manifest = serde_json::from_slice(&raw).unwrap();
    wrong_version.version = 2;
    let mut wrong_mode: Manifest = serde_json::from_slice(&raw).unwrap();
    wrong_mode.mode = Mode::GameAndSave;
    let mut wrong_root: Manifest = serde_json::from_slice(&raw).unwrap();
    wrong_root.save_root = Some("other".into());
    let mut wrong_kind: Manifest = serde_json::from_slice(&raw).unwrap();
    let file = wrong_kind
        .entries
        .iter_mut()
        .find(|entry| entry.path == "save/slot.dat")
        .unwrap();
    file.bytes = None;
    file.sha256 = None;
    let mut wrong_size: Manifest = serde_json::from_slice(&raw).unwrap();
    wrong_size
        .entries
        .iter_mut()
        .find(|entry| entry.path == "save/slot.dat")
        .unwrap()
        .bytes = Some(99);
    let mut wrong_hash: Manifest = serde_json::from_slice(&raw).unwrap();
    wrong_hash
        .entries
        .iter_mut()
        .find(|entry| entry.path == "save/slot.dat")
        .unwrap()
        .sha256 = Some("0".repeat(64));
    let mut missing_root: Manifest = serde_json::from_slice(&raw).unwrap();
    missing_root.entries.retain(|entry| entry.path != "save");
    let mut huge_size: Manifest = serde_json::from_slice(&raw).unwrap();
    huge_size
        .entries
        .iter_mut()
        .find(|entry| entry.path == "save/slot.dat")
        .unwrap()
        .bytes = Some(windows_files::READ_LIMIT + 1);
    for altered in [
        wrong_version,
        wrong_mode,
        wrong_root,
        wrong_kind,
        wrong_size,
        wrong_hash,
        missing_root,
        huge_size,
    ] {
        assert!(reinstall_archive::read(&reader_variant(
            &serde_json::to_vec(&altered).unwrap(),
            &payload
        ))
        .is_err());
    }

    // Use original writer field order while omitting a required null or adding
    // an unrecognized field, so the schema checks cannot pass accidentally.
    let text = String::from_utf8(raw.clone()).unwrap();
    let missing = text.replace("\"game_root\":null,", "");
    let unknown = text.replacen("{", "{\"unknown\":true,", 1);
    assert_ne!(missing, text);
    assert_ne!(unknown, text);
    for invalid_schema in [missing, unknown] {
        assert!(
            reinstall_archive::read(&reader_variant(invalid_schema.as_bytes(), &payload)).is_err()
        );
    }

    // All variants have valid ZIP headers; their contents disagree with the
    // original writer's manifest in count, name, kind, length or hash.
    let mut missing = payload.clone();
    missing.remove("save/empty/").unwrap();
    let mut extra = payload.clone();
    extra.insert("save/extra.dat".into(), vec![42]);
    let mut renamed = payload.clone();
    let data = renamed.remove("save/slot.dat").unwrap();
    renamed.insert("save/other.dat".into(), data);
    let mut wrong_kind = payload.clone();
    wrong_kind.remove("save/empty/").unwrap();
    wrong_kind.insert("save/empty".into(), Vec::new());
    let mut changed = payload.clone();
    changed.get_mut("save/slot.dat").unwrap()[0] ^= 1;
    let mut shortened = payload.clone();
    shortened.get_mut("save/slot.dat").unwrap().pop();
    for altered in [missing, extra, renamed, wrong_kind, changed, shortened] {
        let bytes = reader_variant(&raw, &altered);
        archive::check(&bytes).unwrap();
        assert!(reinstall_archive::read(&bytes).is_err());
    }
    let oversized_manifest = vec![b' '; archive::MAX_PATH_BYTES * 2];
    assert!(reinstall_archive::read(&reader_variant(&oversized_manifest, &payload)).is_err());
    assert!(reinstall_archive::read(&good[..good.len() - 1]).is_err());
    assert_eq!(fixture.output("good.zip"), good);
    fixture.unchanged();
}
