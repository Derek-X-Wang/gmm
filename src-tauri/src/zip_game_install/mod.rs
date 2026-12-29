//! Backend for a fresh local ZIP game installation on Windows.
//!
//! The installed receipts are the same ones used by the existing ZIP example.
//! A trusted app adapter must keep the opaque inspection and plan in Rust,
//! show their exact paths and inventory, and call `install` only after an
//! affirmative user confirmation of that plan. This module has no IPC handler.

mod archive;
mod common;
pub(crate) mod picker_locations;
mod private;
mod receipt;
mod windows_files;

use std::path::{Path, PathBuf};

use serde::Serialize;
use ulid::Ulid;

use crate::command_error::{CommandError, CommandResult};
use crate::core::error::SurfaceFailureKind;
use common::{check_plain_zip, plan, Held, ReadLimitExceeded, Source};
use receipt::{components, is_exe, publish, stage_plain, Installed, INSTALL_RECEIPT};
use windows_files::{sha256_hex, FileIdentity, Fingerprint};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ARCHIVE: &str = "archive.zip";
const CONTENT: &str = "content";

fn surface<T>(result: Result<T>) -> CommandResult<T> {
    result.map_err(|error| CommandError::other(error.to_string()))
}

/// Read-only preview. Private fields and the absence of Deserialize keep the
/// source witness on the Rust side of a future command adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Inspection {
    source_path: PathBuf,
    archive_sha256: String,
    directories: Vec<String>,
    files: Vec<String>,
    candidates: Vec<String>,
    #[serde(skip)]
    source: FileIdentity,
}

impl Inspection {
    pub fn archive_sha256(&self) -> &str {
        &self.archive_sha256
    }

    pub fn directories(&self) -> &[String] {
        &self.directories
    }

    pub fn files(&self) -> &[String] {
        &self.files
    }

    pub fn candidates(&self) -> &[String] {
        &self.candidates
    }

    fn read(source: &Source, path: &Path) -> Result<Self> {
        check_plain_zip(&source.bytes)?;
        let (directories, files) = plan(path)?;
        let candidates = files.iter().filter(|file| is_exe(file)).cloned().collect();
        Ok(Self {
            source_path: path.to_owned(),
            archive_sha256: sha256_hex(&source.bytes),
            directories,
            files,
            candidates,
            source: source.identity,
        })
    }

    fn recheck(&self) -> Result<Source> {
        let source = Source::open(&self.source_path)?;
        if Self::read(&source, &self.source_path)? != *self {
            return Err("the inspected ZIP changed; inspect it again".into());
        }
        Ok(source)
    }
}

pub fn inspect(zip: &Path) -> CommandResult<Inspection> {
    let source = Source::open(zip).map_err(|error| CommandError {
        kind: if error.is::<ReadLimitExceeded>() {
            SurfaceFailureKind::ZipArchiveTooLarge
        } else {
            SurfaceFailureKind::ZipSourceUnavailable
        },
        message: error.to_string(),
    })?;
    Inspection::read(&source, zip).map_err(|error| CommandError {
        kind: SurfaceFailureKind::ZipArchiveRejected,
        message: error.to_string(),
    })
}

/// The exact fresh child under the selected existing parent. This value is
/// intentionally neither deserializable nor cloneable. Discarding it cancels
/// the request without touching the filesystem.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPlan {
    inspection: Inspection,
    destination: PathBuf,
    parent_path: PathBuf,
    #[serde(skip)]
    parent_identity: FileIdentity,
    #[serde(skip)]
    final_name: String,
    #[serde(skip)]
    stage_name: String,
}

impl InstallPlan {
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    fn check_parent(&self, parent: &Held) -> CommandResult<()> {
        if parent.dir.identity != self.parent_identity {
            return Err(CommandError {
                kind: SurfaceFailureKind::ZipParentRejected,
                message: "the selected parent changed; choose the location again".into(),
            });
        }
        refuse_nested(parent).map_err(|error| CommandError {
            kind: SurfaceFailureKind::ZipParentRejected,
            message: error.to_string(),
        })?;
        let absent = |name: &str| {
            parent
                .dir
                .is_proven_absent(name)
                .map_err(|error| CommandError {
                    kind: SurfaceFailureKind::ZipParentRejected,
                    message: error.to_string(),
                })
        };
        if !absent(&self.final_name)? || !absent(&self.stage_name)? {
            return Err(CommandError {
                kind: SurfaceFailureKind::ZipDestinationOccupied,
                message: "the planned installation or staging name already exists".into(),
            });
        }
        Ok(())
    }
}

fn refuse_nested(parent: &Held) -> Result<()> {
    for directory in std::iter::once(&parent.dir).chain(&parent.above) {
        let reserved = directory.path.file_name().is_some_and(|name| {
            let name = name.to_string_lossy().to_ascii_lowercase();
            name.starts_with("zip-install-") || name.starts_with("stage-zip-install-")
        });
        if reserved
            || !directory.is_proven_absent(INSTALL_RECEIPT)?
            || !directory.is_proven_absent("first-use-state-v1.json")?
        {
            return Err("choose a parent outside previous installations and stages".into());
        }
    }
    Ok(())
}

/// Prepare the exact fresh location for review. Neither this nor inspection
/// writes a stage, receipt, selection, settings, or any other data.
pub fn plan_install(inspection: &Inspection, parent_path: &Path) -> CommandResult<InstallPlan> {
    let _source = inspection.recheck().map_err(|error| CommandError {
        kind: SurfaceFailureKind::ZipSourceChanged,
        message: error.to_string(),
    })?;
    let parent = Held::open(parent_path).map_err(|error| CommandError {
        kind: SurfaceFailureKind::ZipParentRejected,
        message: error.to_string(),
    })?;
    let token = Ulid::new();
    let final_name = format!("zip-install-{token}");
    let plan = InstallPlan {
        inspection: inspection.clone(),
        destination: parent_path.join(&final_name),
        parent_path: parent_path.to_owned(),
        parent_identity: parent.dir.identity,
        final_name,
        stage_name: format!("stage-zip-install-{token}"),
    };
    plan.check_parent(&parent)?;
    Ok(plan)
}

/// Consume a reviewed plan. Confirmation is an internal Rust caller's decision,
/// not proof of human consent from an IPC boolean. Every input is checked again
/// before the first write. A failure during staging retains only new content.
pub fn install(accepted: InstallPlan, confirmed: bool) -> CommandResult<InstallationView> {
    surface((|| {
        if !confirmed {
            return Err("installation was not confirmed".into());
        }
        let source = accepted.inspection.recheck()?;
        let parent = Held::open(&accepted.parent_path)?;
        accepted.check_parent(&parent)?;
        let planned = (accepted.inspection.directories, accepted.inspection.files);
        let staged = stage_plain(&source, &parent, &accepted.stage_name, &planned)?;
        let path = publish(
            source,
            parent,
            &accepted.stage_name,
            &accepted.final_name,
            staged,
            None,
            || {},
        )?;
        InstallationView::read(&Installed::open(&path)?)
    })())
}

/// Read-only receipt view with a private witness for a subsequent selection.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationView {
    installation: PathBuf,
    source_path: String,
    archive_sha256: String,
    candidates: Vec<String>,
    selected: Option<String>,
    #[serde(skip)]
    receipt: Fingerprint,
}

impl InstallationView {
    fn read(installed: &Installed) -> Result<Self> {
        let record = &installed.record;
        if record.gmm_archive_v1.is_some() || record.save_import.is_some() {
            return Err("expected an ordinary local ZIP installation".into());
        }
        let content = private::open_directory(&installed.root.dir, CONTENT)?;
        if content.identity != record.content {
            return Err("installed directory ownership changed".into());
        }
        let candidates: Vec<_> = record
            .candidates
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        if candidates.len() > archive::MAX_ENTRIES
            || candidates.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err("invalid installation candidate inventory".into());
        }
        let mut budget = archive::Budget::default();
        for candidate in &candidates {
            budget.charge(candidate)?;
            components(candidate)?;
        }
        // Reopening a selection verifies the exact file and directory identities.
        let selected = installed
            .selection()?
            .map(|program| installed.pin(&program).map(|pinned| pinned.candidate.path))
            .transpose()?;
        let installation = PathBuf::from(
            record
                .root_path
                .strip_prefix(r"\\?\")
                .ok_or("expected local path")?,
        );
        Ok(Self {
            installation,
            source_path: record.source_path.clone(),
            archive_sha256: record.archive_sha256.clone(),
            candidates,
            selected,
            receipt: installed.receipt.clone(),
        })
    }

    pub fn installation(&self) -> &Path {
        &self.installation
    }

    pub fn candidates(&self) -> &[String] {
        &self.candidates
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }
}

pub fn reopen(installation: &Path) -> CommandResult<InstallationView> {
    surface(Installed::open(installation).and_then(|installed| InstallationView::read(&installed)))
}

/// Refresh the view only if it still describes the same receipt. Selection
/// lives separately, so an already-persisted selection is visible on retry.
pub(super) fn reopen_same(view: &InstallationView) -> CommandResult<InstallationView> {
    let current = reopen(&view.installation)?;
    if current.receipt != view.receipt {
        return Err(CommandError::other(
            "the installation changed; reopen its candidates",
        ));
    }
    Ok(current)
}

/// Persist an exact candidate from the reviewed installation. The same receipt
/// must still own the path; selecting the same candidate twice is idempotent.
pub fn select(view: &InstallationView, program: &str) -> CommandResult<InstallationView> {
    surface((|| {
        let installed = Installed::open(&view.installation)?;
        if installed.receipt != view.receipt {
            return Err("the installation changed; reopen its candidates".into());
        }
        let current = InstallationView::read(&installed)?;
        if !current
            .candidates
            .iter()
            .any(|candidate| candidate == program)
        {
            return Err("not an exact installed EXE candidate".into());
        }
        installed.select(program)?;
        InstallationView::read(&installed)
    })())
}
