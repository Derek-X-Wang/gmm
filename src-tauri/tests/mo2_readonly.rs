//! Runs the built `mo2_readonly` example on generated instances only.
//! `cargo test --workspace` builds examples; a single `--test` run does not.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        #[cfg(windows)]
        let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let root = root.join("Portable");
        fs::create_dir_all(root.join("profiles").join("Sample Profile")).unwrap();
        let fixture = Self { _temp: temp, root };
        fixture.config("[General]\ngameName=Skyrim Special Edition\n");
        fixture.write(
            "modlist.txt",
            "# generated\r\n+High Mod\r\n-Low Mod\r\n-Group_separator\r\n*DLC: Dawnguard\r\n*Unmanaged: LoosePlugin\r\n",
        );
        fixture.write("plugins.txt", "*Patch.esp\r\nOff.esp\r\n");
        fixture.write("loadorder.txt", "Skyrim.esm\r\nPatch.esp\r\nOff.esp\r\n");
        fixture
    }

    fn config(&self, text: &str) {
        fs::write(self.root.join("ModOrganizer.ini"), text).unwrap();
    }

    fn write(&self, file: &str, text: &str) {
        fs::write(self.root.join("profiles/Sample Profile").join(file), text).unwrap();
    }

    /// Runs the entry point and checks that the instance is left as it was.
    fn run(&self, profile: &str) -> Output {
        let before = contents(&self.root);
        let output = entry(&[
            "--instance".as_ref(),
            self.root.as_os_str(),
            "--profile".as_ref(),
            profile.as_ref(),
        ]);
        assert_eq!(contents(&self.root), before);
        output
    }
}

fn entry(args: &[&std::ffi::OsStr]) -> Output {
    let executable = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/debug/examples")
        .join(format!("mo2_readonly{}", std::env::consts::EXE_SUFFIX));
    Command::new(&executable)
        .args(args)
        .output()
        .expect("build the mo2_readonly example first")
}

fn contents(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let bytes = if entry.file_type().unwrap().is_dir() {
                pending.push(path.clone());
                None
            } else {
                Some(fs::read(&path).unwrap())
            };
            result.insert(path, bytes);
        }
    }
    result
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn healthy_profile_is_shown_in_separate_plain_lists() {
    let output = Fixture::new().run("Sample Profile");
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stderr), "");
    assert_eq!(
        text(&output.stdout),
        "EXPERIMENTAL read-only view of saved MO2 profile lists. Nothing was changed.
Game: Skyrim Special Edition
Profile: Sample Profile

Mods managed by MO2 (highest file priority first; separators not listed)
  1. [enabled]  High Mod
  2. [disabled] Low Mod

Entries MO2 does not manage (labels from modlist.txt)
  1. DLC: Dawnguard
  2. Unmanaged: LoosePlugin

Plugin on/off (plugins.txt; load order is the next list)
  1. [enabled]  Patch.esp
  2. [disabled] Off.esp

Plugin load order (loadorder.txt, first loaded first)
  1. Skyrim.esm
  2. Patch.esp
  3. Off.esp

Not checked or worth knowing
  - The files the game actually sees were not checked.
  - Plugins the game loads without listing them were not checked.
  - Which archives the game loads is unknown.
  - The game's effective INI settings are unknown.
  - Some entries are not managed by MO2.
  - plugins.txt and loadorder.txt name different plugins. This can be normal.
"
    );
}

#[test]
fn missing_and_mismatched_lists_are_not_filled_in() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.root.join("profiles/Sample Profile/loadorder.txt")).unwrap();
    let output = fixture.run("Sample Profile");
    assert_eq!(output.status.code(), Some(0));
    assert!(text(&output.stdout).contains(
        "Plugin load order (loadorder.txt, first loaded first)\n  \
         NOT READ: loadorder.txt is missing\n"
    ));

    fixture.write("loadorder.txt", "Off.esp\nPatch.esp\n");
    let output = fixture.run("Sample Profile");
    let stdout = text(&output.stdout);
    assert!(stdout.contains("  1. [enabled]  Patch.esp\n  2. [disabled] Off.esp\n"));
    assert!(stdout.contains("first loaded first)\n  1. Off.esp\n  2. Patch.esp\n"));
    assert!(stdout.contains("order shared plugins differently. Neither was corrected."));
}

#[test]
fn refusals_are_visible_and_repeat_no_input() {
    fn refused(fixture: &Fixture, profile: &str, reason: &str) {
        let output = fixture.run(profile);
        assert_eq!(output.status.code(), Some(1), "{reason}");
        assert_eq!(text(&output.stdout), "", "{reason}");
        let stderr = text(&output.stderr);
        assert!(stderr.starts_with("REFUSED, no result shown: "), "{stderr}");
        assert!(stderr.contains(reason), "{stderr}");
        for private in [
            "Portable",
            "Sample Profile",
            "Private",
            "High Mod",
            "../elsewhere",
        ] {
            assert!(!stderr.contains(private), "{private}: {stderr}");
        }
    }

    let fixture = Fixture::new();
    refused(&fixture, "Private Missing", "that profile was not found");
    refused(&fixture, "../Private", "a path or a name is not supported");
    fixture.write("modlist.txt", "+High Mod\n+Unmanaged: PrivatePlugin\n");
    refused(&fixture, "Sample Profile", "names containing ~");
    fixture.config(
        "[General]\ngameName=Skyrim Special Edition\n[Settings]\nprofiles_directory=../elsewhere\n",
    );
    refused(
        &fixture,
        "Sample Profile",
        "elsewhere. That is not supported",
    );
}

#[test]
fn nothing_is_read_without_both_explicit_choices() {
    for args in [
        &[] as &[&str],
        &["--instance", "PrivatePath"],
        &["--profile", "PrivateName", "--instance", "PrivatePath"],
        &["PrivatePath", "PrivateName"],
    ] {
        let args: Vec<&std::ffi::OsStr> = args.iter().map(|arg| arg.as_ref()).collect();
        let output = entry(&args);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(text(&output.stdout), "");
        let stderr = text(&output.stderr);
        assert!(stderr.contains("usage: mo2_readonly"), "{stderr}");
        assert!(!stderr.contains("Private"), "{stderr}");
    }
}
