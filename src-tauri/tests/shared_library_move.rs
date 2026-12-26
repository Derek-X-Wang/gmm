//! Per-game relocation must respect ownership even when configured roots coincide.

mod support;

use gmm_lib::core::{crash_points, junction, Core, Error, GameCode, Mod};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    db_url: String,
    core: Core,
    shared: PathBuf,
    moving: Mod,
    other: Mod,
    moving_link: PathBuf,
    other_link: PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
        let core = Core::new(root.join("library"), &db_url).await.unwrap();
        let shared = root.join("storage/shared");
        for game in [GameCode::Gimi, GameCode::Srmi] {
            core.set_library_path_for_game(game, Some(&shared))
                .await
                .unwrap();
        }
        let (moving, moving_link) = make_mod(&core, &root, GameCode::Gimi, b"moving\x00\xff").await;
        let (other, other_link) = make_mod(&core, &root, GameCode::Srmi, b"other\xff\x00").await;
        fs::write(shared.join("notes.txt"), b"unowned root file").unwrap();
        fs::create_dir(shared.join("orphan")).unwrap();
        fs::write(shared.join("orphan/keep.bin"), [0, 19, 255]).unwrap();
        Self {
            _tmp: tmp,
            root,
            db_url,
            core,
            shared,
            moving,
            other,
            moving_link,
            other_link,
        }
    }

    async fn reopen(&self) -> Core {
        Core::new(self.root.join("library"), &self.db_url)
            .await
            .unwrap()
    }

    fn assert_unowned(&self) {
        assert_eq!(
            fs::read(self.shared.join("notes.txt")).expect("unowned root file stays"),
            b"unowned root file"
        );
        assert_eq!(
            fs::read(self.shared.join("orphan/keep.bin")).expect("unowned directory stays"),
            [0, 19, 255]
        );
    }

    async fn assert_unchanged(&self) {
        assert_mod(
            &self.core,
            &self.other,
            &self.other.library_path,
            &self.other_link,
            b"other\xff\x00",
        )
        .await;
        assert_mod(
            &self.core,
            &self.moving,
            &self.moving.library_path,
            &self.moving_link,
            b"moving\x00\xff",
        )
        .await;
        self.assert_unowned();
        for game in [GameCode::Gimi, GameCode::Srmi] {
            assert_eq!(
                self.core.resolved_library_root_for(game).await.unwrap(),
                self.shared
            );
        }
    }

    async fn assert_moved(&self, destination: &Path, other_root: &Path, other_path: &Path) {
        // Check the other Game first: its DB record and deployment must still
        // refer to its original bytes even though the moving Game has left.
        assert!(self.core.pending_library_move().await.unwrap().is_none());
        assert_eq!(
            fs::canonicalize(&self.other_link).unwrap(),
            fs::canonicalize(other_path).unwrap()
        );
        assert_eq!(
            fs::canonicalize(&self.moving_link).unwrap(),
            fs::canonicalize(destination.join(&self.moving.id)).unwrap()
        );
        let core = self.reopen().await;
        assert_mod(
            &core,
            &self.other,
            other_path,
            &self.other_link,
            b"other\xff\x00",
        )
        .await;
        self.assert_unowned();
        assert_mod(
            &core,
            &self.moving,
            &destination.join(&self.moving.id),
            &self.moving_link,
            b"moving\x00\xff",
        )
        .await;
        assert!(!self.moving.library_path.exists());
        assert!(!destination.join(&self.other.id).exists());
        assert!(!destination.join("notes.txt").exists());
        assert!(!destination.join("orphan").exists());
        assert_eq!(
            core.resolved_library_root_for(GameCode::Gimi)
                .await
                .unwrap(),
            destination
        );
        assert_eq!(
            core.resolved_library_root_for(GameCode::Srmi)
                .await
                .unwrap(),
            other_root
        );
        let audit = core.audit_library(GameCode::Srmi).await.unwrap();
        assert_eq!(audit.unreferenced.len(), 1);
        assert_eq!(
            fs::canonicalize(&audit.unreferenced[0].path).unwrap(),
            self.shared.join("orphan")
        );
        assert!(core
            .audit_library(GameCode::Gimi)
            .await
            .unwrap()
            .unreferenced
            .is_empty());
    }
}

async fn make_mod(core: &Core, root: &Path, game: GameCode, payload: &[u8]) -> (Mod, PathBuf) {
    let game_root = root.join(format!("game-{}", game.as_str()));
    let mods = game_root.join("Mods");
    fs::create_dir_all(&mods).unwrap();
    core.set_game_install_path(game, support::seed_game_install(game, &game_root))
        .await
        .unwrap();
    let source = root.join(format!("source-{}", game.as_str()));
    fs::create_dir_all(source.join("nested/empty")).unwrap();
    fs::write(
        source.join("merged.ini"),
        b"[TextureOverride]\r\nhash=1\r\n",
    )
    .unwrap();
    fs::write(source.join("nested/payload.bin"), payload).unwrap();
    let name = format!("Mod {}", game.as_str());
    let installed = core.adopt_folder(game, &source, &name).await.unwrap();
    core.set_enabled(&installed.id, true, &mods).await.unwrap();
    (installed, mods.join(name))
}

async fn assert_mod(core: &Core, installed: &Mod, expected: &Path, link: &Path, payload: &[u8]) {
    let rows = core.list_mods(installed.game).await.unwrap();
    let row = rows.iter().find(|row| row.id == installed.id).unwrap();
    assert_eq!(row.library_path, expected);
    assert!(row.enabled);
    assert_eq!(
        fs::read(expected.join("nested/payload.bin"))
            .expect("owned bytes remain at the recorded address"),
        payload
    );
    assert_eq!(
        fs::read(expected.join("merged.ini")).unwrap(),
        b"[TextureOverride]\r\nhash=1\r\n"
    );
    assert_eq!(
        fs::canonicalize(link).expect("deployment link remains live"),
        fs::canonicalize(expected).unwrap()
    );
    assert_eq!(fs::read(link.join("nested/payload.bin")).unwrap(), payload);
    assert!(expected.join("nested/empty").is_dir());
}

#[tokio::test]
async fn per_game_move_leaves_other_game_and_unowned_shared_bytes_in_place() {
    let f = Fixture::new().await;
    let destination = f.root.join("separate");
    let report = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await
        .unwrap();
    assert_eq!(report.relocated, vec![f.moving.id.clone()]);
    assert!(report.failed_junction_restores.is_empty());
    f.assert_moved(&destination, &f.shared, &f.other.library_path)
        .await;
    // Repeating an already committed setting must be a harmless no-op.
    let retry = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await
        .unwrap();
    assert!(retry.relocated.is_empty());
    f.assert_moved(&destination, &f.shared, &f.other.library_path)
        .await;
}

#[tokio::test]
async fn per_game_move_preserves_legacy_shared_alias_ownership() {
    let f = Fixture::new().await;
    let alias = f.root.join("legacy-alias");
    junction::create(&alias, &f.shared).unwrap();
    let other_path = alias.join(&f.other.id);
    // Simulate a spelling stored by an older version, including an alias on
    // the other Game's Mod row. The actual operation uses the public API.
    let pool = sqlx::SqlitePool::connect(&f.db_url).await.unwrap();
    sqlx::query("UPDATE settings SET value = ? WHERE key = 'library.srmi'")
        .bind(alias.to_string_lossy().as_ref())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE mods SET library_path = ? WHERE id = ?")
        .bind(other_path.to_string_lossy().as_ref())
        .bind(&f.other.id)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let destination = f.root.join("separate");
    fs::create_dir(&destination).unwrap();
    fs::write(destination.join("destination-note"), b"already present").unwrap();
    let report = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await
        .unwrap();
    assert_eq!(report.relocated, vec![f.moving.id.clone()]);
    assert!(report.failed_junction_restores.is_empty());
    f.assert_unowned();
    f.assert_moved(&destination, &alias, &other_path).await;
    assert_eq!(
        fs::read(destination.join("destination-note")).unwrap(),
        b"already present"
    );
}

#[tokio::test]
async fn per_game_shared_move_retries_after_destination_obstruction() {
    let f = Fixture::new().await;
    let destination = f.root.join("separate");
    fs::create_dir(&destination).unwrap();
    let obstruction = destination.join(&f.moving.id);
    fs::write(&obstruction, b"obstruction").unwrap();
    f.core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await
        .expect_err("cannot replace an existing file with a Mod directory");
    f.assert_unchanged().await;
    assert_eq!(fs::read(&obstruction).unwrap(), b"obstruction");
    fs::remove_file(obstruction).unwrap();
    let retry = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await
        .unwrap();
    assert_eq!(retry.relocated, vec![f.moving.id.clone()]);
    assert!(retry.failed_junction_restores.is_empty());
    f.assert_moved(&destination, &f.shared, &f.other.library_path)
        .await;
}

// The old recursive copier must never run unbounded in a RED test. At an
// existing descendant destination each source directory (including the
// destination itself) has a file obstruction, so fallback terminates early.
async fn assert_nested_root_refusal(inside: bool, via_alias: bool) {
    let f = Fixture::new().await;
    let real_destination = if inside {
        let nested = f.shared.join("nested-destination");
        fs::create_dir(&nested).unwrap();
        for name in [
            f.moving.id.as_str(),
            f.other.id.as_str(),
            "orphan",
            "nested-destination",
        ] {
            fs::write(nested.join(name), b"guard against recursive RED copy").unwrap();
        }
        nested
    } else {
        f.shared.parent().unwrap().to_path_buf()
    };
    fs::write(
        real_destination.join("destination-note"),
        b"leave destination alone",
    )
    .unwrap();
    let destination = if via_alias {
        let alias = f.root.join("destination-alias");
        junction::create(&alias, &real_destination).unwrap();
        alias
    } else {
        real_destination.clone()
    };
    let result = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await;
    eprintln!("Nested move result: {result:?}");
    f.assert_unchanged().await;
    assert_eq!(
        fs::read(real_destination.join("destination-note")).unwrap(),
        b"leave destination alone"
    );
    assert!(!real_destination.join("notes.txt").exists());
    let error = result
        .expect_err("nested roots must refuse before moving anything")
        .to_string()
        .to_lowercase();
    assert!(
        (error.contains("inside") || error.contains("nested") || error.contains("overlap"))
            && (error.contains("choose")
                || error.contains("different")
                || error.contains("resolve the path, then retry")),
        "expected actionable nested-root refusal, got {error}"
    );
}

#[tokio::test]
async fn per_game_move_refuses_existing_descendant() {
    assert_nested_root_refusal(true, false).await;
}

#[tokio::test]
async fn per_game_move_refuses_existing_ancestor() {
    assert_nested_root_refusal(false, false).await;
}

#[tokio::test]
async fn per_game_move_refuses_aliased_descendant() {
    assert_nested_root_refusal(true, true).await;
}

#[tokio::test]
async fn per_game_move_refuses_aliased_ancestor() {
    assert_nested_root_refusal(false, true).await;
}

#[tokio::test]
async fn per_game_shared_move_reconnects_an_already_relocated_mod() {
    let f = Fixture::new().await;
    let destination = f.root.join("separate");
    fs::create_dir(&destination).unwrap();
    fs::rename(&f.moving.library_path, destination.join(&f.moving.id)).unwrap();
    let report = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await
        .unwrap();
    assert_eq!(report.relocated, vec![f.moving.id.clone()]);
    assert!(report.failed_junction_restores.is_empty());
    f.assert_moved(&destination, &f.shared, &f.other.library_path)
        .await;
}

#[tokio::test]
async fn per_game_move_between_exclusive_roots_still_moves_mod_and_rebuilds_link() {
    let tmp = TempDir::new().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let default = root.join("library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    let core = Core::new(default.clone(), &db_url).await.unwrap();
    let (moving, moving_link) = make_mod(&core, &root, GameCode::Gimi, b"moving").await;
    let (other, other_link) = make_mod(&core, &root, GameCode::Srmi, b"other").await;
    let destination = root.join("separate");
    let report = core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await
        .unwrap();
    assert_eq!(report.relocated, vec![moving.id.clone()]);
    assert!(report.failed_junction_restores.is_empty());
    assert_mod(
        &core,
        &moving,
        &destination.join(&moving.id),
        &moving_link,
        b"moving",
    )
    .await;
    assert_mod(&core, &other, &other.library_path, &other_link, b"other").await;
    assert_eq!(
        core.resolved_library_root_for(GameCode::Gimi)
            .await
            .unwrap(),
        destination
    );
    let report = core
        .set_library_path_for_game(GameCode::Gimi, None)
        .await
        .unwrap();
    assert_eq!(report.relocated, vec![moving.id.clone()]);
    assert!(report.failed_junction_restores.is_empty());
    assert_mod(
        &core,
        &moving,
        &moving.library_path,
        &moving_link,
        b"moving",
    )
    .await;
    assert_mod(&core, &other, &other.library_path, &other_link, b"other").await;
    assert_eq!(
        core.resolved_library_root_for(GameCode::Gimi)
            .await
            .unwrap(),
        default.join("gimi")
    );
    assert_eq!(
        core.library_root_override_for_game(GameCode::Gimi)
            .await
            .unwrap(),
        None
    );
}

// A long but valid single-component name bounds the old recursive fallback
// to a few generations on the RED host before its path-length error.
async fn assert_missing_descendant_refusal(via_alias: bool) {
    let f = Fixture::new().await;
    let name = "nested-destination-".repeat(8);
    let real_destination = f.shared.join(&name);
    let destination = if via_alias {
        let alias = f.root.join("parent-alias");
        junction::create(&alias, &f.shared).unwrap();
        alias.join(&name)
    } else {
        real_destination.clone()
    };
    let result = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await;
    eprintln!("Missing descendant move result: {result:?}");
    assert!(
        !real_destination.exists(),
        "refusal must not create a nested destination"
    );
    f.assert_unchanged().await;
    let error = result
        .expect_err("nested roots must refuse")
        .to_string()
        .to_lowercase();
    assert!(
        (error.contains("inside") || error.contains("nested") || error.contains("overlap"))
            && (error.contains("choose")
                || error.contains("different")
                || error.contains("resolve the path, then retry")),
        "expected actionable nested-root refusal, got {error}"
    );
}

#[tokio::test]
async fn per_game_move_refuses_missing_descendant() {
    assert_missing_descendant_refusal(false).await;
}

#[tokio::test]
async fn per_game_move_refuses_missing_descendant_through_parent_alias() {
    assert_missing_descendant_refusal(true).await;
}

#[tokio::test]
async fn per_game_shared_move_refuses_two_games_claiming_the_same_mod_directory() {
    let f = Fixture::new().await;
    let alias = f.root.join("legacy-alias");
    junction::create(&alias, &f.shared).unwrap();
    let duplicate = alias.join(&f.moving.id);
    let pool = sqlx::SqlitePool::connect(&f.db_url).await.unwrap();
    sqlx::query("UPDATE mods SET library_path = ? WHERE id = ?")
        .bind(duplicate.to_string_lossy().as_ref())
        .bind(&f.other.id)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    junction::remove(&f.other_link).unwrap();
    junction::create(&f.other_link, &duplicate).unwrap();
    let destination = f.root.join("separate");
    let result = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await;
    eprintln!("Ambiguous ownership move result: {result:?}");
    assert_mod(
        &f.core,
        &f.moving,
        &f.moving.library_path,
        &f.moving_link,
        b"moving\x00\xff",
    )
    .await;
    assert_mod(
        &f.core,
        &f.other,
        &duplicate,
        &f.other_link,
        b"moving\x00\xff",
    )
    .await;
    assert_eq!(
        fs::read(f.other.library_path.join("nested/payload.bin")).unwrap(),
        b"other\xff\x00"
    );
    f.assert_unowned();
    assert!(!destination.exists());
    assert_eq!(
        f.core
            .resolved_library_root_for(GameCode::Gimi)
            .await
            .unwrap(),
        f.shared
    );
    let error = result
        .expect_err("two Mods claim the same bytes")
        .to_string()
        .to_lowercase();
    assert!(
        error.contains("owner") || error.contains("claim") || error.contains("shared"),
        "expected ownership refusal, got {error}"
    );
}

#[tokio::test]
async fn per_game_move_splits_a_legacy_shared_source_alias() {
    let f = Fixture::new().await;
    let alias = f.root.join("legacy-source-alias");
    junction::create(&alias, &f.shared).unwrap();
    let moving_path = alias.join(&f.moving.id);
    let pool = sqlx::SqlitePool::connect(&f.db_url).await.unwrap();
    sqlx::query("UPDATE settings SET value = ? WHERE key = 'library.gimi'")
        .bind(alias.to_string_lossy().as_ref())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE mods SET library_path = ? WHERE id = ?")
        .bind(moving_path.to_string_lossy().as_ref())
        .bind(&f.moving.id)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let destination = f.root.join("separate");
    let report = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await
        .unwrap();
    assert_eq!(report.relocated, vec![f.moving.id.clone()]);
    assert!(report.failed_junction_restores.is_empty());
    f.assert_moved(&destination, &f.shared, &f.other.library_path)
        .await;
    assert_eq!(
        fs::canonicalize(alias).unwrap(),
        fs::canonicalize(f.shared).unwrap()
    );
}

// An unavailable source must not bypass the overlap validation when its
// namespace can still be determined from existing ordinary ancestors.
async fn assert_missing_source_nested_refusal(suffix: &str, via_alias: bool) {
    let f = Fixture::new().await;
    let detached = f.root.join("detached");
    fs::rename(&f.shared, &detached).unwrap();
    let parent = f.shared.parent().unwrap();
    let anchor = if via_alias {
        let alias = f.root.join("parent-alias");
        junction::create(&alias, parent).unwrap();
        alias
    } else {
        parent.to_path_buf()
    };
    let destination = if suffix.is_empty() {
        anchor
    } else {
        anchor.join(suffix)
    };
    let result = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await;
    eprintln!("Missing source nested move result: {result:?}");
    assert!(!f.shared.exists());
    assert_eq!(
        f.core
            .resolved_library_root_for(GameCode::Gimi)
            .await
            .unwrap(),
        f.shared
    );
    assert_eq!(
        f.core
            .resolved_library_root_for(GameCode::Srmi)
            .await
            .unwrap(),
        f.shared
    );
    for (installed, link, payload) in [
        (&f.moving, &f.moving_link, b"moving\x00\xff".as_slice()),
        (&f.other, &f.other_link, b"other\xff\x00".as_slice()),
    ] {
        let rows = f.core.list_mods(installed.game).await.unwrap();
        assert_eq!(rows[0].library_path, installed.library_path);
        assert!(rows[0].enabled);
        assert!(fs::symlink_metadata(link).is_ok());
        assert_eq!(
            fs::read(detached.join(&installed.id).join("nested/payload.bin")).unwrap(),
            payload
        );
    }
    assert_eq!(
        fs::read(detached.join("notes.txt")).unwrap(),
        b"unowned root file"
    );
    assert_eq!(
        fs::read(detached.join("orphan/keep.bin")).unwrap(),
        [0, 19, 255]
    );
    let error = result
        .expect_err("nested roots must refuse even with the source absent")
        .to_string()
        .to_lowercase();
    assert!(
        error.contains("overlap") && error.contains("retry"),
        "expected actionable nested-root refusal, got {error}"
    );
}

#[tokio::test]
async fn per_game_move_refuses_nested_destination_when_source_is_absent() {
    assert_missing_source_nested_refusal("shared/new", false).await;
}

#[tokio::test]
async fn per_game_move_refuses_ancestor_when_source_is_absent_through_alias() {
    assert_missing_source_nested_refusal("", true).await;
}

#[tokio::test]
async fn per_game_move_refuses_same_missing_namespace_through_alias() {
    assert_missing_source_nested_refusal("shared", true).await;
}

#[tokio::test]
async fn shared_move_prepared_cancellation_preserves_originals_and_private_copy() {
    let f = Fixture::new().await;
    let destination = f.root.join("separate");
    let stopping = f.core.clone().with_crash_hook(std::sync::Arc::new(|point| {
        if point == crash_points::RELOCATE_AFTER_PREPARED_JOURNAL {
            panic!("simulated stop after shared move preparation");
        }
    }));
    let target = destination.clone();
    assert!(tokio::spawn(async move {
        stopping
            .set_library_path_for_game(GameCode::Gimi, Some(&target))
            .await
    })
    .await
    .unwrap_err()
    .is_panic());
    f.assert_unchanged().await;
    let pending = f.core.pending_library_move().await.unwrap().unwrap();
    assert_eq!(pending.game, Some(GameCode::Gimi));
    assert!(pending.can_cancel);
    let stages: Vec<_> = fs::read_dir(&f.root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".gmm-relocation-")
        })
        .collect();
    assert_eq!(stages.len(), 1, "stage only the moving Game's Mod");
    let staged_payload = stages[0].join("payload/nested/payload.bin");
    assert_eq!(fs::read(&staged_payload).unwrap(), b"moving\x00\xff");
    f.core.cancel_library_move(&pending.token).await.unwrap();
    assert!(matches!(
        f.core.retry_library_move(&pending.token).await,
        Err(Error::LibraryRelocationCancelled)
    ));
    assert!(f.core.pending_library_move().await.unwrap().is_none());
    f.assert_unchanged().await;
    assert_eq!(fs::read(&staged_payload).unwrap(), b"moving\x00\xff");
    assert!(!destination.join(&f.moving.id).exists());
    let alternate = f.root.join("alternate");
    f.core
        .set_library_path_for_game(GameCode::Gimi, Some(&alternate))
        .await
        .unwrap();
    f.assert_moved(&alternate, &f.shared, &f.other.library_path)
        .await;
    assert_eq!(fs::read(&staged_payload).unwrap(), b"moving\x00\xff");
}

#[tokio::test]
async fn shared_move_committed_recovery_reclaims_only_the_recorded_mod() {
    let f = Fixture::new().await;
    let destination = f.root.join("separate");
    let stopping = f.core.clone().with_crash_hook(std::sync::Arc::new(|point| {
        if point == crash_points::RELOCATE_AFTER_AUTHORITY_COMMIT {
            panic!("simulated stop after shared move authority commit");
        }
    }));
    let target = destination.clone();
    assert!(tokio::spawn(async move {
        stopping
            .set_library_path_for_game(GameCode::Gimi, Some(&target))
            .await
    })
    .await
    .unwrap_err()
    .is_panic());
    let pending = f.core.pending_library_move().await.unwrap().unwrap();
    assert_eq!(pending.game, Some(GameCode::Gimi));
    assert!(!pending.can_cancel);
    assert!(matches!(
        f.core.cancel_library_move(&pending.token).await,
        Err(Error::LibraryRelocationAlreadyCommitted)
    ));
    assert_eq!(
        fs::read(f.moving.library_path.join("nested/payload.bin")).unwrap(),
        b"moving\x00\xff"
    );
    assert_eq!(
        fs::read(destination.join(&f.moving.id).join("nested/payload.bin")).unwrap(),
        b"moving\x00\xff"
    );
    assert_mod(
        &f.core,
        &f.other,
        &f.other.library_path,
        &f.other_link,
        b"other\xff\x00",
    )
    .await;
    f.assert_unowned();
    let report = f.core.retry_library_move(&pending.token).await.unwrap();
    assert_eq!(report.relocated, vec![f.moving.id.clone()]);
    assert!(report.failed_junction_restores.is_empty());
    f.assert_moved(&destination, &f.shared, &f.other.library_path)
        .await;
}

#[tokio::test]
async fn per_game_move_to_alias_of_same_existing_shared_root_does_not_copy() {
    let f = Fixture::new().await;
    let alias = f.root.join("same-root-alias");
    junction::create(&alias, &f.shared).unwrap();
    let report = f
        .core
        .set_library_path_for_game(GameCode::Gimi, Some(&alias))
        .await
        .unwrap();
    assert_eq!(report.relocated, vec![f.moving.id.clone()]);
    assert!(report.moved_directories.is_empty());
    assert!(report.failed_junction_restores.is_empty());
    let reopened = f.reopen().await;
    assert_mod(
        &reopened,
        &f.moving,
        &alias.join(&f.moving.id),
        &f.moving_link,
        b"moving\x00\xff",
    )
    .await;
    assert_mod(
        &reopened,
        &f.other,
        &f.other.library_path,
        &f.other_link,
        b"other\xff\x00",
    )
    .await;
    f.assert_unowned();
    assert_eq!(
        reopened
            .resolved_library_root_for(GameCode::Gimi)
            .await
            .unwrap(),
        alias
    );
    assert_eq!(
        reopened
            .resolved_library_root_for(GameCode::Srmi)
            .await
            .unwrap(),
        f.shared
    );
}

#[tokio::test]
async fn shared_move_rechecks_the_other_configured_root_before_recovery_publishes() {
    let f = Fixture::new().await;
    let alias = f.root.join("other-root-alias");
    junction::create(&alias, &f.shared).unwrap();
    let pool = sqlx::SqlitePool::connect(&f.db_url).await.unwrap();
    sqlx::query("UPDATE settings SET value = ? WHERE key = 'library.srmi'")
        .bind(alias.to_string_lossy().as_ref())
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let changing_alias = alias.clone();
    let changed_target = f.moving.library_path.clone();
    let changing = f
        .core
        .clone()
        .with_crash_hook(std::sync::Arc::new(move |point| {
            if point == crash_points::RELOCATE_AFTER_PREPARED_JOURNAL {
                junction::remove(&changing_alias).unwrap();
                junction::create(&changing_alias, &changed_target).unwrap();
            }
        }));
    let destination = f.root.join("separate");
    let result = changing
        .set_library_path_for_game(GameCode::Gimi, Some(&destination))
        .await;
    assert!(
        result.is_err(),
        "the other Library root changed identity after preparation: {result:?}"
    );
    let pending = f.core.pending_library_move().await.unwrap().unwrap();
    assert!(pending.can_cancel);
    assert_eq!(
        f.core
            .resolved_library_root_for(GameCode::Gimi)
            .await
            .unwrap(),
        f.shared
    );
    assert_mod(
        &f.core,
        &f.moving,
        &f.moving.library_path,
        &f.moving_link,
        b"moving\x00\xff",
    )
    .await;
    assert_mod(
        &f.core,
        &f.other,
        &f.other.library_path,
        &f.other_link,
        b"other\xff\x00",
    )
    .await;
    f.assert_unowned();
    assert!(!destination.join(&f.moving.id).exists());
    assert_eq!(
        fs::canonicalize(&alias).unwrap(),
        fs::canonicalize(&f.moving.library_path).unwrap()
    );
    junction::remove(&alias).unwrap();
    junction::create(&alias, &f.shared).unwrap();
    f.core.retry_library_move(&pending.token).await.unwrap();
    f.assert_moved(&destination, &alias, &f.other.library_path)
        .await;
}
