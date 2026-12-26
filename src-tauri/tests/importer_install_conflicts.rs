//! Generated local importer archives must preserve existing user-owned root entries.

mod support;

use gmm_lib::core::{importer, junction, Core, GameCode};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn build_importer_zip(path: &Path, wrapper: &str, extra_entries: &[(&str, &[u8])]) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    let opts = SimpleFileOptions::default();
    for (name, bytes) in [
        ("d3dx.ini", b"[Loader]\nloader = old.exe\n".as_slice()),
        ("Core/new.ini", b"new core"),
        ("ShaderFixes/new.ini", b"new shaders"),
    ]
    .into_iter()
    .chain(extra_entries.iter().copied())
    {
        zip.start_file(format!("{wrapper}{name}"), opts).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}

struct Fixture {
    tmp: TempDir,
    core: Core,
    game: PathBuf,
    archive: PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let core = Core::new(
            tmp.path().join("library"),
            &format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display()),
        )
        .await
        .unwrap();
        let game = tmp.path().join("game");
        core.set_game_install_path(
            GameCode::Gimi,
            support::seed_game_install(GameCode::Gimi, &game),
        )
        .await
        .unwrap();
        fs::write(game.join("d3dx.ini"), b"old importer").unwrap();
        fs::create_dir(game.join("Core")).unwrap();
        fs::write(game.join("Core/old.ini"), b"old core").unwrap();
        fs::create_dir(game.join("ShaderFixes")).unwrap();
        fs::write(game.join("ShaderFixes/old.ini"), b"old shaders").unwrap();
        let archive = tmp.path().join("importer.zip");
        Self {
            tmp,
            core,
            game,
            archive,
        }
    }

    async fn install(&self) -> gmm_lib::core::Result<importer::InstallReport> {
        self.core
            .install_importer_from_local_zip(GameCode::Gimi, &self.archive, "gmm.exe")
            .await
    }

    fn assert_old_importer(&self) {
        assert_eq!(
            fs::read(self.game.join("d3dx.ini")).unwrap(),
            b"old importer"
        );
        assert_eq!(
            fs::read(self.game.join("Core/old.ini")).unwrap(),
            b"old core"
        );
        assert_eq!(
            fs::read(self.game.join("ShaderFixes/old.ini")).unwrap(),
            b"old shaders"
        );
    }

    async fn assert_refused_before_mutation(&self, name: &str) {
        let error = self
            .install()
            .await
            .expect_err("unbacked root conflict must refuse installation");
        let message = error.to_string();
        assert!(
            message.contains(name) && message.contains("move or rename"),
            "{message}"
        );
        self.assert_old_importer();
        assert!(!self.game.join(".gmm-staging").exists());
        assert!(
            importer::latest_backup(&self.tmp.path().join("backups/gimi"))
                .unwrap()
                .is_none()
        );
        assert!(self
            .core
            .importer_evacuation_recovery(GameCode::Gimi)
            .await
            .unwrap()
            .is_none());
    }
}

#[tokio::test]
async fn local_install_preserves_existing_user_readme() {
    let fixture = Fixture::new().await;
    let readme = fixture.game.join("README.txt");
    fs::write(&readme, b"user notes").unwrap();
    build_importer_zip(&fixture.archive, "", &[("README.txt", b"package notes")]);

    fixture.assert_refused_before_mutation("README.txt").await;
    assert_eq!(fs::read(&readme).unwrap(), b"user notes");

    // The actionable remedy is sufficient: keep the user's original file
    // under another name, then the same archive installs normally.
    let saved = fixture.game.join("my-notes.txt");
    fs::rename(readme, &saved).unwrap();
    let report = fixture.install().await.unwrap();
    assert!(report.backup_dir.is_some());
    assert_eq!(fs::read(&saved).unwrap(), b"user notes");
    assert_eq!(
        fs::read(fixture.game.join("README.txt")).unwrap(),
        b"package notes"
    );
}

#[tokio::test]
async fn wrapped_archive_refuses_directory_and_file_conflicts() {
    let fixture = Fixture::new().await;
    let existing = fixture.game.join("Extras");
    fs::create_dir(&existing).unwrap();
    fs::write(existing.join("user.ini"), b"user content").unwrap();

    for entry in ["Extras", "Extras/package.ini"] {
        build_importer_zip(&fixture.archive, "Wrapper/", &[(entry, b"package content")]);
        fixture.assert_refused_before_mutation("Extras").await;
        assert_eq!(
            fs::read(existing.join("user.ini")).unwrap(),
            b"user content"
        );
        assert!(!existing.join("package.ini").exists());
    }

    fs::remove_dir_all(&existing).unwrap();
    fs::write(&existing, b"user file").unwrap();
    build_importer_zip(
        &fixture.archive,
        "Wrapper/",
        &[("Extras/package.ini", b"package content")],
    );
    fixture.assert_refused_before_mutation("Extras").await;
    assert_eq!(fs::read(existing).unwrap(), b"user file");
}

#[tokio::test]
async fn root_conflicts_use_the_filesystems_path_lookup() {
    let fixture = Fixture::new().await;
    let user_file = fixture.game.join("readme.txt");
    let archive_name = fixture.game.join("README.TXT");
    fs::write(&user_file, b"user bytes").unwrap();
    build_importer_zip(&fixture.archive, "", &[("README.TXT", b"package bytes")]);
    // Windows (and default macOS) resolve the two spellings to the same
    // entry. A case-sensitive volume can safely hold both names.
    match fs::symlink_metadata(&archive_name) {
        Ok(_) => fixture.assert_refused_before_mutation("README.TXT").await,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fixture.install().await.unwrap();
            assert_eq!(fs::read(archive_name).unwrap(), b"package bytes");
        }
        Err(error) => panic!("could not determine volume case behavior: {error}"),
    }
    assert_eq!(fs::read(user_file).unwrap(), b"user bytes");
}

#[tokio::test]
async fn root_conflicts_preserve_live_and_dangling_directory_links() {
    let fixture = Fixture::new().await;
    let target = fixture.tmp.path().join("outside");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("user.ini"), b"outside bytes").unwrap();
    let link = fixture.game.join("Extras");
    junction::create(&link, &target).unwrap();
    build_importer_zip(
        &fixture.archive,
        "",
        &[("Extras/new.ini", b"package bytes")],
    );

    fixture.assert_refused_before_mutation("Extras").await;
    assert!(fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read(target.join("user.ini")).unwrap(), b"outside bytes");
    assert!(!target.join("new.ini").exists());

    fs::remove_dir_all(&target).unwrap();
    fixture.assert_refused_before_mutation("Extras").await;
    assert!(fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(!target.exists());
    junction::remove(&link).unwrap();
}

#[tokio::test]
async fn clean_root_additions_and_mods_merge_survive_normal_install_and_rollback() {
    let fixture = Fixture::new().await;
    let mods = fixture.game.join("Mods");
    fs::create_dir(&mods).unwrap();
    fs::write(mods.join("user.ini"), b"user mod").unwrap();
    let enabled_target = fixture.tmp.path().join("enabled-mod");
    fs::create_dir(&enabled_target).unwrap();
    fs::write(enabled_target.join("mod.ini"), b"enabled mod").unwrap();
    let enabled_link = mods.join("enabled");
    junction::create(&enabled_link, &enabled_target).unwrap();
    fs::write(fixture.game.join("personal.txt"), b"personal").unwrap();
    build_importer_zip(
        &fixture.archive,
        "",
        &[
            ("README.md", b"package notes"),
            ("Extras/sample.ini", b"sample"),
            ("Mods/user.ini", b"shipped mod"),
            ("Mods/example.ini", b"example"),
            ("Mods/enabled/mod.ini", b"shipped replacement"),
            ("Mods/enabled/new.ini", b"shipped addition"),
        ],
    );
    let report = fixture.install().await.unwrap();
    let backup = report.backup_dir.unwrap();
    assert_eq!(
        fs::read(fixture.game.join("Core/new.ini")).unwrap(),
        b"new core"
    );
    assert_eq!(fs::read(mods.join("user.ini")).unwrap(), b"user mod");
    assert_eq!(fs::read(mods.join("example.ini")).unwrap(), b"example");
    assert_eq!(
        fs::read(enabled_target.join("mod.ini")).unwrap(),
        b"enabled mod"
    );
    assert!(!enabled_target.join("new.ini").exists());
    assert_eq!(
        fs::read(fixture.game.join("README.md")).unwrap(),
        b"package notes"
    );
    assert_eq!(
        fs::read(fixture.game.join("Extras/sample.ini")).unwrap(),
        b"sample"
    );
    assert!(!backup.join("README.md").exists());
    assert!(!backup.join("Extras").exists());
    assert!(!backup.join("Mods").exists());
    let sidecar: serde_json::Value =
        serde_json::from_slice(&fs::read(importer::provenance_path(&backup)).unwrap()).unwrap();
    assert_eq!(
        sidecar["absent_entries"],
        serde_json::json!(["d3d11.dll", "d3dcompiler_46.dll", "ShaderCache"])
    );

    fixture
        .core
        .rollback_importer(GameCode::Gimi)
        .await
        .unwrap()
        .unwrap();
    fixture.assert_old_importer();
    assert_eq!(
        fs::read(fixture.game.join("README.md")).unwrap(),
        b"package notes"
    );
    assert_eq!(
        fs::read(fixture.game.join("Extras/sample.ini")).unwrap(),
        b"sample"
    );
    assert_eq!(
        fs::read(fixture.game.join("personal.txt")).unwrap(),
        b"personal"
    );
    assert_eq!(fs::read(mods.join("user.ini")).unwrap(), b"user mod");
    assert!(fs::symlink_metadata(&enabled_link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        fs::read(enabled_target.join("mod.ini")).unwrap(),
        b"enabled mod"
    );
    junction::remove(&enabled_link).unwrap();
}

#[tokio::test]
async fn collision_appearing_after_backup_starts_preserves_user_bytes_on_retry() {
    let mut fixture = Fixture::new().await;
    let readme = fixture.game.join("README.txt");
    let late_file = readme.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let fired_by_hook = Arc::clone(&fired);
    fixture.core = fixture.core.with_crash_hook(Arc::new(move |point| {
        if point == importer::BACKUP_AFTER_ENTRY_TEST_SEAM
            && !fired_by_hook.swap(true, Ordering::SeqCst)
        {
            fs::write(&late_file, b"late user bytes").unwrap();
        }
    }));
    build_importer_zip(&fixture.archive, "", &[("README.txt", b"package bytes")]);
    let message = fixture
        .install()
        .await
        .expect_err("late root collision")
        .to_string();
    assert!(fired.load(Ordering::SeqCst));
    assert!(
        message.contains("README.txt") && message.contains("move or rename"),
        "{message}"
    );
    assert_eq!(fs::read(&readme).unwrap(), b"late user bytes");

    fixture
        .core
        .retry_importer_evacuation_recovery(GameCode::Gimi)
        .await
        .unwrap();
    fixture.assert_old_importer();
    // Failed publication leaves staging intact. A retry is still refused
    // before changing any live importer bytes or the conflicting user file.
    let retry = fixture
        .install()
        .await
        .expect_err("still occupied")
        .to_string();
    assert!(retry.contains("README.txt") && retry.contains("move or rename"));
    fixture.assert_old_importer();
    assert_eq!(fs::read(&readme).unwrap(), b"late user bytes");
    let saved = fixture.game.join("saved-notes.txt");
    fs::rename(&readme, &saved).unwrap();
    fixture.install().await.unwrap();
    assert_eq!(fs::read(saved).unwrap(), b"late user bytes");
    assert_eq!(fs::read(readme).unwrap(), b"package bytes");
}

#[tokio::test]
async fn managed_name_case_variants_must_resolve_to_the_evacuated_entry() {
    let fixture = Fixture::new().await;
    let alternate = fixture.game.join("CORE");
    build_importer_zip(&fixture.archive, "", &[("CORE/extra.ini", b"extra core")]);
    match fs::create_dir(&alternate) {
        Ok(()) => {
            // On a case-sensitive volume CORE is a distinct entry from the
            // fixed backup spelling Core, even though the names fold alike.
            fs::write(alternate.join("user.ini"), b"unbacked user bytes").unwrap();
            fixture.assert_refused_before_mutation("CORE").await;
            assert_eq!(
                fs::read(alternate.join("user.ini")).unwrap(),
                b"unbacked user bytes"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // Ordinary NTFS casing aliases are genuinely evacuated by the
            // fixed backup plan and are still supported.
            let report = fixture.install().await.unwrap();
            assert_eq!(
                fs::read(alternate.join("extra.ini")).unwrap(),
                b"extra core"
            );
            assert_eq!(
                fs::read(report.backup_dir.unwrap().join("Core/old.ini")).unwrap(),
                b"old core"
            );
        }
        Err(error) => panic!("could not determine volume case behavior: {error}"),
    }
}

#[tokio::test]
async fn legacy_backup_does_not_claim_unrecognized_live_root_entries() {
    let fixture = Fixture::new().await;
    fs::write(fixture.game.join("README.txt"), b"live user notes").unwrap();
    let legacy = fixture.tmp.path().join("backups/gimi/20260601T000000");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("d3dx.ini"), b"older config").unwrap();
    fs::write(legacy.join("legacy-extra.txt"), b"older extra").unwrap();
    // A historical provenance record has no explicit absence metadata.
    // It covers the original fixed set, which never included README.txt.
    fs::write(
        importer::provenance_path(&legacy),
        br#"{"version":null,"origin":null}"#,
    )
    .unwrap();
    fixture
        .core
        .rollback_importer(GameCode::Gimi)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fs::read(fixture.game.join("README.txt")).unwrap(),
        b"live user notes"
    );
    assert_eq!(
        fs::read(fixture.game.join("legacy-extra.txt")).unwrap(),
        b"older extra"
    );
    assert_eq!(
        fs::read(fixture.game.join("d3dx.ini")).unwrap(),
        b"older config"
    );
    assert_eq!(
        fs::read(legacy.join("legacy-extra.txt")).unwrap(),
        b"older extra"
    );
}

#[tokio::test]
async fn a_hard_link_to_a_managed_file_is_still_a_separate_root_entry() {
    let fixture = Fixture::new().await;
    let readme = fixture.game.join("README.txt");
    fs::hard_link(fixture.game.join("d3dx.ini"), &readme).unwrap();
    build_importer_zip(&fixture.archive, "", &[("README.txt", b"package bytes")]);
    fixture.assert_refused_before_mutation("README.txt").await;
    assert_eq!(fs::read(readme).unwrap(), b"old importer");
}

#[tokio::test]
async fn first_install_also_refuses_a_user_root_collision_without_a_backup() {
    let fixture = Fixture::new().await;
    fs::remove_file(fixture.game.join("d3dx.ini")).unwrap();
    fs::remove_dir_all(fixture.game.join("Core")).unwrap();
    fs::remove_dir_all(fixture.game.join("ShaderFixes")).unwrap();
    let user_file = fixture.game.join("README.txt");
    fs::write(&user_file, b"user notes").unwrap();
    build_importer_zip(&fixture.archive, "", &[("README.txt", b"package notes")]);

    let error = fixture
        .install()
        .await
        .expect_err("first install must refuse the collision");
    assert!(error.to_string().contains("README.txt"));
    assert_eq!(fs::read(&user_file).unwrap(), b"user notes");
    assert!(!fixture.game.join("d3dx.ini").exists());
    assert!(!fixture.game.join("Core").exists());
    assert!(!fixture.game.join("ShaderFixes").exists());
    assert!(!fixture.game.join(".gmm-staging").exists());

    let saved = fixture.game.join("user-notes.txt");
    fs::rename(&user_file, &saved).unwrap();
    assert!(fixture.install().await.unwrap().backup_dir.is_none());
    assert_eq!(fs::read(saved).unwrap(), b"user notes");
    assert_eq!(fs::read(user_file).unwrap(), b"package notes");
}

#[tokio::test]
async fn archive_cannot_replace_the_install_staging_root() {
    let fixture = Fixture::new().await;
    let staging = fixture.game.join(".gmm-staging");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("sentinel.txt"), b"existing staging bytes").unwrap();
    build_importer_zip(
        &fixture.archive,
        "",
        &[(".gmm-staging/new.ini", b"package bytes")],
    );
    let error = fixture
        .install()
        .await
        .expect_err("the staging root must be reserved");
    assert!(error.to_string().contains("reserved staging name"));
    fixture.assert_old_importer();
    assert_eq!(
        fs::read(staging.join("sentinel.txt")).unwrap(),
        b"existing staging bytes"
    );
    assert!(!staging.join("new.ini").exists());
}

#[tokio::test]
async fn repeated_normal_installs_of_all_recorded_layouts_keep_live_optional_readmes() {
    #[derive(serde::Deserialize)]
    struct Layout {
        game: String,
        entries: Vec<String>,
    }
    let layouts: Vec<Layout> =
        serde_json::from_str(include_str!("fixtures/importer_package_layouts.json")).unwrap();
    assert_eq!(layouts.len(), 6);
    for layout in layouts {
        let game_code: GameCode = layout.game.parse().unwrap();
        let tmp = TempDir::new().unwrap();
        let core = Core::new(
            tmp.path().join("library"),
            &format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display()),
        )
        .await
        .unwrap();
        let game = tmp.path().join("games/title/game");
        core.set_game_install_path(game_code, support::seed_game_install(game_code, &game))
            .await
            .unwrap();
        let readme = game.join("README.md");
        let has_readme = layout.entries.iter().any(|name| name == "README.md");
        assert_eq!(
            has_readme,
            matches!(game_code, GameCode::Wwmi | GameCode::Efmi)
        );
        let archive = tmp.path().join("package.zip");
        for version in 1..=3 {
            let mut writer = ZipWriter::new(File::create(&archive).unwrap());
            let options = SimpleFileOptions::default();
            for entry in &layout.entries {
                if entry.ends_with('/') {
                    writer.add_directory(entry, options).unwrap();
                } else {
                    writer.start_file(entry, options).unwrap();
                    writer
                        .write_all(format!("; synthetic version {version}\n").as_bytes())
                        .unwrap();
                }
            }
            writer.finish().unwrap();
            let report = core
                .install_importer_from_local_zip(game_code, &archive, "gmm.exe")
                .await
                .unwrap_or_else(|e| panic!("{} version {version}: {e}", layout.game));
            assert_eq!(report.backup_dir.is_some(), version > 1);
            let config = fs::read_to_string(game.join("d3dx.ini")).unwrap();
            assert!(
                config.contains(&format!("synthetic version {version}"))
                    && config.contains("loader = gmm.exe")
            );
            if has_readme {
                if version <= 2 {
                    assert_eq!(fs::read(&readme).unwrap(), b"; synthetic version 1\n");
                    if version == 2 {
                        fs::write(&readme, b"custom user notes").unwrap();
                    }
                } else {
                    assert_eq!(fs::read(&readme).unwrap(), b"custom user notes");
                }
            }
        }
    }
}

#[tokio::test]
async fn readme_md_directory_is_not_an_optional_document() {
    let fixture = Fixture::new().await;
    fs::create_dir(fixture.game.join("README.md")).unwrap();
    fs::write(fixture.game.join("README.md/user.ini"), b"user data").unwrap();
    build_importer_zip(
        &fixture.archive,
        "",
        &[("README.md/package.ini", b"package data")],
    );
    fixture.assert_refused_before_mutation("README.md").await;
    assert_eq!(
        fs::read(fixture.game.join("README.md/user.ini")).unwrap(),
        b"user data"
    );
}

#[tokio::test]
async fn late_managed_file_and_directory_preserve_the_backup_and_require_recovery() {
    for (name, old_path, old_data) in [
        ("d3dx.ini", "d3dx.ini", b"old importer".as_slice()),
        ("Core", "Core/old.ini", b"old core".as_slice()),
    ] {
        let mut fixture = Fixture::new().await;
        let late = fixture.game.join(name);
        let path = late.clone();
        let fired = Arc::new(AtomicBool::new(false));
        let hook_fired = Arc::clone(&fired);
        fixture.core = fixture.core.with_crash_hook(Arc::new(move |point| {
            if point == importer::BACKUP_AFTER_ENTRY_TEST_SEAM
                && !path.exists()
                && !hook_fired.swap(true, Ordering::SeqCst)
            {
                if name == "Core" {
                    fs::create_dir(&path).unwrap();
                    fs::write(path.join("user.ini"), b"late user directory").unwrap();
                } else {
                    fs::write(&path, b"late user file").unwrap();
                }
            }
        }));
        build_importer_zip(&fixture.archive, "", &[]);
        let error = fixture
            .install()
            .await
            .expect_err("late managed conflict")
            .to_string();
        assert!(fired.load(Ordering::SeqCst));
        assert!(
            error.contains(name)
                && error.contains("move or rename")
                && error.contains("complete Model Importer recovery"),
            "{error}"
        );
        let recovery = fixture
            .core
            .importer_evacuation_recovery(GameCode::Gimi)
            .await
            .unwrap()
            .unwrap();
        let backup = recovery.backup_path;
        assert_eq!(fs::read(backup.join(old_path)).unwrap(), old_data);
        let late_bytes = || {
            if name == "Core" {
                fs::read(late.join("user.ini")).unwrap()
            } else {
                fs::read(&late).unwrap()
            }
        };
        let expected = if name == "Core" {
            b"late user directory".as_slice()
        } else {
            b"late user file".as_slice()
        };
        assert_eq!(late_bytes(), expected);
        let blocked = fixture
            .core
            .retry_importer_evacuation_recovery(GameCode::Gimi)
            .await
            .expect_err("recovery must not replace late contents");
        assert!(
            blocked
                .to_string()
                .contains("differs from its recorded backup"),
            "{blocked}"
        );
        assert_eq!(late_bytes(), expected);
        assert_eq!(fs::read(backup.join(old_path)).unwrap(), old_data);
        let saved = fixture.game.join(format!("preserved-{name}"));
        fs::rename(&late, &saved).unwrap();
        let arrived_again = Arc::new(AtomicBool::new(false));
        let hook_arrival = Arc::clone(&arrived_again);
        let path = late.clone();
        fixture.core = fixture.core.with_crash_hook(Arc::new(move |point| {
            if point == importer::RECOVERY_BEFORE_RESTORE_PUBLISH_TEST_SEAM
                && !hook_arrival.swap(true, Ordering::SeqCst)
            {
                if name == "Core" {
                    fs::create_dir(&path).unwrap();
                    fs::write(path.join("user.ini"), b"second late arrival").unwrap();
                } else {
                    fs::write(&path, b"second late arrival").unwrap();
                }
            }
        }));
        let blocked = fixture
            .core
            .retry_importer_evacuation_recovery(GameCode::Gimi)
            .await
            .expect_err("restore publication must refuse the new arrival");
        assert!(arrived_again.load(Ordering::SeqCst));
        assert!(blocked.to_string().contains("during recovery"), "{blocked}");
        assert_eq!(late_bytes(), b"second late arrival");
        assert_eq!(fs::read(backup.join(old_path)).unwrap(), old_data);
        let saved_again = fixture.game.join(format!("preserved-second-{name}"));
        fs::rename(&late, &saved_again).unwrap();
        fixture
            .core
            .retry_importer_evacuation_recovery(GameCode::Gimi)
            .await
            .unwrap();
        assert_eq!(
            if name == "Core" {
                fs::read(saved_again.join("user.ini")).unwrap()
            } else {
                fs::read(saved_again).unwrap()
            },
            b"second late arrival"
        );
        fixture.assert_old_importer();
        assert_eq!(
            if name == "Core" {
                fs::read(saved.join("user.ini")).unwrap()
            } else {
                fs::read(saved).unwrap()
            },
            expected
        );
    }
}

#[tokio::test]
async fn late_mods_file_and_link_are_preserved_during_normal_install() {
    for directory_link in [false, true] {
        let mut fixture = Fixture::new().await;
        let mods = fixture.game.join("Mods");
        fs::create_dir(&mods).unwrap();
        let outside = fixture.tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("user.ini"), b"outside bytes").unwrap();
        let late = mods.join("Example");
        let late_for_hook = late.clone();
        let outside_for_hook = outside.clone();
        let fired = Arc::new(AtomicBool::new(false));
        let hook_fired = Arc::clone(&fired);
        fixture.core = fixture.core.with_crash_hook(Arc::new(move |point| {
            if point == importer::MODS_BEFORE_PUBLISH_TEST_SEAM
                && !hook_fired.swap(true, Ordering::SeqCst)
            {
                if directory_link {
                    junction::create(&late_for_hook, &outside_for_hook).unwrap();
                } else {
                    fs::write(&late_for_hook, b"late mod file").unwrap();
                }
            }
        }));
        let archive_name = if directory_link {
            "Mods/Example/user.ini"
        } else {
            "Mods/Example"
        };
        build_importer_zip(&fixture.archive, "", &[(archive_name, b"package bytes")]);
        let err = fixture
            .install()
            .await
            .expect_err("late Mods conflict")
            .to_string();
        assert!(fired.load(Ordering::SeqCst));
        assert!(
            err.contains("Example") && err.contains("move or rename"),
            "{err}"
        );
        assert_eq!(
            fs::read(outside.join("user.ini")).unwrap(),
            b"outside bytes"
        );
        assert!(fixture
            .core
            .importer_evacuation_recovery(GameCode::Gimi)
            .await
            .unwrap()
            .is_some());
        if directory_link {
            assert!(fs::symlink_metadata(&late)
                .unwrap()
                .file_type()
                .is_symlink());
            assert_eq!(fs::read(late.join("user.ini")).unwrap(), b"outside bytes");
            junction::remove(&late).unwrap(); // Remove only the test-created link during fixture cleanup.
        } else {
            assert_eq!(fs::read(&late).unwrap(), b"late mod file");
        }
    }
}

#[tokio::test]
async fn newly_inserted_mods_parent_link_is_not_followed() {
    let mut fixture = Fixture::new().await;
    let nested = fixture.game.join("Mods/Example");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("old.ini"), b"old mod").unwrap();
    let saved = fixture.game.join("Mods/saved-original");
    let outside = fixture.tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let (nested_for_hook, saved_for_hook, outside_for_hook) =
        (nested.clone(), saved.clone(), outside.clone());
    let fired = Arc::new(AtomicBool::new(false));
    let hook_fired = Arc::clone(&fired);
    fixture.core = fixture.core.with_crash_hook(Arc::new(move |point| {
        if point == importer::MODS_BEFORE_DESCEND_TEST_SEAM
            && !hook_fired.swap(true, Ordering::SeqCst)
        {
            fs::rename(&nested_for_hook, &saved_for_hook).unwrap();
            junction::create(&nested_for_hook, &outside_for_hook).unwrap();
        }
    }));
    build_importer_zip(
        &fixture.archive,
        "",
        &[("Mods/Example/new.ini", b"package bytes")],
    );
    fixture
        .install()
        .await
        .expect_err("the new parent link must not be followed");
    assert!(fired.load(Ordering::SeqCst));
    assert!(fs::symlink_metadata(&nested)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(!outside.join("new.ini").exists());
    assert_eq!(fs::read(saved.join("old.ini")).unwrap(), b"old mod");
    assert!(fixture
        .core
        .importer_evacuation_recovery(GameCode::Gimi)
        .await
        .unwrap()
        .is_some());
    junction::remove(&nested).unwrap(); // Only the generated fixture link.
}
