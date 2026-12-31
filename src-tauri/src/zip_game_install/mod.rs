//! Backend for a fresh local ZIP game installation on Windows.
//!
//! The installed receipts are the same ones used by the existing ZIP example.
//! App adapters keep the opaque inspection and plan in Rust and confirm that
//! exact plan. The standalone CLI describes a fresh plan and reconstructs it
//! from checked paths and identities before accepting explicit confirmation.
//! This module has no IPC handler; `crate::zip_game_action` adapts the native
//! dialog flow for the desktop window.

mod archive;
pub(crate) mod archive_copy;
mod archive_inspection;
mod archive_installed;
pub use archive_installed::{
    inspect_archive_installed, inspect_paired_installed, plan_archive_selection,
    plan_paired_selection, preview_save_collisions, select_archive_confirmed,
    select_paired_confirmed, ArchiveInstalledView, ArchiveSelectionReview, PairedInstalledView,
    PairedSelectionReview, SaveCollisionPreview,
};
mod verified_export;
pub use archive_inspection::{inspect_archive, ArchiveInspection};
mod common;
mod fresh;
pub(crate) mod picker_locations;
mod private;
mod receipt;
mod reinstall_archive;
mod reinstall_layout;
mod reinstall_preview;
pub use reinstall_preview::{
    preview_reinstall, reinstall_confirmed, reinstall_pair_confirmed, ReinstallPreview,
    ReinstalledArchive, SaveChoice,
};
mod session;
mod session_records;
mod stream;
pub use session::{historical_session_end, PlayReservation, PlaySessions};
pub(crate) use session::{PlayAcknowledgement, PlayPreflightFailure, QualifiedPlayAdapter};
pub use session_records::HistoricalSessionEnd;
#[cfg(test)]
mod fresh_tests;
#[cfg(test)]
mod tests;
mod windows_files;

use std::path::{Path, PathBuf};

use serde::Serialize;
use ulid::Ulid;

use crate::command_error::{CommandError, CommandResult};
use crate::core::error::SurfaceFailureKind;
use common::{check_plain_zip, refuse_nested, Held, HeldArchive as _, Source};
use fresh::{stage_plain, FreshSource};
use receipt::{
    components, is_exe, publish, receipt_failure, receipt_io, write_archive_file, HeldSelection,
    Installed, Pinned, PublishPhase,
};
use windows_files::{sha256_hex, FileIdentity, Fingerprint, READ_LIMIT};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ARCHIVE: &str = "archive.zip";
const CONTENT: &str = "content";
pub const STANDALONE_SCOPE: &str = "ordinaryLocalZipInstallV1";
const SELECTION_SCOPE: &str = "ordinaryLocalZipInitialSelectionV1";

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

    fn of(source: &FreshSource) -> Self {
        Self {
            source_path: source.path().into(),
            archive_sha256: source.sha256(),
            directories: source.directories().to_vec(),
            files: source.files().cloned().collect(),
            candidates: source
                .files()
                .filter(|file| is_exe(file))
                .cloned()
                .collect(),
            source: source.identity(),
        }
    }

    fn recheck(&self) -> Result<FreshSource> {
        let source = FreshSource::open(&self.source_path)?;
        if Self::of(&source) != *self {
            return Err("the inspected ZIP changed; inspect it again".into());
        }
        Ok(source)
    }
}

pub fn inspect(zip: &Path) -> CommandResult<Inspection> {
    FreshSource::open(zip).map(|source| Inspection::of(&source))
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
    #[serde(skip)]
    install_id: Ulid,
}

impl InstallPlan {
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    fn attempt_name(&self) -> String {
        format!("zip-install-attempt-{}.claim", self.install_id)
    }

    fn confirmation_sha256(&self) -> CommandResult<String> {
        // Only our freshly inspected, native-identity-bound plan contributes to
        // this digest. The caller never supplies inventory or identity fields.
        let bytes = serde_json::to_vec(&(
            STANDALONE_SCOPE,
            &self.inspection.source_path,
            self.inspection.source,
            &self.inspection.archive_sha256,
            &self.parent_path,
            self.parent_identity,
            self.install_id.to_string(),
            &self.final_name,
            &self.stage_name,
            self.attempt_name(),
            &self.inspection.directories,
            &self.inspection.files,
            &self.inspection.candidates,
        ))
        .map_err(|error| CommandError::other(error.to_string()))?;
        Ok(sha256_hex(&bytes))
    }

    fn check_parent(&self, parent: &Held, standalone: bool) -> CommandResult<()> {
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
        if !absent(&self.final_name)?
            || !absent(&self.stage_name)?
            || (standalone && !absent(&self.attempt_name())?)
        {
            return Err(CommandError {
                kind: SurfaceFailureKind::ZipDestinationOccupied,
                message: if standalone {
                    "a planned installation, staging or attempt name already exists"
                } else {
                    "the planned installation or staging name already exists"
                }
                .into(),
            });
        }
        Ok(())
    }
}

/// Prepare the exact fresh location for review. Neither this nor inspection
/// writes a stage, receipt, selection, settings, or any other data.
pub fn plan_install(inspection: &Inspection, parent_path: &Path) -> CommandResult<InstallPlan> {
    plan_install_with_id(inspection, parent_path, Ulid::new(), false)
}

fn recheck_source(inspection: &Inspection) -> CommandResult<FreshSource> {
    inspection.recheck().map_err(|error| CommandError {
        kind: SurfaceFailureKind::ZipSourceChanged,
        message: error.to_string(),
    })
}

/// Refuse before the first write. The volume is measured again while staging:
/// this observation reserves nothing.
fn require_space(source: &FreshSource, parent: &Held) -> CommandResult<()> {
    source
        .require_space(&parent.dir)
        .map_err(|error| CommandError {
            kind: SurfaceFailureKind::ZipSpaceUnavailable,
            message: format!("Nothing was written: {error}."),
        })
}

fn open_parent(parent_path: &Path) -> CommandResult<Held> {
    Held::open(parent_path).map_err(|error| CommandError {
        kind: SurfaceFailureKind::ZipParentRejected,
        message: error.to_string(),
    })
}

fn plan_install_with_id(
    inspection: &Inspection,
    parent_path: &Path,
    token: Ulid,
    standalone: bool,
) -> CommandResult<InstallPlan> {
    let source = recheck_source(inspection)?;
    let parent = open_parent(parent_path)?;
    let final_name = format!("zip-install-{token}");
    let plan = InstallPlan {
        inspection: inspection.clone(),
        destination: parent_path.join(&final_name),
        parent_path: parent_path.to_owned(),
        parent_identity: parent.dir.identity,
        final_name,
        stage_name: format!("stage-zip-install-{token}"),
        install_id: token,
    };
    plan.check_parent(&parent, standalone)?;
    require_space(&source, &parent)?;
    Ok(plan)
}

/// Review information only. No plan or authority is deserialized from this
/// description. Each review has a fresh ID and reserves nothing.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandaloneReview {
    install_id: String,
    destination: PathBuf,
    stage_path: PathBuf,
    attempt_path: PathBuf,
    scope: &'static str,
    requires_confirmation: bool,
    confirmation_sha256: String,
}

pub fn plan_standalone(
    inspection: &Inspection,
    parent_path: &Path,
) -> CommandResult<StandaloneReview> {
    let plan = plan_install_with_id(inspection, parent_path, Ulid::new(), true)?;
    let confirmation_sha256 = plan.confirmation_sha256()?;
    Ok(StandaloneReview {
        install_id: plan.install_id.to_string(),
        stage_path: parent_path.join(&plan.stage_name),
        attempt_path: parent_path.join(plan.attempt_name()),
        destination: plan.destination,
        scope: STANDALONE_SCOPE,
        requires_confirmation: true,
        confirmation_sha256,
    })
}

/// Reconstruct the exact reviewed standalone operation. A confirmation hash
/// binds a caller's explicit consent to this operation, but is not authority
/// over any filesystem object. Native checks still precede every write.
pub fn install_confirmed(
    archive: &Path,
    parent: &Path,
    install_id: &str,
    confirmation: &str,
) -> CommandResult<InstallationView> {
    install_confirmed_with_hook(archive, parent, install_id, confirmation, |_| Ok(()))
}

fn install_confirmed_with_hook(
    archive: &Path,
    parent: &Path,
    install_id: &str,
    confirmation: &str,
    checkpoint: impl FnMut(PublishPhase) -> Result<()>,
) -> CommandResult<InstallationView> {
    let token = Ulid::from_string(install_id)
        .ok()
        .filter(|id| id.to_string() == install_id)
        .ok_or_else(changed_plan)?;
    if confirmation.len() != 64 || !confirmation.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(changed_plan());
    }
    let inspection = inspect(archive)?;
    let plan = plan_install_with_id(&inspection, parent, token, true)?;
    if !confirmation.eq_ignore_ascii_case(&plan.confirmation_sha256()?) {
        return Err(changed_plan());
    }
    install_plan(plan, Some(confirmation), checkpoint)
}

fn changed_plan() -> CommandError {
    CommandError {
        kind: SurfaceFailureKind::ZipPlanChanged,
        message: "the confirmed ZIP installation plan does not match".into(),
    }
}

/// Consume a reviewed plan. Confirmation is an internal Rust caller's decision,
/// not proof of human consent from an IPC boolean. Every input is checked again
/// before the first write. A failure during staging retains only new content.
/// The failure kind separates a refusal before any write from an uncertain one.
pub fn install(accepted: InstallPlan, confirmed: bool) -> CommandResult<InstallationView> {
    if !confirmed {
        return Err(CommandError::other("installation was not confirmed"));
    }
    install_plan(accepted, None, |_| Ok(()))
}

fn install_plan(
    accepted: InstallPlan,
    confirmation: Option<&str>,
    checkpoint: impl FnMut(PublishPhase) -> Result<()>,
) -> CommandResult<InstallationView> {
    let source = recheck_source(&accepted.inspection)?;
    let parent = open_parent(&accepted.parent_path)?;
    accepted.check_parent(&parent, confirmation.is_some())?;
    require_space(&source, &parent)?;
    let result = (|| -> Result<InstallationView> {
        // This is a denial-only attempt record, not a receipt or permission.
        // FILE_CREATE arbitrates concurrent replays in the same held parent.
        // Even an incomplete record stops a later attempt. Never remove it.
        let _attempt = confirmation
            .map(|digest| {
                let bytes = format!("{STANDALONE_SCOPE}\n{}\n", digest.to_ascii_lowercase());
                write_archive_file(&parent.dir, &accepted.attempt_name(), bytes.as_bytes())
            })
            .transpose()?;
        let staged = stage_plain(&source, &parent, &accepted.stage_name)?;
        let installed = publish(
            source,
            parent,
            &accepted.stage_name,
            &accepted.final_name,
            staged,
            None,
            checkpoint,
        )?;
        InstallationView::read(&installed)
    })();
    result.map_err(|error| {
        // Every write precedes the publishing rename, so a full volume means
        // that nothing was published.
        if stream::out_of_space(error.as_ref()) {
            return CommandError {
                kind: SurfaceFailureKind::ZipSpaceUnavailable,
                message: format!(
                    "The installation stopped before publication: {error}. Any attempt record \
                     and unfinished staging folder were kept."
                ),
            };
        }
        CommandError {
            kind: SurfaceFailureKind::ZipInstallUncertain,
            message: error.to_string(),
        }
    })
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
    #[serde(skip)]
    selection: Option<Fingerprint>,
}

impl InstallationView {
    fn read(installed: &Installed) -> Result<Self> {
        Self::read_held(installed).map(|(view, _, _)| view)
    }

    /// The view and the native evidence that produced it. Normal read-only
    /// callers discard the handles; a Play reservation keeps them.
    fn read_held(installed: &Installed) -> Result<(Self, HeldSelection, Option<Pinned>)> {
        use SurfaceFailureKind::*;
        let record = &installed.record;
        if record.gmm_archive_v1.is_some() || record.save_import.is_some() {
            return Err(receipt_failure(
                ZipInstallationUnsupported,
                "expected an ordinary local ZIP installation",
            ));
        }
        let content = private::open_directory(&installed.root.dir, CONTENT)
            .map_err(|error| receipt_io(error, ZipReceiptStale))?;
        if content.identity != record.content {
            return Err(receipt_failure(
                ZipReceiptStale,
                "installed directory ownership changed",
            ));
        }
        let candidates: Vec<_> = record
            .candidates
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        if candidates.len() > archive::INSTALL_LIMITS.entries
            || candidates.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(receipt_failure(
                ZipReceiptMalformed,
                "invalid installation candidate inventory",
            ));
        }
        let mut budget = archive::Budget::new(archive::INSTALL_LIMITS);
        for candidate in &candidates {
            budget
                .charge(candidate)
                .map_err(|error| receipt_failure(ZipReceiptMalformed, error))?;
            components(candidate).map_err(|error| receipt_failure(ZipReceiptMalformed, error))?;
        }
        // Reopening a selection verifies the exact file and directory identities.
        let selection = installed.hold_selection()?;
        let pinned = selection
            .program
            .as_deref()
            .map(|program| installed.pin(program))
            .transpose()?;
        let installation = PathBuf::from(
            record
                .root_path
                .strip_prefix(r"\\?\")
                .ok_or("expected local path")?,
        );
        let view = Self {
            installation,
            source_path: record.source_path.clone(),
            archive_sha256: record.archive_sha256.clone(),
            candidates,
            selected: selection.program.clone(),
            receipt: installed.receipt.clone(),
            selection: selection.fingerprint.clone(),
        };
        Ok((view, selection, pinned))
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
    Installed::open(installation)
        .and_then(|installed| InstallationView::read(&installed))
        .map_err(reopen_error)
}

fn reopen_error(error: Box<dyn std::error::Error>) -> CommandError {
    match error.downcast::<CommandError>() {
        Ok(classified) => *classified,
        Err(error) => CommandError {
            kind: SurfaceFailureKind::ZipReceiptUnreadable,
            message: error.to_string(),
        },
    }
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

/// A read-only description of one initial choice. Its digest binds consent to
/// freshly checked native receipt and candidate evidence. It is not a grant
/// of filesystem authority and is never deserialized by the backend.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionReview {
    #[serde(flatten)]
    view: InstallationView,
    candidate: String,
    scope: &'static str,
    requires_confirmation: bool,
    confirmation_sha256: String,
}

impl SelectionReview {
    fn read(installed: &Installed, program: &str) -> Result<Self> {
        use SurfaceFailureKind::*;
        let view = InstallationView::read(installed)?;
        if view.selected().is_some() {
            return Err(receipt_failure(
                ZipSelectionOccupied,
                "this installation already has a verified selection",
            ));
        }
        let pinned = installed.pin(program)?;
        let bytes = serde_json::to_vec(&(
            SELECTION_SCOPE,
            view.installation(),
            &view.receipt,
            view.selected(),
            &pinned.candidate,
        ))?;
        Ok(Self {
            view,
            candidate: program.into(),
            scope: SELECTION_SCOPE,
            requires_confirmation: true,
            confirmation_sha256: sha256_hex(&bytes),
        })
    }
}

pub fn plan_selection(installation: &Path, program: &str) -> CommandResult<SelectionReview> {
    let installed = Installed::open(installation).map_err(reopen_error)?;
    SelectionReview::read(&installed, program).map_err(reopen_error)
}

/// Confirm only the exact reviewed initial selection. Keep the receipt and
/// root pinned across reconstruction and the shared selection writer. The
/// writer itself rechecks the candidate and current selection, and uses native
/// create-only publication, so no concurrent choice can be overwritten.
/// A retained partial selection is unreadable/malformed and vetoes retry.
pub fn select_confirmed(
    installation: &Path,
    program: &str,
    confirmation: &str,
) -> CommandResult<InstallationView> {
    let installed = Installed::open(installation).map_err(reopen_error)?;
    let review = SelectionReview::read(&installed, program).map_err(reopen_error)?;
    if !confirmation.eq_ignore_ascii_case(&review.confirmation_sha256) {
        return Err(CommandError {
            kind: SurfaceFailureKind::ZipPlanChanged,
            message: "the confirmed initial selection does not match".into(),
        });
    }
    let uncertain = |message| CommandError {
        kind: SurfaceFailureKind::ZipSelectionUncertain,
        message,
    };
    let selected = select(&review.view, program).map_err(|error| uncertain(error.message))?;
    if selected.receipt != review.view.receipt || selected.selected() != Some(program) {
        return Err(uncertain(
            "the resulting selection could not be verified".into(),
        ));
    }
    Ok(selected)
}
