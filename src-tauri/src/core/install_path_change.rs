//! Prepare new deployment while the saved installation is still authoritative.
//! Commit the new path and old-link cleanup witness together. Before that
//! commit, a different selection cancels only positively identified creations.
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection};

use super::{
    filesystem, junction,
    library_audit::is_link_or_reparse_point,
    library_identity::IdentifiedDirectory,
    library_mutation::{self, LibraryMutation, LibraryMutationFence},
    settings, volume, Core, Error, GameCode, Result,
};

const JOURNAL_KEY: &str = "game.install_path_change";
const CLEANUP_KEY: &str = "game.install_path_cleanup";

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    #[default]
    Preparing,
    Cancelling,
    Cleaning,
}

#[derive(Serialize, Deserialize)]
struct Change {
    game: GameCode,
    old_path: Option<PathBuf>,
    new_path: PathBuf,
    old_mods: Option<Directory>,
    new_mods: Option<Directory>,
    links: Vec<Link>,
    #[serde(default)]
    phase: Phase,
    #[serde(default)]
    next_link: usize,
}

#[derive(Serialize, Deserialize)]
struct Directory {
    path: PathBuf,
    identity: String,
    // Canonical spelling of the directory itself. Retain the configured
    // spelling as well, so a changed Mods alias cannot redirect a write.
    #[serde(default)]
    resolved: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct Link {
    mod_id: String,
    name: String,
    target: Directory,
    enabled: bool,
    old_identity: Option<String>,
    #[serde(default)]
    created_identity: Option<String>,
}

fn io_at(path: &Path, source: io::Error) -> Error {
    Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn refusal(path: &Path, reason: impl Into<String>) -> Error {
    Error::GameInstallPathChange {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

/// Identify the effective directory, including a supported Mods alias. The
/// canonical endpoint must itself be an ordinary directory. A missing target
/// is distinguished from I/O uncertainty; callers creating a parent also
/// check that the original name is absent, rather than a dangling alias.
fn effective_directory(path: &Path) -> Result<Option<Directory>> {
    let resolved = match fs::canonicalize(path) {
        Ok(resolved) => resolved,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_at(path, error)),
    };
    let metadata = fs::symlink_metadata(&resolved).map_err(|e| io_at(&resolved, e))?;
    if !metadata.is_dir() || is_link_or_reparse_point(&metadata) {
        return Err(refusal(
            path,
            "the effective deployment endpoint is not an ordinary directory",
        ));
    }
    let directory = IdentifiedDirectory::open(&resolved).map_err(|e| io_at(&resolved, e))?;
    Ok(Some(Directory {
        path: path.to_path_buf(),
        identity: directory.identity().durable_key(),
        resolved: Some(resolved),
    }))
}

impl Directory {
    fn physical_path(&self) -> &Path {
        self.resolved.as_deref().unwrap_or(&self.path)
    }

    fn matches(&self) -> Result<bool> {
        Ok(effective_directory(&self.path)?.is_some_and(|current| {
            current.identity == self.identity
                && self
                    .resolved
                    .as_ref()
                    .is_none_or(|path| current.resolved.as_ref() == Some(path))
        }))
    }

    /// Cancellation may remove an entry that this operation created in the
    /// original physical directory, without following a retargeted alias.
    fn physical_matches(&self) -> Result<bool> {
        Ok(
            effective_directory(self.physical_path())?.is_some_and(|current| {
                current.identity == self.identity
                    && self
                        .resolved
                        .as_ref()
                        .is_none_or(|path| current.resolved.as_ref() == Some(path))
            }),
        )
    }

    fn verify(&self) -> Result<()> {
        if self.matches()? {
            Ok(())
        } else {
            Err(refusal(
                &self.path,
                "the recorded directory disappeared or changed identity",
            ))
        }
    }
}

/// The transfer can make progress on other Mods when a particular Library
/// endpoint cannot be positively identified. No link for it is withdrawn.
fn available_target(path: &Path) -> Option<Directory> {
    match effective_directory(path) {
        Ok(directory) => directory,
        Err(error) => {
            tracing::warn!(%error, "Mod target is unavailable; preserving its record and links");
            None
        }
    }
}

fn target_matches(target: &Directory) -> bool {
    match target.matches() {
        Ok(matches) => matches,
        Err(error) => {
            tracing::warn!(%error, "recorded target cannot be verified; preserving its links");
            false
        }
    }
}

fn validate_name(name: &str) -> Result<()> {
    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
        || name.contains(['/', '\\', ':'])
    {
        return Err(refusal(Path::new(name), "invalid recorded deployment name"));
    }
    Ok(())
}

/// Name ownership is established by the Mod row and the selected endpoint.
/// Capture the independently verified target and exact link entry identity.
fn matching_link_identity(path: &Path, target: &Path) -> Result<Option<String>> {
    let Some(metadata) =
        filesystem::symlink_metadata_if_exists(path).map_err(|e| io_at(path, e))?
    else {
        return Ok(None);
    };
    if !is_link_or_reparse_point(&metadata) {
        return Ok(None);
    }
    let actual = fs::read_link(path).map_err(|e| io_at(path, e))?;
    let actual = if actual.is_absolute() {
        actual
    } else {
        path.parent().expect("deployment has a parent").join(actual)
    };
    if !super::same_path(&actual, target) {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Some(format!(
            "{:016x}:{:016x}",
            metadata.dev(),
            metadata.ino()
        )))
    }
    #[cfg(not(unix))]
    {
        let entry = IdentifiedDirectory::open(path).map_err(|e| io_at(path, e))?;
        Ok(Some(entry.identity().durable_key()))
    }
}

fn require_available(link: &Path, target: &Path) -> Result<()> {
    if super::link_exists(link)? && matching_link_identity(link, target)?.is_none() {
        return Err(refusal(link, "deployment is obstructed by an existing entry. Move it aside and retry the installation path"));
    }
    Ok(())
}

fn journal_key(game: GameCode) -> String {
    format!("{JOURNAL_KEY}.{}", game.as_str())
}

fn decode(value: &str) -> Result<Change> {
    serde_json::from_str(value).map_err(|e| {
        refusal(
            Path::new(""),
            format!("invalid saved installation change: {e}"),
        )
    })
}

async fn read_change(connection: &mut SqliteConnection, game: GameCode) -> Result<Option<Change>> {
    if let Some(value) = settings::get(&mut *connection, &journal_key(game)).await? {
        let change = decode(&value)?;
        if change.game != game {
            return Err(refusal(
                &change.new_path,
                "the saved installation change belongs to another game",
            ));
        }
        return Ok(Some(change));
    }
    // Accept the previous single-slot format. No migration or assumed target
    // identity is required; older records did not identify new creations.
    if let Some(value) = settings::get(connection, JOURNAL_KEY).await? {
        let change = decode(&value)?;
        if change.game == game {
            return Ok(Some(change));
        }
    }
    Ok(None)
}

async fn write_change(connection: &mut SqliteConnection, change: &Change) -> Result<()> {
    let encoded =
        serde_json::to_string(change).map_err(|e| refusal(&change.new_path, e.to_string()))?;
    settings::put(&mut *connection, &journal_key(change.game), Some(&encoded)).await?;
    clear_legacy(connection, change.game).await
}

async fn clear_legacy(connection: &mut SqliteConnection, game: GameCode) -> Result<()> {
    if let Some(value) = settings::get(&mut *connection, JOURNAL_KEY).await? {
        if decode(&value)?.game == game {
            settings::put(connection, JOURNAL_KEY, None).await?;
        }
    }
    Ok(())
}

async fn clear_change(connection: &mut SqliteConnection, game: GameCode) -> Result<()> {
    settings::put(&mut *connection, &journal_key(game), None).await?;
    clear_legacy(connection, game).await
}

fn cleanup_prefix(game: GameCode) -> String {
    format!("{CLEANUP_KEY}.{}.", game.as_str())
}

async fn deferred_records(
    connection: &mut SqliteConnection,
    game: GameCode,
) -> Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT key, value FROM settings WHERE key GLOB ? AND value IS NOT NULL ORDER BY key",
    )
    .bind(format!("{}*", cleanup_prefix(game)))
    .fetch_all(connection)
    .await?)
}

/// The authority commit creates a separate, non-blocking record of old entry
/// ownership. Do not read or merge other cleanup records to append this one.
async fn defer_cleanup(connection: &mut SqliteConnection, change: &Change) -> Result<()> {
    if change.old_mods.is_some() && change.links.iter().any(|link| link.old_identity.is_some()) {
        let value = serde_json::to_string(change)
            .map_err(|error| refusal(&change.new_path, error.to_string()))?;
        let key = format!("{}{}", cleanup_prefix(change.game), ulid::Ulid::new());
        settings::put(&mut *connection, &key, Some(&value)).await?;
    }
    clear_change(connection, change.game).await
}

fn pending_error(change: &Change) -> Error {
    refusal(&change.new_path, format!("{} has an unfinished installation change. Resolve the obstruction, then retry in Settings or restart GMM", change.game.profile().display_name))
}

pub(super) async fn ensure_no_pending_change_for_game(
    connection: &mut SqliteConnection,
    game: GameCode,
) -> Result<()> {
    if let Some(change) = read_change(connection, game).await? {
        if change.phase != Phase::Cleaning {
            return Err(pending_error(&change));
        }
    }
    Ok(())
}

/// Cancellation never changes authority, and the existing launch claim
/// excludes its filesystem cleanup while the original Game is running.
pub(super) async fn ensure_launch_available(
    connection: &mut SqliteConnection,
    game: GameCode,
) -> Result<()> {
    if let Some(change) = read_change(connection, game).await? {
        if change.phase != Phase::Cleaning
            && (change.phase != Phase::Cancelling
                || saved_path(connection, game).await? != change.old_path)
        {
            return Err(pending_error(&change));
        }
    }
    Ok(())
}

/// Shared Library mutations can invalidate the targets of a prepared switch,
/// even when there are aliases across game-specific Library roots.
pub(super) async fn ensure_no_pending_change(connection: &mut SqliteConnection) -> Result<()> {
    for profile in GameCode::ported() {
        if let Some(change) = read_change(connection, profile.code).await? {
            if change.phase != Phase::Cleaning {
                return Err(pending_error(&change));
            }
        }
    }
    Ok(())
}

/// A caller may have looked up the install path before the switch acquired
/// its fence. Recheck the game and endpoint at the deployment writer claim.
pub(super) async fn deployment_dir_is_current(
    connection: &mut SqliteConnection,
    mod_id: &str,
    mods_dir: &Path,
) -> Result<bool> {
    let row = sqlx::query("SELECT games.install_path, games.code FROM games JOIN mods ON mods.game_code = games.code WHERE mods.id = ?")
        .bind(mod_id).fetch_one(&mut *connection).await?;
    let game = row.try_get::<String, _>("code")?.parse::<GameCode>()?;
    ensure_no_pending_change_for_game(connection, game).await?;
    let saved: Option<String> = row.try_get("install_path")?;
    Ok(saved.is_none_or(|path| super::same_path(&PathBuf::from(path).join("Mods"), mods_dir)))
}

pub(super) async fn require_current_deployment_dir(
    connection: &mut SqliteConnection,
    mod_id: &str,
    mods_dir: &Path,
) -> Result<()> {
    if !deployment_dir_is_current(connection, mod_id, mods_dir).await? {
        return Err(refusal(
            mods_dir,
            "the configured installation changed. Refresh and retry the Mod operation",
        ));
    }
    Ok(())
}

async fn saved_path(connection: &mut SqliteConnection, game: GameCode) -> Result<Option<PathBuf>> {
    let path: Option<String> = sqlx::query_scalar("SELECT install_path FROM games WHERE code = ?")
        .bind(game.as_str())
        .fetch_one(connection)
        .await?;
    Ok(path.map(PathBuf::from))
}

fn validate_install(game: GameCode, path: &Path) -> Result<()> {
    let profile = game.profile();
    if !match profile.validate {
        Some(validate) => validate(path)?,
        None => false,
    } {
        return Err(Error::InvalidGameInstallPath {
            path: path.to_path_buf(),
            game: profile.display_name,
            expected: profile.executable_candidates.join(" or "),
        });
    }
    Ok(())
}

impl Core {
    pub(super) async fn change_game_install_path(&self, game: GameCode, path: &Path) -> Result<()> {
        loop {
            let mut fence = self
                .begin_library_mutation(LibraryMutation::ChangeGameInstallPath)
                .await?;
            library_mutation::ensure_no_importer_evacuation_in(&mut fence.transaction, game)
                .await?;
            validate_install(game, path)?;
            if let Some(mut change) = read_change(&mut fence.transaction, game).await? {
                if change.phase == Phase::Cleaning {
                    defer_cleanup(&mut fence.transaction, &change).await?;
                    fence.commit().await?;
                    continue;
                }
                if change.phase == Phase::Preparing && !super::same_path(&change.new_path, path) {
                    change.phase = Phase::Cancelling;
                    write_change(&mut fence.transaction, &change).await?;
                    fence.commit().await?;
                    continue;
                }
                if change.phase == Phase::Cancelling {
                    cancel_preparing(&mut fence, &change).await?;
                    fence.commit().await?;
                    continue;
                }
                let same_request = super::same_path(&change.new_path, path);
                fence.commit().await?;
                self.finish_install_path_change(game, Some(&change.new_path))
                    .await?;
                if same_request {
                    return Ok(());
                }
                continue;
            }
            let old_path = saved_path(&mut fence.transaction, game).await?;
            if old_path
                .as_ref()
                .is_some_and(|old| super::same_path(old, path))
            {
                // Re-detection or an alternate spelling of the same Game is
                // a save, not a rebuild of its existing deployment.
                return self.save_path_and_retry_cleanup(fence, game, path).await;
            }
            let mut change = Change {
                game,
                old_path,
                new_path: path.to_path_buf(),
                old_mods: None,
                new_mods: None,
                links: Vec::new(),
                phase: Phase::Preparing,
                next_link: 0,
            };
            let has_mods: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM mods WHERE game_code = ?)")
                    .bind(game.as_str())
                    .fetch_one(&mut *fence.transaction)
                    .await?;
            if !has_mods {
                return self.save_path_and_retry_cleanup(fence, game, path).await;
            }
            if let Some(old) = &change.old_path {
                let old_valid = match game.profile().validate {
                    Some(validate) => match validate(old) {
                        Ok(valid) => valid,
                        Err(error) => {
                            tracing::warn!(%error, "old installation cannot be inspected; preserving its entries");
                            false
                        }
                    },
                    None => false,
                };
                if old_valid {
                    match effective_directory(&old.join("Mods")) {
                        Ok(directory) => change.old_mods = directory,
                        Err(error) => {
                            tracing::warn!(%error, "old deployment endpoint could not be identified; preserving its entries")
                        }
                    }
                }
            }
            let new_mods = path.join("Mods");
            let new_endpoint = effective_directory(&new_mods);
            if let Ok(Some(new)) = &new_endpoint {
                if change
                    .old_mods
                    .as_ref()
                    .is_some_and(|old| old.identity == new.identity)
                {
                    return self.save_path_and_retry_cleanup(fence, game, path).await;
                }
            }
            self.plan_install_links(&mut fence, &mut change).await?;
            if change.links.is_empty() {
                return self.save_path_and_retry_cleanup(fence, game, path).await;
            }
            if change.links.iter().any(|link| link.enabled) {
                change.new_mods = new_endpoint?;
                if change.new_mods.is_none() {
                    if super::link_exists(&new_mods)? {
                        return Err(refusal(
                            &new_mods,
                            "the Mods alias has no available directory",
                        ));
                    }
                    fs::create_dir(&new_mods).map_err(|e| io_at(&new_mods, e))?;
                    change.new_mods = effective_directory(&new_mods)?;
                }
                let new = change
                    .new_mods
                    .as_ref()
                    .ok_or_else(|| refusal(&new_mods, "deployment directory disappeared"))?;
                for link in change.links.iter().filter(|link| link.enabled) {
                    require_available(&new.physical_path().join(&link.name), &link.target.path)?;
                    volume::require_ntfs_pair(new.physical_path(), &link.target.path)?;
                }
            }
            write_change(&mut fence.transaction, &change).await?;
            fence.commit().await?;
            return self.finish_install_path_change(game, Some(path)).await;
        }
    }

    async fn save_path_and_retry_cleanup(
        &self,
        mut fence: LibraryMutationFence,
        game: GameCode,
        path: &Path,
    ) -> Result<()> {
        persist_path(&mut fence, game, path).await?;
        fence.commit().await?;
        self.retry_deferred_cleanup(game).await;
        Ok(())
    }

    /// Read-only status for Settings. A record may represent a permission
    /// failure, an unverified endpoint or a prior interrupted cleanup. The
    /// warning does not assert the leftover still exists on disk.
    pub(super) async fn install_path_cleanup_warnings(
        &self,
        game: GameCode,
    ) -> Result<Vec<String>> {
        // The Settings path status stays read-only and does not inspect the
        // former installation on its async worker. The journal is evidence of
        // possible uncleared entries, not evidence they currently exist.
        let records: Vec<String> = sqlx::query_scalar("SELECT value FROM settings WHERE (key GLOB ? OR key = ? OR key = ?) AND value IS NOT NULL ORDER BY key")
            .bind(format!("{}*", cleanup_prefix(game)))
            .bind(journal_key(game))
            .bind(JOURNAL_KEY)
            .fetch_all(&self.pool).await?;
        let mut warnings = Vec::new();
        for encoded in records {
            match decode(&encoded) {
                Ok(change) if change.game == game && change.phase == Phase::Cleaning => {
                    if let Some(old) = change.old_mods { warnings.push(format!("Previous deployment may still contain GMM links at {}. GMM leaves unverified entries untouched. Restore access, then reselect your current installation or restart GMM to retry verified link cleanup.", old.physical_path().display())); }
                }
                Ok(_) => {}
                Err(_) => warnings.push("A previous deployment cleanup record could not be read. GMM preserved its entries; the saved installation can still be used.".to_string()),
            }
        }
        warnings.sort();
        warnings.dedup();
        Ok(warnings)
    }

    async fn retry_deferred_cleanup(&self, game: GameCode) {
        if let Err(error) = self.clean_deferred_deployments(game).await {
            tracing::warn!(game = %game.as_str(), %error, "previous installation link cleanup deferred; saved path remains authoritative");
        }
    }

    async fn clean_deferred_deployments(&self, game: GameCode) -> Result<()> {
        // Startup visits every game. With no cleanup record, taking a writer
        // claim would needlessly wait on an unrelated Library operation.
        // This read only decides whether to attempt cleanup; the writer fence
        // still reloads the journal and verifies ownership before any action.
        {
            let mut connection = self.pool.acquire().await?;
            if deferred_records(&mut connection, game).await?.is_empty() {
                return Ok(());
            }
        }
        let mut fence = self
            .begin_library_mutation(LibraryMutation::ChangeGameInstallPath)
            .await?;
        // A selection may have started while the previous authority commit
        // was releasing its fence. Never touch a prepared destination.
        if read_change(&mut fence.transaction, game).await?.is_some() {
            return fence.commit().await;
        }
        for (key, encoded) in deferred_records(&mut fence.transaction, game).await? {
            let change = match decode(&encoded) {
                Ok(change) if change.game == game && change.phase == Phase::Cleaning => change,
                _ => {
                    tracing::warn!(game = %game.as_str(), "unreadable previous installation cleanup record; preserving its entries");
                    continue;
                }
            };
            match cleanup_old(&mut fence, &change).await {
                Ok(()) => settings::put(&mut *fence.transaction, &key, None).await?,
                Err(error) => {
                    tracing::warn!(game = %game.as_str(), %error, "previous installation link cleanup deferred; saved path remains authoritative")
                }
            }
        }
        fence.commit().await
    }

    async fn plan_install_links(
        &self,
        fence: &mut LibraryMutationFence,
        change: &mut Change,
    ) -> Result<()> {
        let rows = sqlx::query("SELECT id, junction_dir_name, library_path, enabled FROM mods WHERE game_code = ? ORDER BY id")
            .bind(change.game.as_str()).fetch_all(&mut *fence.transaction).await?;
        let reinstalls =
            library_mutation::load_reinstall_swap_witnesses(&mut fence.transaction).await?;
        for row in rows {
            let id: String = row.try_get("id")?;
            let name: String = row.try_get("junction_dir_name")?;
            validate_name(&name)?;
            let enabled = row.try_get::<i64, _>("enabled")? != 0;
            if reinstalls.iter().any(|witness| witness.mod_id() == id)
                || library_mutation::enabled_state_is_unknown(&mut fence.transaction, &id).await?
            {
                return Err(refusal(&change.new_path, format!("resolve the outstanding recovery for Mod {id} before changing its installation")));
            }
            let library_path = PathBuf::from(row.try_get::<String, _>("library_path")?);
            if available_target(&library_path).is_none() {
                tracing::warn!(mod_id = id, path = ?library_path, "missing Mod Library; preserving its record during installation change");
                continue;
            }
            let target = self
                .junction_target_for(&id, &library_path, &mut *fence.transaction)
                .await?;
            let Some(target) = available_target(&target) else {
                tracing::warn!(mod_id = id, path = ?target, "missing Mod deployment target; preserving its record during installation change");
                continue;
            };
            if !filesystem::library_path_within(&target.path, &library_path)? {
                return Err(refusal(
                    &target.path,
                    "selected deployment target is outside its Mod Library",
                ));
            }
            let old_identity = match &change.old_mods {
                Some(old) => {
                    matching_link_identity(&old.physical_path().join(&name), &target.path)?
                }
                None => None,
            };
            if enabled || old_identity.is_some() {
                change.links.push(Link {
                    mod_id: id,
                    name,
                    target,
                    enabled,
                    old_identity,
                    created_identity: None,
                });
            }
        }
        Ok(())
    }

    pub(super) async fn recover_install_path_change(&self) -> Result<()> {
        for profile in GameCode::ported() {
            let mut connection = self.pool.acquire().await?;
            let pending = read_change(&mut connection, profile.code).await?.is_some();
            drop(connection);
            if pending {
                if let Err(error) = self.finish_install_path_change(profile.code, None).await {
                    tracing::warn!(game = %profile.code.as_str(), %error, "could not finish installation change; retry in Settings");
                }
            } else {
                self.retry_deferred_cleanup(profile.code).await;
            }
        }
        Ok(())
    }

    async fn finish_install_path_change(
        &self,
        game: GameCode,
        requested: Option<&Path>,
    ) -> Result<()> {
        let mut preparation_error = None;
        loop {
            let mut fence = self
                .begin_library_mutation(LibraryMutation::ChangeGameInstallPath)
                .await?;
            let Some(mut change) = read_change(&mut fence.transaction, game).await? else {
                if let Some(path) = requested {
                    if !saved_path(&mut fence.transaction, game)
                        .await?
                        .is_some_and(|saved| super::same_path(&saved, path))
                    {
                        return Err(refusal(
                            path,
                            "the installation selection was superseded; refresh and retry",
                        ));
                    }
                }
                return fence.commit().await;
            };
            if change.phase == Phase::Cleaning {
                defer_cleanup(&mut fence.transaction, &change).await?;
                fence.commit().await?;
                self.retry_deferred_cleanup(game).await;
                return Ok(());
            }
            if requested.is_some_and(|path| !super::same_path(path, &change.new_path)) {
                return Err(pending_error(&change));
            }
            library_mutation::ensure_no_importer_evacuation_in(&mut fence.transaction, game)
                .await?;
            if change.phase == Phase::Cancelling {
                if let Err(rollback) = cancel_preparing(&mut fence, &change).await {
                    return Err(refusal(
                        &change.new_path,
                        format!("could not cancel the prepared deployment: {rollback}"),
                    ));
                }
                fence.commit().await?;
                if let Some(error) = preparation_error {
                    return Err(error);
                }
                if requested.is_some() {
                    return Err(refusal(
                        &change.new_path,
                        "the prepared installation change was cancelled",
                    ));
                }
                return Ok(());
            }
            if saved_path(&mut fence.transaction, game).await? != change.old_path {
                return Err(refusal(
                    &change.new_path,
                    "the saved installation changed during recovery",
                ));
            }
            match self.prepare_next_link(&mut fence, &mut change).await {
                Ok(true) => {
                    // Commit each verified entry identity before preparing the
                    // next one. A crash in the create/record window never
                    // authorizes deletion of that unconfirmed entry.
                    write_change(&mut fence.transaction, &change).await?;
                    fence.commit().await?;
                }
                Ok(false) => {
                    // No old link has been withdrawn. The new path becomes
                    // authoritative together with the cleanup obligation.
                    persist_path(&mut fence, game, &change.new_path).await?;
                    change.phase = Phase::Cleaning;
                    defer_cleanup(&mut fence.transaction, &change).await?;
                    fence.commit().await?;
                    self.retry_deferred_cleanup(game).await;
                    return Ok(());
                }
                Err(error) => {
                    // No successful creation means a plain preflight or
                    // publication failure owns nothing at the destination.
                    // Otherwise persist cancellation before reversing links;
                    // a restart must not silently resume the rejected B.
                    if change
                        .links
                        .iter()
                        .all(|link| link.created_identity.is_none())
                    {
                        clear_change(&mut fence.transaction, game).await?;
                        fence.commit().await?;
                        return Err(error);
                    }
                    change.phase = Phase::Cancelling;
                    write_change(&mut fence.transaction, &change).await?;
                    fence.commit().await?;
                    preparation_error = Some(error);
                }
            }
        }
    }

    /// A missing/changed Mod is skipped, preserving its record and any old
    /// entry. Current healthy Mods still deploy. Only one new entry is
    /// created at a time so its exact identity can be journaled durably.
    async fn prepare_next_link(
        &self,
        fence: &mut LibraryMutationFence,
        change: &mut Change,
    ) -> Result<bool> {
        validate_install(change.game, &change.new_path)?;
        if let Some(new) = &change.new_mods {
            if new.path != change.new_path.join("Mods") {
                return Err(refusal(
                    &new.path,
                    "the recorded deployment does not match the new installation",
                ));
            }
            new.verify()?;
        }
        for (index, link) in change.links.iter_mut().enumerate().skip(change.next_link) {
            validate_name(&link.name)?;
            let row = sqlx::query("SELECT junction_dir_name, library_path, enabled FROM mods WHERE id = ? AND game_code = ?")
                .bind(&link.mod_id).bind(change.game.as_str()).fetch_optional(&mut *fence.transaction).await?;
            let Some(row) = row else {
                link.enabled = false;
                link.old_identity = None;
                continue;
            };
            let name: String = row.try_get("junction_dir_name")?;
            let library_path = PathBuf::from(row.try_get::<String, _>("library_path")?);
            let target = self
                .junction_target_for(&link.mod_id, &library_path, &mut *fence.transaction)
                .await?;
            if name != link.name
                || (row.try_get::<i64, _>("enabled")? != 0) != link.enabled
                || !super::same_path(&target, &link.target.path)
                || !target_matches(&link.target)
            {
                link.enabled = false;
                link.old_identity = None;
                continue;
            }
            if !filesystem::library_path_within(&target, &library_path)? {
                return Err(refusal(
                    &target,
                    "selected deployment target is outside its Mod Library",
                ));
            }
            if !link.enabled {
                continue;
            }
            let new = change.new_mods.as_ref().ok_or_else(|| {
                refusal(
                    &change.new_path,
                    "missing deployment directory in saved change",
                )
            })?;
            new.verify()?;
            let destination = new.physical_path().join(&link.name);
            require_available(&destination, &link.target.path)?;
            if super::link_exists(&destination)? {
                continue;
            }
            volume::require_ntfs_pair(new.physical_path(), &link.target.path)?;
            junction::create(&destination, &link.target.path)?;
            link.created_identity = matching_link_identity(&destination, &link.target.path)?;
            if link.created_identity.is_none() {
                return Err(refusal(
                    &destination,
                    "new deployment could not be verified",
                ));
            }
            change.next_link = index + 1;
            return Ok(true);
        }
        // A previous claim may have created an entry before another process
        // changed the filesystem. Verify the whole destination once before
        // changing authority, and keep missing Mod records intact.
        if let Some(new) = &change.new_mods {
            new.verify()?;
            for link in change.links.iter_mut().filter(|link| link.enabled) {
                if !target_matches(&link.target) {
                    link.enabled = false;
                    link.old_identity = None;
                    continue;
                }
                let destination = new.physical_path().join(&link.name);
                if matching_link_identity(&destination, &link.target.path)?.is_none() {
                    return Err(refusal(
                        &destination,
                        "the prepared deployment changed before saving the installation",
                    ));
                }
            }
        }
        Ok(false)
    }
}

/// Other games can deliberately share a Mods folder. A conflicting claim to
/// the same name at that directory defeats exclusive withdrawal ownership.
async fn another_game_claims_link(
    connection: &mut SqliteConnection,
    game: GameCode,
    directory: &Directory,
    name: &str,
) -> Result<bool> {
    let rows =
        sqlx::query("SELECT DISTINCT game_code, junction_dir_name FROM mods WHERE game_code <> ?")
            .bind(game.as_str())
            .fetch_all(&mut *connection)
            .await?;
    for row in rows {
        let other_name: String = row.try_get("junction_dir_name")?;
        if other_name.to_lowercase() != name.to_lowercase() {
            continue;
        }
        let other = row.try_get::<String, _>("game_code")?.parse::<GameCode>()?;
        if let Some(path) = saved_path(connection, other).await? {
            match effective_directory(&path.join("Mods")) {
                Ok(Some(current)) if current.identity == directory.identity => return Ok(true),
                Err(error) => {
                    tracing::warn!(%error, "another game's deployment endpoint is uncertain; preserving shared name");
                    return Ok(true);
                }
                _ => {}
            }
        }
        if let Some(change) = read_change(connection, other).await? {
            if change
                .new_mods
                .as_ref()
                .is_some_and(|new| new.identity == directory.identity)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Never remove a preexisting link, even one that matches the desired target.
/// Durable evidence from successful creates is the only cancellation claim.
async fn cancel_preparing(fence: &mut LibraryMutationFence, change: &Change) -> Result<()> {
    if saved_path(&mut fence.transaction, change.game).await? != change.old_path {
        return Err(refusal(
            &change.new_path,
            "the saved installation changed; cannot cancel the prepared deployment",
        ));
    }
    if change
        .links
        .iter()
        .all(|link| link.created_identity.is_none())
    {
        return clear_change(&mut fence.transaction, change.game).await;
    }
    if let (Some(old_path), Some(new)) = (&change.old_path, &change.new_mods) {
        let old_endpoint = effective_directory(&old_path.join("Mods"));
        if match old_endpoint {
            Ok(old) => old.is_some_and(|old| old.identity == new.identity),
            Err(error) => {
                tracing::warn!(%error, "old alias is uncertain during cancellation; preserving prepared links");
                true
            }
        } {
            // A changed alias now makes the prepared links the active old
            // deployment. Cancellation must leave that deployment alone.
            return clear_change(&mut fence.transaction, change.game).await;
        }
    }
    if let Some(new) = &change.new_mods {
        if change
            .links
            .iter()
            .any(|link| link.created_identity.is_some())
            && new.physical_matches()?
        {
            for link in &change.links {
                let Some(identity) = &link.created_identity else {
                    continue;
                };
                validate_name(&link.name)?;
                if !new.physical_matches()? {
                    break;
                }
                if another_game_claims_link(&mut fence.transaction, change.game, new, &link.name)
                    .await?
                {
                    continue;
                }
                let path = new.physical_path().join(&link.name);
                if matching_link_identity(&path, &link.target.path)?.as_ref() == Some(identity) {
                    junction::remove(&path)?;
                }
            }
        }
    }
    clear_change(&mut fence.transaction, change.game).await
}

async fn cleanup_old(fence: &mut LibraryMutationFence, change: &Change) -> Result<()> {
    let Some(old) = &change.old_mods else {
        return Ok(());
    };
    if change
        .old_path
        .as_ref()
        .map(|path| path.join("Mods"))
        .as_ref()
        != Some(&old.path)
    {
        return Err(refusal(
            &old.path,
            "the old deployment does not match its recorded installation",
        ));
    }
    let active = saved_path(&mut fence.transaction, change.game)
        .await?
        .ok_or_else(|| {
            refusal(
                &old.path,
                "no current installation is saved; preserving old links",
            )
        })?;
    validate_install(change.game, &active)?;
    let current = effective_directory(&active.join("Mods"))?.ok_or_else(|| {
        refusal(
            &active,
            "current Mods directory unavailable; preserving old links",
        )
    })?;
    if current.identity == old.identity {
        // Returning to A, including through an alias, supersedes the old
        // cleanup claim. Its links are now the active deployment.
        return Ok(());
    }
    if !old.matches()? {
        if effective_directory(old.physical_path())?.is_none() {
            return Ok(());
        }
        return Err(refusal(
            &old.path,
            "the old deployment endpoint changed; its entries were preserved",
        ));
    }
    let mut unverified = None;
    for link in &change.links {
        let Some(identity) = &link.old_identity else {
            continue;
        };
        validate_name(&link.name)?;
        old.verify()?;
        // The active installation may have been retargeted by an external
        // actor since the earlier check. Never withdraw its current links.
        current.verify()?;
        if another_game_claims_link(&mut fence.transaction, change.game, old, &link.name).await? {
            continue;
        }
        let source = old.physical_path().join(&link.name);
        let matching = matching_link_identity(&source, &link.target.path)?.as_ref()
            == Some(identity)
            || matching_link_identity(&source, link.target.physical_path())?.as_ref()
                == Some(identity);
        if !matching {
            if super::link_exists(&source)? {
                unverified = Some(refusal(
                    &source,
                    "previous deployment entry changed or is unowned; preserving it",
                ));
            }
            continue;
        }
        // A missing Library target (e.g. a completed Library relocation)
        // cannot receive a deletion. The exact witnessed link entry and its
        // separately read, unchanged target prove the dangling link itself.
        // A different or unreadable target directory defeats that proof.
        if effective_directory(&link.target.path)?.is_some() && !link.target.matches()? {
            unverified = Some(refusal(
                &source,
                "the recorded Library target changed; preserving the old link",
            ));
            continue;
        }
        junction::remove(&source)?;
    }
    if let Some(error) = unverified {
        return Err(error);
    }
    Ok(())
}

async fn persist_path(fence: &mut LibraryMutationFence, game: GameCode, path: &Path) -> Result<()> {
    sqlx::query("UPDATE games SET install_path = ? WHERE code = ?")
        .bind(path.to_string_lossy().as_ref())
        .bind(game.as_str())
        .execute(&mut *fence.transaction)
        .await?;
    Ok(())
}
