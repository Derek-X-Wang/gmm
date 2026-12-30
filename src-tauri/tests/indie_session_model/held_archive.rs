//! Real generated Play and drain, feeding the existing checked archive writer.
//! Only the closed, source-built root/helper fixture can supply this fence.

use super::*;
use crate::flow::{self, install_play};
use crate::reinstall_archive::{self, Payload};
use crate::windows_files::{read_open_regular, Fingerprint};

use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Cursor;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const SAVE: &[u8] = b"generated save\0";
const LEVEL: &[u8] = b"generated level\n";
const CHOICE: &[&str] = &["--save", "content/saves"];

#[path = "cross_process.rs"]
mod cross_process;

#[path = "writer_fence.rs"]
mod writer_fence;

#[path = "next_step.rs"]
mod next_step;
use next_step::Case;

fn fingerprint(file: &Fingerprint) -> model::Fingerprint {
    let mut digest = [0; 32];
    hex::decode_to_slice(&file.sha256, &mut digest).unwrap();
    model::Fingerprint(id(file.identity), digest)
}

fn generated_zip(image: &[u8], inside_save: bool) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file(IMAGE, options).unwrap();
    zip.write_all(image).unwrap();
    if inside_save {
        zip.start_file("saves/slot.dat", options).unwrap();
        zip.write_all(SAVE).unwrap();
    }
    zip.start_file("level.txt", options).unwrap();
    zip.write_all(LEVEL).unwrap();
    if inside_save {
        zip.add_directory("saves/empty/", options).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn names(path: &Path) -> Vec<String> {
    let mut result: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    result.sort();
    result
}

fn read_file(path: &Path) -> (Fingerprint, Vec<u8>) {
    read_open_regular(&File::open(path).unwrap()).unwrap()
}

fn assert_payload(mode: &str, bytes: &[u8], image: &[u8]) {
    let verified = reinstall_archive::read(bytes).unwrap();
    let expected = if mode == "game-and-save" {
        BTreeMap::from([
            ("game".to_owned(), Payload::Directory),
            (format!("game/{IMAGE}"), Payload::File(image.to_vec())),
            ("game/level.txt".to_owned(), Payload::File(LEVEL.to_vec())),
            ("game/saves".to_owned(), Payload::Directory),
            ("game/saves/empty".to_owned(), Payload::Directory),
            (
                "game/saves/slot.dat".to_owned(),
                Payload::File(SAVE.to_vec()),
            ),
        ])
    } else {
        BTreeMap::from([
            ("save".to_owned(), Payload::Directory),
            ("save/empty".to_owned(), Payload::Directory),
            ("save/slot.dat".to_owned(), Payload::File(SAVE.to_vec())),
        ])
    };
    assert_eq!(verified.payload(), &expected);
}

fn held_case(mode: &str, lose_before_commit: bool, next: Option<Case>) {
    use install_play::prepare_archive::{observed_command, Checkpoint};

    let _one = NATIVE_CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let temp = tempfile::tempdir().unwrap();
    let canonical = fs::canonicalize(temp.path()).unwrap();
    let root = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    let source = root.join("generated.zip");
    // Both the root and descendant enter the already-proven exact libtest
    // entry, never any program supplied by an archive or outside this test.
    let image = fs::read(std::env::current_exe().unwrap()).unwrap();
    let inside_save = !matches!(next, Some(Case::External | Case::WriterFence | Case::None));
    let original = generated_zip(&image, inside_save);
    fs::write(&source, &original).unwrap();
    let hash = crate::windows_files::sha256_hex(&original);
    let child = install_play::install(&source, &hash, &root).unwrap();
    let output = child.join("archives");
    let next_output = next.map(|_| {
        let parent = AnchoredDir::open(&root).unwrap();
        private::create(&parent, "chosen-backups").unwrap();
        root.join("chosen-backups")
    });
    let save_path = if matches!(next, Some(Case::External | Case::WriterFence)) {
        let owned = AnchoredDir::open(&child).unwrap();
        let external = private::create(&owned, "external").unwrap();
        private::write_file(&external, "slot.dat", SAVE).unwrap();
        private::create(&external, "empty").unwrap();
        Some(child.join("external"))
    } else if inside_save {
        Some(child.join("content/saves"))
    } else {
        None
    };
    assert!(install_play::play(&child)
        .unwrap_err()
        .to_string()
        .contains("no trusted execution"));
    assert!(
        install_play::prepare_archive::command(&child, mode, "ordinary.zip", CHOICE)
            .unwrap_err()
            .to_string()
            .contains("no trusted ZIP installation session fence")
    );
    assert!(names(&output).is_empty());

    let mut paths = vec![
        source,
        child.join("archive.zip"),
        child.join("zip-install-v1.json"),
        child.join("content").join(IMAGE),
        child.join("content/level.txt"),
    ];
    if let Some(path) = &save_path {
        paths.push(path.join("slot.dat"));
    }
    let pristine: Vec<_> = paths.iter().map(|path| read_file(path)).collect();
    // This generated source ZIP is outside the installed payload. The new
    // writer case also retains its ordinary read-only pin through the sink.
    let _source_pin = (next == Some(Case::WriterFence)).then(|| {
        use std::os::windows::fs::OpenOptionsExt as _;
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
            .open(&paths[0])
            .unwrap();
        assert_eq!(read_open_regular(&file).unwrap(), pristine[0]);
        file
    });
    let content_names = names(&child.join("content"));
    let save_names = save_path.as_deref().map(names);
    let anchored = AnchoredDir::open(&child).unwrap();
    // Acquire once before deliberate Play. Never reopen or infer ownership
    // from the fact that an installation lock might later be available.
    let lock = RefCell::new(Some(Lock::new(&anchored)));
    let root_names = names(&child);
    let play = install_play::GeneratedPlay::open(&child).unwrap();
    lock.borrow().as_ref().unwrap().verify(play.root()).unwrap();
    let save_before = save_path
        .as_deref()
        .map(|path| AnchoredDir::open(path).unwrap());
    let empty_before = save_before
        .as_ref()
        .map(|dir| dir.open_child_dir("empty").unwrap());
    let installation = model::Installation {
        root: id(play.root().identity),
        parent: id(play.parent_identity()),
        content: id(play.content().identity),
        receipt: fingerprint(play.receipt()),
        selection: model::Selection {
            program: IMAGE,
            ancestors: vec![id(play.content().identity)],
            image: fingerprint(play.image()),
        },
    };
    let mut registry = model::Model::default();
    registry.register_fresh(installation.clone()).unwrap();
    let authority = registry.authority(installation.root).unwrap();
    // The entire installation, the two inert processes and every writer in
    // this case are created by this test. No arbitrary-writer claim is made.
    let owner = authority
        .reserve_play(authority.revision(), 1, &installation, true)
        .unwrap();
    evidence(&format!(
        "held-archive deliberate Play {mode} lose_before_commit={lose_before_commit} owner={owner:?} lock={:?}",
        lock.borrow().as_ref().unwrap().identity
    ));
    let OwnedTree {
        job,
        root,
        helper,
        identity,
        mut root_control,
        mut helper_control,
        lines,
    } = start_tree(
        play.content(),
        play.image().identity,
        installation.selection.image,
        authority,
        owner,
        true,
    );
    let observations = Observations {
        job: &job,
        root: &root,
        helper: &helper,
        identity,
        install: play.root(),
    };
    // This callback borrows the one authority exclusively and rechecks the
    // original held lock and exact live handles on every writer query.
    // The synchronous command holds all of them across the final rename.
    let mut observe = |path: &Path| -> flow::Result<u64> {
        observations
            .account(authority, owner, lock.borrow().as_ref())
            .map_err(|error| format!("held archive observation refused: {error:?}"))?;
        if let Err(error) = play.recheck(path) {
            authority.lose(owner, Loss::OwnerLost).unwrap();
            return Err(error);
        }
        authority
            .idle_generation(owner)
            .map_err(|error| format!("held archive session refused: {error:?}").into())
    };

    let mut refused_busy = || {
        let error = if let (Some(case), Some(destination)) = (next, next_output.as_ref()) {
            next_step::refused_busy(case, &child, destination, &mut observe)
        } else {
            observed_command(&child, mode, "blocked.zip", CHOICE, &mut observe, |_, _| {
                panic!("unverified authority reached archive publication")
            })
            .unwrap_err()
        };
        assert!(error.to_string().contains("BusyOrUnverified"));
        assert!(names(&output).is_empty());
    };
    refused_busy();
    writeln!(root_control, "exit-root").unwrap();
    assert_eq!(
        wait_handle(root.handle.as_raw_handle(), TIMEOUT),
        WAIT_OBJECT_0
    );
    wait_active(&job, 1);
    refused_busy();
    evidence(&format!(
        "held-archive {mode} refused while helper still active; no output"
    ));

    writeln!(helper_control, "exit-helper").unwrap();
    assert_eq!(receive(&lines, "helper-finished"), "helper-finished");
    assert_eq!(
        wait_handle(helper.handle.as_raw_handle(), TIMEOUT),
        WAIT_OBJECT_0
    );
    wait_active(&job, 0);
    let generation = observe(&child).unwrap();
    assert_eq!(generation, 1);
    if let (Some(case), Some(destination)) = (next, next_output.as_ref()) {
        next_step::after_drain(case, &child, destination, &image, &mut observe, &lock);
        assert!(names(&output).is_empty());
        assert_eq!(names(&child), root_names);
        assert_eq!(
            AnchoredDir::open(&child).unwrap().identity,
            play.root().identity
        );
        assert_eq!(
            AnchoredDir::open(&child.join("content")).unwrap().identity,
            play.content().identity
        );
        for (path, before) in paths.iter().zip(&pristine) {
            assert_eq!(&read_file(path), before, "preserved {}", path.display());
        }
        assert_eq!(pristine[0].1, original);
        assert_eq!(pristine[1].1, original);
        assert_eq!(names(&child.join("content")), content_names);
        if let (Some(path), Some(dir), Some(empty)) = (&save_path, &save_before, &empty_before) {
            let fresh = AnchoredDir::open(path).unwrap();
            assert_eq!(fresh.identity, dir.identity);
            assert_eq!(
                fresh.open_child_dir("empty").unwrap().identity,
                empty.identity
            );
            assert!(names(&path.join("empty")).is_empty());
            let mut expected = save_names.unwrap();
            if matches!(case, Case::Refusals | Case::WriterFence) {
                expected.push("late.dat".into());
                expected.sort();
            }
            assert_eq!(names(path), expected);
        }
        return;
    }
    let archive_name = "prepared.zip";
    let mut completion_name = None;
    let result = observed_command(
        &child,
        mode,
        archive_name,
        CHOICE,
        &mut observe,
        |phase, name| {
            if phase == Checkpoint::BeforeFinalRecheck {
                assert!(!output.join(name).exists());
                completion_name = Some(name.to_owned());
                if lose_before_commit {
                    // Actual release, after exact pending and staged completion
                    // readback. Do not inform the model until the next fresh query.
                    drop(lock.borrow_mut().take().unwrap());
                }
            }
            Ok(())
        },
    );
    let completion_name = completion_name.expect("writer reached final recheck");
    if lose_before_commit {
        let error = result.unwrap_err();
        assert!(error
            .to_string()
            .contains("held archive observation refused"));
        assert!(!output.join(&completion_name).exists());
        evidence(&format!(
            "held-archive {mode} refused after owner release before final commit"
        ));
    } else {
        result.unwrap();
        assert!(lock.borrow().is_some());
        lock.borrow().as_ref().unwrap().verify(play.root()).unwrap();
        assert_eq!(observe(&child).unwrap(), generation);
    }

    // The final archive must be readable independently, even on failed
    // completion. Match the exact persisted record to held identities, bytes,
    // mode, save choice, and generation carried from the real drain.
    let dir = private::open_directory(play.root(), "archives").unwrap();
    let (archive, bytes) =
        read_open_regular(&private::open_file(&dir, archive_name).unwrap()).unwrap();
    assert_payload(mode, &bytes, &image);
    let operation = completion_name
        .strip_prefix("complete-")
        .unwrap()
        .strip_suffix(".json")
        .unwrap();
    assert!(ulid::Ulid::from_string(operation).is_ok());
    let pending_name = format!("prepare-{operation}.json");
    let (pending, pending_bytes) =
        read_open_regular(&private::open_file(&dir, &pending_name).unwrap()).unwrap();
    let save = play.content().open_child_dir("saves").unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&pending_bytes).unwrap(),
        json!({
            "version": 2,
            "completed": false,
            "operation": operation,
            "installation": play.receipt(),
            "root": play.root().identity,
            "content": play.content().identity,
            "original": pristine[1].0,
            "idle_generation": generation,
            "mode": mode.replace('-', "_"),
            "save": {"inside": {"path": "game/saves", "identity": save.identity}},
            "output": dir.identity,
            "archive_name": archive_name,
            "archive": archive,
        })
    );
    let expected_completion = json!({
        "version": 2, "completed": true, "operation": operation, "pending": pending,
    });
    let stage_name = format!("stage-complete-{operation}.json");
    let final_names = names(&output);
    assert_eq!(final_names.len(), 3);
    if lose_before_commit {
        assert!(!output.join(&completion_name).exists());
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(output.join(stage_name)).unwrap()).unwrap(),
            expected_completion
        );
    } else {
        let (_, completed) =
            read_open_regular(&private::open_file(&dir, &completion_name).unwrap()).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&completed).unwrap(),
            expected_completion
        );
        assert!(!output.join(stage_name).exists());
        evidence(&format!("held-archive {mode} completed owner={owner:?} generation={generation} operation={operation} sha256={}", archive.sha256));
        drop(lock.borrow_mut().take().unwrap());
    }
    let error = observed_command(
        &child,
        mode,
        "after-release.zip",
        CHOICE,
        &mut observe,
        |_, _| panic!("lost owner reached archive publication"),
    )
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("held archive observation refused"));
    assert_eq!(names(&output), final_names);
    for (path, before) in paths.iter().zip(&pristine) {
        assert_eq!(&read_file(path), before, "preserved {}", path.display());
    }
    assert_eq!(pristine[0].1, original);
    assert_eq!(pristine[1].1, original);
    assert_eq!(names(&child.join("content")), content_names);
    assert_eq!(names(&child.join("content/saves")), save_names.unwrap());
    assert_eq!(save.identity, save_before.unwrap().identity);
    assert_eq!(
        save.open_child_dir("empty").unwrap().identity,
        empty_before.unwrap().identity
    );
    assert!(names(&child.join("content/saves/empty")).is_empty());
    evidence(&format!(
        "held-archive {mode} originals preserved; released authority refused"
    ));
}

#[test]
fn held_game_and_save_completes_after_clean_drain() {
    held_case("game-and-save", false, None);
}

#[test]
fn held_save_only_completes_after_clean_drain() {
    held_case("save-only", false, None);
}

#[test]
fn held_owner_loss_before_final_commit_refuses_completion() {
    held_case("save-only", true, None);
}
