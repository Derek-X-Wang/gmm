//! Capture current Mod state into database-only, per-Game snapshots.
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Executor, Row, Sqlite, SqliteConnection, SqlitePool};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use ulid::Ulid;

use super::{Core, Error, GameCode, Result};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub id: String,
    pub game: GameCode,
    pub name: String,
    pub created_at: String,
    pub mod_count: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetRenamePlan {
    pub database: PathBuf,
    pub preset: Preset,
    pub new_name: String,
    pub no_op: bool,
    pub confirmation_sha256: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetRenameResult {
    pub preset: Preset,
    pub changed: bool,
}

impl PresetRenamePlan {
    fn require_confirmation(&self, confirmation: &str) -> Result<()> {
        if !self.confirmation_sha256.eq_ignore_ascii_case(confirmation) {
            return Err(Error::Diagnostics(
                "Preset rename plan is no longer current. Review a new preset-rename-plan.".into(),
            ));
        }
        Ok(())
    }
}

fn normalize_preset_name(name: &str) -> Result<String> {
    if name.chars().any(char::is_control) {
        return Err(Error::InvalidPresetName);
    }
    static NAME_EDGES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[\s\p{Cf}]+|[\s\p{Cf}]+$").expect("valid preset name edge pattern")
    });
    let trimmed = NAME_EDGES.replace_all(name, "");
    let name = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err(Error::InvalidPresetName);
    }
    Ok(name)
}

impl Core {
    pub async fn rename_preset(&self, game: GameCode, preset_id: &str, name: &str) -> Result<()> {
        let name = normalize_preset_name(name)?;
        Self::rename_preset_with(game, preset_id, &name, &self.pool).await
    }

    async fn rename_preset_with<'e>(
        game: GameCode,
        preset_id: &str,
        name: &str,
        executor: impl Executor<'e, Database = Sqlite>,
    ) -> Result<()> {
        let updated = sqlx::query("UPDATE presets SET name = ? WHERE id = ? AND game_code = ?")
            .bind(name)
            .bind(preset_id)
            .bind(game.as_str())
            .execute(executor)
            .await
            .map_err(|error| {
                if error
                    .as_database_error()
                    .is_some_and(|error| error.is_unique_violation())
                {
                    Error::PresetNameTaken {
                        name: name.to_owned(),
                    }
                } else {
                    Error::Database(error)
                }
            })?;
        if updated.rows_affected() == 0 {
            return Err(Error::PresetNotFound);
        }
        Ok(())
    }

    /// Read the exact saved record and its entries in one snapshot. The CLI
    /// opens this Core through for_existing_inspection under the instance lock.
    pub async fn plan_preset_rename(
        &self,
        game: GameCode,
        preset_id: &str,
        name: &str,
    ) -> Result<PresetRenamePlan> {
        let options = self.pool.connect_options();
        let mut tx = self.pool.begin().await?;
        let plan =
            Self::preset_rename_plan_with(options.get_filename(), game, preset_id, name, &mut tx)
                .await?;
        tx.commit().await?;
        Ok(plan)
    }

    /// The caller must hold the existing profile's instance lock. Reuse the
    /// strict read-only opener before opening an existing-only write connection.
    /// Never initialize, migrate, or run startup/session recovery here.
    pub async fn confirm_existing_preset_rename(
        db_path: &Path,
        game: GameCode,
        preset_id: &str,
        name: &str,
        confirmation: &str,
    ) -> Result<PresetRenameResult> {
        let inspected = Self::existing_inspection_pool(db_path).await?;
        let options = inspected.connect_options();
        inspected.close().await;

        let options = options
            .as_ref()
            .clone()
            .read_only(false)
            .create_if_missing(false)
            .pragma("query_only", "OFF");
        let pool = SqlitePool::connect_with(options).await?;
        let result = async {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            Self::require_current_schema(&mut *tx).await?;
            // Recompute the reviewed plan from the writer's snapshot so a desktop
            // rename or recapture cannot be overwritten using an earlier plan.
            let plan =
                Self::preset_rename_plan_with(db_path, game, preset_id, name, &mut tx).await?;
            plan.require_confirmation(confirmation)?;
            let changed = !plan.no_op;
            if changed {
                Self::rename_preset_with(game, preset_id, &plan.new_name, &mut *tx).await?;
            }
            let preset = Self::require_preset(game, preset_id, &mut *tx).await?;
            tx.commit().await?;
            Ok(PresetRenameResult { preset, changed })
        }
        .await;
        pool.close().await;
        result
    }

    async fn preset_rename_plan_with(
        db_path: &Path,
        game: GameCode,
        preset_id: &str,
        name: &str,
        connection: &mut SqliteConnection,
    ) -> Result<PresetRenamePlan> {
        let new_name = normalize_preset_name(name)?;
        let preset = Self::require_preset(game, preset_id, &mut *connection).await?;
        let occupied: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM presets WHERE game_code = ? AND name = ? AND id <> ?)",
        )
        .bind(game.as_str())
        .bind(&new_name)
        .bind(preset_id)
        .fetch_one(&mut *connection)
        .await?;
        if occupied {
            return Err(Error::PresetNameTaken { name: new_name });
        }
        let entries = Self::preset_entries_with(preset_id, connection).await?;
        let io_error = |source| Error::Io {
            path: db_path.to_path_buf(),
            source,
        };
        let database = std::fs::canonicalize(db_path).map_err(io_error)?;
        let identity = super::library_identity::database_identity(&database).map_err(io_error)?;
        // Bind the exact database and record, including same-count recaptures,
        // and the normalized name used by desktop rename. No stored plan.
        let reviewed = serde_json::to_vec(&(
            "gmm-preset-rename-v1",
            &database,
            &identity,
            &preset,
            &entries,
            &new_name,
        ))
        .map_err(|error| Error::Diagnostics(error.to_string()))?;
        Ok(PresetRenamePlan {
            database,
            no_op: preset.name == new_name,
            preset,
            new_name,
            confirmation_sha256: hex::encode(Sha256::digest(reviewed)),
        })
    }

    pub(super) async fn preset_entries_with(
        preset_id: &str,
        connection: &mut SqliteConnection,
    ) -> Result<BTreeMap<String, Option<String>>> {
        sqlx::query(
            "SELECT mod_id, active_variant_id FROM preset_entries WHERE preset_id = ? ORDER BY mod_id",
        )
        .bind(preset_id)
        .fetch_all(connection)
        .await?
        .into_iter()
        .map(|row| Ok((row.try_get("mod_id")?, row.try_get("active_variant_id")?)))
        .collect()
    }

    pub async fn delete_preset(&self, game: GameCode, preset_id: &str) -> Result<()> {
        let deleted = sqlx::query("DELETE FROM presets WHERE id = ? AND game_code = ?")
            .bind(preset_id)
            .bind(game.as_str())
            .execute(&self.pool)
            .await?;
        if deleted.rows_affected() == 0 {
            return Err(Error::PresetNotFound);
        }
        Ok(())
    }

    pub async fn recapture_preset(&self, game: GameCode, preset_id: &str) -> Result<()> {
        self.ensure_no_pending_enabled_transition().await?;
        self.ensure_no_unknown_enabled_state().await?;
        let mut tx = self.pool.begin().await?;
        // Acquire the writer before reading the target and replacing its entries.
        let found = sqlx::query("UPDATE presets SET name = name WHERE id = ? AND game_code = ?")
            .bind(preset_id)
            .bind(game.as_str())
            .execute(&mut *tx)
            .await?;
        if found.rows_affected() == 0 {
            return Err(Error::PresetNotFound);
        }
        sqlx::query("DELETE FROM preset_entries WHERE preset_id = ?")
            .bind(preset_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO preset_entries (preset_id, mod_id, active_variant_id)
             SELECT ?, id, active_variant_id FROM mods WHERE game_code = ? AND enabled = 1",
        )
        .bind(preset_id)
        .bind(game.as_str())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn save_preset(&self, game: GameCode, name: &str) -> Result<Preset> {
        self.ensure_no_pending_enabled_transition().await?;
        self.ensure_no_unknown_enabled_state().await?;
        let name = normalize_preset_name(name)?;
        let mut tx = self.pool.begin().await?;
        let id = Ulid::new().to_string();
        let created_at = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO presets (id, game_code, name, created_at) VALUES (?, ?, ?, ?)")
            .bind(&id)
            .bind(game.as_str())
            .bind(&name)
            .bind(&created_at)
            .execute(&mut *tx)
            .await
            .map_err(|error| {
                if error
                    .as_database_error()
                    .is_some_and(|error| error.is_unique_violation())
                {
                    Error::PresetNameTaken {
                        name: name.to_owned(),
                    }
                } else {
                    Error::Database(error)
                }
            })?;
        let captured = sqlx::query(
            "INSERT INTO preset_entries (preset_id, mod_id, active_variant_id)
             SELECT ?, id, active_variant_id FROM mods WHERE game_code = ? AND enabled = 1",
        )
        .bind(&id)
        .bind(game.as_str())
        .execute(&mut *tx)
        .await?;
        let mod_count = captured.rows_affected() as i64;
        tx.commit().await?;
        Ok(Preset {
            id,
            game,
            name: name.to_owned(),
            created_at,
            mod_count,
        })
    }

    pub async fn list_presets(&self, game: GameCode) -> Result<Vec<Preset>> {
        Self::list_presets_with(game, &self.pool).await
    }

    pub(super) async fn require_preset<'e>(
        game: GameCode,
        preset_id: &str,
        executor: impl Executor<'e, Database = Sqlite>,
    ) -> Result<Preset> {
        Self::list_presets_with(game, executor)
            .await?
            .into_iter()
            .find(|preset| preset.id == preset_id)
            .ok_or(Error::PresetNotFound)
    }

    pub(super) async fn list_presets_with<'e>(
        game: GameCode,
        executor: impl Executor<'e, Database = Sqlite>,
    ) -> Result<Vec<Preset>> {
        let rows = sqlx::query(
            "SELECT p.id, p.name, p.created_at, COUNT(e.mod_id) AS mod_count
             FROM presets p LEFT JOIN preset_entries e ON e.preset_id = p.id
             WHERE p.game_code = ?
             GROUP BY p.id ORDER BY p.name, p.id",
        )
        .bind(game.as_str())
        .fetch_all(executor)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(Preset {
                    id: row.try_get("id")?,
                    game,
                    name: row.try_get("name")?,
                    created_at: row.try_get("created_at")?,
                    mod_count: row.try_get("mod_count")?,
                })
            })
            .collect()
    }
}
