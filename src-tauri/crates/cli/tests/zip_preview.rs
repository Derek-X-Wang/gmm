//! Exercise the packaged CLI entry point with generated local inputs only.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

#[cfg(windows)]
use serde_json::json;
use serde_json::Value;
use tempfile::TempDir;

#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Directory,
    File {
        bytes: Vec<u8>,
        modified: SystemTime,
    },
}

// Include every entry, even instance.lock. A preview must create nothing.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Entry> {
    fn walk(root: &Path, dir: &Path, entries: &mut BTreeMap<PathBuf, Entry>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_owned();
            let metadata = fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() {
                entries.insert(relative, Entry::Directory);
                walk(root, &path, entries);
            } else {
                assert!(metadata.is_file());
                entries.insert(
                    relative,
                    Entry::File {
                        bytes: fs::read(&path).unwrap(),
                        modified: metadata.modified().unwrap(),
                    },
                );
            }
        }
    }
    let mut entries = BTreeMap::new();
    walk(root, root, &mut entries);
    entries
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    profile: PathBuf,
    source: PathBuf,
    parent: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        #[cfg(windows)]
        let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let source = root.join("generated source.zip");
        let profile = root.join("profile");
        let parent = root.join("chosen parent");
        fs::create_dir(&parent).unwrap();
        fs::write(parent.join("unrelated.txt"), b"keep this").unwrap();
        Self {
            _temp: temp,
            root,
            profile,
            source,
            parent,
        }
    }

    fn command(&self, args: &[&str], profile: bool) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_gmm-cli"));
        if profile {
            command.arg("--data-dir").arg(&self.profile);
        }
        command
            .current_dir(&self.root)
            .env("HOME", &self.profile)
            .env("XDG_DATA_HOME", &self.profile)
            .env("APPDATA", &self.profile)
            .env("LOCALAPPDATA", &self.profile)
            .args(args);
        command
    }

    fn invoke(&self, args: &[&str], code: i32) -> Value {
        self.unchanged(args, true, code)
    }

    fn unchanged(&self, args: &[&str], profile: bool, code: i32) -> Value {
        let before = snapshot(&self.root);
        let output = self.command(args, profile).output().unwrap();
        let result = response(output, code);
        assert_eq!(
            before,
            snapshot(&self.root),
            "{args:?} changed fixture contents"
        );
        result
    }

    fn inspect(&self, code: i32) -> Value {
        self.invoke(
            &["zip-inspect", "--archive", self.source.to_str().unwrap()],
            code,
        )
    }

    fn plan(&self, parent: &Path, extra: &[&str], code: i32) -> Value {
        let mut args = vec![
            "zip-install-plan",
            "--archive",
            self.source.to_str().unwrap(),
            "--parent",
            parent.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        self.invoke(&args, code)
    }

    fn show(&self, child: &Path, code: i32) -> Value {
        self.unchanged(
            &["zip-show", "--installation", child.to_str().unwrap()],
            false,
            code,
        )
    }

    fn install_args<'a>(&'a self, id: &'a str, digest: &'a str) -> [&'a str; 9] {
        [
            "zip-install",
            "--archive",
            self.source.to_str().unwrap(),
            "--parent",
            self.parent.to_str().unwrap(),
            "--install-id",
            id,
            "--confirm-plan",
            digest,
        ]
    }
}

fn response(output: Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let value: Value = serde_json::from_str(stdout).unwrap();
    assert_eq!(value["ok"], code == 0);
    if code == 0 {
        assert!(value.get("error").is_none());
        value["result"].clone()
    } else {
        assert!(value.get("result").is_none());
        assert!(value["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()));
        value["error"].clone()
    }
}

#[test]
fn zip_commands_reject_missing_options_and_mutation_flags_before_opening_state() {
    let fixture = Fixture::new();
    for args in [
        vec!["zip-inspect"],
        vec!["zip-install-plan", "--archive", "source.zip"],
        vec!["zip-inspect", "--archive", "source.zip", "--confirm"],
        vec![
            "zip-install-plan",
            "--archive",
            "source.zip",
            "--parent",
            "parent",
            "--dry-run",
        ],
        vec![
            "zip-install-plan",
            "--archive",
            "source.zip",
            "--parent",
            "parent",
            "--expected-sha256",
            "wrong",
        ],
        vec![
            "zip-inspect",
            "--archive",
            "source.zip",
            "--parent",
            "parent",
        ],
    ] {
        assert_eq!(fixture.invoke(&args, 1)["kind"], "other");
    }
}

#[test]
fn install_requires_exact_confirmation_options_and_no_profile() {
    let fixture = Fixture::new();
    let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let digest = "0".repeat(64);
    let args = fixture.install_args(id, &digest);
    assert_eq!(fixture.unchanged(&args[..7], false, 1)["kind"], "other");
    assert_eq!(fixture.unchanged(&args, true, 1)["kind"], "other");
    let mut extra = args.to_vec();
    extra.extend(["--scope", "saveRestore"]);
    assert_eq!(fixture.unchanged(&extra, false, 1)["kind"], "other");
    for flag in ["--confirm", "--dry-run", "--allow-attention"] {
        let mut extra = args.to_vec();
        extra.push(flag);
        assert_eq!(fixture.unchanged(&extra, false, 1)["kind"], "other");
    }
    for (id, digest) in [
        ("not-an-id", digest.as_str()),
        ("81ARZ3NDEKTSV4RRFFQ69G5FAV", digest.as_str()),
        ("01arz3ndektsv4rrffq69g5fav", digest.as_str()),
        (id, "bad"),
    ] {
        assert_eq!(
            fixture.unchanged(&fixture.install_args(id, digest), false, 1)["kind"],
            "other"
        );
    }
}

#[test]
fn show_requires_one_explicit_location_and_rejects_profile_and_mutations() {
    let fixture = Fixture::new();
    for args in [
        vec!["zip-show"],
        vec!["zip-show", "--installation", ""],
        vec![
            "zip-show",
            "--installation",
            "child",
            "--installation",
            "other",
        ],
        vec![
            "zip-show",
            "--installation",
            "child",
            "--archive",
            "source.zip",
        ],
        vec!["zip-show", "--installation", "child", "--confirm"],
        vec!["zip-show", "--installation", "child", "--dry-run"],
        vec!["zip-show", "--installation", "child", "--allow-attention"],
    ] {
        assert_eq!(fixture.unchanged(&args, false, 1)["kind"], "other");
    }
    assert_eq!(
        fixture.invoke(&["zip-show", "--installation", "child"], 1)["kind"],
        "other"
    );
}

#[cfg(not(windows))]
#[test]
fn ordinary_zip_commands_return_unsupported_platform_without_opening_state() {
    let fixture = Fixture::new();
    fs::write(&fixture.source, b"synthetic input").unwrap();
    assert_eq!(fixture.inspect(2)["kind"], "unsupportedPlatform");
    assert_eq!(
        fixture.show(&fixture.parent, 2)["kind"],
        "unsupportedPlatform"
    );
    assert_eq!(
        fixture.plan(&fixture.parent, &[], 2)["kind"],
        "unsupportedPlatform"
    );
    let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let digest = "0".repeat(64);
    assert_eq!(
        fixture.unchanged(&fixture.install_args(id, &digest), false, 2)["kind"],
        "unsupportedPlatform"
    );
}

#[cfg(windows)]
fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    use std::io::{Cursor, Write as _};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, bytes) in entries {
        if name.ends_with('/') {
            zip.add_directory(*name, options).unwrap();
        } else {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
    }
    fs::write(path, zip.finish().unwrap().into_inner()).unwrap();
}

#[cfg(windows)]
#[test]
fn binary_inspects_and_plans_under_explicit_parent_without_a_profile_or_writes() {
    let fixture = Fixture::new();
    write_zip(
        &fixture.source,
        &[
            ("wrapper/bin/game.EXE", b"inert bytes"),
            ("wrapper/readme.txt", b"description"),
        ],
    );
    let inspection = fixture.inspect(0);
    let digest = inspection["archiveSha256"].as_str().unwrap();
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(
        inspection,
        json!({
            "sourcePath": fixture.source,
            "archiveSha256": digest,
            "directories": ["bin"],
            "files": ["bin/game.EXE", "readme.txt"],
            "candidates": ["bin/game.EXE"],
            "assessment": "inventoryValidated",
            "readOnly": true,
            "payloadVerified": false,
        })
    );

    let planned = fixture.plan(&fixture.parent, &["--expected-sha256", digest], 0);
    let destination = PathBuf::from(planned["destination"].as_str().unwrap());
    assert_eq!(destination.parent(), Some(fixture.parent.as_path()));
    assert!(destination
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("zip-install-"));
    assert!(!destination.try_exists().unwrap());
    let mut expected = inspection.clone();
    expected["parentPath"] = json!(fixture.parent);
    expected["destination"] = json!(destination);
    expected["assessment"] = json!("freshDestinationAvailable");
    let id = planned["installId"].as_str().unwrap();
    assert_eq!(ulid::Ulid::from_string(id).unwrap().to_string(), id);
    assert_eq!(
        destination,
        fixture.parent.join(format!("zip-install-{id}"))
    );
    let confirmation = planned["confirmationSha256"].as_str().unwrap();
    assert_eq!(confirmation.len(), 64);
    assert!(confirmation.bytes().all(|byte| byte.is_ascii_hexdigit()));
    expected["installId"] = json!(id);
    expected["stagePath"] = json!(fixture.parent.join(format!("stage-zip-install-{id}")));
    expected["attemptPath"] = json!(fixture
        .parent
        .join(format!("zip-install-attempt-{id}.claim")));
    expected["scope"] = json!("ordinaryLocalZipInstallV1");
    expected["requiresConfirmation"] = json!(true);
    expected["confirmationSha256"] = json!(confirmation);
    assert_eq!(planned, expected);

    // Even an unusable existing profile must not be opened or locked.
    fs::create_dir_all(fixture.profile.join("instance.lock")).unwrap();
    fs::write(fixture.profile.join("gmm.db"), b"synthetic non-database").unwrap();
    assert_eq!(fixture.inspect(0), inspection);
    // A previous preview path may now be occupied. A fresh plan names another
    // child; the occupied directory and its contents must survive untouched.
    fs::create_dir(&destination).unwrap();
    fs::write(destination.join("existing.txt"), b"preserve").unwrap();
    let another = fixture.plan(&fixture.parent, &[], 0);
    assert_ne!(another["destination"], planned["destination"]);
    assert_eq!(
        fixture.plan(&destination, &[], 2)["kind"],
        "zipParentRejected"
    );
}

#[cfg(windows)]
#[test]
fn binary_refuses_rejected_archives_and_stale_digests_without_writes() {
    let fixture = Fixture::new();
    assert_eq!(fixture.inspect(2)["kind"], "zipSourceUnavailable");
    fs::write(&fixture.source, b"invalid ZIP").unwrap();
    assert_eq!(fixture.inspect(2)["kind"], "zipArchiveRejected");
    assert_eq!(
        fixture.plan(&fixture.parent, &[], 2)["kind"],
        "zipArchiveRejected"
    );

    for entries in [
        vec![("game.exe", &b"one"[..]), ("GAME.EXE", &b"two"[..])],
        vec![("manifest.json", &b"{}"[..]), ("game/", &b""[..])],
    ] {
        write_zip(&fixture.source, &entries);
        assert_eq!(fixture.inspect(2)["kind"], "zipArchiveRejected");
    }

    write_zip(&fixture.source, &[("readme.txt", b"first")]);
    let inspection = fixture.inspect(0);
    assert_eq!(inspection["candidates"], json!([]));
    let digest = inspection["archiveSha256"].as_str().unwrap();
    write_zip(&fixture.source, &[("readme.txt", b"changed")]);
    assert_eq!(
        fixture.plan(&fixture.parent, &["--expected-sha256", digest], 2)["kind"],
        "zipSourceChanged"
    );
    let current = fixture.plan(&fixture.parent, &[], 0);
    assert_ne!(current["archiveSha256"], digest);
    assert_eq!(current["candidates"], json!([]));

    assert_eq!(
        fixture.plan(&fixture.root.join("missing"), &[], 2)["kind"],
        "zipParentRejected"
    );
    let alias = fixture.root.join("CHOSEN PARENT");
    let error = fixture.plan(&alias, &[], 2);
    assert_eq!(error["kind"], "zipParentRejected");
    assert!(!error["message"]
        .as_str()
        .unwrap()
        .contains(fixture.parent.to_str().unwrap()));
    assert_eq!(
        fixture.invoke(&["zip-inspect", "--archive", "generated source.zip"], 2)["kind"],
        "zipSourceUnavailable"
    );
}

#[cfg(windows)]
#[test]
fn binary_rejects_an_oversize_source_as_an_archive_failure_without_writes() {
    let fixture = Fixture::new();
    // The source read budget is enforced before inspecting ZIP headers.
    // Set its length instead of constructing a large payload in memory.
    let file = fs::File::create(&fixture.source).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    drop(file);

    let expected = json!({
        "kind": "zipArchiveRejected",
        "message": "The ZIP exceeds the 64 MiB file size limit. Choose a smaller ordinary ZIP (at most 67,108,864 bytes).",
    });
    assert_eq!(fixture.inspect(2), expected);
    assert_eq!(fixture.plan(&fixture.parent, &[], 2), expected);
}

#[cfg(windows)]
fn reviewed_args<'a>(fixture: &'a Fixture, plan: &'a Value) -> [&'a str; 9] {
    fixture.install_args(
        plan["installId"].as_str().unwrap(),
        plan["confirmationSha256"].as_str().unwrap(),
    )
}

#[cfg(windows)]
fn reviewed_path(plan: &Value, key: &str) -> PathBuf {
    PathBuf::from(plan[key].as_str().unwrap())
}

#[cfg(windows)]
fn assert_preserved(before: &BTreeMap<PathBuf, Entry>, root: &Path) {
    let after = snapshot(root);
    for (path, entry) in before {
        assert_eq!(after.get(path), Some(entry), "changed {path:?}");
    }
}

#[cfg(windows)]
#[test]
fn binary_confirms_exact_review_and_refuses_repeat_even_after_child_moves() {
    let fixture = Fixture::new();
    write_zip(
        &fixture.source,
        &[
            ("wrapper/bin/game.EXE", b"inert bytes"),
            ("wrapper/readme.txt", b"description"),
            ("wrapper/empty/", b""),
        ],
    );
    let inspection = fixture.inspect(0);
    let digest = inspection["archiveSha256"].as_str().unwrap();
    let review = fixture.plan(&fixture.parent, &["--expected-sha256", digest], 0);
    let another = fixture.plan(&fixture.parent, &[], 0);
    assert_ne!(review["installId"], another["installId"]);
    let args = reviewed_args(&fixture, &review);
    assert_eq!(fixture.unchanged(&args[..7], false, 1)["kind"], "other");

    let before = snapshot(&fixture.root);
    let archive = fs::read(&fixture.source).unwrap();
    let result = response(fixture.command(&args, false).output().unwrap(), 0);
    let installed = reviewed_path(&review, "destination");
    let attempt = reviewed_path(&review, "attemptPath");
    assert_eq!(result["installation"], review["destination"]);
    assert_eq!(result["sourcePath"], review["sourcePath"]);
    assert_eq!(result["archiveSha256"], digest);
    assert_eq!(result["installId"], review["installId"]);
    assert_eq!(result["scope"], review["scope"]);
    assert_eq!(result["assessment"], "installedAndReopened");
    assert_eq!(result["payloadVerified"], true);
    assert_eq!(result["readOnly"], false);
    assert_eq!(result["candidates"], json!(["bin/game.EXE"]));
    assert_eq!(result["selected"], "bin/game.EXE");
    let mut expected_view = result.clone();
    expected_view.as_object_mut().unwrap().remove("scope");
    expected_view["assessment"] = json!("receiptReopened");
    expected_view["readOnly"] = json!(true);
    expected_view["payloadVerified"] = json!(false);
    expected_view["selectionState"] = json!("preselected");
    assert_eq!(fixture.show(&installed, 0), expected_view);
    assert_eq!(fs::read(installed.join("archive.zip")).unwrap(), archive);
    assert_eq!(
        fs::read(installed.join("content/bin/game.EXE")).unwrap(),
        b"inert bytes"
    );
    assert_eq!(
        fs::read(installed.join("content/readme.txt")).unwrap(),
        b"description"
    );
    assert!(installed.join("content/empty").metadata().unwrap().is_dir());
    assert!(installed.join("archives").metadata().unwrap().is_dir());
    assert!(installed
        .join("zip-install-v1.json")
        .metadata()
        .unwrap()
        .is_file());
    assert_eq!(
        gmm_lib::zip_game_install::reopen(&installed)
            .unwrap()
            .selected(),
        Some("bin/game.EXE")
    );
    assert_eq!(
        fs::read_to_string(&attempt).unwrap(),
        format!(
            "ordinaryLocalZipInstallV1\n{}\n",
            review["confirmationSha256"].as_str().unwrap()
        )
    );
    assert!(!reviewed_path(&review, "stagePath").try_exists().unwrap());
    assert!(!reviewed_path(&another, "destination").try_exists().unwrap());
    assert!(!fixture.profile.try_exists().unwrap());
    assert_eq!(fs::read_dir(&fixture.parent).unwrap().count(), 3);
    assert_preserved(&before, &fixture.root);
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipDestinationOccupied"
    );

    // The attempt remains a veto even if no installation/stage name is left.
    let moved = fixture.parent.join("moved installation");
    fs::rename(&installed, &moved).unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipDestinationOccupied"
    );
    assert!(!installed.try_exists().unwrap());
    assert_eq!(
        fixture.show(&installed, 2)["kind"],
        "zipInstallationMissing"
    );
    assert_eq!(fs::read(moved.join("archive.zip")).unwrap(), archive);
}

#[cfg(windows)]
#[test]
fn binary_rejects_wrong_confirmation_stale_bytes_and_replaced_identities() {
    let fixture = Fixture::new();
    write_zip(&fixture.source, &[("app.exe", b"generated")]);
    let review = fixture.plan(&fixture.parent, &[], 0);
    let args = reviewed_args(&fixture, &review);
    let wrong_digest = "0".repeat(64);
    let another_id = ulid::Ulid::new().to_string();
    let mut altered = args;
    altered[8] = &wrong_digest;
    assert_eq!(
        fixture.unchanged(&altered, false, 2)["kind"],
        "zipPlanChanged"
    );
    altered = args;
    altered[6] = &another_id;
    assert_eq!(
        fixture.unchanged(&altered, false, 2)["kind"],
        "zipPlanChanged"
    );

    let original = fs::read(&fixture.source).unwrap();
    write_zip(&fixture.source, &[("app.exe", b"different")]);
    assert_eq!(fixture.unchanged(&args, false, 2)["kind"], "zipPlanChanged");
    fs::write(&fixture.source, &original).unwrap();

    let earlier = fixture.root.join("earlier source.zip");
    fs::rename(&fixture.source, &earlier).unwrap();
    fs::write(&fixture.source, &original).unwrap();
    assert_eq!(fixture.unchanged(&args, false, 2)["kind"], "zipPlanChanged");
    let replacement = fixture.root.join("replacement source.zip");
    fs::rename(&fixture.source, &replacement).unwrap();
    fs::rename(&earlier, &fixture.source).unwrap();

    let other_parent = fixture.root.join("other parent");
    fs::create_dir(&other_parent).unwrap();
    altered = args;
    altered[4] = other_parent.to_str().unwrap();
    assert_eq!(
        fixture.unchanged(&altered, false, 2)["kind"],
        "zipPlanChanged"
    );
    let earlier_parent = fixture.root.join("earlier parent");
    fs::rename(&fixture.parent, &earlier_parent).unwrap();
    fs::create_dir(&fixture.parent).unwrap();
    assert_eq!(fixture.unchanged(&args, false, 2)["kind"], "zipPlanChanged");
    assert!(fixture.parent.read_dir().unwrap().next().is_none());
    assert_eq!(
        fs::read(earlier_parent.join("unrelated.txt")).unwrap(),
        b"keep this"
    );
}

#[cfg(windows)]
#[test]
fn binary_never_replaces_reviewed_final_stage_or_attempt_names() {
    let fixture = Fixture::new();
    write_zip(&fixture.source, &[("note.txt", b"generated")]);
    for occupied in ["destination", "stagePath", "attemptPath"] {
        let review = fixture.plan(&fixture.parent, &[], 0);
        let collision = reviewed_path(&review, occupied);
        fs::write(&collision, b"preserve this object").unwrap();
        assert_eq!(
            fixture.unchanged(&reviewed_args(&fixture, &review), false, 2)["kind"],
            "zipDestinationOccupied"
        );
        assert_eq!(fs::read(&collision).unwrap(), b"preserve this object");
    }
}

#[cfg(windows)]
#[test]
fn binary_reports_failed_payload_and_preserves_the_attempt_on_retry() {
    let fixture = Fixture::new();
    let payload = b"generated inert payload for CRC";
    write_zip(&fixture.source, &[("note.txt", payload)]);
    let mut bytes = fs::read(&fixture.source).unwrap();
    let at = bytes
        .windows(payload.len())
        .position(|window| window == payload)
        .unwrap();
    bytes[at] ^= 1;
    fs::write(&fixture.source, &bytes).unwrap();
    let review = fixture.plan(&fixture.parent, &[], 0);
    let args = reviewed_args(&fixture, &review);
    let before = snapshot(&fixture.root);
    assert_eq!(
        response(fixture.command(&args, false).output().unwrap(), 2)["kind"],
        "zipInstallUncertain"
    );
    assert!(reviewed_path(&review, "attemptPath")
        .metadata()
        .unwrap()
        .is_file());
    assert!(reviewed_path(&review, "stagePath")
        .metadata()
        .unwrap()
        .is_dir());
    assert!(!reviewed_path(&review, "destination").try_exists().unwrap());
    assert_preserved(&before, &fixture.root);
    assert_eq!(
        fixture.show(&reviewed_path(&review, "destination"), 2)["kind"],
        "zipInstallationMissing"
    );
    assert_eq!(
        fixture.show(&reviewed_path(&review, "stagePath"), 2)["kind"],
        "zipInstallationPathRejected"
    );
    assert_eq!(
        fixture.show(&reviewed_path(&review, "attemptPath"), 2)["kind"],
        "zipInstallationPathRejected"
    );
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipDestinationOccupied"
    );
}

#[cfg(windows)]
#[test]
fn concurrent_binary_confirmations_can_publish_only_once() {
    use std::process::Stdio;

    let fixture = Fixture::new();
    write_zip(&fixture.source, &[("data.txt", b"generated")]);
    let review = fixture.plan(&fixture.parent, &[], 0);
    let args = reviewed_args(&fixture, &review);
    let before = snapshot(&fixture.root);
    let spawn = || {
        fixture
            .command(&args, false)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = spawn();
    let second = spawn();
    let outputs = [
        first.wait_with_output().unwrap(),
        second.wait_with_output().unwrap(),
    ];
    let mut successes = 0;
    for output in outputs {
        if output.status.success() {
            let result = response(output, 0);
            assert_eq!(result["installation"], review["destination"]);
            assert_eq!(result["selected"], Value::Null);
            successes += 1;
        } else {
            let error = response(output, 2);
            assert!(
                matches!(
                    error["kind"].as_str().unwrap(),
                    "zipDestinationOccupied" | "zipInstallUncertain"
                ),
                "{error}"
            );
        }
    }
    assert_eq!(successes, 1);
    assert!(reviewed_path(&review, "destination")
        .metadata()
        .unwrap()
        .is_dir());
    assert!(reviewed_path(&review, "attemptPath")
        .metadata()
        .unwrap()
        .is_file());
    assert!(!reviewed_path(&review, "stagePath").try_exists().unwrap());
    assert_eq!(fs::read_dir(&fixture.parent).unwrap().count(), 3);
    assert_preserved(&before, &fixture.root);
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipDestinationOccupied"
    );
}

#[cfg(windows)]
#[test]
fn abandoning_binary_after_attempt_creation_cannot_publish_again() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let fixture = Fixture::new();
    let payload = vec![42; 4 * 1024 * 1024];
    write_zip(&fixture.source, &[("data.bin", &payload)]);
    let review = fixture.plan(&fixture.parent, &[], 0);
    let args = reviewed_args(&fixture, &review);
    let attempt = reviewed_path(&review, "attemptPath");
    let before = snapshot(&fixture.root);
    let mut child = fixture
        .command(&args, false)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if attempt.try_exists().unwrap() || child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("generated attempt did not begin");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    // The caller loses the result whether termination wins the race or the
    // tiny operation has already finished. Both states must refuse replay.
    if child.try_wait().unwrap().is_none() {
        let _ = child.kill();
    }
    child.wait().unwrap();
    assert!(attempt.metadata().unwrap().is_file());
    assert_preserved(&before, &fixture.root);
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipDestinationOccupied"
    );
    assert!(fs::read_dir(&fixture.parent).unwrap().count() <= 3);
    let destination = reviewed_path(&review, "destination");
    if destination.try_exists().unwrap() {
        let observed = fixture.show(&destination, 0);
        assert_eq!(observed["installId"], review["installId"]);
        assert_eq!(observed["selectionState"], "unset");
        assert_eq!(observed["candidates"], json!([]));
        assert_eq!(observed["payloadVerified"], false);
    } else {
        assert_eq!(
            fixture.show(&destination, 2)["kind"],
            "zipInstallationMissing"
        );
    }
}

#[cfg(windows)]
#[test]
fn show_reopens_exact_multi_candidate_receipt_and_current_selection_without_writes() {
    use gmm_lib::zip_game_install::{reopen, select};

    let fixture = Fixture::new();
    write_zip(
        &fixture.source,
        &[
            ("bin/a.exe", b"inert a"),
            ("bin/b.exe", b"inert b"),
            ("data.txt", b"original"),
        ],
    );
    let review = fixture.plan(&fixture.parent, &[], 0);
    let result = response(
        fixture
            .command(&reviewed_args(&fixture, &review), false)
            .output()
            .unwrap(),
        0,
    );
    let child = reviewed_path(&review, "destination");
    let mut expected = json!({
        "installation": child,
        "sourcePath": fixture.source,
        "archiveSha256": review["archiveSha256"],
        "installId": review["installId"],
        "candidates": ["bin/a.exe", "bin/b.exe"],
        "selected": null,
        "selectionState": "unset",
        "assessment": "receiptReopened",
        "readOnly": true,
        "payloadVerified": false,
    });
    assert_eq!(result["selected"], Value::Null);
    assert_eq!(fixture.show(&child, 0), expected);
    // A profile that cannot be locked/opened and a missing original source
    // cannot affect an explicitly supplied installation receipt.
    fs::create_dir_all(fixture.profile.join("instance.lock")).unwrap();
    fs::write(
        fixture.profile.join("gmm.db"),
        b"synthetic invalid database",
    )
    .unwrap();
    fs::rename(&fixture.source, fixture.root.join("retained original.zip")).unwrap();
    fs::write(child.join("content/data.txt"), b"changed non-candidate").unwrap();
    fs::write(
        child.join("content/new.exe"),
        b"unrecorded inert executable",
    )
    .unwrap();
    fs::write(
        child.join("content/bin/a.exe"),
        b"changed unselected candidate",
    )
    .unwrap();
    fs::write(child.join("archive.zip"), b"changed retained ZIP").unwrap();
    assert_eq!(fixture.show(&child, 0), expected);
    // The existing shared selection seam is used for setup only. The binary
    // query observes the already persisted selection in a separate process.
    let view = reopen(&child).unwrap();
    select(&view, "bin/b.exe").unwrap();
    expected["selected"] = json!("bin/b.exe");
    expected["selectionState"] = json!("recorded");
    assert_eq!(fixture.show(&child, 0), expected);
    assert_eq!(fixture.show(&child, 0), expected);
    fs::write(
        child.join("content/bin/b.exe"),
        b"changed selected candidate",
    )
    .unwrap();
    assert_eq!(fixture.show(&child, 2)["kind"], "zipReceiptStale");
}

#[cfg(windows)]
#[test]
fn show_rejects_missing_malformed_stale_and_unreadable_receipt_evidence() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let fixture = Fixture::new();
    write_zip(
        &fixture.source,
        &[("a.exe", b"inert a"), ("b.exe", b"inert b")],
    );
    let review = fixture.plan(&fixture.parent, &[], 0);
    let child = reviewed_path(&review, "destination");
    assert_eq!(fixture.show(&child, 2)["kind"], "zipInstallationMissing");
    fs::write(reviewed_path(&review, "attemptPath"), b"claim only").unwrap();
    assert_eq!(fixture.show(&child, 2)["kind"], "zipInstallationMissing");
    let another = fixture.plan(&fixture.parent, &[], 0);
    response(
        fixture
            .command(&reviewed_args(&fixture, &another), false)
            .output()
            .unwrap(),
        0,
    );
    let child = reviewed_path(&another, "destination");
    let receipt = child.join("zip-install-v1.json");
    let saved = child.join("retained receipt.json");
    let original = fs::read(&receipt).unwrap();
    fs::rename(&receipt, &saved).unwrap();
    assert_eq!(fixture.show(&child, 2)["kind"], "zipReceiptMissing");
    fs::rename(&saved, &receipt).unwrap();
    fs::write(&receipt, b"not JSON").unwrap();
    assert_eq!(fixture.show(&child, 2)["kind"], "zipReceiptMalformed");
    let mut record: Value = serde_json::from_slice(&original).unwrap();
    record["gmm_archive_v1"] = json!("no_save");
    fs::write(&receipt, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(
        fixture.show(&child, 2)["kind"],
        "zipInstallationUnsupported"
    );
    record["gmm_archive_v1"] = Value::Null;
    record["root_path"] = json!("changed location");
    fs::write(&receipt, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(fixture.show(&child, 2)["kind"], "zipReceiptStale");
    fs::write(&receipt, original).unwrap();
    let before = snapshot(&fixture.root);
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&receipt)
        .unwrap();
    let error = response(
        fixture
            .command(
                &["zip-show", "--installation", child.to_str().unwrap()],
                false,
            )
            .output()
            .unwrap(),
        2,
    );
    drop(held);
    assert_eq!(error["kind"], "zipReceiptUnreadable");
    assert_eq!(before, snapshot(&fixture.root));
    let view = gmm_lib::zip_game_install::reopen(&child).unwrap();
    gmm_lib::zip_game_install::select(&view, "a.exe").unwrap();
    let selection = child.join("zip-selection-v1.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&selection).unwrap()).unwrap();
    record["program"] = json!("absent.exe");
    fs::write(&selection, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(fixture.show(&child, 2)["kind"], "zipReceiptStale");
    fs::write(&selection, b"not JSON").unwrap();
    assert_eq!(fixture.show(&child, 2)["kind"], "zipReceiptMalformed");
    assert_eq!(
        fixture.show(&fixture.parent, 2)["kind"],
        "zipInstallationPathRejected"
    );
    assert_eq!(
        fixture.show(Path::new("relative"), 2)["kind"],
        "zipInstallationPathRejected"
    );
}
