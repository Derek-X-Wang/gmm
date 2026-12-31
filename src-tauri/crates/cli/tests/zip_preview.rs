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

#[cfg(windows)]
#[path = "../../../examples/indie_first_use/changed_save_review.rs"]
mod changed_save_review;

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

    fn archive_show(&self, path: &Path, code: i32) -> Value {
        self.unchanged(
            &["zip-archive-show", "--archive", path.to_str().unwrap()],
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

#[test]
fn archive_show_requires_one_explicit_archive_and_rejects_profile_or_mutations() {
    let fixture = Fixture::new();
    let source = fixture.source.to_str().unwrap();
    for args in [
        vec!["zip-archive-show"],
        vec!["zip-archive-show", "--archive", ""],
        vec!["zip-archive-show", "--archive", source, "--archive", source],
        vec![
            "zip-archive-show",
            "--archive",
            source,
            "--installation",
            "child",
        ],
        vec!["zip-archive-show", "--archive", source, "--operation", "id"],
        vec![
            "zip-archive-show",
            "--archive",
            source,
            "--parent",
            "parent",
        ],
        vec![
            "zip-archive-show",
            "--archive",
            source,
            "--new-child",
            "child",
        ],
        vec!["zip-archive-show", "--archive", source, "--confirm"],
        vec!["zip-archive-show", "--archive", source, "--dry-run"],
        vec!["zip-archive-show", "--archive", source, "--allow-attention"],
    ] {
        assert_eq!(fixture.unchanged(&args, false, 1)["kind"], "other");
    }
    assert_eq!(
        fixture.invoke(&["zip-archive-show", "--archive", source], 1)["kind"],
        "other"
    );
}

#[cfg(not(windows))]
#[test]
fn archive_show_refuses_unsupported_platform_without_opening_state() {
    let fixture = Fixture::new();
    fs::write(&fixture.source, b"generated archive").unwrap();
    assert_eq!(
        fixture.archive_show(&fixture.source, 2)["kind"],
        "unsupportedPlatform"
    );
    assert_eq!(
        fixture.archive_show(&fixture.root.join("missing.zip"), 2)["kind"],
        "unsupportedPlatform"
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

// A fixture of the writer's exact v1 JSON shape, independently generated for
// the actual CLI binary. The existing writer/reader roundtrip suite separately
// exercises the canonical writer against the same shared verifier.
#[cfg(windows)]
fn gmm_zip(
    path: &Path,
    version: u32,
    mode: &str,
    game_root: Option<&str>,
    save_root: Option<&str>,
    entries: &[(&str, &[u8], Option<&str>)],
) {
    #[derive(serde::Serialize)]
    struct Manifest<'a> {
        version: u32,
        mode: &'a str,
        game_root: Option<&'a str>,
        save_root: Option<&'a str>,
        entries: Vec<Record<'a>>,
    }
    #[derive(serde::Serialize)]
    struct Record<'a> {
        path: &'a str,
        bytes: Option<usize>,
        sha256: Option<&'a str>,
    }
    let manifest = serde_json::to_vec(&Manifest {
        version,
        mode,
        game_root,
        save_root,
        entries: entries
            .iter()
            .map(|(name, bytes, digest)| Record {
                path: name.trim_end_matches('/'),
                bytes: digest.map(|_| bytes.len()),
                sha256: *digest,
            })
            .collect(),
    })
    .unwrap();
    let mut zip_entries = vec![("manifest.json", manifest.as_slice())];
    zip_entries.extend(entries.iter().map(|(name, bytes, _)| (*name, *bytes)));
    write_zip(path, &zip_entries);
}

const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

#[cfg(windows)]
#[test]
fn archive_show_verifies_both_modes_and_declared_save_layout_without_writes() {
    let fixture = Fixture::new();
    let game = ("game/game.exe", &b"abc"[..], Some(ABC_SHA256));
    let save = ("save/slot.dat", &b"abc"[..], Some(ABC_SHA256));
    let inline = ("game/saves/slot.dat", &b"abc"[..], Some(ABC_SHA256));
    let empty = &b""[..];
    for (mode, game_root, save_root, entries, origin, relative, directories, files, requirement) in [
        (
            "game_and_save",
            Some("game"),
            None,
            vec![("game/", empty, None), game],
            "noneDeclared",
            None,
            vec!["game"],
            vec!["game/game.exe"],
            "no selected save",
        ),
        (
            "game_and_save",
            Some("game"),
            Some("game/saves"),
            vec![
                ("game/", empty, None),
                game,
                ("game/saves/", empty, None),
                inline,
            ],
            "inGame",
            Some("saves"),
            vec!["game", "game/saves"],
            vec!["game/game.exe", "game/saves/slot.dat"],
            "included save",
        ),
        (
            "game_and_save",
            Some("game"),
            Some("save"),
            vec![("game/", empty, None), game, ("save/", empty, None), save],
            "external",
            None,
            vec!["game", "save"],
            vec!["game/game.exe", "save/slot.dat"],
            "Separate save restoration from a full archive is unsupported",
        ),
        (
            "save_only",
            None,
            Some("save"),
            vec![("save/", empty, None), save],
            "unknown",
            None,
            vec!["save"],
            vec!["save/slot.dat"],
            "separate original game ZIP",
        ),
    ] {
        gmm_zip(&fixture.source, 1, mode, game_root, save_root, &entries);
        let inspected = fixture.archive_show(&fixture.source, 0);
        let digest = inspected["archiveSha256"].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let requirements = inspected["reinstallRequirements"].as_str().unwrap();
        assert!(requirements.contains(requirement), "{requirements}");
        assert_eq!(
            inspected,
            json!({
                "sourcePath": fixture.source,
                "archiveSha256": digest,
                "manifestVersion": 1,
                "mode": mode,
                "gameRoot": game_root,
                "saveRoot": save_root,
                "directories": directories,
                "files": files,
                "saveOrigin": origin,
                "saveOriginEvidence": if mode == "save_only" { "unknown" } else { "manifestDeclaration" },
                "saveRelativePath": relative,
                "requiresSeparateGameZip": mode == "save_only",
                "reinstallRequirements": requirements,
                "assessment": "archivePayloadVerified",
                "readOnly": true,
                "payloadVerified": true,
                "provenance": "artifactOnly",
                "completionEvidence": "notAssessed",
                "currentSaveState": "unknown",
                "compatibility": "unknown",
                "sessionState": "notAssessed",
                "removalAuthority": false,
                "destinationAssessment": "notChecked",
            })
        );
        // The ordinary normalizer retains its existing envelope refusal.
        assert_eq!(fixture.inspect(2)["kind"], "zipArchiveRejected");
    }
}

#[cfg(windows)]
#[test]
fn archive_show_keeps_portable_integrity_separate_from_completion_and_profile() {
    let fixture = Fixture::new();
    let entries = [
        ("save/", &b""[..], None),
        ("save/slot.dat", &b"abc"[..], Some(ABC_SHA256)),
    ];
    gmm_zip(
        &fixture.source,
        1,
        "save_only",
        None,
        Some("save"),
        &entries,
    );
    let initial = fixture.archive_show(&fixture.source, 0);
    assert_eq!(initial["completionEvidence"], "notAssessed");
    assert_eq!(initial["saveOrigin"], "unknown");
    assert_eq!(initial["saveOriginEvidence"], "unknown");
    // A valid detached payload can coexist with pending/partial/contradictory
    // local evidence. This query uses only the path supplied by its caller.
    let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    fs::write(
        fixture.root.join(format!("prepare-{id}.json")),
        b"{\"completed\":false}",
    )
    .unwrap();
    fs::write(
        fixture.root.join(format!("complete-{id}.json")),
        b"unverified completion",
    )
    .unwrap();
    fs::write(
        fixture.root.join(format!("stage-complete-{id}.json")),
        b"incomplete",
    )
    .unwrap();
    fs::write(
        fixture.root.join(format!("zip-install-attempt-{id}.claim")),
        b"claim",
    )
    .unwrap();
    fs::create_dir_all(fixture.profile.join("GMM/instance.lock")).unwrap();
    fs::write(
        fixture.profile.join("GMM/gmm.db"),
        b"synthetic non-database",
    )
    .unwrap();
    fs::write(
        fixture.parent.join("live-save.dat"),
        b"preserve generated current save",
    )
    .unwrap();
    assert_eq!(fixture.archive_show(&fixture.source, 0), initial);
    let bytes = fs::read(&fixture.source).unwrap();
    let detached = fixture.root.join(format!("gmm-archive-{id}.zip"));
    fs::write(&detached, &bytes).unwrap();
    let mut expected = initial.clone();
    expected["sourcePath"] = json!(detached);
    assert_eq!(fixture.archive_show(&detached, 0), expected);
    // Even internally valid ZIP bytes under incomplete or receipt names do
    // not qualify as the selected archive. No other input is chosen for it.
    for name in [
        format!("gmm-archive-incomplete-{id}.partial"),
        format!("gmm-archive-incomplete-{id}.zip"),
        format!("prepare-{id}.json"),
        format!("zip-install-attempt-{id}.claim"),
    ] {
        let path = fixture.root.join(name);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(fixture.archive_show(&path, 2)["kind"], "zipArchiveRejected");
    }
    assert_eq!(fixture.archive_show(&fixture.source, 0), initial);
}

#[cfg(windows)]
#[test]
fn archive_show_refuses_ordinary_incomplete_unsupported_or_drifting_payload() {
    let fixture = Fixture::new();
    let empty = &b""[..];
    let game = ("game/game.exe", &b"abc"[..], Some(ABC_SHA256));
    assert_eq!(
        fixture.archive_show(&fixture.source, 2)["kind"],
        "zipSourceUnavailable"
    );
    write_zip(&fixture.source, &[("game.exe", b"ordinary ZIP")]);
    assert_eq!(fixture.inspect(0)["assessment"], "inventoryValidated");
    assert_eq!(
        fixture.archive_show(&fixture.source, 2)["kind"],
        "zipArchiveRejected"
    );
    write_zip(
        &fixture.source,
        &[("manifest.json", b"{}"), ("game/", empty)],
    );
    assert_eq!(
        fixture.archive_show(&fixture.source, 2)["kind"],
        "zipArchiveRejected"
    );
    for (version, mode, root, save, entries) in [
        (
            2,
            "game_and_save",
            Some("game"),
            None,
            vec![("game/", empty, None), game],
        ),
        (
            0,
            "game_and_save",
            Some("game"),
            None,
            vec![("game/", empty, None), game],
        ),
        (
            1,
            "save_only",
            Some("game"),
            None,
            vec![("game/", empty, None), game],
        ),
        (
            1,
            "game_and_save",
            Some("game"),
            None,
            vec![
                ("game/", empty, None),
                ("game/game.exe", &b"xyz"[..], Some(ABC_SHA256)),
            ],
        ),
        (
            1,
            "game_and_save",
            Some("game"),
            None,
            vec![
                ("game/", empty, None),
                (
                    "game/missing-parent/game.exe",
                    &b"abc"[..],
                    Some(ABC_SHA256),
                ),
            ],
        ),
        (
            1,
            "game_and_save",
            Some("game"),
            None,
            vec![
                ("game/", empty, None),
                ("game/../escape.exe", &b"abc"[..], Some(ABC_SHA256)),
            ],
        ),
    ] {
        gmm_zip(&fixture.source, version, mode, root, save, &entries);
        assert_eq!(
            fixture.archive_show(&fixture.source, 2)["kind"],
            "zipArchiveRejected"
        );
    }
    gmm_zip(
        &fixture.source,
        1,
        "game_and_save",
        Some("game"),
        None,
        &[("game/", empty, None), game],
    );
    let bytes = fs::read(&fixture.source).unwrap();
    fs::write(&fixture.source, &bytes[..bytes.len() / 2]).unwrap();
    assert_eq!(
        fixture.archive_show(&fixture.source, 2)["kind"],
        "zipArchiveRejected"
    );
    // Later independent inspection uses the current valid bytes; no legacy
    // or malformed result created a selected archive or a write authority.
    fs::write(&fixture.source, bytes).unwrap();
    assert_eq!(
        fixture.archive_show(&fixture.source, 0)["payloadVerified"],
        true
    );
}

#[cfg(windows)]
#[test]
fn archive_show_refuses_unsafe_spelling_and_unavailable_native_source() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let fixture = Fixture::new();
    gmm_zip(
        &fixture.source,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", &b""[..], None),
            ("save/slot.dat", &b"abc"[..], Some(ABC_SHA256)),
        ],
    );
    for path in [
        PathBuf::from("generated source.zip"),
        fixture.root.join("GENERATED SOURCE.ZIP"),
        fixture.root.join(format!("{}.zip", "界".repeat(256))),
    ] {
        let error = fixture.archive_show(&path, 2);
        assert_eq!(error["kind"], "zipSourceUnavailable");
        assert!(!error["message"]
            .as_str()
            .unwrap()
            .contains(fixture.source.to_str().unwrap()));
    }
    let held_writer = fs::OpenOptions::new()
        .write(true)
        .share_mode(1)
        .open(&fixture.source)
        .unwrap();
    assert_eq!(
        fixture.archive_show(&fixture.source, 2)["kind"],
        "zipSourceUnavailable"
    );
    drop(held_writer);
    assert_eq!(
        fixture.archive_show(&fixture.source, 0)["payloadVerified"],
        true
    );
    let alias = fixture.root.join("hardlink.zip");
    fs::hard_link(&fixture.source, &alias).unwrap();
    assert_eq!(
        fixture.archive_show(&alias, 2)["kind"],
        "zipSourceUnavailable"
    );
    assert_eq!(
        fixture.archive_show(&fixture.source, 2)["kind"],
        "zipSourceUnavailable"
    );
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
    let archive_error = fixture.archive_show(&fixture.source, 2);
    assert_eq!(archive_error["kind"], "zipArchiveRejected");
    assert!(archive_error["message"]
        .as_str()
        .unwrap()
        .contains("64 MiB"));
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
    expected_view["historicalSessionEnd"] = json!({"assessment": "unknown"});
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
        "historicalSessionEnd": {"assessment": "unknown"},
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

#[test]
fn initial_selection_requires_exact_path_candidate_and_confirmation() {
    let fixture = Fixture::new();
    let digest = "0".repeat(64);
    let plan = [
        "zip-select-plan",
        "--installation",
        "child",
        "--candidate",
        "a.exe",
    ];
    let select = [
        "zip-select",
        "--installation",
        "child",
        "--candidate",
        "a.exe",
        "--confirm-plan",
        &digest,
    ];
    for args in [&plan[..3], &select[..5], &select[..3]] {
        assert_eq!(fixture.unchanged(args, false, 1)["kind"], "other");
    }
    for args in [&plan[..], &select[..]] {
        assert_eq!(fixture.invoke(args, 1)["kind"], "other");
        for flag in ["--confirm", "--dry-run", "--allow-attention"] {
            let mut extra = args.to_vec();
            extra.push(flag);
            assert_eq!(fixture.unchanged(&extra, false, 1)["kind"], "other");
        }
        for option in [
            ["--review", "{}"],
            ["--candidate", "b.exe"],
            ["--installation", "other"],
        ] {
            let mut extra = args.to_vec();
            extra.extend(option);
            assert_eq!(fixture.unchanged(&extra, false, 1)["kind"], "other");
        }
    }
    let mut invalid = select;
    invalid[6] = "bad";
    assert_eq!(fixture.unchanged(&invalid, false, 1)["kind"], "other");
    #[cfg(not(windows))]
    for args in [&plan[..], &select[..]] {
        assert_eq!(
            fixture.unchanged(args, false, 2)["kind"],
            "unsupportedPlatform"
        );
    }
}

#[cfg(windows)]
fn install_fixture(fixture: &Fixture, entries: &[(&str, &[u8])]) -> PathBuf {
    write_zip(&fixture.source, entries);
    let review = fixture.plan(&fixture.parent, &[], 0);
    response(
        fixture
            .command(&reviewed_args(fixture, &review), false)
            .output()
            .unwrap(),
        0,
    );
    reviewed_path(&review, "destination")
}

#[cfg(windows)]
fn selection_plan(fixture: &Fixture, child: &Path, candidate: &str, code: i32) -> Value {
    fixture.unchanged(
        &[
            "zip-select-plan",
            "--installation",
            child.to_str().unwrap(),
            "--candidate",
            candidate,
        ],
        false,
        code,
    )
}

#[cfg(windows)]
fn selection_args<'a>(child: &'a Path, candidate: &'a str, review: &'a Value) -> [&'a str; 7] {
    [
        "zip-select",
        "--installation",
        child.to_str().unwrap(),
        "--candidate",
        candidate,
        "--confirm-plan",
        review["confirmationSha256"].as_str().unwrap(),
    ]
}

#[cfg(windows)]
#[test]
fn binary_selects_only_the_reviewed_initial_candidate_and_refuses_repeat() {
    let fixture = Fixture::new();
    let child = install_fixture(
        &fixture,
        &[
            ("bin/A.EXE", b"inert a"),
            ("bin/b.exe", b"inert b"),
            ("data.txt", b"data"),
        ],
    );
    assert_eq!(fixture.show(&child, 0)["selected"], Value::Null);
    for candidate in [
        "bin/a.exe",
        "bin\\A.EXE",
        "data.txt",
        "missing.exe",
        "../bin/A.EXE",
    ] {
        assert_eq!(
            selection_plan(&fixture, &child, candidate, 2)["kind"],
            "zipReceiptStale"
        );
    }
    // The explicit receipt remains usable without the original archive or any
    // profile, even with unrelated files changed and unrecorded EXEs added.
    fs::rename(&fixture.source, fixture.root.join("retained source.zip")).unwrap();
    fs::create_dir_all(fixture.profile.join("instance.lock")).unwrap();
    fs::write(fixture.profile.join("gmm.db"), b"invalid profile").unwrap();
    fs::write(child.join("content/data.txt"), b"changed data").unwrap();
    fs::write(child.join("content/other.exe"), b"added inert file").unwrap();
    let review = selection_plan(&fixture, &child, "bin/A.EXE", 0);
    assert_eq!(review["installation"], json!(child));
    assert_eq!(review["candidates"], json!(["bin/A.EXE", "bin/b.exe"]));
    assert_eq!(review["candidate"], "bin/A.EXE");
    assert_eq!(review["selected"], Value::Null);
    assert_eq!(review["selectionState"], "unset");
    assert_eq!(review["assessment"], "initialSelectionAvailable");
    assert_eq!(review["scope"], "ordinaryLocalZipInitialSelectionV1");
    assert_eq!(review["requiresConfirmation"], true);
    assert_eq!(review["readOnly"], true);
    assert_eq!(review["payloadVerified"], false);
    let args = selection_args(&child, "bin/A.EXE", &review);
    let wrong = "0".repeat(64);
    let mut altered = args;
    altered[6] = &wrong;
    assert_eq!(
        fixture.unchanged(&altered, false, 2)["kind"],
        "zipPlanChanged"
    );
    assert_eq!(
        fixture.unchanged(&selection_args(&child, "bin/b.exe", &review), false, 2)["kind"],
        "zipPlanChanged"
    );
    let other = selection_plan(&fixture, &child, "bin/b.exe", 0);
    let mut before = snapshot(&fixture.root);
    let result = response(fixture.command(&args, false).output().unwrap(), 0);
    assert_eq!(result["installation"], json!(child));
    assert_eq!(result["selected"], "bin/A.EXE");
    assert_eq!(result["assessment"], "selectionVerified");
    assert_eq!(result["selectionState"], "recorded");
    assert_eq!(result["readOnly"], false);
    assert_eq!(result["payloadVerified"], false);
    let selection = child.join("zip-selection-v1.json");
    let observed = fixture.show(&child, 0);
    assert_eq!(observed["selected"], result["selected"]);
    assert_eq!(observed["archiveSha256"], review["archiveSha256"]);
    assert_eq!(observed["candidates"], review["candidates"]);
    let mut after = snapshot(&fixture.root);
    let selection_path = selection.strip_prefix(&fixture.root).unwrap();
    assert!(after.remove(selection_path).is_some());
    assert_eq!(before, after);
    before = snapshot(&fixture.root);
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipSelectionOccupied"
    );
    assert_eq!(
        fixture.unchanged(&selection_args(&child, "bin/b.exe", &other), false, 2)["kind"],
        "zipSelectionOccupied"
    );
    assert_eq!(
        selection_plan(&fixture, &child, "bin/A.EXE", 2)["kind"],
        "zipSelectionOccupied"
    );
    assert_eq!(before, snapshot(&fixture.root));
}

#[cfg(windows)]
#[test]
fn binary_selection_requires_unmodified_receipt_and_candidate_identity() {
    let fixture = Fixture::new();
    // Keep a top-level file so ZIP normalization retains the bin directory.
    let entries: &[(&str, &[u8])] = &[
        ("bin/a.exe", b"inert a"),
        ("bin/b.exe", b"inert b"),
        ("data.txt", b"inert data"),
    ];
    let child = install_fixture(&fixture, entries);
    let other = install_fixture(&fixture, entries);
    assert_eq!(
        fixture.show(&child, 0)["candidates"],
        json!(["bin/a.exe", "bin/b.exe"])
    );
    let review = selection_plan(&fixture, &child, "bin/a.exe", 0);
    let args = selection_args(&child, "bin/a.exe", &review);
    assert_eq!(
        fixture.unchanged(&selection_args(&other, "bin/a.exe", &review), false, 2)["kind"],
        "zipPlanChanged"
    );
    let receipt = child.join("zip-install-v1.json");
    let original = fs::read(&receipt).unwrap();
    let mut record: Value = serde_json::from_slice(&original).unwrap();
    record["source_path"] = json!("changed recorded source");
    fs::write(&receipt, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(fixture.show(&child, 0)["selected"], Value::Null);
    assert_eq!(fixture.unchanged(&args, false, 2)["kind"], "zipPlanChanged");
    fs::write(&receipt, &original).unwrap();
    let candidate = child.join("content/bin/a.exe");
    fs::write(&candidate, b"changed EXE").unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipReceiptStale"
    );
    fs::write(&candidate, b"inert a").unwrap();
    // Same bytes at a new native identity are not the reviewed EXE.
    fs::rename(&candidate, child.join("retained candidate.exe")).unwrap();
    fs::write(&candidate, b"inert a").unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipReceiptStale"
    );
    assert!(!child.join("zip-selection-v1.json").try_exists().unwrap());
    // Independently reviewed second candidate remains selectable only after a
    // fresh exact plan, and even byte-identical receipt replacement is refused.
    let second = selection_plan(&fixture, &child, "bin/b.exe", 0);
    let second_args = selection_args(&child, "bin/b.exe", &second);
    let retained = child.join("retained receipt.json");
    fs::rename(&receipt, &retained).unwrap();
    // Use another genuine private receipt file as the replacement, so the
    // owner/DACL policy is satisfied and native file identity is the mismatch.
    let replacement = other.join("zip-install-v1.json");
    fs::write(&replacement, &original).unwrap();
    fs::rename(&replacement, &receipt).unwrap();
    assert_eq!(fixture.show(&child, 0)["selected"], Value::Null);
    assert_eq!(
        fixture.unchanged(&second_args, false, 2)["kind"],
        "zipPlanChanged"
    );
    assert_ne!(
        selection_plan(&fixture, &child, "bin/b.exe", 0)["confirmationSha256"],
        second["confirmationSha256"]
    );
    assert!(!child.join("zip-selection-v1.json").try_exists().unwrap());
}

#[cfg(windows)]
#[test]
fn binary_selection_refuses_preselection_empty_and_uncertain_evidence() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let fixture = Fixture::new();
    let sole = install_fixture(&fixture, &[("only.exe", b"inert")]);
    assert_eq!(
        selection_plan(&fixture, &sole, "only.exe", 2)["kind"],
        "zipSelectionOccupied"
    );
    let empty = install_fixture(&fixture, &[("data.txt", b"inert")]);
    assert_eq!(
        selection_plan(&fixture, &empty, "data.txt", 2)["kind"],
        "zipReceiptStale"
    );
    let child = install_fixture(&fixture, &[("a.exe", b"inert a"), ("b.exe", b"inert b")]);
    let review = selection_plan(&fixture, &child, "a.exe", 0);
    let args = selection_args(&child, "a.exe", &review);
    let receipt = child.join("zip-install-v1.json");
    let original = fs::read(&receipt).unwrap();
    fs::rename(&receipt, child.join("retained receipt.json")).unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipReceiptMissing"
    );
    fs::rename(child.join("retained receipt.json"), &receipt).unwrap();
    fs::write(&receipt, b"bad receipt").unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipReceiptMalformed"
    );
    fs::write(&receipt, original).unwrap();
    let before = snapshot(&fixture.root);
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&receipt)
        .unwrap();
    let error = response(fixture.command(&args, false).output().unwrap(), 2);
    drop(held);
    assert_eq!(error["kind"], "zipReceiptUnreadable");
    assert_eq!(before, snapshot(&fixture.root));
    // A second CLI installation gives a real, private selection record. Move
    // it over the originally absent selection name without changing its bytes.
    let other = install_fixture(&fixture, &[("a.exe", b"inert a"), ("b.exe", b"inert b")]);
    let other_review = selection_plan(&fixture, &other, "a.exe", 0);
    response(
        fixture
            .command(&selection_args(&other, "a.exe", &other_review), false)
            .output()
            .unwrap(),
        0,
    );
    let selection = child.join("zip-selection-v1.json");
    fs::rename(other.join("zip-selection-v1.json"), &selection).unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipReceiptStale"
    );
    // Model an interrupted create using the real selection's private file.
    fs::write(&selection, b"{\"installation\":").unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipReceiptMalformed"
    );
    assert_eq!(
        selection_plan(&fixture, &child, "a.exe", 2)["kind"],
        "zipReceiptMalformed"
    );
    let before = snapshot(&fixture.root);
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&selection)
        .unwrap();
    let error = response(fixture.command(&args, false).output().unwrap(), 2);
    drop(held);
    assert_eq!(error["kind"], "zipReceiptUnreadable");
    assert_eq!(before, snapshot(&fixture.root));
}

#[cfg(windows)]
#[test]
fn concurrent_binary_initial_choices_never_overwrite_or_switch_targets() {
    use std::process::Stdio;

    let fixture = Fixture::new();
    let child = install_fixture(&fixture, &[("a.exe", b"inert a"), ("b.exe", b"inert b")]);
    let first = selection_plan(&fixture, &child, "a.exe", 0);
    let second = selection_plan(&fixture, &child, "b.exe", 0);
    let args = [
        selection_args(&child, "a.exe", &first),
        selection_args(&child, "b.exe", &second),
    ];
    let before = snapshot(&fixture.root);
    let spawn = |args: &[&str]| {
        fixture
            .command(args, false)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let one = spawn(&args[0]);
    let two = spawn(&args[1]);
    let mut selected = None;
    for (output, candidate) in [
        (one.wait_with_output().unwrap(), "a.exe"),
        (two.wait_with_output().unwrap(), "b.exe"),
    ] {
        if output.status.success() {
            assert_eq!(response(output, 0)["selected"], candidate);
            assert!(selected.replace(candidate).is_none());
        } else {
            let error = response(output, 2);
            assert!(
                matches!(
                    error["kind"].as_str().unwrap(),
                    "zipSelectionOccupied" | "zipSelectionUncertain" | "zipReceiptUnreadable"
                ),
                "{error}"
            );
        }
    }
    assert_eq!(fixture.show(&child, 0)["selected"], selected.unwrap());
    assert_preserved(&before, &fixture.root);
    assert_eq!(snapshot(&fixture.root).len(), before.len() + 1);
    for arg in args {
        assert_eq!(
            fixture.unchanged(&arg, false, 2)["kind"],
            "zipSelectionOccupied"
        );
    }
}

#[cfg(windows)]
#[test]
fn losing_binary_selection_result_after_create_never_replays_a_write() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let fixture = Fixture::new();
    let installed = install_fixture(&fixture, &[("a.exe", b"inert a"), ("b.exe", b"inert b")]);
    let review = selection_plan(&fixture, &installed, "a.exe", 0);
    let args = selection_args(&installed, "a.exe", &review);
    let selection = installed.join("zip-selection-v1.json");
    let before = snapshot(&fixture.root);
    let mut child = fixture
        .command(&args, false)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if selection.try_exists().unwrap() || child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("generated selection did not begin");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    if child.try_wait().unwrap().is_none() {
        let _ = child.kill();
    }
    child.wait().unwrap();
    assert!(selection.metadata().unwrap().is_file());
    assert_preserved(&before, &fixture.root);
    let error = fixture.unchanged(&args, false, 2);
    match error["kind"].as_str().unwrap() {
        "zipSelectionOccupied" => assert_eq!(fixture.show(&installed, 0)["selected"], "a.exe"),
        "zipReceiptMalformed" | "zipReceiptUnreadable" => {
            assert_eq!(fixture.show(&installed, 2)["kind"], error["kind"])
        }
        _ => panic!("unexpected retained selection evidence: {error}"),
    }
    assert_eq!(snapshot(&fixture.root).len(), before.len() + 1);
}

const REINSTALL_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

fn reinstall_destination(fixture: &Fixture) -> PathBuf {
    fixture.parent.join(format!("zip-install-{REINSTALL_ID}"))
}

fn reinstall_preview(fixture: &Fixture, destination: &Path, extra: &[&str], code: i32) -> Value {
    let mut args = vec![
        "zip-reinstall-plan",
        "--archive",
        fixture.source.to_str().unwrap(),
        "--destination",
        destination.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    fixture.unchanged(&args, false, code)
}

#[test]
fn reinstall_preview_requires_explicit_unambiguous_inputs_and_refuses_writes() {
    let fixture = Fixture::new();
    let destination = reinstall_destination(&fixture);
    let args = [
        "zip-reinstall-plan",
        "--archive",
        fixture.source.to_str().unwrap(),
        "--destination",
        destination.to_str().unwrap(),
    ];
    for extra in [
        vec!["--data-dir", fixture.profile.to_str().unwrap()],
        vec!["--confirm"],
        vec!["--dry-run"],
        vec!["--allow-attention"],
        vec!["--confirm-plan", ABC_SHA256],
        vec!["--archive", "duplicate.zip"],
        vec!["--destination", "duplicate"],
        vec!["--game-archive", ""],
        vec!["--save-destination", ""],
        vec!["--save-choice", "guess"],
        vec!["--save-choice", "skip", "--save-destination", "save"],
        vec!["--expected-game-sha256", ABC_SHA256],
        vec!["--expected-sha256", "bad"],
        vec!["--history", "old installation"],
        vec!["--overwrite", "yes"],
    ] {
        let mut command = args.to_vec();
        command.extend(extra);
        assert_eq!(fixture.unchanged(&command, false, 1)["kind"], "other");
    }
    assert_eq!(fixture.unchanged(&args[..3], false, 1)["kind"], "other");
    assert_eq!(
        fixture.unchanged(&["zip-reinstall", "--archive", "backup.zip"], false, 1)["kind"],
        "other"
    );
}

#[cfg(not(windows))]
#[test]
fn reinstall_preview_refuses_unsupported_platform_without_profile() {
    let fixture = Fixture::new();
    let destination = reinstall_destination(&fixture);
    assert_eq!(
        reinstall_preview(&fixture, &destination, &[], 2)["kind"],
        "unsupportedPlatform"
    );
    assert_eq!(
        reinstall_preview(
            &fixture,
            &destination,
            &["--game-archive", "original.zip", "--save-choice", "skip"],
            2
        )["kind"],
        "unsupportedPlatform"
    );
}

#[cfg(windows)]
fn assert_preview_boundary(result: &Value, destination: &Path) {
    assert_eq!(result["assessment"], "reinstallPreviewOnly");
    assert_eq!(result["readOnly"], true);
    assert_eq!(result["payloadVerified"], true);
    assert_eq!(result["destination"], json!(destination));
    assert_eq!(result["destinationAssessment"], "absentAtInspection");
    assert_eq!(result["destinationReserved"], false);
    assert_eq!(result["restoreAuthority"], false);
    assert_eq!(result["removalAuthority"], false);
    assert_eq!(result["actionable"], false);
    assert_eq!(result["compatibility"], "unknown");
    assert_eq!(result["currentSaveState"], "unknown");
    assert_eq!(result["sessionState"], "notAssessed");
    assert_eq!(result["completionEvidence"], "notAssessed");
    let paired = result["archive"]["mode"] == "save_only"
        && result["saveAssessment"] == "explicitRelativePlacement";
    let supported = paired
        || (result["archive"]["mode"] == "game_and_save"
            && result["layoutAssessment"] == "literalLayoutVerified");
    assert_eq!(result["executionSupported"], supported);
    if supported {
        assert_eq!(
            result["scope"],
            if paired {
                "pairedGmmSaveOnlyReinstallV1"
            } else {
                "fullGmmArchiveReinstallV1"
            }
        );
        assert_eq!(result["requiresConfirmation"], true);
        let digest = result["confirmationSha256"].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let name = destination.file_name().unwrap().to_str().unwrap();
        let parent = destination.parent().unwrap();
        assert_eq!(
            result["stagePath"],
            json!(parent.join(format!("stage-{name}")))
        );
        let token = name.strip_prefix("zip-install-").unwrap();
        assert_eq!(
            result["attemptPath"],
            json!(parent.join(format!("zip-install-attempt-{token}.claim")))
        );
    } else {
        for field in [
            "confirmationSha256",
            "attemptPath",
            "stagePath",
            "scope",
            "requiresConfirmation",
        ] {
            assert!(result.get(field).is_none(), "unexpected {field}");
        }
    }
    for field in ["confirmPlan", "installId"] {
        assert!(result.get(field).is_none(), "unexpected {field}");
    }
    assert_eq!(
        fs::symlink_metadata(destination).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[cfg(windows)]
#[test]
fn reinstall_preview_full_archive_preserves_literal_layout_and_external_boundary() {
    let fixture = Fixture::new();
    let destination = reinstall_destination(&fixture);
    let empty = &b""[..];
    let game = ("game/wrapper/game.exe", &b"abc"[..], Some(ABC_SHA256));
    for (root, extra, assessment, save, files) in [
        (
            None,
            vec![],
            "literalLayoutVerified",
            "noneDeclared",
            vec!["wrapper/game.exe"],
        ),
        (
            Some("game/wrapper/saves"),
            vec![
                ("game/wrapper/saves/", empty, None),
                ("game/wrapper/saves/slot.dat", &b"abc"[..], Some(ABC_SHA256)),
            ],
            "literalLayoutVerified",
            "includedInGame",
            vec!["wrapper/game.exe", "wrapper/saves/slot.dat"],
        ),
        (
            Some("save"),
            vec![
                ("save/", empty, None),
                ("save/slot.dat", &b"abc"[..], Some(ABC_SHA256)),
            ],
            "externalSaveUnsupported",
            "externalDeclared",
            vec!["wrapper/game.exe"],
        ),
    ] {
        let mut entries = vec![("game/", empty, None), ("game/wrapper/", empty, None), game];
        entries.extend(extra);
        gmm_zip(
            &fixture.source,
            1,
            "game_and_save",
            Some("game"),
            root,
            &entries,
        );
        let result = reinstall_preview(&fixture, &destination, &[], 0);
        assert_preview_boundary(&result, &destination);
        assert_eq!(result["archive"]["mode"], "game_and_save");
        assert_eq!(
            result["archive"]["saveOriginEvidence"],
            "manifestDeclaration"
        );
        assert_eq!(result["layoutAssessment"], assessment);
        assert_eq!(result["saveAssessment"], save);
        assert_eq!(result["contentFiles"], json!(files));
        assert_eq!(result["originalGameSource"], Value::Null);
        assert_eq!(
            result["saveDestinationRelative"],
            if save == "includedInGame" {
                json!("wrapper/saves")
            } else {
                Value::Null
            }
        );
        let digest = result["archive"]["archiveSha256"].as_str().unwrap();
        assert_eq!(
            reinstall_preview(&fixture, &destination, &["--expected-sha256", digest], 0),
            result
        );
        assert_eq!(
            reinstall_preview(&fixture, &destination, &["--save-choice", "skip"], 2)["kind"],
            "zipArchiveRejected"
        );
        assert_eq!(fixture.inspect(2)["kind"], "zipArchiveRejected");
        assert_eq!(
            fixture.archive_show(&fixture.source, 0)["archiveSha256"],
            digest
        );
    }
}

#[cfg(windows)]
fn generated_save_backup(fixture: &Fixture) {
    gmm_zip(
        &fixture.source,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", b"", None),
            ("save/empty/", b"", None),
            ("save/slot.dat", b"abc", Some(ABC_SHA256)),
        ],
    );
}

#[cfg(windows)]
#[test]
fn reinstall_preview_pair_checks_literal_original_and_explicit_save_disposition() {
    let fixture = Fixture::new();
    generated_save_backup(&fixture);
    let destination = reinstall_destination(&fixture);
    let original = fixture.root.join("explicit original.zip");
    write_zip(
        &original,
        &[
            ("wrapper/game.exe", b"game"),
            ("wrapper/readme.txt", b"notes"),
            ("wrapper/__MACOSX/hidden", b"literal"),
            ("wrapper/empty/", b""),
        ],
    );
    let source = original.to_str().unwrap();
    let ordinary_before = fixture.unchanged(&["zip-inspect", "--archive", source], false, 0);
    let missing = reinstall_preview(&fixture, &destination, &[], 2);
    assert_eq!(missing["kind"], "zipArchiveRejected");
    assert!(missing["message"]
        .as_str()
        .unwrap()
        .contains("separately supplied original"));
    let pair = ["--game-archive", source];
    let unchosen = reinstall_preview(&fixture, &destination, &pair, 0);
    assert_preview_boundary(&unchosen, &destination);
    assert_eq!(unchosen["layoutAssessment"], "saveChoiceRequired");
    assert_eq!(unchosen["archive"]["saveOrigin"], "unknown");
    assert_eq!(unchosen["archive"]["saveOriginEvidence"], "unknown");
    assert_eq!(
        unchosen["contentFiles"],
        json!([
            "wrapper/__MACOSX/hidden",
            "wrapper/game.exe",
            "wrapper/readme.txt"
        ])
    );
    let digest = unchosen["originalGameSha256"].as_str().unwrap();
    let backup_digest = unchosen["archive"]["archiveSha256"].as_str().unwrap();
    let paired = reinstall_preview(
        &fixture,
        &destination,
        &[
            "--game-archive",
            source,
            "--save-destination",
            "wrapper/saves",
            "--expected-game-sha256",
            digest,
            "--expected-sha256",
            backup_digest,
        ],
        0,
    );
    assert_preview_boundary(&paired, &destination);
    assert_eq!(paired["layoutAssessment"], "literalLayoutVerified");
    assert_eq!(paired["saveAssessment"], "explicitRelativePlacement");
    assert_eq!(paired["saveDestinationRelative"], "wrapper/saves");
    assert_eq!(paired["archive"]["saveOrigin"], "unknown");
    assert_eq!(
        paired["contentDirectories"],
        json!([
            "wrapper",
            "wrapper/__MACOSX",
            "wrapper/empty",
            "wrapper/saves",
            "wrapper/saves/empty"
        ])
    );
    assert_eq!(
        paired["contentFiles"],
        json!([
            "wrapper/__MACOSX/hidden",
            "wrapper/game.exe",
            "wrapper/readme.txt",
            "wrapper/saves/slot.dat"
        ])
    );
    for (choice, layout, save) in [
        ("skip", "literalLayoutVerified", "skipped"),
        ("external", "externalSaveUnsupported", "externalRequested"),
    ] {
        let result = reinstall_preview(
            &fixture,
            &destination,
            &["--game-archive", source, "--save-choice", choice],
            0,
        );
        assert_preview_boundary(&result, &destination);
        assert_eq!(result["layoutAssessment"], layout);
        assert_eq!(result["saveAssessment"], save);
        assert_eq!(result["contentFiles"], unchosen["contentFiles"]);
        assert_eq!(result["saveDestinationRelative"], Value::Null);
    }
    for relative in [
        "wrapper",
        "wrapper/empty",
        "wrapper/game.exe",
        "wrapper/game.exe/slot",
        "WRAPPER/saves",
        "../save",
        "C:/save",
        "wrapper/saves.",
    ] {
        assert_eq!(
            reinstall_preview(
                &fixture,
                &destination,
                &["--game-archive", source, "--save-destination", relative],
                2
            )["kind"],
            "zipArchiveRejected",
            "{relative}"
        );
    }
    assert_eq!(
        fixture.unchanged(&["zip-inspect", "--archive", source], false, 0),
        ordinary_before
    );
    write_zip(&original, &[("wrapper/game.exe", b"changed")]);
    assert_eq!(
        reinstall_preview(
            &fixture,
            &destination,
            &["--game-archive", source, "--expected-game-sha256", digest],
            2
        )["kind"],
        "zipSourceChanged"
    );
    gmm_zip(
        &fixture.source,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", b"", None),
            ("save/changed.dat", b"abc", Some(ABC_SHA256)),
        ],
    );
    assert_eq!(
        reinstall_preview(
            &fixture,
            &destination,
            &["--game-archive", source, "--expected-sha256", backup_digest],
            2
        )["kind"],
        "zipSourceChanged"
    );
    assert_eq!(
        reinstall_preview(
            &fixture,
            &destination,
            &["--game-archive", fixture.source.to_str().unwrap()],
            2
        )["kind"],
        "zipArchiveRejected"
    );
}

#[cfg(windows)]
#[test]
fn reinstall_preview_refuses_occupied_unsafe_and_malformed_inputs_without_writes() {
    let fixture = Fixture::new();
    generated_save_backup(&fixture);
    let destination = reinstall_destination(&fixture);
    let original = fixture.root.join("original.zip");
    write_zip(
        &original,
        &[("game.exe", b"game"), ("save/slot.dat", b"existing")],
    );
    let pair = [
        "--game-archive",
        original.to_str().unwrap(),
        "--save-destination",
        "save",
    ];
    assert_eq!(
        reinstall_preview(&fixture, &destination, &pair, 2)["kind"],
        "zipArchiveRejected"
    );
    let skip = [
        "--game-archive",
        original.to_str().unwrap(),
        "--save-choice",
        "skip",
    ];
    for bad in [
        fixture.parent.join("unstructured"),
        fixture
            .root
            .join("missing")
            .join(destination.file_name().unwrap()),
        PathBuf::from("relative"),
    ] {
        assert_eq!(
            reinstall_preview(&fixture, &bad, &skip, 2)["kind"],
            "zipParentRejected"
        );
    }
    let occupied = fixture
        .parent
        .join(format!("zip-install-{}", ulid::Ulid::new()));
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("save.dat"), b"preserve").unwrap();
    assert_eq!(
        reinstall_preview(&fixture, &occupied, &skip, 2)["kind"],
        "zipDestinationOccupied"
    );
    let nested = occupied.join(destination.file_name().unwrap());
    assert_eq!(
        reinstall_preview(&fixture, &nested, &skip, 2)["kind"],
        "zipParentRejected"
    );
    let stage = fixture
        .parent
        .join(format!("stage-zip-install-{REINSTALL_ID}"));
    fs::create_dir(&stage).unwrap();
    assert_eq!(
        reinstall_preview(&fixture, &destination, &skip, 2)["kind"],
        "zipDestinationOccupied"
    );
    let claim_id = ulid::Ulid::new();
    fs::write(
        fixture
            .parent
            .join(format!("zip-install-attempt-{claim_id}.claim")),
        b"pending",
    )
    .unwrap();
    let claim_destination = fixture.parent.join(format!("zip-install-{claim_id}"));
    assert_eq!(
        reinstall_preview(&fixture, &claim_destination, &skip, 2)["kind"],
        "zipDestinationOccupied"
    );
    let fresh = fixture
        .parent
        .join(format!("zip-install-{}", ulid::Ulid::new()));
    for entries in [
        vec![("../unsafe.exe", &b"game"[..])],
        vec![("Game.exe", &b"game"[..]), ("game.exe", &b"other"[..])],
        vec![("folder/", &b""[..])],
    ] {
        write_zip(&original, &entries);
        assert_eq!(
            reinstall_preview(&fixture, &fresh, &skip, 2)["kind"],
            "zipArchiveRejected"
        );
    }
    write_zip(&original, &[("game.exe", b"game")]);
    for (version, digest) in [
        (2, ABC_SHA256),
        (
            1,
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
    ] {
        gmm_zip(
            &fixture.source,
            version,
            "save_only",
            None,
            Some("save"),
            &[
                ("save/", b"", None),
                ("save/slot.dat", b"abc", Some(digest)),
            ],
        );
        assert_eq!(
            reinstall_preview(&fixture, &fresh, &skip, 2)["kind"],
            "zipArchiveRejected"
        );
    }
    fs::write(&fixture.source, b"truncated").unwrap();
    assert_eq!(
        reinstall_preview(&fixture, &fresh, &skip, 2)["kind"],
        "zipArchiveRejected"
    );
    generated_save_backup(&fixture);
    let partial = fixture.root.join("gmm-archive-incomplete-fixture.zip");
    fs::copy(&fixture.source, &partial).unwrap();
    assert_eq!(
        fixture.unchanged(
            &[
                "zip-reinstall-plan",
                "--archive",
                partial.to_str().unwrap(),
                "--destination",
                fresh.to_str().unwrap(),
                "--game-archive",
                original.to_str().unwrap()
            ],
            false,
            2
        )["kind"],
        "zipArchiveRejected"
    );
    let held_backup = fs::OpenOptions::new()
        .write(true)
        .open(&fixture.source)
        .unwrap();
    assert_eq!(
        reinstall_preview(&fixture, &fresh, &skip, 2)["kind"],
        "zipSourceUnavailable"
    );
    drop(held_backup);
    let held = fs::OpenOptions::new().write(true).open(&original).unwrap();
    assert_eq!(
        reinstall_preview(&fixture, &fresh, &skip, 2)["kind"],
        "zipSourceUnavailable"
    );
    drop(held);
    assert_preview_boundary(&reinstall_preview(&fixture, &fresh, &skip, 0), &fresh);
}

fn reinstall_args<'a>(
    fixture: &'a Fixture,
    destination: &'a Path,
    confirmation: &'a str,
) -> [&'a str; 7] {
    [
        "zip-reinstall",
        "--archive",
        fixture.source.to_str().unwrap(),
        "--destination",
        destination.to_str().unwrap(),
        "--confirm-plan",
        confirmation,
    ]
}

#[test]
fn reinstall_execution_requires_explicit_confirmation_and_rejects_other_routes() {
    let fixture = Fixture::new();
    let destination = reinstall_destination(&fixture);
    let args = reinstall_args(&fixture, &destination, ABC_SHA256);
    assert_eq!(fixture.unchanged(&args[..5], false, 1)["kind"], "other");
    for extra in [
        vec!["--data-dir", fixture.profile.to_str().unwrap()],
        vec!["--confirm"],
        vec!["--dry-run"],
        vec!["--allow-attention"],
        vec!["--game-archive", "original.zip"],
        vec!["--save-destination", "saves"],
        vec!["--save-choice", "skip"],
        vec!["--overwrite", "yes"],
        vec!["--expected-sha256", ABC_SHA256],
        vec!["--confirm-plan", ABC_SHA256],
    ] {
        let mut command = args.to_vec();
        command.extend(extra);
        assert_eq!(fixture.unchanged(&command, false, 1)["kind"], "other");
    }
    assert_eq!(
        fixture.unchanged(&reinstall_args(&fixture, &destination, "bad"), false, 1)["kind"],
        "other"
    );
    for extra in [
        ["--game-archive", "", "--save-destination", "saves"],
        ["--game-archive", "original.zip", "--save-destination", ""],
    ] {
        let mut command = args.to_vec();
        command.extend(extra);
        assert_eq!(fixture.unchanged(&command, false, 1)["kind"], "other");
    }
}

#[cfg(not(windows))]
#[test]
fn reinstall_execution_refuses_unsupported_platform_without_profile() {
    let fixture = Fixture::new();
    let destination = reinstall_destination(&fixture);
    assert_eq!(
        fixture.unchanged(
            &reinstall_args(&fixture, &destination, ABC_SHA256),
            false,
            2
        )["kind"],
        "unsupportedPlatform"
    );
    let original = fixture.root.join("original.zip");
    assert_eq!(
        fixture.unchanged(
            &paired_reinstall_args(
                &fixture,
                &original,
                &destination,
                "wrapper/saves",
                ABC_SHA256
            ),
            false,
            2
        )["kind"],
        "unsupportedPlatform"
    );
}

#[cfg(windows)]
fn generated_full_backup(fixture: &Fixture, saves: bool) {
    let empty = &b""[..];
    let mut entries = vec![
        ("game/", empty, None),
        ("game/wrapper/", empty, None),
        ("game/wrapper/a.exe", &b"abc"[..], Some(ABC_SHA256)),
        ("game/wrapper/b.exe", &b"abc"[..], Some(ABC_SHA256)),
        ("game/wrapper/desktop.ini", &b"abc"[..], Some(ABC_SHA256)),
        ("game/wrapper/empty/", empty, None),
    ];
    if saves {
        entries.extend([
            ("game/wrapper/saves/", empty, None),
            ("game/wrapper/saves/slot.dat", &b"abc"[..], Some(ABC_SHA256)),
        ]);
    }
    gmm_zip(
        &fixture.source,
        1,
        "game_and_save",
        Some("game"),
        saves.then_some("game/wrapper/saves"),
        &entries,
    );
}

#[cfg(windows)]
#[test]
fn full_reinstall_executes_exact_review_and_reopens_unchanged_literal_payload() {
    for saves in [false, true] {
        let fixture = Fixture::new();
        generated_full_backup(&fixture, saves);
        let external = fixture.root.join("external-save.dat");
        fs::write(&external, b"externally managed save").unwrap();
        let destination = reinstall_destination(&fixture);
        let inspection = fixture.archive_show(&fixture.source, 0);
        let digest = inspection["archiveSha256"].as_str().unwrap();
        let preview = reinstall_preview(&fixture, &destination, &["--expected-sha256", digest], 0);
        assert_preview_boundary(&preview, &destination);
        let confirmation = preview["confirmationSha256"].as_str().unwrap();
        let args = reinstall_args(&fixture, &destination, confirmation);
        let before = snapshot(&fixture.root);
        let result = response(fixture.command(&args, false).output().unwrap(), 0);
        assert_eq!(result["assessment"], "reinstalledAndReopened");
        assert_eq!(result["payloadVerified"], true);
        assert_eq!(result["receiptReopened"], true);
        assert_eq!(result["readOnly"], false);
        assert_eq!(result["installation"], json!(destination));
        assert_eq!(
            result["receiptPath"],
            json!(destination.join("zip-install-v1.json"))
        );
        assert_eq!(result["archiveSha256"], digest);
        assert_eq!(result["contentDirectories"], preview["contentDirectories"]);
        assert_eq!(result["contentFiles"], preview["contentFiles"]);
        assert_eq!(result["saveAssessment"], preview["saveAssessment"]);
        assert_eq!(
            result["saveDestinationRelative"],
            preview["saveDestinationRelative"]
        );
        assert_eq!(result["currentSaveState"], "unknown");
        assert_eq!(result["compatibility"], "unknown");
        assert_eq!(result["externalSaveAccess"], "notAccessed");
        assert_eq!(result["removalAuthority"], false);
        assert_eq!(result["attemptPath"], preview["attemptPath"]);
        assert_preserved(&before, &fixture.root);
        assert_eq!(fs::read(&external).unwrap(), b"externally managed save");
        assert_eq!(
            fs::read(destination.join("archive.zip")).unwrap(),
            fs::read(&fixture.source).unwrap()
        );
        for name in preview["contentFiles"].as_array().unwrap() {
            assert_eq!(
                fs::read(destination.join("content").join(name.as_str().unwrap())).unwrap(),
                b"abc"
            );
        }
        assert!(destination
            .join("content/wrapper/empty")
            .metadata()
            .unwrap()
            .is_dir());
        let receipt: Value =
            serde_json::from_slice(&fs::read(destination.join("zip-install-v1.json")).unwrap())
                .unwrap();
        assert_eq!(receipt["archive_sha256"], digest);
        assert_eq!(
            receipt["gmm_archive_v1"],
            if saves {
                json!({"included_in_game":"wrapper/saves"})
            } else {
                json!("no_save")
            }
        );
        assert!(receipt.get("save_import").is_none());
        assert_eq!(receipt["preselected"], Value::Null);
        assert_eq!(receipt["candidates"].as_array().unwrap().len(), 2);
        assert!(!destination
            .join("zip-selection-v1.json")
            .try_exists()
            .unwrap());
        assert!(!reviewed_path(&preview, "stagePath").try_exists().unwrap());
        assert!(reviewed_path(&preview, "attemptPath")
            .metadata()
            .unwrap()
            .is_file());
        assert_eq!(
            fixture.show(&destination, 2)["kind"],
            "zipInstallationUnsupported"
        );
        assert_eq!(
            fixture.unchanged(&args, false, 2)["kind"],
            "zipDestinationOccupied"
        );
        assert_eq!(
            reinstall_preview(&fixture, &destination, &[], 2)["kind"],
            "zipDestinationOccupied"
        );
    }
}

#[cfg(windows)]
#[test]
fn full_reinstall_rejects_stale_native_inputs_and_changed_review_without_writes() {
    for change in [
        "bytes",
        "archiveIdentity",
        "parentIdentity",
        "destination",
        "confirmation",
    ] {
        let fixture = Fixture::new();
        generated_full_backup(&fixture, false);
        let destination = reinstall_destination(&fixture);
        let preview = reinstall_preview(&fixture, &destination, &[], 0);
        let mut confirmation = preview["confirmationSha256"].as_str().unwrap();
        let mut chosen = destination.clone();
        match change {
            "bytes" => generated_full_backup(&fixture, true),
            "archiveIdentity" => {
                let bytes = fs::read(&fixture.source).unwrap();
                fs::rename(&fixture.source, fixture.root.join("retained source.zip")).unwrap();
                fs::write(&fixture.source, bytes).unwrap();
            }
            "parentIdentity" => {
                fs::rename(&fixture.parent, fixture.root.join("retained parent")).unwrap();
                fs::create_dir(&fixture.parent).unwrap();
            }
            "destination" => {
                chosen = fixture
                    .parent
                    .join("zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAW")
            }
            "confirmation" => confirmation = ABC_SHA256,
            _ => unreachable!(),
        }
        assert_eq!(
            fixture.unchanged(&reinstall_args(&fixture, &chosen, confirmation), false, 2)["kind"],
            "zipPlanChanged",
            "{change}"
        );
    }
    let fixture = Fixture::new();
    generated_full_backup(&fixture, false);
    let destination = reinstall_destination(&fixture);
    let preview = reinstall_preview(&fixture, &destination, &[], 0);
    let confirmation = preview["confirmationSha256"].as_str().unwrap();
    fs::write(&fixture.source, b"generated corrupt backup").unwrap();
    assert_eq!(
        fixture.unchanged(
            &reinstall_args(&fixture, &destination, confirmation),
            false,
            2
        )["kind"],
        "zipArchiveRejected"
    );
}

#[cfg(windows)]
#[test]
fn full_reinstall_refuses_occupied_names_and_unsupported_save_routes() {
    for name in ["destination", "stagePath", "attemptPath"] {
        let fixture = Fixture::new();
        generated_full_backup(&fixture, false);
        let destination = reinstall_destination(&fixture);
        let preview = reinstall_preview(&fixture, &destination, &[], 0);
        let path = reviewed_path(&preview, name);
        let alias = path.with_file_name(
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_ascii_uppercase(),
        );
        fs::write(&alias, b"occupied alias").unwrap();
        assert_eq!(
            fixture.unchanged(
                &reinstall_args(
                    &fixture,
                    &destination,
                    preview["confirmationSha256"].as_str().unwrap()
                ),
                false,
                2
            )["kind"],
            "zipDestinationOccupied",
            "{name}"
        );
    }
    let fixture = Fixture::new();
    let destination = reinstall_destination(&fixture);
    generated_save_backup(&fixture);
    let game = fixture.root.join("original.zip");
    write_zip(&game, &[("game.exe", b"abc")]);
    let preview = reinstall_preview(
        &fixture,
        &destination,
        &[
            "--game-archive",
            game.to_str().unwrap(),
            "--save-choice",
            "skip",
        ],
        0,
    );
    assert_preview_boundary(&preview, &destination);
    assert_eq!(preview["executionSupported"], false);
    assert_eq!(
        fixture.unchanged(
            &reinstall_args(&fixture, &destination, ABC_SHA256),
            false,
            2
        )["kind"],
        "zipArchiveRejected"
    );
    gmm_zip(
        &fixture.source,
        1,
        "game_and_save",
        Some("game"),
        Some("save"),
        &[
            ("game/", b"", None),
            ("game/one.exe", b"abc", Some(ABC_SHA256)),
            ("save/", b"", None),
            ("save/slot.dat", b"abc", Some(ABC_SHA256)),
        ],
    );
    let preview = reinstall_preview(&fixture, &destination, &[], 0);
    assert_preview_boundary(&preview, &destination);
    assert_eq!(preview["executionSupported"], false);
    assert_eq!(
        fixture.unchanged(
            &reinstall_args(&fixture, &destination, ABC_SHA256),
            false,
            2
        )["kind"],
        "zipArchiveRejected"
    );
}

#[cfg(windows)]
#[test]
fn concurrent_full_reinstall_confirmations_publish_only_once() {
    use std::process::Stdio;
    let fixture = Fixture::new();
    generated_full_backup(&fixture, true);
    let destination = reinstall_destination(&fixture);
    let preview = reinstall_preview(&fixture, &destination, &[], 0);
    let args = reinstall_args(
        &fixture,
        &destination,
        preview["confirmationSha256"].as_str().unwrap(),
    );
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
    let mut successes = 0;
    for output in [
        first.wait_with_output().unwrap(),
        second.wait_with_output().unwrap(),
    ] {
        if output.status.success() {
            let result = response(output, 0);
            assert_eq!(result["installation"], json!(destination));
            assert_eq!(result["payloadVerified"], true);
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
    assert_eq!(
        fs::read(destination.join("content/wrapper/saves/slot.dat")).unwrap(),
        b"abc"
    );
    assert_preserved(&before, &fixture.root);
    assert!(reviewed_path(&preview, "attemptPath")
        .metadata()
        .unwrap()
        .is_file());
    assert!(!reviewed_path(&preview, "stagePath").try_exists().unwrap());
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipDestinationOccupied"
    );
}

fn archive_installed_args(child: &Path) -> [&str; 3] {
    [
        "zip-archive-installed-show",
        "--installation",
        child.to_str().unwrap(),
    ]
}

#[test]
fn archive_installed_show_requires_one_explicit_child_and_no_mutation_options() {
    let fixture = Fixture::new();
    let child = reinstall_destination(&fixture);
    let args = archive_installed_args(&child);
    assert_eq!(fixture.unchanged(&args[..1], false, 1)["kind"], "other");
    assert_eq!(fixture.unchanged(&args, true, 1)["kind"], "other");
    for extra in [
        vec!["--archive", "other.zip"],
        vec!["--candidate", "game.exe"],
        vec!["--confirm-plan", ABC_SHA256],
        vec!["--confirm"],
        vec!["--dry-run"],
        vec!["--allow-attention"],
        vec!["--installation", child.to_str().unwrap()],
    ] {
        let mut command = args.to_vec();
        command.extend(extra);
        assert_eq!(fixture.unchanged(&command, false, 1)["kind"], "other");
    }
}

#[cfg(not(windows))]
#[test]
fn archive_installed_show_refuses_unsupported_platform_without_profile() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture.unchanged(
            &archive_installed_args(&reinstall_destination(&fixture)),
            false,
            2
        )["kind"],
        "unsupportedPlatform"
    );
}

#[cfg(windows)]
fn restore_for_archive_view(fixture: &Fixture, destination: &Path) -> Value {
    let preview = reinstall_preview(fixture, destination, &[], 0);
    let confirmation = preview["confirmationSha256"].as_str().unwrap();
    let installed = response(
        fixture
            .command(&reinstall_args(fixture, destination, confirmation), false)
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(installed["assessment"], "reinstalledAndReopened");
    assert_eq!(
        installed["archiveSha256"],
        preview["archive"]["archiveSha256"]
    );
    preview
}

#[cfg(windows)]
#[test]
fn archive_installed_show_reads_literal_full_reinstall_and_filters_save_exes() {
    for route in ["none", "sole", "inSave", "multiple"] {
        let fixture = Fixture::new();
        let child = reinstall_destination(&fixture);
        let mut entries = vec![
            ("game/", &b""[..], None),
            ("game/wrapper/", &b""[..], None),
            ("game/wrapper/data.dat", &b"abc"[..], Some(ABC_SHA256)),
            ("game/wrapper/desktop.ini", &b"abc"[..], Some(ABC_SHA256)),
            ("game/wrapper/empty/", &b""[..], None),
        ];
        let included_save = matches!(route, "inSave" | "multiple");
        if route == "sole" || route == "multiple" {
            entries.push(("game/wrapper/runner.EXE", b"abc", Some(ABC_SHA256)));
        }
        if included_save {
            entries.extend([
                ("game/wrapper/Saves/", &b""[..], None),
                ("game/wrapper/Saves/nested/", &b""[..], None),
                (
                    "game/wrapper/Saves/nested/slot.exe",
                    &b"abc"[..],
                    Some(ABC_SHA256),
                ),
            ]);
        }
        if route == "multiple" {
            // A sibling with a similar prefix is not inside the save root.
            entries.extend([
                ("game/wrapper/Saves-other/", &b""[..], None),
                (
                    "game/wrapper/Saves-other/game.exe",
                    &b"abc"[..],
                    Some(ABC_SHA256),
                ),
            ]);
        }
        // The writer sorts manifest paths without directory trailing slashes.
        entries.sort_by_key(|(name, _, _)| name.trim_end_matches('/'));
        gmm_zip(
            &fixture.source,
            1,
            "game_and_save",
            Some("game"),
            included_save.then_some("game/wrapper/Saves"),
            &entries,
        );
        let external = fixture.root.join("outside-save.dat");
        fs::write(&external, b"keep external save").unwrap();
        let preview = restore_for_archive_view(&fixture, &child);
        let receipt: Value =
            serde_json::from_slice(&fs::read(child.join("zip-install-v1.json")).unwrap()).unwrap();
        if route == "inSave" {
            assert_eq!(receipt["preselected"], "wrapper/Saves/nested/slot.exe");
        }
        if route == "sole" {
            assert_eq!(receipt["preselected"], "wrapper/runner.EXE");
        }
        let archive = fixture.archive_show(&child.join("archive.zip"), 0);
        assert_eq!(
            archive["archiveSha256"],
            preview["archive"]["archiveSha256"]
        );
        // The recorded source is historical evidence; the view needs only the
        // exact installed archive copy, receipt and retained attempt.
        fs::rename(&fixture.source, fixture.root.join("retained-original.zip")).unwrap();
        let result = fixture.unchanged(&archive_installed_args(&child), false, 0);
        assert_eq!(result["assessment"], "archiveInstallationVerified");
        assert_eq!(result["installation"], json!(child));
        assert_eq!(result["archiveCopyPath"], json!(child.join("archive.zip")));
        assert_eq!(result["recordedSourcePath"], json!(fixture.source));
        assert_eq!(result["archiveSha256"], archive["archiveSha256"]);
        assert_eq!(result["manifestVersion"], 1);
        assert_eq!(result["scope"], "fullGmmArchiveReinstallV1");
        assert_eq!(result["contentDirectories"], preview["contentDirectories"]);
        assert_eq!(result["contentFiles"], preview["contentFiles"]);
        assert_eq!(result["saveAssessment"], preview["saveAssessment"]);
        assert_eq!(
            result["saveDestinationRelative"],
            preview["saveDestinationRelative"]
        );
        assert_eq!(result["readOnly"], true);
        assert_eq!(result["receiptReopened"], true);
        assert_eq!(result["payloadVerified"], true);
        assert_eq!(result["attemptMatched"], true);
        assert_eq!(result["historicalIdentityVerified"], false);
        assert_eq!(result["originalSourceState"], "notAssessed");
        assert_eq!(result["completionEvidence"], "notAssessed");
        assert_eq!(result["currentSaveState"], "unknown");
        assert_eq!(result["compatibility"], "unknown");
        assert_eq!(result["candidateAssessment"], "eligiblePathsOnly");
        assert_eq!(result["selected"], Value::Null);
        assert_eq!(result["selectionState"], "unset");
        assert_eq!(
            result["selectionSupported"],
            matches!(route, "sole" | "multiple")
        );
        assert_eq!(result["playSupported"], false);
        assert_eq!(result["removalAuthority"], false);
        assert_eq!(
            result["candidates"],
            match route {
                "sole" => json!(["wrapper/runner.EXE"]),
                "multiple" => json!(["wrapper/Saves-other/game.exe", "wrapper/runner.EXE"]),
                _ => json!([]),
            }
        );
        assert_eq!(
            result["excludedSaveCandidates"],
            if included_save {
                json!(["wrapper/Saves/nested/slot.exe"])
            } else {
                json!([])
            }
        );
        assert_eq!(
            fixture.unchanged(&archive_installed_args(&child), false, 0),
            result
        );
        assert_eq!(fs::read(&external).unwrap(), b"keep external save");
        assert_eq!(
            fixture.show(&child, 2)["kind"],
            "zipInstallationUnsupported"
        );
        let candidate = if included_save {
            "wrapper/Saves/nested/slot.exe"
        } else {
            "wrapper/runner.EXE"
        };
        assert_eq!(
            fixture.unchanged(
                &[
                    "zip-select-plan",
                    "--installation",
                    child.to_str().unwrap(),
                    "--candidate",
                    candidate
                ],
                false,
                2
            )["kind"],
            "zipInstallationUnsupported"
        );
        assert_eq!(
            fixture.unchanged(
                &[
                    "zip-select",
                    "--installation",
                    child.to_str().unwrap(),
                    "--candidate",
                    candidate,
                    "--confirm-plan",
                    ABC_SHA256
                ],
                false,
                2
            )["kind"],
            "zipInstallationUnsupported"
        );
        assert!(!child.join("zip-selection-v1.json").try_exists().unwrap());
    }
}

#[cfg(windows)]
#[test]
fn archive_installed_show_refuses_corrupt_stale_or_partial_restores_without_writes() {
    for fault in [
        "archive",
        "validArchiveReplacement",
        "payload",
        "missingPayload",
        "extraPayload",
        "missingDirectory",
        "exeIdentity",
        "hardlink",
        "receipt",
        "receiptSchema",
        "receiptCandidate",
        "receiptRoute",
        "receiptSource",
        "plainMarker",
        "missingReceipt",
        "missingAttempt",
        "attempt",
        "stageAlias",
        "selection",
        "rootIdentity",
        "contentIdentity",
    ] {
        let fixture = Fixture::new();
        generated_full_backup(&fixture, true);
        let child = reinstall_destination(&fixture);
        let preview = restore_for_archive_view(&fixture, &child);
        let receipt = child.join("zip-install-v1.json");
        let archive = child.join("archive.zip");
        let content = child.join("content");
        let kind = match fault {
            "archive" => {
                fs::write(&archive, b"corrupt generated archive").unwrap();
                "zipReceiptStale"
            }
            "validArchiveReplacement" => {
                generated_full_backup(&fixture, false);
                fs::write(&archive, fs::read(&fixture.source).unwrap()).unwrap();
                "zipReceiptStale"
            }
            "payload" => {
                fs::write(content.join("wrapper/saves/slot.dat"), b"changed save").unwrap();
                "zipReceiptStale"
            }
            "missingPayload" => {
                fs::rename(
                    content.join("wrapper/desktop.ini"),
                    fixture.root.join("retained data"),
                )
                .unwrap();
                "zipReceiptStale"
            }
            "extraPayload" => {
                fs::write(content.join("wrapper/extra.dat"), b"extra").unwrap();
                "zipReceiptStale"
            }
            "missingDirectory" => {
                fs::rename(
                    content.join("wrapper/empty"),
                    fixture.root.join("retained empty"),
                )
                .unwrap();
                "zipReceiptStale"
            }
            "exeIdentity" => {
                let exe = content.join("wrapper/a.exe");
                fs::rename(&exe, fixture.root.join("retained.exe")).unwrap();
                fs::write(&exe, b"abc").unwrap();
                "zipReceiptStale"
            }
            "hardlink" => {
                fs::hard_link(
                    content.join("wrapper/a.exe"),
                    fixture.root.join("alias.exe"),
                )
                .unwrap();
                "zipReceiptUnreadable"
            }
            "receipt" => {
                fs::write(&receipt, b"invalid JSON").unwrap();
                "zipReceiptMalformed"
            }
            "receiptSchema" => {
                let original = fs::read_to_string(&receipt).unwrap();
                let modified =
                    format!("{},\"unknown\":true}}", original.strip_suffix('}').unwrap());
                fs::write(&receipt, modified).unwrap();
                "zipReceiptMalformed"
            }
            "receiptCandidate" => {
                let original = fs::read_to_string(&receipt).unwrap();
                assert!(original.contains("\"path\":\"wrapper/a.exe\""));
                fs::write(
                    &receipt,
                    original.replace("\"path\":\"wrapper/a.exe\"", "\"path\":\"wrapper/c.exe\""),
                )
                .unwrap();
                "zipReceiptStale"
            }
            "receiptRoute" => {
                let original = fs::read_to_string(&receipt).unwrap();
                assert!(original.contains("\"included_in_game\":\"wrapper/saves\""));
                fs::write(
                    &receipt,
                    original.replace(
                        "\"included_in_game\":\"wrapper/saves\"",
                        "\"included_in_game\":\"wrapper\"",
                    ),
                )
                .unwrap();
                "zipReceiptStale"
            }
            "receiptSource" => {
                let original = fs::read_to_string(&receipt).unwrap();
                assert!(original.contains("generated source.zip"));
                fs::write(
                    &receipt,
                    original.replace("generated source.zip", "other source.zip"),
                )
                .unwrap();
                "zipReceiptStale"
            }
            "plainMarker" => {
                let mut record: Value =
                    serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
                record.as_object_mut().unwrap().remove("gmm_archive_v1");
                fs::write(&receipt, serde_json::to_vec(&record).unwrap()).unwrap();
                "zipInstallationUnsupported"
            }
            "missingReceipt" => {
                fs::rename(&receipt, fixture.root.join("retained receipt.json")).unwrap();
                "zipReceiptMissing"
            }
            "missingAttempt" => {
                fs::rename(
                    reviewed_path(&preview, "attemptPath"),
                    fixture.root.join("retained attempt"),
                )
                .unwrap();
                "zipReceiptUnreadable"
            }
            "attempt" => {
                fs::write(reviewed_path(&preview, "attemptPath"), b"changed attempt").unwrap();
                "zipReceiptStale"
            }
            "stageAlias" => {
                let stage = reviewed_path(&preview, "stagePath");
                fs::create_dir(
                    stage.with_file_name(
                        stage
                            .file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .to_ascii_uppercase(),
                    ),
                )
                .unwrap();
                "zipReceiptStale"
            }
            "selection" => {
                fs::write(child.join("zip-selection-v1.json"), b"unexpected selection").unwrap();
                "zipReceiptStale"
            }
            "rootIdentity" => {
                let original = fs::read(&receipt).unwrap();
                let other = fixture
                    .parent
                    .join("zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAW");
                restore_for_archive_view(&fixture, &other);
                fs::write(other.join("zip-install-v1.json"), original).unwrap();
                fs::rename(&child, fixture.root.join("retained root")).unwrap();
                fs::rename(&other, &child).unwrap();
                "zipReceiptStale"
            }
            "contentIdentity" => {
                let other = fixture
                    .parent
                    .join("zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAW");
                restore_for_archive_view(&fixture, &other);
                fs::rename(&content, fixture.root.join("retained content")).unwrap();
                fs::rename(other.join("content"), &content).unwrap();
                "zipReceiptStale"
            }
            _ => unreachable!(),
        };
        let error = fixture.unchanged(&archive_installed_args(&child), false, 2);
        assert_eq!(error["kind"], kind, "{fault}: {error}");
    }
}

#[cfg(windows)]
#[test]
fn archive_installed_show_refuses_plain_staged_and_unsafe_paths() {
    let fixture = Fixture::new();
    write_zip(&fixture.source, &[("game.exe", b"abc")]);
    let plan = fixture.plan(&fixture.parent, &[], 0);
    let id = plan["installId"].as_str().unwrap();
    let confirmation = plan["confirmationSha256"].as_str().unwrap();
    let output = response(
        fixture
            .command(&fixture.install_args(id, confirmation), false)
            .output()
            .unwrap(),
        0,
    );
    let child = PathBuf::from(output["installation"].as_str().unwrap());
    let plain = fixture.show(&child, 0);
    assert_eq!(plain["selected"], "game.exe");
    assert_eq!(plain["payloadVerified"], false);
    assert_eq!(
        fixture.unchanged(&archive_installed_args(&child), false, 2)["kind"],
        "zipInstallationUnsupported"
    );

    let fixture = Fixture::new();
    generated_full_backup(&fixture, false);
    let child = reinstall_destination(&fixture);
    let preview = restore_for_archive_view(&fixture, &child);
    let alias = child.with_file_name(
        child
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_ascii_uppercase(),
    );
    assert_eq!(
        fixture.unchanged(&archive_installed_args(&alias), false, 2)["kind"],
        "zipInstallationPathRejected"
    );
    assert_eq!(
        fixture.unchanged(&archive_installed_args(Path::new("relative")), false, 2)["kind"],
        "zipInstallationPathRejected"
    );
    let stage = reviewed_path(&preview, "stagePath");
    fs::rename(&child, &stage).unwrap();
    assert_eq!(
        fixture.unchanged(&archive_installed_args(&stage), false, 2)["kind"],
        "zipInstallationPathRejected"
    );
    assert_eq!(
        fixture.unchanged(&archive_installed_args(&child), false, 2)["kind"],
        "zipInstallationMissing"
    );
}

fn paired_reinstall_args<'a>(
    fixture: &'a Fixture,
    original: &'a Path,
    destination: &'a Path,
    relative: &'a str,
    digest: &'a str,
) -> Vec<&'a str> {
    let mut args = reinstall_args(fixture, destination, digest).to_vec();
    args.extend([
        "--game-archive",
        original.to_str().unwrap(),
        "--save-destination",
        relative,
    ]);
    args
}

#[cfg(windows)]
fn paired_review(fixture: &Fixture, original: &Path, destination: &Path, relative: &str) -> Value {
    let preview = reinstall_preview(
        fixture,
        destination,
        &[
            "--game-archive",
            original.to_str().unwrap(),
            "--save-destination",
            relative,
        ],
        0,
    );
    assert_preview_boundary(&preview, destination);
    preview
}

#[cfg(windows)]
#[test]
fn paired_reinstall_cli_preserves_both_archives_literal_game_and_explicit_save() {
    let fixture = Fixture::new();
    let destination = reinstall_destination(&fixture);
    let original = fixture.root.join("explicit game.zip");
    write_zip(
        &original,
        &[
            ("wrapper/game.exe", b"generated game"),
            ("wrapper/__MACOSX/literal", b"kept"),
            ("wrapper/empty/", b""),
        ],
    );
    gmm_zip(
        &fixture.source,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", b"", None),
            ("save/empty/", b"", None),
            ("save/slot.dat", b"abc", Some(ABC_SHA256)),
            ("save/slot.exe", b"abc", Some(ABC_SHA256)),
        ],
    );
    let external = fixture.root.join("external-save.dat");
    fs::write(&external, b"keep external save").unwrap();
    fs::write(fixture.parent.join("existing-backup.zip"), b"keep backup").unwrap();
    let preview = paired_review(&fixture, &original, &destination, "wrapper/new-saves");
    assert_eq!(preview["archive"]["saveOrigin"], "unknown");
    assert_eq!(
        preview["contentFiles"],
        json!([
            "wrapper/__MACOSX/literal",
            "wrapper/game.exe",
            "wrapper/new-saves/slot.dat",
            "wrapper/new-saves/slot.exe"
        ])
    );
    let digest = preview["confirmationSha256"].as_str().unwrap();
    let args = paired_reinstall_args(
        &fixture,
        &original,
        &destination,
        "wrapper/new-saves",
        digest,
    );
    let before = snapshot(&fixture.root);
    let result = response(fixture.command(&args, false).output().unwrap(), 0);
    assert_eq!(result["scope"], "pairedGmmSaveOnlyReinstallV1");
    assert_eq!(result["assessment"], "reinstalledAndReopened");
    assert_eq!(result["payloadVerified"], true);
    assert_eq!(result["receiptReopened"], true);
    assert_eq!(result["archiveSha256"], preview["archive"]["archiveSha256"]);
    assert_eq!(result["originalGameSha256"], preview["originalGameSha256"]);
    assert_eq!(result["originalGameSource"], json!(original));
    assert_eq!(result["contentFiles"], preview["contentFiles"]);
    assert_eq!(result["contentDirectories"], preview["contentDirectories"]);
    assert_eq!(result["saveDestinationRelative"], "wrapper/new-saves");
    assert_eq!(result["saveOrigin"], "unknown");
    assert_eq!(result["compatibility"], "unknown");
    assert_eq!(result["externalSaveAccess"], "notAccessed");
    for key in [
        "actionable",
        "playSupported",
        "replayAuthority",
        "restoreAuthority",
        "removalAuthority",
    ] {
        assert_eq!(result[key], false, "{key}");
    }
    assert_eq!(
        result["retainedGameArchivePath"],
        json!(destination.join("archive.zip"))
    );
    assert_eq!(
        result["retainedSaveArchivePath"],
        json!(destination.join("save-archive.zip"))
    );
    assert_eq!(
        fs::read(destination.join("archive.zip")).unwrap(),
        fs::read(&original).unwrap()
    );
    assert_eq!(
        fs::read(destination.join("save-archive.zip")).unwrap(),
        fs::read(&fixture.source).unwrap()
    );
    assert_eq!(
        fs::read(destination.join("content/wrapper/game.exe")).unwrap(),
        b"generated game"
    );
    assert_eq!(
        fs::read(destination.join("content/wrapper/__MACOSX/literal")).unwrap(),
        b"kept"
    );
    assert_eq!(
        fs::read(destination.join("content/wrapper/new-saves/slot.dat")).unwrap(),
        b"abc"
    );
    assert_eq!(
        fs::read(destination.join("content/wrapper/new-saves/slot.exe")).unwrap(),
        b"abc"
    );
    assert!(destination
        .join("content/wrapper/new-saves/empty")
        .metadata()
        .unwrap()
        .is_dir());
    let receipt: Value =
        serde_json::from_slice(&fs::read(destination.join("zip-install-v1.json")).unwrap())
            .unwrap();
    assert_eq!(receipt["archive_sha256"], preview["originalGameSha256"]);
    assert_eq!(
        receipt["save_import"]["imported"]["archive_sha256"],
        preview["archive"]["archiveSha256"]
    );
    assert_eq!(
        receipt["save_import"]["imported"]["destination"],
        "wrapper/new-saves"
    );
    assert!(receipt.get("gmm_archive_v1").is_none());
    assert_eq!(receipt["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(receipt["candidates"][0]["path"], "wrapper/game.exe");
    assert!(!destination
        .join("zip-selection-v1.json")
        .try_exists()
        .unwrap());
    assert_eq!(
        fs::read_to_string(reviewed_path(&preview, "attemptPath")).unwrap(),
        format!("pairedGmmSaveOnlyReinstallV1\n{digest}\n")
    );
    assert!(!reviewed_path(&preview, "stagePath").try_exists().unwrap());
    assert_preserved(&before, &fixture.root);
    assert_eq!(
        fixture.show(&destination, 2)["kind"],
        "zipInstallationUnsupported"
    );
    assert_eq!(
        fixture.unchanged(&archive_installed_args(&destination), false, 2)["kind"],
        "zipInstallationUnsupported"
    );
    assert_eq!(
        fixture.unchanged(
            &[
                "zip-select-plan",
                "--installation",
                destination.to_str().unwrap(),
                "--candidate",
                "wrapper/game.exe"
            ],
            false,
            2
        )["kind"],
        "zipInstallationUnsupported"
    );
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipDestinationOccupied"
    );
}

#[cfg(windows)]
#[test]
fn paired_reinstall_cli_refuses_stale_sources_route_collisions_and_occupied_names() {
    for fault in [
        "gameBytes",
        "gameIdentity",
        "wrongGame",
        "backupIdentity",
        "backupBytes",
        "wrongConfirmation",
        "sameSource",
        "fullBackup",
        "corruptBackup",
        "relative",
        "gameCollision",
        "parentIdentity",
        "destination",
        "stagePath",
        "attemptPath",
        "missingGame",
    ] {
        let fixture = Fixture::new();
        generated_save_backup(&fixture);
        let destination = reinstall_destination(&fixture);
        let original = fixture.root.join("original.zip");
        write_zip(&original, &[("wrapper/game.exe", b"game")]);
        let preview = paired_review(&fixture, &original, &destination, "wrapper/saves");
        let mut chosen_game = original.clone();
        let mut relative = "wrapper/saves";
        let mut confirmation = preview["confirmationSha256"].as_str().unwrap();
        let expected = match fault {
            "gameBytes" => {
                write_zip(&original, &[("wrapper/game.exe", b"changed")]);
                "zipPlanChanged"
            }
            "wrongGame" => {
                chosen_game = fixture.root.join("other.zip");
                fs::copy(&original, &chosen_game).unwrap();
                "zipPlanChanged"
            }
            "gameIdentity" | "backupIdentity" => {
                let path = if fault == "gameIdentity" {
                    &original
                } else {
                    &fixture.source
                };
                let bytes = fs::read(path).unwrap();
                fs::rename(path, fixture.root.join("retained original.zip")).unwrap();
                fs::write(path, bytes).unwrap();
                "zipPlanChanged"
            }
            "backupBytes" => {
                gmm_zip(
                    &fixture.source,
                    1,
                    "save_only",
                    None,
                    Some("save"),
                    &[
                        ("save/", b"", None),
                        ("save/new.dat", b"abc", Some(ABC_SHA256)),
                    ],
                );
                "zipPlanChanged"
            }
            "wrongConfirmation" => {
                confirmation = ABC_SHA256;
                "zipPlanChanged"
            }
            "sameSource" => {
                chosen_game = fixture.source.clone();
                "zipArchiveRejected"
            }
            "fullBackup" => {
                generated_full_backup(&fixture, false);
                "zipArchiveRejected"
            }
            "corruptBackup" => {
                fs::write(&fixture.source, b"not archive").unwrap();
                "zipArchiveRejected"
            }
            "relative" => {
                relative = "wrapper/other";
                "zipPlanChanged"
            }
            "gameCollision" => {
                write_zip(
                    &original,
                    &[
                        ("wrapper/game.exe", b"game"),
                        ("wrapper/SAVES/already.dat", b"preserve"),
                    ],
                );
                "zipArchiveRejected"
            }
            "parentIdentity" => {
                fs::rename(&fixture.parent, fixture.root.join("retained parent")).unwrap();
                fs::create_dir(&fixture.parent).unwrap();
                "zipPlanChanged"
            }
            "missingGame" => {
                fs::rename(&original, fixture.root.join("retained original.zip")).unwrap();
                "zipSourceUnavailable"
            }
            "destination" | "stagePath" | "attemptPath" => {
                let path = reviewed_path(&preview, fault);
                let alias = path.with_file_name(
                    path.file_name()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_ascii_uppercase(),
                );
                fs::write(alias, b"occupied or partial claim").unwrap();
                "zipDestinationOccupied"
            }
            _ => unreachable!(),
        };
        let args =
            paired_reinstall_args(&fixture, &chosen_game, &destination, relative, confirmation);
        assert_eq!(
            fixture.unchanged(&args, false, 2)["kind"],
            expected,
            "{fault}"
        );
    }
}

#[cfg(windows)]
#[test]
fn paired_reinstall_cli_competing_confirmations_publish_one_child() {
    use std::process::Stdio;
    let fixture = Fixture::new();
    generated_save_backup(&fixture);
    let destination = reinstall_destination(&fixture);
    let original = fixture.root.join("original.zip");
    write_zip(&original, &[("game.exe", b"game")]);
    let preview = paired_review(&fixture, &original, &destination, "saves");
    let args = paired_reinstall_args(
        &fixture,
        &original,
        &destination,
        "saves",
        preview["confirmationSha256"].as_str().unwrap(),
    );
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
    let mut successes = 0;
    for output in [
        first.wait_with_output().unwrap(),
        second.wait_with_output().unwrap(),
    ] {
        if output.status.success() {
            assert_eq!(response(output, 0)["assessment"], "reinstalledAndReopened");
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
    assert_eq!(
        fs::read(destination.join("content/saves/slot.dat")).unwrap(),
        b"abc"
    );
    assert_eq!(
        fs::read(destination.join("archive.zip")).unwrap(),
        fs::read(&original).unwrap()
    );
    assert_eq!(
        fs::read(destination.join("save-archive.zip")).unwrap(),
        fs::read(&fixture.source).unwrap()
    );
    assert_preserved(&before, &fixture.root);
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipDestinationOccupied"
    );
}

fn archive_choice_plan_args<'a>(child: &'a Path, candidate: &'a str) -> [&'a str; 5] {
    [
        "zip-archive-select-plan",
        "--installation",
        child.to_str().unwrap(),
        "--candidate",
        candidate,
    ]
}

fn archive_choice_args<'a>(child: &'a Path, candidate: &'a str, digest: &'a str) -> [&'a str; 7] {
    [
        "zip-archive-select",
        "--installation",
        child.to_str().unwrap(),
        "--candidate",
        candidate,
        "--confirm-plan",
        digest,
    ]
}

#[test]
fn archive_choice_commands_require_explicit_candidate_confirmation_and_no_profile() {
    let fixture = Fixture::new();
    let child = reinstall_destination(&fixture);
    let plan = archive_choice_plan_args(&child, "game.exe");
    let apply = archive_choice_args(&child, "game.exe", ABC_SHA256);
    for args in [
        &plan[..3],
        &apply[..5],
        &archive_choice_args(&child, "game.exe", "bad")[..],
    ] {
        assert_eq!(fixture.unchanged(args, false, 1)["kind"], "other");
    }
    for args in [&plan[..], &apply[..]] {
        assert_eq!(fixture.unchanged(args, true, 1)["kind"], "other");
        for flag in ["--confirm", "--dry-run", "--allow-attention"] {
            let mut invalid = args.to_vec();
            invalid.push(flag);
            assert_eq!(fixture.unchanged(&invalid, false, 1)["kind"], "other");
        }
    }
}

#[cfg(not(windows))]
#[test]
fn archive_choice_commands_refuse_unsupported_platform_without_profile() {
    let fixture = Fixture::new();
    let child = reinstall_destination(&fixture);
    for args in [
        &archive_choice_plan_args(&child, "game.exe")[..],
        &archive_choice_args(&child, "game.exe", ABC_SHA256)[..],
    ] {
        assert_eq!(
            fixture.unchanged(args, false, 2)["kind"],
            "unsupportedPlatform"
        );
    }
}

#[cfg(windows)]
#[test]
fn archive_choice_cli_records_only_explicit_eligible_choice_and_preserves_restore() {
    for sole in [true, false] {
        let fixture = Fixture::new();
        let child = reinstall_destination(&fixture);
        if sole {
            gmm_zip(
                &fixture.source,
                1,
                "game_and_save",
                Some("game"),
                Some("game/saves"),
                &[
                    ("game/", b"", None),
                    ("game/game.exe", b"abc", Some(ABC_SHA256)),
                    ("game/saves/", b"", None),
                    ("game/saves/slot.exe", b"abc", Some(ABC_SHA256)),
                ],
            );
        } else {
            generated_full_backup(&fixture, true);
        }
        let external = fixture.root.join("untouched-external.dat");
        fs::write(&external, b"keep external").unwrap();
        restore_for_archive_view(&fixture, &child);
        let view = fixture.unchanged(&archive_installed_args(&child), false, 0);
        assert_eq!(view["selected"], Value::Null);
        assert_eq!(
            view["candidates"].as_array().unwrap().len(),
            if sole { 1 } else { 2 }
        );
        let candidate = if sole { "game.exe" } else { "wrapper/b.exe" };
        let plan = fixture.unchanged(&archive_choice_plan_args(&child, candidate), false, 0);
        assert_eq!(plan["scope"], "fullGmmArchiveInitialSelectionV1");
        assert_eq!(plan["candidate"], candidate);
        assert_eq!(plan["readOnly"], true);
        assert_eq!(plan["requiresConfirmation"], true);
        assert_eq!(plan["playSupported"], false);
        assert_eq!(plan["removalAuthority"], false);
        let digest = plan["confirmationSha256"].as_str().unwrap();
        assert_eq!(
            fixture.unchanged(
                &archive_choice_args(&child, candidate, ABC_SHA256),
                false,
                2
            )["kind"],
            "zipPlanChanged"
        );
        let before = snapshot(&fixture.root);
        let result = response(
            fixture
                .command(&archive_choice_args(&child, candidate, digest), false)
                .output()
                .unwrap(),
            0,
        );
        assert_eq!(result["assessment"], "archiveSelectionVerified");
        assert_eq!(result["selected"], candidate);
        assert_eq!(result["selectionState"], "recorded");
        assert_eq!(result["selectionSupported"], false);
        assert_eq!(result["readOnly"], false);
        assert_eq!(result["playSupported"], false);
        assert_eq!(result["removalAuthority"], false);
        assert_eq!(result["actionable"], false);
        assert_preserved(&before, &fixture.root);
        assert_eq!(snapshot(&fixture.root).len(), before.len() + 1);
        assert!(child
            .join("zip-archive-selection-v1.json")
            .metadata()
            .unwrap()
            .is_file());
        assert!(!child.join("zip-selection-v1.json").try_exists().unwrap());
        let observed = fixture.unchanged(&archive_installed_args(&child), false, 0);
        assert_eq!(observed["selected"], candidate);
        assert_eq!(observed["readOnly"], true);
        assert_eq!(
            fixture.unchanged(&archive_choice_plan_args(&child, candidate), false, 2)["kind"],
            "zipSelectionOccupied"
        );
        assert_eq!(
            fixture.unchanged(&archive_choice_args(&child, candidate, digest), false, 2)["kind"],
            "zipSelectionOccupied"
        );
        assert_eq!(
            fixture.show(&child, 2)["kind"],
            "zipInstallationUnsupported"
        );
        assert_eq!(
            fixture.unchanged(
                &[
                    "zip-select-plan",
                    "--installation",
                    child.to_str().unwrap(),
                    "--candidate",
                    candidate
                ],
                false,
                2
            )["kind"],
            "zipInstallationUnsupported"
        );
        if sole {
            let marker = child.join("zip-archive-selection-v1.json");
            let mut record: Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
            record["candidate"]["path"] = json!("saves/slot.exe");
            fs::write(&marker, serde_json::to_vec(&record).unwrap()).unwrap();
            assert_eq!(
                fixture.unchanged(&archive_installed_args(&child), false, 2)["kind"],
                "zipReceiptStale"
            );
            assert_eq!(
                fixture.unchanged(
                    &archive_choice_plan_args(&child, "saves/slot.exe"),
                    false,
                    2
                )["kind"],
                "zipReceiptStale"
            );
            fs::write(&marker, b"{").unwrap();
            assert_eq!(
                fixture.unchanged(&archive_choice_args(&child, candidate, digest), false, 2)
                    ["kind"],
                "zipReceiptMalformed"
            );
            assert_preserved(&before, &fixture.root);
        }
    }
}

#[cfg(windows)]
#[test]
fn archive_choice_cli_rejects_save_fallback_stale_bytes_and_occupied_alias() {
    for fault in [
        "saveOnlyExe",
        "staleNonExeIdentity",
        "changedPayload",
        "occupiedAlias",
    ] {
        let fixture = Fixture::new();
        let child = reinstall_destination(&fixture);
        if fault == "saveOnlyExe" {
            gmm_zip(
                &fixture.source,
                1,
                "game_and_save",
                Some("game"),
                Some("game/saves"),
                &[
                    ("game/", b"", None),
                    ("game/saves/", b"", None),
                    ("game/saves/slot.exe", b"abc", Some(ABC_SHA256)),
                ],
            );
        } else {
            generated_full_backup(&fixture, true);
        }
        restore_for_archive_view(&fixture, &child);
        if fault == "saveOnlyExe" {
            assert_eq!(
                fixture.unchanged(&archive_installed_args(&child), false, 0)["selected"],
                Value::Null
            );
            for candidate in [
                "saves/slot.exe",
                "SAVES/slot.exe",
                "saves/../saves/slot.exe",
            ] {
                assert_eq!(
                    fixture.unchanged(&archive_choice_plan_args(&child, candidate), false, 2)
                        ["kind"],
                    "zipReceiptStale"
                );
                assert_eq!(
                    fixture.unchanged(
                        &archive_choice_args(&child, candidate, ABC_SHA256),
                        false,
                        2
                    )["kind"],
                    "zipReceiptStale"
                );
            }
            continue;
        }
        let candidate = "wrapper/a.exe";
        let plan = fixture.unchanged(&archive_choice_plan_args(&child, candidate), false, 0);
        let digest = plan["confirmationSha256"].as_str().unwrap();
        let expected = match fault {
            "staleNonExeIdentity" => {
                let data = child.join("content/wrapper/desktop.ini");
                let bytes = fs::read(&data).unwrap();
                fs::rename(&data, fixture.root.join("retained-original-data")).unwrap();
                fs::write(&data, bytes).unwrap();
                // The literal archive view can still match; the review binds current native identity.
                assert_eq!(
                    fixture.unchanged(&archive_installed_args(&child), false, 0)["payloadVerified"],
                    true
                );
                "zipPlanChanged"
            }
            "changedPayload" => {
                fs::write(child.join("content/wrapper/saves/slot.dat"), b"changed").unwrap();
                "zipReceiptStale"
            }
            "occupiedAlias" => {
                fs::write(
                    child.join("ZIP-ARCHIVE-SELECTION-V1.JSON"),
                    b"keep occupied alias",
                )
                .unwrap();
                "zipReceiptStale"
            }
            _ => unreachable!(),
        };
        assert_eq!(
            fixture.unchanged(&archive_choice_args(&child, candidate, digest), false, 2)["kind"],
            expected
        );
    }
}

#[cfg(windows)]
#[test]
fn archive_choice_cli_competing_confirmations_create_at_most_one_record() {
    let fixture = Fixture::new();
    let child = reinstall_destination(&fixture);
    generated_full_backup(&fixture, true);
    restore_for_archive_view(&fixture, &child);
    let before = snapshot(&fixture.root);
    let mut processes = Vec::new();
    for candidate in ["wrapper/a.exe", "wrapper/b.exe"] {
        let plan = fixture.unchanged(&archive_choice_plan_args(&child, candidate), false, 0);
        processes.push((candidate, plan));
    }
    let children: Vec<_> = processes
        .iter()
        .map(|(candidate, plan)| {
            fixture
                .command(
                    &archive_choice_args(
                        &child,
                        candidate,
                        plan["confirmationSha256"].as_str().unwrap(),
                    ),
                    false,
                )
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut successes = Vec::new();
    for child in children {
        let result = child.wait_with_output().unwrap();
        if result.status.success() {
            successes.push(response(result, 0)["selected"].clone());
        } else {
            let error = response(result, 2);
            assert!(
                matches!(
                    error["kind"].as_str().unwrap(),
                    "zipSelectionOccupied"
                        | "zipSelectionUncertain"
                        | "zipReceiptStale"
                        | "zipReceiptUnreadable"
                ),
                "{error}"
            );
        }
    }
    assert_eq!(successes.len(), 1);
    assert_eq!(
        fixture.unchanged(&archive_installed_args(&child), false, 0)["selected"],
        successes[0]
    );
    assert_preserved(&before, &fixture.root);
    assert_eq!(snapshot(&fixture.root).len(), before.len() + 1);
}

fn paired_installed_args(child: &Path) -> [&str; 3] {
    [
        "zip-paired-installed-show",
        "--installation",
        child.to_str().unwrap(),
    ]
}

#[test]
fn paired_installed_show_requires_exact_child_and_no_mutation_options() {
    let fixture = Fixture::new();
    let child = reinstall_destination(&fixture);
    let args = paired_installed_args(&child);
    assert_eq!(fixture.unchanged(&args[..1], false, 1)["kind"], "other");
    assert_eq!(fixture.unchanged(&args, true, 1)["kind"], "other");
    for extra in [
        vec!["--archive", "other.zip"],
        vec!["--game-archive", "other.zip"],
        vec!["--save-destination", "other"],
        vec!["--candidate", "game.exe"],
        vec!["--confirm-plan", ABC_SHA256],
        vec!["--confirm"],
        vec!["--dry-run"],
        vec!["--allow-attention"],
        vec!["--installation", child.to_str().unwrap()],
    ] {
        let mut command = args.to_vec();
        command.extend(extra);
        assert_eq!(fixture.unchanged(&command, false, 1)["kind"], "other");
    }
}

#[cfg(not(windows))]
#[test]
fn paired_installed_show_refuses_unsupported_platform_without_profile() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture.unchanged(
            &paired_installed_args(&reinstall_destination(&fixture)),
            false,
            2,
        )["kind"],
        "unsupportedPlatform"
    );
}

#[cfg(windows)]
fn restore_for_paired_view(
    fixture: &Fixture,
    game_entries: &[(&str, &[u8])],
) -> (PathBuf, PathBuf, Value) {
    let destination = reinstall_destination(fixture);
    let original = fixture.root.join("original game.zip");
    write_zip(&original, game_entries);
    gmm_zip(
        &fixture.source,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", b"", None),
            ("save/deep/", b"", None),
            ("save/deep/slot.EXE", b"abc", Some(ABC_SHA256)),
            ("save/empty/", b"", None),
            ("save/slot.dat", b"abc", Some(ABC_SHA256)),
        ],
    );
    fs::write(fixture.root.join("external.dat"), b"preserve external").unwrap();
    fs::write(
        fixture.parent.join("old-backup.zip"),
        b"preserve old backup",
    )
    .unwrap();
    let relative = "wrapper/SaveRoot/new";
    let preview = paired_review(fixture, &original, &destination, relative);
    let args = paired_reinstall_args(
        fixture,
        &original,
        &destination,
        relative,
        preview["confirmationSha256"].as_str().unwrap(),
    );
    let before = snapshot(&fixture.root);
    let restored = response(fixture.command(&args, false).output().unwrap(), 0);
    assert_eq!(restored["scope"], "pairedGmmSaveOnlyReinstallV1");
    assert_eq!(restored["contentFiles"], preview["contentFiles"]);
    assert_eq!(
        restored["contentDirectories"],
        preview["contentDirectories"]
    );
    assert_preserved(&before, &fixture.root);
    (destination, original, preview)
}

#[cfg(windows)]
#[test]
fn paired_installed_show_verifies_both_copies_and_literal_inventory_without_selection() {
    for program in ["wrapper/SaveRoot/new-other/game.EXE", "wrapper/data.dat"] {
        let fixture = Fixture::new();
        let (child, original, preview) = restore_for_paired_view(
            &fixture,
            &[
                (program, b"generated game"),
                ("wrapper/__MACOSX/literal", b"kept"),
            ],
        );
        let receipt: Value =
            serde_json::from_slice(&fs::read(child.join("zip-install-v1.json")).unwrap()).unwrap();
        let eligible = if program.ends_with(".EXE") {
            assert_eq!(receipt["preselected"], program);
            json!([program])
        } else {
            assert!(receipt["preselected"].is_null());
            json!([])
        };
        assert_eq!(
            fs::read(child.join("archive.zip")).unwrap(),
            fs::read(&original).unwrap()
        );
        assert_eq!(
            fs::read(child.join("save-archive.zip")).unwrap(),
            fs::read(&fixture.source).unwrap()
        );

        let view = fixture.unchanged(&paired_installed_args(&child), false, 0);
        assert_eq!(view["scope"], "pairedGmmSaveOnlyReinstallV1");
        assert_eq!(view["assessment"], "pairedInstallationVerified");
        assert_eq!(view["installation"], json!(child));
        assert_eq!(view["recordedGameSourcePath"], receipt["source_path"]);
        assert_eq!(
            view["recordedSaveSourcePath"],
            receipt["save_import"]["imported"]["source_path"]
        );
        assert_eq!(
            view["retainedGameArchivePath"],
            json!(child.join("archive.zip"))
        );
        assert_eq!(
            view["retainedSaveArchivePath"],
            json!(child.join("save-archive.zip"))
        );
        assert_eq!(view["originalGameSha256"], preview["originalGameSha256"]);
        assert_eq!(
            view["saveArchiveSha256"],
            preview["archive"]["archiveSha256"]
        );
        assert_eq!(view["manifestVersion"], 1);
        assert_eq!(view["saveDestinationRelative"], "wrapper/SaveRoot/new");
        assert_eq!(view["contentFiles"], preview["contentFiles"]);
        assert_eq!(view["contentDirectories"], preview["contentDirectories"]);
        let mut game_files = ["wrapper/__MACOSX/literal", program];
        game_files.sort_unstable();
        assert_eq!(view["gameFiles"], json!(game_files));
        assert_eq!(
            view["importedSaveFiles"],
            json!([
                "wrapper/SaveRoot/new/deep/slot.EXE",
                "wrapper/SaveRoot/new/slot.dat"
            ])
        );
        assert_eq!(view["candidates"], eligible);
        assert_eq!(
            view["excludedSaveCandidates"],
            json!(["wrapper/SaveRoot/new/deep/slot.EXE"])
        );
        assert!(view["selected"].is_null());
        assert_eq!(view["selectionState"], "unset");
        assert_eq!(view["selectionSupported"], program.ends_with(".EXE"));
        for key in [
            "readOnly",
            "payloadVerified",
            "receiptReopened",
            "attemptMatched",
        ] {
            assert_eq!(view[key], true, "{key}");
        }
        for key in [
            "historicalIdentityVerified",
            "actionable",
            "playSupported",
            "replayAuthority",
            "restoreAuthority",
            "removalAuthority",
        ] {
            assert_eq!(view[key], false, "{key}");
        }
        for key in ["compatibility", "saveOrigin", "currentSaveState"] {
            assert_eq!(view[key], "unknown", "{key}");
        }
        for key in ["sessionState", "completionEvidence", "originalSourceState"] {
            assert_eq!(view[key], "notAssessed", "{key}");
        }
        assert_eq!(view["externalSaveAccess"], "notAccessed");
        assert_eq!(
            fixture.show(&child, 2)["kind"],
            "zipInstallationUnsupported"
        );
        assert_eq!(
            fixture.unchanged(&archive_installed_args(&child), false, 2)["kind"],
            "zipInstallationUnsupported"
        );
        for command in ["zip-select-plan", "zip-archive-select-plan"] {
            assert_eq!(
                fixture.unchanged(
                    &[
                        command,
                        "--installation",
                        child.to_str().unwrap(),
                        "--candidate",
                        "wrapper/SaveRoot/new/deep/slot.EXE",
                    ],
                    false,
                    2
                )["kind"],
                "zipInstallationUnsupported"
            );
        }
        // Source paths are recorded descriptions. The same result must come
        // only from the retained copies, even after both originals are moved.
        fs::rename(&original, fixture.root.join("retained original.zip")).unwrap();
        fs::rename(&fixture.source, fixture.root.join("retained save.zip")).unwrap();
        assert_eq!(
            fixture.unchanged(&paired_installed_args(&child), false, 0),
            view
        );
    }
}

#[cfg(windows)]
#[test]
fn paired_installed_show_refuses_changed_copies_receipt_payload_and_claim_without_writes() {
    for fault in [
        "missingGame",
        "missingSave",
        "substitutedGame",
        "substitutedSave",
        "swappedCopies",
        "gameAlias",
        "saveAlias",
        "receipt",
        "receiptSchema",
        "receiptSource",
        "unsafeDestination",
        "forgedSaveSelection",
        "missingReceipt",
        "gamePayload",
        "savePayload",
        "extraPayload",
        "missingPayload",
        "candidateIdentity",
        "attempt",
        "missingAttempt",
        "remainingStage",
        "selection",
    ] {
        let fixture = Fixture::new();
        let (child, original, preview) =
            restore_for_paired_view(&fixture, &[("wrapper/game.exe", b"game")]);
        let game_copy = child.join("archive.zip");
        let save_copy = child.join("save-archive.zip");
        let receipt = child.join("zip-install-v1.json");
        let content = child.join("content");
        let original_before = fs::read(&original).unwrap();
        let save_before = fs::read(&fixture.source).unwrap();
        let expected = match fault {
            "missingGame" | "missingSave" => {
                let copy = if fault == "missingGame" {
                    &game_copy
                } else {
                    &save_copy
                };
                fs::rename(copy, fixture.root.join("retained copy.zip")).unwrap();
                "zipReceiptStale"
            }
            "substitutedGame" => {
                let substitute = fixture.root.join("other game.zip");
                write_zip(&substitute, &[("wrapper/game.exe", b"different game")]);
                fs::write(&game_copy, fs::read(substitute).unwrap()).unwrap();
                "zipReceiptStale"
            }
            "substitutedSave" => {
                let other = Fixture::new();
                generated_save_backup(&other);
                fs::write(&save_copy, fs::read(&other.source).unwrap()).unwrap();
                "zipReceiptStale"
            }
            "swappedCopies" => {
                fs::write(&game_copy, &save_before).unwrap();
                fs::write(&save_copy, &original_before).unwrap();
                "zipReceiptStale"
            }
            "gameAlias" | "saveAlias" => {
                let copy = if fault == "gameAlias" {
                    &game_copy
                } else {
                    &save_copy
                };
                let retained = fixture.root.join("retained aliased copy.zip");
                fs::rename(copy, &retained).unwrap();
                fs::hard_link(&retained, copy).unwrap();
                "zipReceiptUnreadable"
            }
            "receipt" => {
                fs::write(&receipt, b"invalid JSON").unwrap();
                "zipReceiptMalformed"
            }
            "receiptSchema" => {
                let bytes = fs::read(&receipt).unwrap();
                let mut value: Value = serde_json::from_slice(&bytes).unwrap();
                value["unexpected"] = json!(true);
                fs::write(&receipt, serde_json::to_vec(&value).unwrap()).unwrap();
                "zipReceiptMalformed"
            }
            "receiptSource" | "unsafeDestination" | "forgedSaveSelection" => {
                // Preserve writer field order using a single textual replacement.
                let value = fs::read_to_string(&receipt).unwrap();
                let (from, to, kind) = match fault {
                    "receiptSource" => {
                        ("original game.zip", "different name.zip", "zipReceiptStale")
                    }
                    "unsafeDestination" => {
                        ("wrapper/SaveRoot/new", "../outside", "zipReceiptMalformed")
                    }
                    _ => (
                        "\"preselected\":\"wrapper/game.exe\"",
                        "\"preselected\":\"wrapper/SaveRoot/new/deep/slot.EXE\"",
                        "zipReceiptStale",
                    ),
                };
                let changed = value.replace(from, to);
                assert_ne!(value, changed);
                fs::write(&receipt, changed).unwrap();
                kind
            }
            "missingReceipt" => {
                fs::rename(&receipt, fixture.root.join("retained receipt.json")).unwrap();
                "zipReceiptMissing"
            }
            "gamePayload" | "savePayload" => {
                let file = if fault == "gamePayload" {
                    "wrapper/game.exe"
                } else {
                    "wrapper/SaveRoot/new/slot.dat"
                };
                fs::write(content.join(file), b"changed").unwrap();
                "zipReceiptStale"
            }
            "extraPayload" => {
                fs::write(content.join("extra.dat"), b"extra").unwrap();
                "zipReceiptStale"
            }
            "missingPayload" => {
                fs::rename(
                    content.join("wrapper/SaveRoot/new/slot.dat"),
                    fixture.root.join("retained slot.dat"),
                )
                .unwrap();
                "zipReceiptStale"
            }
            "candidateIdentity" => {
                let path = content.join("wrapper/game.exe");
                fs::rename(&path, fixture.root.join("retained game.exe")).unwrap();
                fs::write(path, b"game").unwrap();
                "zipReceiptStale"
            }
            "attempt" => {
                fs::write(reviewed_path(&preview, "attemptPath"), b"wrong claim").unwrap();
                "zipReceiptStale"
            }
            "missingAttempt" => {
                fs::rename(
                    reviewed_path(&preview, "attemptPath"),
                    fixture.root.join("retained claim"),
                )
                .unwrap();
                "zipReceiptUnreadable"
            }
            "remainingStage" => {
                fs::create_dir(reviewed_path(&preview, "stagePath")).unwrap();
                "zipReceiptStale"
            }
            "selection" => {
                fs::write(child.join("zip-selection-v1.json"), b"unrelated record").unwrap();
                "zipReceiptStale"
            }
            _ => unreachable!(),
        };
        let error = fixture.unchanged(&paired_installed_args(&child), false, 2);
        assert_eq!(error["kind"], expected, "{fault}: {error}");
        assert_eq!(fs::read(&original).unwrap(), original_before);
        assert_eq!(fs::read(&fixture.source).unwrap(), save_before);
    }
}

#[cfg(windows)]
#[test]
fn paired_installed_show_refuses_full_plain_and_unpublished_routes() {
    let fixture = Fixture::new();
    generated_full_backup(&fixture, false);
    let child = reinstall_destination(&fixture);
    let preview = restore_for_archive_view(&fixture, &child);
    assert_eq!(
        fixture.unchanged(&paired_installed_args(&child), false, 2)["kind"],
        "zipInstallationUnsupported"
    );
    assert_eq!(
        fixture.unchanged(&archive_installed_args(&child), false, 0)["assessment"],
        "archiveInstallationVerified"
    );
    let stage = reviewed_path(&preview, "stagePath");
    fs::rename(&child, &stage).unwrap();
    assert_eq!(
        fixture.unchanged(&paired_installed_args(&stage), false, 2)["kind"],
        "zipInstallationPathRejected"
    );
    assert_eq!(
        fixture.unchanged(&paired_installed_args(&child), false, 2)["kind"],
        "zipInstallationMissing"
    );

    let fixture = Fixture::new();
    write_zip(&fixture.source, &[("game.exe", b"abc")]);
    let plan = fixture.plan(&fixture.parent, &[], 0);
    let output = response(
        fixture
            .command(
                &fixture.install_args(
                    plan["installId"].as_str().unwrap(),
                    plan["confirmationSha256"].as_str().unwrap(),
                ),
                false,
            )
            .output()
            .unwrap(),
        0,
    );
    let child = PathBuf::from(output["installation"].as_str().unwrap());
    assert_eq!(
        fixture.unchanged(&paired_installed_args(&child), false, 2)["kind"],
        "zipInstallationUnsupported"
    );
    assert_eq!(fixture.show(&child, 0)["selected"], "game.exe");
}

fn paired_choice_plan_args<'a>(child: &'a Path, candidate: &'a str) -> [&'a str; 5] {
    [
        "zip-paired-select-plan",
        "--installation",
        child.to_str().unwrap(),
        "--candidate",
        candidate,
    ]
}

fn paired_choice_args<'a>(child: &'a Path, candidate: &'a str, digest: &'a str) -> [&'a str; 7] {
    [
        "zip-paired-select",
        "--installation",
        child.to_str().unwrap(),
        "--candidate",
        candidate,
        "--confirm-plan",
        digest,
    ]
}

#[test]
fn paired_choice_commands_require_explicit_candidate_confirmation_and_no_profile() {
    let fixture = Fixture::new();
    let child = reinstall_destination(&fixture);
    let plan = paired_choice_plan_args(&child, "game.exe");
    let apply = paired_choice_args(&child, "game.exe", ABC_SHA256);
    for args in [
        &plan[..3],
        &apply[..5],
        &paired_choice_args(&child, "game.exe", "bad")[..],
    ] {
        assert_eq!(fixture.unchanged(args, false, 1)["kind"], "other");
    }
    for args in [&plan[..], &apply[..]] {
        assert_eq!(fixture.unchanged(args, true, 1)["kind"], "other");
        for flag in ["--confirm", "--dry-run", "--allow-attention"] {
            let mut invalid = args.to_vec();
            invalid.push(flag);
            assert_eq!(fixture.unchanged(&invalid, false, 1)["kind"], "other");
        }
        let mut invalid = args.to_vec();
        invalid.extend(["--game-archive", "other.zip"]);
        assert_eq!(fixture.unchanged(&invalid, false, 1)["kind"], "other");
    }
}

#[cfg(not(windows))]
#[test]
fn paired_choice_commands_refuse_unsupported_platform_without_profile() {
    let fixture = Fixture::new();
    let child = reinstall_destination(&fixture);
    assert_eq!(
        fixture.unchanged(&paired_choice_plan_args(&child, "game.exe"), false, 2)["kind"],
        "unsupportedPlatform"
    );
    assert_eq!(
        fixture.unchanged(
            &paired_choice_args(&child, "game.exe", ABC_SHA256),
            false,
            2
        )["kind"],
        "unsupportedPlatform"
    );
}

#[cfg(windows)]
#[test]
fn paired_choice_cli_records_explicit_eligible_path_and_preserves_both_archives() {
    let candidate = "wrapper/SaveRoot/new-other/game.EXE";
    for multiple in [false, true] {
        let fixture = Fixture::new();
        let mut entries: Vec<(&str, &[u8])> = vec![
            (candidate, b"generated game"),
            ("wrapper/data.dat", b"data"),
        ];
        if multiple {
            entries.push(("wrapper/other.exe", b"other inert candidate"));
        }
        let (child, _, preview) = restore_for_paired_view(&fixture, &entries);
        let receipt: Value =
            serde_json::from_slice(&fs::read(child.join("zip-install-v1.json")).unwrap()).unwrap();
        if multiple {
            assert!(receipt["preselected"].is_null());
        } else {
            assert_eq!(receipt["preselected"], candidate);
        }
        let before = snapshot(&fixture.root);
        let view = fixture.unchanged(&paired_installed_args(&child), false, 0);
        assert_eq!(view["selected"], Value::Null);
        assert_eq!(view["selectionState"], "unset");
        assert_eq!(view["selectionSupported"], true);
        let plan = fixture.unchanged(&paired_choice_plan_args(&child, candidate), false, 0);
        assert_eq!(plan["scope"], "pairedGmmSaveOnlyInitialSelectionV1");
        assert_eq!(plan["assessment"], "pairedInitialSelectionAvailable");
        assert_eq!(plan["candidates"], view["candidates"]);
        assert_eq!(plan["candidate"], candidate);
        assert_eq!(plan["selected"], Value::Null);
        assert_eq!(plan["requiresConfirmation"], true);
        assert_eq!(plan["readOnly"], true);
        assert_eq!(plan["receiptReopened"], true);
        assert_eq!(plan["payloadVerified"], true);
        assert_eq!(plan["attemptMatched"], true);
        assert_eq!(plan["originalGameSha256"], preview["originalGameSha256"]);
        assert_eq!(
            plan["saveArchiveSha256"],
            preview["archive"]["archiveSha256"]
        );
        let marker = child.join("zip-paired-selection-v1.json");
        assert_eq!(plan["selectionPath"], json!(marker));
        assert!(!marker.try_exists().unwrap());
        let digest = plan["confirmationSha256"].as_str().unwrap();
        assert_eq!(
            fixture.unchanged(&paired_choice_args(&child, candidate, ABC_SHA256), false, 2)["kind"],
            "zipPlanChanged"
        );
        if multiple {
            assert_eq!(
                fixture.unchanged(
                    &paired_choice_args(&child, "wrapper/other.exe", digest),
                    false,
                    2
                )["kind"],
                "zipPlanChanged"
            );
        }
        assert_eq!(snapshot(&fixture.root), before);
        let selected = response(
            fixture
                .command(&paired_choice_args(&child, candidate, digest), false)
                .output()
                .unwrap(),
            0,
        );
        assert_eq!(selected["assessment"], "pairedSelectionVerified");
        assert_eq!(selected["selected"], candidate);
        assert_eq!(selected["selectionState"], "recorded");
        assert_eq!(selected["selectionSupported"], false);
        assert_eq!(selected["readOnly"], false);
        for key in [
            "playSupported",
            "replayAuthority",
            "restoreAuthority",
            "removalAuthority",
            "actionable",
            "historicalIdentityVerified",
        ] {
            assert_eq!(selected[key], false, "{key}");
        }
        assert_eq!(selected["externalSaveAccess"], "notAccessed");
        let record: Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        assert_eq!(record["scope"], "pairedGmmSaveOnlyInitialSelectionV1");
        assert_eq!(record["candidate"]["path"], candidate);
        assert_eq!(record["confirmation_sha256"], digest);
        assert_eq!(
            record["candidate"],
            receipt["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["path"] == candidate)
                .unwrap()
                .clone()
        );
        let reopened = fixture.unchanged(&paired_installed_args(&child), false, 0);
        assert_eq!(reopened["selected"], candidate);
        assert_eq!(reopened["selectionState"], "recorded");
        assert_eq!(reopened["selectionSupported"], false);
        assert_eq!(reopened["readOnly"], true);
        assert_eq!(reopened["candidates"], view["candidates"]);
        assert_eq!(
            reopened["excludedSaveCandidates"],
            view["excludedSaveCandidates"]
        );
        assert_eq!(
            fixture.unchanged(&paired_choice_plan_args(&child, candidate), false, 2)["kind"],
            "zipSelectionOccupied"
        );
        assert_eq!(
            fixture.unchanged(&paired_choice_args(&child, candidate, digest), false, 2)["kind"],
            "zipSelectionOccupied"
        );
        assert_eq!(
            fixture.unchanged(&archive_choice_plan_args(&child, candidate), false, 2)["kind"],
            "zipInstallationUnsupported"
        );
        assert_eq!(
            fixture.show(&child, 2)["kind"],
            "zipInstallationUnsupported"
        );
        assert!(!child.join("zip-selection-v1.json").try_exists().unwrap());
        assert!(!child
            .join("zip-archive-selection-v1.json")
            .try_exists()
            .unwrap());
        assert_preserved(&before, &fixture.root);
        assert_eq!(snapshot(&fixture.root).len(), before.len() + 1);
        // A stored choice cannot be edited into a save-subtree choice.
        let mut forged = record;
        forged["candidate"]["path"] = json!("wrapper/SaveRoot/new/deep/slot.EXE");
        fs::write(&marker, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert_eq!(
            fixture.unchanged(&paired_installed_args(&child), false, 2)["kind"],
            "zipReceiptStale"
        );
        assert_eq!(
            fixture.unchanged(&paired_choice_args(&child, candidate, digest), false, 2)["kind"],
            "zipReceiptStale"
        );
    }
}

#[cfg(windows)]
#[test]
fn paired_choice_cli_refuses_save_subtree_stale_evidence_and_occupied_records() {
    let candidate = "wrapper/game.exe";
    for fault in [
        "saveOnlyExe",
        "saveCandidates",
        "gameCopy",
        "saveCopy",
        "receipt",
        "changedSavePayload",
        "changedGamePayload",
        "sameBytePayloadIdentity",
        "extraPayload",
        "attempt",
        "remainingStage",
        "occupiedAlias",
        "occupiedMalformed",
        "ordinaryMarker",
        "fullMarker",
    ] {
        let fixture = Fixture::new();
        let program = if fault == "saveOnlyExe" {
            "wrapper/data.dat"
        } else {
            candidate
        };
        let (child, _, preview) = restore_for_paired_view(
            &fixture,
            &[(program, b"game"), ("wrapper/notes.dat", b"notes")],
        );
        let marker = child.join("zip-paired-selection-v1.json");
        let view = fixture.unchanged(&paired_installed_args(&child), false, 0);
        if fault == "saveOnlyExe" || fault == "saveCandidates" {
            if fault == "saveOnlyExe" {
                assert_eq!(view["candidates"], json!([]));
                assert_eq!(view["selectionSupported"], false);
            }
            for path in [
                "wrapper/SaveRoot/new/deep/slot.EXE",
                "wrapper/SAVEROOT/NEW/DEEP/SLOT.EXE",
                "wrapper/SaveRoot/new/../new/deep/slot.EXE",
            ] {
                assert_eq!(
                    fixture.unchanged(&paired_choice_plan_args(&child, path), false, 2)["kind"],
                    "zipReceiptStale"
                );
                assert_eq!(
                    fixture.unchanged(&paired_choice_args(&child, path, ABC_SHA256), false, 2)
                        ["kind"],
                    "zipReceiptStale"
                );
            }
            assert!(!marker.try_exists().unwrap());
            continue;
        }
        let plan = fixture.unchanged(&paired_choice_plan_args(&child, candidate), false, 0);
        let digest = plan["confirmationSha256"].as_str().unwrap();
        let expected = match fault {
            "gameCopy" | "saveCopy" => {
                let name = if fault == "gameCopy" {
                    "archive.zip"
                } else {
                    "save-archive.zip"
                };
                fs::write(child.join(name), b"changed archive bytes").unwrap();
                "zipReceiptStale"
            }
            "receipt" => {
                fs::write(child.join("zip-install-v1.json"), b"invalid JSON").unwrap();
                "zipReceiptMalformed"
            }
            "changedSavePayload" | "changedGamePayload" => {
                let path = if fault == "changedSavePayload" {
                    "content/wrapper/SaveRoot/new/slot.dat"
                } else {
                    "content/wrapper/game.exe"
                };
                fs::write(child.join(path), b"changed payload").unwrap();
                "zipReceiptStale"
            }
            "sameBytePayloadIdentity" => {
                let data = child.join("content/wrapper/notes.dat");
                fs::rename(&data, fixture.root.join("retained notes.dat")).unwrap();
                fs::write(&data, b"notes").unwrap();
                assert_eq!(
                    fixture.unchanged(&paired_installed_args(&child), false, 0)["payloadVerified"],
                    true
                );
                "zipPlanChanged"
            }
            "extraPayload" => {
                fs::write(child.join("content/extra.dat"), b"extra").unwrap();
                "zipReceiptStale"
            }
            "attempt" => {
                fs::write(reviewed_path(&preview, "attemptPath"), b"wrong attempt").unwrap();
                "zipReceiptStale"
            }
            "remainingStage" => {
                fs::create_dir(reviewed_path(&preview, "stagePath")).unwrap();
                "zipReceiptStale"
            }
            "occupiedAlias" => {
                fs::write(
                    child.join("ZIP-PAIRED-SELECTION-V1.JSON"),
                    b"preserve alias",
                )
                .unwrap();
                "zipReceiptStale"
            }
            "occupiedMalformed" => {
                fs::write(&marker, b"{").unwrap();
                // A plain inherited DACL may itself be refused; never create
                // another record or succeed on an uncertain occupied name.
                let error =
                    fixture.unchanged(&paired_choice_args(&child, candidate, digest), false, 2);
                assert!(matches!(
                    error["kind"].as_str().unwrap(),
                    "zipReceiptMalformed" | "zipReceiptUnreadable"
                ));
                continue;
            }
            "ordinaryMarker" | "fullMarker" => {
                let name = if fault == "ordinaryMarker" {
                    "zip-selection-v1.json"
                } else {
                    "zip-archive-selection-v1.json"
                };
                fs::write(child.join(name), b"preserve wrong marker").unwrap();
                "zipReceiptStale"
            }
            _ => unreachable!(),
        };
        let error = fixture.unchanged(&paired_choice_args(&child, candidate, digest), false, 2);
        assert_eq!(error["kind"], expected, "{fault}: {error}");
        if fault == "occupiedAlias" {
            assert_eq!(
                fs::read(child.join("ZIP-PAIRED-SELECTION-V1.JSON")).unwrap(),
                b"preserve alias"
            );
        } else {
            assert!(!marker.try_exists().unwrap());
        }
    }
}

#[cfg(windows)]
#[test]
fn paired_choice_cli_refuses_full_and_plain_installations() {
    let fixture = Fixture::new();
    generated_full_backup(&fixture, true);
    let full = reinstall_destination(&fixture);
    restore_for_archive_view(&fixture, &full);
    for args in [
        &paired_choice_plan_args(&full, "wrapper/a.exe")[..],
        &paired_choice_args(&full, "wrapper/a.exe", ABC_SHA256)[..],
    ] {
        assert_eq!(
            fixture.unchanged(args, false, 2)["kind"],
            "zipInstallationUnsupported"
        );
    }
    assert_eq!(
        fixture.unchanged(&archive_choice_plan_args(&full, "wrapper/a.exe"), false, 0)
            ["assessment"],
        "archiveInitialSelectionAvailable"
    );

    let fixture = Fixture::new();
    write_zip(&fixture.source, &[("game.exe", b"abc")]);
    let plain_plan = fixture.plan(&fixture.parent, &[], 0);
    let installed = response(
        fixture
            .command(
                &fixture.install_args(
                    plain_plan["installId"].as_str().unwrap(),
                    plain_plan["confirmationSha256"].as_str().unwrap(),
                ),
                false,
            )
            .output()
            .unwrap(),
        0,
    );
    let child = PathBuf::from(installed["installation"].as_str().unwrap());
    for args in [
        &paired_choice_plan_args(&child, "game.exe")[..],
        &paired_choice_args(&child, "game.exe", ABC_SHA256)[..],
    ] {
        assert_eq!(
            fixture.unchanged(args, false, 2)["kind"],
            "zipInstallationUnsupported"
        );
    }
    assert_eq!(fixture.show(&child, 0)["selected"], "game.exe");
}

#[cfg(windows)]
#[test]
fn paired_choice_cli_competing_confirmations_create_at_most_one_record() {
    let fixture = Fixture::new();
    let (child, _, _) = restore_for_paired_view(
        &fixture,
        &[("wrapper/a.exe", b"inert a"), ("wrapper/b.exe", b"inert b")],
    );
    let before = snapshot(&fixture.root);
    let plans: Vec<_> = ["wrapper/a.exe", "wrapper/b.exe"]
        .into_iter()
        .map(|candidate| {
            (
                candidate,
                fixture.unchanged(&paired_choice_plan_args(&child, candidate), false, 0),
            )
        })
        .collect();
    let children: Vec<_> = plans
        .iter()
        .map(|(candidate, plan)| {
            fixture
                .command(
                    &paired_choice_args(
                        &child,
                        candidate,
                        plan["confirmationSha256"].as_str().unwrap(),
                    ),
                    false,
                )
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut successes = Vec::new();
    for process in children {
        let output = process.wait_with_output().unwrap();
        if output.status.success() {
            successes.push(response(output, 0)["selected"].clone());
        } else {
            let error = response(output, 2);
            assert!(
                matches!(
                    error["kind"].as_str().unwrap(),
                    "zipSelectionOccupied"
                        | "zipSelectionUncertain"
                        | "zipReceiptStale"
                        | "zipReceiptUnreadable"
                ),
                "{error}"
            );
        }
    }
    assert_eq!(successes.len(), 1);
    assert_eq!(
        fixture.unchanged(&paired_installed_args(&child), false, 0)["selected"],
        successes[0]
    );
    assert_preserved(&before, &fixture.root);
    assert_eq!(snapshot(&fixture.root).len(), before.len() + 1);
}

fn save_collision_args<'a>(
    backup: &'a Path,
    digest: &'a str,
    installation: &'a Path,
    destination: &'a str,
) -> [&'a str; 9] {
    [
        "zip-paired-save-collisions",
        "--archive",
        backup.to_str().unwrap(),
        "--expected-sha256",
        digest,
        "--installation",
        installation.to_str().unwrap(),
        "--save-destination",
        destination,
    ]
}

#[test]
fn paired_save_collision_requires_explicit_inputs_and_refuses_mutation_options() {
    let fixture = Fixture::new();
    let child = reinstall_destination(&fixture);
    let args = save_collision_args(&fixture.source, ABC_SHA256, &child, "saves");
    for index in [1, 3, 5, 7] {
        let mut missing = args.to_vec();
        missing.drain(index..index + 2);
        assert_eq!(fixture.unchanged(&missing, false, 1)["kind"], "other");
    }
    assert_eq!(fixture.unchanged(&args, true, 1)["kind"], "other");
    for extra in [
        vec!["--confirm"],
        vec!["--dry-run"],
        vec!["--allow-attention"],
        vec!["--confirm-plan", ABC_SHA256],
        vec!["--save-choice", "external"],
        vec!["--game-archive", "other.zip"],
        vec!["--candidate", "game.exe"],
    ] {
        let mut command = args.to_vec();
        command.extend(extra);
        assert_eq!(fixture.unchanged(&command, false, 1)["kind"], "other");
    }
}

#[cfg(not(windows))]
#[test]
fn paired_save_collision_refuses_unsupported_platform_without_profile() {
    let fixture = Fixture::new();
    let child = reinstall_destination(&fixture);
    let args = save_collision_args(&fixture.source, ABC_SHA256, &child, "saves");
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "unsupportedPlatform"
    );
}

#[cfg(windows)]
#[test]
fn paired_save_collision_observes_exact_existing_paths_without_writes() {
    let fixture = Fixture::new();
    let (child, _, _) = restore_for_paired_view(&fixture, &[("wrapper/game.exe", b"game")]);
    let backup = fixture.root.join("different verified backup.zip");
    let relative = "wrapper/SaveRoot/new";
    gmm_zip(
        &backup,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", b"", None),
            ("save/deep/", b"", None),
            ("save/deep/slot.EXE", b"abc", Some(ABC_SHA256)),
            ("save/empty/", b"", None),
            ("save/new.dat", b"abc", Some(ABC_SHA256)),
            (
                "save/slot.dat",
                b"xyz",
                Some("3608bca1e44ea6c4d268eb6db02260269892c0b42b86bbf1e77a6fa16c3c9282"),
            ),
        ],
    );
    let verified = fixture.archive_show(&backup, 0);
    let digest = verified["archiveSha256"].as_str().unwrap();
    let result = fixture.unchanged(
        &save_collision_args(&backup, digest, &child, relative),
        false,
        0,
    );
    assert_eq!(result["scope"], "pairedGmmSaveCollisionObservationV1");
    assert_eq!(result["installation"], json!(child));
    assert_eq!(result["saveDestinationRelative"], relative);
    assert_eq!(result["incomingArchiveSha256"], digest);
    let view = fixture.unchanged(&paired_installed_args(&child), false, 0);
    assert_eq!(
        result["retainedSaveArchiveSha256"],
        view["saveArchiveSha256"]
    );
    assert_eq!(result["incomingEntryCount"], 5);
    assert_eq!(
        result["observedPaths"],
        json!([
            {"incomingRelative":"deep","existingRelative":"wrapper/SaveRoot/new/deep","assessment":"existingDirectory"},
            {"incomingRelative":"deep/slot.EXE","existingRelative":"wrapper/SaveRoot/new/deep/slot.EXE","assessment":"matchingFileDigest"},
            {"incomingRelative":"empty","existingRelative":"wrapper/SaveRoot/new/empty","assessment":"existingDirectory"},
            {"incomingRelative":"slot.dat","existingRelative":"wrapper/SaveRoot/new/slot.dat","assessment":"differentFileDigest"}
        ])
    );
    assert_eq!(result["readOnly"], true);
    assert_eq!(result["incomingPayloadVerified"], true);
    assert_eq!(
        result["targetConsistency"],
        "exactPairedReceiptAndHeldPayload"
    );
    assert_eq!(result["restoreAuthority"], false);
    assert_eq!(result["overwriteSupported"], false);
    assert_eq!(result["externalSaveAccess"], "notAccessed");
    assert_eq!(result["unobservedPaths"], "notAssessedForFutureWrites");
    assert_eq!(
        result["choices"],
        json!(["keepExistingAndSkip", "chooseAnotherSupportedDestination"])
    );
    assert!(result.get("confirmationSha256").is_none());

    // Both archives remain independently verified, but their layouts disagree.
    let aliases = fixture.root.join("conflicting backup.zip");
    gmm_zip(
        &aliases,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", b"", None),
            ("save/DEEP/", b"", None),
            ("save/DEEP/other.dat", b"abc", Some(ABC_SHA256)),
            ("save/empty", b"abc", Some(ABC_SHA256)),
            ("save/slot.dat/", b"", None),
            ("save/slot.dat/child.dat", b"abc", Some(ABC_SHA256)),
        ],
    );
    let verified = fixture.archive_show(&aliases, 0);
    let result = fixture.unchanged(
        &save_collision_args(
            &aliases,
            verified["archiveSha256"].as_str().unwrap(),
            &child,
            relative,
        ),
        false,
        0,
    );
    assert_eq!(
        result["observedPaths"],
        json!([
            {"incomingRelative":"DEEP","existingRelative":"wrapper/SaveRoot/new/deep","assessment":"caseAlias"},
            {"incomingRelative":"DEEP/other.dat","existingRelative":"wrapper/SaveRoot/new/deep","assessment":"ancestorCaseAlias"},
            {"incomingRelative":"empty","existingRelative":"wrapper/SaveRoot/new/empty","assessment":"fileDirectoryConflict"},
            {"incomingRelative":"slot.dat","existingRelative":"wrapper/SaveRoot/new/slot.dat","assessment":"fileDirectoryConflict"},
            {"incomingRelative":"slot.dat/child.dat","existingRelative":"wrapper/SaveRoot/new/slot.dat","assessment":"ancestorFile"}
        ])
    );
    assert_eq!(result["restoreAuthority"], false);

    let unobserved = fixture.root.join("unobserved backup.zip");
    gmm_zip(
        &unobserved,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", b"", None),
            ("save/new.dat", b"abc", Some(ABC_SHA256)),
        ],
    );
    let verified = fixture.archive_show(&unobserved, 0);
    let result = fixture.unchanged(
        &save_collision_args(
            &unobserved,
            verified["archiveSha256"].as_str().unwrap(),
            &child,
            relative,
        ),
        false,
        0,
    );
    assert_eq!(result["observedPaths"], json!([]));
    assert_eq!(result["unobservedPaths"], "notAssessedForFutureWrites");
    assert_eq!(result["restoreAuthority"], false);
    assert_eq!(result["overwriteSupported"], false);
    assert!(result.get("confirmationSha256").is_none());
}

#[cfg(windows)]
#[test]
fn paired_save_collision_refuses_changed_or_unheld_evidence_without_writes() {
    let fixture = Fixture::new();
    let (child, original, original_review) =
        restore_for_paired_view(&fixture, &[("wrapper/game.exe", b"game")]);
    let backup = fixture.root.join("verified backup.zip");
    fs::copy(&fixture.source, &backup).unwrap();
    let checked = fixture.archive_show(&backup, 0);
    let digest = checked["archiveSha256"].as_str().unwrap();
    let relative = "wrapper/SaveRoot/new";
    let args = save_collision_args(&backup, digest, &child, relative);
    // The example consumes the same generated paired installation as the CLI
    // test, through the real native readers and its actual dispatch function.
    let older = fixture.root.join("separately reviewed older backup.zip");
    gmm_zip(
        &older,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", b"", None),
            (
                "save/slot.dat",
                b"xyz",
                Some("3608bca1e44ea6c4d268eb6db02260269892c0b42b86bbf1e77a6fa16c3c9282"),
            ),
        ],
    );
    let older_review = fixture.archive_show(&older, 0);
    let older_digest = older_review["archiveSha256"].as_str().unwrap();
    let original_digest = original_review["originalGameSha256"].as_str().unwrap();
    let sibling_id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
    let sibling = fixture.parent.join(format!("zip-install-{sibling_id}"));
    let fresh_relative = "wrapper/saves";
    let selection = [
        "--review-older",
        older.to_str().unwrap(),
        older_digest,
        original.to_str().unwrap(),
        original_digest,
        sibling.to_str().unwrap(),
        fresh_relative,
    ];
    let accept = |action: &[&str], decision: &str, requests: u32| {
        let before = snapshot(&fixture.root);
        let mut request = vec![
            backup.to_str().unwrap(),
            digest,
            child.to_str().unwrap(),
            relative,
        ];
        request.extend(action);
        let outcome = changed_save_review::run(&request).unwrap();
        let refusal =
            gmm_lib::zip_game_install::preview_save_collisions(&backup, digest, &child, relative)
                .err();
        assert_eq!(outcome["refusal"], json!(refusal));
        assert_eq!(
            outcome["pairedRequest"],
            json!({
                "archive": backup,
                "expectedSha256": digest,
                "installation": child,
                "saveDestinationRelative": relative,
            })
        );
        assert_eq!(outcome["decision"], decision);
        assert_eq!(outcome["previewRequests"], requests);
        assert_eq!(outcome["currentSaveState"], "unknown");
        assert_eq!(outcome["compatibility"], "unknown");
        assert_eq!(outcome["readOnly"], true);
        for field in [
            "actionable",
            "restoreAuthority",
            "removalAuthority",
            "destinationReserved",
        ] {
            assert_eq!(outcome[field], false);
        }
        assert!(!outcome.to_string().contains("confirmationSha256"));
        assert_eq!(before, snapshot(&fixture.root));
        if decision == "keepExistingAndSkip" {
            assert!(outcome.get("preview").is_none());
        }
        outcome
    };
    assert_eq!(
        fixture.unchanged(&args, false, 0)["restoreAuthority"],
        false
    );
    accept(&selection, "keepExistingAndSkip", 0);
    // A valid archive reached through an alternate parent spelling must refuse
    // without disclosing the underlying spelling (or any other native path).
    let alternate_backup = fixture.parent.join("alias backup.zip");
    fs::copy(&backup, &alternate_backup).unwrap();
    let alternate_parent = fixture.root.join("CHOSEN PARENT");
    let backup_alias = alternate_parent.join("alias backup.zip");
    let child_alias = alternate_parent.join(child.file_name().unwrap());
    assert_eq!(
        fs::canonicalize(&backup_alias).unwrap(),
        fs::canonicalize(&alternate_backup).unwrap()
    );
    assert_eq!(
        fs::canonicalize(&child_alias).unwrap(),
        fs::canonicalize(&child).unwrap()
    );
    assert_eq!(
        fixture.unchanged(
            &save_collision_args(&backup_alias, digest, &child, relative),
            false,
            2
        ),
        json!({
            "kind": "zipSourceUnavailable",
            "message": "Use the exact full local NTFS path of an existing regular ZIP file and close any program writing it."
        })
    );
    assert_eq!(
        fixture.unchanged(
            &save_collision_args(&backup, digest, &child_alias, relative),
            false,
            2
        ),
        json!({
            "kind": "zipInstallationUnavailable",
            "message": "The supplied child could not be opened with the required exact local NTFS spelling, directory identity and private access. Its state is uncertain."
        })
    );
    // The incoming path fits the archive budget but exceeds it when mapped
    // under the actual recorded destination. No destination is probed/written.
    let long_backup = fixture.root.join("layout budget backup.zip");
    let long_path = format!("save/{}", "x".repeat(230));
    gmm_zip(
        &long_backup,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", b"", None),
            (long_path.as_str(), b"abc", Some(ABC_SHA256)),
        ],
    );
    let verified = fixture.archive_show(&long_backup, 0);
    assert_eq!(
        fixture.unchanged(
            &save_collision_args(
                &long_backup,
                verified["archiveSha256"].as_str().unwrap(),
                &child,
                relative
            ),
            false,
            2
        ),
        json!({
            "kind": "zipArchiveRejected",
            "message": "Choose a separate complete-format GMM save-only ZIP with matching manifest and payload and the exact recorded relative save destination. Keep the proposed paths and sizes within the supported layout limits. Preserve uncertain evidence."
        })
    );
    // Use a separate disposable fixture for the oversize input so subsequent
    // current-target snapshots do not reread a large generated file.
    let oversize = Fixture::new();
    let file = fs::File::create(&oversize.source).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    drop(file);
    let before = snapshot(&fixture.root);
    assert_eq!(
        oversize.unchanged(
            &save_collision_args(&oversize.source, digest, &child, relative),
            false,
            2
        ),
        json!({
            "kind": "zipArchiveRejected",
            "message": "The GMM archive exceeds the 64 MiB file size limit. Preserve it and choose a smaller supported archive (at most 67,108,864 bytes)."
        })
    );
    assert_eq!(before, snapshot(&fixture.root));
    assert_eq!(
        fixture.unchanged(&args, false, 0)["restoreAuthority"],
        false
    );
    for bad_relative in [
        "wrapper/SaveRoot/other",
        "wrapper/saveroot/new",
        "../external.dat",
    ] {
        assert_eq!(
            fixture.unchanged(
                &save_collision_args(&backup, digest, &child, bad_relative),
                false,
                2
            )["kind"],
            "zipArchiveRejected"
        );
    }
    assert_eq!(
        fixture.unchanged(
            &save_collision_args(&backup, ABC_SHA256, &child, relative),
            false,
            2
        )["kind"],
        "zipSourceChanged"
    );
    assert_eq!(
        fixture.unchanged(
            &save_collision_args(&fixture.root.join("missing.zip"), digest, &child, relative),
            false,
            2,
        )["kind"],
        "zipSourceUnavailable"
    );
    assert_eq!(
        fixture.unchanged(
            &save_collision_args(&child.join("save-archive.zip"), digest, &child, relative),
            false,
            2
        )["kind"],
        "zipArchiveRejected"
    );
    assert_eq!(
        fixture.unchanged(
            &save_collision_args(&backup, digest, &fixture.parent, relative),
            false,
            2,
        )["kind"],
        "zipInstallationPathRejected"
    );
    let writer = fs::OpenOptions::new().write(true).open(&backup).unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipSourceUnavailable"
    );
    drop(writer);
    assert_eq!(
        fixture.unchanged(&args, false, 0)["restoreAuthority"],
        false
    );
    let slot = child.join("content/wrapper/SaveRoot/new/slot.dat");
    let writer = fs::OpenOptions::new().write(true).open(&slot).unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipReceiptUnreadable"
    );
    assert_eq!(
        accept(&[], "keepExistingAndSkip", 0)["refusal"]["kind"],
        "zipReceiptUnreadable"
    );
    assert_eq!(
        accept(&selection, "previewOnly", 1)["refusal"]["kind"],
        "zipReceiptUnreadable"
    );
    drop(writer);
    assert_eq!(
        fixture.unchanged(&args, false, 0)["restoreAuthority"],
        false
    );
    let retained = child.join("save-archive.zip");
    let old = fs::read(&retained).unwrap();
    fs::write(&retained, b"corrupt retained archive").unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipReceiptStale"
    );
    fs::write(&retained, old).unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 0)["restoreAuthority"],
        false
    );
    let receipt = child.join("zip-install-v1.json");
    let old = fs::read(&receipt).unwrap();
    fs::write(&receipt, b"corrupt receipt").unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipReceiptMalformed"
    );
    fs::write(&receipt, old).unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 0)["restoreAuthority"],
        false
    );
    fs::write(&slot, b"changed current save").unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipReceiptStale"
    );
    assert_eq!(fs::read(&slot).unwrap(), b"changed current save");
    assert_eq!(
        accept(&[], "keepExistingAndSkip", 0)["refusal"]["kind"],
        "zipReceiptStale"
    );
    accept(&["--external"], "keepExistingAndSkip", 0);
    accept(&["--cancel"], "keepExistingAndSkip", 0);
    accept(&selection[..6], "keepExistingAndSkip", 0);
    let mut incomplete = selection;
    incomplete[2] = "";
    accept(&incomplete, "keepExistingAndSkip", 0);
    let mut same_child = selection;
    same_child[5] = child.to_str().unwrap();
    accept(&same_child, "keepExistingAndSkip", 0);
    let retained_save = child.join("save-archive.zip");
    let mut inside = selection;
    inside[1] = retained_save.to_str().unwrap();
    accept(&inside, "keepExistingAndSkip", 0);
    let reviewed = accept(&selection, "previewOnly", 1);
    assert_eq!(
        reviewed["preview"],
        json!({
            "archive": {
                "sourcePath": older,
                "archiveSha256": older_digest,
                "mode": "save_only",
            },
            "originalGameSource": original,
            "originalGameSha256": original_digest,
            "destination": sibling,
            "destinationAssessment": "absentAtInspection",
            "saveDestinationRelative": fresh_relative,
            "saveAssessment": "explicitRelativePlacement",
            "layoutAssessment": "literalLayoutVerified",
            "scope": "pairedGmmSaveOnlyReinstallV1",
            "payloadVerified": true,
        })
    );
    for index in [2, 4] {
        let mut changed_pin = selection;
        changed_pin[index] = ABC_SHA256;
        assert_eq!(
            accept(&changed_pin, "keepExistingAndSkip", 1)["previewRefusal"]["kind"],
            "zipSourceChanged"
        );
    }
    let mut collision = selection;
    collision[6] = "wrapper/game.exe";
    assert_eq!(
        accept(&collision, "keepExistingAndSkip", 1)["previewRefusal"]["kind"],
        "zipArchiveRejected"
    );
    let stage = fixture
        .parent
        .join(format!("stage-zip-install-{sibling_id}"));
    let claim = fixture
        .parent
        .join(format!("zip-install-attempt-{sibling_id}.claim"));
    for path in [&sibling, &stage, &claim] {
        assert!(!path.try_exists().unwrap());
    }
    // A late occupied name is assessed by the native reader; no retry or
    // alternate destination is selected by the example.
    fs::write(&claim, b"generated occupancy").unwrap();
    assert_eq!(
        accept(&selection, "keepExistingAndSkip", 1)["previewRefusal"]["kind"],
        "zipDestinationOccupied"
    );
    assert_eq!(fs::read(&slot).unwrap(), b"changed current save");
    fs::write(&backup, b"corrupt backup").unwrap();
    assert_eq!(
        fixture.unchanged(&args, false, 2)["kind"],
        "zipArchiveRejected"
    );
    assert_eq!(
        accept(&selection, "keepExistingAndSkip", 0)["refusal"]["kind"],
        "zipArchiveRejected"
    );
}

#[cfg(windows)]
#[test]
fn paired_save_collision_refuses_full_archive_or_full_installation() {
    let fixture = Fixture::new();
    generated_full_backup(&fixture, false);
    let child = reinstall_destination(&fixture);
    restore_for_archive_view(&fixture, &child);
    let backup = fixture.root.join("verified save only.zip");
    gmm_zip(
        &backup,
        1,
        "save_only",
        None,
        Some("save"),
        &[
            ("save/", b"", None),
            ("save/slot.dat", b"abc", Some(ABC_SHA256)),
        ],
    );
    let verified = fixture.archive_show(&backup, 0);
    assert_eq!(
        fixture.unchanged(
            &save_collision_args(
                &backup,
                verified["archiveSha256"].as_str().unwrap(),
                &child,
                "saves"
            ),
            false,
            2
        )["kind"],
        "zipInstallationUnsupported"
    );
    let verified = fixture.archive_show(&fixture.source, 0);
    assert_eq!(
        fixture.unchanged(
            &save_collision_args(
                &fixture.source,
                verified["archiveSha256"].as_str().unwrap(),
                &child,
                "saves"
            ),
            false,
            2
        )["kind"],
        "zipArchiveRejected"
    );
}
