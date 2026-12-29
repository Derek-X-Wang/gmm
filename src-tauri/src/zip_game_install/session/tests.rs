//! Generated receipts and a recording handoff. No EXE in these tests is run.

use super::*;
use crate::zip_game_install::{inspect, install, plan_install, reopen, select};
use std::fs;
use std::io::Cursor;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;

struct Fixture {
    _temp: TempDir,
    source: PathBuf,
    view: InstallationView,
}

impl Fixture {
    fn new(entries: &[(&str, &[u8])]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let canonical = fs::canonicalize(temp.path()).unwrap();
        let root = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let source = root.join("input.zip");
        let parent = root.join("chosen");
        fs::create_dir(&parent).unwrap();
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        fs::write(&source, zip.finish().unwrap().into_inner()).unwrap();
        let view = install(
            plan_install(&inspect(&source).unwrap(), &parent).unwrap(),
            true,
        )
        .unwrap();
        Self {
            _temp: temp,
            source,
            view,
        }
    }

    fn multiple() -> Self {
        Self::new(&[
            ("decoy.exe", b"inert decoy"),
            ("bin/chosen.exe", b"inert chosen"),
            ("data.txt", b"unrelated"),
        ])
    }

    fn sole() -> Self {
        Self::new(&[("app.exe", b"inert"), ("data.txt", b"unrelated")])
    }

    fn root(&self) -> &Path {
        self.view.installation()
    }

    fn claim(&self) -> PathBuf {
        self.root().join(CLAIM)
    }

    fn assert_no_claim(&self) {
        assert!(!self.claim().try_exists().unwrap());
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SnapshotEntry {
    Directory,
    File {
        fingerprint: Fingerprint,
        modified: std::time::SystemTime,
        bytes: Vec<u8>,
    },
}

fn inventory(root: &Path) -> BTreeMap<PathBuf, SnapshotEntry> {
    fn visit(root: &Path, path: &Path, entries: &mut BTreeMap<PathBuf, SnapshotEntry>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let name = path.strip_prefix(root).unwrap().to_owned();
            if name == Path::new(CLAIM) {
                // The held zero-share claim cannot be read during ownership.
                continue;
            }
            if entry.file_type().unwrap().is_dir() {
                entries.insert(name, SnapshotEntry::Directory);
                visit(root, &path, entries);
            } else {
                let file = File::open(path).unwrap();
                let modified = file.metadata().unwrap().modified().unwrap();
                let (fingerprint, bytes) = read_open_regular(&file).unwrap();
                entries.insert(
                    name,
                    SnapshotEntry::File {
                        fingerprint,
                        modified,
                        bytes,
                    },
                );
            }
        }
    }
    let mut entries = BTreeMap::new();
    visit(root, root, &mut entries);
    entries
}

#[test]
fn managed_play_requires_the_exact_selected_exe() {
    let fixture = Fixture::multiple();
    assert_eq!(fixture.view.candidates(), ["bin/chosen.exe", "decoy.exe"]);
    assert_eq!(fixture.view.selected(), None);
    let sessions = PlaySessions::default();
    let before = inventory(fixture.root());
    assert!(sessions.reserve_play(&fixture.view).is_err());
    fixture.assert_no_claim();
    assert_eq!(inventory(fixture.root()), before);
    let selected = select(&fixture.view, "bin/chosen.exe").unwrap();
    assert_eq!(selected.selected(), Some("bin/chosen.exe"));
    fixture.assert_no_claim();
    let selected = reopen(fixture.root()).unwrap();
    assert_eq!(selected.selected(), Some("bin/chosen.exe"));
    // A stale unset view may not adopt the racing selection.
    assert!(sessions.reserve_play(&fixture.view).is_err());
    fixture.assert_no_claim();
    let before = inventory(fixture.root());
    let reservation = sessions.reserve_play(&selected).unwrap();
    let mut calls = 0;
    sessions
        .handoff_fixture(&reservation, |held| {
            calls += 1;
            assert_eq!(held.pinned.candidate.path, "bin/chosen.exe");
            let directory = held.pinned._dirs.last().unwrap();
            assert_eq!(
                directory.path,
                held.installed.root.dir.path.join("content").join("bin")
            );
            (&held.pinned._file).rewind().unwrap();
            assert_eq!(
                read_open_regular(&held.pinned._file).unwrap().1,
                b"inert chosen"
            );
            assert!(File::open(fixture.claim()).is_err());
            Ok(Arc::new(()))
        })
        .unwrap();
    assert_eq!(calls, 1);
    assert!(sessions
        .handoff_fixture(&reservation, |_| panic!("duplicate handoff"))
        .is_err());
    assert!(sessions.retains(&reservation).unwrap());
    assert_eq!(inventory(fixture.root()), before);

    let sole = Fixture::sole();
    assert_eq!(sole.view.selected(), Some("app.exe"));
    sole.assert_no_claim();
    let empty = Fixture::new(&[("readme.txt", b"no EXE")]);
    assert!(sessions.reserve_play(&empty.view).is_err());
    empty.assert_no_claim();
}

#[test]
fn managed_play_refuses_stale_selection_and_receipt_before_handoff() {
    // Replace valid selection bytes at a new identity with the old identity
    // still present at another name. A fresh view may inspect the replacement
    // but a previously displayed view cannot reserve it.
    let fixture = Fixture::multiple();
    let view = select(&fixture.view, "bin/chosen.exe").unwrap();
    let name = super::super::receipt::SELECTION;
    let path = fixture.root().join(name);
    let bytes = fs::read(&path).unwrap();
    fs::rename(&path, fixture.root().join("old-selection.json")).unwrap();
    let installed = Installed::open(fixture.root()).unwrap();
    private::write_file(&installed.root.dir, name, &bytes).unwrap();
    drop(installed);
    assert_ne!(reopen(fixture.root()).unwrap().selection, view.selection);
    let before = inventory(fixture.root());
    let sessions = PlaySessions::default();
    assert!(sessions.reserve_play(&view).is_err());
    fixture.assert_no_claim();
    assert_eq!(inventory(fixture.root()), before);

    for relative in ["zip-install-v1.json", "content/app.exe", "content"] {
        let fixture = Fixture::sole();
        let path = fixture.root().join(relative);
        let saved = fixture.root().join("old-object");
        fs::rename(&path, &saved).unwrap();
        if relative == "content" {
            fs::create_dir(&path).unwrap();
            fs::write(path.join("app.exe"), b"inert").unwrap();
        } else if relative == "zip-install-v1.json" {
            let root = super::super::windows_files::AnchoredDir::open(fixture.root()).unwrap();
            private::write_file(&root, relative, &fs::read(&saved).unwrap()).unwrap();
        } else {
            fs::write(&path, fs::read(&saved).unwrap()).unwrap();
        }
        let before = inventory(fixture.root());
        assert!(sessions.reserve_play(&fixture.view).is_err());
        fixture.assert_no_claim();
        assert_eq!(inventory(fixture.root()), before);
    }

    // Sole preselection has no separate file to hold. It must be positively
    // absent again before handoff, even after the reservation was committed.
    let fixture = Fixture::sole();
    let reservation = sessions.reserve_play(&fixture.view).unwrap();
    let root = super::super::windows_files::AnchoredDir::open(fixture.root()).unwrap();
    private::write_file(&root, name, b"{}").unwrap();
    assert!(sessions
        .handoff_fixture(&reservation, |_| panic!("stale preselection handed off"))
        .is_err());
    assert!(sessions.retains(&reservation).unwrap());
}

#[test]
fn concurrent_managed_play_reservations_keep_exactly_one_owner() {
    let fixture = Fixture::sole();
    let left = PlaySessions::default();
    let right = PlaySessions::default();
    let gate = std::sync::Barrier::new(2);
    let (first, second) = std::thread::scope(|scope| {
        let thread = scope.spawn(|| {
            gate.wait();
            left.reserve_play(&fixture.view)
        });
        gate.wait();
        let second = right.reserve_play(&fixture.view);
        (thread.join().unwrap(), second)
    });
    let reservation = match (first, second) {
        (Ok(reservation), Err(_)) => {
            assert!(left.retains(&reservation).unwrap());
            assert!(!right.retains(&reservation).unwrap());
            reservation
        }
        (Err(_), Ok(reservation)) => {
            assert!(!left.retains(&reservation).unwrap());
            assert!(right.retains(&reservation).unwrap());
            reservation
        }
        _ => panic!("concurrent reservation must have exactly one winner"),
    };
    drop((left, right));
    let bytes = fs::read(fixture.claim()).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["token"],
        reservation.token
    );
    assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
    assert_eq!(fs::read(fixture.claim()).unwrap(), bytes);
}

#[test]
fn managed_play_retains_one_owner_after_handoff_and_request_drop() {
    let fixture = Fixture::sole();
    let sessions = PlaySessions::default();
    let request = sessions.clone();
    let reservation = request.reserve_play(&fixture.view).unwrap();
    let fixture_lifetime = Arc::new(());
    let observed = Arc::downgrade(&fixture_lifetime);
    let stale = PlayReservation {
        root: reservation.root,
        token: Ulid::new().to_string(),
    };
    assert!(!sessions.retains(&stale).unwrap());
    assert!(request
        .handoff_fixture(&stale, |_| panic!("stale handoff"))
        .is_err());
    request
        .handoff_fixture(&reservation, |_| Ok(fixture_lifetime))
        .unwrap();
    drop(request);
    assert!(sessions.retains(&reservation).unwrap());
    assert!(observed.upgrade().is_some());
    let independent = PlaySessions::default();
    assert!(sessions.reserve_play(&fixture.view).is_err());
    assert!(independent.reserve_play(&fixture.view).is_err());
    assert!(fs::rename(
        fixture.root().join("content/app.exe"),
        fixture.root().join("moved.exe")
    )
    .is_err());
    assert!(File::open(fixture.claim()).is_err());
    // Even after owner loss, the fixed denial witness remains. No fresh host
    // may infer that a session ended from the availability of a handle.
    drop(sessions);
    assert!(observed.upgrade().is_none());
    assert!(!independent.retains(&reservation).unwrap());
    let claim = fs::read(fixture.claim()).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&claim).unwrap();
    assert_eq!(record["token"], reservation.token);
    assert_eq!(record["candidate"]["path"], "app.exe");
    assert_eq!(
        record["receipt"],
        serde_json::to_value(&fixture.view.receipt).unwrap()
    );
    assert!(independent.reserve_play(&fixture.view).is_err());
    assert_eq!(fs::read(fixture.claim()).unwrap(), claim);
}

#[test]
fn managed_play_launch_failure_preserves_uncertain_reservation() {
    let fixture = Fixture::sole();
    let sessions = PlaySessions::default();
    let reservation = sessions.reserve_play(&fixture.view).unwrap();
    let error = sessions
        .handoff_fixture(&reservation, |_| {
            Err(CommandError::other("generated handoff failure"))
        })
        .unwrap_err();
    assert_eq!(error.message, "generated handoff failure");
    assert!(sessions.retains(&reservation).unwrap());
    assert!(sessions
        .handoff_fixture(&reservation, |_| panic!("failed handoff replayed"))
        .is_err());
    assert!(sessions.reserve_play(&fixture.view).is_err());
    drop(sessions);
    let before = inventory(fixture.root());
    let claim = fs::read(fixture.claim()).unwrap();
    assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
    assert_eq!(fs::read(fixture.claim()).unwrap(), claim);
    assert_eq!(inventory(fixture.root()), before);
}

#[test]
fn managed_play_does_no_archive_or_backup_work() {
    let fixture = Fixture::sole();
    let source = fixture.source.with_extension("away");
    fs::rename(&fixture.source, &source).unwrap();
    let retained = fixture.root().join("retained-away.zip");
    fs::rename(fixture.root().join("archive.zip"), &retained).unwrap();
    fs::rename(
        fixture.root().join("archives"),
        fixture.root().join("outputs-away"),
    )
    .unwrap();
    let data = fixture.root().join("content/data.txt");
    fs::write(&data, b"unrelated edited live bytes").unwrap();
    let before = inventory(fixture.root());
    let source_bytes = fs::read(&source).unwrap();
    // A sharing-denied unrelated file also must not be opened or hashed.
    let unavailable = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&data)
        .unwrap();
    let sessions = PlaySessions::default();
    let reservation = sessions.reserve_play(&fixture.view).unwrap();
    sessions
        .handoff_fixture(&reservation, |_| Ok(Arc::new(())))
        .unwrap();
    drop(unavailable);
    assert_eq!(inventory(fixture.root()), before);
    assert_eq!(fs::read(&source).unwrap(), source_bytes);
}

#[test]
fn managed_play_owner_loss_never_reinterprets_partial_claim() {
    let fixture = Fixture::sole();
    let root = super::super::windows_files::AnchoredDir::open(fixture.root()).unwrap();
    let file = private::create_exclusive(&root, CLAIM).unwrap();
    assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
    drop(file);
    let before = inventory(fixture.root());
    assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
    assert_eq!(fs::read(fixture.claim()).unwrap(), b"");
    assert_eq!(inventory(fixture.root()), before);
}
