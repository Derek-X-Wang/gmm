//! The desktop **Install ZIP game…** action.
//!
//! This adapter adds no installation policy. Rust runs the existing native
//! pickers, confirmation and shared create-only installation in
//! [`crate::zip_game_install_dialogs`], and keeps the resulting receipt view
//! here. The frontend supplies no path, plan, candidate or consent. It only
//! receives what to show: where the game was installed and which EXE, if any,
//! is selected. Nothing in this module starts a program.

#[cfg(windows)]
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use tauri::{Runtime, WebviewWindow};

use crate::command_error::{CommandError, CommandResult};
use crate::core::error::SurfaceFailureKind;
#[cfg(windows)]
use crate::zip_game_install::InstallationView;

/// A published installation, as the main window describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ZipGameInstalled {
    pub installation: String,
    pub executable: ZipGameExecutable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum ZipGameExecutable {
    /// The sole EXE, or the one the user picked in the native dialog.
    Selected { program: String },
    /// Several EXE files were installed and none has been picked.
    SelectionNeeded { candidates: usize },
    /// The ZIP contained no EXE.
    NoneFound,
}

/// The latest installation published from this window, held by Rust so an EXE
/// choice never needs a path from the frontend. It lasts until GMM closes.
#[derive(Default)]
pub struct ZipGameAction {
    #[cfg(windows)]
    installed: Mutex<Option<InstallationView>>,
}

/// Run one native installation. `None` means the user cancelled a dialog.
pub async fn install<R: Runtime>(
    window: &WebviewWindow<R>,
    action: &ZipGameAction,
) -> CommandResult<Option<ZipGameInstalled>> {
    #[cfg(windows)]
    {
        action.finish_install(crate::zip_game_install_dialogs::install(window).await)
    }
    #[cfg(not(windows))]
    {
        let _ = (window, action);
        Err(unsupported())
    }
}

/// Pick an EXE for the installation held above. Cancelling the native dialog
/// returns the same installation, still without a selection.
pub async fn choose_executable<R: Runtime>(
    window: &WebviewWindow<R>,
    action: &ZipGameAction,
) -> CommandResult<ZipGameInstalled> {
    #[cfg(windows)]
    {
        let held = action.current()?;
        finish_choice(crate::zip_game_install_dialogs::choose_executable(window, &held).await)
    }
    #[cfg(not(windows))]
    {
        let _ = (window, action);
        Err(unsupported())
    }
}

#[cfg(windows)]
impl ZipGameAction {
    fn held(&self) -> MutexGuard<'_, Option<InstallationView>> {
        self.installed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn current(&self) -> CommandResult<InstallationView> {
        self.held().clone().ok_or_else(|| {
            CommandError::other("There is no ZIP installation waiting for an EXE choice.")
        })
    }

    /// Only a verified, published installation replaces the held one. A
    /// cancelled or failed attempt leaves an earlier EXE choice available.
    pub(crate) fn finish_install(
        &self,
        result: CommandResult<Option<InstallationView>>,
    ) -> CommandResult<Option<ZipGameInstalled>> {
        let Some(view) = result.map_err(install_failure)? else {
            return Ok(None);
        };
        let installed = describe(&view);
        *self.held() = Some(view);
        Ok(Some(installed))
    }
}

#[cfg(windows)]
pub(crate) fn finish_choice(
    result: CommandResult<InstallationView>,
) -> CommandResult<ZipGameInstalled> {
    result
        .map(|view| describe(&view))
        .map_err(selection_failure)
}

#[cfg(windows)]
fn describe(view: &InstallationView) -> ZipGameInstalled {
    ZipGameInstalled {
        installation: view.installation().display().to_string(),
        executable: match (view.selected(), view.candidates().len()) {
            (Some(program), _) => ZipGameExecutable::Selected {
                program: program.to_owned(),
            },
            (None, 0) => ZipGameExecutable::NoneFound,
            (None, candidates) => ZipGameExecutable::SelectionNeeded { candidates },
        },
    }
}

#[cfg(not(windows))]
fn unsupported() -> CommandError {
    CommandError {
        kind: SurfaceFailureKind::UnsupportedPlatform,
        message: "Installing a ZIP game requires Windows.".into(),
    }
}

/// Fixed text per classified failure. The backend's own message can carry
/// local paths, archive entry names and OS errors, so it never crosses IPC
/// from this action; the log keeps only the classification.
#[cfg(any(windows, test))]
fn install_failure(error: CommandError) -> CommandError {
    use SurfaceFailureKind::*;
    tracing::warn!(target: "gmm::zip_game", kind = ?error.kind, "ZIP game install did not finish");
    let message = match error.kind {
        ZipSourceUnavailable => {
            "GMM could not open that ZIP. Nothing was installed. Choose a ZIP on a local NTFS \
             drive that no other program has open."
        }
        ZipArchiveTooLarge => {
            "That ZIP is too large for this version of GMM. Nothing was installed."
        }
        ZipArchiveRejected => {
            "GMM cannot safely install that ZIP. Nothing was installed. It may be damaged, too \
             large, or contain links, unsafe names or too many files."
        }
        ZipSourceChanged => {
            "The ZIP changed after you chose it. Nothing was installed. Start again to review it."
        }
        ZipParentRejected => {
            "GMM cannot install into that location. Nothing was installed. Choose an ordinary \
             folder on a local NTFS drive that is not a link and not inside another ZIP \
             installation."
        }
        ZipDestinationOccupied => {
            "Something already exists where the new folder would go. GMM left it unchanged and \
             installed nothing. Start again to choose another location."
        }
        ZipSpaceUnavailable => {
            "The drive you chose does not have enough free space, or GMM could not check its free \
             space. The game was not installed. Free up space or choose a location on another \
             drive, then start again. An unfinished folder whose name starts with \
             stage-zip-install- may remain in the location you chose."
        }
        ZipInstallUncertain => {
            "The installation did not finish, so GMM does not treat it as installed. Files that \
             were already there were not replaced. A new folder whose name starts with \
             zip-install- or stage-zip-install- may remain in the location you chose."
        }
        _ => {
            "GMM could not finish the ZIP dialogs, and no installation was confirmed. Close any \
             other ZIP dialog, then start again."
        }
    };
    error.map_message(|_| message.into())
}

#[cfg(any(windows, test))]
fn selection_failure(error: CommandError) -> CommandError {
    use SurfaceFailureKind::*;
    tracing::warn!(target: "gmm::zip_game", kind = ?error.kind, "ZIP game EXE choice did not finish");
    let message = match error.kind {
        ZipInstallationPathRejected
        | ZipInstallationMissing
        | ZipInstallationUnavailable
        | ZipInstallationUnsupported
        | ZipReceiptMissing
        | ZipReceiptMalformed
        | ZipReceiptStale
        | ZipReceiptUnreadable => {
            "GMM could not verify this ZIP installation, so it did not confirm an EXE. The folder \
             may have been moved, changed or removed."
        }
        _ => {
            "GMM could not confirm that EXE choice. Choose again, and pick an EXE inside this \
             installation's own content folder."
        }
    };
    error.map_message(|_| message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use SurfaceFailureKind::*;

    #[test]
    fn the_frontend_receives_only_the_location_and_exe_status() {
        let shown = |executable| {
            serde_json::to_value(ZipGameInstalled {
                installation: r"C:\Games\zip-install-1".into(),
                executable,
            })
            .unwrap()
        };
        // `src/ZipGameInstall.test.tsx` renders these same three shapes.
        assert_eq!(
            shown(ZipGameExecutable::Selected {
                program: "bin/game.exe".into()
            }),
            json!({
                "installation": r"C:\Games\zip-install-1",
                "executable": { "status": "selected", "program": "bin/game.exe" },
            })
        );
        assert_eq!(
            shown(ZipGameExecutable::SelectionNeeded { candidates: 2 })["executable"],
            json!({ "status": "selectionNeeded", "candidates": 2 })
        );
        assert_eq!(
            shown(ZipGameExecutable::NoneFound)["executable"],
            json!({ "status": "noneFound" })
        );
    }

    #[test]
    fn failures_keep_their_kind_but_never_the_backend_text() {
        let raw = r#"refusing "C:\Users\someone\secret.zip": os error 5"#;
        for sanitize in [install_failure, selection_failure] {
            for kind in [
                ZipSourceUnavailable,
                ZipArchiveTooLarge,
                ZipArchiveRejected,
                ZipSourceChanged,
                ZipParentRejected,
                ZipDestinationOccupied,
                ZipSpaceUnavailable,
                ZipInstallUncertain,
                ZipReceiptStale,
                ZipInstallationMissing,
                Other,
            ] {
                let error = sanitize(CommandError {
                    kind,
                    message: raw.into(),
                });
                assert_eq!(error.kind, kind);
                assert!(!error.message.is_empty());
                for leaked in ["secret", "someone", "os error", ":\\"] {
                    assert!(!error.message.contains(leaked), "{kind:?}: {error}");
                }
            }
        }
        // An uncertain publication must not claim that nothing was written.
        let uncertain = install_failure(CommandError {
            kind: ZipInstallUncertain,
            message: raw.into(),
        });
        assert!(!uncertain.message.contains("Nothing was installed"));
    }
}
