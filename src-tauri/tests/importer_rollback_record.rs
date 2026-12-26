//! Issue #126 — after a rollback, GMM's record describes what is
//! actually on disk.
//!
//! Rollback restored the previous package into the game directory and
//! left the recorded version and Importer Origin pointing at the install
//! it had just undone. That is the disk-versus-database disagreement the
//! origin-change path (#110) exists to prevent, still open on this path,
//! and the Importer Origin work made it materially worse: the recorded
//! origin drives pin clearing and the change-proposal logic, so rolling
//! back an origin switch left GMM believing the game was on the new
//! origin while the disk held the old package — and the proposal logic
//! then reported nothing to propose, because as far as the database was
//! concerned the switch had already happened.
//!
//! The wrinkle the brief flags is real: a backup is a pile of files and
//! carries no provenance of its own. GMM now writes what it knew about
//! the install being replaced *beside* the backup at install time, and
//! rollback reads it. When there is nothing to read — a backup taken by
//! an older GMM, or files that predate GMM entirely — the record becomes
//! **unknown**, which is a first-class state (#99) and strictly better
//! than a confident wrong answer.

mod support;

use gmm_lib::core::importer::{self, Endpoints};
use gmm_lib::core::importer_origin::{ImporterOrigin, InstalledOrigin};
use gmm_lib::core::{Core, GameCode};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn db_url(tmp: &TempDir) -> String {
    format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display())
}

async fn fresh_core(tmp: &TempDir) -> Core {
    Core::new(tmp.path().join("library"), &db_url(tmp))
        .await
        .expect("init")
}

fn game_dir(tmp: &TempDir) -> PathBuf {
    tmp.path().join("Genshin")
}

fn backups_root(tmp: &TempDir) -> PathBuf {
    tmp.path().join("backups").join("gimi")
}

fn origin_a() -> ImporterOrigin {
    ImporterOrigin::github(
        "SilentNightSound",
        "GIMI-Package",
        r"GIMI-PACKAGE-v\d+\.\d+\.\d+\.zip",
    )
}

fn origin_b() -> ImporterOrigin {
    ImporterOrigin::github("someone", "GIMI-Fork", r"GIMI-PACKAGE-v\d+\.\d+\.\d+\.zip")
}

fn opts() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)
}

/// A minimal archive with the shape `validate_importer_archive` accepts.
/// `marker` goes into `Core/library.ini` so a test can tell which
/// package is currently deployed.
fn build_importer_zip(zip_path: &Path, marker: &str) {
    let mut zw = ZipWriter::new(File::create(zip_path).expect("create zip"));
    zw.add_directory("Core", opts()).expect("core dir");
    zw.start_file("Core/library.ini", opts()).expect("core ini");
    zw.write_all(marker.as_bytes()).expect("write core");
    zw.add_directory("ShaderFixes", opts()).expect("shaders");
    zw.start_file("d3dx.ini", opts()).expect("d3dx");
    zw.write_all(b"[Loader]\nloader = XXMI Launcher.exe\n")
        .expect("write d3dx");
    zw.finish().expect("finish zip");
}

struct FakeUpstream {
    server: mockito::ServerGuard,
    _mocks: Vec<mockito::Mock>,
}

impl FakeUpstream {
    async fn start(origin: &ImporterOrigin, tag: &str, asset: &str, bytes: Vec<u8>) -> Self {
        let mut server = mockito::Server::new_async().await;
        let asset_url = format!("{}/download/{asset}", server.url());
        let body = serde_json::json!({
            "tag_name": tag,
            "assets": [{ "name": asset, "browser_download_url": asset_url }],
        })
        .to_string();
        let releases = server
            .mock(
                "GET",
                format!("/repos/{}/releases/latest", origin.repo_slug()).as_str(),
            )
            .with_status(200)
            .with_body(body)
            .create_async()
            .await;
        let download = server
            .mock("GET", format!("/download/{asset}").as_str())
            .with_status(200)
            .with_body(bytes)
            .create_async()
            .await;
        Self {
            server,
            _mocks: vec![releases, download],
        }
    }

    fn endpoints(&self) -> Endpoints {
        Endpoints {
            api_base: self.server.url(),
        }
    }
}

/// Install `origin` at `tag` through the real install path.
async fn install(core: &Core, tmp: &TempDir, origin: &ImporterOrigin, tag: &str, marker: &str) {
    let zip = tmp.path().join(format!("{tag}.zip"));
    build_importer_zip(&zip, marker);
    let bytes = fs::read(&zip).expect("read zip");

    core.set_importer_origin_override(GameCode::Gimi, Some(origin))
        .await
        .expect("set origin");
    let upstream =
        FakeUpstream::start(origin, tag, &format!("GIMI-PACKAGE-{tag}.zip"), bytes).await;
    core.install_importer_with_endpoints(GameCode::Gimi, &upstream.endpoints())
        .await
        .expect("install");
}

#[tokio::test]
async fn rolling_back_an_origin_switch_stops_the_record_describing_the_undone_install() {
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game_dir(&tmp)),
    )
    .await
    .expect("set install path");

    install(&core, &tmp, &origin_a(), "v8.8.9", "; package A\n").await;
    install(&core, &tmp, &origin_b(), "v1.4.4", "; package B\n").await;

    assert_eq!(
        core.installed_importer_origin(GameCode::Gimi)
            .await
            .expect("read"),
        InstalledOrigin::Known(origin_b()),
        "precondition: the second install is what GMM has recorded",
    );

    let restored = core
        .rollback_importer(GameCode::Gimi)
        .await
        .expect("rollback")
        .expect("a backup exists to roll back to");
    assert!(restored.is_dir());

    // The disk now holds package A again…
    assert_eq!(
        fs::read_to_string(game_dir(&tmp).join("Core/library.ini")).expect("read deployed Core"),
        "; package A\n",
    );
    // …so the record must not still say B.
    let recorded = core
        .installed_importer_origin(GameCode::Gimi)
        .await
        .expect("read");
    assert_ne!(
        recorded,
        InstalledOrigin::Known(origin_b()),
        "the record must not describe the install that was just undone",
    );

    // And the honest answer here is **unknown**, not A. Switching the
    // override off A already invalidated the record of A's install
    // (#110) — deliberately, because the game directory then held a
    // package GMM no longer had a record for. So by the time B was
    // installed there was nothing left to write into the backup's
    // provenance, and claiming A now would mean GMM remembering
    // something it had decided to discard. Unknown is a first-class
    // state (#99) and is what the brief calls the acceptable outcome
    // when provenance cannot be determined.
    assert_eq!(
        recorded,
        InstalledOrigin::Unknown,
        "GMM discarded A's record when the origin moved, so it cannot claim A back",
    );
    assert_eq!(
        core.installed_importer_version(GameCode::Gimi)
            .await
            .expect("read"),
        None,
    );
}

#[tokio::test]
async fn rolling_back_a_version_update_restores_the_exact_previous_install() {
    // The common rollback: "this importer update broke my mods". Same
    // Importer Origin throughout, so nothing invalidated the record and
    // GMM knows precisely what it replaced — the case where provenance
    // pays for itself.
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game_dir(&tmp)),
    )
    .await
    .expect("set install path");

    install(&core, &tmp, &origin_a(), "v8.8.8", "; package A, older\n").await;
    core.set_importer_pinned(GameCode::Gimi, Some("v8.8.8"))
        .await
        .expect("pin");
    install(&core, &tmp, &origin_a(), "v8.8.9", "; package A, newer\n").await;

    assert_eq!(
        core.installed_importer_version(GameCode::Gimi)
            .await
            .expect("read"),
        Some("v8.8.9".to_string()),
        "precondition: the newer version is what GMM has recorded",
    );

    core.rollback_importer(GameCode::Gimi)
        .await
        .expect("rollback")
        .expect("a backup exists");

    assert_eq!(
        fs::read_to_string(game_dir(&tmp).join("Core/library.ini")).expect("read"),
        "; package A, older\n",
    );
    assert_eq!(
        core.installed_importer_version(GameCode::Gimi)
            .await
            .expect("read"),
        Some("v8.8.8".to_string()),
        "the record has to describe the package now on disk",
    );
    assert_eq!(
        core.installed_importer_origin(GameCode::Gimi)
            .await
            .expect("read"),
        InstalledOrigin::Known(origin_a()),
    );
    assert_eq!(
        core.importer_pinned(GameCode::Gimi)
            .await
            .expect("read pin"),
        Some("v8.8.8".to_string()),
        "the origin never moved, so the pin is still meaningful and is left alone",
    );
}

#[tokio::test]
async fn rollback_saves_the_edited_current_importer_as_a_restorable_backup() {
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    let game = game_dir(&tmp);
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game),
    )
    .await
    .expect("set install path");
    install(&core, &tmp, &origin_a(), "v8.8.8", "; package A\n").await;
    let a_config = fs::read(game.join("d3dx.ini")).unwrap();
    install(&core, &tmp, &origin_a(), "v8.8.9", "; package B\n").await;
    let edited = b"[Loader]\r\nloader = gmm.exe\r\n; user config\r\n";
    fs::write(game.join("d3dx.ini"), edited).unwrap();
    fs::write(game.join("Core/custom.ini"), b"custom B").unwrap();
    fs::create_dir_all(game.join("Mods/user")).unwrap();
    fs::write(game.join("Mods/user/mod.ini"), b"user mod").unwrap();
    fs::write(game.join("unknown.txt"), b"user file").unwrap();

    let selected = importer::latest_backup(&backups_root(&tmp))
        .unwrap()
        .unwrap();
    let empty = backups_root(&tmp).join("99990101T000002");
    fs::create_dir(&empty).unwrap();
    let partial = backups_root(&tmp).join("99990101T000001");
    fs::create_dir(&partial).unwrap();
    fs::write(partial.join("d3dx.ini"), b"partial").unwrap();
    fs::create_dir(partial.join(".gmm-copy-Core")).unwrap();
    let remnant = backups_root(&tmp).join("99990101T000003");
    fs::create_dir(&remnant).unwrap();
    fs::write(remnant.join("d3dx.ini"), b"remnant").unwrap();
    fs::write(
        remnant.with_file_name("99990101T000003.gmm-recovery-remnant"),
        b"retained",
    )
    .unwrap();

    let previous = core
        .rollback_importer(GameCode::Gimi)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        previous, selected,
        "newer empty and incomplete directories must be skipped"
    );
    assert_eq!(fs::read(selected.join("d3dx.ini")).unwrap(), a_config);
    assert_eq!(fs::read(partial.join("d3dx.ini")).unwrap(), b"partial");
    assert_eq!(fs::read(remnant.join("d3dx.ini")).unwrap(), b"remnant");
    assert_eq!(fs::read(game.join("d3dx.ini")).unwrap(), a_config);
    assert_eq!(
        fs::read(game.join("Core/library.ini")).unwrap(),
        b"; package A\n"
    );
    assert!(!game.join("Core/custom.ini").exists());
    let saved = gmm_lib::core::importer::latest_backup(&backups_root(&tmp))
        .unwrap()
        .unwrap();
    assert_ne!(saved, previous);
    assert_eq!(fs::read(saved.join("d3dx.ini")).unwrap(), edited);
    assert_eq!(
        fs::read(saved.join("Core/library.ini")).unwrap(),
        b"; package B\n"
    );
    assert_eq!(
        fs::read(saved.join("Core/custom.ini")).unwrap(),
        b"custom B"
    );
    assert!(saved.join("ShaderFixes").is_dir());
    let provenance = gmm_lib::core::importer::read_backup_provenance(&saved).unwrap();
    assert_eq!(provenance.version.as_deref(), Some("v8.8.9"));
    assert_eq!(provenance.origin, Some(origin_a()));
    assert_eq!(
        core.installed_importer_version(GameCode::Gimi)
            .await
            .unwrap()
            .as_deref(),
        Some("v8.8.8")
    );
    assert_eq!(
        fs::read(game.join("Mods/user/mod.ini")).unwrap(),
        b"user mod"
    );
    assert_eq!(fs::read(game.join("unknown.txt")).unwrap(), b"user file");
    core.rollback_importer(GameCode::Gimi)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fs::read(game.join("d3dx.ini")).unwrap(), edited);
    assert_eq!(fs::read(game.join("Core/custom.ini")).unwrap(), b"custom B");
    assert_eq!(
        core.installed_importer_version(GameCode::Gimi)
            .await
            .unwrap()
            .as_deref(),
        Some("v8.8.9")
    );
}

const LEGACY_LIVE_CONFIG: &[u8] = b"[Loader]\r\nloader = gmm.exe\r\n; edited B\r\n";
const LEGACY_LIVE_CORE: &[u8] = b"custom live Core\n";

async fn seed_pre_core_backup(tmp: &TempDir) -> (Core, PathBuf) {
    let core = fresh_core(tmp).await;
    let game = game_dir(tmp);
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game),
    )
    .await
    .unwrap();
    install(&core, tmp, &origin_a(), "v8.8.9", "; package B\n").await;
    fs::write(game.join("d3dx.ini"), LEGACY_LIVE_CONFIG).unwrap();
    fs::write(game.join("Core/custom.ini"), LEGACY_LIVE_CORE).unwrap();
    fs::write(game.join("ShaderFixes/new.ini"), b"new shader").unwrap();

    // v0.1.0-alpha.2 used a timestamp-only backup directory and omitted
    // Core from its backup plan. The absence of Core conveys no information
    // about the prior importer. A backup of that format is still usable.
    let legacy = backups_root(tmp).join("20260601T000000");
    fs::create_dir_all(legacy.join("ShaderFixes")).unwrap();
    fs::write(legacy.join("d3dx.ini"), b"old config\n").unwrap();
    fs::write(legacy.join("ShaderFixes/old.ini"), b"old shader").unwrap();
    (core, legacy)
}

#[tokio::test]
async fn pre_core_backup_restores_known_entries_and_preserves_unspecified_live_core() {
    let tmp = TempDir::new().unwrap();
    let (core, legacy) = seed_pre_core_backup(&tmp).await;
    let game = game_dir(&tmp);
    #[cfg(unix)]
    let original_core_inode = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(game.join("Core")).unwrap().ino()
    };

    assert_eq!(
        core.rollback_importer(GameCode::Gimi)
            .await
            .unwrap()
            .unwrap(),
        legacy
    );
    assert_eq!(
        fs::read(game.join("Core/custom.ini")).expect("legacy backup must preserve live Core"),
        LEGACY_LIVE_CORE
    );
    assert_eq!(
        fs::read(game.join("Core/library.ini")).unwrap(),
        b"; package B\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            fs::metadata(game.join("Core")).unwrap().ino(),
            original_core_inode
        );
    }
    assert_eq!(fs::read(game.join("d3dx.ini")).unwrap(), b"old config\n");
    assert_eq!(
        fs::read(game.join("ShaderFixes/old.ini")).unwrap(),
        b"old shader"
    );
    assert!(!game.join("ShaderFixes/new.ini").exists());
    assert_eq!(
        core.installed_importer_version(GameCode::Gimi)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        core.installed_importer_origin(GameCode::Gimi)
            .await
            .unwrap(),
        InstalledOrigin::Unknown
    );
    assert_eq!(fs::read(legacy.join("d3dx.ini")).unwrap(), b"old config\n");
    assert!(!legacy.join("Core").exists());

    let saved = importer::latest_backup(&backups_root(&tmp))
        .unwrap()
        .unwrap();
    assert_ne!(saved, legacy);
    assert_eq!(
        fs::read(saved.join("d3dx.ini")).unwrap(),
        LEGACY_LIVE_CONFIG
    );
    assert_eq!(
        fs::read(saved.join("Core/custom.ini")).unwrap(),
        LEGACY_LIVE_CORE
    );
    assert_eq!(
        fs::read(saved.join("ShaderFixes/new.ini")).unwrap(),
        b"new shader"
    );
    let provenance = importer::read_backup_provenance(&saved).unwrap();
    assert_eq!(provenance.version.as_deref(), Some("v8.8.9"));
    assert_eq!(provenance.origin, Some(origin_a()));
    let written: serde_json::Value =
        serde_json::from_slice(&fs::read(importer::provenance_path(&saved)).unwrap()).unwrap();
    let absent = written["absent_entries"].as_array().unwrap();
    assert!(absent.iter().any(|name| name == "ShaderCache"));
    assert!(!absent.iter().any(|name| name == "Core"));

    assert_eq!(
        core.rollback_importer(GameCode::Gimi)
            .await
            .unwrap()
            .unwrap(),
        saved
    );
    assert_eq!(fs::read(game.join("d3dx.ini")).unwrap(), LEGACY_LIVE_CONFIG);
    assert_eq!(
        fs::read(game.join("Core/custom.ini")).unwrap(),
        LEGACY_LIVE_CORE
    );
    assert_eq!(
        fs::read(game.join("ShaderFixes/new.ini")).unwrap(),
        b"new shader"
    );
    assert!(!game.join("ShaderFixes/old.ini").exists());
    assert_eq!(
        core.installed_importer_version(GameCode::Gimi)
            .await
            .unwrap()
            .as_deref(),
        Some("v8.8.9")
    );
    assert_eq!(
        core.installed_importer_origin(GameCode::Gimi)
            .await
            .unwrap(),
        InstalledOrigin::Known(origin_a())
    );
}

#[tokio::test]
async fn rollback_distinguishes_historical_provenance_from_explicit_absence() {
    // The sidecar format, not the version label or the timestamp spelling,
    // proves coverage. A newer sidecar certifies only the recorded absences.
    // An unrecognized absence field cannot authorize deletion of anything.
    for (explicit, removes_core, removes_dll) in [
        (None, true, true),
        (Some(serde_json::json!(["d3dcompiler_46.dll"])), false, true),
        (Some(serde_json::json!("invalid")), false, false),
    ] {
        let tmp = TempDir::new().unwrap();
        let (core, selected) = seed_pre_core_backup(&tmp).await;
        let game = game_dir(&tmp);
        fs::write(game.join("d3dcompiler_46.dll"), b"live dll fixture").unwrap();
        let mut sidecar = serde_json::json!({"version": "arbitrary", "origin": origin_a()});
        if let Some(explicit) = explicit {
            sidecar["absent_entries"] = explicit;
        }
        fs::write(
            importer::provenance_path(&selected),
            serde_json::to_vec(&sidecar).unwrap(),
        )
        .unwrap();

        assert_eq!(
            core.rollback_importer(GameCode::Gimi)
                .await
                .unwrap()
                .unwrap(),
            selected
        );
        assert_eq!(!game.join("Core").exists(), removes_core);
        assert_eq!(!game.join("d3dcompiler_46.dll").exists(), removes_dll);
        if !removes_core {
            assert_eq!(
                fs::read(game.join("Core/custom.ini")).unwrap(),
                LEGACY_LIVE_CORE
            );
        }
        assert_eq!(
            core.installed_importer_version(GameCode::Gimi)
                .await
                .unwrap()
                .as_deref(),
            Some("arbitrary")
        );
        let saved = importer::latest_backup(&backups_root(&tmp))
            .unwrap()
            .unwrap();
        assert_eq!(
            fs::read(saved.join("Core/custom.ini")).unwrap(),
            LEGACY_LIVE_CORE
        );
        assert_eq!(
            fs::read(saved.join("d3dcompiler_46.dll")).unwrap(),
            b"live dll fixture"
        );
        assert_eq!(
            core.rollback_importer(GameCode::Gimi)
                .await
                .unwrap()
                .unwrap(),
            saved
        );
        assert_eq!(
            fs::read(game.join("Core/custom.ini")).unwrap(),
            LEGACY_LIVE_CORE
        );
        assert_eq!(
            fs::read(game.join("d3dcompiler_46.dll")).unwrap(),
            b"live dll fixture"
        );
        assert_eq!(fs::read(game.join("d3dx.ini")).unwrap(), LEGACY_LIVE_CONFIG);
        assert_eq!(
            core.installed_importer_version(GameCode::Gimi)
                .await
                .unwrap()
                .as_deref(),
            Some("v8.8.9")
        );
    }
}

#[tokio::test]
async fn interrupted_pre_core_rollback_recovers_after_process_exit() {
    // Re-enter only this test in a child with an isolated, parent-created
    // database. exit() terminates the process without unwinding the Core or
    // its blocking task, so a durable witness really must survive startup.
    const CHILD_ROOT: &str = "GMM_TEST_LEGACY_ROLLBACK_ROOT";
    const CHILD_POINT: &str = "GMM_TEST_LEGACY_ROLLBACK_POINT";
    const EXIT_CODE: i32 = 86;
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let root = PathBuf::from(root);
        let point = std::env::var(CHILD_POINT).unwrap();
        let core = Core::new(
            root.join("library"),
            &format!("sqlite://{}/gmm.db?mode=rwc", root.display()),
        )
        .await
        .unwrap()
        .with_crash_hook(Arc::new(move |actual| {
            if actual == point {
                std::process::exit(EXIT_CODE);
            }
        }));
        core.rollback_importer(GameCode::Gimi).await.unwrap();
        panic!("expected the child to exit at the failure boundary");
    }

    for point in [
        importer::BACKUP_AFTER_ENTRY_TEST_SEAM,
        importer::ROLLBACK_BEFORE_SNAPSHOT_COMMIT_TEST_SEAM,
        importer::ROLLBACK_AFTER_APPLY_ENTRY_TEST_SEAM,
    ] {
        let tmp = TempDir::new().unwrap();
        let (core, selected) = seed_pre_core_backup(&tmp).await;
        let game = game_dir(&tmp);
        drop(core);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "interrupted_pre_core_rollback_recovers_after_process_exit",
            ])
            .env(CHILD_ROOT, tmp.path())
            .env(CHILD_POINT, point)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(EXIT_CODE), "child exits at {point}");
        // Core was never evacuated, including during the actual process exit.
        assert_eq!(
            fs::read(game.join("Core/custom.ini")).unwrap(),
            LEGACY_LIVE_CORE
        );
        assert_eq!(
            fs::read(selected.join("d3dx.ini")).unwrap(),
            b"old config\n"
        );
        let core = fresh_core(&tmp).await;
        assert!(core
            .importer_evacuation_recovery(GameCode::Gimi)
            .await
            .unwrap()
            .is_none());
        assert_eq!(fs::read(game.join("d3dx.ini")).unwrap(), LEGACY_LIVE_CONFIG);
        assert_eq!(
            fs::read(game.join("Core/custom.ini")).unwrap(),
            LEGACY_LIVE_CORE
        );
        assert_eq!(
            fs::read(game.join("ShaderFixes/new.ini")).unwrap(),
            b"new shader"
        );
        assert_eq!(
            core.installed_importer_version(GameCode::Gimi)
                .await
                .unwrap()
                .as_deref(),
            Some("v8.8.9")
        );
        assert_eq!(
            core.installed_importer_origin(GameCode::Gimi)
                .await
                .unwrap(),
            InstalledOrigin::Known(origin_a())
        );
        assert_eq!(
            importer::latest_backup(&backups_root(&tmp))
                .unwrap()
                .unwrap(),
            selected
        );
        assert_eq!(
            core.rollback_importer(GameCode::Gimi)
                .await
                .unwrap()
                .unwrap(),
            selected
        );
        assert_eq!(
            fs::read(game.join("Core/custom.ini")).unwrap(),
            LEGACY_LIVE_CORE
        );
        assert_eq!(fs::read(game.join("d3dx.ini")).unwrap(), b"old config\n");
        assert_eq!(
            core.installed_importer_version(GameCode::Gimi)
                .await
                .unwrap(),
            None
        );
        let saved = importer::latest_backup(&backups_root(&tmp))
            .unwrap()
            .unwrap();
        assert_eq!(
            fs::read(saved.join("d3dx.ini")).unwrap(),
            LEGACY_LIVE_CONFIG
        );
        assert_eq!(
            fs::read(saved.join("Core/custom.ini")).unwrap(),
            LEGACY_LIVE_CORE
        );
        assert_eq!(
            core.rollback_importer(GameCode::Gimi)
                .await
                .unwrap()
                .unwrap(),
            saved
        );
        assert_eq!(fs::read(game.join("d3dx.ini")).unwrap(), LEGACY_LIVE_CONFIG);
        assert_eq!(
            fs::read(game.join("Core/custom.ini")).unwrap(),
            LEGACY_LIVE_CORE
        );
        assert_eq!(
            core.installed_importer_version(GameCode::Gimi)
                .await
                .unwrap()
                .as_deref(),
            Some("v8.8.9")
        );
    }
}

#[tokio::test]
async fn interrupted_rollback_recovers_the_live_importer_and_can_be_retried() {
    for point in [
        importer::BACKUP_AFTER_ENTRY_TEST_SEAM,
        importer::ROLLBACK_BEFORE_SNAPSHOT_COMMIT_TEST_SEAM,
        importer::ROLLBACK_AFTER_APPLY_ENTRY_TEST_SEAM,
    ] {
        let tmp = TempDir::new().unwrap();
        let core = fresh_core(&tmp).await;
        let game = game_dir(&tmp);
        core.set_game_install_path(
            GameCode::Gimi,
            support::seed_game_install(GameCode::Gimi, &game),
        )
        .await
        .unwrap();
        install(&core, &tmp, &origin_a(), "v8.8.8", "; package A\n").await;
        fs::write(game.join("d3d11.dll"), b"old-only A").unwrap();
        install(&core, &tmp, &origin_a(), "v8.8.9", "; package B\n").await;
        let edited = b"[Loader]\nloader = gmm.exe\n; preserve edited B\n";
        fs::write(game.join("d3dx.ini"), edited).unwrap();
        fs::write(game.join("d3dcompiler_46.dll"), b"new-only B").unwrap();
        fs::create_dir_all(game.join("Mods/user")).unwrap();
        fs::write(game.join("Mods/user/mod.ini"), b"user mod").unwrap();
        fs::write(game.join("unknown.txt"), b"user file").unwrap();
        let selected = importer::latest_backup(&backups_root(&tmp))
            .unwrap()
            .unwrap();
        let fired = Arc::new(AtomicUsize::new(0));
        let hook_fired = fired.clone();
        let core = core.with_crash_hook(Arc::new(move |actual| {
            if actual == point && hook_fired.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("injected failure at {point}");
            }
        }));
        core.rollback_importer(GameCode::Gimi)
            .await
            .expect_err("injected rollback fails");
        assert_eq!(fired.load(Ordering::SeqCst), 1, "{point}");
        let pending = core
            .importer_evacuation_recovery(GameCode::Gimi)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            fs::read(selected.join("Core/library.ini")).unwrap(),
            b"; package A\n"
        );
        assert_eq!(fs::read(selected.join("d3d11.dll")).unwrap(), b"old-only A");
        if point == importer::ROLLBACK_AFTER_APPLY_ENTRY_TEST_SEAM {
            assert_eq!(fs::read(game.join("d3d11.dll")).unwrap(), b"old-only A");
            assert_eq!(
                fs::read(pending.backup_path.join("d3dx.ini")).unwrap(),
                edited
            );
        }
        assert_eq!(
            core.installed_importer_version(GameCode::Gimi)
                .await
                .unwrap()
                .as_deref(),
            Some("v8.8.9")
        );
        assert!(
            core.rollback_importer(GameCode::Gimi).await.is_err(),
            "pending witness blocks a fresh rollback"
        );

        // Retry in session once and simulate startup recovery for the other
        // failure boundaries. Neither path may consume the selected backup.
        let core = if point == importer::ROLLBACK_BEFORE_SNAPSHOT_COMMIT_TEST_SEAM {
            core.retry_importer_evacuation_recovery(GameCode::Gimi)
                .await
                .unwrap();
            core
        } else {
            drop(core);
            fresh_core(&tmp).await
        };
        assert!(core
            .importer_evacuation_recovery(GameCode::Gimi)
            .await
            .unwrap()
            .is_none());
        assert_eq!(fs::read(game.join("d3dx.ini")).unwrap(), edited);
        assert_eq!(
            fs::read(game.join("Core/library.ini")).unwrap(),
            b"; package B\n"
        );
        assert_eq!(
            fs::read(game.join("d3dcompiler_46.dll")).unwrap(),
            b"new-only B"
        );
        assert!(!game.join("d3d11.dll").exists());
        assert_eq!(
            fs::read(game.join("Mods/user/mod.ini")).unwrap(),
            b"user mod"
        );
        assert_eq!(fs::read(game.join("unknown.txt")).unwrap(), b"user file");
        assert_eq!(
            importer::latest_backup(&backups_root(&tmp))
                .unwrap()
                .unwrap(),
            selected
        );
        assert_eq!(
            core.rollback_importer(GameCode::Gimi)
                .await
                .unwrap()
                .unwrap(),
            selected
        );
        assert_eq!(
            fs::read(game.join("Core/library.ini")).unwrap(),
            b"; package A\n"
        );
        assert_eq!(fs::read(game.join("d3d11.dll")).unwrap(), b"old-only A");
        assert!(!game.join("d3dcompiler_46.dll").exists());
        let saved = importer::latest_backup(&backups_root(&tmp))
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(saved.join("d3dx.ini")).unwrap(), edited);
        assert_eq!(
            fs::read(saved.join("d3dcompiler_46.dll")).unwrap(),
            b"new-only B"
        );
        assert_eq!(
            importer::read_backup_provenance(&saved)
                .unwrap()
                .version
                .as_deref(),
            Some("v8.8.9")
        );
    }
}

#[tokio::test]
async fn a_rollback_with_no_provenance_records_unknown_rather_than_guessing() {
    // A backup taken by a GMM that predates provenance, or a game
    // directory GMM never installed into. There is no honest answer
    // available, and unknown is a real state — a confident wrong one is
    // what the pin logic and the proposal logic would then trust.
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game_dir(&tmp)),
    )
    .await
    .expect("set install path");

    // A hand-made backup with nothing beside it.
    let backup = backups_root(&tmp).join("20250101T000000");
    fs::create_dir_all(backup.join("Core")).expect("backup dir");
    fs::write(backup.join("Core/library.ini"), b"; hand-installed\n").expect("core");
    fs::write(backup.join("d3dx.ini"), b"[Loader]\nloader = gmm.exe\n").expect("d3dx");

    fs::create_dir_all(backup.join("Mods/stranded")).unwrap();
    fs::write(backup.join("Mods/stranded/mod.ini"), b"old mod").unwrap();
    fs::write(backup.join("Mods/shared.ini"), b"older mod").unwrap();
    let library_mod = tmp.path().join("library/legacy-mod");
    fs::create_dir_all(&library_mod).unwrap();
    fs::write(library_mod.join("mod.ini"), b"linked mod").unwrap();
    gmm_lib::core::junction::create(&backup.join("Mods/linked"), &library_mod).unwrap();
    fs::create_dir_all(game_dir(&tmp).join("Mods")).unwrap();
    fs::write(game_dir(&tmp).join("Mods/shared.ini"), b"live mod").unwrap();
    fs::write(backup.join("unknown.txt"), b"older file").unwrap();
    fs::write(game_dir(&tmp).join("unknown.txt"), b"live file").unwrap();

    core.record_importer_install(GameCode::Gimi, "v1.4.4", &origin_b())
        .await
        .expect("record");
    core.set_importer_pinned(GameCode::Gimi, Some("v1.4.4"))
        .await
        .expect("pin");

    core.rollback_importer(GameCode::Gimi)
        .await
        .expect("rollback")
        .expect("the backup is found");

    assert_eq!(
        fs::read(game_dir(&tmp).join("Mods/stranded/mod.ini")).unwrap(),
        b"old mod"
    );
    assert_eq!(
        fs::read(game_dir(&tmp).join("Mods/shared.ini")).unwrap(),
        b"live mod"
    );
    assert_eq!(
        fs::read(game_dir(&tmp).join("unknown.txt")).unwrap(),
        b"live file"
    );
    assert_eq!(
        fs::read(game_dir(&tmp).join("Mods/linked/mod.ini")).unwrap(),
        b"linked mod"
    );
    assert_eq!(
        fs::read_link(game_dir(&tmp).join("Mods/linked")).unwrap(),
        fs::read_link(backup.join("Mods/linked")).unwrap()
    );
    assert_eq!(
        fs::read(backup.join("Mods/shared.ini")).unwrap(),
        b"older mod"
    );
    assert_eq!(fs::read(backup.join("unknown.txt")).unwrap(), b"older file");
    assert_eq!(
        fs::read(backup.join("Core/library.ini")).unwrap(),
        b"; hand-installed\n"
    );
    assert_eq!(
        core.installed_importer_origin(GameCode::Gimi)
            .await
            .expect("read"),
        InstalledOrigin::Unknown,
        "GMM cannot say where these files came from, and must not guess",
    );
    assert_eq!(
        core.installed_importer_version(GameCode::Gimi)
            .await
            .expect("read"),
        None,
    );
    assert_eq!(
        core.importer_pinned(GameCode::Gimi)
            .await
            .expect("read pin"),
        None,
        "a pin taken against the origin that was just rolled off is meaningless",
    );
}

#[tokio::test]
async fn rollback_still_restores_the_files_and_leaves_nothing_of_its_own_behind() {
    // The filesystem behaviour is unchanged, and the provenance record
    // lives *beside* the backup rather than inside it — `rollback_to`
    // moves every entry of the backup directory into the game
    // directory, so a sidecar stored inside would be deposited next to
    // the user's `d3dx.ini`.
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game_dir(&tmp)),
    )
    .await
    .expect("set install path");

    install(&core, &tmp, &origin_a(), "v8.8.9", "; package A\n").await;
    install(&core, &tmp, &origin_b(), "v1.4.4", "; package B\n").await;
    core.rollback_importer(GameCode::Gimi)
        .await
        .expect("rollback");

    assert_eq!(
        fs::read_to_string(game_dir(&tmp).join("Core/library.ini")).expect("read"),
        "; package A\n",
    );
    assert!(game_dir(&tmp).join("d3dx.ini").is_file());

    let stray: Vec<String> = fs::read_dir(game_dir(&tmp))
        .expect("read game dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains("provenance") || n.contains("gmm-"))
        .collect();
    assert!(
        stray.is_empty(),
        "rollback must not deposit GMM bookkeeping into the game directory: {stray:?}",
    );
}

#[tokio::test]
async fn a_rollback_whose_record_cannot_be_written_is_not_reported_as_a_plain_success() {
    // Same rule as #122 on the install path: the files moved and the
    // bookkeeping did not, so the caller has to be told.
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game_dir(&tmp)),
    )
    .await
    .expect("set install path");

    install(&core, &tmp, &origin_a(), "v8.8.9", "; package A\n").await;
    install(&core, &tmp, &origin_b(), "v1.4.4", "; package B\n").await;

    let game = game_dir(&tmp);
    let edited = b"[Loader]\nloader = gmm.exe\n; B edited\n";
    fs::write(game.join("d3dx.ini"), edited).unwrap();
    let selected = importer::latest_backup(&backups_root(&tmp))
        .unwrap()
        .unwrap();
    let pool = sqlx::SqlitePool::connect(&db_url(&tmp))
        .await
        .expect("open db");
    sqlx::query(
        "CREATE TRIGGER gmm_test_disk_full BEFORE INSERT ON settings
         WHEN NEW.key = 'importer.gimi.installed_version'
         BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END",
    )
    .execute(&pool)
    .await
    .expect("arm trigger");
    pool.close().await;

    let error = core
        .rollback_importer(GameCode::Gimi)
        .await
        .expect_err("a rollback whose record was not updated is not a success");
    let message = error.to_string();
    assert!(
        message.contains("rolled back") || message.contains("rollback"),
        "the failure must say what actually happened on disk: {message}",
    );
    assert_eq!(
        core.installed_importer_version(GameCode::Gimi)
            .await
            .unwrap()
            .as_deref(),
        Some("v1.4.4")
    );
    let pending = core
        .importer_evacuation_recovery(GameCode::Gimi)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fs::read(pending.backup_path.join("d3dx.ini")).unwrap(),
        edited
    );
    assert_eq!(
        fs::read(selected.join("Core/library.ini")).unwrap(),
        b"; package A\n"
    );
    let pool = sqlx::SqlitePool::connect(&db_url(&tmp)).await.unwrap();
    sqlx::query("DROP TRIGGER gmm_test_disk_full")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    drop(core);
    let core = fresh_core(&tmp).await;
    assert!(core
        .importer_evacuation_recovery(GameCode::Gimi)
        .await
        .unwrap()
        .is_none());
    assert_eq!(fs::read(game.join("d3dx.ini")).unwrap(), edited);
    assert_eq!(
        fs::read(game.join("Core/library.ini")).unwrap(),
        b"; package B\n"
    );
    assert_eq!(
        core.installed_importer_origin(GameCode::Gimi)
            .await
            .unwrap(),
        InstalledOrigin::Known(origin_b())
    );
    assert_eq!(
        core.rollback_importer(GameCode::Gimi)
            .await
            .unwrap()
            .unwrap(),
        selected
    );
    assert_eq!(
        fs::read(game.join("Core/library.ini")).unwrap(),
        b"; package A\n"
    );
}
