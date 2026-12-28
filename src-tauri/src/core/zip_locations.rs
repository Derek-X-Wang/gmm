//! Local ZIP picker preferences. The settings table already supports separate,
//! atomic key updates, so these hints need no schema or receipt change.

use std::path::{Path, PathBuf};

use super::{settings, Core, Result};
use crate::zip_game_install::picker_locations::validated_directory;

/// The two independent suggestions for a future native ZIP picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZipPickerLocation {
    InstallationParent,
    ArchiveOutputDirectory,
}

impl ZipPickerLocation {
    fn key(self) -> &'static str {
        match self {
            Self::InstallationParent => "zip.lastInstallationParent",
            Self::ArchiveOutputDirectory => "zip.lastArchiveOutputDirectory",
        }
    }
}

async fn validate(path: PathBuf) -> Option<PathBuf> {
    // Filesystem probes belong on a worker, even when a hint is unusable.
    tokio::task::spawn_blocking(move || validated_directory(path))
        .await
        .ok()
        .flatten()
}

impl Core {
    /// A best-effort starting directory for the corresponding picker. Missing,
    /// unreadable or unsuitable data leaves the existing picker default in force.
    /// Reading never creates, clears or repairs a preference.
    pub async fn zip_picker_suggestion(&self, location: ZipPickerLocation) -> Option<PathBuf> {
        let stored = settings::get(&self.pool, location.key())
            .await
            .ok()
            .flatten()?;
        validate(PathBuf::from(stored)).await
    }

    /// For a trusted native caller, after its freshly confirmed action has
    /// completed successfully: pass the actual chosen installation parent or
    /// the directory of the verified external archive output. In particular,
    /// inspection, reopening a receipt, picker acceptance, staging and private
    /// archive publication alone are insufficient. Keep the operation's own
    /// success outcome even if this optional preference cannot be saved.
    ///
    /// Returns false for an unsuitable directory and retains the old value.
    /// One upsert changes only this key. The caller must order successful
    /// updates for the same picker with its operation gate.
    pub async fn remember_zip_location_after_success(
        &self,
        location: ZipPickerLocation,
        directory: &Path,
    ) -> Result<bool> {
        let Some(path) = validate(directory.to_owned()).await else {
            return Ok(false);
        };
        let Some(value) = path.to_str() else {
            return Ok(false);
        };
        settings::put(&self.pool, location.key(), Some(value)).await?;
        Ok(true)
    }
}
