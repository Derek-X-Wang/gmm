//! Prepare an archive from the actual ordinary ZIP install receipt.
//! A session provider must own the installation's cooperating writers for
//! the entire call. The standalone example cannot establish that today.

use super::*;
use crate::uninstall_archive::{self, Layout, Mode, Phase, SaveSelection};
use crate::uninstall_guard::{Current, Operation, Save, Session};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PreparedReceipt {
    version: u32,
    operation: String,
    installation: Fingerprint,
    root: FileIdentity,
    content: FileIdentity,
    original: Fingerprint,
    mode: Mode,
    save: Save,
    archive_name: String,
    archive: Fingerprint,
}

#[derive(Clone, Copy)]
enum Scope<'a> {
    None,
    Selected(&'a str),
}

// This seam deliberately has no normal idle constructor. The separate State
// experiment's running.lock belongs to a different receipt and launch path.
// Neither it nor the GMM data-directory lock establishes this install's state.
enum Fence<'a> {
    Unavailable(std::marker::PhantomData<&'a ()>),
    #[cfg(test)]
    #[allow(dead_code)] // The test-target example itself does not invoke the gate.
    Generated(&'a GeneratedSession),
}

impl Fence<'_> {
    fn session(&self) -> Result<Session> {
        match self {
            #[cfg(test)]
            Self::Generated(gate) => Ok(gate.state.borrow().clone()),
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
    let session = fence.session()?;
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
    mut checkpoint: impl FnMut(Checkpoint, &str) -> Result<()>,
) -> Result<()> {
    if !matches!(fence.session()?, Session::Idle(_)) {
        return Err("prepare refused: session is pending, running or unverified".into());
    }
    let install = Installed::open(path)?;
    let initial = current(&install, path, scope, fence)?;
    let output = private::open_directory(&install.root.dir, "archives")?;
    let operation = Ulid::new().to_string();
    let receipt_name = format!("prepare-{operation}.json");
    let mut guard = Operation::begin_in(
        &install.root.dir,
        Layout::Installation,
        initial.clone(),
        Some(mode),
        name,
    )?;
    let selected = match &initial.save {
        Save::ConfirmedNone => SaveSelection::NoSave,
        Save::Inside { path, .. } | Save::Outside { path, .. } => SaveSelection::Selected(path),
        Save::Unknown => return Err("save selection is unknown".into()),
    };
    // The receipt's original handle and the output directory stay open, as
    // does the caller's fence, through writer publish and receipt readback.
    let mut receipt_pin = None;
    let result = (|| -> Result<()> {
        uninstall_archive::write_in(
            &install.root.dir,
            Layout::Installation,
            mode,
            selected,
            name,
            |phase, dir, stage| {
                if phase == Phase::StageVerified {
                    guard.observe_stage(mode, selected, dir, stage)?;
                }
                receipt_pin = Some(file);
                Ok(())
            },
        )?;
        checkpoint(Checkpoint::Published, &receipt_name)?;
        guard.record_verified(
            || current(&install, path, scope, fence),
            |_, archive| {
                let receipt = PreparedReceipt {
                    version: 1,
                    operation,
                    installation: install.receipt.clone(),
                    root: initial.owner,
                    content: initial.game,
                    original: initial.original.clone(),
                    mode,
                    save: initial.save.clone(),
                    archive_name: name.to_owned(),
                    archive: archive.clone(),
                };
                checkpoint(Checkpoint::BeforePersist, &receipt_name)?;
                if current(&install, path, scope, fence)? != initial {
                    return Err("authority changed before receipt write".into());
                }
                let bytes = serde_json::to_vec(&receipt)?;
                let written = private::write_file(&output, &receipt_name, &bytes)?;
                checkpoint(Checkpoint::BeforeReadback, &receipt_name)?;
                let file = private::open_file(&output, &receipt_name)?;
                let (actual, readback) = read_open_regular(&file)?;
                if written != actual
                    || Path::new(&normalized_handle_path(&file)?) != output.path.join(&receipt_name)
                    || bytes != readback
                    || serde_json::from_slice::<PreparedReceipt>(&readback)? != receipt
                {
                    return Err("private preparation receipt readback differs".into());
                }
                receipt_pin = Some(file);
                Ok(())
            },
        )?;
        Ok(())
    })();
    drop(receipt_pin);
    result.map_err(|error| format!("archive preparation incomplete: {error}").into())
}
