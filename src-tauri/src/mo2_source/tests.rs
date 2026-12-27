use super::*;
use std::fs;
use std::path::{Path, PathBuf};

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new(game: &str, global: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        #[cfg(windows)]
        let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let root = if global {
            root.join("ModOrganizer").join("Instance")
        } else {
            root.join("Portable")
        };
        fs::create_dir_all(root.join("profiles").join("Selected")).unwrap();
        fs::create_dir_all(root.join("profiles").join("Other")).unwrap();
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::create_dir_all(root.join("overwrite")).unwrap();
        let fixture = Self { _temp: temp, root };
        let path = fixture.root.to_str().unwrap().replace('\\', "/");
        let settings = if global {
            format!("[Settings]\nbase_directory={path}\nmod_directory=%BASE_DIR%/mods\nprofiles_directory=%BASE_DIR%/profiles\noverwrite_directory=%BASE_DIR%/overwrite\n")
        } else {
            String::new()
        };
        fixture.config(&format!(
            "[General]\ngameName={game}\nselected_profile=@ByteArray(Other)\n{settings}"
        ));
        // The unselected profile and unrelated trees can contain arbitrary
        // unsupported bytes without affecting the selected input.
        fs::write(fixture.root.join("profiles/Other/modlist.txt"), [255, 0]).unwrap();
        fs::write(fixture.root.join("mods/unrelated.bin"), [0, 255]).unwrap();
        fixture
    }

    fn config(&self, text: &str) {
        fs::write(self.root.join("ModOrganizer.ini"), text).unwrap();
    }
    fn profile(&self) -> PathBuf {
        self.root.join("profiles/Selected")
    }
    fn write(&self, file: &str, bytes: impl AsRef<[u8]>) {
        fs::write(self.profile().join(file), bytes).unwrap();
    }
    fn snapshot(&self) -> Result<Snapshot, Error> {
        snapshot(&self.root, "Selected")
    }
}

fn contents(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn collect(root: &Path, path: &Path, result: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let key = path.strip_prefix(root).unwrap().to_path_buf();
            if entry.file_type().unwrap().is_dir() {
                result.insert(key, None);
                collect(root, &path, result);
            } else {
                result.insert(key, Some(fs::read(path).unwrap()));
            }
        }
    }
    let mut result = BTreeMap::new();
    collect(root, root, &mut result);
    result
}

#[test]
fn portable_and_global_preserve_both_orders_and_all_bytes() {
    for (game_name, game, global) in [
        ("Skyrim Special Edition", Game::SkyrimSe, false),
        ("Fallout 4", Game::Fallout4, true),
    ] {
        let fixture = Fixture::new(game_name, global);
        fixture.write(
            "modlist.txt",
            "\u{feff}# generated\r\n+High Mod\r\n-Low Mod\r\n-Group_separator\r\n*Foreign DLC\r\n",
        );
        fixture.write(
            "plugins.txt",
            "# generated\n*Base.esm\nOff.esp\n*Patch.ESL\n",
        );
        fixture.write("loadorder.txt", "base.ESM\nOff.esp\nPatch.esl\n");
        fixture.write("archives.txt", [255, 0]);
        fixture.write("Fallout4Custom.ini", [255, 0]);
        let before = contents(&fixture.root);
        let input = fixture.snapshot().unwrap();
        assert_eq!(fixture.snapshot().unwrap(), input);
        assert_eq!(contents(&fixture.root), before);
        assert_eq!(input.game, game);
        assert_eq!(
            input.profile,
            Name {
                id: "selected".into(),
                name: "Selected".into()
            }
        );
        let mods = input.mods_high_to_low.unwrap();
        assert_eq!(
            mods.iter()
                .map(|m| (m.name.id.as_str(), m.state, m.separator))
                .collect::<Vec<_>>(),
            [
                ("high mod", ModState::Enabled, false),
                ("low mod", ModState::Disabled, false),
                ("group_separator", ModState::Disabled, true),
                ("foreign dlc", ModState::Foreign, false)
            ]
        );
        let plugins = input.plugins.unwrap();
        assert_eq!(
            plugins
                .iter()
                .map(|p| (p.name.name.as_str(), p.enabled))
                .collect::<Vec<_>>(),
            [("Base.esm", true), ("Off.esp", false), ("Patch.ESL", true)]
        );
        assert_eq!(
            input
                .load_order
                .unwrap()
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["base.ESM", "Off.esp", "Patch.esl"]
        );
        assert_eq!(
            input.warnings,
            [
                Warning::VirtualDataUnverified,
                Warning::ImplicitPluginsUnverified,
                Warning::ArchiveLoadsUnknown,
                Warning::EffectiveIniUnknown,
                Warning::ForeignMods
            ]
        );
    }
}

#[test]
fn absent_and_empty_are_distinct_and_selection_is_explicit() {
    let fixture = Fixture::new("Fallout 4", false);
    assert_eq!(
        snapshot(&fixture.root, "Absent"),
        Err(Error::MissingProfile)
    );
    assert_eq!(snapshot(&fixture.root, ""), Err(Error::UnsafePath));
    fixture.write("modlist.txt", "");
    let input = fixture.snapshot().unwrap();
    assert_eq!(input.mods_high_to_low, Some(vec![]));
    assert_eq!(input.plugins, None);
    assert_eq!(input.load_order, None);
    assert!(input.warnings.contains(&Warning::MissingPlugins));
    assert!(input.warnings.contains(&Warning::MissingLoadOrder));
    assert!(!input.warnings.contains(&Warning::MissingModList));
    fs::remove_file(fixture.root.join("ModOrganizer.ini")).unwrap();
    assert_eq!(fixture.snapshot(), Err(Error::MissingConfig));
    assert_eq!(
        snapshot(&fixture.root.join("NoInstance"), "Selected"),
        Err(Error::MissingInstance)
    );
}

#[test]
fn mismatch_keeps_original_lists_without_inventing_an_order() {
    let fixture = Fixture::new("Skyrim Special Edition", false);
    fixture.write("plugins.txt", "*Base.esm\n*Patch.esp\nDisabled.esl\n");
    fixture.write("loadorder.txt", "Patch.esp\nBase.esm\nUnlisted.esl\n");
    let input = fixture.snapshot().unwrap();
    assert!(input.warnings.contains(&Warning::PluginSetMismatch));
    assert!(input.warnings.contains(&Warning::PluginOrderMismatch));
    assert!(input.warnings.contains(&Warning::MissingModList));
    assert!(!input.plugins.unwrap()[2].enabled);
    assert_eq!(input.load_order.unwrap()[0].id, "patch.esp");
}

#[test]
fn discovery_refuses_redirects_ambiguity_and_unsupported_games() {
    let fixture = Fixture::new("Fallout 4", false);
    for config in [
        "[General]\ngameName=Fallout 4\n[Settings]\nprofiles_directory=../elsewhere\n",
        "[General]\ngameName=Fallout 4\n[Settings]\nbase_directory=@ByteArray(other)\n",
        "[General]\ngameName=Fallout 4\n[Settings]\nmod_directory=%BASE_DIR%/custom\n",
        "[General]\ngameName=Fallout 4\n[Settings]\noverwrite_directory=custom\n",
    ] {
        fixture.config(config);
        assert_eq!(fixture.snapshot(), Err(Error::RedirectedPath));
    }
    fixture.config("[General]\ngameName=Fallout 4\nGameName=Skyrim Special Edition\n");
    assert_eq!(fixture.snapshot(), Err(Error::AmbiguousConfig));
    fixture.config("[General]\ngameName=Skyrim VR\n");
    assert_eq!(fixture.snapshot(), Err(Error::UnsupportedGame));
    fixture.config("[General]\ngameName=Fallout 4\n[Settings]\nprofiles%5fdirectory=elsewhere\n");
    assert_eq!(fixture.snapshot(), Err(Error::UnsupportedFormat));
}

#[test]
fn unsupported_ini_forms_cannot_hide_profile_redirects() {
    let fixture = Fixture::new("Fallout 4", false);
    fixture.write("modlist.txt", "+Default Root Mod\n");
    let cases = [
        ("header inner whitespace", "[General]\ngameName=Fallout 4\n[ Settings ]\nprofiles_directory=../elsewhere\n"),
        ("header assignment suffix", "[General]\ngameName=Fallout 4\n[Settings] x=1\nprofiles_directory=../elsewhere\n"),
        ("header comment suffix", "[General]\ngameName=Fallout 4\n[Settings];x=1\nprofiles_directory=../elsewhere\n"),
        ("assignment before section", "Settings\\profiles_directory=../elsewhere\n[General]\ngameName=Fallout 4\n"),
        ("multiline quoted value", "[General]\ngameName=Fallout 4\n[Settings]\nignored=\"text\n[Other]\nclosing=value\"\nprofiles_directory=../elsewhere\n"),
        ("continued value", "[General]\ngameName=Fallout 4\n[Settings]\nignored=text\\\n[Other]\nprofiles_directory=../elsewhere\n"),
        ("malformed header", "[General]\ngameName=Fallout 4\n[Settings x=1\nprofiles_directory=../elsewhere\n"),
        // To Qt, '#' starts an ordinary line that can absorb the next header.
        ("continued # line", "[General]\ngameName=Fallout 4\n[Settings]\n# note\\\n[Other]\nprofiles_directory=../elsewhere\n"),
        ("continued # line with CRLF", "[General]\r\ngameName=Fallout 4\r\n[Settings]\r\n# note\\\r\n[Other]\r\nprofiles_directory=../elsewhere\r\n"),
        ("open quote in # line", "[General]\ngameName=Fallout 4\n[Settings]\n# note \"\n[Other]\nclosing=\"value\"\nprofiles_directory=../elsewhere\n"),
        ("open quote in indented # line", "[General]\ngameName=Fallout 4\n[Settings]\n  # note \"\nignored=1\n[Other]\nprofiles_directory=../elsewhere\n"),
        ("# line quote closed and reopened", "[General]\ngameName=Fallout 4\n[Settings]\n# note \"\nignored=a\"b;c\"\n# note \"\n[Other]\nprofiles_directory=../elsewhere\n"),
        // General keys have no prefix, so a slash can name another section.
        ("Settings path key in General", "[General]\ngameName=Fallout 4\nSettings/profiles_directory=../elsewhere\n"),
        ("Settings path key in lowercase general", "[general]\ngameName=Fallout 4\nsettings/base_directory = ../elsewhere\n"),
    ];
    let mut failures = Vec::new();
    for (label, config) in cases {
        fixture.config(config);
        let before = contents(&fixture.root);
        let actual = fixture.snapshot();
        if actual != Err(Error::UnsupportedFormat) {
            failures.push((label, actual));
        }
        assert_eq!(contents(&fixture.root), before, "{label}");
    }
    assert!(
        failures.is_empty(),
        "unsupported forms accepted: {failures:?}"
    );
}

#[test]
fn full_line_ini_comments_and_single_line_quoted_values_are_harmless() {
    let fixture = Fixture::new("Fallout 4", false);
    fixture.write("modlist.txt", "+Default Root Mod\n");
    let baseline = fixture.snapshot().unwrap();
    fixture.config("; comment before first section\n  # [Settings] x=1\n[General]\ngameName=Fallout 4\n[Settings]\n; profiles_directory=../elsewhere\n  # unmatched quote \" stays in comment\nignored=\"a value\"\nprofiles_directory=%BASE_DIR%/profiles\n");
    let before = contents(&fixture.root);
    assert_eq!(fixture.snapshot().unwrap(), baseline);
    assert_eq!(contents(&fixture.root), before);
}

#[test]
fn balanced_hash_comments_before_headers_and_unrelated_slashes_are_harmless() {
    let fixture = Fixture::new("Fallout 4", false);
    fixture.write("modlist.txt", "+Default Root Mod\n");
    let baseline = fixture.snapshot().unwrap();
    let config = "# before first section\n[General]\n# a \"quoted\" note about C:\\Games\\Example here\ngameName=Fallout 4\n; open quote \" and trailing backslash\\\n[Settings]\n  # [Other]\nprofiles_directory=%BASE_DIR%/profiles\n# done\n[Plugins]\nExample/option=a/b\n";
    for config in [config.to_owned(), config.replace('\n', "\r\n")] {
        fixture.config(&config);
        let before = contents(&fixture.root);
        assert_eq!(fixture.snapshot().unwrap(), baseline);
        assert_eq!(contents(&fixture.root), before);
    }
}

#[test]
fn malformed_duplicate_and_windows_alias_names_are_rejected() {
    let fixture = Fixture::new("Fallout 4", false);
    for invalid in [
        ".",
        "..",
        "../Other",
        "Selected/Other",
        "Selected\\Other",
        "CON.txt",
        "COM1",
        "NUL ",
        "LPT9.esp",
        "Selected.",
        "Selected:stream",
        "SELECT~1",
        "élément",
    ] {
        assert_eq!(
            snapshot(&fixture.root, invalid),
            Err(Error::UnsafePath),
            "{invalid}"
        );
    }
    for invalid in [
        "+../Other\n",
        "+CON.txt\n",
        "+mod:stream\n",
        "+name.\n",
        "+NAME~1\n",
    ] {
        fixture.write("modlist.txt", invalid);
        assert_eq!(fixture.snapshot(), Err(Error::UnsafePath));
    }
    fixture.write("modlist.txt", "+Name\n-name\n");
    assert_eq!(fixture.snapshot(), Err(Error::DuplicateName));
    fixture.write("modlist.txt", "+Mod\n");
    fixture.write("plugins.txt", "*Same.esp\nsame.ESP\n");
    assert_eq!(fixture.snapshot(), Err(Error::DuplicateName));
    fixture.write("plugins.txt", "*wrong.bsa\n");
    assert_eq!(fixture.snapshot(), Err(Error::UnsupportedFormat));
    fixture.write("plugins.txt", [255, 0]);
    assert_eq!(fixture.snapshot(), Err(Error::UnsupportedFormat));
}

// MO2 writes content it does not manage (built-in DLC, Creation Club) as '*'
// plus a display label. The label is not a folder name, so ':' is expected.
#[test]
fn foreign_dlc_and_creation_club_labels_are_markers_not_folder_names() {
    let fixture = Fixture::new("Skyrim Special Edition", false);
    fixture.write(
        "modlist.txt",
        "+High Mod\r\n*DLC: Dawnguard\r\n-Low Mod\r\n*Creation Club: ccBGSSSE001-Fish\r\n",
    );
    fixture.write("plugins.txt", "*Patch.esp\nOff.esp\n");
    fixture.write("loadorder.txt", "Dawnguard.esm\nPatch.esp\nOff.esp\n");
    let before = contents(&fixture.root);
    let input = fixture.snapshot().unwrap();
    assert_eq!(contents(&fixture.root), before);
    assert_eq!(
        input
            .mods_high_to_low
            .unwrap()
            .iter()
            .map(|m| (m.name.name.as_str(), m.state, m.separator))
            .collect::<Vec<_>>(),
        [
            ("High Mod", ModState::Enabled, false),
            ("DLC: Dawnguard", ModState::Foreign, false),
            ("Low Mod", ModState::Disabled, false),
            ("Creation Club: ccBGSSSE001-Fish", ModState::Foreign, false),
        ]
    );
    assert_eq!(
        input
            .plugins
            .unwrap()
            .iter()
            .map(|p| (p.name.name.as_str(), p.enabled))
            .collect::<Vec<_>>(),
        [("Patch.esp", true), ("Off.esp", false)]
    );
    assert_eq!(
        input
            .load_order
            .unwrap()
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["Dawnguard.esm", "Patch.esp", "Off.esp"]
    );

    // One refused row refuses the whole snapshot, even after valid rows.
    for row in [
        // Ordinary rows are folder names.
        "+DLC: Dawnguard",
        "-DLC: Dawnguard",
        "+Creation Club: ccBGSSSE001-Fish",
        "-Creation Club: ccBGSSSE001-Fish",
        // Only the exact prefixes are labels.
        "*dlc: Dawnguard",
        "*DLC:Dawnguard",
        "*Other: Dawnguard",
        "*DLC : Dawnguard",
        // What follows a prefix must still be a safe name.
        "*DLC: ",
        "*DLC:  Dawnguard",
        "*DLC: ..",
        "*DLC: ../Other",
        "*DLC: a\\b",
        "*DLC: C:\\Data",
        "*DLC: DLC: Dawnguard",
        "*DLC: CON",
        "*DLC: Dawnguard.",
        "*Creation Club: ",
        "*Creation Club: ../Other",
        "*Creation Club: name:stream",
    ] {
        fixture.write("modlist.txt", format!("+High Mod\r\n{row}\r\n"));
        assert_eq!(fixture.snapshot(), Err(Error::UnsafePath), "{row}");
    }
    fixture.write("modlist.txt", "*DLC: Dawnguard\n*DLC: DAWNGUARD\n");
    assert_eq!(fixture.snapshot(), Err(Error::DuplicateName));
}

// MO2 labels other content it does not manage, such as a plugin placed
// directly in the game's Data folder, "Unmanaged: <name>".
#[test]
fn foreign_unmanaged_label_is_a_marker_not_a_folder_name() {
    let fixture = Fixture::new("Skyrim Special Edition", false);
    fixture.write(
        "modlist.txt",
        "+High Mod\r\n*Unmanaged: LoosePlugin\r\n-Low Mod\r\n",
    );
    fixture.write("plugins.txt", "*LoosePlugin.esp\nOff.esp\n");
    fixture.write("loadorder.txt", "Off.esp\nLoosePlugin.esp\n");
    let before = contents(&fixture.root);
    let input = fixture.snapshot().unwrap();
    assert_eq!(contents(&fixture.root), before);
    assert_eq!(
        input
            .mods_high_to_low
            .unwrap()
            .iter()
            .map(|m| (m.name.name.as_str(), m.state, m.separator))
            .collect::<Vec<_>>(),
        [
            ("High Mod", ModState::Enabled, false),
            ("Unmanaged: LoosePlugin", ModState::Foreign, false),
            ("Low Mod", ModState::Disabled, false),
        ]
    );
    assert_eq!(
        input
            .plugins
            .unwrap()
            .iter()
            .map(|p| (p.name.name.as_str(), p.enabled))
            .collect::<Vec<_>>(),
        [("LoosePlugin.esp", true), ("Off.esp", false)]
    );
    assert_eq!(
        input
            .load_order
            .unwrap()
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["Off.esp", "LoosePlugin.esp"]
    );

    for row in [
        "+Unmanaged: LoosePlugin",
        "-Unmanaged: LoosePlugin",
        "*unmanaged: LoosePlugin",
        "*Unmanaged:LoosePlugin",
        "*Unmanaged: ",
        "*Unmanaged:  LoosePlugin",
        "*Unmanaged: ..",
        "*Unmanaged: ../Other",
        "*Unmanaged: a\\b",
        "*Unmanaged: name:stream",
        "*Unmanaged: CON",
        "*Unmanaged: LoosePlugin.",
        "*Unmanaged: Loose~1",
        "*Unmanaged: \u{e9}l\u{e9}ment",
    ] {
        fixture.write("modlist.txt", format!("+High Mod\r\n{row}\r\n"));
        assert_eq!(fixture.snapshot(), Err(Error::UnsafePath), "{row}");
    }
    fixture.write("modlist.txt", "*Unmanaged: Loose\n*Unmanaged: LOOSE\n");
    assert_eq!(fixture.snapshot(), Err(Error::DuplicateName));
}

#[test]
fn limits_and_non_regular_files_fail_closed() {
    let fixture = Fixture::new("Fallout 4", false);
    fixture.write("plugins.txt", vec![b'x'; 1024 * 1024 + 1]);
    assert_eq!(fixture.snapshot(), Err(Error::TooLarge));
    fs::remove_file(fixture.profile().join("plugins.txt")).unwrap();
    fs::create_dir(fixture.profile().join("plugins.txt")).unwrap();
    assert!(fixture.snapshot().is_err());
    fixture.config(&"x".repeat(256 * 1024 + 1));
    assert_eq!(fixture.snapshot(), Err(Error::TooLarge));
}

#[test]
fn changed_content_identity_and_presence_fail_closed() {
    let fixture = Fixture::new("Fallout 4", false);
    fixture.write("plugins.txt", "*One.esp\n");
    assert_eq!(
        snapshot_after_first(&fixture.root, "Selected", || fixture
            .write("plugins.txt", "*Two.esp\n")),
        Err(Error::ChangedInputs)
    );
    assert_eq!(
        snapshot_after_first(&fixture.root, "Selected", || {
            fs::rename(
                fixture.profile().join("plugins.txt"),
                fixture.profile().join("previous.txt"),
            )
            .unwrap();
            fixture.write("plugins.txt", "*Two.esp\n");
        }),
        Err(Error::ChangedInputs)
    );
    assert_eq!(
        snapshot_after_first(&fixture.root, "Selected", || fixture
            .write("loadorder.txt", "Two.esp\n")),
        Err(Error::ChangedInputs)
    );
}

#[test]
fn hardlinked_input_is_refused() {
    let fixture = Fixture::new("Fallout 4", false);
    let external = fixture.root.join("profiles/Other/plugins.txt");
    fs::write(&external, "*One.esp\n").unwrap();
    fs::hard_link(external, fixture.profile().join("plugins.txt")).unwrap();
    assert_eq!(fixture.snapshot(), Err(Error::UnsafePath));
}

#[cfg(unix)]
#[test]
fn symlinks_in_root_profile_and_input_are_refused() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new("Fallout 4", false);
    let profile_link = fixture.root.join("profiles/Linked");
    symlink(fixture.profile(), &profile_link).unwrap();
    assert!(snapshot(&fixture.root, "Linked").is_err());
    let alias = fixture.root.parent().unwrap().join("Alias");
    symlink(&fixture.root, &alias).unwrap();
    assert!(snapshot(&alias, "Selected").is_err());
    symlink(
        fixture.root.join("profiles/Other/modlist.txt"),
        fixture.profile().join("modlist.txt"),
    )
    .unwrap();
    assert!(fixture.snapshot().is_err());
}

#[cfg(windows)]
#[test]
fn junction_in_profile_is_refused() {
    let fixture = Fixture::new("Fallout 4", false);
    let link = fixture.root.join("profiles/Linked");
    junction::create(fixture.profile(), &link).unwrap();
    assert!(snapshot(&fixture.root, "Linked").is_err());
    junction::delete(&link).unwrap();
}
