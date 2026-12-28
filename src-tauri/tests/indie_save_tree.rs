//! Standalone Windows save-tree fixtures. No real game or external files.
#![cfg(windows)]

#[path = "../examples/indie_first_use/archive.rs"]
#[allow(dead_code)]
mod archive;
#[path = "../examples/indie_first_use/private.rs"]
#[allow(dead_code)]
mod private;
#[path = "../examples/indie_first_use/save_tree.rs"]
mod save_tree;
#[path = "support/windows_files.rs"]
mod windows_files;

use std::fs::{self, OpenOptions};
use std::path::Path;

use save_tree::{Location, Result};
use windows_files::{AnchoredDir, FileIdentity, RenameError};

struct HeldLocation {
    dir: AnchoredDir,
    above: Vec<AnchoredDir>,
}

impl HeldLocation {
    fn open(path: &Path) -> Self {
        let dir = AnchoredDir::open(path).expect("anchor generated directory");
        let above = dir
            .path
            .ancestors()
            .skip(1)
            .map(|parent| AnchoredDir::open(parent).expect("anchor fixture ancestor"))
            .collect();
        Self { dir, above }
    }

    fn location(&self) -> Location<'_> {
        Location {
            dir: &self.dir,
            above: &self.above,
        }
    }
}

fn publish(root: &AnchoredDir, from: &str, identity: FileIdentity, to: &str) -> Result<()> {
    match root.rename_no_overwrite(from, identity, true, to) {
        Ok(()) => Ok(()),
        Err(RenameError::Collision { .. }) => Err("fixture publication collision".into()),
        Err(RenameError::Other { io, .. }) => Err(io.into()),
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn make_save(dir: &Path) {
    fs::create_dir(dir).unwrap();
    fs::create_dir(dir.join("empty")).unwrap();
    fs::create_dir(dir.join("nested")).unwrap();
    fs::write(dir.join("slot.dat"), b"generated original\0").unwrap();
    fs::write(dir.join("nested").join("receipt.json"), b"generated nested").unwrap();
    fs::write(dir.join("nested").join("zero.dat"), b"").unwrap();
}

fn assert_save(dir: &Path) {
    assert_eq!(names(dir), ["empty", "nested", "slot.dat"]);
    assert!(names(&dir.join("empty")).is_empty());
    assert_eq!(names(&dir.join("nested")), ["receipt.json", "zero.dat"]);
    assert_eq!(
        fs::read(dir.join("slot.dat")).unwrap(),
        b"generated original\0"
    );
    assert_eq!(
        fs::read(dir.join("nested").join("receipt.json")).unwrap(),
        b"generated nested"
    );
    assert_eq!(fs::read(dir.join("nested").join("zero.dat")).unwrap(), b"");
}

fn private_state(parent: &AnchoredDir) -> HeldLocation {
    let state = private::create(parent, "state").expect("create generated state");
    HeldLocation::open(&state.path)
}

#[test]
fn generated_external_and_internal_trees_are_copied_independently_of_handoff() {
    let temp = tempfile::tempdir().unwrap();
    let parent = AnchoredDir::open(temp.path()).unwrap();
    let state = private_state(&parent);
    let legacy = private::create(&state.dir, "save-legacy-generated").unwrap();
    private::write_file(&legacy, "receipt.json", b"previous format bytes").unwrap();
    drop(legacy);
    let external_path = parent.path.join("external");
    make_save(&external_path);
    let external = HeldLocation::open(&external_path);
    // No game receipt or handoff authority is required for an external save.
    let id = save_tree::new_id("external").unwrap();
    let record = save_tree::backup(
        state.location(),
        None,
        external.location(),
        &id,
        |from, identity, to| {
            assert!(OpenOptions::new()
                .write(true)
                .open(external_path.join("slot.dat"))
                .is_err());
            publish(&state.dir, from, identity, to)
        },
    )
    .unwrap();
    assert_eq!(save_tree::verify(&state.dir, &id).unwrap(), record);
    assert_save(&state.dir.path.join(&id).join("content"));
    assert_save(&external_path);

    // The backup can be copied without consulting the historical source.
    drop(external);
    fs::rename(&external_path, parent.path.join("parked")).unwrap();
    let copy_id = format!("tree-copy-{id}");
    let copy = save_tree::copy_backup(&state.dir, &id, |from, identity, to| {
        publish(&state.dir, from, identity, to)
    })
    .unwrap();
    assert_eq!(save_tree::verify(&state.dir, &copy_id).unwrap(), copy);
    assert_save(&state.dir.path.join(&copy_id).join("content"));
    assert_save(&state.dir.path.join(&id).join("content"));
    assert_save(&parent.path.join("parked"));
    let before = names(&state.dir.path);
    assert!(save_tree::copy_backup(&state.dir, &id, |_, _, _| panic!("existing copy")).is_err());
    assert_eq!(names(&state.dir.path), before);

    // This generated content identity stands for the import-receipt binding.
    let game = state.dir.create_child_dir("game").unwrap();
    let content = game.create_child_dir("content").unwrap();
    let saves_path = content.path.join("saves");
    make_save(&saves_path);
    let saves = HeldLocation::open(&saves_path);
    let internal_id = save_tree::new_id("internal").unwrap();
    save_tree::backup(
        state.location(),
        Some(&content),
        saves.location(),
        &internal_id,
        |from, identity, to| publish(&state.dir, from, identity, to),
    )
    .unwrap();
    assert_save(&state.dir.path.join(&internal_id).join("content"));
    assert_save(&saves_path);
    assert_eq!(
        fs::read(
            state
                .dir
                .path
                .join("save-legacy-generated")
                .join("receipt.json")
        )
        .unwrap(),
        b"previous format bytes"
    );
    assert!(save_tree::verify(&state.dir, "save-legacy-generated").is_err());
}

#[test]
fn generated_selection_and_unsupported_tree_refusals_leave_state_unchanged() {
    let temp = tempfile::tempdir().unwrap();
    let parent = AnchoredDir::open(temp.path()).unwrap();
    let state = private_state(&parent);
    let game = state.dir.create_child_dir("game").unwrap();
    let content = game.create_child_dir("content").unwrap();
    let wrapper = state.dir.create_child_dir("stage-generated").unwrap();
    let external_path = parent.path.join("external");
    make_save(&external_path);
    let external = HeldLocation::open(&external_path);
    let id = save_tree::new_id("refusal").unwrap();
    let before = names(&state.dir.path);
    let refuse = |selected: Location<'_>| {
        assert!(save_tree::backup(
            state.location(),
            Some(&content),
            selected,
            &id,
            |_, _, _| panic!("invalid selection reached publication")
        )
        .is_err());
        assert_eq!(names(&state.dir.path), before);
    };
    for path in [
        &parent.path,
        &state.dir.path,
        &game.path,
        &content.path,
        &wrapper.path,
    ] {
        refuse(HeldLocation::open(path).location());
    }
    let writer = OpenOptions::new()
        .write(true)
        .open(external_path.join("slot.dat"))
        .unwrap();
    refuse(external.location());
    drop(writer);
    assert_save(&external_path);
    let extra = external_path.join("linked.dat");
    fs::hard_link(external_path.join("slot.dat"), &extra).unwrap();
    refuse(external.location());
    fs::remove_file(&extra).unwrap();
    let stream = external_path.join("slot.dat:generated");
    fs::write(&stream, b"generated extra stream").unwrap();
    refuse(external.location());
    assert_eq!(fs::read(&stream).unwrap(), b"generated extra stream");
    fs::remove_file(&stream).unwrap();
    let mut deep = external_path.clone();
    for _ in 0..=archive::MAX_DEPTH {
        deep.push("d");
    }
    fs::create_dir_all(&deep).unwrap();
    refuse(external.location());
    fs::remove_dir_all(external_path.join("d")).unwrap();
    assert_save(&external_path);
    save_tree::backup(
        state.location(),
        Some(&content),
        external.location(),
        &id,
        |from, identity, to| publish(&state.dir, from, identity, to),
    )
    .unwrap();
    assert_save(&external_path);
}

#[test]
fn generated_late_collision_preserves_existing_bytes_and_allows_retry() {
    let temp = tempfile::tempdir().unwrap();
    let parent = AnchoredDir::open(temp.path()).unwrap();
    let state = private_state(&parent);
    let external_path = parent.path.join("external");
    make_save(&external_path);
    let external = HeldLocation::open(&external_path);
    let id = save_tree::new_id("collision").unwrap();
    let result = save_tree::backup(
        state.location(),
        None,
        external.location(),
        &id,
        |from, identity, to| {
            let occupied = private::create(&state.dir, to)?;
            private::write_file(&occupied, "old.dat", b"existing backup data")?;
            drop(occupied);
            publish(&state.dir, from, identity, to)
        },
    );
    assert!(result.is_err());
    let occupied = state.dir.path.join(&id);
    assert_eq!(
        fs::read(occupied.join("old.dat")).unwrap(),
        b"existing backup data"
    );
    let stages: Vec<_> = names(&state.dir.path)
        .into_iter()
        .filter(|name| name.starts_with("stage-"))
        .collect();
    assert_eq!(stages.len(), 1);
    assert_save(&state.dir.path.join(&stages[0]).join("content"));
    assert_save(&external_path);
    let before = names(&state.dir.path);
    assert!(save_tree::backup(
        state.location(),
        None,
        external.location(),
        &id,
        |_, _, _| panic!("existing destination")
    )
    .is_err());
    assert_eq!(names(&state.dir.path), before);
    fs::rename(&occupied, state.dir.path.join("parked-generated")).unwrap();
    save_tree::backup(
        state.location(),
        None,
        external.location(),
        &id,
        |from, identity, to| publish(&state.dir, from, identity, to),
    )
    .unwrap();
    assert_save(&occupied.join("content"));
    assert_save(&external_path);
    assert_save(&state.dir.path.join(&stages[0]).join("content"));
    assert_eq!(
        fs::read(state.dir.path.join("parked-generated").join("old.dat")).unwrap(),
        b"existing backup data"
    );
}
