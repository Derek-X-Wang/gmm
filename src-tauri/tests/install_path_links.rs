//! Synthetic install-path changes through the same Core API as Settings and detection.
use std::{
    fs,
    path::{Path, PathBuf},
};

use gmm_lib::core::{junction, Core, GameCode};
use tempfile::TempDir;

mod support;

const MOD_BYTES: &[u8] = b"[TextureOverrideFixture]\nhash=1234\n";

struct Fixture {
    _tmp: TempDir,
    core: Core,
    db: String,
    library: PathBuf,
    old: PathBuf,
    new: PathBuf,
    target: PathBuf,
    external: PathBuf,
    mod_id: String,
}

impl Fixture {
    async fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let old = tmp.path().join("old");
        let new = tmp.path().join("new");
        let library = tmp.path().join("library");
        let db = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
        let core = Core::new(library.clone(), &db).await.unwrap();
        for game in [&old, &new] {
            support::seed_game_install(GameCode::Gimi, game);
            fs::create_dir_all(game.join("Mods/user-folder")).unwrap();
            fs::write(game.join("Mods/user-folder/user.ini"), b"user bytes").unwrap();
        }
        core.set_game_install_path(GameCode::Gimi, &old)
            .await
            .unwrap();
        let source = tmp.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("fixture.ini"), MOD_BYTES).unwrap();
        let m = core
            .adopt_folder(GameCode::Gimi, &source, "Managed")
            .await
            .unwrap();
        core.set_enabled(&m.id, true, &old.join("Mods"))
            .await
            .unwrap();
        let external = tmp.path().join("external");
        fs::create_dir(&external).unwrap();
        fs::write(external.join("outside.ini"), b"external bytes").unwrap();
        for game in [&old, &new] {
            junction::create(&game.join("Mods/external"), &external).unwrap();
            junction::create(&game.join("Mods/preexisting"), &m.library_path).unwrap();
        }
        Self {
            _tmp: tmp,
            core,
            db,
            library,
            old,
            new,
            target: m.library_path,
            external,
            mod_id: m.id,
        }
    }

    fn assert_unrelated(&self) {
        assert_eq!(
            fs::read(self.target.join("fixture.ini")).unwrap(),
            MOD_BYTES
        );
        for game in [&self.old, &self.new] {
            assert_eq!(
                fs::read(game.join("Mods/user-folder/user.ini")).unwrap(),
                b"user bytes"
            );
            assert_link(&game.join("Mods/external"), &self.external);
            assert_link(&game.join("Mods/preexisting"), &self.target);
        }
        assert_eq!(
            fs::read(self.external.join("outside.ini")).unwrap(),
            b"external bytes"
        );
    }
}

fn assert_link(link: &Path, target: &Path) {
    assert!(fs::read_link(link).is_ok(), "expected a link at {link:?}");
    assert_eq!(
        fs::canonicalize(link).unwrap(),
        fs::canonicalize(target).unwrap()
    );
}

#[tokio::test]
async fn changing_install_deploys_enabled_mod_and_withdraws_only_owned_old_links() {
    let fixture = Fixture::new().await;
    let core = &fixture.core;
    let old_link = fixture.old.join("Mods/Managed");
    let new_link = fixture.new.join("Mods/Managed");
    assert_link(&old_link, &fixture.target);
    core.set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    assert!(
        fs::symlink_metadata(&old_link).is_err(),
        "old owned deployment survived the path change"
    );
    assert_link(&new_link, &fixture.target);
    assert_eq!(
        core.game_install_path(GameCode::Gimi).await.unwrap(),
        Some(fixture.new.clone())
    );
    // A reconcile that obtained the previous endpoint before the change
    // cannot publish an obsolete link after the writer fence is released.
    core.reconcile_junctions(GameCode::Gimi, &fixture.old.join("Mods"))
        .await
        .unwrap();
    assert!(fs::symlink_metadata(&old_link).is_err());
    fixture.assert_unrelated();
}

#[tokio::test]
async fn obstruction_preserves_old_deployment_and_retry_succeeds() {
    let fixture = Fixture::new().await;
    let blocked = fixture.new.join("Mods/Managed");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("user.ini"), b"obstruction").unwrap();
    let error = fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("obstructed"), "{error}");
    assert_eq!(
        fixture
            .core
            .game_install_path(GameCode::Gimi)
            .await
            .unwrap(),
        Some(fixture.old.clone())
    );
    assert_link(&fixture.old.join("Mods/Managed"), &fixture.target);
    assert_eq!(fs::read(blocked.join("user.ini")).unwrap(), b"obstruction");
    fixture.assert_unrelated();
    let moved = fixture.new.join("Mods/moved-user-folder");
    fs::rename(blocked, &moved).unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
    assert!(fs::symlink_metadata(fixture.old.join("Mods/Managed")).is_err());
    assert_eq!(fs::read(moved.join("user.ini")).unwrap(), b"obstruction");
    fixture.assert_unrelated();
}

#[tokio::test]
async fn same_effective_path_keeps_existing_link_and_bytes() {
    let fixture = Fixture::new().await;
    let link = fixture.old.join("Mods/Managed");
    let original = fs::read_link(&link).unwrap();
    let alias = fixture._tmp.path().join("old-alias");
    junction::create(&alias, &fixture.old).unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &alias)
        .await
        .unwrap();
    assert_eq!(fs::read_link(&link).unwrap(), original);
    assert_link(&link, &fixture.target);
    fixture.assert_unrelated();
}

#[tokio::test]
async fn changed_old_target_is_preserved_and_new_deployment_is_correct() {
    let fixture = Fixture::new().await;
    let old_link = fixture.old.join("Mods/Managed");
    junction::remove(&old_link).unwrap();
    junction::create(&old_link, &fixture.external).unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    assert_link(&old_link, &fixture.external);
    assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
    fixture.assert_unrelated();
}

#[tokio::test]
async fn interrupted_authority_commit_recovers_on_restart_and_blocks_stale_writes() {
    let fixture = Fixture::new().await;
    let pool = sqlx::SqlitePool::connect(&fixture.db).await.unwrap();
    sqlx::query("CREATE TRIGGER refuse_install_path BEFORE UPDATE OF install_path ON games BEGIN SELECT RAISE(ABORT, 'synthetic interrupted commit'); END")
        .execute(&pool).await.unwrap();
    let error = fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("synthetic interrupted commit"));
    assert_eq!(
        fixture
            .core
            .game_install_path(GameCode::Gimi)
            .await
            .unwrap(),
        Some(fixture.old.clone())
    );
    assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
    assert!(fixture
        .core
        .begin_session_launch(GameCode::Gimi)
        .await
        .unwrap_err()
        .to_string()
        .contains("unfinished installation change"));
    assert!(fixture
        .core
        .set_enabled(&fixture.mod_id, false, &fixture.old.join("Mods"))
        .await
        .unwrap_err()
        .to_string()
        .contains("unfinished installation change"));
    let blocked_move = fixture._tmp.path().join("blocked-library-move");
    assert!(matches!(
        fixture.core.set_library_root(Some(&blocked_move)).await,
        Err(gmm_lib::core::Error::GameInstallPathChange { .. })
    ));
    assert_eq!(
        fixture.core.resolved_library_root().await.unwrap(),
        fixture.library
    );
    fixture.assert_unrelated();
    sqlx::query("DROP TRIGGER refuse_install_path")
        .execute(&pool)
        .await
        .unwrap();
    let reopened = Core::new(fixture.library.clone(), &fixture.db)
        .await
        .unwrap();
    assert_eq!(
        reopened.game_install_path(GameCode::Gimi).await.unwrap(),
        Some(fixture.new.clone())
    );
    assert!(fs::symlink_metadata(fixture.old.join("Mods/Managed")).is_err());
    assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
    reopened
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    fixture.assert_unrelated();
}

#[tokio::test]
async fn legacy_unset_install_path_deploys_without_claiming_other_locations() {
    let fixture = Fixture::new().await;
    let pool = sqlx::SqlitePool::connect(&fixture.db).await.unwrap();
    sqlx::query("UPDATE games SET install_path = NULL WHERE code = 'gimi'")
        .execute(&pool)
        .await
        .unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    assert_link(&fixture.old.join("Mods/Managed"), &fixture.target);
    assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
    fixture.assert_unrelated();
}

#[tokio::test]
async fn disabled_old_owned_link_is_withdrawn_without_deploying_it_again() {
    let fixture = Fixture::new().await;
    let source = fixture._tmp.path().join("disabled-source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("fixture.ini"), b"disabled bytes").unwrap();
    let disabled = fixture
        .core
        .adopt_folder(GameCode::Gimi, &source, "Disabled")
        .await
        .unwrap();
    let old_link = fixture.old.join("Mods/Disabled");
    junction::create(&old_link, &disabled.library_path).unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    assert!(fs::symlink_metadata(old_link).is_err());
    assert!(fs::symlink_metadata(fixture.new.join("Mods/Disabled")).is_err());
    assert_eq!(
        fs::read(disabled.library_path.join("fixture.ini")).unwrap(),
        b"disabled bytes"
    );
    fixture.assert_unrelated();
}

#[tokio::test]
async fn retry_after_interruption_preserves_replacement_external_link() {
    let fixture = Fixture::new().await;
    let pool = sqlx::SqlitePool::connect(&fixture.db).await.unwrap();
    sqlx::query("CREATE TRIGGER refuse_install_path BEFORE UPDATE OF install_path ON games BEGIN SELECT RAISE(ABORT, 'synthetic interruption'); END")
        .execute(&pool).await.unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap_err();
    sqlx::query("DROP TRIGGER refuse_install_path")
        .execute(&pool)
        .await
        .unwrap();
    let old = fixture.old.join("Mods/Managed");
    junction::remove(&old).unwrap();
    junction::create(&old, &fixture.external).unwrap();
    let new = fixture.new.join("Mods/Managed");
    junction::remove(&new).unwrap();
    fs::write(&new, b"user obstruction").unwrap();
    let reopened = Core::new(fixture.library.clone(), &fixture.db)
        .await
        .unwrap();
    assert_eq!(
        reopened.game_install_path(GameCode::Gimi).await.unwrap(),
        Some(fixture.old.clone())
    );
    assert_eq!(fs::read(&new).unwrap(), b"user obstruction");
    assert_link(&old, &fixture.external);
    let launch = reopened.begin_session_launch(GameCode::Gimi).await.unwrap();
    reopened.abandon_session_launch(&launch).await.unwrap();
    fs::rename(&new, fixture.new.join("Mods/obstruction-saved")).unwrap();
    reopened
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    assert_link(&old, &fixture.external);
    assert_link(&new, &fixture.target);
    fixture.assert_unrelated();
}

#[tokio::test]
async fn older_missing_configuration_and_command_wrapper_use_the_same_deployment_path() {
    use tauri::Manager;
    let fixture = Fixture::new().await;
    let pool = sqlx::SqlitePool::connect(&fixture.db).await.unwrap();
    let missing = fixture._tmp.path().join("no-longer-installed");
    sqlx::query("UPDATE games SET install_path = ? WHERE code = 'gimi'")
        .bind(missing.to_string_lossy().as_ref())
        .execute(&pool)
        .await
        .unwrap();
    let app = tauri::test::mock_app();
    app.manage(fixture.core.clone());
    gmm_lib::commands::set_game_install_path(app.state(), GameCode::Gimi, fixture.new.clone())
        .await
        .unwrap();
    assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
    // The older saved path provides no authority over an unrelated location.
    assert_link(&fixture.old.join("Mods/Managed"), &fixture.target);
    fixture.assert_unrelated();
}

#[cfg(unix)]
#[tokio::test]
async fn unwritable_destination_does_not_lock_restart_or_other_games() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new().await;
    let mods = fixture.new.join("Mods");
    fs::set_permissions(&mods, fs::Permissions::from_mode(0o555)).unwrap();
    assert!(fs::write(mods.join("write-probe"), b"probe").is_err());
    let failed = fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await;
    let pool = sqlx::SqlitePool::connect(&fixture.db).await.unwrap();
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM settings WHERE key LIKE 'game.install_path_change%' AND value IS NOT NULL")
        .fetch_one(&pool).await.unwrap();
    let reopened = Core::new(fixture.library.clone(), &fixture.db)
        .await
        .unwrap();
    let other = fixture._tmp.path().join("srmi");
    support::seed_game_install(GameCode::Srmi, &other);
    let other_result = reopened.set_game_install_path(GameCode::Srmi, &other).await;
    let back = reopened
        .set_game_install_path(GameCode::Gimi, &fixture.old)
        .await;
    let third = fixture._tmp.path().join("third");
    support::seed_game_install(GameCode::Gimi, &third);
    let switched = reopened.set_game_install_path(GameCode::Gimi, &third).await;
    fs::set_permissions(&mods, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        pending, 0,
        "a plain write failure must leave no blocking plan"
    );
    assert!(failed.is_err());
    assert!(
        other_result.is_ok(),
        "unrelated game must remain available: {other_result:?}"
    );
    assert!(
        back.is_ok(),
        "the original path must remain selectable: {back:?}"
    );
    assert!(
        switched.is_ok(),
        "a third valid path must remain selectable: {switched:?}"
    );
    assert_link(&third.join("Mods/Managed"), &fixture.target);
    assert!(fs::symlink_metadata(fixture.old.join("Mods/Managed")).is_err());
    assert!(fs::symlink_metadata(fixture.new.join("Mods/Managed")).is_err());
    fixture.assert_unrelated();
}

#[tokio::test]
async fn linked_mods_at_both_installations_can_share_the_same_effective_directory() {
    let fixture = Fixture::new().await;
    let shared = fixture._tmp.path().join("shared-mods");
    fs::rename(fixture.old.join("Mods"), &shared).unwrap();
    fs::rename(
        fixture.new.join("Mods"),
        fixture._tmp.path().join("original-new-mods"),
    )
    .unwrap();
    junction::create(&fixture.old.join("Mods"), &shared).unwrap();
    junction::create(&fixture.new.join("Mods"), &shared).unwrap();
    let original = fs::read_link(shared.join("Managed")).unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    assert_eq!(fs::read_link(shared.join("Managed")).unwrap(), original);
    assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
    fixture.assert_unrelated();
}

#[tokio::test]
async fn missing_mod_target_does_not_prevent_other_mods_from_switching() {
    let fixture = Fixture::new().await;
    let source = fixture._tmp.path().join("second-source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("second.ini"), b"healthy bytes").unwrap();
    let healthy = fixture
        .core
        .adopt_folder(GameCode::Gimi, &source, "Healthy")
        .await
        .unwrap();
    fixture
        .core
        .set_enabled(&healthy.id, true, &fixture.old.join("Mods"))
        .await
        .unwrap();
    fs::remove_dir_all(&fixture.target).unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    assert_link(&fixture.new.join("Mods/Healthy"), &healthy.library_path);
    assert!(fs::symlink_metadata(fixture.old.join("Mods/Healthy")).is_err());
    assert!(fs::symlink_metadata(fixture.old.join("Mods/Managed")).is_ok());
    let records = fixture.core.list_mods(GameCode::Gimi).await.unwrap();
    assert!(records
        .iter()
        .any(|m| m.id == fixture.mod_id && m.enabled && m.library_path == fixture.target));
    assert_eq!(
        fs::read(healthy.library_path.join("second.ini")).unwrap(),
        b"healthy bytes"
    );
}

#[tokio::test]
async fn pending_before_authority_can_cancel_to_a_or_choose_c_preserving_preexisting_link() {
    for choose_original in [true, false] {
        let fixture = Fixture::new().await;
        let pool = sqlx::SqlitePool::connect(&fixture.db).await.unwrap();
        // A committed creation witness for Managed will exist; the second
        // Mod already has a matching user-created link at the destination.
        let source = fixture._tmp.path().join("second-source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("second.ini"), b"second bytes").unwrap();
        let second = fixture
            .core
            .adopt_folder(GameCode::Gimi, &source, "Second")
            .await
            .unwrap();
        fixture
            .core
            .set_enabled(&second.id, true, &fixture.old.join("Mods"))
            .await
            .unwrap();
        let preexisting = fixture.new.join("Mods/Second");
        junction::create(&preexisting, &second.library_path).unwrap();
        sqlx::query("CREATE TRIGGER refuse_b BEFORE UPDATE OF install_path ON games WHEN NEW.code = 'gimi' AND NEW.install_path LIKE '%new' BEGIN SELECT RAISE(ABORT, 'synthetic interruption before authority'); END").execute(&pool).await.unwrap();
        assert!(fixture
            .core
            .set_game_install_path(GameCode::Gimi, &fixture.new)
            .await
            .is_err());
        assert_link(&fixture.old.join("Mods/Managed"), &fixture.target);
        assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
        if choose_original {
            let other = fixture._tmp.path().join("srmi");
            support::seed_game_install(GameCode::Srmi, &other);
            fs::create_dir(other.join("Mods")).unwrap();
            fixture
                .core
                .set_game_install_path(GameCode::Srmi, &other)
                .await
                .unwrap();
            let other_mod = fixture
                .core
                .adopt_folder(GameCode::Srmi, &source, "Other")
                .await
                .unwrap();
            fixture
                .core
                .set_enabled(&other_mod.id, true, &other.join("Mods"))
                .await
                .unwrap();
            assert_link(&other.join("Mods/Other"), &other_mod.library_path);
            let launch = fixture
                .core
                .begin_session_launch(GameCode::Srmi)
                .await
                .unwrap();
            fixture.core.abandon_session_launch(&launch).await.unwrap();
            fixture
                .core
                .set_enabled(&other_mod.id, false, &other.join("Mods"))
                .await
                .unwrap();
            assert!(fs::symlink_metadata(other.join("Mods/Other")).is_err());
        }
        let reopened = Core::new(fixture.library.clone(), &fixture.db)
            .await
            .unwrap();
        let third = fixture._tmp.path().join("third");
        support::seed_game_install(GameCode::Gimi, &third);
        let selected = if choose_original {
            &fixture.old
        } else {
            &third
        };
        reopened
            .set_game_install_path(GameCode::Gimi, selected)
            .await
            .unwrap();
        assert_eq!(
            reopened.game_install_path(GameCode::Gimi).await.unwrap(),
            Some(selected.clone())
        );
        assert!(fs::symlink_metadata(fixture.new.join("Mods/Managed")).is_err());
        assert_link(&preexisting, &second.library_path);
        assert_link(&selected.join("Mods/Managed"), &fixture.target);
        assert_link(&selected.join("Mods/Second"), &second.library_path);
        assert_eq!(
            fs::read(second.library_path.join("second.ini")).unwrap(),
            b"second bytes"
        );
        fixture.assert_unrelated();
    }
}

#[tokio::test]
async fn old_installation_and_missing_mod_can_disappear_during_preparation() {
    let fixture = Fixture::new().await;
    let source = fixture._tmp.path().join("healthy-source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("healthy.ini"), b"healthy bytes").unwrap();
    let healthy = fixture
        .core
        .adopt_folder(GameCode::Gimi, &source, "Healthy")
        .await
        .unwrap();
    fixture
        .core
        .set_enabled(&healthy.id, true, &fixture.old.join("Mods"))
        .await
        .unwrap();
    let pool = sqlx::SqlitePool::connect(&fixture.db).await.unwrap();
    sqlx::query("CREATE TRIGGER refuse_b BEFORE UPDATE OF install_path ON games BEGIN SELECT RAISE(ABORT, 'synthetic interruption'); END").execute(&pool).await.unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap_err();
    // Simulate the user deleting the old *generated* installation. Remove
    // link entries explicitly so this fixture never traverses their targets.
    for name in ["Managed", "Healthy", "preexisting", "external"] {
        junction::remove(&fixture.old.join("Mods").join(name)).unwrap();
    }
    fs::remove_dir_all(&fixture.old).unwrap();
    fs::remove_dir_all(&fixture.target).unwrap();
    sqlx::query("DROP TRIGGER refuse_b")
        .execute(&pool)
        .await
        .unwrap();
    let reopened = Core::new(fixture.library.clone(), &fixture.db)
        .await
        .unwrap();
    assert_eq!(
        reopened.game_install_path(GameCode::Gimi).await.unwrap(),
        Some(fixture.new.clone())
    );
    assert_link(&fixture.new.join("Mods/Healthy"), &healthy.library_path);
    assert_eq!(
        fs::read(healthy.library_path.join("healthy.ini")).unwrap(),
        b"healthy bytes"
    );
    assert!(reopened
        .list_mods(GameCode::Gimi)
        .await
        .unwrap()
        .iter()
        .any(|m| m.id == fixture.mod_id && m.enabled));
    assert_eq!(
        fs::read(fixture.new.join("Mods/user-folder/user.ini")).unwrap(),
        b"user bytes"
    );
    assert_link(&fixture.new.join("Mods/external"), &fixture.external);
}

#[tokio::test]
async fn distinct_mods_aliases_transfer_only_owned_links_and_retargeted_alias_is_not_written() {
    let fixture = Fixture::new().await;
    let old_physical = fixture._tmp.path().join("old-physical");
    let new_physical = fixture._tmp.path().join("new-physical");
    for (game, physical) in [(&fixture.old, &old_physical), (&fixture.new, &new_physical)] {
        fs::rename(game.join("Mods"), physical).unwrap();
        junction::create(&game.join("Mods"), physical).unwrap();
    }
    let pool = sqlx::SqlitePool::connect(&fixture.db).await.unwrap();
    sqlx::query("CREATE TRIGGER refuse_b BEFORE UPDATE OF install_path ON games BEGIN SELECT RAISE(ABORT, 'before authority'); END").execute(&pool).await.unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap_err();
    assert_link(&old_physical.join("Managed"), &fixture.target);
    assert_link(&new_physical.join("Managed"), &fixture.target);
    sqlx::query("DROP TRIGGER refuse_b")
        .execute(&pool)
        .await
        .unwrap();
    let changed = fixture._tmp.path().join("changed-physical");
    fs::create_dir(&changed).unwrap();
    fs::write(changed.join("user.ini"), b"changed bytes").unwrap();
    junction::remove(&fixture.new.join("Mods")).unwrap();
    junction::create(&fixture.new.join("Mods"), &changed).unwrap();
    assert!(fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .is_err());
    assert_link(&old_physical.join("Managed"), &fixture.target);
    assert!(fs::symlink_metadata(changed.join("Managed")).is_err());
    assert_eq!(
        fs::read(changed.join("user.ini")).unwrap(),
        b"changed bytes"
    );
    assert!(fs::symlink_metadata(new_physical.join("Managed")).is_err());
    // Restore the intended alias and explicitly retry the valid switch.
    junction::remove(&fixture.new.join("Mods")).unwrap();
    junction::create(&fixture.new.join("Mods"), &new_physical).unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    assert!(fs::symlink_metadata(old_physical.join("Managed")).is_err());
    assert_link(&new_physical.join("Managed"), &fixture.target);
    fixture.assert_unrelated();
}

#[tokio::test]
async fn auto_detect_batch_preserves_failed_game_and_saves_later_valid_games() {
    let fixture = Fixture::new().await;
    fs::write(fixture.new.join("Mods/Managed"), b"user obstruction").unwrap();
    let other = fixture._tmp.path().join("srmi");
    support::seed_game_install(GameCode::Srmi, &other);
    let rows = gmm_lib::commands::persist_detected_games(
        &fixture.core,
        vec![
            (GameCode::Gimi, Ok(Some(fixture.new.clone()))),
            (GameCode::Srmi, Ok(Some(other.clone()))),
        ],
    )
    .await;
    assert_eq!(rows.len(), 2);
    assert!(rows[0]
        .error
        .as_ref()
        .unwrap()
        .message
        .contains("obstructed"));
    assert!(rows[0].detected_path.is_none());
    assert_eq!(rows[1].detected_path, Some(other.clone()));
    assert!(rows[1].error.is_none());
    assert_eq!(
        fixture
            .core
            .game_install_path(GameCode::Srmi)
            .await
            .unwrap(),
        Some(other)
    );
    assert_eq!(
        fixture
            .core
            .game_install_path(GameCode::Gimi)
            .await
            .unwrap(),
        Some(fixture.old.clone())
    );
    assert_link(&fixture.old.join("Mods/Managed"), &fixture.target);
    assert_eq!(
        fs::read(fixture.new.join("Mods/Managed")).unwrap(),
        b"user obstruction"
    );
    fixture.assert_unrelated();
}

#[cfg(unix)]
#[tokio::test]
async fn post_authority_cleanup_is_recoverable_and_other_games_stay_available() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new().await;
    let old_mods = fixture.old.join("Mods");
    fs::set_permissions(&old_mods, fs::Permissions::from_mode(0o555)).unwrap();
    let result = fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await;
    let reopened = Core::new(fixture.library.clone(), &fixture.db)
        .await
        .unwrap();
    let other = fixture._tmp.path().join("srmi");
    support::seed_game_install(GameCode::Srmi, &other);
    let other_result = reopened.set_game_install_path(GameCode::Srmi, &other).await;
    let other_launch = reopened.begin_session_launch(GameCode::Srmi).await;
    fs::set_permissions(&old_mods, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_ok());
    assert!(!reopened
        .game_path_status(GameCode::Gimi)
        .await
        .unwrap()
        .deployment_cleanup_warnings
        .is_empty());
    assert!(other_result.is_ok());
    reopened
        .abandon_session_launch(&other_launch.unwrap())
        .await
        .unwrap();
    assert_eq!(
        reopened.game_install_path(GameCode::Gimi).await.unwrap(),
        Some(fixture.new.clone())
    );
    assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
    assert_link(&fixture.old.join("Mods/Managed"), &fixture.target);
    reopened
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap();
    assert!(fs::symlink_metadata(fixture.old.join("Mods/Managed")).is_err());
    fixture.assert_unrelated();
}

#[cfg(unix)]
#[tokio::test]
async fn obstructed_cancellation_stays_cancellation_across_restart_and_a_can_launch() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new().await;
    let pool = sqlx::SqlitePool::connect(&fixture.db).await.unwrap();
    sqlx::query("CREATE TRIGGER refuse_b BEFORE UPDATE OF install_path ON games BEGIN SELECT RAISE(ABORT, 'before authority'); END").execute(&pool).await.unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await
        .unwrap_err();
    sqlx::query("DROP TRIGGER refuse_b")
        .execute(&pool)
        .await
        .unwrap();
    let mods = fixture.new.join("Mods");
    fs::set_permissions(&mods, fs::Permissions::from_mode(0o555)).unwrap();
    let failed_cancel = fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.old)
        .await;
    let reopened = Core::new(fixture.library.clone(), &fixture.db)
        .await
        .unwrap();
    let saved = reopened.game_install_path(GameCode::Gimi).await.unwrap();
    let launch = reopened.begin_session_launch(GameCode::Gimi).await;
    fs::set_permissions(&mods, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        failed_cancel.is_err(),
        "the fixture must obstruct actual removal"
    );
    assert_eq!(saved, Some(fixture.old.clone()));
    reopened
        .abandon_session_launch(&launch.unwrap())
        .await
        .unwrap();
    assert_link(&fixture.old.join("Mods/Managed"), &fixture.target);
    assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
    reopened
        .set_game_install_path(GameCode::Gimi, &fixture.old)
        .await
        .unwrap();
    assert!(fs::symlink_metadata(fixture.new.join("Mods/Managed")).is_err());
    fixture.assert_unrelated();
}

#[tokio::test]
async fn resaving_current_path_does_not_rebuild_an_obstructed_name() {
    let fixture = Fixture::new().await;
    let old = fixture.old.join("Mods/Managed");
    junction::remove(&old).unwrap();
    fs::create_dir(&old).unwrap();
    fs::write(old.join("user.ini"), b"preexisting content").unwrap();
    fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.old)
        .await
        .unwrap();
    assert_eq!(
        fs::read(old.join("user.ini")).unwrap(),
        b"preexisting content"
    );
    fixture.assert_unrelated();
}

#[cfg(unix)]
#[tokio::test]
async fn deferred_old_cleanup_allows_active_game_launch_repair_and_new_selection() {
    use std::os::unix::fs::PermissionsExt;
    for choose_original in [true, false] {
        let fixture = Fixture::new().await;
        let old_mods = fixture.old.join("Mods");
        fs::set_permissions(&old_mods, fs::Permissions::from_mode(0o555)).unwrap();
        let result = fixture
            .core
            .set_game_install_path(GameCode::Gimi, &fixture.new)
            .await;
        if choose_original && result.is_ok() {
            // Prior #513 stored a post-commit Cleaning record in the pending
            // slot. Recreate that persisted shape from an actual switch, so
            // startup must convert it without blocking active B.
            let pool = sqlx::SqlitePool::connect(&fixture.db).await.unwrap();
            let (key, value): (String, String) = sqlx::query_as("SELECT key, value FROM settings WHERE key GLOB 'game.install_path_cleanup.gimi.*' AND value IS NOT NULL").fetch_one(&pool).await.unwrap();
            sqlx::query("INSERT INTO settings (key, value) VALUES ('game.install_path_change.gimi', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value").bind(value).execute(&pool).await.unwrap();
            sqlx::query("UPDATE settings SET value = NULL WHERE key = ?")
                .bind(key)
                .execute(&pool)
                .await
                .unwrap();
        }
        let reopened = Core::new(fixture.library.clone(), &fixture.db)
            .await
            .unwrap();
        let saved = reopened.game_install_path(GameCode::Gimi).await.unwrap();
        assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
        let warnings = reopened
            .game_path_status(GameCode::Gimi)
            .await
            .unwrap()
            .deployment_cleanup_warnings;
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("Previous deployment")),
            "cleanup warning missing: {warnings:?}"
        );
        let launch = reopened.begin_session_launch(GameCode::Gimi).await;
        let launch_available = launch.is_ok();
        if let Ok(claim) = launch {
            reopened.abandon_session_launch(&claim).await.unwrap();
        }
        junction::remove(&fixture.new.join("Mods/Managed")).unwrap();
        let repair = reopened
            .reconcile_junctions(GameCode::Gimi, &fixture.new.join("Mods"))
            .await;
        let repaired = fs::read_link(fixture.new.join("Mods/Managed")).is_ok();
        let launch_after_repair = reopened.begin_session_launch(GameCode::Gimi).await;
        let launch_after_repair_available = launch_after_repair.is_ok();
        if let Ok(claim) = launch_after_repair {
            reopened.abandon_session_launch(&claim).await.unwrap();
        }
        let third = fixture._tmp.path().join("third");
        support::seed_game_install(GameCode::Gimi, &third);
        let selected = if choose_original {
            &fixture.old
        } else {
            &third
        };
        let switched = reopened
            .set_game_install_path(GameCode::Gimi, selected)
            .await;
        fs::set_permissions(&old_mods, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(saved, Some(fixture.new.clone()));
        assert!(
            launch_available,
            "valid B must launch despite old cleanup: {result:?}"
        );
        assert!(
            repair.is_ok() && repaired,
            "missing B link must reconcile: {repair:?}"
        );
        assert!(launch_after_repair_available, "repaired B must launch");
        assert!(
            switched.is_ok(),
            "valid A/C must be selectable: {switched:?}"
        );
        assert!(
            result.is_ok(),
            "authority switch is successful even when old cleanup is deferred: {result:?}"
        );
        assert_link(&selected.join("Mods/Managed"), &fixture.target);
        assert_eq!(
            reopened.game_install_path(GameCode::Gimi).await.unwrap(),
            Some(selected.clone())
        );
        assert!(fs::symlink_metadata(fixture.new.join("Mods/Managed")).is_err());
        if !choose_original {
            assert_link(&fixture.old.join("Mods/Managed"), &fixture.target);
            reopened
                .set_game_install_path(GameCode::Gimi, selected)
                .await
                .unwrap();
            assert!(fs::symlink_metadata(fixture.old.join("Mods/Managed")).is_err());
        }
        assert!(reopened
            .game_path_status(GameCode::Gimi)
            .await
            .unwrap()
            .deployment_cleanup_warnings
            .is_empty());
        fixture.assert_unrelated();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn deferred_cleanup_does_not_gate_library_move_and_respects_its_authority_lock() {
    use gmm_lib::core::{crash_points, Error};
    use std::{os::unix::fs::PermissionsExt, sync::Arc};
    let fixture = Fixture::new().await;
    let old_mods = fixture.old.join("Mods");
    let old_link = old_mods.join("Managed");
    let old_preexisting = fs::read_link(old_mods.join("preexisting")).unwrap();
    let new_preexisting = fs::read_link(fixture.new.join("Mods/preexisting")).unwrap();
    fs::set_permissions(&old_mods, fs::Permissions::from_mode(0o555)).unwrap();
    let switched = fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await;
    let library_new = fixture._tmp.path().join("moved-library");
    let crashing = fixture.core.clone().with_crash_hook(Arc::new(|point| {
        if point == crash_points::RELOCATE_AFTER_AUTHORITY_COMMIT {
            panic!("synthetic stop after Library authority commit");
        }
    }));
    let destination = library_new.clone();
    let move_result =
        tokio::spawn(async move { crashing.set_library_root(Some(&destination)).await }).await;
    fs::set_permissions(&old_mods, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        switched.is_ok(),
        "deferred cleanup is independent of the saved path: {switched:?}"
    );
    assert!(
        move_result.unwrap_err().is_panic(),
        "the Library move must reach its actual commit seam"
    );
    assert!(fixture.core.pending_library_move().await.unwrap().is_some());
    assert!(matches!(
        fixture.core.begin_session_launch(GameCode::Gimi).await,
        Err(Error::LibraryRelocationPending)
    ));
    assert!(matches!(
        fixture
            .core
            .set_game_install_path(GameCode::Gimi, &fixture.old)
            .await,
        Err(Error::LibraryRelocationPending)
    ));
    assert!(matches!(
        fixture
            .core
            .reconcile_junctions(GameCode::Gimi, &fixture.new.join("Mods"))
            .await,
        Err(Error::LibraryRelocationPending)
    ));
    assert_link(&old_link, &fixture.target);
    assert_eq!(
        fs::read(fixture.target.join("fixture.ini")).unwrap(),
        MOD_BYTES
    );
    // Startup first finishes the unrelated relocation witness and repairs
    // the active B deployment; only then may deferred old cleanup run.
    let reopened = Core::new(fixture.library.clone(), &fixture.db)
        .await
        .unwrap();
    assert!(reopened.pending_library_move().await.unwrap().is_none());
    let relocated = reopened
        .list_mods(GameCode::Gimi)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.id == fixture.mod_id)
        .unwrap();
    assert!(relocated.library_path.starts_with(&library_new));
    assert_link(&fixture.new.join("Mods/Managed"), &relocated.library_path);
    assert_eq!(
        fs::read(relocated.library_path.join("fixture.ini")).unwrap(),
        MOD_BYTES
    );
    assert!(
        fs::symlink_metadata(&old_link).is_err(),
        "the verified dangling old link should be withdrawn after relocation"
    );
    assert_eq!(
        fs::read_link(old_mods.join("preexisting")).unwrap(),
        old_preexisting
    );
    assert_eq!(
        fs::read_link(fixture.new.join("Mods/preexisting")).unwrap(),
        new_preexisting
    );
    for game in [&fixture.old, &fixture.new] {
        assert_eq!(
            fs::read(game.join("Mods/user-folder/user.ini")).unwrap(),
            b"user bytes"
        );
        assert_link(&game.join("Mods/external"), &fixture.external);
    }
    assert_eq!(
        fs::read(fixture.external.join("outside.ini")).unwrap(),
        b"external bytes"
    );
    assert!(reopened
        .game_path_status(GameCode::Gimi)
        .await
        .unwrap()
        .deployment_cleanup_warnings
        .is_empty());
    let launch = reopened.begin_session_launch(GameCode::Gimi).await.unwrap();
    reopened.abandon_session_launch(&launch).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn deferred_cleanup_preserves_a_replacement_link_even_to_the_same_target() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let fixture = Fixture::new().await;
    let old_mods = fixture.old.join("Mods");
    let old_link = old_mods.join("Managed");
    let original_id = fs::symlink_metadata(&old_link).unwrap().ino();
    fs::set_permissions(&old_mods, fs::Permissions::from_mode(0o555)).unwrap();
    let switched = fixture
        .core
        .set_game_install_path(GameCode::Gimi, &fixture.new)
        .await;
    fs::set_permissions(&old_mods, fs::Permissions::from_mode(0o755)).unwrap();
    switched.unwrap();
    // Allocate the replacement before removing the original to rule out an
    // immediate inode reuse. Its target is deliberately byte-for-byte equal.
    let replacement = old_mods.join("user-replacement");
    junction::create(&replacement, &fixture.target).unwrap();
    let replacement_id = fs::symlink_metadata(&replacement).unwrap().ino();
    assert_ne!(original_id, replacement_id);
    junction::remove(&old_link).unwrap();
    fs::rename(replacement, &old_link).unwrap();
    let restarted = Core::new(fixture.library.clone(), &fixture.db)
        .await
        .unwrap();
    assert_eq!(
        fs::symlink_metadata(&old_link).unwrap().ino(),
        replacement_id
    );
    assert_link(&old_link, &fixture.target);
    assert_link(&fixture.new.join("Mods/Managed"), &fixture.target);
    assert!(!restarted
        .game_path_status(GameCode::Gimi)
        .await
        .unwrap()
        .deployment_cleanup_warnings
        .is_empty());
    let claim = restarted
        .begin_session_launch(GameCode::Gimi)
        .await
        .unwrap();
    restarted.abandon_session_launch(&claim).await.unwrap();
    fixture.assert_unrelated();
}
