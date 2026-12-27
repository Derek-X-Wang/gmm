//! Synthetic verification for the standalone `mo2-readonly-package` binary,
//! its pinned sources, its manual delivery workflow, and (on Windows) its
//! literal-argument launcher.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("src-tauri dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn standalone_exe() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_mo2_readonly"))
}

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

    fn run(&self, profile: &str) -> Output {
        let before = contents(&self.root);
        let output = Command::new(standalone_exe())
            .args([
                "--instance".as_ref(),
                self.root.as_os_str(),
                "--profile".as_ref(),
                profile.as_ref(),
            ])
            .output()
            .expect("run standalone mo2_readonly binary");
        assert_eq!(contents(&self.root), before);
        output
    }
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

fn expected_healthy_output() -> &'static str {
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
}

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (acc, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *acc = acc.wrapping_add(delta);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

#[test]
fn standalone_binary_reads_synthetic_profile_and_refuses_without_paths() {
    let fixture = Fixture::new();
    let output = fixture.run("Sample Profile");
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stderr), "");
    assert_eq!(text(&output.stdout), expected_healthy_output());

    for (profile, reason) in [
        ("Private Missing", "that profile was not found"),
        ("../Private", "a path or a name is not supported"),
    ] {
        let output = fixture.run(profile);
        assert_eq!(output.status.code(), Some(1), "{reason}");
        assert_eq!(text(&output.stdout), "", "{reason}");
        let stderr = text(&output.stderr);
        assert!(stderr.starts_with("REFUSED, no result shown: "), "{stderr}");
        assert!(stderr.contains(reason), "{stderr}");
        for private in ["Portable", "Sample Profile", "Private", "High Mod"] {
            assert!(!stderr.contains(private), "{private}: {stderr}");
        }
    }

    let missing = Command::new(standalone_exe())
        .args(["--instance", "PrivatePath"])
        .output()
        .expect("run standalone binary");
    assert_eq!(missing.status.code(), Some(2));
    assert_eq!(text(&missing.stdout), "");
    assert!(text(&missing.stderr).contains("usage: mo2_readonly"));
    assert!(!text(&missing.stderr).contains("Private"));
}

#[test]
fn workflow_is_narrowly_manual_least_privilege_and_seven_day_artifact_only() {
    let workflow =
        fs::read_to_string(repo_root().join(".github/workflows/mo2-readonly-package.yml"))
            .expect("read workflow")
            .replace("\r\n", "\n");

    assert!(workflow.contains("workflow_dispatch: {}"));
    assert!(workflow.contains("permissions:\n  contents: read"));
    assert!(workflow.contains("persist-credentials: false"));
    assert!(workflow.contains("retention-days: 7"));
    assert!(workflow.contains("if-no-files-found: error"));
    assert!(workflow.contains("include-hidden-files: false"));
    assert!(workflow.contains("refs/heads/main"));
    assert!(workflow.contains("github.repository_owner"));
    assert!(workflow.contains("github.triggering_actor"));

    for forbidden in [
        "\n  push:",
        "\n  pull_request:",
        "\n  schedule:",
        "\n  release:",
        "\n  workflow_call:",
        "inputs:",
        "secrets.",
        "contents: write",
        "actions: write",
        "packages: write",
        "id-token: write",
        "tauri-action",
    ] {
        assert!(
            !workflow.contains(forbidden),
            "manual delivery workflow must not contain `{forbidden}`"
        );
    }
}

#[test]
fn pinned_source_hashes_match_repository_files() {
    let root = repo_root();
    let script =
        fs::read_to_string(root.join(".github/scripts/mo2-readonly-package/stage-and-verify.ps1"))
            .expect("read stage-and-verify.ps1");

    let expected_paths = [
        "src-tauri/examples/mo2_readonly.rs",
        "src-tauri/src/mo2_source/mod.rs",
        "src-tauri/src/mo2_source/read.rs",
        "LICENSE",
        "src-tauri/crates/mo2-readonly-package/Cargo.toml",
        ".github/scripts/mo2-readonly-package/run-mo2-readonly.cmd",
        ".github/scripts/mo2-readonly-package/run-mo2-readonly.ps1",
        ".github/scripts/mo2-readonly-package/README.txt",
    ];

    let mut checked = 0usize;
    let lines: Vec<&str> = script.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("Path") else {
            continue;
        };
        let Some(rel) = rest
            .split_once('=')
            .map(|(_, v)| v.trim().trim_matches('"'))
        else {
            continue;
        };
        if !expected_paths.contains(&rel) {
            continue;
        }
        let sha_line = lines[idx + 1..]
            .iter()
            .take(4)
            .find(|l| l.trim().starts_with("Sha256"))
            .unwrap_or_else(|| panic!("missing Sha256 pin for {rel}"));
        let pinned_sha = sha_line
            .split_once('=')
            .expect("sha assignment")
            .1
            .trim()
            .trim_matches('"');

        // Normalize CRLF -> LF so the hash matches canonical git blob bytes on
        // Windows checkouts where core.autocrlf=true converts LF to CRLF.
        let raw = fs::read(root.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        let canonical: Vec<u8> = raw
            .iter()
            .enumerate()
            .filter(|(i, b)| !(**b == b'\r' && raw.get(i + 1) == Some(&b'\n')))
            .map(|(_, b)| *b)
            .collect();
        let actual_sha = sha256_hex(&canonical);
        assert_eq!(
            actual_sha, pinned_sha,
            "pinned canonical SHA-256 drift for {rel}"
        );
        checked += 1;
    }

    assert_eq!(
        checked,
        expected_paths.len(),
        "stage-and-verify.ps1 must pin all 8 reviewed files"
    );

    let lock = fs::read_to_string(root.join("src-tauri/Cargo.lock")).expect("read Cargo.lock");
    for (name, version, checksum) in [
        (
            "windows-sys",
            "0.59.0",
            "1e38bc4d79ed67fd075bcc251a1c39b32a1776bbe92e5bef1f0bf1f8c531853b",
        ),
        (
            "windows-targets",
            "0.52.6",
            "9b724f72796e036ab90c1021d4780d4d3d648aca59e491e6b98e725b84e99973",
        ),
        (
            "windows_x86_64_msvc",
            "0.52.6",
            "589f6da84c646204747d1270a2a5661ea66ed1cced2631d546fdfb155959f9ec",
        ),
    ] {
        assert!(
            script.contains(checksum),
            "stage-and-verify.ps1 must pin {name} {version} checksum"
        );
        let found = lock.split("[[package]]").any(|block| {
            block.contains(&format!("name = \"{name}\""))
                && block.contains(&format!("version = \"{version}\""))
                && block.contains(&format!("checksum = \"{checksum}\""))
        });
        assert!(found, "Cargo.lock missing {name} {version} ({checksum})");
    }

    let doc = fs::read_to_string(root.join("docs/mo2-readonly-once-package.md"))
        .expect("read operator doc");
    assert!(doc.contains("Disabling future generation"));
    assert!(doc.contains("Recall limitations"));
}

#[cfg(windows)]
#[test]
fn windows_launcher_preserves_literal_arguments_and_refuses_injections() {
    use std::io::Write;
    use std::process::Stdio;

    let stage = tempfile::tempdir().unwrap();
    let stage_dir = stage.path().canonicalize().unwrap();
    let stage_dir = PathBuf::from(stage_dir.to_str().unwrap().strip_prefix(r"\\?\").unwrap());

    let assets = repo_root().join(".github/scripts/mo2-readonly-package");
    fs::copy(standalone_exe(), stage_dir.join("mo2_readonly.exe")).unwrap();
    fs::copy(
        assets.join("run-mo2-readonly.cmd"),
        stage_dir.join("run-mo2-readonly.cmd"),
    )
    .unwrap();
    fs::copy(
        assets.join("run-mo2-readonly.ps1"),
        stage_dir.join("run-mo2-readonly.ps1"),
    )
    .unwrap();

    let run_cmd = |stdin_text: &str| -> Output {
        let mut child = Command::new("cmd.exe")
            .args([
                "/c",
                stage_dir.join("run-mo2-readonly.cmd").to_str().unwrap(),
            ])
            .current_dir(&stage_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn cmd launcher");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(stdin_text.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };

    // 1. Healthy synthetic profile through interactive .cmd launcher.
    let fixture = Fixture::new();
    let before = contents(&fixture.root);
    let stdin = format!("{}\r\nSample Profile\r\n", fixture.root.display());
    let out = run_cmd(&stdin);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "");
    assert_eq!(text(&out.stdout), expected_healthy_output());
    assert_eq!(contents(&fixture.root), before);

    // 2. Metacharacter-heavy valid ASCII instance and profile names pass verbatim.
    let tricky_temp = tempfile::tempdir().unwrap();
    let tricky_base = tricky_temp.path().canonicalize().unwrap();
    let tricky_base = PathBuf::from(tricky_base.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    let tricky_name = "MO2 & (Test) %TEMP% !PATH! ; $env:USERNAME";
    let tricky_root = tricky_base.join(tricky_name);
    let tricky_profile = tricky_root.join("profiles").join(tricky_name);
    fs::create_dir_all(&tricky_profile).unwrap();
    fs::write(
        tricky_root.join("ModOrganizer.ini"),
        "[General]\ngameName=Fallout 4\n",
    )
    .unwrap();
    fs::write(tricky_profile.join("modlist.txt"), "+One Mod\r\n").unwrap();
    fs::write(tricky_profile.join("plugins.txt"), "*One.esp\r\n").unwrap();
    fs::write(tricky_profile.join("loadorder.txt"), "One.esp\r\n").unwrap();

    let tricky_before = contents(&tricky_root);
    let tricky_stdin = format!("{}\r\n{tricky_name}\r\n", tricky_root.display());
    let out = run_cmd(&tricky_stdin);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "");
    assert!(text(&out.stdout).contains(&format!("Profile: {tricky_name}\n")));
    assert_eq!(contents(&tricky_root), tricky_before);

    // 3. Injection payloads and trailing backslash never execute and refuse path-free.
    let sentinel = tricky_base.join("pwned.sentinel");
    for (inst, prof) in [
        (
            format!("{}\\", fixture.root.display()),
            "Sample Profile".to_string(),
        ),
        (
            fixture.root.display().to_string(),
            format!("\" & echo PWNED > \"{}\" & \"", sentinel.display()),
        ),
        (
            fixture.root.display().to_string(),
            format!(
                "$(New-Item -Path \"{}\" -ItemType File)",
                sentinel.display()
            ),
        ),
    ] {
        let out = run_cmd(&format!("{inst}\r\n{prof}\r\n"));
        assert_eq!(out.status.code(), Some(1), "stderr: {}", text(&out.stderr));
        assert_eq!(text(&out.stdout), "");
        let stderr = text(&out.stderr);
        assert!(stderr.starts_with("REFUSED, no result shown: "), "{stderr}");
        for secret in ["Portable", "Sample Profile", "PWNED", "pwned.sentinel"] {
            assert!(!stderr.contains(secret), "{secret}: {stderr}");
        }
        assert!(
            fs::symlink_metadata(&sentinel).is_err(),
            "launcher must not execute injected commands"
        );
        assert_eq!(contents(&fixture.root), before);
    }

    // 4. Blank or partial choices refuse without reading or echoing input.
    let blank = run_cmd(&format!("{}\r\n\r\n", fixture.root.display()));
    assert_eq!(blank.status.code(), Some(2));
    assert_eq!(text(&blank.stdout), "");
    assert!(!text(&blank.stderr).contains("Portable"));
    assert_eq!(contents(&fixture.root), before);

    let partial = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            stage_dir.join("run-mo2-readonly.ps1").to_str().unwrap(),
            "-InstancePath",
            fixture.root.to_str().unwrap(),
            "-NoPause",
        ])
        .current_dir(&stage_dir)
        .output()
        .expect("run ps1 launcher");
    assert_eq!(partial.status.code(), Some(2));
    assert_eq!(text(&partial.stdout), "");
    assert!(!text(&partial.stderr).contains("Portable"));
    assert_eq!(contents(&fixture.root), before);
}
