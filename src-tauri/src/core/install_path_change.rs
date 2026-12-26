//! Forward recovery for a change of the configured Game deployment directory.
//! The committed plan bridges two Library writer fences. New deployment must
//! be complete before any old owned Junction is withdrawn.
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

#[derive(Serialize, Deserialize)]
struct Change {
    game: GameCode,
    old_path: Option<PathBuf>,
    new_path: PathBuf,
    old_mods: Option<Directory>,
    new_mods: Option<Directory>,
    links: Vec<Link>,
}

#[derive(Serialize, Deserialize)]
struct Directory {
    path: PathBuf,
    identity: String,
}

#[derive(Serialize, Deserialize)]
struct Link {
    mod_id: String,
    name: String,
    target: Directory,
    enabled: bool,
    old_identity: Option<String>,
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

fn ordinary_directory(path: &Path) -> Result<Option<Directory>> {
    let Some(metadata) =
        filesystem::symlink_metadata_if_exists(path).map_err(|e| io_at(path, e))?
    else {
        return Ok(None);
    };
    if !metadata.is_dir() || is_link_or_reparse_point(&metadata) {
        return Err(refusal(path, "expected an ordinary directory"));
    }
    let directory = IdentifiedDirectory::open(path).map_err(|e| io_at(path, e))?;
    Ok(Some(Directory {
        path: path.to_path_buf(),
        identity: directory.identity().durable_key(),
    }))
}

impl Directory {
    fn verify(&self) -> Result<()> {
        if ordinary_directory(&self.path)?.is_some_and(|current| current.identity == self.identity)
        {
            Ok(())
        } else {
            Err(refusal(
                &self.path,
                "the recorded directory disappeared or changed identity",
            ))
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

/// An owned deployment requires a DB-selected name at the configured old
/// endpoint AND an independently checked target. The entry identity also
/// prevents a replacement with the same target from being deleted on retry.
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

async fn read_change(connection: &mut SqliteConnection) -> Result<Option<Change>> {
    settings::get(connection, JOURNAL_KEY)
        .await?
        .map(|value| {
            serde_json::from_str(&value).map_err(|e| {
                refusal(
                    Path::new(""),
                    format!("invalid saved installation change: {e}"),
                )
            })
        })
        .transpose()
}

pub(super) async fn ensure_no_pending_change(connection: &mut SqliteConnection) -> Result<()> {
    if let Some(change) = read_change(connection).await? {
        return Err(refusal(&change.new_path, format!("{} has an unfinished installation change. Resolve the obstruction, then select this path again in Settings or restart GMM", change.game.profile().display_name)));
    }
    Ok(())
}

/// A caller may have looked up the install path before the switch acquired
/// its fence. Recheck that endpoint at the actual deployment writer claim.
pub(super) async fn deployment_dir_is_current(
    connection: &mut SqliteConnection,
    mod_id: &str,
    mods_dir: &Path,
) -> Result<bool> {
    let saved: Option<String> = sqlx::query_scalar("SELECT games.install_path FROM games JOIN mods ON mods.game_code = games.code WHERE mods.id = ?")
        .bind(mod_id).fetch_one(connection).await?;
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

impl Core {
    pub(super) async fn change_game_install_path(&self, game: GameCode, path: &Path) -> Result<()> {
        let mut fence = self
            .begin_library_mutation(LibraryMutation::ChangeGameInstallPath)
            .await?;
        library_mutation::ensure_no_importer_evacuation_in(&mut fence.transaction, game).await?;
        if let Some(change) = read_change(&mut fence.transaction).await? {
            if change.game != game || !super::same_path(&change.new_path, path) {
                return ensure_no_pending_change(&mut fence.transaction).await;
            }
            fence.commit().await?;
            return self.finish_install_path_change(Some((game, path))).await;
        }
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
        let old: Option<String> =
            sqlx::query_scalar("SELECT install_path FROM games WHERE code = ?")
                .bind(game.as_str())
                .fetch_one(&mut *fence.transaction)
                .await?;
        let old_path = old.map(PathBuf::from);
        let same_install = old_path
            .as_ref()
            .is_some_and(|old| super::same_path(old, path));
        let mut change = Change {
            game,
            old_path,
            new_path: path.to_path_buf(),
            old_mods: None,
            new_mods: None,
            links: Vec::new(),
        };
        let rows = sqlx::query("SELECT id, junction_dir_name, library_path, enabled FROM mods WHERE game_code = ? ORDER BY id")
            .bind(game.as_str()).fetch_all(&mut *fence.transaction).await?;
        // No deployment to transfer on first setup or an empty Library.
        if rows.is_empty() {
            persist_path(&mut fence, game, path).await?;
            return fence.commit().await;
        }
        if !same_install {
            if let Some(old) = &change.old_path {
                // Older settings may name a drive or installation no longer
                // present. Never claim ownership in an unvalidated location.
                if match profile.validate {
                    Some(validate) => validate(old)?,
                    None => false,
                } {
                    change.old_mods = ordinary_directory(&old.join("Mods"))?;
                }
            }
        }
        let new_mods = path.join("Mods");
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
                return Err(refusal(path, format!("resolve the outstanding recovery for Mod {id} before changing its installation")));
            }
            let library_path = PathBuf::from(row.try_get::<String, _>("library_path")?);
            let target = self
                .junction_target_for(&id, &library_path, &mut *fence.transaction)
                .await?;
            if !filesystem::library_path_within(&target, &library_path)? {
                return Err(refusal(
                    &target,
                    "selected deployment target is outside its Mod Library",
                ));
            }
            let Some(target) = ordinary_directory(&target)? else {
                if enabled {
                    return Err(refusal(&target, "enabled Mod target is missing"));
                }
                continue;
            };
            let old_identity = match &change.old_mods {
                Some(old) => matching_link_identity(&old.path.join(&name), &target.path)?,
                None => None,
            };
            if enabled || old_identity.is_some() {
                change.links.push(Link {
                    mod_id: id,
                    name,
                    target,
                    enabled,
                    old_identity,
                });
            }
        }
        if change.links.is_empty() {
            persist_path(&mut fence, game, path).await?;
            return fence.commit().await;
        }
        if change.links.iter().any(|link| link.enabled) {
            if ordinary_directory(&new_mods)?.is_none() {
                fs::create_dir(&new_mods).map_err(|e| io_at(&new_mods, e))?;
            }
            let directory = ordinary_directory(&new_mods)?
                .ok_or_else(|| refusal(&new_mods, "deployment directory disappeared"))?;
            // Alternate Game spellings or two paths resolving to one Mods
            // directory must never withdraw the very links we just deployed.
            if change
                .old_mods
                .as_ref()
                .is_some_and(|old| old.identity == directory.identity)
            {
                change.old_mods = None;
                for link in &mut change.links {
                    link.old_identity = None;
                }
            }
            for link in change.links.iter().filter(|link| link.enabled) {
                require_available(&directory.path.join(&link.name), &link.target.path)?;
                volume::require_ntfs_pair(&directory.path, &link.target.path)?;
            }
            change.new_mods = Some(directory);
        }
        let encoded = serde_json::to_string(&change).map_err(|e| refusal(path, e.to_string()))?;
        settings::put(&mut *fence.transaction, JOURNAL_KEY, Some(&encoded)).await?;
        fence.commit().await?;
        self.finish_install_path_change(Some((game, path))).await
    }

    pub(super) async fn recover_install_path_change(&self) -> Result<()> {
        let mut connection = self.pool.acquire().await?;
        let pending = read_change(&mut connection).await?.is_some();
        drop(connection);
        if pending {
            self.finish_install_path_change(None).await?;
        }
        Ok(())
    }

    async fn finish_install_path_change(&self, requested: Option<(GameCode, &Path)>) -> Result<()> {
        let mut fence = self
            .begin_library_mutation(LibraryMutation::ChangeGameInstallPath)
            .await?;
        let Some(change) = read_change(&mut fence.transaction).await? else {
            return fence.commit().await;
        };
        if let Some((game, path)) = requested {
            if game != change.game || !super::same_path(path, &change.new_path) {
                return ensure_no_pending_change(&mut fence.transaction).await;
            }
        }
        let profile = change.game.profile();
        if !match profile.validate {
            Some(validate) => validate(&change.new_path)?,
            None => false,
        } {
            return Err(refusal(
                &change.new_path,
                "the new installation is no longer valid",
            ));
        }
        library_mutation::ensure_no_importer_evacuation_in(&mut fence.transaction, change.game)
            .await?;
        let saved: Option<String> =
            sqlx::query_scalar("SELECT install_path FROM games WHERE code = ?")
                .bind(change.game.as_str())
                .fetch_one(&mut *fence.transaction)
                .await?;
        if saved.map(PathBuf::from) != change.old_path {
            return Err(refusal(
                &change.new_path,
                "the saved installation changed during recovery",
            ));
        }
        // Revalidate every recorded input before any filesystem action.
        if let Some(old) = &change.old_mods {
            if change
                .old_path
                .as_ref()
                .map(|path| path.join("Mods"))
                .as_ref()
                != Some(&old.path)
            {
                return Err(refusal(
                    &old.path,
                    "the saved old deployment does not match its installation",
                ));
            }
            old.verify()?;
        }
        if let Some(new) = &change.new_mods {
            if new.path != change.new_path.join("Mods")
                || change
                    .old_mods
                    .as_ref()
                    .is_some_and(|old| old.identity == new.identity)
            {
                return Err(refusal(
                    &new.path,
                    "the saved new deployment does not match a distinct installation",
                ));
            }
            new.verify()?;
        }
        for link in &change.links {
            validate_name(&link.name)?;
            let row = sqlx::query("SELECT junction_dir_name, library_path, enabled FROM mods WHERE id = ? AND game_code = ?")
                .bind(&link.mod_id).bind(change.game.as_str()).fetch_one(&mut *fence.transaction).await?;
            let name: String = row.try_get("junction_dir_name")?;
            let library_path = PathBuf::from(row.try_get::<String, _>("library_path")?);
            let target = self
                .junction_target_for(&link.mod_id, &library_path, &mut *fence.transaction)
                .await?;
            if name != link.name
                || (row.try_get::<i64, _>("enabled")? != 0) != link.enabled
                || !filesystem::library_path_within(&target, &library_path)?
                || !super::same_path(&target, &link.target.path)
            {
                return Err(refusal(
                    &link.target.path,
                    "the recorded Mod deployment changed during recovery",
                ));
            }
            link.target.verify()?;
            if link.enabled {
                let new = change.new_mods.as_ref().ok_or_else(|| {
                    refusal(
                        &change.new_path,
                        "missing destination in saved installation change",
                    )
                })?;
                require_available(&new.path.join(&link.name), &link.target.path)?;
            }
        }
        if let Some(new) = &change.new_mods {
            for link in change.links.iter().filter(|link| link.enabled) {
                new.verify()?;
                link.target.verify()?;
                let destination = new.path.join(&link.name);
                if !super::link_exists(&destination)? {
                    volume::require_ntfs_pair(&new.path, &link.target.path)?;
                    junction::create(&destination, &link.target.path)?;
                }
                if matching_link_identity(&destination, &link.target.path)?.is_none() {
                    return Err(refusal(
                        &destination,
                        "new deployment could not be verified",
                    ));
                }
            }
        }
        if let Some(old) = &change.old_mods {
            for link in &change.links {
                let Some(identity) = &link.old_identity else {
                    continue;
                };
                old.verify()?;
                link.target.verify()?;
                let source = old.path.join(&link.name);
                // A changed or unrelated entry is never ours to remove.
                if matching_link_identity(&source, &link.target.path)?.as_ref() == Some(identity) {
                    junction::remove(&source)?;
                }
            }
        }
        persist_path(&mut fence, change.game, &change.new_path).await?;
        settings::put(&mut *fence.transaction, JOURNAL_KEY, None).await?;
        fence.commit().await
    }
}

async fn persist_path(fence: &mut LibraryMutationFence, game: GameCode, path: &Path) -> Result<()> {
    sqlx::query("UPDATE games SET install_path = ? WHERE code = ?")
        .bind(path.to_string_lossy().as_ref())
        .bind(game.as_str())
        .execute(&mut *fence.transaction)
        .await?;
    Ok(())
}
