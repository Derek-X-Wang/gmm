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
    assert!(reopened.begin_session_launch(GameCode::Gimi).await.is_err());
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
