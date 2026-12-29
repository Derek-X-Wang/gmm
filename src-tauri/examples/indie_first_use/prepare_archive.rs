//! Prepare an archive from the actual ordinary ZIP install receipt.
//! A session provider must own the installation's cooperating writers for
//! the entire call. The standalone example cannot establish that today.

use super::*;
use crate::uninstall_archive::{self, Layout, Mode, Phase, SaveSelection};
use crate::uninstall_guard::{Current, Operation, Save, Session};
use std::fs::File;

#[path = "archive_export.rs"]
#[allow(dead_code)] // Source-only experiment; no application or example command.
pub mod archive_export;

#[path = "completed_archive.rs"]
mod completed_archive;

#[path = "reinstall_suggestion.rs"]
#[allow(dead_code)] // Reusable read-only experiment; no command consumes it yet.
pub mod reinstall_suggestion;

// Version 1 prepare records are historical only. Version 2 is incomplete
// unless its exact fingerprint is bound by the create-only completion at
// complete-<operation>.json. A staged completion is never an observation.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingReceipt {
    version: u32,
    completed: bool,
    operation: String,
    installation: Fingerprint,
    root: FileIdentity,
    content: FileIdentity,
    original: Fingerprint,
    idle_generation: u64,
    mode: Mode,
    save: Save,
    output: FileIdentity,
    archive_name: String,
    archive: Fingerprint,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionReceipt {
    version: u32,
    completed: bool,
    operation: String,
    pending: Fingerprint,
}

// This value exists only inside the operation that wrote and read back both
// records. The pending and staged completion handles deny writes/replacement.
struct PendingPublication {
    _pending: File,
    stage: File,
    stage_identity: FileIdentity,
    stage_name: String,
    completion_name: String,
}

impl PendingPublication {
    fn publish(self, output: &AnchoredDir) -> Result<()> {
        // The anchored, no-overwrite rename is the sole historical commit
        // point. Before it, even a fully synced stage is incomplete history.
        // Keep the pending handle pinned through the commit. The generated
        // next-step proof independently checks the committed pair afterward.
        drop(self.stage);
        output
            .rename_no_overwrite(
                &self.stage_name,
                self.stage_identity,
                false,
                &self.completion_name,
            )
            .map_err(|error| format!("completion publish failed: {error:?}").into())
    }
}

fn readback<T: serde::de::DeserializeOwned + PartialEq>(
    output: &AnchoredDir,
    name: &str,
    written: &Fingerprint,
    bytes: &[u8],
    expected: &T,
) -> Result<File> {
    let file = private::open_file(output, name)?;
    let (actual, readback) = read_open_regular(&file)?;
    if *written != actual
        || Path::new(&normalized_handle_path(&file)?) != output.path.join(name)
        || bytes != readback
        || serde_json::from_slice::<T>(&readback)? != *expected
    {
        return Err("private preparation receipt readback differs".into());
    }
    Ok(file)
}

#[derive(Clone, Copy)]
enum Scope<'a> {
    None,
    Selected(&'a str),
}

// This seam deliberately has no normal idle constructor. The separate State
// experiment's running.lock belongs to a different receipt and launch path.
// Neither it nor the GMM data-directory lock establishes this install's state.
#[cfg(test)]
type HeldObservation<'a> = dyn FnMut(&Path) -> Result<u64> + 'a;

enum Fence<'a> {
    Unavailable(std::marker::PhantomData<&'a ()>),
    #[cfg(test)]
    #[allow(dead_code)] // The test-target example itself does not invoke the gate.
    Generated(&'a GeneratedSession),
    #[cfg(test)]
    #[allow(dead_code)] // The native integration test supplies fresh held observations.
    Observed(std::cell::RefCell<&'a mut HeldObservation<'a>>),
}

impl Fence<'_> {
    fn session(&self, _path: &Path) -> Result<Session> {
        match self {
            #[cfg(test)]
            Self::Generated(gate) => Ok(gate.state.borrow().clone()),
            #[cfg(test)]
            Self::Observed(observe) => observe.borrow_mut()(_path).map(Session::Idle),
            Self::Unavailable(_) => {
                Err("prepare refused: no trusted ZIP installation session fence".into())
            }
        }
    }
}

// Only the generated-data test crate can create this gate. The caller holds
// its mutex guard through the command; the fixture has no launched program
// or other cooperating writer. This says nothing about outside processes.
#[cfg(test)]
pub struct GeneratedSession {
    state: std::cell::RefCell<Session>,
}

#[cfg(test)]
#[allow(dead_code)] // Called by the generated integration test.
impl GeneratedSession {
    pub fn new(state: Session) -> Self {
        Self {
            state: std::cell::RefCell::new(state),
        }
    }

    pub fn set(&self, state: Session) {
        *self.state.borrow_mut() = state;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Checkpoint {
    Published,
    BeforePersist,
    BeforeReadback,
    BeforeFinalRecheck,
    #[cfg(test)]
    BeforeNotice,
}

/// Ordinary command path. The session gate fails before opening even a
/// valid installation, so unknown authority cannot create a stage or receipt.
pub fn command(path: &Path, mode: &str, name: &str, choice: &[&str]) -> Result<()> {
    dispatch(
        path,
        mode,
        name,
        choice,
        Fence::Unavailable(std::marker::PhantomData),
        |_, _| Ok(()),
    )
}

#[cfg(test)]
#[allow(dead_code)] // Called by the generated integration test.
pub fn generated_command(
    path: &Path,
    mode: &str,
    name: &str,
    choice: &[&str],
    gate: &std::sync::MutexGuard<'_, GeneratedSession>,
    checkpoint: impl FnMut(Checkpoint, &str) -> Result<()>,
) -> Result<()> {
    dispatch(path, mode, name, choice, Fence::Generated(gate), checkpoint)
}

/// The test controller lends its continuously held owner, reobserved on
/// every authority check. Only the closed generated fixture uses this seam.
#[cfg(test)]
#[allow(dead_code)]
pub fn observed_command(
    path: &Path,
    mode: &str,
    name: &str,
    choice: &[&str],
    mut observe: impl FnMut(&Path) -> Result<u64>,
    checkpoint: impl FnMut(Checkpoint, &str) -> Result<()>,
) -> Result<()> {
    dispatch(
        path,
        mode,
        name,
        choice,
        Fence::Observed(std::cell::RefCell::new(&mut observe)),
        checkpoint,
    )
}

fn dispatch(
    path: &Path,
    mode: &str,
    name: &str,
    choice: &[&str],
    fence: Fence<'_>,
    checkpoint: impl FnMut(Checkpoint, &str) -> Result<()>,
) -> Result<()> {
    let mode = match mode {
        "game-and-save" => Mode::GameAndSave,
        "save-only" => Mode::SaveOnly,
        _ => return Err("explicitly choose game-and-save or save-only".into()),
    };
    let scope = match choice {
        ["--no-save"] => Scope::None,
        ["--save", relative] => Scope::Selected(relative),
        _ => return Err("explicitly confirm --no-save or --save CONTENT_RELATIVE".into()),
    };
    if mode == Mode::SaveOnly && matches!(scope, Scope::None) {
        return Err("save-only requires a selected save directory".into());
    }
    prepare(path, mode, name, scope, &fence, checkpoint)
}

/// The choice is explicit, local and relative to the installation. Arbitrary
/// external paths have no session/ownership contract in this experiment.
fn confirmed_save(root: &AnchoredDir, scope: Scope<'_>) -> Result<Save> {
    let Scope::Selected(relative) = scope else {
        return Ok(Save::ConfirmedNone);
    };
    archive::Budget::default().charge(relative)?;
    let mut parts = relative.split('/');
    let top = parts.next().ok_or("missing save root")?;
    let inside = top == CONTENT;
    if !inside && top != "external" {
        return Err("unsupported save path; confirm content/RELATIVE or external/RELATIVE".into());
    }
    let mut dirs = vec![private::open_directory(root, top)?];
    for part in parts {
        let parent = dirs.last().ok_or("missing save parent")?;
        dirs.push(uninstall_archive::source_dir(parent, part, !inside)?);
    }
    let identity = dirs.last().ok_or("missing save directory")?.identity;
    if inside {
        let relative = relative
            .strip_prefix("content/")
            .ok_or("choose a directory within content")?;
        Ok(Save::Inside {
            path: format!("game/{relative}"),
            identity,
        })
    } else {
        Ok(Save::Outside {
            path: relative.to_owned(),
            identity,
        })
    }
}

fn current(
    install: &Installed,
    path: &Path,
    scope: Scope<'_>,
    fence: &Fence<'_>,
) -> Result<Current> {
    let session = fence.session(path)?;
    if !matches!(session, Session::Idle(_)) {
        return Err("prepare refused: session is pending, running or unverified".into());
    }
    let opened = Installed::open(path)?;
    if opened.record != install.record || opened.receipt != install.receipt {
        return Err("installation receipt changed".into());
    }
    if opened.record.gmm_archive_v1.is_some() || opened.record.save_import.is_some() {
        return Err("prepare supports the ordinary ZIP installation only".into());
    }
    let content = private::open_directory(&opened.root.dir, CONTENT)?;
    if content.identity != opened.record.content {
        return Err("installed content identity changed".into());
    }
    let copy = private::open_file(&opened.root.dir, ARCHIVE)?;
    let (original, _) = read_open_regular(&copy)?;
    if original.sha256 != opened.record.archive_sha256 {
        return Err("private original ZIP differs from install receipt".into());
    }
    Ok(Current {
        owner: opened.record.root,
        game: content.identity,
        original,
        session,
        save: confirmed_save(&opened.root.dir, scope)?,
    })
}

fn prepare(
    path: &Path,
    mode: Mode,
    name: &str,
    scope: Scope<'_>,
    fence: &Fence<'_>,
    checkpoint: impl FnMut(Checkpoint, &str) -> Result<()>,
) -> Result<()> {
    if !matches!(fence.session(path)?, Session::Idle(_)) {
        return Err("prepare refused: session is pending, running or unverified".into());
    }
    let install = Installed::open(path)?;
    let initial = current(&install, path, scope, fence)?;
    let output = private::open_directory(&install.root.dir, "archives")?;
    let guard = Operation::begin_in(
        &install.root.dir,
        Layout::Installation,
        initial.clone(),
        Some(mode),
        name,
    )?;
    let preparation = Preparation {
        path,
        mode,
        name,
        scope,
        fence,
        install: &install,
        initial: &initial,
        output: &output,
    };
    preparation.run(guard, checkpoint, |pending, _| pending.publish(&output))
}

struct Preparation<'a, 'f> {
    path: &'a Path,
    mode: Mode,
    name: &'a str,
    scope: Scope<'a>,
    fence: &'a Fence<'f>,
    install: &'a Installed,
    initial: &'a Current,
    output: &'a AnchoredDir,
}

impl Preparation<'_, '_> {
    fn current(&self) -> Result<Current> {
        current(self.install, self.path, self.scope, self.fence)
    }

    fn run(
        &self,
        guard: Operation<'_>,
        checkpoint: impl FnMut(Checkpoint, &str) -> Result<()>,
        finish: impl FnOnce(PendingPublication, &Operation<'_>) -> Result<()>,
    ) -> Result<()> {
        self.run_then(guard, checkpoint, finish, |_, ()| Ok(()))
    }

    fn run_then<T>(
        &self,
        mut guard: Operation<'_>,
        mut checkpoint: impl FnMut(Checkpoint, &str) -> Result<()>,
        finish: impl FnOnce(PendingPublication, &Operation<'_>) -> Result<T>,
        after_close: impl FnOnce(&Operation<'_>, T) -> Result<()>,
    ) -> Result<()> {
        let Self {
            mode,
            name,
            install,
            initial,
            output,
            ..
        } = *self;
        let Session::Idle(idle_generation) = initial.session else {
            return Err("prepare refused: session is not idle".into());
        };
        let operation = Ulid::new().to_string();
        let receipt_name = format!("prepare-{operation}.json");
        let selected = match &initial.save {
            Save::ConfirmedNone => SaveSelection::NoSave,
            Save::Inside { path, .. } | Save::Outside { path, .. } => SaveSelection::Selected(path),
            Save::Unknown => return Err("save selection is unknown".into()),
        };
        // The receipt's original handle and the output directory stay open, as
        // does the caller's fence, through writer publish and receipt readback.
        let result = (|| {
            uninstall_archive::write_to(
                &install.root.dir,
                Layout::Installation,
                mode,
                selected,
                output,
                name,
                |phase, dir, stage| {
                    if phase == Phase::StageVerified {
                        if self.current()? != *initial {
                            return Err("authority changed before archive publication".into());
                        }
                        guard.observe_stage(mode, selected, dir, stage)?;
                    }
                    Ok(())
                },
            )?;
            checkpoint(Checkpoint::Published, &receipt_name)?;
            guard.record_verified_then(
                || self.current(),
                |_, archive| {
                    let receipt = PendingReceipt {
                        version: 2,
                        completed: false,
                        operation: operation.clone(),
                        installation: install.receipt.clone(),
                        root: initial.owner,
                        content: initial.game,
                        original: initial.original.clone(),
                        idle_generation,
                        mode,
                        save: initial.save.clone(),
                        output: output.identity,
                        archive_name: name.to_owned(),
                        archive: archive.clone(),
                    };
                    checkpoint(Checkpoint::BeforePersist, &receipt_name)?;
                    if self.current()? != *initial {
                        return Err("authority changed before receipt write".into());
                    }
                    let bytes = serde_json::to_vec(&receipt)?;
                    let written = private::write_file(output, &receipt_name, &bytes)?;
                    checkpoint(Checkpoint::BeforeReadback, &receipt_name)?;
                    let pending = readback(output, &receipt_name, &written, &bytes, &receipt)?;
                    let completion_name = format!("complete-{operation}.json");
                    let stage_name = format!("stage-complete-{operation}.json");
                    let completion = CompletionReceipt {
                        version: 2,
                        completed: true,
                        operation,
                        pending: written,
                    };
                    let bytes = serde_json::to_vec(&completion)?;
                    let written = private::write_file(output, &stage_name, &bytes)?;
                    let stage = readback(output, &stage_name, &written, &bytes, &completion)?;
                    checkpoint(Checkpoint::BeforeFinalRecheck, &completion_name)?;
                    Ok(PendingPublication {
                        _pending: pending,
                        stage,
                        stage_identity: written.identity,
                        stage_name,
                        completion_name,
                    })
                },
                finish,
                after_close,
            )
        })();
        result.map_err(|error| format!("archive preparation incomplete: {error}").into())
    }
}

#[cfg(test)]
#[path = "prepare_uninstall.rs"]
#[allow(dead_code)] // Only the closed generated native integration fixture calls this.
pub mod prepare_uninstall;
