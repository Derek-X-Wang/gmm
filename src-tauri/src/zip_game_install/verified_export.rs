//! The verified create-only publication sequence from the completed archive export.

use std::io::{self, Write as _};
use std::path::Path;

use ulid::Ulid;

use super::common::Held;
use super::windows_files::{normalized_handle_path, online, read_open_regular, Fingerprint};
use super::{picker_locations, private, Result};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExportCheckpoint {
    StagePartial,
    BeforePublish,
    Published,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ExportError {
    #[error(transparent)]
    BeforePublication(Box<dyn std::error::Error>),
    #[error("export published but final verification failed: {0}")]
    PublishedUnverified(Box<dyn std::error::Error>),
}

/// The caller holds the verified source and its evidence for both rechecks.
/// Failed stages and published-but-unverified files are retained. Only a
/// fresh reader of the exact final name can establish successful publication.
pub(super) fn copy(
    destination: &Held,
    directory: &Path,
    name: &str,
    source: &Fingerprint,
    bytes: &[u8],
    mut checkpoint: impl FnMut(ExportCheckpoint, &Path) -> Result<()>,
    mut recheck_source: impl FnMut() -> Result<()>,
) -> std::result::Result<(), ExportError> {
    let staged = (|| -> Result<_> {
        if !destination.dir.is_proven_absent(name)? {
            return Err("export destination already exists".into());
        }
        let stage_name = format!("gmm-archive-incomplete-{}.partial", Ulid::new());
        let stage_path = directory.join(&stage_name);
        let written = private::write_file_with(&destination.dir, &stage_name, bytes, |file| {
            let (prefix, suffix) = bytes.split_at(bytes.len() / 2);
            file.write_all(prefix)?;
            checkpoint(ExportCheckpoint::StagePartial, &stage_path)
                .map_err(|error| io::Error::other(error.to_string()))?;
            file.write_all(suffix)
        })
        .map_err(|error| format!("export stage {stage_name} was not completed: {error}"))?;

        // The writer is closed. Open the exact stage with DELETE access, denying
        // other writes and deletion. Recheck bytes and identity across that close
        // before using this very handle for the existing anchored native rename.
        let publisher = private::open_for_publish(&destination.dir, &stage_name)?;
        online(&publisher)?;
        let (staged, readback) = read_open_regular(&publisher)?;
        if Path::new(&normalized_handle_path(&publisher)?) != destination.dir.path.join(&stage_name)
            || staged != written
            || staged.identity == source.identity
            || staged.identity.volume_serial != destination.dir.identity.volume_serial
            || staged.sha256 != source.sha256
            || readback != bytes
        {
            return Err("export stage identity or bytes differ".into());
        }
        checkpoint(ExportCheckpoint::BeforePublish, &stage_path)?;
        let reopened_dir = picker_locations::open_directory(directory)?;
        if reopened_dir.dir.identity != destination.dir.identity {
            return Err("export directory changed before publication".into());
        }
        recheck_source()?;
        destination
            .dir
            .rename_held_no_overwrite(&publisher, name)
            .map_err(|error| format!("export stage {stage_name} publication failed: {error:?}"))?;
        Ok((publisher, written))
    })()
    .map_err(ExportError::BeforePublication)?;

    // The final name now exists, but success still requires an independent
    // anchored reopen. The publishing handle continues to deny competing
    // writes/deletion; the new reader shares only its existing DELETE access.
    let (_publisher, written) = staged;
    (|| -> Result<()> {
        checkpoint(ExportCheckpoint::Published, &directory.join(name))?;
        let final_file = private::reopen_published(&destination.dir, name)?;
        online(&final_file)?;
        let (actual, readback) = read_open_regular(&final_file)?;
        let reopened_dir = picker_locations::open_directory(directory)?;
        if Path::new(&normalized_handle_path(&final_file)?) != destination.dir.path.join(name)
            || reopened_dir.dir.identity != destination.dir.identity
            || actual != written
            || readback != bytes
        {
            return Err("final export verification differs".into());
        }
        recheck_source()?;
        Ok(())
    })()
    .map_err(ExportError::PublishedUnverified)
}
