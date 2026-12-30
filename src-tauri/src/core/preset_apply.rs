//! Apply complete per-Game snapshots through the existing per-Mod actions.
use serde::Serialize;
use sqlx::{Executor, Row, Sqlite, SqliteConnection};
use std::collections::BTreeMap;

use super::{conflicts::ConflictReport, presets::Preset, Core, Error, GameCode, Mod, Result};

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

impl Core {
    async fn require_preset<'e>(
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

    // Shared recorded target decisions for desktop application and preview.
    async fn preset_plan(
        game: GameCode,
        preset_id: &str,
        connection: &mut SqliteConnection,
    ) -> Result<Vec<PresetPlanEntry>> {
        let mut entries: BTreeMap<String, Option<String>> = sqlx::query(
            "SELECT mod_id, active_variant_id FROM preset_entries WHERE preset_id = ? ORDER BY mod_id",
        )
        .bind(preset_id)
        .fetch_all(&mut *connection)
        .await?
        .into_iter()
        .map(|row| Ok((row.try_get("mod_id")?, row.try_get("active_variant_id")?)))
        .collect::<Result<_>>()?;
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
        let preset = Self::require_preset(game, preset_id, &mut *transaction).await?;
        // The desktop's session preflight prunes claims and checks processes.
        // Preview must preserve every claim and refuse recorded uncertainty.
        let recorded_session: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM active_session)
                 OR EXISTS(SELECT 1 FROM session_launch_claims)",
        )
        .fetch_one(&mut *transaction)
        .await?;
        if recorded_session {
            return Err(Error::PresetPreviewRefused(
                "A Game Session or launch is recorded. End the session or resolve the interrupted launch in GMM before previewing a preset.".into(),
            ));
        }
        Self::ensure_no_pending_enabled_transition_with(&mut transaction).await?;
        Self::ensure_no_unknown_enabled_state_with(&mut transaction).await?;
        // Loading reinstall witnesses can canonicalize their recorded paths.
        // Refuse any such row in the same read snapshot before the shared
        // Library listing encounters it.
        let recorded_reinstall: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM reinstall_swaps)")
                .fetch_one(&mut *transaction)
                .await?;
        if recorded_reinstall {
            return Err(Error::PresetPreviewRefused(
                "A Library reinstall needs attention. Resolve it in GMM before previewing a preset.".into(),
            ));
        }
        super::install_path_change::ensure_no_pending_change_for_game(&mut transaction, game)
            .await?;
        if Self::game_install_path_with(game, &mut *transaction)
            .await?
            .is_none()
        {
            return Err(Error::PresetGamePathMissing);
        }
        let plan = Self::preset_plan(game, preset_id, &mut transaction).await?;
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
            let current = Self::active_variant_id_with(&item.mod_id, &mut *transaction).await?;
            if let Some(id) = current.as_deref() {
                if !Self::preset_variant_exists(&item.mod_id, id, &mut *transaction).await? {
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
                    && !Self::preset_variant_exists(&item.mod_id, id, &mut *transaction).await?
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
        transaction.commit().await?;
        Ok(PresetPreview {
            game,
            preset_id: preset.id,
            preview_only: true,
            recorded_state_only: true,
            deployment_checked: false,
            mods,
        })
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
        let desired = match selection.as_ref() {
            Some(variant) => {
                if let Some(id) = variant {
                    match Self::preset_variant_exists(&item.mod_id, id, &self.pool).await {
                        Ok(false) => {
                            return PresetApplyOutcome::Failed { reason: format!("{} could not be applied because its recorded Variant is gone. Save a new preset with a valid Variant.", item.name) };
                        }
                        Err(_) => return PresetApplyOutcome::Failed { reason: format!("{} could not be read. Its preset change was not started. Try again.", item.name) },
                        _ => {}
                    }
                }
                variant.as_deref()
            }
            None => None,
        };
        let change = async {
            if selection.is_some() {
                // Trust the recorded state; filesystem drift belongs to audit_library.
                if enabled && self.active_variant_id(&item.mod_id).await?.as_deref() == desired {
                    return Ok(true);
                }
                // Select while disabled, so an interrupted selection cannot leave
                // an enabled Mod between its stored and deployed appearances.
                self.set_enabled(&item.mod_id, false, mods_dir).await?;
                self.set_active_variant(&item.mod_id, desired, mods_dir)
                    .await?;
                self.set_enabled(&item.mod_id, true, mods_dir).await?;
            } else {
                self.set_enabled(&item.mod_id, false, mods_dir).await?;
            }
            Ok(false)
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
