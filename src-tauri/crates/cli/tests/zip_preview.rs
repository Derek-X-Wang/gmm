//! Exercise the packaged CLI entry point with generated local inputs only.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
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

    fn invoke(&self, args: &[&str], code: i32) -> Value {
        let before = snapshot(&self.root);
        let output = Command::new(env!("CARGO_BIN_EXE_gmm-cli"))
            .arg("--data-dir")
            .arg(&self.profile)
            .current_dir(&self.root)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let stdout = std::str::from_utf8(&output.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
        let value: Value = serde_json::from_str(stdout).unwrap();
        assert_eq!(value["ok"], code == 0);
        assert_eq!(
            before,
            snapshot(&self.root),
            "{args:?} changed fixture contents"
        );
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

#[cfg(not(windows))]
#[test]
fn ordinary_zip_commands_return_unsupported_platform_without_opening_state() {
    let fixture = Fixture::new();
    fs::write(&fixture.source, b"synthetic input").unwrap();
    assert_eq!(fixture.inspect(2)["kind"], "unsupportedPlatform");
    assert_eq!(
        fixture.plan(&fixture.parent, &[], 2)["kind"],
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
