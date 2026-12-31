use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gmm_cli::{run, Outcome};
use gmm_lib::core::{Core, GameCode};
use serde_json::Value;
use sqlx::{Connection, Row, SqlitePool};
use tempfile::TempDir;

struct Fixture {
    tmp: TempDir,
    data: PathBuf,
    url: String,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("data");
        let url = format!("sqlite://{}", data.join("gmm.db").display());
        Self { tmp, data, url }
    }
    async fn core(&self) -> Core {
        std::fs::create_dir_all(&self.data).unwrap();
        Core::new(self.data.join("library"), &self.url)
            .await
            .unwrap()
    }
    async fn invoke(&self, args: &[&str]) -> Outcome {
        let mut argv = vec![
            "--data-dir".into(),
            self.data.to_string_lossy().into_owned(),
        ];
        argv.extend(args.iter().map(|arg| (*arg).to_string()));
        run(argv).await
    }
    fn source(&self) -> PathBuf {
        let source = self.tmp.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join("mod.ini"),
            "[TextureOverrideExample]\nhash=12345678\n",
        )
        .unwrap();
        source
    }
    async fn deployed_mod(&self) -> gmm_lib::core::Mod {
        let core = self.core().await;
        let game = self.tmp.path().join("Game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir(game.join("GenshinImpact_Data")).unwrap();
        std::fs::write(game.join("GenshinImpact.exe"), b"fixture game").unwrap();
        core.set_game_install_path(GameCode::Gimi, &game)
            .await
            .unwrap();
        let item = core
            .adopt_folder(GameCode::Gimi, &self.source(), "Example")
            .await
            .unwrap();
        core.close().await;
        item
    }
}

fn result(outcome: Outcome) -> Value {
    assert_eq!(
        outcome.exit_code, 0,
        "operation should succeed: {:?}",
        outcome.error
    );
    assert!(outcome.ok);
    let encoded = serde_json::to_string(&outcome).unwrap();
    assert!(!encoded.contains('\n'));
    outcome.result.unwrap()
}

// Snapshot actual bytes, entry types and link targets, including every database
// file. Exclude only the required, empty instance.lock bookkeeping file.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (String, Vec<u8>)> {
    snapshot_with_lock(root, false)
}

fn snapshot_with_lock(root: &Path, include_lock: bool) -> BTreeMap<PathBuf, (String, Vec<u8>)> {
    fn walk(
        base: &Path,
        dir: &Path,
        include_lock: bool,
        entries: &mut BTreeMap<PathBuf, (String, Vec<u8>)>,
    ) {
        if !std::fs::exists(dir).unwrap() {
            return;
        }
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if !include_lock && path.file_name().unwrap() == "instance.lock" {
                continue;
            }
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            let relative = path.strip_prefix(base).unwrap().to_path_buf();
            if metadata.file_type().is_symlink() {
                entries.insert(
                    relative,
                    (
                        "link".into(),
                        std::fs::read_link(&path)
                            .unwrap()
                            .to_string_lossy()
                            .as_bytes()
                            .to_vec(),
                    ),
                );
            } else if metadata.is_dir() {
                entries.insert(relative, ("directory".into(), Vec::new()));
                walk(base, &path, include_lock, entries);
            } else {
                entries.insert(relative, ("file".into(), std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut entries = BTreeMap::new();
    walk(root, root, include_lock, &mut entries);
    entries
}

#[tokio::test]
async fn usage_errors_are_distinct_from_operation_failures() {
    let env = Fixture::new();
    for args in [
        &[][..],
        &["unknown"],
        &["enable"],
        &["mods", "--game", "wrong"],
        &["status", "--unused", "x"],
        &["adopt", "--game", "gimi"],
        &["status", "--dry-run"],
        &["status", "--data-dir", "x", "--data-dir", "y"],
    ] {
        let outcome = env.invoke(args).await;
        assert_eq!(outcome.exit_code, 1, "usage error for {args:?}");
        assert_eq!(
            serde_json::to_value(outcome.error.unwrap()).unwrap()["kind"],
            "other"
        );
    }
    assert!(
        !std::fs::exists(&env.data).unwrap(),
        "usage errors must not open state"
    );
    let outcome = env.invoke(&["variants", "--mod-id", "missing"]).await;
    assert_eq!(outcome.exit_code, 2);
    assert!(outcome.error.unwrap().message.contains("does not exist"));
}

#[tokio::test]
async fn fresh_discovery_reports_supported_games_and_safe_status() {
    let env = Fixture::new();
    let games = result(env.invoke(&["games"]).await);
    assert_eq!(games["games"].as_array().unwrap().len(), 6);
    assert_eq!(games["games"][0]["code"], "gimi");
    assert!(games["games"][0].get("detectedPath").is_some());
    assert_eq!(
        result(env.invoke(&["mods"]).await)["mods"],
        serde_json::json!([])
    );
    assert_eq!(result(env.invoke(&["status"]).await)["safeToProceed"], true);
    assert_eq!(
        result(env.invoke(&["importer", "--game", "gimi"]).await)["installedVersion"],
        Value::Null
    );
    assert!(!std::fs::exists(env.data.join("gmm.db")).unwrap());
    assert!(!std::fs::exists(env.data.join("library")).unwrap());
}

#[tokio::test]
async fn catalog_lists_stable_game_and_preset_ids_without_probing_paths() {
    let env = Fixture::new();
    let core = env.core().await;
    let lock = gmm_lib::core::instance_lock::acquire(&env.data).unwrap();
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    // Only generated database records. The configured path need not exist,
    // and no deployed Mod or game directory is created.
    sqlx::query("UPDATE games SET install_path = 'fixture-unavailable' WHERE code = 'gimi'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO mods (id, game_code, name, source, library_path, junction_dir_name, enabled, created_at)
         VALUES ('01ARZ3NDEKTSV4RRFFQ69G5FAZ', 'gimi', 'Z', 'manual', 'fixture-z-path', 'Z', 1, '2026-01-01'),
                ('01ARZ3NDEKTSV4RRFFQ69G5FAA', 'gimi', 'A', 'manual', 'fixture-a-path', 'A', 1, '2026-01-01'),
                ('01ARZ3NDEKTSV4RRFFQ69G5FAD', 'gimi', 'Disabled', 'manual', 'fixture-disabled-path', 'Disabled', 0, '2026-01-01')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO mod_variants (id, mod_id, name, subpath)
         VALUES ('01ARZ3NDEKTSV4RRFFQ69G5FAV', '01ARZ3NDEKTSV4RRFFQ69G5FAA', 'Blue', 'Blue')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE mods SET active_variant_id = '01ARZ3NDEKTSV4RRFFQ69G5FAV' WHERE id = '01ARZ3NDEKTSV4RRFFQ69G5FAA'")
        .execute(&pool)
        .await
        .unwrap();
    let z = core.save_preset(GameCode::Gimi, "Zeta").await.unwrap();
    let a = core.save_preset(GameCode::Gimi, "Alpha").await.unwrap();
    let other = core.save_preset(GameCode::Srmi, "Other").await.unwrap();
    pool.close().await;
    core.close().await;
    drop(lock);

    let before = snapshot_with_lock(env.tmp.path(), true);
    let all = result(env.invoke(&["catalog"]).await);
    assert_eq!(all, result(env.invoke(&["catalog"]).await));
    assert_eq!(all["activePresetTracked"], false);
    let games = all["games"].as_array().unwrap();
    let codes: Vec<_> = games
        .iter()
        .map(|game| game["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["gimi", "srmi", "zzmi", "wwmi", "himi", "efmi"]);
    assert_eq!(games[0]["installPathConfigured"], true);
    assert_eq!(games[1]["installPathConfigured"], false);
    assert_eq!(games[0]["presets"], serde_json::json!([a, z]));
    assert_eq!(games[1]["presets"], serde_json::json!([other]));
    assert_eq!(
        games[0]["recordedEnabledMods"],
        serde_json::json!([
            {"modId": "01ARZ3NDEKTSV4RRFFQ69G5FAA", "activeVariantId": "01ARZ3NDEKTSV4RRFFQ69G5FAV"},
            {"modId": "01ARZ3NDEKTSV4RRFFQ69G5FAZ", "activeVariantId": null}
        ])
    );
    assert_eq!(games[2]["presets"], serde_json::json!([]));
    assert_eq!(games[2]["recordedEnabledMods"], serde_json::json!([]));
    let one = result(env.invoke(&["catalog", "--game", "gimi"]).await);
    assert_eq!(one["games"], serde_json::json!([games[0]]));
    let encoded = all.to_string();
    assert!(!encoded.contains("fixture-unavailable"));
    assert!(!encoded.contains("fixture-a-path"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
}

#[tokio::test]
async fn catalog_requires_existing_profile_and_does_not_create_lock_or_database() {
    let env = Fixture::new();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let invalid = env.invoke(&["catalog", "--game", "unknown"]).await;
    assert_eq!(invalid.exit_code, 1);
    let missing = env.invoke(&["catalog"]).await;
    assert_eq!(missing.exit_code, 2);
    assert!(missing
        .error
        .unwrap()
        .message
        .contains("initialized GMM profile"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let lock = gmm_lib::core::instance_lock::acquire(&env.data).unwrap();
    drop(lock);
    let before = snapshot_with_lock(env.tmp.path(), true);
    let missing_database = env.invoke(&["catalog"]).await;
    assert_eq!(missing_database.exit_code, 2);
    assert!(missing_database
        .error
        .unwrap()
        .message
        .contains("existing GMM database"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    std::fs::remove_file(env.data.join("instance.lock")).unwrap();

    let core = env.core().await;
    core.close().await;
    let before = snapshot_with_lock(env.tmp.path(), true);
    let missing_lock = env.invoke(&["catalog"]).await;
    assert_eq!(missing_lock.exit_code, 2);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let lock = gmm_lib::core::instance_lock::acquire(&env.data).unwrap();
    drop(lock);
    let before = snapshot_with_lock(env.tmp.path(), true);
    let empty = result(env.invoke(&["catalog", "--game", "efmi"]).await);
    assert_eq!(empty["games"][0]["code"], "efmi");
    assert_eq!(empty["games"][0]["presets"], serde_json::json!([]));
    assert_eq!(
        empty["games"][0]["recordedEnabledMods"],
        serde_json::json!([])
    );
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let lock = gmm_lib::core::instance_lock::acquire(&env.data).unwrap();
    let busy = env.invoke(&["catalog"]).await;
    assert_eq!(busy.exit_code, 2);
    drop(lock);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
}

#[tokio::test]
async fn catalog_existing_store_is_read_only_and_refuses_stale_schema_and_wal() {
    let env = Fixture::new();
    let core = env.core().await;
    core.close().await;
    let lock = gmm_lib::core::instance_lock::acquire(&env.data).unwrap();
    drop(lock);
    let before = snapshot_with_lock(env.tmp.path(), true);
    let lock = gmm_lib::core::instance_lock::acquire_existing(&env.data).unwrap();
    let inspected =
        Core::for_existing_inspection(env.data.join("library"), &env.data.join("gmm.db"))
            .await
            .unwrap();
    assert!(inspected
        .save_preset(GameCode::Gimi, "Forbidden")
        .await
        .is_err());
    inspected.close().await;
    drop(lock);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    let empty = result(env.invoke(&["catalog"]).await);
    assert_eq!(empty["games"][0]["presets"], serde_json::json!([]));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let pool = SqlitePool::connect(&env.url).await.unwrap();
    sqlx::query(
        "DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    let before = snapshot_with_lock(env.tmp.path(), true);
    let stale = env.invoke(&["catalog"]).await;
    assert_eq!(stale.exit_code, 2);
    assert!(stale.error.unwrap().message.contains("schema"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let mut connection = sqlx::SqliteConnection::connect(&env.url).await.unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(mode, "wal");
    connection.close().await.unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let wal = env.invoke(&["catalog"]).await;
    assert_eq!(wal.exit_code, 2);
    assert!(wal.error.unwrap().message.contains("rollback-journal"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
}

// Stable generated IDs and an unavailable configured path. Only fixture
// database records are created; no Game, Mod payload or deployment exists.
const PREVIEW_A: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAA";
const PREVIEW_B: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAB";
const PREVIEW_C: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAC";
const PREVIEW_BLUE: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const PREVIEW_RED: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
const PREVIEW_OTHER: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAX";

async fn seed_preset_preview(env: &Fixture) -> (String, String) {
    let core = env.core().await;
    let lock = gmm_lib::core::instance_lock::acquire(&env.data).unwrap();
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    sqlx::query("UPDATE games SET install_path = 'fixture-unavailable' WHERE code = 'gimi'")
        .execute(&pool)
        .await
        .unwrap();
    let empty = core.save_preset(GameCode::Gimi, "Empty").await.unwrap();
    for (id, code, name, enabled) in [
        (PREVIEW_A, "gimi", "A", true),
        (PREVIEW_B, "gimi", "B", true),
        (PREVIEW_C, "gimi", "C", false),
        ("01ARZ3NDEKTSV4RRFFQ69G5FAD", "srmi", "Other Game", true),
    ] {
        sqlx::query(
            "INSERT INTO mods
             (id, game_code, name, source, library_path, junction_dir_name, enabled, created_at)
             VALUES (?, ?, ?, 'manual', 'fixture-library-path', ?, ?, '2026-01-01')",
        )
        .bind(id)
        .bind(code)
        .bind(name)
        .bind(name)
        .bind(enabled)
        .execute(&pool)
        .await
        .unwrap();
    }
    for (id, mod_id, name) in [
        (PREVIEW_BLUE, PREVIEW_A, "Blue"),
        (PREVIEW_RED, PREVIEW_A, "Red"),
        (PREVIEW_OTHER, PREVIEW_B, "Other"),
    ] {
        sqlx::query("INSERT INTO mod_variants (id, mod_id, name, subpath) VALUES (?, ?, ?, ?)")
            .bind(id)
            .bind(mod_id)
            .bind(name)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE mods SET active_variant_id = ? WHERE id = ?")
        .bind(PREVIEW_BLUE)
        .bind(PREVIEW_A)
        .execute(&pool)
        .await
        .unwrap();
    let captured = core.save_preset(GameCode::Gimi, "Captured").await.unwrap();
    // Simulate recorded changes since capture, including a later enabled Mod.
    sqlx::query("UPDATE mods SET enabled = 0, active_variant_id = ? WHERE id = ?")
        .bind(PREVIEW_RED)
        .bind(PREVIEW_A)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE mods SET active_variant_id = ? WHERE id = ?")
        .bind(PREVIEW_OTHER)
        .bind(PREVIEW_B)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE mods SET enabled = 1 WHERE id = ?")
        .bind(PREVIEW_C)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    core.close().await;
    drop(lock);
    (captured.id, empty.id)
}

async fn preset_rename_plan(env: &Fixture, id: &str, name: &str) -> Value {
    result(
        env.invoke(&[
            "preset-rename-plan",
            "--game",
            "gimi",
            "--preset-id",
            id,
            "--name",
            name,
        ])
        .await,
    )
}

async fn preset_rename_confirm(env: &Fixture, id: &str, name: &str, digest: &str) -> Outcome {
    env.invoke(&[
        "preset-rename",
        "--game",
        "gimi",
        "--preset-id",
        id,
        "--name",
        name,
        "--confirm-plan",
        digest,
    ])
    .await
}

// Every logical row, including migrations and recovery/session bookkeeping.
// SQLite changes page and journal bookkeeping during a successful update.
async fn preset_rename_rows(env: &Fixture) -> BTreeMap<String, Vec<Vec<String>>> {
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
            .fetch_all(&pool)
            .await
            .unwrap();
    let mut snapshot = BTreeMap::new();
    for table in tables {
        let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
            .bind(&table)
            .fetch_all(&pool)
            .await
            .unwrap();
        let projection = columns
            .iter()
            .map(|column| format!("quote(\"{column}\")"))
            .collect::<Vec<_>>()
            .join(", ");
        let rows = sqlx::query(&format!("SELECT {projection} FROM \"{table}\""))
            .fetch_all(&pool)
            .await
            .unwrap();
        let mut rows: Vec<Vec<String>> = rows
            .iter()
            .map(|row| (0..columns.len()).map(|index| row.get(index)).collect())
            .collect();
        rows.sort();
        snapshot.insert(table, rows);
    }
    pool.close().await;
    snapshot
}

#[tokio::test]
async fn preset_rename_changes_only_name_and_preserves_recorded_payloads() {
    let env = Fixture::new();
    let (id, _) = seed_preset_preview(&env).await;
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    for query in [
        "INSERT INTO active_session (id, game_code, pid, started_at) VALUES (1, 'srmi', 42, '2026-01-01')",
        "INSERT INTO settings (key, value) VALUES ('library.relocationJournal', '{}')",
        "INSERT INTO presets (id, game_code, name, created_at) VALUES ('01ARZ3NDEKTSV4RRFFQ69G5FAY', 'srmi', 'Screen shot', '2026-01-01')",
    ] {
        sqlx::query(query).execute(&pool).await.unwrap();
    }
    pool.close().await;
    std::fs::write(
        env.data.join("library").join("payload"),
        b"generated payload",
    )
    .unwrap();
    let mut expected = preset_rename_rows(&env).await;
    let before = snapshot_with_lock(env.tmp.path(), true);
    let name = "\u{200b}\u{a0}Screen  \u{2003}shot\u{2060} ";
    let plan = preset_rename_plan(&env, &id, name).await;
    assert_eq!(plan["preset"]["id"], id);
    assert_eq!(plan["preset"]["name"], "Captured");
    assert_eq!(plan["newName"], "Screen shot");
    assert_eq!(plan["noOp"], false);
    assert_eq!(plan, preset_rename_plan(&env, &id, "Screen shot").await);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    let digest = plan["confirmationSha256"].as_str().unwrap();
    let renamed = result(preset_rename_confirm(&env, &id, name, digest).await);
    let mut record = plan["preset"].clone();
    record["name"] = Value::String("Screen shot".into());
    assert_eq!(
        renamed,
        serde_json::json!({"preset": record, "changed": true})
    );
    let row = expected
        .get_mut("presets")
        .unwrap()
        .iter_mut()
        .find(|row| row[0] == format!("'{id}'"))
        .unwrap();
    row[2] = "'Screen shot'".into();
    assert_eq!(preset_rename_rows(&env).await, expected);
    let catalog = result(env.invoke(&["catalog", "--game", "gimi"]).await);
    let catalog_record = catalog["games"][0]["presets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|preset| preset["id"] == id)
        .unwrap();
    assert_eq!(catalog_record, &renamed["preset"]);
    println!("generated rename plan: {plan}");
    println!("generated rename readback: {renamed}");
    println!("generated catalog readback: {catalog_record}");
    let mut before = before;
    let mut after = snapshot_with_lock(env.tmp.path(), true);
    before.remove(Path::new("data/gmm.db"));
    after.remove(Path::new("data/gmm.db"));
    assert_eq!(before, after);

    let before = snapshot_with_lock(env.tmp.path(), true);
    assert_eq!(
        preset_rename_confirm(&env, &id, name, digest)
            .await
            .exit_code,
        2
    );
    let no_op = preset_rename_plan(&env, &id, name).await;
    assert_eq!(no_op["noOp"], true);
    assert_eq!(
        result(
            preset_rename_confirm(
                &env,
                &id,
                name,
                no_op["confirmationSha256"].as_str().unwrap(),
            )
            .await
        )["changed"],
        false
    );
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    let case = preset_rename_plan(&env, &id, "screen shot").await;
    assert_eq!(
        case["noOp"], false,
        "desktop names use case-sensitive uniqueness"
    );
    assert_eq!(
        result(
            preset_rename_confirm(
                &env,
                &id,
                "screen shot",
                case["confirmationSha256"].as_str().unwrap(),
            )
            .await
        )["preset"]["name"],
        "screen shot"
    );
    let reverse = preset_rename_plan(&env, &id, "Captured").await;
    assert_eq!(
        result(
            preset_rename_confirm(
                &env,
                &id,
                "Captured",
                reverse["confirmationSha256"].as_str().unwrap(),
            )
            .await
        )["preset"],
        plan["preset"]
    );
    expected
        .get_mut("presets")
        .unwrap()
        .iter_mut()
        .find(|row| row[0] == format!("'{id}'"))
        .unwrap()[2] = "'Captured'".into();
    // Existing desktop callers still have the original Core method and
    // desktop normalization/error semantics on this same generated store.
    let core = Core::new_without_recovery(env.data.join("library"), &env.url)
        .await
        .unwrap();
    assert!(matches!(
        core.rename_preset(GameCode::Gimi, &id, " Empty ").await,
        Err(gmm_lib::core::Error::PresetNameTaken { .. })
    ));
    core.rename_preset(GameCode::Gimi, &id, name).await.unwrap();
    let desktop = core
        .list_presets(GameCode::Gimi)
        .await
        .unwrap()
        .into_iter()
        .find(|preset| preset.id == id)
        .unwrap();
    assert_eq!(serde_json::to_value(desktop).unwrap(), renamed["preset"]);
    core.rename_preset(GameCode::Gimi, &id, "Captured")
        .await
        .unwrap();
    core.close().await;
    assert_eq!(preset_rename_rows(&env).await, expected);
}

#[tokio::test]
async fn preset_rename_refuses_wrong_record_profile_name_and_stale_entries() {
    let env = Fixture::new();
    let (id, other) = seed_preset_preview(&env).await;
    let before = snapshot_with_lock(env.tmp.path(), true);
    let plan = preset_rename_plan(&env, &id, "Renamed").await;
    let digest = plan["confirmationSha256"].as_str().unwrap();
    for (game, target, name) in [
        ("srmi", id.as_str(), "Renamed"),
        ("gimi", other.as_str(), "Renamed"),
        ("gimi", "missing", "Renamed"),
        ("gimi", id.as_str(), " Empty "),
        ("gimi", id.as_str(), "Different"),
        ("gimi", id.as_str(), "\u{200b}"),
        ("gimi", id.as_str(), "control\nname"),
    ] {
        let refused = env
            .invoke(&[
                "preset-rename",
                "--game",
                game,
                "--preset-id",
                target,
                "--name",
                name,
                "--confirm-plan",
                digest,
            ])
            .await;
        assert_eq!(refused.exit_code, 2, "{game} {target} {name:?}");
    }
    for (game, target, name) in [
        ("srmi", id.as_str(), "Renamed"),
        ("gimi", "missing", "Renamed"),
        ("gimi", id.as_str(), " Empty "),
        ("gimi", id.as_str(), "\u{200b}"),
    ] {
        assert_eq!(
            env.invoke(&[
                "preset-rename-plan",
                "--game",
                game,
                "--preset-id",
                target,
                "--name",
                name,
            ])
            .await
            .exit_code,
            2
        );
    }
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let copy = Fixture::new();
    drop(gmm_lib::core::instance_lock::acquire(&copy.data).unwrap());
    std::fs::copy(env.data.join("gmm.db"), copy.data.join("gmm.db")).unwrap();
    let copied_before = snapshot_with_lock(copy.tmp.path(), true);
    assert_eq!(
        preset_rename_confirm(&copy, &id, "Renamed", digest)
            .await
            .exit_code,
        2
    );
    assert_eq!(copied_before, snapshot_with_lock(copy.tmp.path(), true));

    let pool = SqlitePool::connect(&env.url).await.unwrap();
    sqlx::query(
        "UPDATE preset_entries SET active_variant_id = ? WHERE preset_id = ? AND mod_id = ?",
    )
    .bind(PREVIEW_RED)
    .bind(&id)
    .bind(PREVIEW_A)
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    let before = snapshot_with_lock(env.tmp.path(), true);
    let current = preset_rename_plan(&env, &id, "Renamed").await;
    assert_eq!(plan["preset"], current["preset"], "same-count entry change");
    assert_ne!(plan["confirmationSha256"], current["confirmationSha256"]);
    assert_eq!(
        preset_rename_confirm(&env, &id, "Renamed", digest)
            .await
            .exit_code,
        2
    );
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    // Replacing the generated database at the same spelling must also change
    // the confirmation, even when the replacement has identical records.
    let old_db = env.data.join("prior-generated.db");
    std::fs::rename(env.data.join("gmm.db"), &old_db).unwrap();
    std::fs::copy(&old_db, env.data.join("gmm.db")).unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let replacement = preset_rename_plan(&env, &id, "Renamed").await;
    assert_eq!(current["preset"], replacement["preset"]);
    assert_ne!(
        current["confirmationSha256"],
        replacement["confirmationSha256"]
    );
    assert_eq!(
        preset_rename_confirm(
            &env,
            &id,
            "Renamed",
            current["confirmationSha256"].as_str().unwrap(),
        )
        .await
        .exit_code,
        2
    );
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
}

#[tokio::test]
async fn preset_rename_requires_existing_store_and_explicit_confirmation() {
    let env = Fixture::new();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let digest = "0".repeat(64);
    assert_eq!(
        env.invoke(&[
            "preset-rename",
            "--game",
            "gimi",
            "--preset-id",
            "missing",
            "--name",
            "New",
        ])
        .await
        .exit_code,
        1
    );
    assert_eq!(
        env.invoke(&[
            "preset-rename-plan",
            "--game",
            "gimi",
            "--preset-id",
            "missing",
            "--name",
            "New",
            "--confirm-plan",
            &digest,
        ])
        .await
        .exit_code,
        1
    );
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    for initialized in [false, true] {
        if initialized {
            drop(gmm_lib::core::instance_lock::acquire(&env.data).unwrap());
        }
        let before = snapshot_with_lock(env.tmp.path(), true);
        assert_eq!(
            env.invoke(&[
                "preset-rename-plan",
                "--game",
                "gimi",
                "--preset-id",
                "missing",
                "--name",
                "New",
            ])
            .await
            .exit_code,
            2
        );
        assert_eq!(
            preset_rename_confirm(&env, "missing", "New", &digest)
                .await
                .exit_code,
            2
        );
        assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    }
    let (id, _) = seed_preset_preview(&env).await;
    let plan = preset_rename_plan(&env, &id, "New").await;
    let digest = plan["confirmationSha256"].as_str().unwrap();
    let lock = gmm_lib::core::instance_lock::acquire_existing(&env.data).unwrap();
    assert_eq!(
        preset_rename_confirm(&env, &id, "New", digest)
            .await
            .exit_code,
        2
    );
    drop(lock);
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    sqlx::query(
        "DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    let before = snapshot_with_lock(env.tmp.path(), true);
    let stale = preset_rename_confirm(&env, &id, "New", digest).await;
    assert_eq!(stale.exit_code, 2);
    assert!(stale.error.unwrap().message.contains("schema"));
    let stale_plan = env
        .invoke(&[
            "preset-rename-plan",
            "--game",
            "gimi",
            "--preset-id",
            &id,
            "--name",
            "New",
        ])
        .await;
    assert_eq!(stale_plan.exit_code, 2);
    assert!(stale_plan.error.unwrap().message.contains("schema"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    let mut connection = sqlx::SqliteConnection::connect(&env.url).await.unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(mode, "wal");
    connection.close().await.unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let wal = preset_rename_confirm(&env, &id, "New", digest).await;
    assert_eq!(wal.exit_code, 2);
    assert!(wal.error.unwrap().message.contains("rollback-journal"));
    let wal_plan = env
        .invoke(&[
            "preset-rename-plan",
            "--game",
            "gimi",
            "--preset-id",
            &id,
            "--name",
            "New",
        ])
        .await;
    assert_eq!(wal_plan.exit_code, 2);
    assert!(wal_plan.error.unwrap().message.contains("rollback-journal"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
}

#[tokio::test]
async fn preset_rename_does_not_overwrite_a_competing_database_writer() {
    use std::process::{Command, Stdio};
    let env = Fixture::new();
    let (id, _) = seed_preset_preview(&env).await;
    let plan = preset_rename_plan(&env, &id, "Renamed").await;
    let digest = plan["confirmationSha256"].as_str().unwrap();
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    let mut writer = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("UPDATE presets SET name = 'Competing rename' WHERE id = ?")
        .bind(&id)
        .execute(&mut *writer)
        .await
        .unwrap();
    // The separate process opens the same generated profile. The raw writer
    // deliberately does not hold GMM's instance lock.
    let mut child = Command::new(env!("CARGO_BIN_EXE_gmm-cli"))
        .args([
            "--data-dir",
            env.data.to_str().unwrap(),
            "preset-rename",
            "--game",
            "gimi",
            "--preset-id",
            &id,
            "--name",
            "Renamed",
            "--confirm-plan",
            digest,
        ])
        .env("TOKIO_WORKER_THREADS", "2")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert!(child.try_wait().unwrap().is_none());
    writer.commit().await.unwrap();
    pool.close().await;
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let outcome: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(outcome["error"]["message"]
        .as_str()
        .unwrap()
        .contains("no longer current"));
    let current = preset_rename_plan(&env, &id, "Renamed").await;
    assert_eq!(current["preset"]["name"], "Competing rename");
}

async fn capture_plan(env: &Fixture, name: &str) -> Value {
    result(
        env.invoke(&["preset-capture-plan", "--game", "gimi", "--name", name])
            .await,
    )
}

async fn capture_confirm(env: &Fixture, name: &str, digest: &str) -> Outcome {
    env.invoke(&[
        "preset-capture",
        "--game",
        "gimi",
        "--name",
        name,
        "--confirm-plan",
        digest,
    ])
    .await
}

fn capture_binary(env: &Fixture, args: &[&str], exit_code: i32) -> Value {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gmm-cli"))
        .arg("--data-dir")
        .arg(&env.data)
        .args(args)
        .env("TOKIO_WORKER_THREADS", "2")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(exit_code), "{output:?}");
    assert_eq!(output.stdout.split(|byte| *byte == b'\n').count(), 2);
    let outcome: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(outcome["ok"], exit_code == 0);
    outcome
}

// Every executable invocation preserves the entire generated fixture, including
// the existing lock, database, directory inventory and inert Library bytes.
fn preset_review_binary(env: &Fixture, args: &[&str], exit_code: i32) -> Value {
    let before = snapshot_with_lock(env.tmp.path(), true);
    let outcome = capture_binary(env, args, exit_code);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true), "{args:?}");
    if exit_code == 0 {
        assert!(outcome.get("error").is_none());
        assert!(outcome["result"].is_object());
    } else {
        assert!(outcome.get("result").is_none());
        assert!(outcome["error"]["kind"].is_string());
        assert!(outcome["error"]["message"].is_string());
    }
    outcome
}

#[tokio::test]
async fn preset_apply_review_binary_returns_exact_steps_and_rereads_pin() {
    let env = Fixture::new();
    let (captured, _) = seed_preset_preview(&env).await;
    std::fs::write(env.data.join("library/keep.txt"), b"generated only").unwrap();
    let args = [
        "preset-apply-review",
        "--game",
        "gimi",
        "--preset-id",
        &captured,
    ];
    let review = preset_review_binary(&env, &args, 0)["result"].clone();
    assert_eq!(review["previewOnly"], true);
    assert_eq!(review["recordedStateOnly"], true);
    assert_eq!(review["deploymentChecked"], false);
    assert_eq!(review["preset"]["id"], captured);
    assert_eq!(review["installPath"], "fixture-unavailable");
    assert_eq!(
        review["database"],
        serde_json::json!(std::fs::canonicalize(env.data.join("gmm.db")).unwrap())
    );
    let pin = review["reviewSha256"].as_str().unwrap();
    assert_eq!(pin.len(), 64);
    assert!(pin.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(preset_review_binary(&env, &args, 0)["result"], review);
    let pinned = [&args[..], &["--expected-review-sha256", pin]].concat();
    assert_eq!(preset_review_binary(&env, &pinned, 0)["result"], review);

    let preview = preset_review_binary(
        &env,
        &["preset-plan", "--game", "gimi", "--preset-id", &captured],
        0,
    )["result"]
        .clone();
    let expected_states = serde_json::json!([
        {"modId": PREVIEW_A, "before": {"enabled": false, "activeVariantId": PREVIEW_RED}, "after": {"enabled": true, "activeVariantId": PREVIEW_BLUE}},
        {"modId": PREVIEW_B, "before": {"enabled": true, "activeVariantId": PREVIEW_OTHER}, "after": {"enabled": true, "activeVariantId": null}},
        {"modId": PREVIEW_C, "before": {"enabled": true, "activeVariantId": null}, "after": {"enabled": false, "activeVariantId": null}}
    ]);
    assert_eq!(
        preview,
        serde_json::json!({
            "game": "gimi", "presetId": captured, "previewOnly": true,
            "recordedStateOnly": true, "deploymentChecked": false, "mods": expected_states
        })
    );
    let mods = review["mods"].as_array().unwrap();
    assert_eq!(mods.len(), 3);
    for (item, state) in mods.iter().zip(expected_states.as_array().unwrap()) {
        for key in ["modId", "before", "after"] {
            assert_eq!(item[key], state[key]);
        }
    }
    let change = |variant: Value| {
        serde_json::json!([
            {"step": "setEnabled", "enabled": false},
            {"step": "setActiveVariant", "activeVariantId": variant},
            {"step": "setEnabled", "enabled": true}
        ])
    };
    assert_eq!(mods[0]["steps"], change(serde_json::json!(PREVIEW_BLUE)));
    assert_eq!(mods[1]["steps"], change(Value::Null));
    assert_eq!(
        mods[2]["steps"],
        serde_json::json!([{"step": "setEnabled", "enabled": false}])
    );

    let pool = SqlitePool::connect(&env.url).await.unwrap();
    sqlx::query("UPDATE mods SET enabled = 1, active_variant_id = ? WHERE id = ?")
        .bind(PREVIEW_BLUE)
        .bind(PREVIEW_A)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE mods SET active_variant_id = NULL WHERE id = ?")
        .bind(PREVIEW_B)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE mods SET enabled = 0 WHERE id = ?")
        .bind(PREVIEW_C)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let stale = preset_review_binary(&env, &pinned, 2);
    assert!(stale["error"]["message"]
        .as_str()
        .unwrap()
        .contains("no longer current"));
    let updated = preset_review_binary(&env, &args, 0)["result"].clone();
    assert_ne!(updated["reviewSha256"], pin);
    assert_eq!(updated["mods"][0]["steps"], serde_json::json!([]));
    assert_eq!(updated["mods"][1]["steps"], serde_json::json!([]));
    assert_eq!(updated["mods"][2]["steps"], mods[2]["steps"]);

    // Replace the store with the same bytes and retain the original identity.
    let db = env.data.join("gmm.db");
    let old = env.data.join("old.db");
    std::fs::rename(&db, &old).unwrap();
    std::fs::copy(&old, &db).unwrap();
    assert_eq!(std::fs::read(&db).unwrap(), std::fs::read(&old).unwrap());
    let updated_pin = updated["reviewSha256"].as_str().unwrap();
    let pinned = [&args[..], &["--expected-review-sha256", updated_pin]].concat();
    let stale = preset_review_binary(&env, &pinned, 2);
    assert!(stale["error"]["message"]
        .as_str()
        .unwrap()
        .contains("no longer current"));
}

#[tokio::test]
async fn preset_apply_review_binary_refuses_usage_missing_store_and_recovery() {
    let env = Fixture::new();
    let args = [
        "preset-apply-review",
        "--game",
        "gimi",
        "--preset-id",
        "missing",
    ];
    for invalid in [
        &args[..1],
        &args[..3],
        &[
            "preset-apply-review",
            "--game",
            "bad",
            "--preset-id",
            "missing",
        ],
        &["preset-apply-review", "--game", "gimi", "--preset-id", " "],
        &[
            "preset-apply-review",
            "--game",
            "gimi",
            "--preset-id",
            "missing",
            "--expected-review-sha256",
        ],
        &[
            "preset-apply-review",
            "--game",
            "gimi",
            "--preset-id",
            "missing",
            "--expected-review-sha256",
            "bad",
        ],
    ] {
        assert_eq!(
            preset_review_binary(&env, invalid, 1)["error"]["kind"],
            "other"
        );
    }
    for extra in [
        &["--confirm"][..],
        &["--dry-run"],
        &["--allow-attention"],
        &["--confirm-plan", &"a".repeat(64)],
        &["--expected-review-sha256", &"g".repeat(64)],
        &["--preset-id", "duplicate"],
    ] {
        preset_review_binary(&env, &[&args[..], extra].concat(), 1);
    }
    preset_review_binary(&env, &args, 2);
    drop(gmm_lib::core::instance_lock::acquire(&env.data).unwrap());
    preset_review_binary(&env, &args, 2);
    let (captured, _) = seed_preset_preview(&env).await;
    preset_review_binary(&env, &args, 2);
    let args = [
        "preset-apply-review",
        "--game",
        "gimi",
        "--preset-id",
        &captured,
    ];
    let review = preset_review_binary(&env, &args, 0);
    let pin = review["result"]["reviewSha256"].as_str().unwrap();
    let pinned = [&args[..], &["--expected-review-sha256", pin]].concat();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let lock = gmm_lib::core::instance_lock::acquire_existing(&env.data).unwrap();
    let locked = capture_binary(&env, &pinned, 2);
    assert!(locked.get("result").is_none());
    assert_eq!(locked["error"]["kind"], "alreadyRunning");
    assert!(locked["error"]["message"]
        .as_str()
        .unwrap()
        .contains("another GMM instance"));
    drop(lock);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    sqlx::query("INSERT INTO settings (key, value) VALUES ('library.relocationJournal', '{}')")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let blocked = preset_review_binary(&env, &pinned, 2);
    assert!(blocked["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Library move is awaiting recovery"));
    preset_review_binary(
        &env,
        &[
            "preset-plan",
            "--game",
            "gimi",
            "--preset-id",
            &captured,
            "--expected-review-sha256",
            pin,
        ],
        1,
    );
}

#[tokio::test]
async fn preset_capture_binary_creates_only_desktop_snapshot_rows() {
    let env = Fixture::new();
    seed_preset_preview(&env).await;
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    // Desktop capture permits a recorded session and needs no install path.
    for query in [
        "UPDATE games SET install_path = NULL WHERE code = 'gimi'",
        "INSERT INTO active_session (id, game_code, pid, started_at) VALUES (1, 'srmi', 42, '2026-01-01')",
        "INSERT INTO presets (id, game_code, name, created_at) VALUES ('01ARZ3NDEKTSV4RRFFQ69G5FAY', 'srmi', 'Screen shot', '2026-01-01')",
        "INSERT INTO settings (key, value) VALUES ('fixture.preference', 'unchanged')",
    ] {
        sqlx::query(query).execute(&pool).await.unwrap();
    }
    pool.close().await;
    std::fs::write(env.data.join("library/payload"), b"generated payload").unwrap();
    let mut expected = preset_rename_rows(&env).await;
    let mut before = snapshot_with_lock(env.tmp.path(), true);
    let name = "\u{200b}\u{a0}Screen  \u{2003}shot\u{2060} ";
    let plan = capture_binary(
        &env,
        &["preset-capture-plan", "--game", "gimi", "--name", name],
        0,
    )["result"]
        .clone();
    assert_eq!(plan["game"], "gimi");
    assert_eq!(plan["name"], "Screen shot");
    assert_eq!(plan["recordedStateOnly"], true);
    assert_eq!(
        plan["mods"],
        serde_json::json!([
            {"modId": PREVIEW_A, "enabled": false, "activeVariantId": PREVIEW_RED, "variantIds": [PREVIEW_BLUE, PREVIEW_RED]},
            {"modId": PREVIEW_B, "enabled": true, "activeVariantId": PREVIEW_OTHER, "variantIds": [PREVIEW_OTHER]},
            {"modId": PREVIEW_C, "enabled": true, "activeVariantId": null, "variantIds": []},
        ])
    );
    assert_eq!(plan, capture_plan(&env, "Screen shot").await);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    let digest = plan["confirmationSha256"].as_str().unwrap();
    let args = [
        "preset-capture",
        "--game",
        "gimi",
        "--name",
        name,
        "--confirm-plan",
        digest,
    ];
    let saved = capture_binary(&env, &args, 0)["result"].clone();
    let preset = &saved["preset"];
    let id = preset["id"].as_str().unwrap();
    assert!(id.parse::<ulid::Ulid>().is_ok());
    assert_eq!(preset["game"], "gimi");
    assert_eq!(preset["name"], "Screen shot");
    assert_eq!(preset["modCount"], 2);
    assert_eq!(
        saved["entries"],
        serde_json::json!({(PREVIEW_B): PREVIEW_OTHER, (PREVIEW_C): null})
    );
    let rows = expected.get_mut("presets").unwrap();
    rows.push(vec![
        format!("'{id}'"),
        "'gimi'".into(),
        "'Screen shot'".into(),
        format!("'{}'", preset["createdAt"].as_str().unwrap()),
    ]);
    rows.sort();
    let rows = expected.get_mut("preset_entries").unwrap();
    rows.extend([
        vec![
            format!("'{id}'"),
            format!("'{PREVIEW_B}'"),
            format!("'{PREVIEW_OTHER}'"),
        ],
        vec![format!("'{id}'"), format!("'{PREVIEW_C}'"), "NULL".into()],
    ]);
    rows.sort();
    assert_eq!(preset_rename_rows(&env).await, expected);
    let catalog = capture_binary(&env, &["catalog", "--game", "gimi"], 0);
    assert!(catalog["result"]["games"][0]["presets"]
        .as_array()
        .unwrap()
        .contains(preset));
    let mut after = snapshot_with_lock(env.tmp.path(), true);
    before.remove(Path::new("data/gmm.db"));
    after.remove(Path::new("data/gmm.db"));
    assert_eq!(before, after);
    let before = snapshot_with_lock(env.tmp.path(), true);
    assert!(capture_binary(&env, &args, 2)["error"]["message"]
        .as_str()
        .unwrap()
        .contains("already taken"));
    assert_eq!(
        env.invoke(&["preset-capture-plan", "--game", "gimi", "--name", name])
            .await
            .exit_code,
        2
    );
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    println!("generated capture plan: {plan}");
    println!("generated capture result: {saved}");

    // Case-sensitive names and empty snapshots retain desktop behavior, and
    // the other Game is independently scoped.
    let case = capture_plan(&env, "screen shot").await;
    assert_eq!(
        result(
            capture_confirm(
                &env,
                "screen shot",
                case["confirmationSha256"].as_str().unwrap()
            )
            .await
        )["preset"]["name"],
        "screen shot"
    );
    let empty = result(
        env.invoke(&["preset-capture-plan", "--game", "zzmi", "--name", "Empty"])
            .await,
    );
    assert_eq!(empty["mods"], serde_json::json!([]));
    let empty_saved = result(
        env.invoke(&[
            "preset-capture",
            "--game",
            "zzmi",
            "--name",
            "Empty",
            "--confirm-plan",
            empty["confirmationSha256"].as_str().unwrap(),
        ])
        .await,
    );
    assert_eq!(empty_saved["preset"]["modCount"], 0);
    assert_eq!(empty_saved["entries"], serde_json::json!({}));
}

#[tokio::test]
async fn preset_capture_refuses_stale_or_different_reviewed_state() {
    let env = Fixture::new();
    seed_preset_preview(&env).await;
    let plan = capture_plan(&env, "New").await;
    let digest = plan["confirmationSha256"].as_str().unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    assert_eq!(
        capture_confirm(&env, "Different", digest).await.exit_code,
        2
    );
    assert_eq!(
        env.invoke(&[
            "preset-capture",
            "--game",
            "srmi",
            "--name",
            "New",
            "--confirm-plan",
            digest
        ])
        .await
        .exit_code,
        2
    );
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let copy = Fixture::new();
    drop(gmm_lib::core::instance_lock::acquire(&copy.data).unwrap());
    std::fs::copy(env.data.join("gmm.db"), copy.data.join("gmm.db")).unwrap();
    let before = snapshot_with_lock(copy.tmp.path(), true);
    assert_eq!(capture_confirm(&copy, "New", digest).await.exit_code, 2);
    assert_eq!(before, snapshot_with_lock(copy.tmp.path(), true));

    let pool = SqlitePool::connect(&env.url).await.unwrap();
    // Change the disabled Mod's selection, then the enabled membership
    // without changing the number of enabled Mods, then the Variant inventory.
    for (query, expected_message) in [
        (format!("UPDATE mods SET active_variant_id = '{PREVIEW_BLUE}' WHERE id = '{PREVIEW_A}'"), "no longer current"),
        (format!("UPDATE mods SET enabled = CASE id WHEN '{PREVIEW_A}' THEN 1 ELSE 0 END WHERE id IN ('{PREVIEW_A}', '{PREVIEW_B}')"), "no longer current"),
        (format!("DELETE FROM mod_variants WHERE id = '{PREVIEW_RED}'"), "no longer current"),
        ("INSERT INTO presets (id, game_code, name, created_at) VALUES ('fixture-occupied', 'gimi', 'New', '2026-01-01')".into(), "already taken"),
    ] {
        let plan = capture_plan(&env, "New").await;
        sqlx::query(&query).execute(&pool).await.unwrap();
        let before = snapshot_with_lock(env.tmp.path(), true);
        let refused = capture_confirm(&env, "New", plan["confirmationSha256"].as_str().unwrap()).await;
        assert_eq!(refused.exit_code, 2);
        assert!(refused.error.unwrap().message.contains(expected_message));
        assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    }
    pool.close().await;

    let plan = capture_plan(&env, "Another").await;
    let old_db = env.data.join("prior-generated.db");
    std::fs::rename(env.data.join("gmm.db"), &old_db).unwrap();
    std::fs::copy(&old_db, env.data.join("gmm.db")).unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    assert_eq!(
        capture_confirm(
            &env,
            "Another",
            plan["confirmationSha256"].as_str().unwrap()
        )
        .await
        .exit_code,
        2
    );
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
}

#[tokio::test]
async fn preset_capture_requires_existing_store_and_desktop_guards() {
    let env = Fixture::new();
    let digest = "0".repeat(64);
    let args = ["preset-capture-plan", "--game", "gimi", "--name", "New"];
    let before = snapshot_with_lock(env.tmp.path(), true);
    assert_eq!(
        env.invoke(&["preset-capture", "--game", "gimi", "--name", "New"])
            .await
            .exit_code,
        1
    );
    assert_eq!(env.invoke(&args).await.exit_code, 2);
    assert_eq!(capture_confirm(&env, "New", &digest).await.exit_code, 2);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    drop(gmm_lib::core::instance_lock::acquire(&env.data).unwrap());
    let before = snapshot_with_lock(env.tmp.path(), true);
    assert_eq!(env.invoke(&args).await.exit_code, 2);
    assert_eq!(capture_confirm(&env, "New", &digest).await.exit_code, 2);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    seed_preset_preview(&env).await;
    let plan = capture_plan(&env, "New").await;
    let digest = plan["confirmationSha256"].as_str().unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    for invalid in ["\u{200b}", "control\nname"] {
        assert_eq!(
            env.invoke(&["preset-capture-plan", "--game", "gimi", "--name", invalid])
                .await
                .exit_code,
            2
        );
        assert_eq!(capture_confirm(&env, invalid, digest).await.exit_code, 2);
    }
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    let lock = gmm_lib::core::instance_lock::acquire_existing(&env.data).unwrap();
    assert_eq!(env.invoke(&args).await.exit_code, 2);
    assert_eq!(capture_confirm(&env, "New", digest).await.exit_code, 2);
    drop(lock);

    let pool = SqlitePool::connect(&env.url).await.unwrap();
    for (query, error) in [
        (
            "INSERT INTO settings (key, value) VALUES ('library.relocationJournal', '{}')",
            "Library move is awaiting recovery",
        ),
        (
            "INSERT INTO enabled_transitions
          (mod_id, game_code, intended_enabled, junction_path, junction_target,
           junction_parent_identity, junction_identity, owner_pid, owner_started_at,
           owner_active, created_at, junction_target_identity, library_identity)
          SELECT id, 'gimi', 0, 'fixture-link', 'fixture-target',
           '0000000000000001:0000000000000002', '0000000000000001:0000000000000003',
           42, 1, 1, '2026-01-01T00:00:00Z',
           '0000000000000001:0000000000000004', '0000000000000001:0000000000000005'
          FROM mods WHERE name = 'A'",
            "interrupted enable/disable transition",
        ),
        (
            "UPDATE enabled_transitions SET released_at = '2026-01-02T00:00:00Z', owner_active = 0",
            "does not know whether Mod",
        ),
    ] {
        sqlx::query(query).execute(&pool).await.unwrap();
        let before = snapshot_with_lock(env.tmp.path(), true);
        for refused in [
            env.invoke(&args).await,
            capture_confirm(&env, "New", digest).await,
        ] {
            assert_eq!(refused.exit_code, 2);
            assert!(refused.error.unwrap().message.contains(error));
        }
        assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
        sqlx::query("DELETE FROM settings WHERE key = 'library.relocationJournal'")
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM enabled_transitions")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    let before = snapshot_with_lock(env.tmp.path(), true);
    for refused in [
        env.invoke(&args).await,
        capture_confirm(&env, "New", digest).await,
    ] {
        assert_eq!(refused.exit_code, 2);
        assert!(refused.error.unwrap().message.contains("schema"));
    }
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    let mut connection = sqlx::SqliteConnection::connect(&env.url).await.unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(mode, "wal");
    connection.close().await.unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    for refused in [
        env.invoke(&args).await,
        capture_confirm(&env, "New", digest).await,
    ] {
        assert_eq!(refused.exit_code, 2);
        assert!(refused.error.unwrap().message.contains("rollback-journal"));
    }
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
}

#[tokio::test]
async fn preset_capture_rechecks_state_after_waiting_for_the_writer() {
    use std::process::{Command, Stdio};
    let env = Fixture::new();
    seed_preset_preview(&env).await;
    let plan = capture_plan(&env, "New").await;
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    let mut writer = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("UPDATE mods SET enabled = 0 WHERE id = ?")
        .bind(PREVIEW_B)
        .execute(&mut *writer)
        .await
        .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_gmm-cli"))
        .arg("--data-dir")
        .arg(&env.data)
        .args([
            "preset-capture",
            "--game",
            "gimi",
            "--name",
            "New",
            "--confirm-plan",
            plan["confirmationSha256"].as_str().unwrap(),
        ])
        .env("TOKIO_WORKER_THREADS", "2")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert!(child.try_wait().unwrap().is_none());
    writer.commit().await.unwrap();
    pool.close().await;
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let outcome: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(outcome["error"]["message"]
        .as_str()
        .unwrap()
        .contains("no longer current"));
    let rows = preset_rename_rows(&env).await;
    assert_eq!(rows["presets"].len(), 2);
    assert_eq!(capture_plan(&env, "New").await["mods"][1]["enabled"], false);
}

#[tokio::test]
async fn preset_plan_previews_complete_recorded_states_without_deployment() {
    let env = Fixture::new();
    let (captured, empty) = seed_preset_preview(&env).await;
    let before = snapshot_with_lock(env.tmp.path(), true);
    let args = ["preset-plan", "--game", "gimi", "--preset-id", &captured];
    let plan = result(env.invoke(&args).await);
    assert_eq!(plan, result(env.invoke(&args).await));
    assert_eq!(
        plan,
        serde_json::json!({
            "game": "gimi",
            "presetId": captured,
            "previewOnly": true,
            "recordedStateOnly": true,
            "deploymentChecked": false,
            "mods": [
                {"modId": PREVIEW_A,
                 "before": {"enabled": false, "activeVariantId": PREVIEW_RED},
                 "after": {"enabled": true, "activeVariantId": PREVIEW_BLUE}},
                {"modId": PREVIEW_B,
                 "before": {"enabled": true, "activeVariantId": PREVIEW_OTHER},
                 "after": {"enabled": true, "activeVariantId": null}},
                {"modId": PREVIEW_C,
                 "before": {"enabled": true, "activeVariantId": null},
                 "after": {"enabled": false, "activeVariantId": null}},
            ]
        })
    );
    let empty_plan = result(
        env.invoke(&["preset-plan", "--game", "gimi", "--preset-id", &empty])
            .await,
    );
    let rows = empty_plan["mods"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(row["after"]["enabled"], false);
        assert_eq!(
            row["before"]["activeVariantId"],
            row["after"]["activeVariantId"]
        );
    }
    assert!(!plan.to_string().contains("fixture-library-path"));
    assert!(!plan.to_string().contains("fixture-unavailable"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
}

// Exercise the Core entry directly, with the same generated profile used by
// preset-plan. Every read (including refusals) must preserve all fixture bytes.
async fn review_preset_apply(
    env: &Fixture,
    id: &str,
    pin: Option<&str>,
) -> gmm_lib::core::Result<gmm_lib::core::preset_apply::PresetApplyReview> {
    let before = snapshot_with_lock(env.tmp.path(), true);
    let result = Core::review_existing_preset_apply(&env.data, GameCode::Gimi, id, pin).await;
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    result
}

#[tokio::test]
async fn preset_apply_review_uses_desktop_steps_and_keeps_the_preview_contract() {
    let env = Fixture::new();
    let (captured, _) = seed_preset_preview(&env).await;
    std::fs::write(env.data.join("library").join("keep.txt"), b"generated only").unwrap();
    let review = review_preset_apply(&env, &captured, None).await.unwrap();
    assert_eq!(review.preset.name, "Captured");
    assert_eq!(
        review.database,
        std::fs::canonicalize(env.data.join("gmm.db")).unwrap()
    );
    assert_eq!(review.install_path, PathBuf::from("fixture-unavailable"));
    assert!(review.preview_only && review.recorded_state_only && !review.deployment_checked);
    assert_eq!(review.review_sha256.len(), 64);
    let repeated = review_preset_apply(&env, &captured, Some(&review.review_sha256))
        .await
        .unwrap();
    assert_eq!(review.review_sha256, repeated.review_sha256);

    let preview = result(
        env.invoke(&["preset-plan", "--game", "gimi", "--preset-id", &captured])
            .await,
    );
    let review = serde_json::to_value(&review).unwrap();
    let mods = review["mods"].as_array().unwrap();
    assert_eq!(mods.len(), 3);
    assert_eq!(mods[0]["libraryPath"], "fixture-library-path");
    assert_eq!(mods[0]["junctionDirName"], "A");
    assert_eq!(mods[0]["variants"][0]["subpath"], "Blue");
    for (item, original) in mods.iter().zip(preview["mods"].as_array().unwrap()) {
        assert_eq!(item["modId"], original["modId"]);
        assert_eq!(item["before"], original["before"]);
        assert_eq!(item["after"], original["after"]);
    }
    let change = |variant: Value| {
        serde_json::json!([
            {"step": "setEnabled", "enabled": false},
            {"step": "setActiveVariant", "activeVariantId": variant},
            {"step": "setEnabled", "enabled": true},
        ])
    };
    assert_eq!(mods[0]["steps"], change(serde_json::json!(PREVIEW_BLUE)));
    assert_eq!(mods[1]["steps"], change(Value::Null));
    assert_eq!(
        mods[2]["steps"],
        serde_json::json!([{"step": "setEnabled", "enabled": false}])
    );

    let pool = SqlitePool::connect(&env.url).await.unwrap();
    sqlx::query("UPDATE mods SET enabled = 1, active_variant_id = ? WHERE id = ?")
        .bind(PREVIEW_BLUE)
        .bind(PREVIEW_A)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE mods SET active_variant_id = NULL WHERE id = ?")
        .bind(PREVIEW_B)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE mods SET enabled = 0 WHERE id = ?")
        .bind(PREVIEW_C)
        .execute(&pool)
        .await
        .unwrap();
    let matched = review_preset_apply(&env, &captured, None).await.unwrap();
    assert!(matched.mods[0].steps.is_empty() && matched.mods[1].steps.is_empty());
    assert_eq!(matched.mods[2].state.before, matched.mods[2].state.after);
    // An absent but already-disabled Mod still reaches desktop set_enabled.
    assert_eq!(
        matched.mods[2].steps,
        vec![gmm_lib::core::preset_apply::PresetApplyStep::SetEnabled { enabled: false }]
    );
    sqlx::query("DELETE FROM mods WHERE id = ?")
        .bind(PREVIEW_C)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let no_op = review_preset_apply(&env, &captured, None).await.unwrap();
    assert_eq!(no_op.mods.len(), 2);
    assert!(no_op.mods.iter().all(|item| item.steps.is_empty()));
}

#[tokio::test]
async fn preset_apply_review_pin_refuses_different_preset_recorded_state_and_database() {
    let env = Fixture::new();
    let (captured, empty) = seed_preset_preview(&env).await;
    let original = review_preset_apply(&env, &captured, None).await.unwrap();
    let stale = review_preset_apply(&env, &empty, Some(&original.review_sha256))
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("no longer current"));
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    let mut previous = original;
    for statement in [
        "UPDATE presets SET name = 'Renamed' WHERE name = 'Captured'",
        "UPDATE preset_entries SET active_variant_id = NULL WHERE active_variant_id IS NOT NULL",
        "UPDATE mods SET enabled = 0 WHERE name = 'C'",
        "UPDATE mod_variants SET subpath = 'different-folder' WHERE name = 'Blue'",
        "UPDATE mods SET library_path = 'different-library', junction_dir_name = 'New A' WHERE name = 'A'",
        "UPDATE games SET install_path = 'different-unavailable' WHERE code = 'gimi'",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
        let stale = review_preset_apply(&env, &captured, Some(&previous.review_sha256)).await.unwrap_err();
        assert!(stale.to_string().contains("no longer current"), "{statement}: {stale}");
        let updated = review_preset_apply(&env, &captured, None).await.unwrap();
        assert_ne!(previous.review_sha256, updated.review_sha256);
        previous = updated;
    }
    pool.close().await;
    // Same spelling and bytes, different filesystem identity. Keep the original
    // file alive to ensure the replacement cannot reuse its file identifier.
    let db = env.data.join("gmm.db");
    let old = env.data.join("old.db");
    std::fs::rename(&db, &old).unwrap();
    std::fs::copy(&old, &db).unwrap();
    assert_eq!(std::fs::read(&db).unwrap(), std::fs::read(&old).unwrap());
    let stale = review_preset_apply(&env, &captured, Some(&previous.review_sha256))
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("no longer current"));
    let replacement = review_preset_apply(&env, &captured, None).await.unwrap();
    assert_ne!(replacement.review_sha256, previous.review_sha256);
    assert_eq!(replacement.database, previous.database);
}

#[tokio::test]
async fn preset_apply_review_requires_existing_store_and_preserves_recorded_refusals() {
    let env = Fixture::new();
    assert!(review_preset_apply(&env, "missing", None).await.is_err());
    drop(gmm_lib::core::instance_lock::acquire(&env.data).unwrap());
    assert!(review_preset_apply(&env, "missing", None).await.is_err());
    let (captured, _) = seed_preset_preview(&env).await;
    assert!(matches!(
        review_preset_apply(&env, "missing", None)
            .await
            .unwrap_err(),
        gmm_lib::core::Error::PresetNotFound
    ));
    let original = review_preset_apply(&env, &captured, None).await.unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let lock = gmm_lib::core::instance_lock::acquire_existing(&env.data).unwrap();
    let locked = Core::review_existing_preset_apply(&env.data, GameCode::Gimi, &captured, None)
        .await
        .unwrap_err();
    drop(lock);
    assert!(matches!(
        &locked,
        gmm_lib::core::Error::InstanceLock(
            gmm_lib::core::instance_lock::InstanceLockError::AlreadyRunning { .. }
        )
    ));
    assert!(locked.to_string().contains("another GMM instance"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let pool = SqlitePool::connect(&env.url).await.unwrap();
    for (insert, delete, message) in [
        ("INSERT INTO session_launch_claims (token, game_code, owner_pid, started_at) VALUES ('fixture-claim', 'srmi', 42, '2026-01-01')", "DELETE FROM session_launch_claims", "Session or launch is recorded"),
        ("INSERT INTO settings (key, value) VALUES ('library.relocationJournal', '{}')", "DELETE FROM settings WHERE key = 'library.relocationJournal'", "Library move is awaiting recovery"),
        ("INSERT INTO reinstall_swaps (token, mod_id, game_code, library_path, staged_path, quarantine_path, old_identity, staged_identity, created_at) VALUES ('unreadable-fixture-token', (SELECT id FROM mods WHERE name = 'A'), 'gimi', 'unknown-fixture-path', 'unknown-fixture-stage', 'unknown-fixture-quarantine', 'unknown', 'unknown', '2026-01-01')", "DELETE FROM reinstall_swaps", "Library reinstall needs attention"),
    ] {
        sqlx::query(insert).execute(&pool).await.unwrap();
        let blocked = review_preset_apply(&env, &captured, Some(&original.review_sha256)).await.unwrap_err();
        assert!(blocked.to_string().contains(message), "{blocked}");
        sqlx::query(delete).execute(&pool).await.unwrap();
    }
    sqlx::query(
        "DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    let stale = review_preset_apply(&env, &captured, None)
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("schema"));
}

#[tokio::test]
async fn preset_plan_refuses_stale_foreign_and_incompatible_references() {
    let env = Fixture::new();
    let (captured, _) = seed_preset_preview(&env).await;
    let args = ["preset-plan", "--game", "gimi", "--preset-id", &captured];
    let before = snapshot_with_lock(env.tmp.path(), true);
    for other in [
        ["preset-plan", "--game", "srmi", "--preset-id", &captured],
        ["preset-plan", "--game", "gimi", "--preset-id", "missing"],
    ] {
        let refused = env.invoke(&other).await;
        assert_eq!(refused.exit_code, 2);
        assert!(refused.result.is_none());
        assert!(refused
            .error
            .unwrap()
            .message
            .contains("no longer available"));
    }
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let pool = SqlitePool::connect(&env.url).await.unwrap();
    // A captured Variant belonging to another Mod, then a missing Variant.
    for invalid in [PREVIEW_OTHER, "missing-variant"] {
        sqlx::query(
            "UPDATE preset_entries SET active_variant_id = ? WHERE preset_id = ? AND mod_id = ?",
        )
        .bind(invalid)
        .bind(&captured)
        .bind(PREVIEW_A)
        .execute(&pool)
        .await
        .unwrap();
        let before = snapshot_with_lock(env.tmp.path(), true);
        let refused = env.invoke(&args).await;
        assert_eq!(refused.exit_code, 2);
        assert!(refused.result.is_none());
        assert!(refused
            .error
            .unwrap()
            .message
            .contains("missing or incompatible captured Variant"));
        assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    }
    sqlx::query(
        "UPDATE preset_entries SET active_variant_id = ? WHERE preset_id = ? AND mod_id = ?",
    )
    .bind(PREVIEW_BLUE)
    .bind(&captured)
    .bind(PREVIEW_A)
    .execute(&pool)
    .await
    .unwrap();
    // The before-state can also be invalid, even if the target is valid.
    sqlx::query("UPDATE mods SET active_variant_id = ? WHERE id = ?")
        .bind(PREVIEW_OTHER)
        .bind(PREVIEW_A)
        .execute(&pool)
        .await
        .unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let invalid_current = env.invoke(&args).await;
    assert_eq!(invalid_current.exit_code, 2);
    assert!(invalid_current
        .error
        .unwrap()
        .message
        .contains("invalid active Variant"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    sqlx::query("UPDATE mods SET active_variant_id = ?, game_code = 'srmi' WHERE id = ?")
        .bind(PREVIEW_RED)
        .bind(PREVIEW_A)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let before = snapshot_with_lock(env.tmp.path(), true);
    let moved = env.invoke(&args).await;
    assert_eq!(moved.exit_code, 2);
    assert!(moved
        .error
        .unwrap()
        .message
        .contains("no longer in this Game's Library"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
}

#[tokio::test]
async fn preset_plan_preserves_missing_store_and_recorded_session_or_recovery() {
    let env = Fixture::new();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let unknown = env
        .invoke(&["preset-plan", "--game", "unknown", "--preset-id", "missing"])
        .await;
    assert_eq!(unknown.exit_code, 1);
    let flags = env
        .invoke(&[
            "preset-plan",
            "--game",
            "gimi",
            "--preset-id",
            "missing",
            "--confirm",
        ])
        .await;
    assert_eq!(flags.exit_code, 1);
    let missing = env
        .invoke(&["preset-plan", "--game", "gimi", "--preset-id", "missing"])
        .await;
    assert_eq!(missing.exit_code, 2);
    assert!(missing
        .error
        .unwrap()
        .message
        .contains("initialized GMM profile"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let lock = gmm_lib::core::instance_lock::acquire(&env.data).unwrap();
    drop(lock);
    let before = snapshot_with_lock(env.tmp.path(), true);
    let missing_database = env
        .invoke(&["preset-plan", "--game", "gimi", "--preset-id", "missing"])
        .await;
    assert_eq!(missing_database.exit_code, 2);
    assert!(missing_database
        .error
        .unwrap()
        .message
        .contains("existing GMM database"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let (captured, _) = seed_preset_preview(&env).await;
    let args = ["preset-plan", "--game", "gimi", "--preset-id", &captured];
    let before = snapshot_with_lock(env.tmp.path(), true);
    let lock = gmm_lib::core::instance_lock::acquire(&env.data).unwrap();
    let locked = env.invoke(&args).await;
    assert_eq!(locked.exit_code, 2);
    drop(lock);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));

    let pool = SqlitePool::connect(&env.url).await.unwrap();
    for (insert, delete) in [
        ("INSERT INTO active_session (id, game_code, pid, started_at) VALUES (1, 'srmi', 42, '2026-01-01')", "DELETE FROM active_session"),
        ("INSERT INTO session_launch_claims (token, game_code, owner_pid, started_at) VALUES ('fixture-claim', 'srmi', 42, '2026-01-01')", "DELETE FROM session_launch_claims"),
    ] {
        sqlx::query(insert).execute(&pool).await.unwrap();
        let before = snapshot_with_lock(env.tmp.path(), true);
        let blocked = env.invoke(&args).await;
        assert_eq!(blocked.exit_code, 2);
        assert!(blocked.error.unwrap().message.contains("Session or launch is recorded"));
        assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
        sqlx::query(delete).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO settings (key, value) VALUES ('library.relocationJournal', '{}')")
        .execute(&pool)
        .await
        .unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let blocked = env.invoke(&args).await;
    assert_eq!(blocked.exit_code, 2);
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    sqlx::query("DELETE FROM settings WHERE key = 'library.relocationJournal'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO enabled_transitions
         (mod_id, game_code, intended_enabled, junction_path, junction_target,
          junction_parent_identity, junction_identity, owner_pid, owner_started_at,
          owner_active, created_at, junction_target_identity, library_identity)
         VALUES (?, 'gimi', 0, 'fixture-link', 'fixture-target',
          '0000000000000001:0000000000000002', '0000000000000001:0000000000000003',
          42, 1, 1, '2026-01-01T00:00:00Z',
          '0000000000000001:0000000000000004', '0000000000000001:0000000000000005')",
    )
    .bind(PREVIEW_A)
    .execute(&pool)
    .await
    .unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let pending = env.invoke(&args).await;
    assert_eq!(pending.exit_code, 2);
    assert!(pending
        .error
        .unwrap()
        .message
        .contains("interrupted enable/disable transition"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    sqlx::query(
        "UPDATE enabled_transitions SET released_at = '2026-01-02T00:00:00Z', owner_active = 0 WHERE mod_id = ?",
    )
    .bind(PREVIEW_A)
    .execute(&pool)
    .await
    .unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let unknown = env.invoke(&args).await;
    assert_eq!(unknown.exit_code, 2);
    assert!(unknown
        .error
        .unwrap()
        .message
        .contains("does not know whether Mod"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    sqlx::query("DELETE FROM enabled_transitions WHERE mod_id = ?")
        .bind(PREVIEW_A)
        .execute(&pool)
        .await
        .unwrap();
    // The preview refuses a reinstall row before the ordinary witness reader
    // could inspect its paths, even when its fields cannot be decoded.
    sqlx::query(
        "INSERT INTO reinstall_swaps
         (token, mod_id, game_code, library_path, staged_path, quarantine_path,
          old_identity, staged_identity, created_at)
         VALUES ('unreadable-fixture-token', ?, 'gimi', 'unknown-fixture-path',
          'unknown-fixture-stage', 'unknown-fixture-quarantine', 'unknown', 'unknown', '2026-01-01')",
    )
    .bind(PREVIEW_A)
    .execute(&pool)
    .await
    .unwrap();
    let before = snapshot_with_lock(env.tmp.path(), true);
    let reinstall = env.invoke(&args).await;
    assert_eq!(reinstall.exit_code, 2);
    assert!(reinstall
        .error
        .unwrap()
        .message
        .contains("Library reinstall needs attention"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
    sqlx::query("DELETE FROM reinstall_swaps WHERE mod_id = ?")
        .bind(PREVIEW_A)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    let before = snapshot_with_lock(env.tmp.path(), true);
    let stale = env.invoke(&args).await;
    assert_eq!(stale.exit_code, 2);
    assert!(stale.error.unwrap().message.contains("schema"));
    assert_eq!(before, snapshot_with_lock(env.tmp.path(), true));
}

#[tokio::test]
async fn adopt_listing_importer_and_variants_return_real_state() {
    let env = Fixture::new();
    let source = env.source();
    // A source with two Variant folders, and no root INI.
    std::fs::remove_file(source.join("mod.ini")).unwrap();
    for name in ["Blue", "Red"] {
        std::fs::create_dir(source.join(name)).unwrap();
        std::fs::write(
            source.join(name).join("mod.ini"),
            "[TextureOverride]\nhash=123\n",
        )
        .unwrap();
    }
    let adopted = result(
        env.invoke(&[
            "adopt",
            "--game",
            "gimi",
            "--from",
            source.to_str().unwrap(),
            "--name",
            "Variants",
        ])
        .await,
    );
    let id = adopted["mod"]["id"].as_str().unwrap();
    let mods = result(env.invoke(&["mods", "--game", "gimi"]).await);
    assert_eq!(mods["mods"][0]["mod"]["enabled"], false);
    assert_eq!(mods["mods"][0]["variants"].as_array().unwrap().len(), 2);
    assert!(mods["mods"][0]["activeVariantId"].is_string());
    assert_eq!(
        result(env.invoke(&["mods", "--game", "srmi"]).await)["mods"],
        serde_json::json!([])
    );
    let variants = result(env.invoke(&["variants", "--mod-id", id]).await);
    assert_eq!(variants["variants"].as_array().unwrap().len(), 2);
    let core = env.core().await;
    let game = env.tmp.path().join("Game");
    std::fs::create_dir(&game).unwrap();
    std::fs::create_dir(game.join("GenshinImpact_Data")).unwrap();
    std::fs::write(game.join("GenshinImpact.exe"), b"fixture game").unwrap();
    core.set_game_install_path(GameCode::Gimi, &game)
        .await
        .unwrap();
    core.set_importer_installed(GameCode::Gimi, "1.2.3")
        .await
        .unwrap();
    core.set_importer_pinned(GameCode::Gimi, Some("1.2.3"))
        .await
        .unwrap();
    core.close().await;
    let variant_id = variants["variants"][1]["id"].as_str().unwrap();
    let before = snapshot(env.tmp.path());
    let plan = result(
        env.invoke(&[
            "set-variant",
            "--mod-id",
            id,
            "--variant-id",
            variant_id,
            "--dry-run",
        ])
        .await,
    );
    assert_eq!(before, snapshot(env.tmp.path()));
    assert_eq!(
        plan["effects"]["libraryTarget"],
        Path::new(adopted["mod"]["library_path"].as_str().unwrap())
            .join("Red")
            .to_string_lossy()
            .as_ref()
    );
    result(env.invoke(&["enable", "--mod-id", id, "--confirm"]).await);
    result(
        env.invoke(&[
            "set-variant",
            "--mod-id",
            id,
            "--variant-id",
            variant_id,
            "--confirm",
        ])
        .await,
    );
    assert_eq!(
        result(env.invoke(&["variants", "--mod-id", id]).await)["activeVariantId"],
        variant_id
    );
    let importer = result(env.invoke(&["importer", "--game", "gimi"]).await);
    assert_eq!(importer["installedVersion"], "1.2.3");
    assert_eq!(importer["pinnedVersion"], "1.2.3");
}

#[tokio::test]
async fn archive_import_enable_conflicts_and_disable_succeed() {
    use std::io::Write;
    let env = Fixture::new();
    let item = env.deployed_mod().await;
    let archive = env.tmp.path().join("mod.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
    zip.start_file("mod.ini", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"[TextureOverrideSecond]\nhash=12345678\n")
        .unwrap();
    zip.finish().unwrap();
    let imported = result(
        env.invoke(&[
            "import-zip",
            "--game",
            "gimi",
            "--archive",
            archive.to_str().unwrap(),
            "--name",
            "Second",
        ])
        .await,
    );
    let second = imported["mod"]["id"].as_str().unwrap();
    assert_eq!(imported["mod"]["source"], "local");
    for id in [item.id.as_str(), second] {
        assert_eq!(
            result(env.invoke(&["enable", "--mod-id", id, "--confirm"]).await)["mod"]["enabled"],
            true
        );
    }
    let conflicts = result(env.invoke(&["conflicts", "--game", "gimi"]).await);
    assert!(conflicts.to_string().contains("12345678"));
    assert!(conflicts.to_string().contains(&item.id));
    assert!(conflicts.to_string().contains(second));
    assert_eq!(
        result(
            env.invoke(&["disable", "--mod-id", &item.id, "--confirm"])
                .await
        )["mod"]["enabled"],
        false
    );
}

#[tokio::test]
async fn fresh_dry_run_does_not_create_database_or_library() {
    let env = Fixture::new();
    // Taking the required lock may create the data directory itself.
    std::fs::create_dir(&env.data).unwrap();
    let source = env.source();
    let before = snapshot(env.tmp.path());
    let plan = result(
        env.invoke(&[
            "adopt",
            "--game",
            "gimi",
            "--from",
            source.to_str().unwrap(),
            "--name",
            "Example",
            "--dry-run",
        ])
        .await,
    );
    assert!(
        before == snapshot(env.tmp.path()),
        "a fresh dry run must not create a database or Library"
    );
    assert_eq!(plan["dryRun"], true);
    assert_eq!(plan["effects"]["action"], "copyFolderToLibrary");
}

#[tokio::test]
async fn dry_run_enable_does_not_change_state() {
    let env = Fixture::new();
    let item = env.deployed_mod().await;
    let before = snapshot(env.tmp.path());
    let outcome = env
        .invoke(&["enable", "--mod-id", &item.id, "--dry-run", "--confirm"])
        .await;
    assert!(
        before == snapshot(env.tmp.path()),
        "dry-run enable must leave database, Library and Game directory unchanged"
    );
    let plan = result(outcome);
    assert_eq!(plan["requiresConfirmation"], true);
    assert_eq!(
        plan["effects"]["junctionPath"],
        env.tmp
            .path()
            .join("Game")
            .join("Mods")
            .join("Example")
            .to_string_lossy()
            .as_ref()
    );
}

#[tokio::test]
async fn game_directory_write_requires_confirmation() {
    let env = Fixture::new();
    let item = env.deployed_mod().await;
    let before = snapshot(env.tmp.path());
    let outcome = env.invoke(&["enable", "--mod-id", &item.id]).await;
    assert_eq!(
        outcome.exit_code, 2,
        "Game-directory writes must be refused without --confirm"
    );
    assert!(outcome.error.unwrap().message.contains("--confirm"));
    assert_eq!(before, snapshot(env.tmp.path()));
    for command in ["disable", "set-variant"] {
        let mut args = vec![command, "--mod-id", &item.id];
        if command == "set-variant" {
            args.extend(["--variant-id", "missing"]);
        }
        assert_eq!(env.invoke(&args).await.exit_code, 2);
    }
}

#[tokio::test]
async fn status_with_pending_witnesses_does_not_mutate_database_or_library() {
    let env = Fixture::new();
    let core = env.core().await;
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    // A start time of one cannot match this test process. Both recorded
    // identities have been reused, so Core::new would retire this witness.
    sqlx::query("INSERT INTO session_launch_claims (token, game_code, owner_pid, owner_started_at, child_pid, child_started_at, started_at) VALUES ('pending', 'gimi', ?, 1, ?, 1, '2026-08-24T00:00:00Z')")
        .bind(i64::from(std::process::id())).bind(i64::from(std::process::id()))
        .execute(&pool).await.unwrap();
    // Interrupted Library bytes remain visible to the audit.
    std::fs::create_dir_all(env.data.join("library/gimi/interrupted")).unwrap();
    std::fs::write(
        env.data.join("library/gimi/interrupted/mod.ini"),
        "preserve me",
    )
    .unwrap();
    pool.close().await;
    core.close().await;
    let before = snapshot(&env.data);
    let outcome = env.invoke(&["status"]).await;
    assert!(
        before == snapshot(&env.data),
        "status must leave the database and Library unchanged with pending witnesses"
    );
    let status = result(outcome);
    assert_eq!(status["safeToProceed"], false);
    assert_eq!(status["sessionLaunches"][0]["id"], "pending");
    assert_eq!(
        status["libraryAudits"][0]["unreferenced"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn unsafe_status_refuses_writes_unless_explicitly_overridden() {
    let env = Fixture::new();
    let core = env.core().await;
    std::fs::create_dir_all(env.data.join("library/gimi/orphan")).unwrap();
    core.close().await;
    let source = env.source();
    let args = [
        "adopt",
        "--game",
        "gimi",
        "--from",
        source.to_str().unwrap(),
        "--name",
        "Example",
    ];
    let before = snapshot(&env.data);
    let refused = env.invoke(&args).await;
    assert_eq!(
        refused.exit_code, 2,
        "unsafe status must refuse a write without --allow-attention"
    );
    assert!(refused.error.unwrap().message.contains("needs attention"));
    assert_eq!(before, snapshot(&env.data));
    let mut allowed = args.to_vec();
    allowed.push("--allow-attention");
    assert_eq!(result(env.invoke(&allowed).await)["mod"]["name"], "Example");
}

#[tokio::test]
async fn all_mutations_offer_dry_runs_without_changing_state() {
    let env = Fixture::new();
    let item = env.deployed_mod().await;
    let source = env.source();
    let archive = env.tmp.path().join("archive.zip");
    std::fs::write(&archive, b"archive placeholder; preview never extracts").unwrap();
    let before = snapshot(env.tmp.path());
    for args in [
        vec!["import", "--game", "gimi", "--source", "123", "--dry-run"],
        vec![
            "import-zip",
            "--game",
            "gimi",
            "--archive",
            archive.to_str().unwrap(),
            "--name",
            "Archive",
            "--dry-run",
        ],
        vec![
            "adopt",
            "--game",
            "gimi",
            "--from",
            source.to_str().unwrap(),
            "--name",
            "Folder",
            "--dry-run",
        ],
        vec!["enable", "--mod-id", &item.id, "--dry-run"],
        vec!["disable", "--mod-id", &item.id, "--dry-run"],
        vec!["launch", "--game", "gimi", "--dry-run"],
    ] {
        assert_eq!(result(env.invoke(&args).await)["dryRun"], true);
        assert_eq!(
            before,
            snapshot(env.tmp.path()),
            "dry run for {args:?} must preserve state"
        );
    }
}

#[tokio::test]
async fn launch_failure_is_classified_and_retires_its_claim() {
    let env = Fixture::new();
    env.deployed_mod().await;
    let outcome = env.invoke(&["launch", "--game", "gimi"]).await;
    assert_eq!(outcome.exit_code, 2);
    let error = outcome.error.unwrap();
    assert_eq!(serde_json::to_value(&error).unwrap()["kind"], "other");
    assert!(error.message.contains("not found"));
    assert_eq!(
        result(env.invoke(&["status"]).await)["sessionLaunches"],
        serde_json::json!([])
    );
}

#[tokio::test]
async fn failed_status_subreport_never_becomes_safe() {
    for table in ["session_launch_claims", "staged_library_operations"] {
        let env = Fixture::new();
        let core = env.core().await;
        let pool = SqlitePool::connect(&env.url).await.unwrap();
        sqlx::query(&format!("DROP TABLE {table}"))
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        core.close().await;
        let outcome = env.invoke(&["status"]).await;
        assert_eq!(outcome.exit_code, 2);
        assert!(outcome.result.is_none());
        assert!(outcome.error.unwrap().message.contains(table));
    }
}

#[tokio::test]
async fn cli_holds_instance_lock_until_blocked_operation_finishes() {
    use gmm_lib::core::instance_lock;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Kill and reap the exact test child on assertion failure as well as success.
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let env = Fixture::new();
    env.core().await.close().await;
    let source = env.source();
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    // Hold the database writer so the CLI cannot finish the real adoption.
    let blocker = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let library = env.data.join("library");
    std::fs::remove_dir(&library).unwrap();
    let mut child = Child(
        Command::new(env!("CARGO_BIN_EXE_gmm-cli"))
            .args([
                "--data-dir",
                env.data.to_str().unwrap(),
                "adopt",
                "--game",
                "gimi",
                "--from",
                source.to_str().unwrap(),
                "--name",
                "Blocked",
                "--allow-attention",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );

    // Root creation is an operation checkpoint after lock acquisition. Waiting
    // for it avoids testing only the fleeting acquisition itself.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::fs::exists(&library).unwrap() {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "CLI must reach the blocked operation"
        );
        assert!(
            Instant::now() < deadline,
            "CLI operation checkpoint timed out"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        child.0.try_wait().unwrap().is_none(),
        "precondition: operation is still pending"
    );
    let competitor = Command::new(env!("CARGO_BIN_EXE_gmm-cli"))
        .args(["--data-dir", env.data.to_str().unwrap(), "status"])
        .output()
        .unwrap();
    let competitor_json: Value = serde_json::from_slice(&competitor.stdout).unwrap();
    assert_eq!(
        competitor_json["error"]["kind"], "alreadyRunning",
        "CLI must retain its instance lock while the operation is pending"
    );
    assert_eq!(competitor.status.code(), Some(2));
    assert!(
        child.0.try_wait().unwrap().is_none(),
        "the writer barrier must still block completion"
    );

    blocker.rollback().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let completed = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "CLI did not finish after the writer was released"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    use std::io::Read;
    let mut output = String::new();
    child
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert!(
        completed.success(),
        "blocked CLI operation should finish successfully: {output}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&output).unwrap()["result"]["mod"]["name"],
        "Blocked"
    );
    let _released =
        instance_lock::acquire(&env.data).expect("CLI releases its lock after completion");
    pool.close().await;
}

#[tokio::test]
async fn lock_io_failure_refuses_cli_before_opening_state() {
    let env = Fixture::new();
    std::fs::create_dir_all(env.data.join("instance.lock")).unwrap();
    let outcome = env.invoke(&["status"]).await;
    assert_eq!(outcome.exit_code, 2);
    assert!(outcome.result.is_none());
    assert!(outcome.error.unwrap().message.contains("instance lock"));
    assert!(!std::fs::exists(env.data.join("gmm.db")).unwrap());
    assert!(!std::fs::exists(env.data.join("library")).unwrap());
}

#[tokio::test]
async fn inspection_refuses_stale_schema_without_migrating() {
    let env = Fixture::new();
    let core = env.core().await;
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    sqlx::query(
        "DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    core.close().await;
    let before = snapshot(&env.data);
    let outcome = env.invoke(&["status"]).await;
    assert_eq!(
        outcome.exit_code, 2,
        "inspection must refuse a stale schema without migrating"
    );
    assert!(outcome.error.unwrap().message.contains("schema"));
    assert_eq!(before, snapshot(&env.data));
}

#[tokio::test]
async fn attention_override_does_not_bypass_core_session_guard() {
    let env = Fixture::new();
    let core = env.core().await;
    core.start_session(&gmm_lib::core::SessionInfo {
        game: GameCode::Gimi,
        pid: std::process::id(),
        started_at: "2026-08-24T00:00:00Z".parse().unwrap(),
    })
    .await
    .unwrap();
    core.close().await;
    let before = snapshot(&env.data);
    let source = env.source();
    let outcome = env
        .invoke(&[
            "adopt",
            "--game",
            "gimi",
            "--from",
            source.to_str().unwrap(),
            "--name",
            "Example",
            "--allow-attention",
        ])
        .await;
    assert_eq!(outcome.exit_code, 2);
    assert!(outcome.error.unwrap().message.contains("running"));
    assert_eq!(before, snapshot(&env.data));
}

#[tokio::test]
async fn active_variant_failure_keeps_its_shared_classification() {
    let env = Fixture::new();
    let item = env.deployed_mod().await;
    let pool = SqlitePool::connect(&env.url).await.unwrap();
    let mut connection = pool.acquire().await.unwrap();
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query("UPDATE mods SET active_variant_id = 'missing' WHERE id = ?")
        .bind(&item.id)
        .execute(&mut *connection)
        .await
        .unwrap();
    drop(connection);
    pool.close().await;
    let outcome = env
        .invoke(&["enable", "--mod-id", &item.id, "--confirm"])
        .await;
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        serde_json::to_value(outcome.error.unwrap()).unwrap()["kind"],
        "invalidActiveVariant"
    );
}

async fn seed_session(env: &Fixture, pid: u32) {
    let core = env.core().await;
    core.start_session(&gmm_lib::core::SessionInfo {
        game: GameCode::Gimi,
        pid,
        started_at: "2026-08-24T00:00:00Z".parse().unwrap(),
    })
    .await
    .unwrap();
    core.close().await;
}

// Use a real reaped process rather than a guessed unused PID.
fn dead_pid() -> u32 {
    #[cfg(windows)]
    let mut child = std::process::Command::new("cmd")
        .args(["/C", "exit", "0"])
        .spawn()
        .unwrap();
    #[cfg(not(windows))]
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    assert!(!gmm_lib::core::session::is_pid_alive(pid));
    pid
}

async fn assert_dead_session_allows_toggle(command: &str, enabled: bool) {
    let env = Fixture::new();
    let item = env.deployed_mod().await;
    if command == "disable" {
        result(
            env.invoke(&["enable", "--mod-id", &item.id, "--confirm"])
                .await,
        );
    }
    seed_session(&env, dead_pid()).await;
    let outcome = env
        .invoke(&[command, "--mod-id", &item.id, "--confirm"])
        .await;
    assert!(
        outcome.ok,
        "dead session must not block {command}: {:?}",
        outcome.error
    );
    assert_eq!(result(outcome)["mod"]["enabled"], enabled);
    assert_eq!(
        result(env.invoke(&["status"]).await)["activeSession"],
        Value::Null
    );
}

#[tokio::test]
async fn dead_session_does_not_block_enable() {
    assert_dead_session_allows_toggle("enable", true).await;
}

#[tokio::test]
async fn dead_session_does_not_block_disable() {
    assert_dead_session_allows_toggle("disable", false).await;
}

#[tokio::test]
async fn dead_session_does_not_block_launch_preflight() {
    let env = Fixture::new();
    env.deployed_mod().await;
    for extra in [None, Some("--allow-attention")] {
        seed_session(&env, dead_pid()).await;
        let mut args = vec!["launch", "--game", "gimi"];
        if let Some(extra) = extra {
            args.push(extra);
        }
        let error = env.invoke(&args).await.error.unwrap();
        assert!(
            error.message.contains("not found"),
            "dead session must reach launch preflight: {error}"
        );
        assert_eq!(
            result(env.invoke(&["status"]).await)["activeSession"],
            Value::Null
        );
    }
}

#[tokio::test]
async fn status_reports_session_liveness_without_mutating_and_dry_run_preserves_it() {
    for (pid, state, remedy) in [
        (std::process::id(), "live", "Close the game"),
        (dead_pid(), "stale", "Retry a state-changing command"),
    ] {
        let env = Fixture::new();
        let item = env.deployed_mod().await;
        seed_session(&env, pid).await;
        let before = snapshot(&env.data);
        let status = result(env.invoke(&["status"]).await);
        assert!(
            before == snapshot(&env.data),
            "status must preserve live and stale session records byte-for-byte"
        );
        assert_eq!(
            status["activeSessionLiveness"]["state"], state,
            "status must distinguish live and stale sessions"
        );
        assert!(
            status["activeSessionLiveness"]["remedy"]
                .as_str()
                .unwrap()
                .contains(remedy),
            "status must name the session remedy"
        );
        assert_eq!(status["activeSession"]["pid"], pid);
        assert_eq!(
            status["safeToProceed"], false,
            "the aggregate contract still reports persisted attention"
        );
        result(
            env.invoke(&["enable", "--mod-id", &item.id, "--dry-run"])
                .await,
        );
        assert!(
            before == snapshot(&env.data),
            "dry runs must preserve stale session records byte-for-byte"
        );
    }
}

#[tokio::test]
async fn live_session_refusals_name_the_remedy_even_with_attention_override() {
    let env = Fixture::new();
    let item = env.deployed_mod().await;
    seed_session(&env, std::process::id()).await;
    let before = snapshot(&env.data);
    for command in ["launch", "enable", "disable"] {
        for extra in [None, Some("--allow-attention")] {
            let mut args = if command == "launch" {
                vec![command, "--game", "gimi"]
            } else {
                vec![command, "--mod-id", &item.id, "--confirm"]
            };
            if let Some(extra) = extra {
                args.push(extra);
            }
            let outcome = env.invoke(&args).await;
            assert_eq!(
                outcome.exit_code, 2,
                "live sessions must still block {command}"
            );
            assert!(
                outcome.error.unwrap().message.contains("Close the game"),
                "live-session refusal must name the remedy for {command}"
            );
            assert!(
                before == snapshot(&env.data),
                "refusal must preserve the live session"
            );
        }
    }
}

#[cfg(windows)]
#[path = "support/windows.rs"]
mod windows;
