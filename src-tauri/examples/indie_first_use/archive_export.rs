//! Export a historical, completed archive from the experimental installation.
//! Only the selected operation and its fresh private evidence can supply bytes.

use super::completed_archive::{
    completed, pending, recorded_selection, verified_archive, Completed,
};
use super::*;
use crate::uninstall_guard::{online, open_dir, open_file};
use std::io::{self, Write as _};
use std::path::PathBuf;

struct HeldCompletion {
    install: Installed,
    _content: AnchoredDir,
    _original: File,
    output: AnchoredDir,
    item: Completed,
}

impl HeldCompletion {
    fn open(installation: &Path, operation: Ulid) -> Result<Self> {
        let install = Installed::open(installation)?;
        if install.record.gmm_archive_v1.is_some() || install.record.save_import.is_some() {
            return Err("expected an ordinary installation receipt".into());
        }
        let root = &install.root.dir;
        online(&root.handle)?;
        let content = open_dir(root, CONTENT)?;
        let original_file = open_file(root, ARCHIVE)?;
        let (original, _) = read_open_regular(&original_file)?;
        let output = open_dir(root, "archives")?;
        let (record, pending_pin, pending_file) =
            pending(&output, operation)?.ok_or("legacy preparation has no completion contract")?;
        if record.installation != install.receipt
            || record.root != root.identity
            || record.content != content.identity
            || record.content != install.record.content
            || record.original != original
            || original.sha256 != install.record.archive_sha256
            || record.output != output.identity
        {
            return Err("completion does not match this installation and original copy".into());
        }
        if !(record.mode == Mode::GameAndSave && record.save == Save::ConfirmedNone)
            && !recorded_selection(&record.save)
        {
            return Err("completion has no valid recorded save selection".into());
        }
        let (completion, completion_file) = completed(&output, operation, &record, &pending_pin)?;
        Ok(Self {
            install,
            _content: content,
            _original: original_file,
            output,
            item: Completed {
                record,
                operation,
                pending: pending_pin,
                completion,
                _pins: (pending_file, completion_file),
            },
        })
    }
}

/// A read-only selection of a recorded completion and explicitly chosen
/// output directory. This records observation, not fresh ZIP verification.
/// Private fields prevent arbitrary receipt/ZIP paths from being substituted.
pub struct ExportPlan {
    installation: PathBuf,
    operation: Ulid,
    pending: Fingerprint,
    completion: Fingerprint,
    directory: PathBuf,
    directory_identity: FileIdentity,
}

impl ExportPlan {
    /// The filename is determined solely by the exact recorded operation.
    pub fn destination(&self) -> PathBuf {
        self.directory
            .join(format!("gmm-archive-{}.zip", self.operation))
    }
}

pub fn plan(installation: &Path, operation: Ulid, directory: &Path) -> Result<ExportPlan> {
    let source = HeldCompletion::open(installation, operation)?;
    let destination = crate::flow::picker_locations::open_directory(directory)?;
    if destination.is_or_is_below(source.install.root.dir.identity) {
        return Err("export destination is within the installation".into());
    }
    Ok(ExportPlan {
        installation: installation.to_owned(),
        operation,
        pending: source.item.pending,
        completion: source.item.completion,
        directory: directory.to_owned(),
        directory_identity: destination.dir.identity,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExportCheckpoint {
    StagePartial,
    BeforePublish,
    Published,
}

/// Write only to a clearly incomplete private stage. The final name is
/// published once, without replacement, after the stage is closed and its
/// exact identity and bytes are verified again under the publishing handle.
/// Failed stages stay for inspection. No output receives a preparation receipt.
pub fn export(plan: ExportPlan) -> Result<PathBuf> {
    copy(plan, |_, _| Ok(()))
}

#[cfg(test)]
pub fn generated_export(
    plan: ExportPlan,
    checkpoint: impl FnMut(ExportCheckpoint, &Path) -> Result<()>,
) -> Result<PathBuf> {
    copy(plan, checkpoint)
}

fn copy(
    plan: ExportPlan,
    mut checkpoint: impl FnMut(ExportCheckpoint, &Path) -> Result<()>,
) -> Result<PathBuf> {
    let source = HeldCompletion::open(&plan.installation, plan.operation)?;
    if source.item.pending != plan.pending || source.item.completion != plan.completion {
        return Err("recorded completion changed; select it again".into());
    }
    let (_archive, bytes, _) = verified_archive(&source.output, &source.item)?;
    let destination = crate::flow::picker_locations::open_directory(&plan.directory)?;
    if destination.dir.identity != plan.directory_identity
        || destination.is_or_is_below(source.install.root.dir.identity)
    {
        return Err("selected export directory changed".into());
    }
    let name = format!("gmm-archive-{}.zip", plan.operation);
    if !destination.dir.is_proven_absent(&name)? {
        return Err("export destination already exists".into());
    }
    let stage_name = format!("gmm-archive-incomplete-{}.partial", Ulid::new());
    let stage_path = plan.directory.join(&stage_name);
    let written = private::write_file_with(&destination.dir, &stage_name, &bytes, |file| {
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
        || staged.identity == source.item.record.archive.identity
        || staged.identity.volume_serial != destination.dir.identity.volume_serial
        || staged.sha256 != source.item.record.archive.sha256
        || readback != bytes
    {
        return Err("export stage identity or bytes differ".into());
    }
    checkpoint(ExportCheckpoint::BeforePublish, &stage_path)?;
    let reopened_dir = crate::flow::picker_locations::open_directory(&plan.directory)?;
    if reopened_dir.dir.identity != plan.directory_identity
        || !source
            .output
            .is_proven_absent(&format!("stage-complete-{}.json", plan.operation))?
    {
        return Err("export directory or source completion changed before publication".into());
    }
    destination
        .dir
        .rename_held_no_overwrite(&publisher, &name)
        .map_err(|error| format!("export stage {stage_name} publication failed: {error:?}"))?;

    // The final name now exists, but success still requires an independent
    // anchored reopen. The publishing handle continues to deny competing
    // writes/deletion; the new reader shares only its existing DELETE access.
    let final_result = (|| -> Result<()> {
        checkpoint(ExportCheckpoint::Published, &plan.destination())?;
        let final_file = private::reopen_published(&destination.dir, &name)?;
        online(&final_file)?;
        let (actual, readback) = read_open_regular(&final_file)?;
        let reopened_dir = crate::flow::picker_locations::open_directory(&plan.directory)?;
        if Path::new(&normalized_handle_path(&final_file)?) != destination.dir.path.join(&name)
            || reopened_dir.dir.identity != plan.directory_identity
            || actual != written
            || readback != bytes
            || !source
                .output
                .is_proven_absent(&format!("stage-complete-{}.json", plan.operation))?
        {
            return Err("final export verification differs".into());
        }
        Ok(())
    })();
    final_result
        .map_err(|error| format!("export published but final verification failed: {error}"))?;
    Ok(plan.destination())
}
