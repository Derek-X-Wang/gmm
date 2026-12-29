//! Rust-only adapter for saving a separate copy of an explicitly selected
//! portable GMM archive. The manifest proves payload integrity; it does not
//! establish any local completion, current save state or recovery authority.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::common::{split, Held, Source};
use super::verified_export::{self, ExportCheckpoint, ExportError};
use super::windows_files::{online, FileIdentity, Fingerprint};
use super::{archive, picker_locations, reinstall_archive, surface, Result};
use crate::command_error::{CommandError, CommandResult};

pub use super::reinstall_archive::Mode as ArchiveCopyMode;

/// The exact source and destination shown to the confirming desktop caller.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveCopyReview {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub mode: ArchiveCopyMode,
    pub archive_sha256: String,
}

/// Only Verified means the final filename was independently reopened and
/// verified. Both variants describe a separate copy and confer no authority
/// over an installation. A published but unverified file must be preserved.
#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum ArchiveCopyOutcome {
    Verified {
        review: ArchiveCopyReview,
    },
    PublishedUnverified {
        review: ArchiveCopyReview,
        reason: String,
    },
}

struct Plan {
    review: ArchiveCopyReview,
    source: Fingerprint,
    source_directory_identity: FileIdentity,
    directory_identity: FileIdentity,
}

/// Reject ambiguous or incomplete names before any native relative open.
/// The existing writer's safe filename rules also bound the NTFS component.
fn archive_path(path: &Path) -> Result<(&Path, &str)> {
    let (parent, name) = split(path)?;
    archive::check_component(name)?;
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".zip") || lower.starts_with("gmm-archive-incomplete-") {
        return Err("choose an ordinary GMM archive ZIP filename".into());
    }
    Ok((parent, name))
}

fn verified_source(path: &Path) -> Result<(Source, Fingerprint, ArchiveCopyMode)> {
    archive_path(path)?;
    let mut source = Source::open(path)?;
    online(&source.file)?;
    let verified = reinstall_archive::read(&source.bytes)?;
    source.check_unchanged()?;
    let fingerprint = Fingerprint {
        identity: source.identity,
        sha256: verified.digest,
    };
    Ok((source, fingerprint, verified.manifest.mode))
}

fn vacant_destination(path: &Path) -> Result<(Held, &str)> {
    let (directory, name) = archive_path(path)?;
    let destination = picker_locations::open_directory(directory)?;
    if !destination.dir.is_proven_absent(name)? {
        return Err("export destination already exists".into());
    }
    Ok((destination, name))
}

impl Plan {
    fn prepare(source: &Path, destination: &Path) -> Result<Self> {
        let (held, fingerprint, mode) = verified_source(source)?;
        let (parent, _) = vacant_destination(destination)?;
        Ok(Self {
            review: ArchiveCopyReview {
                source: source.to_owned(),
                destination: destination.to_owned(),
                mode,
                archive_sha256: fingerprint.sha256.clone(),
            },
            source: fingerprint,
            source_directory_identity: held.held.dir.identity,
            directory_identity: parent.dir.identity,
        })
    }

    fn publish(
        self,
        checkpoint: impl FnMut(ExportCheckpoint, &Path) -> Result<()>,
    ) -> CommandResult<ArchiveCopyOutcome> {
        let (source, fingerprint, mode) = surface(verified_source(&self.review.source))?;
        if fingerprint != self.source
            || mode != self.review.mode
            || source.held.dir.identity != self.source_directory_identity
        {
            return Err(CommandError::other(
                "the selected archive changed; select it again",
            ));
        }
        let (destination, name) = surface(vacant_destination(&self.review.destination))?;
        if destination.dir.identity != self.directory_identity {
            return Err(CommandError::other(
                "the selected destination changed; select it again",
            ));
        }
        let directory = self
            .review
            .destination
            .parent()
            .expect("checked archive path");
        let result = verified_export::copy(
            &destination,
            directory,
            name,
            &self.source,
            &source.bytes,
            checkpoint,
            || {
                // The original read-only handle and ancestors remain held.
                // Independently reopen its exact path and recheck every byte.
                let current = Source::open(&self.review.source)?;
                online(&current.file)?;
                if current.identity != source.identity
                    || current.held.dir.identity != source.held.dir.identity
                    || current.bytes != source.bytes
                {
                    return Err("the selected archive changed during export".into());
                }
                Ok(())
            },
        );
        match result {
            Ok(()) => Ok(ArchiveCopyOutcome::Verified {
                review: self.review,
            }),
            Err(ExportError::BeforePublication(error)) => {
                Err(CommandError::other(error.to_string()))
            }
            Err(ExportError::PublishedUnverified(error)) => {
                Ok(ArchiveCopyOutcome::PublishedUnverified {
                    review: self.review,
                    reason: error.to_string(),
                })
            }
        }
    }
}

/// Unregistered desktop entry. On a worker, the caller can display the exact
/// reviewed paths, archive mode and digest and return true only on explicit
/// consent. False, a failed callback, or changed evidence cannot start a copy.
/// The caller supplies a complete destination filename, never a default.
pub fn save_archive_copy(
    source: &Path,
    destination: &Path,
    confirm: impl FnOnce(&ArchiveCopyReview) -> CommandResult<bool>,
) -> CommandResult<Option<ArchiveCopyOutcome>> {
    save_with_checkpoint(source, destination, confirm, |_, _| Ok(()))
}

fn save_with_checkpoint(
    source: &Path,
    destination: &Path,
    confirm: impl FnOnce(&ArchiveCopyReview) -> CommandResult<bool>,
    checkpoint: impl FnMut(ExportCheckpoint, &Path) -> Result<()>,
) -> CommandResult<Option<ArchiveCopyOutcome>> {
    let plan = surface(Plan::prepare(source, destination))?;
    if !confirm(&plan.review)? {
        return Ok(None);
    }
    plan.publish(checkpoint).map(Some)
}

#[cfg(test)]
mod tests;
