//! Generated archives and explicit destinations through the desktop adapter.

use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Write as _};

use tempfile::TempDir;
use zip::write::SimpleFileOptions;

use super::*;
use crate::zip_game_install::reinstall_archive::{Entry, Manifest};
use crate::zip_game_install::windows_files::{read_open_regular, sha256_hex};
use crate::zip_game_install_dialogs::save_archive_copy;

fn generated_archive(mode: ArchiveCopyMode, payload: &[u8]) -> Vec<u8> {
    let root = match mode {
        ArchiveCopyMode::GameAndSave => "game",
        ArchiveCopyMode::SaveOnly => "save",
    };
    let name = format!("{root}/generated.dat");
    let manifest = Manifest {
        version: 1,
        mode,
        game_root: (mode == ArchiveCopyMode::GameAndSave).then(|| root.into()),
        save_root: (mode == ArchiveCopyMode::SaveOnly).then(|| root.into()),
        entries: vec![
            Entry {
                path: root.into(),
                bytes: None,
                sha256: None,
            },
            Entry {
                path: name.clone(),
                bytes: Some(payload.len() as u64),
                sha256: Some(sha256_hex(payload)),
            },
        ],
    };
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("manifest.json", options).unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.add_directory(format!("{root}/"), options).unwrap();
    zip.start_file(name, options).unwrap();
    zip.write_all(payload).unwrap();
    zip.finish().unwrap().into_inner()
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    source: PathBuf,
    parent: PathBuf,
    destination: PathBuf,
    bytes: Vec<u8>,
}

fn fingerprint(path: &Path) -> Fingerprint {
    read_open_regular(&File::open(path).unwrap()).unwrap().0
}

impl Fixture {
    fn new(mode: ArchiveCopyMode) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let canonical = fs::canonicalize(temp.path()).unwrap();
        let root = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let source = root.join("existing.zip");
        let parent = root.join("exports");
        fs::create_dir(&parent).unwrap();
        let destination = parent.join("separate.zip");
        let bytes = generated_archive(mode, b"generated historical payload");
        fs::write(&source, &bytes).unwrap();
        fs::write(parent.join("unrelated.txt"), b"keep").unwrap();
        Self {
            _temp: temp,
            root,
            source,
            parent,
            destination,
            bytes,
        }
    }

    fn untouched(&self, original: &Fingerprint, unrelated: &Fingerprint) {
        assert_eq!(&fingerprint(&self.source), original);
        assert_eq!(fs::read(&self.source).unwrap(), self.bytes);
        assert_eq!(&fingerprint(&self.parent.join("unrelated.txt")), unrelated);
        assert_eq!(
            fs::read(self.parent.join("unrelated.txt")).unwrap(),
            b"keep"
        );
    }

    fn no_copy(&self) {
        assert!(!self.destination.exists());
        assert_eq!(fs::read_dir(&self.parent).unwrap().count(), 1);
    }

    fn refuse(&self, destination: &Path) {
        assert!(save_archive_copy(&self.source, destination, |_| {
            panic!("unsafe or occupied path reached confirmation")
        })
        .is_err());
    }
}

#[test]
fn desktop_archive_copy_confirms_exact_paths_and_modes_and_preserves_originals() {
    for mode in [ArchiveCopyMode::GameAndSave, ArchiveCopyMode::SaveOnly] {
        let fixture = Fixture::new(mode);
        let original = fingerprint(&fixture.source);
        let unrelated = fingerprint(&fixture.parent.join("unrelated.txt"));
        let copied = save_archive_copy(&fixture.source, &fixture.destination, |review| {
            assert_eq!(review.source, fixture.source);
            assert_eq!(review.destination, fixture.destination);
            assert_eq!(review.mode, mode);
            assert_eq!(review.archive_sha256, original.sha256);
            fixture.no_copy();
            Ok(true)
        })
        .unwrap()
        .unwrap();
        let ArchiveCopyOutcome::Verified { review } = copied else {
            panic!("the final copy was not verified");
        };
        assert_eq!(review.destination, fixture.destination);
        let final_pin = fingerprint(&fixture.destination);
        assert_ne!(final_pin.identity, original.identity);
        assert_eq!(final_pin.sha256, original.sha256);
        assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.bytes);
        assert_eq!(
            reinstall_archive::read(&fs::read(&fixture.destination).unwrap())
                .unwrap()
                .manifest
                .mode,
            mode
        );
        assert_eq!(fs::read_dir(&fixture.parent).unwrap().count(), 2);
        fixture.refuse(&fixture.destination);
        assert_eq!(fingerprint(&fixture.destination), final_pin);
        fixture.untouched(&original, &unrelated);
    }
}

#[test]
fn desktop_archive_copy_declines_without_writing_and_refuses_stale_or_unsafe_selection() {
    let fixture = Fixture::new(ArchiveCopyMode::SaveOnly);
    let original = fingerprint(&fixture.source);
    let unrelated = fingerprint(&fixture.parent.join("unrelated.txt"));
    assert!(
        save_archive_copy(&fixture.source, &fixture.destination, |_| Ok(false))
            .unwrap()
            .is_none()
    );
    assert!(
        save_archive_copy(&fixture.source, &fixture.destination, |_| {
            Err(CommandError::other("generated confirmation expired"))
        })
        .is_err()
    );
    fixture.no_copy();
    fixture.refuse(&fixture.source);
    fixture.refuse(&fixture.root.join("missing").join("copy.zip"));
    fixture.refuse(Path::new("relative.zip"));
    fixture.refuse(&fixture.parent.join("gmm-archive-incomplete-test.zip"));
    fixture.refuse(&fixture.parent.join("unsafe.zip:stream"));
    fixture.refuse(&fixture.parent.join("CON.zip"));
    let managed = fixture.root.join("zip-install-generated");
    fs::create_dir(&managed).unwrap();
    fixture.refuse(&managed.join("copy.zip"));
    assert_eq!(fs::read_dir(&managed).unwrap().count(), 0);
    let alias = fixture.root.join("alias");
    junction::create(&fixture.parent, &alias).unwrap();
    fixture.refuse(&alias.join("copy.zip"));
    junction::delete(&alias).unwrap();
    fixture.no_copy();

    // Changed bytes at the same source identity cannot be substituted.
    let changed = generated_archive(ArchiveCopyMode::SaveOnly, b"changed generated payload");
    assert!(
        save_archive_copy(&fixture.source, &fixture.destination, |_| {
            fs::write(&fixture.source, &changed).unwrap();
            Ok(true)
        })
        .is_err()
    );
    assert_eq!(fs::read(&fixture.source).unwrap(), changed);
    assert_eq!(fingerprint(&fixture.source).identity, original.identity);
    fixture.no_copy();
    fs::write(&fixture.source, &fixture.bytes).unwrap();

    // A new file at the reviewed name, even with identical bytes, is stale.
    let archived = fixture.root.join("moved.zip");
    assert!(
        save_archive_copy(&fixture.source, &fixture.destination, |_| {
            fs::rename(&fixture.source, &archived).unwrap();
            fs::write(&fixture.source, &fixture.bytes).unwrap();
            Ok(true)
        })
        .is_err()
    );
    fixture.no_copy();
    assert_eq!(fingerprint(&archived), original);
    let replacement = fingerprint(&fixture.source);
    assert_ne!(replacement.identity, original.identity);

    // A new directory at the reviewed destination path is stale, too.
    let moved = fixture.root.join("moved-exports");
    assert!(
        save_archive_copy(&fixture.source, &fixture.destination, |_| {
            fs::rename(&fixture.parent, &moved).unwrap();
            fs::create_dir(&fixture.parent).unwrap();
            Ok(true)
        })
        .is_err()
    );
    assert_eq!(fs::read_dir(&fixture.parent).unwrap().count(), 0);
    assert_eq!(fingerprint(&moved.join("unrelated.txt")), unrelated);
    assert_eq!(fingerprint(&fixture.source), replacement);
}

#[test]
fn desktop_archive_copy_rejects_unverified_sources_and_late_collision() {
    let fixture = Fixture::new(ArchiveCopyMode::GameAndSave);
    let original = fingerprint(&fixture.source);
    let unrelated = fingerprint(&fixture.parent.join("unrelated.txt"));
    for (name, bytes) in [
        ("ordinary.zip", b"not a GMM archive".as_slice()),
        ("gmm-archive-incomplete-x.zip", fixture.bytes.as_slice()),
    ] {
        let path = fixture.root.join(name);
        fs::write(&path, bytes).unwrap();
        assert!(save_archive_copy(&path, &fixture.destination, |_| {
            panic!("unverified source reached confirmation")
        })
        .is_err());
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    {
        let _writer = OpenOptions::new()
            .write(true)
            .open(&fixture.source)
            .unwrap();
        assert!(
            save_archive_copy(&fixture.source, &fixture.destination, |_| {
                panic!("held writer reached confirmation")
            })
            .is_err()
        );
    }
    let alias = fixture.root.join("alias.zip");
    fs::hard_link(&fixture.source, &alias).unwrap();
    assert!(save_archive_copy(&alias, &fixture.destination, |_| {
        panic!("hardlink reached confirmation")
    })
    .is_err());
    fs::remove_file(alias).unwrap(); // Generated fixture only.
    fixture.no_copy();

    assert!(
        save_archive_copy(&fixture.source, &fixture.destination, |_| {
            fs::write(&fixture.destination, b"late unrelated file").unwrap();
            Ok(true)
        })
        .is_err()
    );
    assert_eq!(
        fs::read(&fixture.destination).unwrap(),
        b"late unrelated file"
    );
    assert_eq!(fs::read_dir(&fixture.parent).unwrap().count(), 2);
    fixture.untouched(&original, &unrelated);
}

#[test]
fn desktop_archive_copy_preserves_partial_and_late_collision_stages() {
    let fixture = Fixture::new(ArchiveCopyMode::SaveOnly);
    let original = fingerprint(&fixture.source);
    let unrelated = fingerprint(&fixture.parent.join("unrelated.txt"));
    let mut partial = None;
    assert!(save_with_checkpoint(
        &fixture.source,
        &fixture.destination,
        |_| Ok(true),
        |phase, path| {
            assert!(phase == ExportCheckpoint::StagePartial);
            assert!(!fixture.destination.exists());
            partial = Some(path.to_owned());
            Err("generated interrupted write".into())
        }
    )
    .is_err());
    let partial = partial.unwrap();
    assert_eq!(partial.extension().unwrap(), "partial");
    assert_eq!(
        fs::read(&partial).unwrap(),
        fixture.bytes[..fixture.bytes.len() / 2]
    );
    let partial_pin = fingerprint(&partial);

    let mut stage = None;
    let mut collision = None;
    assert!(save_with_checkpoint(
        &fixture.source,
        &fixture.destination,
        |_| Ok(true),
        |phase, path| {
            if phase == ExportCheckpoint::BeforePublish {
                assert!(OpenOptions::new().write(true).open(path).is_err());
                assert!(fs::rename(path, fixture.parent.join("moved.partial")).is_err());
                assert!(OpenOptions::new()
                    .write(true)
                    .open(&fixture.source)
                    .is_err());
                stage = Some(path.to_owned());
                fs::write(&fixture.destination, b"late collision")?;
                collision = Some(fingerprint(&fixture.destination));
            }
            assert!(phase != ExportCheckpoint::Published);
            Ok(())
        }
    )
    .unwrap_err()
    .message
    .contains("Collision"));
    assert_eq!(fs::read(stage.unwrap()).unwrap(), fixture.bytes);
    assert_eq!(fingerprint(&partial), partial_pin);
    assert_eq!(fingerprint(&fixture.destination), collision.unwrap());
    assert_eq!(fs::read_dir(&fixture.parent).unwrap().count(), 4);
    fixture.untouched(&original, &unrelated);
}

#[test]
fn desktop_archive_copy_reports_published_but_unverified_and_retains_final_bytes() {
    let fixture = Fixture::new(ArchiveCopyMode::GameAndSave);
    let original = fingerprint(&fixture.source);
    let unrelated = fingerprint(&fixture.parent.join("unrelated.txt"));
    let mut stage_pin = None;
    let result = save_with_checkpoint(
        &fixture.source,
        &fixture.destination,
        |_| Ok(true),
        |phase, path| {
            match phase {
                ExportCheckpoint::StagePartial => assert!(!fixture.destination.exists()),
                ExportCheckpoint::BeforePublish => stage_pin = Some(fingerprint(path)),
                ExportCheckpoint::Published => {
                    assert_eq!(path, fixture.destination);
                    assert!(OpenOptions::new().write(true).open(path).is_err());
                    assert!(fs::rename(path, fixture.parent.join("moved.zip")).is_err());
                    // Make the exact directory unsuitable during the independent
                    // final verification, without modifying the published file.
                    fs::write(
                        fixture.parent.join("zip-install-v1.json"),
                        b"generated obstruction",
                    )?;
                }
            }
            Ok(())
        },
    )
    .unwrap()
    .unwrap();
    let ArchiveCopyOutcome::PublishedUnverified { review, reason } = result else {
        panic!("unverified final name reported as success");
    };
    assert_eq!(review.destination, fixture.destination);
    assert!(reason.contains("outside previous installations"));
    assert_eq!(fingerprint(&fixture.destination), stage_pin.unwrap());
    assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.bytes);
    assert_eq!(fs::read_dir(&fixture.parent).unwrap().count(), 3);
    fixture.refuse(&fixture.destination);
    fixture.untouched(&original, &unrelated);
}

#[test]
fn desktop_archive_copy_final_reopen_fault_never_reports_verified() {
    let fixture = Fixture::new(ArchiveCopyMode::SaveOnly);
    let original = fingerprint(&fixture.source);
    let unrelated = fingerprint(&fixture.parent.join("unrelated.txt"));
    let result = save_with_checkpoint(
        &fixture.source,
        &fixture.destination,
        |_| Ok(true),
        |phase, _| {
            // Synthetic failure at the final reopen boundary, after the
            // real no-replace rename. The native reopen is covered by the
            // successful copies and the late destination check above.
            if phase == ExportCheckpoint::Published {
                return Err("generated final reopen failure".into());
            }
            Ok(())
        },
    )
    .unwrap()
    .unwrap();
    let ArchiveCopyOutcome::PublishedUnverified { review, reason } = result else {
        panic!("final reopen fault reported as success");
    };
    assert_eq!(review.destination, fixture.destination);
    assert_eq!(reason, "generated final reopen failure");
    assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.bytes);
    let final_pin = fingerprint(&fixture.destination);
    fixture.refuse(&fixture.destination);
    assert_eq!(fingerprint(&fixture.destination), final_pin);
    fixture.untouched(&original, &unrelated);
}
