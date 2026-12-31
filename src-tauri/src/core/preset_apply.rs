//! Apply complete per-Game snapshots through the existing per-Mod actions.
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Executor, Row, Sqlite, SqliteConnection};
use std::path::{Path, PathBuf};

use super::{
    conflicts::ConflictReport, instance_lock, presets::Preset, variants::Variant, Core, Error,
    GameCode, Mod, Result,
};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum PresetApplyOutcome {
    Applied { reason: String },
    Skipped { reason: String },
    Failed { reason: String },
    Unknown { reason: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetApplyMod {
    pub mod_id: String,
    pub name: String,
    pub target_enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetApplyResult {
    #[serde(flatten)]
    pub item: PresetApplyMod,
    #[serde(flatten)]
    pub outcome: PresetApplyOutcome,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "phase", rename_all = "camelCase")]
pub enum PresetApplyProgress {
    Started { mods: Vec<PresetApplyMod> },
    Applying { item: PresetApplyMod },
    Completed { result: PresetApplyResult },
    CheckingConflicts,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetApplyReport {
    pub results: Vec<PresetApplyResult>,
    pub conflicts: Option<ConflictReport>,
    pub conflict_error: Option<String>,
}

struct PresetPlanEntry {
    item: PresetApplyMod,
    row: Option<Mod>,
    // Outer Option is membership; inner Option is the captured selection.
    selection: Option<Option<String>>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecordedPresetModState {
    pub enabled: bool,
    pub active_variant_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetPreviewMod {
    pub mod_id: String,
    pub before: RecordedPresetModState,
    pub after: RecordedPresetModState,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetPreview {
    pub game: GameCode,
    pub preset_id: String,
    pub preview_only: bool,
    pub recorded_state_only: bool,
    pub deployment_checked: bool,
    pub mods: Vec<PresetPreviewMod>,
}

/// The desktop's ordered per-Mod actions, based solely on recorded state.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(
    tag = "step",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PresetApplyStep {
    SetEnabled { enabled: bool },
    SetActiveVariant { active_variant_id: Option<String> },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetApplyReviewMod {
    #[serde(flatten)]
    pub state: PresetPreviewMod,
    pub name: String,
    pub library_path: PathBuf,
    pub junction_dir_name: String,
    pub variants: Vec<Variant>,
    pub steps: Vec<PresetApplyStep>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetApplyReview {
    pub database: PathBuf,
    pub preset: Preset,
    pub install_path: PathBuf,
    pub preview_only: bool,
    pub recorded_state_only: bool,
    pub deployment_checked: bool,
    pub mods: Vec<PresetApplyReviewMod>,
    pub review_sha256: String,
}

// Outer Option is membership; inner Option is the captured selection. Preserve
// the desktop's disable call for absent members, even when recorded disabled.
fn preset_apply_steps(
    enabled: bool,
    current: Option<&str>,
    selection: Option<Option<&str>>,
) -> Vec<PresetApplyStep> {
    use PresetApplyStep::{SetActiveVariant, SetEnabled};
    match selection {
        Some(desired) if enabled && current == desired => Vec::new(),
        Some(desired) => vec![
            SetEnabled { enabled: false },
            SetActiveVariant {
                active_variant_id: desired.map(str::to_owned),
            },
            SetEnabled { enabled: true },
        ],
        None => vec![SetEnabled { enabled: false }],
    }
}

impl Core {
    // Shared recorded target decisions for desktop application and preview.
    async fn preset_plan(
        game: GameCode,
        preset_id: &str,
        connection: &mut SqliteConnection,
    ) -> Result<Vec<PresetPlanEntry>> {
        let mut entries = Self::preset_entries_with(preset_id, connection).await?;
        let library = Self::list_mods_with(game, connection).await?;
        let mut plan = Vec::new();
        for row in library {
            let selection = entries.remove(&row.id);
            let item = PresetApplyMod {
                mod_id: row.id.clone(),
                name: row.name.clone(),
                target_enabled: selection.is_some(),
            };
            plan.push(PresetPlanEntry {
                item,
                row: Some(row),
                selection,
            });
        }
        for (id, selection) in entries {
            // A deleted Mod has no retained name in the identity-only snapshot.
            let name: Option<String> = sqlx::query_scalar("SELECT name FROM mods WHERE id = ?")
                .bind(&id)
                .fetch_optional(&mut *connection)
                .await?;
            plan.push(PresetPlanEntry {
                item: PresetApplyMod {
                    name: name.unwrap_or_else(|| format!("Mod with recorded identifier {id}")),
                    mod_id: id,
                    target_enabled: true,
                },
                row: None,
                selection: Some(selection),
            });
        }
        Ok(plan)
    }

    async fn preset_variant_exists<'e>(
        mod_id: &str,
        id: &str,
        executor: impl Executor<'e, Database = Sqlite>,
    ) -> Result<bool> {
        Ok(Self::list_variants_with(mod_id, executor)
            .await?
            .iter()
            .any(|variant| variant.id == id))
    }

    /// Preview only the recorded target states in a single read transaction.
    /// No process or filesystem observation, deployment check, or apply authority.
    pub async fn preview_preset(&self, game: GameCode, preset_id: &str) -> Result<PresetPreview> {
        let mut transaction = self.pool.begin().await?;
        let (_, _, preview) = Self::preview_preset_with(game, preset_id, &mut transaction).await?;
        transaction.commit().await?;
        Ok(preview)
    }

    async fn preview_preset_with(
        game: GameCode,
        preset_id: &str,
        connection: &mut SqliteConnection,
    ) -> Result<(Preset, PathBuf, PresetPreview)> {
        let preset = Self::require_preset(game, preset_id, &mut *connection).await?;
        // The desktop's session preflight prunes claims and checks processes.
        // Preview must preserve every claim and refuse recorded uncertainty.
        let recorded_session: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM active_session)
                 OR EXISTS(SELECT 1 FROM session_launch_claims)",
        )
        .fetch_one(&mut *connection)
        .await?;
        if recorded_session {
            return Err(Error::PresetPreviewRefused(
                "A Game Session or launch is recorded. End the session or resolve the interrupted launch in GMM before previewing a preset.".into(),
            ));
        }
        Self::ensure_no_pending_enabled_transition_with(connection).await?;
        Self::ensure_no_unknown_enabled_state_with(connection).await?;
        // Loading reinstall witnesses can canonicalize their recorded paths.
        // Refuse any such row in the same read snapshot before the shared
        // Library listing encounters it.
        if super::library_mutation::has_recorded_reinstall(connection).await? {
            return Err(Error::PresetPreviewRefused(
                "A Library reinstall needs attention. Resolve it in GMM before previewing a preset.".into(),
            ));
        }
        super::install_path_change::ensure_no_pending_change_for_game(connection, game).await?;
        let install_path = Self::game_install_path_with(game, &mut *connection)
            .await?
            .ok_or(Error::PresetGamePathMissing)?;
        let plan = Self::preset_plan(game, preset_id, connection).await?;
        let mut mods = Vec::with_capacity(plan.len());
        for PresetPlanEntry {
            item,
            row,
            selection,
        } in plan
        {
            let row = row.ok_or_else(|| {
                Error::PresetPreviewRefused(format!(
                    "Mod {} is no longer in this Game's Library. Save a new preset with valid Mod IDs.",
                    item.mod_id
                ))
            })?;
            if row.reinstall_recovery.is_some() || row.enabled_transition_recovery.is_some() {
                return Err(Error::PresetPreviewRefused(format!(
                    "Mod {} needs recovery. Resolve its recovery in GMM before previewing a preset.",
                    item.mod_id
                )));
            }
            let current = Self::active_variant_id_with(&item.mod_id, &mut *connection).await?;
            if let Some(id) = current.as_deref() {
                if !Self::preset_variant_exists(&item.mod_id, id, &mut *connection).await? {
                    return Err(Error::InvalidActiveVariant {
                        mod_id: item.mod_id,
                        mod_name: item.name,
                        variant_id: id.to_owned(),
                    });
                }
            }
            // The shared plan's absent membership disables without changing
            // the recorded selection. Captured NULL explicitly clears it.
            let desired = selection.unwrap_or_else(|| current.clone());
            if let Some(id) = desired.as_deref() {
                if current.as_deref() != Some(id)
                    && !Self::preset_variant_exists(&item.mod_id, id, &mut *connection).await?
                {
                    return Err(Error::PresetPreviewRefused(format!(
                        "Mod {} has a missing or incompatible captured Variant. Save a new preset with a valid Variant.",
                        item.mod_id
                    )));
                }
            }
            mods.push(PresetPreviewMod {
                mod_id: item.mod_id,
                before: RecordedPresetModState {
                    enabled: row.enabled,
                    active_variant_id: current,
                },
                after: RecordedPresetModState {
                    enabled: item.target_enabled,
                    active_variant_id: desired,
                },
            });
        }
        mods.sort_by(|a, b| a.mod_id.cmp(&b.mod_id));
        let preview = PresetPreview {
            game,
            preset_id: preset.id.clone(),
            preview_only: true,
            recorded_state_only: true,
            deployment_checked: false,
            mods,
        };
        Ok((preset, install_path, preview))
    }

    /// Review an existing saved Preset under the existing instance fence and a
    /// single read-only SQLite snapshot. Mods are sorted by ID for review; steps
    /// describe the desktop's actions within each Mod. An expected review pin
    /// only checks that the recorded inputs are still the same during this read.
    /// Windows directory identities/Junctions and a writer-fenced recheck are
    /// required before apply.
    pub async fn review_existing_preset_apply(
        data_dir: &Path,
        game: GameCode,
        preset_id: &str,
        expected_review_sha256: Option<&str>,
    ) -> Result<PresetApplyReview> {
        let _lock = instance_lock::acquire_existing(data_dir)
            .map_err(|error| Error::PresetPreviewRefused(error.to_string()))?;
        let db_path = data_dir.join("gmm.db");
        let (database, identity) = Self::preset_database_identity(&db_path)?;
        let pool = Self::existing_inspection_pool(&database).await?;
        let result = async {
            let mut transaction = pool.begin().await?;
            let (preset, install_path, preview) =
                Self::preview_preset_with(game, preset_id, &mut transaction).await?;
            let mut mods = Vec::with_capacity(preview.mods.len());
            for state in preview.mods {
                let row = sqlx::query(
                    "SELECT name, library_path, junction_dir_name FROM mods WHERE id = ?",
                )
                .bind(&state.mod_id)
                .fetch_one(&mut *transaction)
                .await?;
                let mut variants =
                    Self::list_variants_with(&state.mod_id, &mut *transaction).await?;
                variants.sort_by(|a, b| a.id.cmp(&b.id));
                let steps = preset_apply_steps(
                    state.before.enabled,
                    state.before.active_variant_id.as_deref(),
                    state
                        .after
                        .enabled
                        .then_some(state.after.active_variant_id.as_deref()),
                );
                mods.push(PresetApplyReviewMod {
                    state,
                    name: row.try_get("name")?,
                    library_path: PathBuf::from(row.try_get::<String, _>("library_path")?),
                    junction_dir_name: row.try_get("junction_dir_name")?,
                    variants,
                    steps,
                });
            }
            // Validated membership and captured selections are represented by
            // every Mod's after state, including captured NULL and absent Mods.
            let reviewed = serde_json::to_vec(&(
                "gmm-preset-apply-review-v1",
                &database,
                &identity,
                &preset,
                &install_path,
                &mods,
            ))
            .map_err(|error| Error::Diagnostics(error.to_string()))?;
            let review_sha256 = hex::encode(Sha256::digest(reviewed));
            if Self::preset_database_identity(&db_path)? != (database.clone(), identity)
                || expected_review_sha256
                    .is_some_and(|expected| !review_sha256.eq_ignore_ascii_case(expected))
            {
                return Err(Error::PresetPreviewRefused(
                    "Preset apply review is no longer current. Review the saved Preset again."
                        .into(),
                ));
            }
            transaction.commit().await?;
            Ok(PresetApplyReview {
                database,
                preset,
                install_path,
                preview_only: true,
                recorded_state_only: true,
                deployment_checked: false,
                mods,
                review_sha256,
            })
        }
        .await;
        pool.close().await;
        result
    }

    pub async fn apply_preset(
        &self,
        game: GameCode,
        preset_id: &str,
        mut progress: impl FnMut(PresetApplyProgress),
    ) -> Result<PresetApplyReport> {
        Self::require_preset(game, preset_id, &self.pool).await?;
        self.ensure_no_active_session().await?;
        self.ensure_no_pending_enabled_transition().await?;
        let install = self
            .game_install_path(game)
            .await?
            .ok_or(Error::PresetGamePathMissing)?;
        let mods_dir = install.join("Mods");
        let metadata = super::filesystem::metadata_if_exists(&mods_dir)
            .map_err(|source| Error::Io {
                path: mods_dir.clone(),
                source,
            })?
            .ok_or(Error::PresetGamePathMissing)?;
        if !metadata.is_dir() {
            return Err(Error::PresetModsPathNotDirectory);
        }
        let plan = {
            let mut connection = self.pool.acquire().await?;
            Self::preset_plan(game, preset_id, &mut connection).await?
        };
        progress(PresetApplyProgress::Started {
            mods: plan.iter().map(|entry| entry.item.clone()).collect(),
        });
        let mut results = Vec::with_capacity(plan.len());
        for PresetPlanEntry {
            item,
            row,
            selection,
        } in plan
        {
            let outcome = match row {
                None => PresetApplyOutcome::Skipped { reason: format!("{} was skipped because it is no longer in this Game's Library.", item.name) },
                Some(row) if row.reinstall_recovery.is_some() || row.enabled_transition_recovery.is_some() =>
                    PresetApplyOutcome::Skipped { reason: format!("{} needs recovery. Recover it in the Library before applying a preset.", item.name) },
                Some(row) => {
                    progress(PresetApplyProgress::Applying { item: item.clone() });
                    self.apply_preset_mod(&item, row.enabled, selection, &mods_dir).await
                }
            };
            let result = PresetApplyResult { item, outcome };
            progress(PresetApplyProgress::Completed {
                result: result.clone(),
            });
            results.push(result);
        }
        progress(PresetApplyProgress::CheckingConflicts);
        let (conflicts, conflict_error) = match self.detect_conflicts(game).await {
            Ok(report) => {
                let unverified = !report.omitted.is_empty() || results.iter().any(|result| matches!(result.outcome, PresetApplyOutcome::Unknown { .. }));
                (Some(report), unverified.then(|| "The full Conflict reading is unverified because Mods were omitted or a Mod's final state is unknown. Review the affected Mods in the Library.".to_string()))
            }
            Err(_) => (None, Some("The Conflict scan could not finish. Review the Library and check Conflicts again.".to_string())),
        };
        Ok(PresetApplyReport {
            results,
            conflicts,
            conflict_error,
        })
    }

    async fn apply_preset_mod(
        &self,
        item: &PresetApplyMod,
        enabled: bool,
        selection: Option<Option<String>>,
        mods_dir: &std::path::Path,
    ) -> PresetApplyOutcome {
        if let Some(Some(id)) = selection.as_ref() {
            match Self::preset_variant_exists(&item.mod_id, id, &self.pool).await {
                Ok(false) => {
                    return PresetApplyOutcome::Failed { reason: format!("{} could not be applied because its recorded Variant is gone. Save a new preset with a valid Variant.", item.name) };
                }
                Err(_) => {
                    return PresetApplyOutcome::Failed {
                        reason: format!(
                            "{} could not be read. Its preset change was not started. Try again.",
                            item.name
                        ),
                    }
                }
                _ => {}
            }
        }
        let change = async {
            // Preserve the desktop's existing recorded-state decision and defer
            // filesystem checks to the guarded per-Mod actions.
            let current = if enabled && selection.is_some() {
                self.active_variant_id(&item.mod_id).await?
            } else {
                None
            };
            let steps = preset_apply_steps(
                enabled,
                current.as_deref(),
                selection.as_ref().map(|variant| variant.as_deref()),
            );
            let already_matched = steps.is_empty();
            for step in steps {
                match step {
                    PresetApplyStep::SetEnabled { enabled } => {
                        self.set_enabled(&item.mod_id, enabled, mods_dir).await?;
                    }
                    PresetApplyStep::SetActiveVariant { active_variant_id } => {
                        self.set_active_variant(
                            &item.mod_id,
                            active_variant_id.as_deref(),
                            mods_dir,
                        )
                        .await?;
                    }
                }
            }
            Ok(already_matched)
        }
        .await;
        match change {
            Ok(already_matched) => PresetApplyOutcome::Applied { reason: if already_matched {
                format!("{} already matched the preset; no change was needed.", item.name)
            } else if item.target_enabled {
                format!("{} is enabled with its recorded Variant selection.", item.name)
            } else {
                format!("{} is disabled because it is not in this preset, including Mods added after it was saved.", item.name)
            } },
            Err(Error::ReinstallRecoveryQuarantined { .. } | Error::EnabledTransitionPending { .. }) => PresetApplyOutcome::Skipped { reason: format!("{} could not continue because Library recovery is pending. Check the Library for the Mod that needs recovery; it may be a different Mod. Complete that recovery, then retry.", item.name) },
            Err(Error::SessionActive { .. } | Error::SessionLaunchInProgress { .. } | Error::SessionLaunchInterrupted { .. }) => PresetApplyOutcome::Failed { reason: format!("{} could not finish because a Game Session or launch now blocks Library changes. End it, then retry the preset.", item.name) },
            // The shared actions may have committed an intermediate state before
            // returning an error. Never infer success or rollback from that error.
            Err(_) => PresetApplyOutcome::Unknown { reason: format!("GMM could not confirm the final state of {}. Check its state in the Library, then retry the preset.", item.name) },
        }
    }
}
