//! Fresh-process tests for the isolated example. Ordinary cargo test builds
//! examples before running integration tests; targeted runs must build the
//! example explicitly (see its README).
#![cfg(target_os = "linux")]

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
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

const ORIGINAL: &[u8] = b"original backup bytes\0";
const PREDECESSOR: &[u8] = b"predecessor bytes before restore\xFF";
const EDITED: &[u8] = b"\0player edit made after the interruption\xFF";
const LEFTOVER_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const NOT_CLOSED: &str = "no restore of this backup was closed by keep-live-save";

// Every file below a directory. The change time also exposes a write, link or
// rename that left the same bytes behind.
type Files = BTreeMap<PathBuf, (u64, u64, (i64, i64), Vec<u8>)>;

fn changed(file: &Path) -> (i64, i64) {
    let meta = fs::symlink_metadata(file).unwrap();
    (meta.ctime(), meta.ctime_nsec())
}

fn files(dir: &Path) -> Files {
    let mut found = Files::new();
    for name in names(dir) {
        let file = dir.join(name);
        if file.is_dir() {
            found.extend(files(&file));
        } else {
            let (device, inode, bytes) = snapshot(&file);
            found.insert(file.clone(), (device, inode, changed(&file), bytes));
        }
    }
    found
}

// Assert that no earlier file was changed, replaced or removed. Return the new
// ones in path order.
fn added(before: &Files, after: &Files) -> Vec<PathBuf> {
    for (file, entry) in before {
        assert_eq!(after.get(file), Some(entry), "{file:?}");
    }
    after
        .keys()
        .filter(|file| !before.contains_key(*file))
        .cloned()
        .collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn read_json(file: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}

struct Interrupted {
    f: Fixture,
    generation: String,
    transaction: PathBuf,
    receipt: serde_json::Value,
    slot: PathBuf,
    swapped: PathBuf,
}

impl Interrupted {
    // The restore process here is really killed, by the existing switch after
    // the exchange.
    fn new() -> Self {
        let f = Fixture::new();
        f.setup_save();
        let slot = f.save.join("slot.dat");
        fs::write(&slot, ORIGINAL).unwrap();
        let generation = f.backup();
        fs::write(&slot, PREDECESSOR).unwrap();
        let interrupted = f
            .cmd(&["restore", &generation, "--confirm"])
            .env("GMM_INDIE_TEST_INTERRUPT_AFTER_EXCHANGE", "1")
            .output()
            .unwrap();
        assert_eq!(interrupted.status.signal(), Some(libc::SIGKILL));
        let transaction = f.data.join(format!("restore-{generation}"));
        let receipt = read_json(&transaction.join("receipt.json"));
        let swapped = f.save.join(receipt["external_stage"].as_str().unwrap());
        assert_eq!(fs::read(&slot).unwrap(), ORIGINAL);
        assert_eq!(fs::read(&swapped).unwrap(), PREDECESSOR);
        assert!(!transaction.join("complete.json").exists());
        Self {
            f,
            generation,
            transaction,
            receipt,
            slot,
            swapped,
        }
    }

    // A refusal must not touch or add anything, including an empty stage.
    fn refuse_unchanged(&self, args: &[&str]) -> String {
        let before = files(&self.f.root);
        let listed = [&self.f.data, &self.f.save].map(|dir| names(dir));
        let refused = self.f.refuse(args);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert_eq!(added(&before, &files(&self.f.root)), [] as [PathBuf; 0]);
        assert_eq!(
            [&self.f.data, &self.f.save].map(|dir| names(dir)),
            listed,
            "{args:?}"
        );
        let error = String::from_utf8(refused.stderr).unwrap();
        error
            .trim()
            .strip_prefix("indie experiment: ")
            .unwrap()
            .to_owned()
    }

    fn refuse_with(&self, args: &[&str], message: &str) {
        assert_eq!(self.refuse_unchanged(args), message, "{args:?}");
    }

    // Change one file in place, expect a refusal, then put its bytes back.
    fn refuse_tampered(&self, file: &Path, bytes: &[u8], args: &[&str], message: &str) {
        let held = fs::read(file).unwrap();
        assert_ne!(held, bytes);
        fs::write(file, bytes).unwrap();
        self.refuse_with(args, message);
        fs::write(file, held).unwrap();
    }

    fn retry_closed_message(&self) -> String {
        format!(
            "restore of {0} was closed without completing and cannot be retried; \
             use copy-backup {0} for a new restorable backup",
            self.generation
        )
    }

    fn already_closed_message(&self) -> String {
        format!(
            "already closed {} without completing it; sha256 recorded when closed {}",
            self.generation,
            sha256(EDITED)
        )
    }
}

#[test]
fn closing_keeps_the_live_save_and_the_original_is_restorable_by_a_new_id() {
    let i = Interrupted::new();
    let (f, id) = (&i.f, i.generation.as_str());
    let keep = ["keep-live-save", id, "--confirm"];
    let retry = ["restore", id, "--confirm"];
    fs::write(&i.slot, EDITED).unwrap();
    f.ok(&["preserve-edited-save", id]);

    i.refuse_with(
        &["backup", "slot.dat"],
        &format!("retry unfinished restore {id} --confirm first"),
    );
    i.refuse_with(&["copy-backup", id], NOT_CLOSED);
    i.refuse_with(
        &["keep-live-save", id],
        "keep-live-save closes an interrupted restore without completing it; \
         that backup ID can then never be restored, only copied to a new one \
         with copy-backup; add --confirm to proceed",
    );

    // Closing adds one receipt and changes nothing in the save directory.
    let before = files(&f.root);
    let save_directory = changed(&f.save);
    assert_eq!(
        f.ok(&keep),
        format!(
            "closed {id} without completing it; live save kept, sha256 {}; \
             use copy-backup {id} for a new restorable backup",
            sha256(EDITED)
        )
    );
    let kept = i.transaction.join("kept-live.json");
    assert_eq!(added(&before, &files(&f.root)), [kept.as_path()]);
    assert_eq!(changed(&f.save), save_directory);
    assert_eq!(fs::read(&i.slot).unwrap(), EDITED);
    let record = read_json(&kept);
    assert_eq!(
        record["outcome"],
        "closed without completing the restore; live save kept"
    );
    assert_eq!(record["restore"], i.receipt);
    assert_eq!(record["live"]["identity"], i.receipt["new"]["identity"]);
    assert_eq!(record["live"]["sha256"], sha256(EDITED));

    // The attempt is terminal without ever counting as a completed restore.
    i.refuse_with(&retry, &i.retry_closed_message());
    i.refuse_with(
        &["preserve-edited-save", id],
        "no unfinished restore of this backup",
    );
    let current = f.backup();
    assert_eq!(
        fs::read(f.data.join(current).join("slot.dat")).unwrap(),
        EDITED
    );

    // Copying the original adds one independent generation and nothing else.
    let before = files(&f.root);
    let copy = f.ok(&["copy-backup", id]);
    assert_ne!(copy, id);
    let copied = f.data.join(&copy);
    assert_eq!(
        added(&before, &files(&f.root)),
        [copied.join("receipt.json"), copied.join("slot.dat")]
    );
    assert_eq!(changed(&f.save), save_directory);
    assert_eq!(fs::read(copied.join("slot.dat")).unwrap(), ORIGINAL);
    let record = read_json(&copied.join("receipt.json"));
    assert_eq!(record["generation"], copy);
    assert_eq!(record["bytes"]["sha256"], sha256(ORIGINAL));

    // An ordinary restore of the new ID retains the save it replaces, here
    // one edited again after closing.
    let later: &[u8] = b"a later edit";
    fs::write(&i.slot, later).unwrap();
    let live = snapshot(&i.slot);
    let mut before = files(&f.root);
    before.remove(&i.slot);
    f.ok(&["restore", &copy, "--confirm"]);
    assert_eq!(fs::read(&i.slot).unwrap(), ORIGINAL);
    assert_ne!(snapshot(&i.slot).1, live.1);
    let transaction = f.data.join(format!("restore-{copy}"));
    let receipt = read_json(&transaction.join("receipt.json"));
    let swapped = f.save.join(receipt["external_stage"].as_str().unwrap());
    let mut expected = [
        transaction.join("complete.json"),
        transaction.join("receipt.json"),
        transaction.join("slot.dat"),
        i.slot.clone(),
        swapped.clone(),
    ];
    expected.sort();
    assert_eq!(added(&before, &files(&f.root)), expected);
    assert_eq!(snapshot(&swapped), live);
    assert_eq!(fs::read(transaction.join("slot.dat")).unwrap(), later);

    // Later restores do not reopen the closed attempt or break the chain.
    i.refuse_with(&retry, &i.retry_closed_message());
    let before = files(&f.root);
    assert_eq!(f.ok(&keep), i.already_closed_message());
    assert_eq!(added(&before, &files(&f.root)), [] as [PathBuf; 0]);
    assert!(!i.transaction.join("complete.json").exists());
    let last = f.backup();
    assert_eq!(
        fs::read(f.data.join(last).join("slot.dat")).unwrap(),
        ORIGINAL
    );
}

// No process is killed inside either command. These are the files that an
// interruption on either side of the publishing rename would leave, rebuilt by
// renaming a real result back to an unpublished name.
#[test]
fn closing_and_copying_retry_from_reconstructed_interruption_states() {
    let i = Interrupted::new();
    let (f, id) = (&i.f, i.generation.as_str());
    let keep = ["keep-live-save", id, "--confirm"];
    let copy = ["copy-backup", id];
    fs::write(&i.slot, EDITED).unwrap();
    f.ok(&keep);

    // Before the rename: a full or partial temporary receipt decides nothing.
    let kept = i.transaction.join("kept-live.json");
    let unpublished = i.transaction.join(format!("stage-record-{LEFTOVER_ID}"));
    fs::rename(&kept, unpublished).unwrap();
    fs::write(i.transaction.join("stage-record-partial"), b"{\"outcome").unwrap();
    i.refuse_with(
        &["backup", "slot.dat"],
        &format!("retry unfinished restore {id} --confirm first"),
    );
    i.refuse_with(
        &["restore", id, "--confirm"],
        "ambiguous restore state; both copies retained",
    );
    i.refuse_with(&copy, NOT_CLOSED);
    let before = files(&f.root);
    assert!(f.ok(&keep).starts_with("closed "));
    assert_eq!(added(&before, &files(&f.root)), [kept]);

    // After the rename: a repeat only reports, even once the save has moved on.
    for edit in [EDITED, b"edited again after closing"] {
        fs::write(&i.slot, edit).unwrap();
        let before = files(&f.root);
        assert_eq!(f.ok(&keep), i.already_closed_message());
        assert_eq!(added(&before, &files(&f.root)), [] as [PathBuf; 0]);
        assert_eq!(fs::read(&i.slot).unwrap(), edit);
    }

    // Before the copy is published: the stage stays, and a repeat succeeds.
    let first = f.ok(&copy);
    let stage = f.data.join(format!("stage-{LEFTOVER_ID}"));
    fs::rename(f.data.join(&first), &stage).unwrap();
    i.refuse_unchanged(&["restore", &first, "--confirm"]);
    let before = files(&f.root);
    let second = f.ok(&copy);
    assert_eq!(added(&before, &files(&f.root)).len(), 2);

    // After publication: a repeat adds another copy and leaves the first one.
    let before = files(&f.root);
    let third = f.ok(&copy);
    assert_ne!(second, third);
    assert_eq!(added(&before, &files(&f.root)).len(), 2);
    for restorable in [&second, &third] {
        fs::write(&i.slot, b"replaced by an explicit restore").unwrap();
        f.ok(&["restore", restorable, "--confirm"]);
        assert_eq!(fs::read(&i.slot).unwrap(), ORIGINAL);
    }
}

#[test]
fn closing_and_copying_refuse_unverified_evidence() {
    let i = Interrupted::new();
    let (f, id) = (&i.f, i.generation.as_str());
    let keep = ["keep-live-save", id, "--confirm"];
    let copy = ["copy-backup", id];
    let retry = ["restore", id, "--confirm"];
    let backup = ["backup", "slot.dat"];
    let ambiguous = "ambiguous kept-live receipt";
    let original = f.data.join(id);
    let pre_copy = i.transaction.join("slot.dat");
    let kept = i.transaction.join("kept-live.json");

    i.refuse_with(&keep, "live save was not edited; retry the restore instead");
    fs::write(&i.slot, EDITED).unwrap();
    let unknown = format!("backup-{LEFTOVER_ID}");
    for name in ["slot.dat", "backup-invalid", "../backup", &unknown] {
        i.refuse_unchanged(&["keep-live-save", name, "--confirm"]);
        i.refuse_unchanged(&["copy-backup", name]);
    }

    // Each retained version and record must still verify.
    let stage = i.receipt["external_stage"].as_str().unwrap();
    let changed_stage = format!("{stage}: identity or digest changed");
    i.refuse_tampered(&i.swapped, b"tampered", &keep, &changed_stage);
    let changed_slot = "slot.dat: identity or digest changed";
    i.refuse_tampered(&pre_copy, b"tampered", &keep, changed_slot);
    let changed_backup = "backup readback mismatch";
    i.refuse_tampered(
        &original.join("slot.dat"),
        b"tampered",
        &keep,
        changed_backup,
    );
    let mut record = read_json(&original.join("receipt.json"));
    record["generation"] = unknown.as_str().into();
    i.refuse_tampered(
        &original.join("receipt.json"),
        &serde_json::to_vec(&record).unwrap(),
        &keep,
        "backup ownership changed",
    );
    let mut record = i.receipt.clone();
    record["pre_copy"]["sha256"] = sha256(b"tampered").into();
    i.refuse_tampered(
        &i.transaction.join("receipt.json"),
        &serde_json::to_vec(&record).unwrap(),
        &keep,
        "restore witness changed",
    );

    // The live file must be the witnessed one, after the exchange.
    let large = vec![0; 64 * 1024 + 1];
    i.refuse_tampered(&i.slot, &large, &keep, "file exceeds experiment size limit");
    let held = f.root.join("held-slot");
    fs::hard_link(&i.slot, &held).unwrap();
    i.refuse_with(&keep, "expected one regular, non-linked file");
    fs::remove_file(&held).unwrap();
    fs::rename(&i.slot, &held).unwrap();
    fs::copy(&held, &i.slot).unwrap();
    i.refuse_with(&keep, "live save file was replaced or not yet exchanged");
    fs::remove_file(&i.slot).unwrap();
    fs::rename(&i.swapped, &i.slot).unwrap();
    fs::rename(&held, &i.swapped).unwrap();
    i.refuse_with(&keep, &changed_stage);
    fs::rename(&i.swapped, &held).unwrap();
    fs::rename(&i.slot, &i.swapped).unwrap();
    fs::rename(&held, &i.slot).unwrap();

    // A receipt that does not match the witness blocks every command.
    let valid = serde_json::json!({
        "outcome": "closed without completing the restore; live save kept",
        "restore": i.receipt,
        "live": {
            "identity": i.receipt["new"]["identity"],
            "sha256": sha256(EDITED),
        },
    });
    let digest = sha256(EDITED);
    for (pointer, value) in [
        ("/outcome", "completed".into()),
        ("/restore/generation", unknown.as_str().into()),
        ("/live/identity", i.receipt["old"]["identity"].clone()),
        ("/live/sha256", sha256(ORIGINAL).into()),
        ("/live/sha256", "".into()),
        ("/live/sha256", digest[..63].into()),
        ("/live/sha256", format!("g{}", &digest[1..]).into()),
        ("/live/sha256", digest.to_uppercase().into()),
    ] {
        let mut record = valid.clone();
        *record.pointer_mut(pointer).unwrap() = value;
        fs::write(&kept, serde_json::to_vec(&record).unwrap()).unwrap();
        for args in [&keep[..], &copy, &retry, &backup] {
            i.refuse_with(args, ambiguous);
        }
        fs::remove_file(&kept).unwrap();
    }

    // With everything back in place the same request is accepted. Damage only
    // the digest of that real receipt, then find it still valid once put back.
    f.ok(&keep);
    for damaged in ["", &digest[..63], &format!("g{}", &digest[1..])] {
        let mut record = read_json(&kept);
        record["live"]["sha256"] = damaged.into();
        let record = serde_json::to_vec(&record).unwrap();
        for args in [&keep[..], &copy, &retry, &backup] {
            i.refuse_tampered(&kept, &record, args, ambiguous);
        }
    }
    assert_eq!(f.ok(&keep), i.already_closed_message());
    i.refuse_tampered(
        &original.join("slot.dat"),
        b"tampered",
        &copy,
        changed_backup,
    );
    i.refuse_tampered(&pre_copy, b"tampered", &copy, changed_slot);
    let complete = i.transaction.join("complete.json");
    fs::copy(i.transaction.join("receipt.json"), &complete).unwrap();
    for args in [&keep[..], &copy, &retry, &backup] {
        i.refuse_with(args, ambiguous);
    }
    fs::remove_file(&complete).unwrap();

    // Only a closed attempt qualifies, and only while nothing else is pending.
    let other = f.backup();
    i.refuse_with(&["copy-backup", &other], NOT_CLOSED);
    let interrupted = f
        .cmd(&["restore", &other, "--confirm"])
        .env("GMM_INDIE_TEST_INTERRUPT_AFTER_EXCHANGE", "1")
        .output()
        .unwrap();
    assert_eq!(interrupted.status.signal(), Some(libc::SIGKILL));
    let pending = format!("retry unfinished restore {other} --confirm first");
    i.refuse_with(&copy, &pending);
    i.refuse_with(&keep, &pending);
    f.ok(&["restore", &other, "--confirm"]);
    i.refuse_with(&["copy-backup", &other], NOT_CLOSED);
    i.refuse_with(
        &["keep-live-save", &other, "--confirm"],
        "no unfinished restore of this backup",
    );
    let copied = f.ok(&copy);
    assert_eq!(
        fs::read(f.data.join(copied).join("slot.dat")).unwrap(),
        ORIGINAL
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
