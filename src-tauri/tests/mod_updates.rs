//! Slice 13c: per-mod update badges.
//!
//! Mockito drives every fetch so we never hit gamebanana.com in CI.
//! The reinstall flow is exercised end-to-end with a real bytes-on-
//! disk swap.

mod support;

use std::fs::File;
use std::io::Write;

use gmm_lib::core::gamebanana::Endpoints;
use gmm_lib::core::network::ProxyConfig;
use gmm_lib::core::preset_apply::PresetApplyOutcome;
use gmm_lib::core::{Core, GameCode};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn write_zip(zip_path: &std::path::Path, ini_body: &[u8]) {
    write_zip_entries(zip_path, &[("merged.ini", ini_body)]);
}

fn write_zip_entries(zip_path: &std::path::Path, entries: &[(&str, &[u8])]) {
    let f = File::create(zip_path).expect("create zip");
    let mut zw = ZipWriter::new(f);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (path, body) in entries {
        zw.start_file(*path, opts).expect("start");
        zw.write_all(body).expect("write");
    }
    zw.finish().expect("finish");
}

async fn ingest(
    server: &mut mockito::ServerGuard,
    core: &Core,
    id: u64,
    name: &str,
    version: &str,
    ini_body: &[u8],
    zip_path: &std::path::Path,
) -> gmm_lib::core::Mod {
    write_zip(zip_path, ini_body);
    let endpoints = mock_package(server, id, name, version, zip_path).await;
    core.import_gamebanana_with_endpoints(
        GameCode::Gimi,
        &format!("https://gamebanana.com/mods/{id}"),
        &endpoints,
    )
    .await
    .expect("ingest")
}

async fn mock_package(
    server: &mut mockito::ServerGuard,
    id: u64,
    name: &str,
    version: &str,
    zip_path: &std::path::Path,
) -> Endpoints {
    let zip_bytes = std::fs::read(zip_path).expect("read zip");

    let api_path = format!("/apiv11/Mod/{id}");
    let file_path = format!("/file/{id}/mod.zip");
    let _api = server
        .mock("GET", mockito::Matcher::Regex(format!("{api_path}.*")))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(format!(
            r#"{{
                "_idRow": {id},
                "_sName": "{name}",
                "_sProfileUrl": "https://gamebanana.com/mods/{id}",
                "_sVersion": "{version}",
                "_aSubmitter": {{ "_sName": "Author" }},
                "_aPreviewMedia": {{ "_aImages": [] }},
                "_aFiles": [{{
                    "_sFile": "mod.zip",
                    "_sDownloadUrl": "{base}{file_path}"
                }}]
            }}"#,
            base = server.url(),
            file_path = file_path,
        ))
        .create_async()
        .await;
    let _file = server
        .mock("GET", file_path.as_str())
        .with_status(200)
        .with_body(zip_bytes)
        .create_async()
        .await;

    Endpoints {
        api_base: server.url(),
    }
}

#[tokio::test]
async fn list_mod_updates_only_returns_gamebanana_mods() {
    let tmp = TempDir::new().expect("tmp");
    let library_root = tmp.path().join("library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_root, &db_url).await.expect("init");

    // Adopt a non-gamebanana mod — must NOT appear in list.
    let fixture = tmp.path().join("manual_fix");
    std::fs::create_dir_all(&fixture).unwrap();
    std::fs::write(fixture.join("merged.ini"), b"hash=1\n").unwrap();
    core.adopt_folder(GameCode::Gimi, &fixture, "Manual")
        .await
        .unwrap();

    // Ingest a gamebanana mod.
    let mut server = mockito::Server::new_async().await;
    let _imported = ingest(
        &mut server,
        &core,
        4242,
        "GB Mod",
        "0.1.0",
        b"hash=1\n",
        &tmp.path().join("gb.zip"),
    )
    .await;

    let rows = core.list_mod_updates(GameCode::Gimi).await.expect("list");
    assert_eq!(rows.len(), 1, "manual mod must not appear: {rows:?}");
    assert_eq!(rows[0].name, "GB Mod");
    assert_eq!(rows[0].installed_version.as_deref(), Some("0.1.0"));
    assert!(rows[0].update_check_enabled, "default-on");
}

#[tokio::test]
async fn check_now_writes_upstream_version_and_flags_when_ahead() {
    let tmp = TempDir::new().expect("tmp");
    let library_root = tmp.path().join("library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_root, &db_url).await.expect("init");

    // Initial ingest at v0.1.0.
    let mut ingest_server = mockito::Server::new_async().await;
    let imported = ingest(
        &mut ingest_server,
        &core,
        4242,
        "GB Mod",
        "0.1.0",
        b"hash=v1\n",
        &tmp.path().join("v1.zip"),
    )
    .await;

    // A second mockito server stands in for the *next* poll. It
    // returns v0.2.0 — upstream_version should bump and the row should
    // show upstream_ahead=true.
    let mut poll_server = mockito::Server::new_async().await;
    let id = 4242_u64;
    let api_path = format!("/apiv11/Mod/{id}");
    let api = poll_server
        .mock("GET", mockito::Matcher::Regex(format!("{api_path}.*")))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(format!(
            r#"{{
                "_idRow": {id},
                "_sName": "GB Mod",
                "_sProfileUrl": "https://gamebanana.com/mods/{id}",
                "_sVersion": "0.2.0",
                "_aSubmitter": {{ "_sName": "Author" }},
                "_aPreviewMedia": {{ "_aImages": [] }},
                "_aFiles": [{{ "_sFile": "mod.zip", "_sDownloadUrl": "{base}/file/{id}/mod.zip" }}]
            }}"#,
            base = poll_server.url(),
        ))
        .expect(1)
        .create_async()
        .await;

    let endpoints = Endpoints {
        api_base: poll_server.url(),
    };
    let rows = core
        .check_mod_updates_now_with_endpoints(GameCode::Gimi, &endpoints)
        .await
        .expect("check")
        .rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].mod_id, imported.id);
    assert_eq!(rows[0].upstream_version.as_deref(), Some("0.2.0"));
    assert!(rows[0].upstream_ahead, "v0.1.0 != v0.2.0 → ahead");
    api.assert_async().await;
}

#[tokio::test]
async fn global_toggle_off_skips_network_but_still_lists_rows() {
    let tmp = TempDir::new().expect("tmp");
    let library_root = tmp.path().join("library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_root, &db_url).await.expect("init");

    let mut ingest_server = mockito::Server::new_async().await;
    let _imported = ingest(
        &mut ingest_server,
        &core,
        7777,
        "GB Mod",
        "0.1.0",
        b"hash=1\n",
        &tmp.path().join("a.zip"),
    )
    .await;

    core.set_mod_updates_globally_enabled(false)
        .await
        .expect("toggle");
    let mut poll_server = mockito::Server::new_async().await;
    let no_fetch = poll_server
        .mock("GET", mockito::Matcher::Any)
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            r#"{
                "_idRow": 7777,
                "_sName": "GB Mod",
                "_sProfileUrl": "https://gamebanana.com/mods/7777",
                "_sVersion": "0.2.0",
                "_aSubmitter": { "_sName": "Author" },
                "_aPreviewMedia": { "_aImages": [] },
                "_aFiles": [{
                    "_sFile": "mod.zip",
                    "_sDownloadUrl": "https://example.test/mod.zip"
                }]
            }"#,
        )
        .expect(0)
        .create_async()
        .await;
    let endpoints = Endpoints {
        api_base: poll_server.url(),
    };
    let rows = core
        .check_mod_updates_now_with_endpoints(GameCode::Gimi, &endpoints)
        .await
        .expect("check")
        .rows;
    assert_eq!(rows.len(), 1, "rows still listed");
    no_fetch.assert_async().await;
}

#[tokio::test]
async fn global_toggle_off_preserves_cached_update_state() {
    let tmp = TempDir::new().expect("tmp");
    let library_root = tmp.path().join("library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_root, &db_url).await.expect("init");

    let mut ingest_server = mockito::Server::new_async().await;
    let _imported = ingest(
        &mut ingest_server,
        &core,
        7777,
        "GB Mod",
        "0.1.0",
        b"hash=1\n",
        &tmp.path().join("a.zip"),
    )
    .await;

    let mut poll_server = mockito::Server::new_async().await;
    let api = poll_server
        .mock("GET", mockito::Matcher::Regex("/apiv11/Mod/7777.*".into()))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            r#"{
                "_idRow": 7777,
                "_sName": "GB Mod",
                "_sProfileUrl": "https://gamebanana.com/mods/7777",
                "_sVersion": "0.2.0",
                "_aSubmitter": { "_sName": "Author" },
                "_aPreviewMedia": { "_aImages": [] },
                "_aFiles": [{
                    "_sFile": "mod.zip",
                    "_sDownloadUrl": "https://example.test/mod.zip"
                }]
            }"#,
        )
        .expect(1)
        .create_async()
        .await;
    let endpoints = Endpoints {
        api_base: poll_server.url(),
    };
    let on_rows = core
        .check_mod_updates_now_with_endpoints(GameCode::Gimi, &endpoints)
        .await
        .expect("seed cached update state")
        .rows;
    api.assert_async().await;
    assert_eq!(on_rows[0].upstream_version.as_deref(), Some("0.2.0"));
    assert!(on_rows[0].upstream_ahead);

    core.set_mod_updates_globally_enabled(false)
        .await
        .expect("off");
    let off_rows = core
        .list_mod_updates(GameCode::Gimi)
        .await
        .expect("list off");
    assert_eq!(off_rows.len(), 1, "rows still listed while off");
    assert_eq!(
        off_rows[0].upstream_version.as_deref(),
        Some("0.2.0"),
        "the weekly-check toggle does not hide an update already found"
    );
    assert!(
        off_rows[0].upstream_ahead,
        "the known update stays actionable"
    );

    core.set_mod_updates_globally_enabled(true)
        .await
        .expect("on");
    let restored = core
        .list_mod_updates(GameCode::Gimi)
        .await
        .expect("list on");
    assert_eq!(
        restored[0].upstream_version.as_deref(),
        Some("0.2.0"),
        "the cached state remains unchanged across an off/on cycle"
    );
    assert!(restored[0].upstream_ahead);
}

#[tokio::test]
async fn reinstall_replaces_library_bytes_and_retains_restorable_previous_version() {
    let tmp = TempDir::new().expect("tmp");
    let library_root = tmp.path().join("library");
    let game_install = tmp.path().join("Genshin");
    let game_mods = game_install.join("Mods");
    std::fs::create_dir_all(&game_mods).expect("mods dir");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_root, &db_url).await.expect("init");
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game_install),
    )
    .await
    .expect("install");

    // Ingest v1 with hash=ALPHA, enable.
    let mut ingest_server = mockito::Server::new_async().await;
    let id = 9999_u64;
    let imported = ingest(
        &mut ingest_server,
        &core,
        id,
        "Bumpable",
        "1.0.0",
        b"[TextureOverrideX]\nhash = 0xALPHA\n",
        &tmp.path().join("v1.zip"),
    )
    .await;
    core.set_enabled(&imported.id, true, &game_mods)
        .await
        .expect("enable");

    let link = game_mods.join("Bumpable");
    let before = std::fs::read_to_string(link.join("merged.ini")).expect("read before");
    assert!(before.contains("0xALPHA"));

    // Simulate user edits via the same deployed path the game sees.
    let custom_ini = b"[TextureOverrideCustom]\r\nhash = 0xCUSTOM\r\n";
    let extra_bytes = b"\x00custom asset\xff";
    std::fs::write(link.join("merged.ini"), custom_ini).unwrap();
    std::fs::create_dir(link.join("extras")).unwrap();
    std::fs::write(link.join("extras/user.bin"), extra_bytes).unwrap();

    #[cfg(unix)]
    {
        let alias = tmp.path().join("aliased-game-library");
        std::os::unix::fs::symlink(imported.library_path.parent().unwrap(), &alias).unwrap();
        let pool = sqlx::SqlitePool::connect(&db_url).await.unwrap();
        sqlx::query("UPDATE mods SET library_path = ? WHERE id = ?")
            .bind(alias.join(&imported.id).to_string_lossy().as_ref())
            .bind(&imported.id)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    // Mock the reinstall fetch on a fresh server returning v2 with new bytes.
    let mut reinstall_server = mockito::Server::new_async().await;
    let api_path = format!("/apiv11/Mod/{id}");
    let file_path = format!("/file/{id}/mod.zip");
    // Build the new zip bytes.
    let new_zip = tmp.path().join("v2.zip");
    write_zip(&new_zip, b"[TextureOverrideY]\nhash = 0xBETA\n");
    let new_bytes = std::fs::read(&new_zip).expect("read v2 zip");
    let _api = reinstall_server
        .mock("GET", mockito::Matcher::Regex(format!("{api_path}.*")))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(format!(
            r#"{{
                "_idRow": {id},
                "_sName": "Bumpable v2",
                "_sProfileUrl": "https://gamebanana.com/mods/{id}",
                "_sVersion": "2.0.0",
                "_aSubmitter": {{ "_sName": "Author" }},
                "_aPreviewMedia": {{ "_aImages": [] }},
                "_aFiles": [{{ "_sFile": "mod.zip", "_sDownloadUrl": "{base}{file_path}" }}]
            }}"#,
            base = reinstall_server.url(),
        ))
        .create_async()
        .await;
    let _file = reinstall_server
        .mock("GET", file_path.as_str())
        .with_status(200)
        .with_body(new_bytes)
        .create_async()
        .await;

    let endpoints = Endpoints {
        api_base: reinstall_server.url(),
    };
    core.reinstall_gamebanana_mod_with_endpoints(&imported.id, &endpoints)
        .await
        .expect("reinstall");

    // Junction still resolves; bytes are now v2.
    let after = std::fs::read_to_string(link.join("merged.ini")).expect("read after");
    assert!(after.contains("0xBETA"), "library bytes updated: {after}");
    assert!(!after.contains("0xALPHA"));

    // Row metadata bumped.
    let listed = core.list_mods(GameCode::Gimi).await.expect("list");
    let current = listed.iter().find(|m| m.id == imported.id).unwrap();
    assert_eq!(current.name, "Bumpable v2", "name updated");
    assert_eq!(current.version.as_deref(), Some("2.0.0"));
    assert!(current.enabled, "previously enabled mod stays enabled");
    let previous = listed
        .iter()
        .find(|m| m.id != imported.id)
        .expect("successful update must retain a restorable previous version");
    assert!(!previous.enabled);
    assert_eq!(previous.version.as_deref(), Some("1.0.0"));
    assert_eq!(
        std::fs::read(previous.library_path.join("merged.ini")).unwrap(),
        custom_ini
    );
    assert_eq!(
        std::fs::read(previous.library_path.join("extras/user.bin")).unwrap(),
        extra_bytes
    );

    assert_eq!(previous.source, gmm_lib::core::Source::Manual);
    assert_eq!(
        core.list_mod_updates(GameCode::Gimi).await.unwrap().len(),
        1
    );

    // A second update must not discard the first saved version on failure.
    let v2_custom = b"; user customized v2\n";
    std::fs::write(link.join("merged.ini"), v2_custom).unwrap();
    let mut third_server = mockito::Server::new_async().await;
    let third_zip = tmp.path().join("v3.zip");
    write_zip(&third_zip, b"; updated v3\n");
    let third_endpoints =
        mock_package(&mut third_server, id, "Bumpable v3", "3.0.0", &third_zip).await;
    let pool = sqlx::SqlitePool::connect(&db_url).await.unwrap();
    sqlx::query("CREATE TRIGGER reject_previous_version BEFORE INSERT ON mods WHEN NEW.source = 'manual' BEGIN SELECT RAISE(ABORT, 'cannot record previous version'); END")
        .execute(&pool).await.unwrap();
    let failure = core
        .reinstall_gamebanana_mod_with_endpoints(&imported.id, &third_endpoints)
        .await
        .unwrap_err();
    assert!(
        failure
            .to_string()
            .contains("cannot record previous version"),
        "{failure}"
    );
    assert_eq!(std::fs::read(link.join("merged.ini")).unwrap(), v2_custom);
    assert_eq!(
        std::fs::read(previous.library_path.join("merged.ini")).unwrap(),
        custom_ini
    );
    assert_eq!(core.list_mods(GameCode::Gimi).await.unwrap().len(), 2);
    assert_eq!(
        core.list_mod_updates(GameCode::Gimi).await.unwrap()[0]
            .installed_version
            .as_deref(),
        Some("2.0.0")
    );
    sqlx::query("DROP TRIGGER reject_previous_version")
        .execute(&pool)
        .await
        .unwrap();

    // Occupy the proposed backup destination during the ordinary reinstall.
    // The rollback must leave the unrelated directory and current Mod intact.
    let root = imported.library_path.parent().unwrap().to_path_buf();
    let occupied = std::sync::Arc::new(std::sync::Mutex::new(None));
    let occupied_for_hook = occupied.clone();
    let obstructed = core
        .clone()
        .with_crash_hook(std::sync::Arc::new(move |point| {
            if point == gmm_lib::core::crash_points::REINSTALL_AFTER_WITNESS_COMMIT {
                let token = std::fs::read_dir(&root)
                    .unwrap()
                    .find_map(|entry| {
                        entry
                            .unwrap()
                            .file_name()
                            .to_str()?
                            .strip_prefix(".gmm-reinstall-")
                            .map(str::to_owned)
                    })
                    .unwrap();
                let path = root.join(token);
                std::fs::create_dir(&path).unwrap();
                std::fs::write(path.join("unrelated.txt"), b"do not overwrite").unwrap();
                *occupied_for_hook.lock().unwrap() = Some(path);
            }
        }));
    let failure = obstructed
        .reinstall_gamebanana_mod_with_endpoints(&imported.id, &third_endpoints)
        .await
        .unwrap_err();
    assert!(
        failure
            .to_string()
            .contains("previous-version destination is occupied"),
        "{failure}"
    );
    assert!(!matches!(
        failure,
        gmm_lib::core::Error::ReinstallRollbackFailed { .. }
    ));
    let occupied_path = occupied.lock().unwrap().take().unwrap();
    assert_eq!(
        std::fs::read(occupied_path.join("unrelated.txt")).unwrap(),
        b"do not overwrite"
    );
    assert_eq!(std::fs::read(link.join("merged.ini")).unwrap(), v2_custom);
    assert_eq!(
        std::fs::read(previous.library_path.join("merged.ini")).unwrap(),
        custom_ini
    );
    std::fs::remove_dir_all(&occupied_path).unwrap();
    drop(obstructed);

    core.reinstall_gamebanana_mod_with_endpoints(&imported.id, &third_endpoints)
        .await
        .unwrap();
    let versions = core.list_mods(GameCode::Gimi).await.unwrap();
    assert_eq!(versions.len(), 3);
    let saved_v2 = versions
        .iter()
        .find(|m| m.version.as_deref() == Some("2.0.0"))
        .unwrap();
    assert!(!saved_v2.enabled);
    assert_eq!(
        std::fs::read(saved_v2.library_path.join("merged.ini")).unwrap(),
        v2_custom
    );
    assert_eq!(
        std::fs::read(link.join("merged.ini")).unwrap(),
        b"; updated v3\n"
    );
    assert_eq!(
        std::fs::read(previous.library_path.join("merged.ini")).unwrap(),
        custom_ini
    );
    pool.close().await;

    // Ordinary startup, cleanup and audit must preserve the previous version.
    drop(core);
    let core = Core::new(tmp.path().join("library"), &db_url)
        .await
        .unwrap();
    assert!(core
        .audit_library(GameCode::Gimi)
        .await
        .unwrap()
        .unreferenced
        .is_empty());
    assert_eq!(core.finish_interrupted_library_deletes().await.unwrap(), 0);
    core.set_enabled(&imported.id, false, &game_mods)
        .await
        .unwrap();
    core.set_enabled(&previous.id, true, &game_mods)
        .await
        .unwrap();
    let deployed = std::fs::read_dir(&game_mods)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        std::fs::read(deployed.join("merged.ini")).unwrap(),
        custom_ini
    );
    assert_eq!(
        std::fs::read(deployed.join("extras/user.bin")).unwrap(),
        extra_bytes
    );
}

#[cfg(unix)]
#[tokio::test]
async fn reinstall_refuses_linked_mod_directory_without_touching_the_target() {
    let tmp = TempDir::new().unwrap();
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(tmp.path().join("library"), &db_url)
        .await
        .unwrap();
    let mut original = mockito::Server::new_async().await;
    let imported = ingest(
        &mut original,
        &core,
        19001,
        "Linked Mod",
        "1",
        b"; old custom bytes",
        &tmp.path().join("v1.zip"),
    )
    .await;
    let target = tmp.path().join("external-generated-mod");
    std::fs::rename(&imported.library_path, &target).unwrap();
    std::os::unix::fs::symlink(&target, &imported.library_path).unwrap();
    let mut replacement = mockito::Server::new_async().await;
    let zip_path = tmp.path().join("v2.zip");
    write_zip(&zip_path, b"; replacement bytes");
    let endpoints = mock_package(&mut replacement, 19001, "Linked Mod", "2", &zip_path).await;
    let error = core
        .reinstall_gamebanana_mod_with_endpoints(&imported.id, &endpoints)
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("requires an ordinary Library directory"));
    assert!(std::fs::symlink_metadata(&imported.library_path)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        std::fs::read(target.join("merged.ini")).unwrap(),
        b"; old custom bytes"
    );
    assert_eq!(
        core.list_mods(GameCode::Gimi).await.unwrap()[0]
            .version
            .as_deref(),
        Some("1")
    );
    assert_eq!(
        std::fs::read_dir(imported.library_path.parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}

#[tokio::test]
async fn reinstall_keeps_variant_choices_and_existing_presets_across_retry() {
    let tmp = TempDir::new().unwrap();
    let game = GameCode::Gimi;
    let game_install = tmp.path().join("Genshin");
    let game_mods = game_install.join("Mods");
    std::fs::create_dir_all(&game_mods).unwrap();
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(tmp.path().join("library"), &db_url)
        .await
        .unwrap();
    core.set_game_install_path(game, support::seed_game_install(game, &game_install))
        .await
        .unwrap();

    let zip_path = tmp.path().join("looks.zip");
    let id = 10199;
    let name = "Favorite Looks";
    let mut original = mockito::Server::new_async().await;
    write_zip_entries(
        &zip_path,
        &[
            ("Blue/merged.ini", b"; old blue"),
            ("Red/merged.ini", b"; old red"),
        ],
    );
    let endpoints = mock_package(&mut original, id, name, "1.0.0", &zip_path).await;
    let imported = core
        .import_gamebanana_with_endpoints(
            game,
            &format!("https://gamebanana.com/mods/{id}"),
            &endpoints,
        )
        .await
        .unwrap();
    let original_variants = core.list_variants(&imported.id).await.unwrap();
    let [blue, red] = original_variants.as_slice() else {
        panic!("expected Blue and Red Variants, got {original_variants:?}");
    };
    core.set_active_variant(&imported.id, Some(&red.id), &game_mods)
        .await
        .unwrap();
    core.set_enabled(&imported.id, true, &game_mods)
        .await
        .unwrap();
    let preset = core.save_preset(game, "Saved Red").await.unwrap();
    let link = game_mods.join(name);

    let mut replacement = mockito::Server::new_async().await;
    write_zip_entries(
        &zip_path,
        &[
            ("Amber/merged.ini", b"; new amber"),
            ("Blue/merged.ini", b"; new blue"),
            ("Red/merged.ini", b"; new red"),
        ],
    );
    let endpoints = mock_package(&mut replacement, id, name, "2.0.0", &zip_path).await;
    let pool = sqlx::SqlitePool::connect(&db_url).await.unwrap();
    // Fail after the tree, Variant changes, and Junction are ready to commit.
    // Rollback sees the original version and can retire the witness normally.
    sqlx::query(
        "CREATE TRIGGER fail_update BEFORE DELETE ON reinstall_swaps
         WHEN (SELECT version FROM mods WHERE id = OLD.mod_id) = '2.0.0'
         BEGIN SELECT RAISE(ABORT, 'injected update failure'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let failure = core
        .reinstall_gamebanana_mod_with_endpoints(&imported.id, &endpoints)
        .await
        .expect_err("the final write must fail");
    assert!(
        matches!(failure, gmm_lib::core::Error::Database(_)),
        "{failure}"
    );
    assert!(failure.to_string().contains("injected update failure"));
    assert_eq!(
        core.list_variants(&imported.id).await.unwrap(),
        original_variants
    );
    assert_eq!(
        core.active_variant_id(&imported.id).await.unwrap(),
        Some(red.id.clone())
    );
    assert_eq!(
        std::fs::read(link.join("merged.ini")).unwrap(),
        b"; old red"
    );

    sqlx::query("DROP TRIGGER fail_update")
        .execute(&pool)
        .await
        .unwrap();
    core.reinstall_gamebanana_mod_with_endpoints(&imported.id, &endpoints)
        .await
        .unwrap();
    let updated_variants = core.list_variants(&imported.id).await.unwrap();
    let [amber, updated_blue, updated_red] = updated_variants.as_slice() else {
        panic!("expected Amber, Blue and Red Variants, got {updated_variants:?}");
    };
    assert_eq!(amber.name, "Amber");
    assert_eq!(
        updated_red.id, red.id,
        "the surviving appearance must keep the ID saved in the preset"
    );
    assert_eq!(updated_blue, blue);
    assert_ne!(amber.id, red.id);
    assert_ne!(amber.id, blue.id);
    assert_eq!(
        core.active_variant_id(&imported.id).await.unwrap(),
        Some(red.id.clone())
    );
    assert_eq!(
        std::fs::read(link.join("merged.ini")).unwrap(),
        b"; new red"
    );

    core.set_active_variant(&imported.id, Some(&blue.id), &game_mods)
        .await
        .unwrap();
    let report = core.apply_preset(game, &preset.id, |_| {}).await.unwrap();
    assert!(matches!(
        report.results[0].outcome,
        PresetApplyOutcome::Applied { .. }
    ));
    assert_eq!(
        core.active_variant_id(&imported.id).await.unwrap(),
        Some(red.id.clone())
    );
    assert_eq!(
        std::fs::read(link.join("merged.ini")).unwrap(),
        b"; new red"
    );

    let mut renamed = mockito::Server::new_async().await;
    write_zip_entries(
        &zip_path,
        &[
            ("Amber/merged.ini", b"; new amber"),
            ("Blue/merged.ini", b"; new blue"),
            ("red/merged.ini", b"; replacement red"),
        ],
    );
    let endpoints = mock_package(&mut renamed, id, name, "3.0.0", &zip_path).await;
    core.reinstall_gamebanana_mod_with_endpoints(&imported.id, &endpoints)
        .await
        .unwrap();
    assert_eq!(
        core.active_variant_id(&imported.id).await.unwrap(),
        Some(amber.id.clone())
    );
    assert_eq!(
        std::fs::read(link.join("merged.ini")).unwrap(),
        b"; new amber"
    );
    let report = core.apply_preset(game, &preset.id, |_| {}).await.unwrap();
    assert!(
        matches!(&report.results[0].outcome, PresetApplyOutcome::Failed { reason } if reason.contains("recorded Variant is gone"))
    );

    core.set_active_variant(&imported.id, None, &game_mods)
        .await
        .unwrap();
    core.reinstall_gamebanana_mod_with_endpoints(&imported.id, &endpoints)
        .await
        .unwrap();
    assert_eq!(core.active_variant_id(&imported.id).await.unwrap(), None);
    assert_eq!(
        std::fs::canonicalize(link).unwrap(),
        std::fs::canonicalize(imported.library_path).unwrap()
    );
}

#[tokio::test]
async fn failed_reinstall_preserves_installed_bytes_enabled_state_and_junction() {
    let tmp = TempDir::new().expect("tmp");
    let library_root = tmp.path().join("library");
    let game_install = tmp.path().join("Genshin");
    let game_mods = game_install.join("Mods");
    std::fs::create_dir_all(&game_mods).expect("mods dir");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_root, &db_url).await.expect("init");
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game_install),
    )
    .await
    .expect("install");

    let mut ingest_server = mockito::Server::new_async().await;
    let id = 10_166_u64;
    let imported = ingest(
        &mut ingest_server,
        &core,
        id,
        "Precious Mod",
        "1.0.0",
        b"[TextureOverrideOld]\nhash = 0xORIGINAL\n",
        &tmp.path().join("original.zip"),
    )
    .await;
    core.set_enabled(&imported.id, true, &game_mods)
        .await
        .expect("enable installed Mod");
    let original_path = imported.library_path.join("merged.ini");
    let original_bytes = std::fs::read(&original_path).expect("original Library bytes");
    let link = game_mods.join("Precious Mod");
    assert_eq!(
        std::fs::read(link.join("merged.ini")).expect("working Junction before reinstall"),
        original_bytes,
    );

    let mut reinstall_server = mockito::Server::new_async().await;
    let api_path = format!("/apiv11/Mod/{id}");
    let file_path = format!("/file/{id}/corrupt.zip");
    let _api = reinstall_server
        .mock("GET", mockito::Matcher::Regex(format!("{api_path}.*")))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(format!(
            r#"{{
                "_idRow": {id},
                "_sName": "Broken Update",
                "_sProfileUrl": "https://gamebanana.com/mods/{id}",
                "_sVersion": "2.0.0",
                "_aSubmitter": {{ "_sName": "Author" }},
                "_aPreviewMedia": {{ "_aImages": [] }},
                "_aFiles": [{{ "_sFile": "corrupt.zip", "_sDownloadUrl": "{base}{file_path}" }}]
            }}"#,
            base = reinstall_server.url(),
        ))
        .create_async()
        .await;
    let _file = reinstall_server
        .mock("GET", file_path.as_str())
        .with_status(200)
        .with_body(b"this is not a ZIP archive")
        .create_async()
        .await;
    let endpoints = Endpoints {
        api_base: reinstall_server.url(),
    };

    let failed = core
        .reinstall_gamebanana_mod_with_endpoints(&imported.id, &endpoints)
        .await;
    assert!(failed.is_err(), "the corrupt archive must fail extraction");
    assert_eq!(
        std::fs::read(&original_path).expect("installed bytes after failure"),
        original_bytes,
        "failed extraction must leave the installed Mod bytes unchanged",
    );
    let listed = core
        .list_mods(GameCode::Gimi)
        .await
        .expect("list after failure");
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0].enabled,
        "failed reinstall must preserve enabled=true"
    );
    assert_eq!(listed[0].name, "Precious Mod", "metadata must not change");
    assert_eq!(listed[0].version.as_deref(), Some("1.0.0"));
    assert_eq!(
        std::fs::read(link.join("merged.ini")).expect("working Junction after failure"),
        original_bytes,
        "the enabled Mod's Junction must still resolve to the original bytes",
    );
    let game_root = imported.library_path.parent().expect("game Library root");
    assert!(
        std::fs::read_dir(game_root)
            .expect("read game Library root")
            .all(|entry| !entry
                .expect("Library entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".gmm-reinstall-")),
        "failed reinstall must not leave a staging directory",
    );
}

#[cfg(unix)]
#[tokio::test]
async fn unreadable_quarantine_after_reinstall_rollback_does_not_relabel_success() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("tmp");
    let library_root = tmp.path().join("library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_root, &db_url).await.expect("init");

    let mut ingest_server = mockito::Server::new_async().await;
    let id = 10_188_u64;
    let imported = ingest(
        &mut ingest_server,
        &core,
        id,
        "Rollback Truth",
        "1.0.0",
        b"[TextureOverrideOld]\nhash = 0xORIGINAL\n",
        &tmp.path().join("original-rollback.zip"),
    )
    .await;
    let original_path = imported.library_path.join("merged.ini");
    let original_bytes = std::fs::read(&original_path).expect("original Library bytes");

    // Ordinary quarantine cleanup runs after rollback has committed. Make a
    // separate game's quarantine impossible to open without interfering with
    // the reinstall rollback itself.
    let cleanup_root = core
        .resolved_library_root_for(GameCode::Srmi)
        .await
        .expect("ordinary cleanup root");
    std::fs::create_dir_all(&cleanup_root).expect("ordinary cleanup root exists");
    let cleanup_token = ulid::Ulid::new();
    let unreadable_quarantine = cleanup_root.join(format!(".gmm-delete-{cleanup_token}"));
    let durable_intent = cleanup_root.join(format!(".gmm-delete-{cleanup_token}.intent"));
    symlink(&unreadable_quarantine, &unreadable_quarantine)
        .expect("create a quarantine whose followed metadata is unreadable");
    std::fs::write(&durable_intent, b"durable ownership evidence")
        .expect("write durable ownership intent");

    let mut reinstall_server = mockito::Server::new_async().await;
    let api_path = format!("/apiv11/Mod/{id}");
    let file_path = format!("/file/{id}/corrupt.zip");
    let _api = reinstall_server
        .mock("GET", mockito::Matcher::Regex(format!("{api_path}.*")))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(format!(
            r#"{{
                "_idRow": {id},
                "_sName": "Broken Update",
                "_sProfileUrl": "https://gamebanana.com/mods/{id}",
                "_sVersion": "2.0.0",
                "_aSubmitter": {{ "_sName": "Author" }},
                "_aPreviewMedia": {{ "_aImages": [] }},
                "_aFiles": [{{ "_sFile": "corrupt.zip", "_sDownloadUrl": "{base}{file_path}" }}]
            }}"#,
            base = reinstall_server.url(),
        ))
        .create_async()
        .await;
    let _file = reinstall_server
        .mock("GET", file_path.as_str())
        .with_status(200)
        .with_body(b"this is not a ZIP archive")
        .create_async()
        .await;
    let endpoints = Endpoints {
        api_base: reinstall_server.url(),
    };

    let result = core
        .reinstall_gamebanana_mod_with_endpoints(&imported.id, &endpoints)
        .await;

    assert!(
        matches!(&result, Err(error) if !matches!(error, gmm_lib::core::Error::ReinstallRollbackFailed { .. })),
        "a completed rollback must report the original reinstall failure, got {result:?}",
    );
    assert_eq!(
        std::fs::read(&original_path).expect("installed bytes after rollback"),
        original_bytes,
        "the successful rollback must preserve the installed bytes",
    );
    let verification_pool = sqlx::SqlitePool::connect(&db_url)
        .await
        .expect("open DB for rollback verification");
    let witness_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM reinstall_swaps")
        .fetch_one(&verification_pool)
        .await
        .expect("count reinstall witnesses");
    assert_eq!(
        witness_count, 0,
        "the successful rollback must durably delete its witness",
    );
    assert!(
        durable_intent.is_file(),
        "deferred ordinary cleanup must retain its durable ownership intent",
    );
}

/// Two Mods ingested at 0.1.0, with the first already polled up to 0.2.0
/// so there is a cached update to keep. Returns their IDs.
async fn two_polled_mods(tmp: &TempDir, core: &Core) -> (String, String) {
    let mut ingest_server = mockito::Server::new_async().await;
    let first = ingest(
        &mut ingest_server,
        core,
        1001,
        "First",
        "0.1.0",
        b"hash=1\n",
        &tmp.path().join("a.zip"),
    )
    .await;
    let second = ingest(
        &mut ingest_server,
        core,
        1002,
        "Second",
        "0.1.0",
        b"hash=2\n",
        &tmp.path().join("b.zip"),
    )
    .await;
    let mut seed = mockito::Server::new_async().await;
    let _seed = seed
        .mock("GET", mockito::Matcher::Regex("/apiv11/Mod/1001.*".into()))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"_sName":"First","_sVersion":"0.2.0","_aFiles":[{"_sFile":"m.zip","_sDownloadUrl":"https://example.test/m.zip"}]}"#)
        .create_async()
        .await;
    let seeded = core
        .check_mod_updates_now_with_endpoints(
            GameCode::Gimi,
            &Endpoints {
                api_base: seed.url(),
            },
        )
        .await
        .expect("seed");
    assert_eq!(
        seeded.unchecked.len(),
        1,
        "only First is served; Second is the unchecked one"
    );
    (first.id, second.id)
}

/// A base URL nothing listens on: bind, then drop, so connections are refused.
fn closed_port_url() -> String {
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", dead.local_addr().unwrap());
    drop(dead);
    url
}

#[tokio::test]
async fn a_partial_check_updates_the_reached_mod_and_lists_only_the_rest() {
    let tmp = TempDir::new().expect("tmp");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(tmp.path().join("library"), &db_url)
        .await
        .expect("init");
    let (first, second) = two_polled_mods(&tmp, &core).await;

    let mut poll = mockito::Server::new_async().await;
    let _first = poll
        .mock("GET", mockito::Matcher::Regex("/apiv11/Mod/1001.*".into()))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"_sName":"First","_sVersion":"0.3.0","_aFiles":[{"_sFile":"m.zip","_sDownloadUrl":"https://example.test/m.zip"}]}"#)
        .create_async()
        .await;
    let _second = poll
        .mock("GET", mockito::Matcher::Regex("/apiv11/Mod/1002.*".into()))
        .with_status(503)
        .create_async()
        .await;

    let report = core
        .check_mod_updates_now_with_endpoints(
            GameCode::Gimi,
            &Endpoints {
                api_base: poll.url(),
            },
        )
        .await
        .expect("a failed fetch is reported, not raised");

    let reached = report.rows.iter().find(|r| r.mod_id == first).unwrap();
    assert_eq!(reached.upstream_version.as_deref(), Some("0.3.0"));
    assert_eq!(report.unchecked.len(), 1, "{:?}", report.unchecked);
    assert_eq!(report.unchecked[0].mod_id, second);
    assert_eq!(report.unchecked[0].name, "Second");
    assert!(
        report.unchecked[0].reason.contains("503"),
        "{:?}",
        report.unchecked
    );
}

#[tokio::test]
async fn a_dead_network_lists_every_mod_and_keeps_the_cached_rows() {
    let tmp = TempDir::new().expect("tmp");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(tmp.path().join("library"), &db_url)
        .await
        .expect("init");
    let (first, second) = two_polled_mods(&tmp, &core).await;
    let before = core.list_mod_updates(GameCode::Gimi).await.expect("list");
    assert_eq!(
        before
            .iter()
            .find(|r| r.mod_id == first)
            .unwrap()
            .upstream_version
            .as_deref(),
        Some("0.2.0")
    );

    let report = core
        .check_mod_updates_now_with_endpoints(
            GameCode::Gimi,
            &Endpoints {
                api_base: closed_port_url(),
            },
        )
        .await
        .expect("check");

    // The two outcomes #78 and #79 had to separate: "checked, nothing new"
    // has an empty `unchecked`; this is the other one.
    assert_eq!(report.rows, before, "a failed check changes no cached row");
    let mut listed: Vec<_> = report.unchecked.iter().map(|u| u.mod_id.clone()).collect();
    listed.sort();
    let mut expected = vec![first, second];
    expected.sort();
    assert_eq!(listed, expected);
    for failure in &report.unchecked {
        assert!(!failure.reason.is_empty(), "{failure:?}");
        assert!(
            !failure.reason.contains("Proxy unreachable"),
            "no proxy is configured: {failure:?}"
        );
    }
}

#[tokio::test]
async fn an_unreachable_proxy_reads_as_a_transport_failure_not_a_broken_mod() {
    let tmp = TempDir::new().expect("tmp");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(tmp.path().join("library"), &db_url)
        .await
        .expect("init");
    two_polled_mods(&tmp, &core).await;
    core.set_proxy_config(&ProxyConfig {
        url: Some(closed_port_url()),
        username: None,
        password: None,
    })
    .await
    .expect("proxy");

    // A name that cannot resolve, so the dead proxy is the only way out.
    let report = core
        .check_mod_updates_now_with_endpoints(
            GameCode::Gimi,
            &Endpoints {
                api_base: "http://gamebanana.gmm-test.invalid".to_string(),
            },
        )
        .await
        .expect("check");

    assert_eq!(report.unchecked.len(), 2);
    for failure in &report.unchecked {
        assert!(failure.reason.contains("Proxy unreachable"), "{failure:?}");
        let lowered = failure.reason.to_lowercase();
        assert!(
            !lowered.contains("corrupt") && !lowered.contains("broken"),
            "{failure:?}"
        );
    }
}

#[tokio::test]
async fn a_mod_with_its_check_turned_off_is_skipped_not_reported_unchecked() {
    let tmp = TempDir::new().expect("tmp");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(tmp.path().join("library"), &db_url)
        .await
        .expect("init");
    let (first, second) = two_polled_mods(&tmp, &core).await;
    core.set_mod_update_check_enabled(&first, false)
        .await
        .expect("opt out");

    let report = core
        .check_mod_updates_now_with_endpoints(
            GameCode::Gimi,
            &Endpoints {
                api_base: closed_port_url(),
            },
        )
        .await
        .expect("check");

    let listed: Vec<_> = report.unchecked.iter().map(|u| u.mod_id.as_str()).collect();
    assert_eq!(
        listed,
        [second.as_str()],
        "the opted-out Mod is not a failure"
    );
    assert_eq!(report.rows.len(), 2, "its row is still returned");
}

#[tokio::test]
async fn a_check_that_reaches_every_mod_has_nothing_unchecked() {
    let tmp = TempDir::new().expect("tmp");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(tmp.path().join("library"), &db_url)
        .await
        .expect("init");
    let mut ingest_server = mockito::Server::new_async().await;
    ingest(
        &mut ingest_server,
        &core,
        1001,
        "First",
        "0.1.0",
        b"hash=1\n",
        &tmp.path().join("a.zip"),
    )
    .await;
    let mut poll = mockito::Server::new_async().await;
    let _ok = poll
        .mock("GET", mockito::Matcher::Regex("/apiv11/Mod/1001.*".into()))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"_sName":"First","_sVersion":"0.1.0","_aFiles":[{"_sFile":"m.zip","_sDownloadUrl":"https://example.test/m.zip"}]}"#)
        .create_async()
        .await;

    let report = core
        .check_mod_updates_now_with_endpoints(
            GameCode::Gimi,
            &Endpoints {
                api_base: poll.url(),
            },
        )
        .await
        .expect("check");

    assert!(report.unchecked.is_empty(), "{:?}", report.unchecked);
    assert!(!report.rows[0].upstream_ahead, "checked, nothing new");
}
