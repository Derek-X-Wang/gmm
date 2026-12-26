//! Slice 15: Library path settings.
//!
//! Two flows:
//!   * Set the global Library root → every game's subtree relocates.
//!   * Set a per-game override → only that game relocates, the others
//!     stay put.
//!
//! Junctions are recreated on the new root for any mod that was
//! enabled before the move.

mod support;

use std::fs;

use gmm_lib::{
    commands,
    core::{Core, Error, GameCode},
};
use tempfile::TempDir;

async fn persist_library_setting(tmp: &TempDir, key: &str, path: &std::path::Path) {
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let pool = sqlx::SqlitePool::connect(&db_url)
        .await
        .expect("open fixture database");
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES (?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(path.to_string_lossy().as_ref())
    .execute(&pool)
    .await
    .expect("persist pre-existing Library setting");
    pool.close().await;
}

async fn persist_mod_library_path(tmp: &TempDir, mod_id: &str, path: &std::path::Path) {
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let pool = sqlx::SqlitePool::connect(&db_url)
        .await
        .expect("open fixture database");
    sqlx::query("UPDATE mods SET library_path = ? WHERE id = ?")
        .bind(path.to_string_lossy().as_ref())
        .bind(mod_id)
        .execute(&pool)
        .await
        .expect("persist legacy Mod Library path");
    pool.close().await;
}

async fn make_mod(
    core: &Core,
    game: GameCode,
    name: &str,
    fixture_root: &std::path::Path,
) -> gmm_lib::core::Mod {
    fs::create_dir_all(fixture_root).expect("fixture dir");
    fs::write(
        fixture_root.join("merged.ini"),
        b"[TextureOverride]\nhash=1\n" as &[u8],
    )
    .expect("ini");
    core.adopt_folder(game, fixture_root, name)
        .await
        .expect("adopt")
}

#[tokio::test]
async fn changing_global_root_relocates_every_mod_and_rebuilds_junctions() {
    let tmp = TempDir::new().expect("tmp");
    let library_default = tmp.path().join("default_library");
    let library_new = tmp.path().join("relocated_library");
    let game_install = tmp.path().join("Genshin");
    let game_mods = game_install.join("Mods");
    fs::create_dir_all(&game_mods).expect("mods dir");

    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_default.clone(), &db_url)
        .await
        .expect("init core");
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game_install),
    )
    .await
    .expect("install path");

    let mod_a = make_mod(
        &core,
        GameCode::Gimi,
        "Mod A",
        &tmp.path().join("fixture_a"),
    )
    .await;
    let mod_b = make_mod(
        &core,
        GameCode::Gimi,
        "Mod B",
        &tmp.path().join("fixture_b"),
    )
    .await;
    core.set_enabled(&mod_a.id, true, &game_mods)
        .await
        .expect("enable A");
    core.set_enabled(&mod_b.id, true, &game_mods)
        .await
        .expect("enable B");

    let report = core
        .set_library_root(Some(&library_new))
        .await
        .expect("set root");

    assert_eq!(report.relocated.len(), 2, "both mods relocated: {report:?}");
    assert!(
        library_new.join("gimi").exists(),
        "new gimi subtree present"
    );
    assert!(
        !library_default.join("gimi").join(&mod_a.id).exists(),
        "old per-mod path is gone",
    );

    // Junctions point into the new Library.
    let link_a = game_mods.join("Mod A");
    let link_b = game_mods.join("Mod B");
    assert!(link_a.exists() && link_a.join("merged.ini").exists());
    assert!(link_b.exists() && link_b.join("merged.ini").exists());

    let resolved = core.resolved_library_root().await.expect("resolved");
    assert_eq!(resolved, library_new);
}

#[tokio::test]
async fn global_relocation_preserves_custom_library_paths_at_component_boundaries() {
    let tmp = TempDir::new().expect("tmp");
    let root = fs::canonicalize(tmp.path()).expect("canonical fixture root");
    let old = root.join("library");
    let new = root.join("relocated");
    let sibling = root.join("library-custom");
    let independent = root.join("independent");
    let unmoved_child = old.join("custom-storage");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(old.clone(), &db_url).await.expect("core");
    core.set_library_path_for_game(GameCode::Srmi, Some(&sibling))
        .await
        .expect("sibling override");
    core.set_library_path_for_game(GameCode::Zzmi, Some(&independent))
        .await
        .expect("independent override");

    core.set_library_path_for_game(GameCode::Wwmi, Some(&unmoved_child))
        .await
        .expect("unmoved child override");
    // A legacy explicit override of a standard game directory must follow
    // its bytes, just like a default game directory does.
    core.set_library_path_for_game(GameCode::Gimi, Some(&old.join("gimi")))
        .await
        .expect("explicit moved child override");

    let child = make_mod(&core, GameCode::Gimi, "Child", &root.join("fixture-a")).await;
    let neighbor = make_mod(&core, GameCode::Srmi, "Neighbor", &root.join("fixture-b")).await;
    let custom = make_mod(&core, GameCode::Zzmi, "Custom", &root.join("fixture-c")).await;
    let nested = make_mod(
        &core,
        GameCode::Wwmi,
        "Unmoved child",
        &root.join("fixture-d"),
    )
    .await;
    for (installed, bytes) in [
        (&child, b"child"),
        (&neighbor, b"other"),
        (&custom, b"third"),
        (&nested, b"four!"),
    ] {
        fs::write(installed.library_path.join("payload.bin"), bytes).expect("fixture payload");
    }

    let report = core
        .set_library_root(Some(&new))
        .await
        .expect("global move");
    let neighbor_row = core.list_mods(GameCode::Srmi).await.expect("neighbor row");
    assert_eq!(
        neighbor_row[0].library_path, neighbor.library_path,
        "neighbor sharing the root's name prefix must retain its original path"
    );
    let custom_row = core.list_mods(GameCode::Zzmi).await.expect("custom row");
    assert_eq!(custom_row[0].library_path, custom.library_path);
    let nested_row = core
        .list_mods(GameCode::Wwmi)
        .await
        .expect("unmoved child row");
    assert_eq!(nested_row[0].library_path, nested.library_path);
    let child_row = core.list_mods(GameCode::Gimi).await.expect("child row");
    assert_eq!(child_row[0].library_path, new.join("gimi").join(&child.id));
    assert_eq!(report.relocated, vec![child.id]);
    assert_eq!(report.moved_directories, vec![new.join("gimi")]);
    assert!(!child.library_path.exists());
    for (row, bytes) in [
        (&child_row[0], b"child"),
        (&neighbor_row[0], b"other"),
        (&custom_row[0], b"third"),
        (&nested_row[0], b"four!"),
    ] {
        assert_eq!(
            fs::read(row.library_path.join("payload.bin")).expect("payload"),
            bytes
        );
        assert!(
            core.audit_library(row.game)
                .await
                .expect("audit")
                .unreferenced
                .is_empty(),
            "tracked files must not become cleanup candidates"
        );
        let reveal = core
            .unreferenced_library_dir_for_reveal(row.game, &row.library_path)
            .await;
        assert!(
            matches!(reveal, Err(Error::NotAnUnreferencedLibraryDir {ref reason, ..}) if reason.contains("a Mod now references it")),
            "the shared cleanup ownership guard must recognize the Mod: {reveal:?}"
        );
    }
    assert_eq!(
        core.resolved_library_root_for(GameCode::Srmi)
            .await
            .unwrap(),
        sibling
    );
    assert_eq!(
        core.resolved_library_root_for(GameCode::Zzmi)
            .await
            .unwrap(),
        independent
    );
    assert_eq!(
        core.resolved_library_root_for(GameCode::Wwmi)
            .await
            .unwrap(),
        unmoved_child
    );
    assert_eq!(
        core.resolved_library_root_for(GameCode::Gimi)
            .await
            .unwrap(),
        new.join("gimi")
    );
    assert!(!root.join("relocated-custom").exists());
    assert!(!new.join("custom-storage").exists());
}

async fn make_enabled_relocation_mod(
    core: &Core,
    root: &std::path::Path,
    game: GameCode,
    name: &str,
) -> (gmm_lib::core::Mod, std::path::PathBuf) {
    let game_install = root.join(format!("game-{}", game.as_str()));
    let game_mods = game_install.join("Mods");
    fs::create_dir_all(&game_mods).unwrap();
    core.set_game_install_path(game, support::seed_game_install(game, &game_install))
        .await
        .unwrap();
    let installed = make_mod(
        core,
        game,
        name,
        &root.join(format!("fixture-{}", game.as_str())),
    )
    .await;
    fs::write(
        installed.library_path.join("merged.ini"),
        b"[TextureOverride]\r\nhash=1\r\n",
    )
    .unwrap();
    fs::create_dir_all(installed.library_path.join("nested/empty")).unwrap();
    fs::write(
        installed.library_path.join("nested/文件.bin"),
        [0, 255, 3, 7],
    )
    .unwrap();
    core.set_enabled(&installed.id, true, &game_mods)
        .await
        .unwrap();
    (installed, game_mods.join(name))
}

async fn assert_repaired_relocation(
    core: &Core,
    installed: &gmm_lib::core::Mod,
    destination: &std::path::Path,
    link: &std::path::Path,
) {
    let rows = core.list_mods(installed.game).await.unwrap();
    let row = rows.iter().find(|row| row.id == installed.id).unwrap();
    assert_eq!(
        row.library_path, destination,
        "already-moved Mod must be reconnected to its exact destination"
    );
    assert!(row.enabled);
    assert!(!installed.library_path.exists());
    assert_eq!(
        fs::canonicalize(link).unwrap(),
        fs::canonicalize(destination).unwrap()
    );
    for path in [destination, link] {
        assert_eq!(
            fs::read(path.join("merged.ini")).unwrap(),
            b"[TextureOverride]\r\nhash=1\r\n"
        );
        assert_eq!(
            fs::read(path.join("nested/文件.bin")).unwrap(),
            [0, 255, 3, 7]
        );
        assert!(path.join("nested/empty").is_dir());
    }
    assert!(core
        .audit_library(installed.game)
        .await
        .unwrap()
        .unreferenced
        .is_empty());
    let reveal = core
        .unreferenced_library_dir_for_reveal(installed.game, destination)
        .await;
    assert!(
        matches!(reveal, Err(Error::NotAnUnreferencedLibraryDir {ref reason, ..}) if reason.contains("a Mod now references it")),
        "{reveal:?}"
    );
}

#[tokio::test]
async fn global_relocation_retry_repairs_mods_after_a_partial_move() {
    let tmp = TempDir::new().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let old = root.join("library");
    let new = root.join("relocated");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(old.clone(), &db_url).await.unwrap();
    let (first, first_link) =
        make_enabled_relocation_mod(&core, &root, GameCode::Gimi, "First").await;
    let (second, second_link) =
        make_enabled_relocation_mod(&core, &root, GameCode::Srmi, "Second").await;
    let first_destination = new.join("gimi").join(&first.id);
    let second_destination = new.join("srmi").join(&second.id);
    // A single file at `srmi` can be replaced by a directory rename on
    // Windows. A nonempty destination directory prevents that rename, and
    // the file at the second Mod's name prevents the copy fallback from
    // creating that Mod's directory on either platform.
    fs::create_dir_all(new.join("srmi")).unwrap();
    fs::write(&second_destination, b"generated obstruction").unwrap();

    let error = core
        .set_library_root(Some(&new))
        .await
        .expect_err("second game obstruction must interrupt the move");
    assert!(
        matches!(error, Error::Io { ref path, .. } if path == &second_destination),
        "copy fallback must fail at the second Mod's obstructed directory: {error}"
    );
    assert!(!first.library_path.exists());
    assert!(first_destination.is_dir());
    assert!(second.library_path.is_dir());
    for path in [&first_destination, &second.library_path] {
        assert_eq!(
            fs::read(path.join("merged.ini")).unwrap(),
            b"[TextureOverride]\r\nhash=1\r\n"
        );
        assert_eq!(
            fs::read(path.join("nested/文件.bin")).unwrap(),
            [0, 255, 3, 7]
        );
        assert!(path.join("nested/empty").is_dir());
    }
    assert_eq!(
        fs::read(&second_destination).unwrap(),
        b"generated obstruction"
    );
    assert_eq!(core.resolved_library_root().await.unwrap(), old);
    for installed in [&first, &second] {
        assert_eq!(
            core.resolved_library_root_for(installed.game)
                .await
                .unwrap(),
            old.join(installed.game.as_str())
        );
        let rows = core.list_mods(installed.game).await.unwrap();
        let row = rows.iter().find(|row| row.id == installed.id).unwrap();
        assert_eq!(
            row.library_path, installed.library_path,
            "failed move must leave the recorded path uncommitted"
        );
        assert!(
            row.enabled,
            "failed move must preserve the recorded enabled flag"
        );
    }
    for link in [&first_link, &second_link] {
        assert!(
            matches!(fs::symlink_metadata(link), Err(error) if error.kind() == std::io::ErrorKind::NotFound),
            "the interrupted move must have withdrawn its deployment links"
        );
    }
    fs::rename(&second_destination, root.join("obstruction")).unwrap();

    let report = core
        .set_library_root(Some(&new))
        .await
        .expect("retry must repair both games");
    assert_repaired_relocation(
        &core,
        &first,
        &new.join("gimi").join(&first.id),
        &first_link,
    )
    .await;
    assert_repaired_relocation(
        &core,
        &second,
        &new.join("srmi").join(&second.id),
        &second_link,
    )
    .await;
    assert_eq!(report.relocated.len(), 2);
    assert!(report.relocated.contains(&first.id) && report.relocated.contains(&second.id));
    assert_eq!(report.moved_directories, vec![new.join("srmi")]);
    assert!(report.failed_junction_restores.is_empty());
    assert_eq!(
        fs::read(root.join("obstruction")).unwrap(),
        b"generated obstruction"
    );
}

#[tokio::test]
async fn relocation_repairs_manually_moved_global_and_per_game_libraries() {
    for per_game in [false, true] {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let old = root.join("library");
        let new = root.join("relocated");
        let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
        let core = Core::new(old.clone(), &db_url).await.unwrap();
        let old_game = if per_game {
            root.join("custom")
        } else {
            old.join("gimi")
        };
        core.set_library_path_for_game(GameCode::Gimi, Some(&old_game))
            .await
            .unwrap();
        let (installed, link) =
            make_enabled_relocation_mod(&core, &root, GameCode::Gimi, "Manual").await;
        let new_game = if per_game {
            new.clone()
        } else {
            new.join("gimi")
        };
        fs::rename(if per_game { &old_game } else { &old }, &new).unwrap();
        let report = if per_game {
            core.set_library_path_for_game(GameCode::Gimi, Some(&new))
                .await
        } else {
            core.set_library_root(Some(&new)).await
        }
        .expect("manual move must reconnect existing bytes");
        assert_repaired_relocation(&core, &installed, &new_game.join(&installed.id), &link).await;
        assert_eq!(
            core.resolved_library_root_for(GameCode::Gimi)
                .await
                .unwrap(),
            new_game
        );
        assert_eq!(report.relocated, vec![installed.id]);
        assert!(report.moved_directories.is_empty());
        assert!(report.failed_junction_restores.is_empty());
    }
}

#[tokio::test]
async fn relocation_allows_stale_missing_mod_and_uncreated_override() {
    for per_game in [false, true] {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let old = root.join("library");
        let new = root.join("relocated");
        let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
        let core = Core::new(old.clone(), &db_url).await.unwrap();
        core.set_library_path_for_game(GameCode::Srmi, Some(&old.join("srmi")))
            .await
            .unwrap();
        let (healthy, link) =
            make_enabled_relocation_mod(&core, &root, GameCode::Gimi, "Healthy").await;
        let stale = make_mod(&core, GameCode::Gimi, "Stale", &root.join("fixture-stale")).await;
        let detached = root.join("detached");
        fs::rename(&stale.library_path, &detached).unwrap();
        let report = if per_game {
            core.set_library_path_for_game(GameCode::Gimi, Some(&new))
                .await
        } else {
            core.set_library_root(Some(&new)).await
        }
        .expect("missing Mod and empty override must not block healthy relocation");
        let new_game = if per_game {
            new.clone()
        } else {
            new.join("gimi")
        };
        assert_repaired_relocation(&core, &healthy, &new_game.join(&healthy.id), &link).await;
        let rows = core.list_mods(GameCode::Gimi).await.unwrap();
        let row = rows.iter().find(|row| row.id == stale.id).unwrap();
        assert_eq!(row.library_path, new_game.join(&stale.id));
        assert!(!row.library_path.exists());
        assert_eq!(
            fs::read(detached.join("merged.ini")).unwrap(),
            b"[TextureOverride]\nhash=1\n"
        );
        assert_eq!(report.relocated.len(), 2);
        let imported = make_mod(
            &core,
            GameCode::Gimi,
            "After move",
            &root.join("after-move"),
        )
        .await;
        assert_eq!(imported.library_path.parent().unwrap(), new_game);
    }
}

// A dangling root alias simulates the unavailable old namespace without
// unmounting a real device. Real Windows volume behavior belongs to CI.
#[cfg(unix)]
#[tokio::test]
async fn relocation_allows_unresolvable_old_root_repair_reset_and_import() {
    for per_game in [false, true] {
        for (recovered, reset_directly) in [(false, false), (true, false), (false, true)] {
            let tmp = TempDir::new().unwrap();
            let root = fs::canonicalize(tmp.path()).unwrap();
            let default = root.join("default");
            let mounted = root.join("mounted");
            let old = root.join("old-volume");
            let new = if reset_directly {
                default.clone()
            } else {
                root.join("new-volume")
            };
            let detached = root.join("detached");
            let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
            let core = Core::new(default.clone(), &db_url).await.unwrap();
            fs::create_dir(&mounted).unwrap();
            gmm_lib::core::junction::create(&old, &mounted).unwrap();
            if per_game {
                core.set_library_path_for_game(GameCode::Gimi, Some(&old.join("gimi")))
                    .await
                    .unwrap();
            } else {
                core.set_library_root(Some(&old)).await.unwrap();
            }
            let (installed, link) =
                make_enabled_relocation_mod(&core, &root, GameCode::Gimi, "Old volume").await;
            fs::rename(&mounted, if recovered { &new } else { &detached }).unwrap();
            assert!(fs::canonicalize(&old).is_err());
            let new_game = new.join("gimi");
            let report = if per_game {
                core.set_library_path_for_game(
                    GameCode::Gimi,
                    (!reset_directly).then_some(new_game.as_path()),
                )
                .await
            } else {
                core.set_library_root((!reset_directly).then_some(new.as_path()))
                    .await
            }
            .expect("unresolvable old root must not prevent recovery or changing root");
            assert_eq!(report.relocated, vec![installed.id.clone()]);
            if recovered {
                assert_repaired_relocation(&core, &installed, &new_game.join(&installed.id), &link)
                    .await;
            } else {
                assert_eq!(
                    core.list_mods(GameCode::Gimi).await.unwrap()[0].library_path,
                    new_game.join(&installed.id)
                );
                let detached_game = detached.join("gimi");
                assert_eq!(
                    fs::read(detached_game.join(&installed.id).join("nested/文件.bin")).unwrap(),
                    [0, 255, 3, 7]
                );
            }
            let imported = make_mod(
                &core,
                GameCode::Gimi,
                "After loss",
                &root.join("after-loss"),
            )
            .await;
            assert_eq!(imported.library_path.parent().unwrap(), new_game);
            if per_game {
                core.set_library_path_for_game(GameCode::Gimi, None)
                    .await
                    .unwrap();
            } else {
                core.set_library_root(None).await.unwrap();
            }
            let after_reset = make_mod(
                &core,
                GameCode::Gimi,
                "After reset",
                &root.join("after-reset"),
            )
            .await;
            assert_eq!(
                after_reset.library_path.parent().unwrap(),
                default.join("gimi")
            );
            assert!(core
                .audit_library(GameCode::Gimi)
                .await
                .unwrap()
                .unreferenced
                .is_empty());
        }
    }
}

#[tokio::test]
async fn relocation_refuses_a_link_at_the_missing_mod_destination() {
    let tmp = TempDir::new().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let old = root.join("library");
    let new = root.join("relocated");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(old.clone(), &db_url).await.unwrap();
    let (installed, link) =
        make_enabled_relocation_mod(&core, &root, GameCode::Gimi, "Missing").await;
    let detached = root.join("detached");
    fs::rename(&old, &detached).unwrap();

    // An alias at the expected address is still uncertain evidence.
    let destination = new.join("gimi").join(&installed.id);
    fs::create_dir_all(destination.parent().unwrap()).unwrap();
    let detached_mod = detached.join("gimi").join(&installed.id);
    gmm_lib::core::junction::create(&destination, &detached_mod).unwrap();
    let error = core
        .set_library_root(Some(&new))
        .await
        .expect_err("destination alias must refuse");
    assert!(
        matches!(error, Error::Io { ref path, ref source } if path == &destination && source.kind() == std::io::ErrorKind::InvalidInput),
        "{error}"
    );
    assert_eq!(core.resolved_library_root().await.unwrap(), old);
    assert!(fs::symlink_metadata(&link).is_ok());
    assert_eq!(
        fs::read(detached_mod.join("nested/文件.bin")).unwrap(),
        [0, 255, 3, 7]
    );
    // A game-directory link at the proposed destination can also point
    // outside the selected new root, even if the Mod leaf is ordinary.
    fs::rename(new.join("gimi"), root.join("saved-fixture")).unwrap();
    gmm_lib::core::junction::create(&new.join("gimi"), &detached.join("gimi")).unwrap();
    let error = core
        .set_library_root(Some(&new))
        .await
        .expect_err("external destination namespace must refuse");
    assert!(
        matches!(error, Error::Io { ref path, ref source } if path == &destination && source.kind() == std::io::ErrorKind::InvalidInput),
        "{error}"
    );
    assert_eq!(core.resolved_library_root().await.unwrap(), old);
    assert_eq!(
        fs::read(detached_mod.join("nested/文件.bin")).unwrap(),
        [0, 255, 3, 7]
    );
}

#[tokio::test]
async fn relocation_refuses_already_moved_destination_owned_by_another_mod() {
    let tmp = TempDir::new().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let old = root.join("library");
    let new = root.join("relocated");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(old.clone(), &db_url).await.unwrap();
    let (first, first_link) =
        make_enabled_relocation_mod(&core, &root, GameCode::Gimi, "First").await;
    let second = make_mod(
        &core,
        GameCode::Srmi,
        "Other owner",
        &root.join("fixture-other"),
    )
    .await;
    fs::create_dir_all(&new).unwrap();
    fs::rename(old.join("gimi"), new.join("gimi")).unwrap();
    let destination = new.join("gimi").join(&first.id);
    persist_mod_library_path(&tmp, &second.id, &destination).await;
    let error = core
        .set_library_root(Some(&new))
        .await
        .expect_err("another owner must prevent recovery");
    assert!(
        matches!(error, Error::Io { ref path, ref source } if path == &destination && source.kind() == std::io::ErrorKind::AlreadyExists),
        "{error}"
    );
    assert_eq!(core.resolved_library_root().await.unwrap(), old);
    assert_eq!(
        core.list_mods(GameCode::Gimi).await.unwrap()[0].library_path,
        first.library_path
    );
    assert_eq!(
        core.list_mods(GameCode::Srmi).await.unwrap()[0].library_path,
        destination
    );
    assert!(fs::symlink_metadata(&first_link).is_ok());
    assert_eq!(
        fs::read(destination.join("nested/文件.bin")).unwrap(),
        [0, 255, 3, 7]
    );
    assert!(second.library_path.join("merged.ini").is_file());
}

#[tokio::test]
async fn global_relocation_resolves_a_legacy_alias_before_moving() {
    let tmp = TempDir::new().expect("tmp");
    let root = fs::canonicalize(tmp.path()).expect("canonical fixture root");
    let old = root.join("library");
    let new = root.join("relocated");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(old.clone(), &db_url).await.expect("core");
    let child = make_mod(&core, GameCode::Gimi, "Child", &root.join("fixture")).await;
    let alias = root.join("alias");
    gmm_lib::core::junction::create(&alias, &old).expect("alias of old root");
    let aliased_child = alias.join("gimi").join(&child.id);
    persist_mod_library_path(&tmp, &child.id, &aliased_child).await;

    let report = core.set_library_root(Some(&new)).await.expect("move");
    assert_eq!(report.relocated, vec![child.id.clone()]);
    let rows = core.list_mods(GameCode::Gimi).await.expect("mod row");
    assert_eq!(rows[0].library_path, new.join("gimi").join(&child.id));
    assert_eq!(
        fs::read(rows[0].library_path.join("merged.ini")).unwrap(),
        b"[TextureOverride]\nhash=1\n"
    );
    assert!(!child.library_path.exists());
    assert!(core
        .audit_library(GameCode::Gimi)
        .await
        .unwrap()
        .unreferenced
        .is_empty());
}

#[tokio::test]
async fn global_relocation_moves_an_outward_link_spelling_without_moving_its_target() {
    let tmp = TempDir::new().expect("tmp");
    let root = fs::canonicalize(tmp.path()).expect("canonical fixture root");
    let old = root.join("library");
    let new = root.join("relocated");
    let custom = root.join("external");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(old.clone(), &db_url).await.expect("core");
    core.set_library_path_for_game(GameCode::Srmi, Some(&custom))
        .await
        .expect("custom override");
    let child = make_mod(&core, GameCode::Gimi, "Child", &root.join("fixture-a")).await;
    let external = make_mod(&core, GameCode::Srmi, "External", &root.join("fixture-b")).await;
    let alias = old.join("gimi").join("external-alias");
    gmm_lib::core::junction::create(&alias, &custom).expect("outward alias");
    let aliased_mod = alias.join(&external.id);
    persist_mod_library_path(&tmp, &external.id, &aliased_mod).await;

    let report = core
        .set_library_root(Some(&new))
        .await
        .expect("move the link entry with its parent");
    assert_eq!(core.resolved_library_root().await.unwrap(), new);
    let mapped = new.join("gimi").join("external-alias").join(&external.id);
    assert_eq!(
        core.list_mods(GameCode::Srmi).await.unwrap()[0].library_path,
        mapped
    );
    assert_eq!(
        fs::canonicalize(&mapped).unwrap(),
        fs::canonicalize(&external.library_path).unwrap()
    );
    assert!(new
        .join("gimi")
        .join(&child.id)
        .join("merged.ini")
        .is_file());
    assert_eq!(
        fs::read(external.library_path.join("merged.ini")).unwrap(),
        b"[TextureOverride]\nhash=1\n"
    );
    assert_eq!(
        core.resolved_library_root_for(GameCode::Srmi)
            .await
            .unwrap(),
        custom
    );
    assert_eq!(report.relocated.len(), 2);
    assert!(core
        .audit_library(GameCode::Srmi)
        .await
        .unwrap()
        .unreferenced
        .is_empty());
}

#[tokio::test]
async fn global_relocation_moves_a_game_root_link_but_preserves_direct_external_records() {
    let tmp = TempDir::new().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let old = root.join("library");
    let new = root.join("relocated");
    let target = root.join("external-target");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(old.clone(), &db_url).await.unwrap();
    let (linked, link) =
        make_enabled_relocation_mod(&core, &root, GameCode::Gimi, "Linked root").await;
    fs::rename(old.join("gimi"), &target).unwrap();
    gmm_lib::core::junction::create(&old.join("gimi"), &target).unwrap();
    core.set_library_path_for_game(GameCode::Srmi, Some(&target))
        .await
        .unwrap();
    let (external, external_link) =
        make_enabled_relocation_mod(&core, &root, GameCode::Srmi, "External Mod").await;
    let report = core
        .set_library_root(Some(&new))
        .await
        .expect("ordinary linked source relocation");
    assert_repaired_relocation(&core, &linked, &new.join("gimi").join(&linked.id), &link).await;
    assert_eq!(
        core.list_mods(GameCode::Srmi).await.unwrap()[0].library_path,
        external.library_path
    );
    assert_eq!(
        fs::canonicalize(&external_link).unwrap(),
        fs::canonicalize(&external.library_path).unwrap()
    );
    assert_eq!(
        fs::read(external.library_path.join("nested/文件.bin")).unwrap(),
        [0, 255, 3, 7]
    );
    assert_eq!(report.relocated, vec![linked.id]);
    assert_eq!(
        core.resolved_library_root_for(GameCode::Srmi)
            .await
            .unwrap(),
        target
    );
    assert!(core
        .audit_library(GameCode::Srmi)
        .await
        .unwrap()
        .unreferenced
        .is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn global_relocation_rebases_a_case_and_drive_alias_on_windows() {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let tmp = TempDir::new().expect("tmp");
    let root = fs::canonicalize(tmp.path()).expect("canonical fixture root");
    let old = root.join("library");
    let new = root.join("relocated");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(old.clone(), &db_url).await.expect("core");
    let child = make_mod(&core, GameCode::Gimi, "Child", &root.join("fixture")).await;
    let mut spelling: Vec<u16> = root.as_os_str().encode_wide().collect();
    let colon = spelling
        .iter()
        .position(|&ch| ch == b':' as u16)
        .expect("drive path");
    let drive = &mut spelling[colon - 1];
    *drive = if (b'A' as u16..=b'Z' as u16).contains(drive) {
        *drive + 32
    } else {
        *drive - 32
    };
    let alias = std::path::PathBuf::from(std::ffi::OsString::from_wide(&spelling))
        .join("LIBRARY")
        .join("GIMI")
        .join(&child.id);
    assert!(alias.is_dir(), "ordinary NTFS aliases must resolve");
    persist_mod_library_path(&tmp, &child.id, &alias).await;
    let report = core.set_library_root(Some(&new)).await.expect("move");
    assert_eq!(report.relocated, vec![child.id.clone()]);
    let rows = core.list_mods(GameCode::Gimi).await.expect("mod row");
    assert_eq!(rows[0].library_path, new.join("gimi").join(&child.id));
    assert_eq!(
        fs::read(rows[0].library_path.join("merged.ini")).unwrap(),
        b"[TextureOverride]\nhash=1\n"
    );
    assert!(core
        .audit_library(GameCode::Gimi)
        .await
        .unwrap()
        .unreferenced
        .is_empty());
}

/// Relocation withdraws every enabled deployment before moving Library bytes.
/// If that withdrawal fails, continuing would leave the game loading through a
/// deployment entry whose target is about to move.
///
/// Mutation oracle: discarding `junction::remove`'s result in `move_root`
/// makes relocation return `Ok` and fires the named refusal assertion below.
#[tokio::test]
async fn relocation_stops_when_a_deployment_entry_survives_withdrawal() {
    let tmp = TempDir::new().expect("tmp");
    let library_default = tmp.path().join("default_library");
    let library_new = tmp.path().join("relocated_library");
    let game_install = tmp.path().join("Genshin");
    let game_mods = game_install.join("Mods");
    fs::create_dir_all(&game_mods).expect("mods dir");

    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_default.clone(), &db_url)
        .await
        .expect("init core");
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &game_install),
    )
    .await
    .expect("install path");
    let installed = make_mod(
        &core,
        GameCode::Gimi,
        "Withdrawal Refusal",
        &tmp.path().join("fixture"),
    )
    .await;
    core.set_enabled(&installed.id, true, &game_mods)
        .await
        .expect("enable Mod");

    let deployment = game_mods.join("Withdrawal Refusal");
    gmm_lib::core::junction::remove(&deployment).expect("remove real deployment Junction");
    fs::create_dir(&deployment).expect("plant non-link deployment entry");
    fs::write(deployment.join("still-loading.ini"), b"hash=2\n")
        .expect("make the deployment entry non-empty so removal must fail");

    let error = core
        .set_library_root(Some(&library_new))
        .await
        .expect_err("relocation must stop when a deployment entry survives withdrawal");
    assert!(
        matches!(error, Error::Io { ref path, .. } if path == &deployment),
        "relocation must identify the deployment entry whose withdrawal failed, got: {error}",
    );
    assert!(
        installed.library_path.join("merged.ini").is_file(),
        "failed withdrawal must stop relocation before Library bytes move",
    );
    assert!(
        deployment.join("still-loading.ini").is_file(),
        "the surviving deployment entry must remain visible and unreported as removed",
    );
}

/// A Library root may never overlap the Model Importer backup tree
/// (`<data dir>/backups`): importer backups and their sidecar
/// recovery-remnant markers are written there outside the Library writer
/// fence, and Library content inside the backups tree could become an
/// importer rollback candidate.
///
/// Mutation oracle: deleting the `ensure_library_root_disjoint_from_backups`
/// call in `set_library_path_for_game` lets the override relocate Library
/// bytes and fires the named refusal assertions below.
#[tokio::test]
async fn per_game_library_override_may_not_overlap_the_importer_backup_tree() {
    let tmp = TempDir::new().expect("tmp");
    let library_default = tmp.path().join("default_library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_default.clone(), &db_url)
        .await
        .expect("init core");
    let backups_root = tmp.path().join("backups");
    let not_yet = backups_root.join("library");

    // The backup tree does not exist until the first importer install, so
    // the refusal cannot rely on canonicalising it.
    let error = core
        .set_library_path_for_game(GameCode::Gimi, Some(&not_yet))
        .await
        .expect_err("a per-game override inside a not-yet-created backup tree must be refused");
    assert!(
        matches!(error, Error::LibraryRootOverlapsBackups { .. }),
        "the refusal must cover a root inside a not-yet-created backup tree, got: {error}",
    );

    fs::create_dir_all(backups_root.join("gimi")).expect("backup tree");

    let error = core
        .set_library_path_for_game(GameCode::Gimi, Some(&backups_root))
        .await
        .expect_err("a per-game override at the backup tree root must be refused");
    assert!(
        matches!(error, Error::LibraryRootOverlapsBackups { ref path, .. } if path == &backups_root),
        "the refusal must name the overlapping root, got: {error}",
    );

    let inside = backups_root.join("gimi").join("library");
    let error = core
        .set_library_path_for_game(GameCode::Gimi, Some(&inside))
        .await
        .expect_err("a per-game override inside the backup tree must be refused");
    assert!(
        matches!(error, Error::LibraryRootOverlapsBackups { .. }),
        "the refusal must also cover a root inside the backup tree, got: {error}",
    );

    // The data directory contains the backup tree, so the unfenced marker
    // writes would land inside Library storage too.
    let error = core
        .set_library_path_for_game(GameCode::Gimi, Some(tmp.path()))
        .await
        .expect_err("a root containing the backup tree must be refused");
    assert!(
        matches!(error, Error::LibraryRootOverlapsBackups { .. }),
        "the refusal must also cover a root containing the backup tree, got: {error}",
    );

    assert_eq!(
        core.resolved_library_root_for(GameCode::Gimi)
            .await
            .expect("resolved root"),
        library_default.join("gimi"),
        "every refused override must leave the effective Library root untouched",
    );
}

/// The global Library root obeys the same importer-backup-tree
/// disjointness rule as the per-game override.
///
/// Mutation oracle: deleting the `ensure_library_root_disjoint_from_backups`
/// call in `set_library_root` lets the global root relocate Library bytes
/// into the backup tree and fires the named refusal assertion below.
#[tokio::test]
async fn global_library_root_may_not_overlap_the_importer_backup_tree() {
    let tmp = TempDir::new().expect("tmp");
    let library_default = tmp.path().join("default_library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_default.clone(), &db_url)
        .await
        .expect("init core");
    let backups_root = tmp.path().join("backups");
    fs::create_dir_all(backups_root.join("gimi")).expect("backup tree");

    let error = core
        .set_library_root(Some(&backups_root))
        .await
        .expect_err("a global root at the backup tree must be refused");
    assert!(
        matches!(error, Error::LibraryRootOverlapsBackups { ref path, .. } if path == &backups_root),
        "the refusal must name the overlapping root, got: {error}",
    );

    assert_eq!(
        core.resolved_library_root().await.expect("resolved root"),
        library_default,
        "a refused global root must leave the effective Library root untouched",
    );
}

/// Existing settings written by an older GMM must pass through the same
/// validating resolver as newly selected roots. Settings still reads the raw
/// override, and changing away from the unsafe root repairs only the setting.
///
/// Mutation oracle: removing validation from `resolved_library_root` or
/// `resolved_library_root_for` fires the named existing-overlap assertions.
#[tokio::test]
async fn existing_overlapping_library_configuration_is_refused_when_used_but_remains_fixable() {
    let tmp = TempDir::new().expect("tmp");
    let library_default = tmp.path().join("default_library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_default.clone(), &db_url)
        .await
        .expect("init core");
    let backups_root = tmp.path().join("backups");
    let unsafe_global = backups_root.join("legacy-library");
    fs::create_dir_all(&unsafe_global).expect("legacy overlapping root");
    fs::write(unsafe_global.join("must-stay.txt"), b"untouched").expect("unsafe-root sentinel");
    persist_library_setting(&tmp, "library.root", &unsafe_global).await;

    let global = core.resolved_library_root().await;
    assert!(
        matches!(
            global,
            Err(Error::LibraryRootOverlapsBackups { ref path, ref backups })
                if path == &unsafe_global && backups == &backups_root
        ),
        "an existing global overlap must be refused when GMM resolves it for use and name both paths, got: {global:?}",
    );
    assert_eq!(
        core.library_root_override()
            .await
            .expect("read raw global override"),
        Some(unsafe_global.clone()),
        "Settings must still be able to read the unsafe override so the user can repair it",
    );

    let safe_global = tmp.path().join("safe-library");
    core.set_library_root(Some(&safe_global))
        .await
        .expect("repair unsafe global setting");
    assert_eq!(
        core.resolved_library_root()
            .await
            .expect("resolved repaired global"),
        safe_global,
    );
    assert_eq!(
        fs::read(unsafe_global.join("must-stay.txt")).expect("read unsafe-root sentinel"),
        b"untouched",
        "repair must not read, move, or delete bytes from the overlapping root",
    );

    let unsafe_game = backups_root.join("legacy-gimi");
    fs::create_dir_all(&unsafe_game).expect("legacy per-game overlapping root");
    persist_library_setting(&tmp, "library.gimi", &unsafe_game).await;
    let per_game = core.resolved_library_root_for(GameCode::Gimi).await;
    assert!(
        matches!(
            per_game,
            Err(Error::LibraryRootOverlapsBackups { ref path, ref backups })
                if path == &unsafe_game && backups == &backups_root
        ),
        "an existing per-game overlap must be refused when GMM resolves it for use and name both paths, got: {per_game:?}",
    );
    assert_eq!(
        core.library_root_override_for_game(GameCode::Gimi)
            .await
            .expect("read raw per-game override"),
        Some(unsafe_game),
        "Settings must still be able to read the unsafe per-game override",
    );

    let safe_game = tmp.path().join("safe-gimi");
    core.set_library_path_for_game(GameCode::Gimi, Some(&safe_game))
        .await
        .expect("repair unsafe per-game setting");
    assert_eq!(
        core.resolved_library_root_for(GameCode::Gimi)
            .await
            .expect("resolved repaired per-game root"),
        safe_game,
    );
}

/// Repairing a configured-root overlap deliberately leaves every recorded Mod
/// path untouched. Settings must therefore keep reporting the real remaining
/// condition even after the configured root itself is safe.
///
/// Mutation oracle: removing the Mod-path overlap collection from the Settings
/// response fires the named post-repair assertion below.
#[tokio::test]
async fn repaired_root_still_reports_mods_resolving_inside_importer_backups() {
    let tmp = TempDir::new().expect("tmp");
    let safe_root = tmp.path().join("safe-library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(safe_root.clone(), &db_url)
        .await
        .expect("init core");

    let stranded = make_mod(
        &core,
        GameCode::Gimi,
        "Stranded Mod",
        &tmp.path().join("stranded-fixture"),
    )
    .await;
    let outside = make_mod(
        &core,
        GameCode::Gimi,
        "Outside Mod",
        &tmp.path().join("outside-fixture"),
    )
    .await;

    let backups_root = tmp.path().join("backups");
    let legacy_root = backups_root.join("legacy-library");
    let stranded_path = legacy_root.join("gimi").join(&stranded.id);
    fs::create_dir_all(stranded_path.parent().expect("stranded parent"))
        .expect("legacy Library parent");
    fs::rename(&stranded.library_path, &stranded_path).expect("move legacy Mod fixture");
    persist_mod_library_path(&tmp, &stranded.id, &stranded_path).await;

    // A path spelled inside backups but resolving through a Junction to a
    // disjoint directory is not the condition this warning describes.
    let outside_alias = backups_root.join("outside-alias");
    gmm_lib::core::junction::create(&outside_alias, &outside.library_path)
        .expect("create outside alias");
    persist_mod_library_path(&tmp, &outside.id, &outside_alias).await;

    persist_library_setting(&tmp, "library.root", &legacy_root).await;
    core.set_library_root(Some(&safe_root))
        .await
        .expect("repair configured root");

    let paths = commands::library_paths_for_core(&core)
        .await
        .expect("read Settings Library paths after repair");
    assert!(
        paths.overlaps.is_empty(),
        "precondition: the configured root itself is repaired: {:?}",
        paths.overlaps,
    );
    assert_eq!(
        paths.mod_overlaps
            .iter()
            .map(|overlap| (&overlap.mod_id, &overlap.path))
            .collect::<Vec<_>>(),
        vec![(&stranded.id, &stranded_path)],
        "Settings must keep warning about every Mod still resolving inside the backup tree without flagging a path that resolves outside it",
    );
}

/// A setting-only repair is a different outcome from an ordinary successful
/// relocation, for both global and per-game legacy configurations.
///
/// Mutation oracle: returning `MoveReport::default()` from either repair branch
/// fires the corresponding named outcome assertion below.
#[tokio::test]
async fn overlap_repairs_report_that_no_library_move_was_attempted() {
    let tmp = TempDir::new().expect("tmp");
    let safe_root = tmp.path().join("safe-library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(safe_root.clone(), &db_url)
        .await
        .expect("init core");
    let backups_root = tmp.path().join("backups");

    persist_library_setting(&tmp, "library.root", &backups_root.join("legacy-global")).await;
    let global = core
        .set_library_root(Some(&safe_root))
        .await
        .expect("repair global overlap");
    assert!(
        global.overlap_repair,
        "global overlap repair must report a setting-only repair instead of looking like a successful Library move: {global:?}",
    );

    persist_library_setting(&tmp, "library.gimi", &backups_root.join("legacy-gimi")).await;
    let per_game = core
        .set_library_path_for_game(GameCode::Gimi, None)
        .await
        .expect("repair per-game overlap");
    assert!(
        per_game.overlap_repair,
        "per-game overlap repair must report a setting-only repair instead of looking like a successful Library move: {per_game:?}",
    );
}

/// Canonicalisation can fail for an ordinary future descendant, for a missing
/// tail reached through a junction/symlink, or because the spelling contains
/// `..`. The fallback must retain case-insensitive overlap evidence for all
/// three shapes.
///
/// Mutation oracle: making the fallback case-sensitive fires the first named
/// refusal assertion; bypassing ancestor resolution or lexical normalisation
/// fires the corresponding later assertion.
#[tokio::test]
async fn overlap_fallback_handles_case_missing_descendants_links_and_parent_segments() {
    let tmp = TempDir::new().expect("tmp");
    let library_default = tmp.path().join("default_library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_default, &db_url)
        .await
        .expect("init core");
    let backups_root = tmp.path().join("backups");

    let differently_cased_missing = tmp.path().join("BACKUPS").join("Future-Library");
    let error = core
        .set_library_root(Some(&differently_cased_missing))
        .await;
    assert!(
        matches!(error, Err(Error::LibraryRootOverlapsBackups { .. })),
        "the fallback must refuse a differently-cased not-yet-created descendant of the backup tree, got: {error:?}",
    );

    fs::create_dir_all(&backups_root).expect("backup tree");
    let alias = tmp.path().join("backup-alias");
    gmm_lib::core::junction::create(&alias, &backups_root).expect("backup tree alias");
    let through_alias = alias.join("future-library");
    let error = core.set_library_root(Some(&through_alias)).await;
    assert!(
        matches!(error, Err(Error::LibraryRootOverlapsBackups { .. })),
        "the fallback must refuse a missing descendant reached through a junction or symlink ancestor, got: {error:?}",
    );

    let with_parent = backups_root
        .join("not-created")
        .join("..")
        .join("future-library");
    let error = core.set_library_root(Some(&with_parent)).await;
    assert!(
        matches!(error, Err(Error::LibraryRootOverlapsBackups { .. })),
        "the fallback must refuse an overlapping path whose spelling contains a parent segment, got: {error:?}",
    );
}

/// Diagnostics is a Settings reporting path, so it must preserve the raw
/// effective root and describe an overlap instead of asking the validating
/// filesystem-use resolver to reject the export.
///
/// Mutation oracle: restoring `resolved_library_root` in `settings_snapshot`
/// fires the named export-availability assertion below.
#[tokio::test]
async fn settings_snapshot_reports_legacy_library_overlap_without_refusing_export() {
    let tmp = TempDir::new().expect("tmp");
    let library_default = tmp.path().join("default_library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_default, &db_url)
        .await
        .expect("init core");
    let unsafe_root = tmp.path().join("backups").join("legacy-library");
    persist_library_setting(&tmp, "library.root", &unsafe_root).await;

    let snapshot = match core.settings_snapshot().await {
        Ok(snapshot) => snapshot,
        Err(error) => panic!(
            "diagnostics export must remain available for an overlapping Library configuration: {error}"
        ),
    };
    assert_eq!(
        snapshot.library_root,
        Some(unsafe_root),
        "diagnostics must report the raw effective Library root",
    );
    assert!(
        snapshot.library_root_overlaps_importer_backups,
        "diagnostics must explicitly record that the Library root overlaps importer backups",
    );
}

/// The case-insensitive missing-tail fallback is additive to the legacy
/// overlap evidence. In particular, a link entry lexically inside `backups`
/// remains refused even if its target resolves outside that tree.
///
/// Mutation oracle: removing the raw `Path::starts_with` disjunct records the
/// symlink-leaf case as loosened and fires the named differential assertion.
#[tokio::test]
async fn overlap_guard_is_never_looser_than_legacy_corpus() {
    let tmp = TempDir::new().expect("tmp");
    let library_default = tmp.path().join("default_library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_default, &db_url)
        .await
        .expect("init core");
    let backups_root = tmp.path().join("backups");
    fs::create_dir_all(backups_root.join("inside-existing")).expect("backup tree");

    let outside_target = tmp.path().join("outside-target");
    fs::create_dir(&outside_target).expect("outside link target");
    let symlink_leaf = backups_root.join("symlink-leaf");
    gmm_lib::core::junction::create(&symlink_leaf, &outside_target)
        .expect("symlink leaf inside backups");

    let backup_alias = tmp.path().join("backup-alias");
    gmm_lib::core::junction::create(&backup_alias, &backups_root).expect("backup tree alias");

    let cases = [
        ("inside, existing", backups_root.join("inside-existing")),
        (
            "inside, UPPER missing",
            tmp.path().join("BACKUPS").join("future-library"),
        ),
        ("symlink leaf inside backups", symlink_leaf),
        (
            "missing tail through alias",
            backup_alias.join("future-library"),
        ),
        (
            "parent segment inside backups",
            backups_root
                .join("not-created")
                .join("..")
                .join("future-library"),
        ),
        ("sibling prefix", tmp.path().join("backups2")),
        ("separate root", tmp.path().join("safe-library")),
        ("ancestor of backups", tmp.path().to_path_buf()),
    ];

    let legacy_path_within = |path: &std::path::Path, ancestor: &std::path::Path| {
        let canonical = |candidate: &std::path::Path| {
            fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf())
        };
        canonical(path).starts_with(canonical(ancestor))
    };
    let legacy_overlap = |path: &std::path::Path, ancestor: &std::path::Path| {
        legacy_path_within(path, ancestor) || path.starts_with(ancestor)
    };

    let mut tightened = Vec::new();
    let mut loosened = Vec::new();
    for (name, candidate) in cases {
        let base =
            legacy_overlap(&candidate, &backups_root) || legacy_overlap(&backups_root, &candidate);
        persist_library_setting(&tmp, "library.root", &candidate).await;
        let current = matches!(
            core.resolved_library_root().await,
            Err(Error::LibraryRootOverlapsBackups { .. })
        );
        match (base, current) {
            (false, true) => tightened.push(name),
            (true, false) => loosened.push(name),
            _ => {}
        }
    }

    assert!(
        loosened.is_empty(),
        "the overlap guard must never be looser than base; loosened cases: {loosened:?}",
    );
    assert!(
        tightened.contains(&"inside, UPPER missing"),
        "the differential must retain the intended case-insensitive tightening: {tightened:?}",
    );
    eprintln!("overlap differential: tightened={tightened:?}; loosened={loosened:?}");
}

#[tokio::test]
async fn per_game_override_relocates_only_that_game() {
    let tmp = TempDir::new().expect("tmp");
    let library_default = tmp.path().join("default_library");
    let gimi_override = tmp.path().join("gimi_drive");
    let gimi_install = tmp.path().join("Genshin");
    let gimi_mods = gimi_install.join("Mods");
    let srmi_install = tmp.path().join("StarRail");
    let srmi_mods = srmi_install.join("Mods");
    fs::create_dir_all(&gimi_mods).expect("gimi mods dir");
    fs::create_dir_all(&srmi_mods).expect("srmi mods dir");

    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(library_default.clone(), &db_url)
        .await
        .expect("init core");
    core.set_game_install_path(
        GameCode::Gimi,
        support::seed_game_install(GameCode::Gimi, &gimi_install),
    )
    .await
    .expect("gimi install");
    core.set_game_install_path(
        GameCode::Srmi,
        support::seed_game_install(GameCode::Srmi, &srmi_install),
    )
    .await
    .expect("srmi install");

    let gimi_mod = make_mod(&core, GameCode::Gimi, "Genshin Mod", &tmp.path().join("g")).await;
    let srmi_mod = make_mod(
        &core,
        GameCode::Srmi,
        "Star Rail Mod",
        &tmp.path().join("s"),
    )
    .await;
    core.set_enabled(&gimi_mod.id, true, &gimi_mods)
        .await
        .expect("enable gimi");
    core.set_enabled(&srmi_mod.id, true, &srmi_mods)
        .await
        .expect("enable srmi");

    let srmi_old_path = library_default.join("srmi");
    assert!(
        srmi_old_path.exists(),
        "precondition: srmi subtree exists at default"
    );

    let report = core
        .set_library_path_for_game(GameCode::Gimi, Some(&gimi_override))
        .await
        .expect("set gimi override");

    assert_eq!(
        report.relocated.len(),
        1,
        "only the gimi mod relocates: {report:?}"
    );

    // Genshin junction now resolves into the override directory.
    let gimi_link = gimi_mods.join("Genshin Mod");
    assert!(gimi_link.exists() && gimi_link.join("merged.ini").exists());

    // Star Rail subtree untouched.
    assert!(
        srmi_old_path.exists(),
        "srmi must not be moved by a gimi-only override"
    );
    let srmi_link = srmi_mods.join("Star Rail Mod");
    assert!(srmi_link.exists() && srmi_link.join("merged.ini").exists());

    // Resolvers see the new gimi path but unchanged global default.
    assert_eq!(
        core.resolved_library_root_for(GameCode::Gimi)
            .await
            .unwrap(),
        gimi_override,
    );
    assert_eq!(
        core.resolved_library_root_for(GameCode::Srmi)
            .await
            .unwrap(),
        library_default.join("srmi"),
    );
}
