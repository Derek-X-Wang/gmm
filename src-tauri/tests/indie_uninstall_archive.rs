//! The archive experiment is intentionally reachable only from synthetic tests.
#![cfg(windows)]

#[path = "../examples/indie_first_use/archive.rs"]
mod archive;
#[path = "../examples/indie_first_use/private.rs"]
#[allow(dead_code)]
mod private;
#[path = "../examples/indie_first_use/uninstall_archive.rs"]
mod uninstall_archive;
#[path = "support/windows_files.rs"]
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
