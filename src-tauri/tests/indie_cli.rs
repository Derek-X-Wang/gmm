//! Fresh-process tests for the isolated example. Ordinary cargo test builds
//! examples before running integration tests; targeted runs must build the
//! example explicitly (see its README).
#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{symlink, MetadataExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
    save: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let this = Self {
            _temp: temp,
            data: root.join("indie"),
            save: root.join("external-save"),
            root,
        };
        this.ok(&["init"]);
        this
    }

    fn cmd(&self, args: &[&str]) -> Command {
        // As with the workspace's standalone helper fixtures, use the
        // stable Cargo artifact path. The test executable itself may be in
        // Cargo's internal build directory.
        let executable =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/examples/indie_cli");
        assert!(
            executable.is_file(),
            "build the indie_cli example first: {executable:?}"
        );
        let mut command = Command::new(executable);
        command
            .arg("--data-dir")
            .arg(&self.data)
            .args(args)
            .env_remove("GMM_INDIE_TEST_INTERRUPT_AFTER_EXCHANGE");
        command
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.cmd(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn refuse(&self, args: &[&str]) -> Output {
        let output = self.cmd(args).output().unwrap();
        assert!(!output.status.success(), "{args:?}: {output:?}");
        output
    }

    fn setup_save(&self) {
        self.ok(&["generate-save", path(&self.save)]);
        self.ok(&["set-save-dir", path(&self.save)]);
    }

    fn backup(&self) -> String {
        self.ok(&["backup", "slot.dat"])
    }
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

// Device and inode show that a file was neither replaced nor swapped.
fn snapshot(file: &Path) -> (u64, u64, Vec<u8>) {
    let meta = fs::symlink_metadata(file).unwrap();
    (meta.dev(), meta.ino(), fs::read(file).unwrap())
}

fn names(dir: &Path) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

#[test]
fn fresh_process_fixture_launch_and_lock_survive_launcher_death() {
    let f = Fixture::new();
    let zip = f.root.join("generated.zip");
    f.ok(&["generate-zip", path(&zip)]);
    // The debug executable is deliberately never copied into the archive.
    assert!(fs::metadata(&zip).unwrap().len() < 1024 * 1024);
    let archive = zip::ZipArchive::new(File::open(&zip).unwrap()).unwrap();
    assert_eq!(archive.len(), 2);
    assert!(archive
        .file_names()
        .all(|name| name == "fixture.json" || name == "fixture.txt"));
    drop(archive);
    assert_eq!(f.ok(&["add", path(&zip)]), "added verified synthetic ZIP");
    f.refuse(&["launch", "fixture.json"]);
    f.refuse(&["select", "arbitrary.exe"]);
    f.ok(&["select", "fixture.json"]);

    // The exact same bytes at another inode must not pass selection.
    let fixture = f.data.join("game/content/fixture.json");
    let retained = f.root.join("retained-fixture");
    fs::rename(&fixture, &retained).unwrap();
    fs::copy(&retained, &fixture).unwrap();
    f.refuse(&["launch", "fixture.json"]);
    fs::remove_file(&fixture).unwrap();
    symlink(&retained, &fixture).unwrap();
    f.refuse(&["launch", "fixture.json"]);
    fs::remove_file(&fixture).unwrap();
    fs::rename(&retained, &fixture).unwrap();

    f.setup_save();
    let mut child = f
        .cmd(&["launch", "fixture.json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "synthetic fixture running");
    f.refuse(&["backup", "slot.dat"]);
    child.kill().unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));

    // The instance lock released with its parent, but the child inherited
    // the other fence. It remains active until its own process exits.
    let blocked = f.refuse(&["backup", "slot.dat"]);
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("fixture or command is active"));
    let mut remainder = String::new();
    stdout.read_to_string(&mut remainder).unwrap();
    assert!(remainder.contains("synthetic fixture finished"));
    assert!(f.backup().starts_with("backup-"));
    assert!(f
        .ok(&["launch", "fixture.json"])
        .contains("fixture finished"));
}

#[test]
fn generations_restore_exact_bytes_and_recover_after_process_kill() {
    let f = Fixture::new();
    f.setup_save();
    let slot = f.save.join("slot.dat");
    let sentinel = f.save.join("unowned.txt");
    let unknown = f.data.join("unknown");
    fs::write(&sentinel, b"external sentinel").unwrap();
    fs::write(&unknown, b"unknown state").unwrap();
    let original = b"\0synthetic\xFF save bytes";
    fs::write(&slot, original).unwrap();
    let one = f.backup();
    let edited = b"edited synthetic slot\0";
    fs::write(&slot, edited).unwrap();
    let two = f.backup();

    f.refuse(&["restore", &one]);
    assert_eq!(fs::read(&slot).unwrap(), edited);
    let interrupted = f
        .cmd(&["restore", &one, "--confirm"])
        .env("GMM_INDIE_TEST_INTERRUPT_AFTER_EXCHANGE", "1")
        .output()
        .unwrap();
    assert_eq!(interrupted.status.signal(), Some(libc::SIGKILL));
    let transaction = f.data.join(format!("restore-{one}"));
    assert!(!transaction.join("complete.json").exists());
    assert_eq!(fs::read(transaction.join("slot.dat")).unwrap(), edited);
    assert_eq!(fs::read(&slot).unwrap(), original);
    f.refuse(&["backup", "slot.dat"]);
    f.refuse(&["restore", &two, "--confirm"]);

    f.ok(&["restore", &one, "--confirm"]);
    assert!(transaction.join("complete.json").is_file());
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(transaction.join("receipt.json")).unwrap()).unwrap();
    let swapped = f.save.join(receipt["external_stage"].as_str().unwrap());
    assert_eq!(fs::read(&swapped).unwrap(), edited);
    assert_eq!(
        fs::read(f.data.join(&one).join("slot.dat")).unwrap(),
        original
    );
    assert_eq!(
        fs::read(f.data.join(&two).join("slot.dat")).unwrap(),
        edited
    );
    assert_eq!(fs::read(&slot).unwrap(), original);

    // Tampered generations, pre-existing stage names and unrelated data are
    // never quietly consumed or cleaned up.
    fs::write(f.data.join(&two).join("slot.dat"), b"tampered").unwrap();
    f.refuse(&["restore", &two, "--confirm"]);
    assert_eq!(fs::read(&slot).unwrap(), original);
    assert_eq!(fs::read(&sentinel).unwrap(), b"external sentinel");
    assert_eq!(fs::read(&unknown).unwrap(), b"unknown state");
    assert_eq!(fs::read(transaction.join("slot.dat")).unwrap(), edited);
    assert_eq!(fs::read(&swapped).unwrap(), edited);
    let three = f.backup();
    assert_ne!(one, three);
    assert_ne!(two, three);
    fs::write(&slot, b"second edit").unwrap();
    f.ok(&["restore", &three, "--confirm"]);
    assert_eq!(fs::read(&slot).unwrap(), original);
    assert_ne!(f.backup(), three);
}

#[test]
fn save_edited_after_interrupted_restore_is_refused_and_every_version_survives() {
    let f = Fixture::new();
    f.setup_save();
    let slot = f.save.join("slot.dat");
    let known_good: &[u8] = b"known-good backup bytes\0";
    let predecessor: &[u8] = b"predecessor bytes before restore\xFF";
    let edited: &[u8] = b"player edit made after the interruption";
    fs::write(&slot, known_good).unwrap();
    let generation = f.backup();
    fs::write(&slot, predecessor).unwrap();

    // The child is owned through this handle and ends itself at the seam.
    // Nothing is signalled or cleaned up by PID.
    let child = f
        .cmd(&["restore", &generation, "--confirm"])
        .env("GMM_INDIE_TEST_INTERRUPT_AFTER_EXCHANGE", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let interrupted = child.wait_with_output().unwrap();
    assert_eq!(
        interrupted.status.signal(),
        Some(libc::SIGKILL),
        "{interrupted:?}"
    );

    // Prove the interruption point: the exchange happened, completion did not.
    let backup = f.data.join(&generation);
    let transaction = f.data.join(format!("restore-{generation}"));
    let complete = transaction.join("complete.json");
    assert!(!complete.exists());
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(transaction.join("receipt.json")).unwrap()).unwrap();
    let swapped = f.save.join(receipt["external_stage"].as_str().unwrap());
    let inode = |file: &Path| snapshot(file).1;
    assert_eq!(fs::read(&slot).unwrap(), known_good);
    assert_eq!(fs::read(&swapped).unwrap(), predecessor);
    assert_eq!(receipt["new"]["identity"]["inode"], inode(&slot));
    assert_eq!(receipt["old"]["identity"]["inode"], inode(&swapped));

    // Edit in place, so only the content differs from the witnessed file.
    let restored_inode = inode(&slot);
    fs::write(&slot, edited).unwrap();
    assert_eq!(inode(&slot), restored_inode);

    let protected = [
        slot.clone(),
        swapped.clone(),
        backup.join("slot.dat"),
        backup.join("receipt.json"),
        transaction.join("slot.dat"),
        transaction.join("receipt.json"),
    ];
    let before: Vec<_> = protected.iter().map(|file| snapshot(file)).collect();
    assert_eq!(before[0].2, edited);
    assert_eq!(before[1].2, predecessor);
    assert_eq!(before[2].2, known_good);
    assert_eq!(before[4].2, predecessor);
    let directories = [&f.data, &f.save, &backup, &transaction];
    let listed: Vec<_> = directories.iter().map(|dir| names(dir)).collect();

    let refused = f.refuse(&["restore", &generation, "--confirm"]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr).trim(),
        "indie experiment: ambiguous restore state; both copies retained"
    );
    let after: Vec<_> = protected.iter().map(|file| snapshot(file)).collect();
    assert_eq!(after, before);
    let listed_after: Vec<_> = directories.iter().map(|dir| names(dir)).collect();
    assert_eq!(listed_after, listed);
    assert!(!complete.exists());

    // Whether the edited save can be backed up now is a limitation to report,
    // not a contract: record the outcome without asserting it. Writing to
    // stderr directly keeps the line in the log of a passing test.
    let attempt = f.cmd(&["backup", "slot.dat"]).output().unwrap();
    writeln!(
        std::io::stderr(),
        "observed: backup of the edited save exited {:?}: {}",
        attempt.status.code(),
        String::from_utf8_lossy(&attempt.stderr).trim()
    )
    .unwrap();
    // Either way it must not disturb any existing version or the record.
    let after: Vec<_> = protected.iter().map(|file| snapshot(file)).collect();
    assert_eq!(after, before);
    assert!(!complete.exists());
}

#[test]
fn edited_save_is_preserved_as_a_separate_copy_and_restore_stays_refused() {
    let f = Fixture::new();
    f.setup_save();
    let slot = f.save.join("slot.dat");
    let known_good: &[u8] = b"known-good backup bytes\0";
    let predecessor: &[u8] = b"predecessor bytes before restore\xFF";
    let edited: &[u8] = b"\0player edit made after the interruption\xFF";
    fs::write(&slot, known_good).unwrap();
    let generation = f.backup();
    fs::write(&slot, predecessor).unwrap();
    let interrupted = f
        .cmd(&["restore", &generation, "--confirm"])
        .env("GMM_INDIE_TEST_INTERRUPT_AFTER_EXCHANGE", "1")
        .output()
        .unwrap();
    assert_eq!(interrupted.status.signal(), Some(libc::SIGKILL));

    let backup = f.data.join(&generation);
    let transaction = f.data.join(format!("restore-{generation}"));
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(transaction.join("receipt.json")).unwrap()).unwrap();
    let swapped = f.save.join(receipt["external_stage"].as_str().unwrap());
    let originals = [
        swapped,
        backup.join("slot.dat"),
        backup.join("receipt.json"),
        transaction.join("slot.dat"),
        transaction.join("receipt.json"),
        f.data.join("indie-state-v1.json"),
        f.data.join("save-selection.json"),
        f.save.join("indie-generated-save-v1.json"),
    ];
    let read_all = || -> Vec<_> { originals.iter().map(|file| snapshot(file)).collect() };
    let list_owned = || [&f.save, &backup, &transaction].map(|dir| names(dir));
    let before = read_all();
    let listed = list_owned();
    let state_before = names(&f.data);

    let preserve = ["preserve-edited-save", generation.as_str()];
    let refuse_preserve = |message: &str| {
        let state = names(&f.data);
        let refused = f.refuse(&preserve);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert_eq!(
            String::from_utf8_lossy(&refused.stderr).trim(),
            format!("indie experiment: {message}")
        );
        assert_eq!(names(&f.data), state);
    };
    refuse_preserve("live save was not edited; retry the restore instead");

    // Each request must report and add exactly one new, exact copy.
    let copy_live = |bytes: &[u8]| -> PathBuf {
        fs::write(&slot, bytes).unwrap();
        let live = snapshot(&slot);
        let mut state = names(&f.data);
        let output = f.ok(&preserve);
        let (copy, rest) = output
            .strip_prefix("saved verified copy ")
            .unwrap()
            .split_once("/slot.dat sha256 ")
            .unwrap();
        assert!(copy.starts_with("edited-"));
        let digest = rest.strip_suffix("; restore still unfinished").unwrap();
        state.push(copy.into());
        state.sort();
        assert_eq!(names(&f.data), state);
        let copy = f.data.join(copy);
        assert_eq!(names(&copy), ["receipt.json", "slot.dat"]);
        assert_eq!(fs::read(copy.join("slot.dat")).unwrap(), bytes);
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(copy.join("receipt.json")).unwrap()).unwrap();
        assert_eq!(record["restore"], receipt);
        assert_eq!(record["live"]["identity"]["inode"], live.1);
        assert_eq!(record["live"]["sha256"], digest);
        assert_eq!(record["bytes"]["sha256"], digest);
        assert_eq!(snapshot(&slot), live);
        copy
    };
    let first = copy_live(edited);
    let first_files = [first.join("slot.dat"), first.join("receipt.json")];
    let first_before = first_files.each_ref().map(|file| snapshot(file));
    let second = copy_live(b"a later edit");
    assert_ne!(first, second);
    assert_eq!(
        first_files.each_ref().map(|file| snapshot(file)),
        first_before
    );

    // The copies do not resolve or unblock the interrupted restore.
    let live = snapshot(&slot);
    let refused = f.refuse(&["restore", &generation, "--confirm"]);
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr).trim(),
        "indie experiment: ambiguous restore state; both copies retained"
    );
    assert_eq!(snapshot(&slot), live);
    assert_eq!(read_all(), before);
    assert_eq!(list_owned(), listed);
    assert_eq!(names(&f.data).len(), state_before.len() + 2);

    // The same bytes in another file are not the witnessed live save.
    let held = f.root.join("held-slot");
    fs::rename(&slot, &held).unwrap();
    fs::copy(&held, &slot).unwrap();
    let replacement = snapshot(&slot);
    refuse_preserve("live save file was replaced or not yet exchanged");
    assert_eq!(snapshot(&slot), replacement);
    assert_eq!(snapshot(&held), live);
    assert_eq!(read_all(), before);
    assert_eq!(list_owned(), listed);
    assert_eq!(
        first_files.each_ref().map(|file| snapshot(file)),
        first_before
    );
}

#[test]
fn unsafe_zip_and_external_ownership_refused() {
    let f = Fixture::new();
    let outside = f.root.join("outside");
    fs::write(&outside, b"keep").unwrap();
    for (i, link) in [false, true].into_iter().enumerate() {
        let path_zip = f.root.join(format!("unsafe-{i}.zip"));
        let mut zip = zip::ZipWriter::new(File::create(&path_zip).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        if link {
            zip.add_symlink("fixture.json", path(&outside), options)
                .unwrap();
        } else {
            zip.start_file("../outside", options).unwrap();
            zip.write_all(b"overwrite").unwrap();
        }
        zip.finish().unwrap();
        f.refuse(&["add", path(&path_zip)]);
        assert!(!f.data.join("game").exists());
        assert_eq!(fs::read(&outside).unwrap(), b"keep");
    }

    // Start from a real generated descriptor and change only one digest
    // nibble, keeping the fixture kind, JSON format and ZIP shape valid.
    let generated_zip = f.root.join("generated-descriptor.zip");
    f.ok(&["generate-zip", path(&generated_zip)]);
    let mut generated = zip::ZipArchive::new(File::open(&generated_zip).unwrap()).unwrap();
    let mut descriptor: serde_json::Value =
        serde_json::from_reader(generated.by_name("fixture.json").unwrap()).unwrap();
    let image_digest = descriptor["image_sha256"].as_str().unwrap();
    let first = if image_digest.starts_with('0') {
        '1'
    } else {
        '0'
    };
    let wrong_digest = format!("{first}{}", &image_digest[1..]);
    assert_ne!(wrong_digest, image_digest);
    descriptor["image_sha256"] = wrong_digest.into();

    let wrong_zip = f.root.join("wrong-fixture.zip");
    let mut zip = zip::ZipWriter::new(File::create(&wrong_zip).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("fixture.json", options).unwrap();
    zip.write_all(&serde_json::to_vec(&descriptor).unwrap())
        .unwrap();
    zip.start_file("fixture.txt", options).unwrap();
    zip.write_all(b"GMM synthetic indie fixture v1\n").unwrap();
    zip.finish().unwrap();
    let refused = f.refuse(&["add", path(&wrong_zip)]);
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr).trim(),
        "indie experiment: ZIP does not match this source-built fixture"
    );
    assert!(!f.data.join("game").exists());

    // A directory selected through an alias or generated for another
    // state is refused. The selected spelling and identity must survive.
    f.ok(&["generate-save", path(&f.save)]);
    let alias = f.root.join("alias");
    symlink(&f.save, &alias).unwrap();
    f.refuse(&["set-save-dir", path(&alias)]);
    let other = Fixture::new();
    other.refuse(&["set-save-dir", path(&f.save)]);
    f.ok(&["set-save-dir", path(&f.save)]);

    let slot = f.save.join("slot.dat");
    let held = f.root.join("held-slot");
    fs::rename(&slot, &held).unwrap();
    symlink(&outside, &slot).unwrap();
    f.refuse(&["backup", "slot.dat"]);
    fs::remove_file(&slot).unwrap();
    fs::hard_link(&outside, &slot).unwrap();
    f.refuse(&["backup", "slot.dat"]);
    fs::remove_file(&slot).unwrap();
    fs::copy(&held, &slot).unwrap();
    f.refuse(&["backup", "slot.dat"]);
    fs::remove_file(&slot).unwrap();
    fs::rename(&held, &slot).unwrap();
    fs::write(&slot, vec![0; 64 * 1024 + 1]).unwrap();
    f.refuse(&["backup", "slot.dat"]);
    fs::write(&slot, b"synthetic initial save\n").unwrap();

    let moved = f.root.join("moved-save");
    fs::rename(&f.save, &moved).unwrap();
    fs::create_dir(&f.save).unwrap();
    fs::set_permissions(&f.save, fs::metadata(&moved).unwrap().permissions()).unwrap();
    fs::copy(
        moved.join("indie-generated-save-v1.json"),
        f.save.join("indie-generated-save-v1.json"),
    )
    .unwrap();
    fs::write(f.save.join("slot.dat"), b"unknown replacement").unwrap();
    f.refuse(&["backup", "slot.dat"]);
    assert_eq!(
        fs::read(f.save.join("slot.dat")).unwrap(),
        b"unknown replacement"
    );
    assert_eq!(
        fs::read(moved.join("slot.dat")).unwrap(),
        b"synthetic initial save\n"
    );
    assert_eq!(fs::read(&outside).unwrap(), b"keep");
}
