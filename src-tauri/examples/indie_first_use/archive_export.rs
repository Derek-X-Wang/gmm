//! Export a historical, completed archive from the experimental installation.
//! Only the selected operation and its fresh private evidence can supply bytes.

use super::completed_archive::{
    completed, pending, recorded_selection, verified_archive, Completed,
};
use super::*;
use crate::uninstall_guard::{online, open_dir, open_file};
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

/// Copy exact held bytes to a create-only name. A write or final verification
/// failure may leave the newly created file for inspection, but returns no
/// successful export. The output never receives a preparation receipt.
pub fn export(plan: ExportPlan) -> Result<PathBuf> {
    copy(plan, |_| Ok(()))
}

#[cfg(test)]
pub fn generated_export(
    plan: ExportPlan,
    before_final_reopen: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    copy(plan, before_final_reopen)
}

fn copy(
    plan: ExportPlan,
    before_final_reopen: impl FnOnce(&Path) -> Result<()>,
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
    let (_pin, written) = private::write_pinned(&destination.dir, &name, &bytes)?;
    before_final_reopen(&plan.destination())?;
    // A new exact spelling reopen, while both source and copy are pinned.
    let final_file = open_file(&destination.dir, &name)?;
    let (actual, readback) = read_open_regular(&final_file)?;
    let reopened_dir = crate::flow::picker_locations::open_directory(&plan.directory)?;
    if reopened_dir.dir.identity != plan.directory_identity
        || actual != written
        || actual.identity == source.item.record.archive.identity
        || actual.sha256 != source.item.record.archive.sha256
        || readback != bytes
        || !source
            .output
            .is_proven_absent(&format!("stage-complete-{}.json", plan.operation))?
    {
        return Err("final export verification differs".into());
    }
    // The exact bytes have already passed the independent archive reader.
    Ok(plan.destination())
}
