//! Native, Rust-owned ZIP install interaction. No IPC entry is registered.
//!
//! Both operations run on a worker, since waiting for a native callback
//! must never block the UI thread. Each uses the same application-wide
//! gate, and the only paths accepted by the fresh install come from its dialogs.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, MutexGuard, TryLockError};

use tauri::{Manager, Runtime, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, FilePath};
use ulid::Ulid;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetWindowThreadProcessId, IsWindow, MessageBoxW, GA_ROOT, IDCANCEL, IDOK,
    MB_DEFBUTTON2, MB_ICONWARNING, MB_OKCANCEL, MESSAGEBOX_STYLE,
};

use crate::command_error::{CommandError, CommandResult};
use crate::core::{zip_locations::ZipPickerLocation::InstallationParent, Core};
use crate::runtime::window::MAIN_WINDOW_LABEL;
use crate::zip_game_install::{
    self, InstallationView, PlayAcknowledgement, PlayPreflightFailure, PlayReservation,
    PlaySessions, QualifiedPlayAdapter,
};

// Callback-based archive-copy backend only. No native dialog or command
// registration for this operation.
pub use crate::zip_game_install::archive_copy::{
    save_archive_copy, ArchiveCopyMode, ArchiveCopyOutcome, ArchiveCopyReview,
};

mod parent_picker;

static ACTIVE: Mutex<()> = Mutex::new(());

/// Start a fresh native install from the actual calling main window, on a
/// worker thread. Cancellation before installation returns None.
pub async fn install<R: Runtime>(
    window: &WebviewWindow<R>,
) -> CommandResult<Option<InstallationView>> {
    install_with_parent_hint(window, None).await
}

/// Rust-only entry with an optional explicit starting directory. Without one,
/// use the managed Core's local preference if available. Both hints are checked
/// on workers under the interaction gate and affect only the picker location.
pub async fn install_with_parent_hint<R: Runtime>(
    window: &WebviewWindow<R>,
    starting_directory: Option<PathBuf>,
) -> CommandResult<Option<InstallationView>> {
    let window = window.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let flow = Flow::begin(NativeDialogs(&window), &ACTIVE)?;
        let core = window.try_state::<Core>();
        flow.install(starting_directory, core.as_deref())
    })
    .await
    .map_err(|error| CommandError::other(format!("ZIP dialog task failed: {error}")))?
}

/// Choose an EXE on a worker thread using a receipt held by Rust from an
/// earlier install/reopen. Cancellation refreshes the same receipt,
/// so the caller can retry the choice independently of installation.
pub async fn choose_executable<R: Runtime>(
    window: &WebviewWindow<R>,
    installation: &InstallationView,
) -> CommandResult<InstallationView> {
    let window = window.clone();
    let installation = installation.clone();
    tauri::async_runtime::spawn_blocking(move || {
        Flow::begin(NativeDialogs(&window), &ACTIVE)?.choose_executable(&installation)
    })
    .await
    .map_err(|error| CommandError::other(format!("ZIP dialog task failed: {error}")))?
}

/// Reserve a separate, deliberate Play request from a Rust-held selected
/// view. The host supplies its long-lived registry. No picker is opened and
/// the result is only a reservation; this unregistered seam starts nothing.
pub async fn reserve_play<R: Runtime>(
    window: &WebviewWindow<R>,
    installation: &InstallationView,
    sessions: &PlaySessions,
) -> CommandResult<PlayReservation> {
    let window = window.clone();
    let installation = installation.clone();
    let sessions = sessions.clone();
    tauri::async_runtime::spawn_blocking(move || {
        Flow::begin(NativeDialogs(&window), &ACTIVE)?.reserve_play(&installation, &sessions)
    })
    .await
    .map_err(|error| CommandError::other(format!("ZIP Play reservation task failed: {error}")))?
}

/// Unregistered application entry for one deliberate Play request. The
/// current shared core has no qualified production adapter. A lost worker
/// reply is ambiguous, even if it could have failed before reservation.
#[allow(dead_code)]
pub(crate) async fn request_play<R: Runtime>(
    window: &WebviewWindow<R>,
    installation: &InstallationView,
    sessions: &PlaySessions,
    adapter: Option<QualifiedPlayAdapter>,
) -> PlayAcknowledgement {
    let window = window.clone();
    let installation = installation.clone();
    let sessions = sessions.clone();
    match tauri::async_runtime::spawn_blocking(move || {
        play_interaction(
            NativeDialogs(&window),
            &ACTIVE,
            &installation,
            &sessions,
            adapter,
        )
    })
    .await
    {
        Ok(answer) => answer,
        Err(_) => PlayAcknowledgement::lost_reply(),
    }
}

#[allow(dead_code)]
fn play_interaction<D: Dialogs>(
    dialogs: D,
    active: &Mutex<()>,
    installation: &InstallationView,
    sessions: &PlaySessions,
    adapter: Option<QualifiedPlayAdapter>,
) -> PlayAcknowledgement {
    match Flow::begin_checked(dialogs, active) {
        Ok(flow) => flow.request_play(installation, sessions, adapter),
        Err(error) => error.into_acknowledgement(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticket {
    window: usize,
    prompt: Ulid,
}

enum Prompt {
    Source,
    Parent(Option<PathBuf>),
    Confirm(String),
    Executable(PathBuf),
}

enum Answer {
    Path(Option<PathBuf>),
    Confirmed(bool),
}

struct Reply {
    ticket: Ticket,
    answer: Answer,
}

trait Dialogs {
    fn window_id(&self) -> CommandResult<usize>;
    fn ask(&mut self, ticket: Ticket, prompt: Prompt) -> CommandResult<Reply>;
}

struct Flow<'a, D> {
    dialogs: D,
    window: usize,
    _active: MutexGuard<'a, ()>,
}

impl<'a, D: Dialogs> Flow<'a, D> {
    fn begin(dialogs: D, active: &'a Mutex<()>) -> CommandResult<Self> {
        Self::begin_checked(dialogs, active).map_err(PlayPreflightFailure::into_error)
    }

    fn begin_checked(
        dialogs: D,
        active: &'a Mutex<()>,
    ) -> std::result::Result<Self, PlayPreflightFailure> {
        let guard = active.try_lock().map_err(|error| {
            let reason = CommandError::other("a native ZIP interaction is already active");
            match error {
                TryLockError::WouldBlock => PlayPreflightFailure::NotAttempted(reason),
                TryLockError::Poisoned(_) => PlayPreflightFailure::Ambiguous(reason),
            }
        })?;
        let window = dialogs
            .window_id()
            .map_err(PlayPreflightFailure::NotAttempted)?;
        Ok(Self {
            dialogs,
            window,
            _active: guard,
        })
    }

    fn check_window(&self) -> CommandResult<()> {
        if self.dialogs.window_id()? != self.window {
            return Err(CommandError::other("the ZIP dialog window changed"));
        }
        Ok(())
    }

    fn reserve_play(
        self,
        installation: &InstallationView,
        sessions: &PlaySessions,
    ) -> CommandResult<PlayReservation> {
        self.check_window()?;
        sessions.reserve_play(installation)
    }

    fn request_play(
        self,
        installation: &InstallationView,
        sessions: &PlaySessions,
        adapter: Option<QualifiedPlayAdapter>,
    ) -> PlayAcknowledgement {
        if let Err(error) = self.check_window() {
            return PlayPreflightFailure::NotAttempted(error).into_acknowledgement();
        }
        sessions.request_play(installation, adapter, || self.check_window())
    }

    fn ask(&mut self, prompt: Prompt) -> CommandResult<Answer> {
        self.check_window()?;
        let ticket = Ticket {
            window: self.window,
            prompt: Ulid::new(),
        };
        let reply = self.dialogs.ask(ticket, prompt)?;
        self.check_window()?;
        if reply.ticket != ticket {
            return Err(CommandError::other("the ZIP dialog response expired"));
        }
        Ok(reply.answer)
    }

    fn pick(&mut self, prompt: Prompt) -> CommandResult<Option<PathBuf>> {
        match self.ask(prompt)? {
            Answer::Path(path) => Ok(path),
            Answer::Confirmed(_) => Err(CommandError::other("unexpected ZIP dialog response")),
        }
    }

    fn install(
        mut self,
        starting_directory: Option<PathBuf>,
        core: Option<&Core>,
    ) -> CommandResult<Option<InstallationView>> {
        let Some(source) = self.pick(Prompt::Source)? else {
            return Ok(None);
        };
        let inspection = zip_game_install::inspect(&source)?;
        // Read after inspecting the selected ZIP, immediately before the
        // parent picker, while the same interaction gate is held.
        let hint = match starting_directory {
            Some(path) => zip_game_install::picker_locations::validated_directory(path),
            None => core.and_then(|core| {
                tauri::async_runtime::block_on(core.zip_picker_suggestion(InstallationParent))
            }),
        };
        let Some(parent) = self.pick(Prompt::Parent(hint))? else {
            return Ok(None);
        };
        let plan = zip_game_install::plan_install(&inspection, &parent)?;
        // Derive the summary from the actual inspection and display the exact
        // source and destination from this plan's inputs. Do not regenerate
        // the plan after the user sees its destination.
        let inventory = serde_json::to_value(&inspection)
            .map_err(|error| CommandError::other(error.to_string()))?;
        let count = |field: &str| {
            inventory[field]
                .as_array()
                .map(Vec::len)
                .ok_or_else(|| CommandError::other("invalid ZIP inspection inventory"))
        };
        let message = format!(
            "Install this ZIP into a new folder?\nChoose OK to install, or Cancel to stop.\n\nSource:\n{}\n\nDestination:\n{}\n\n{} files, {} directories, {} EXE candidates.",
            display_path(&source)?,
            display_path(plan.destination())?,
            count("files")?,
            count("directories")?,
            count("candidates")?,
        );
        match self.ask(Prompt::Confirm(message))? {
            Answer::Confirmed(true) => {
                let installed = zip_game_install::install(plan, true)?;
                // Install has published and reopened the receipt. Remember the
                // actual chosen parent, still under this Flow's gate. A rejected
                // or failed preference write cannot change the install result.
                if let Some(core) = core {
                    let _ = tauri::async_runtime::block_on(
                        core.remember_zip_location_after_success(InstallationParent, &parent),
                    );
                }
                Ok(Some(installed))
            }
            Answer::Confirmed(false) => Ok(None),
            Answer::Path(_) => Err(CommandError::other("unexpected ZIP dialog response")),
        }
    }

    fn choose_executable(
        mut self,
        installation: &InstallationView,
    ) -> CommandResult<InstallationView> {
        let view = zip_game_install::reopen_same(installation)?;
        self.check_window()?;
        if view.selected().is_some() || view.candidates().is_empty() {
            return Ok(view);
        }
        let content = view.installation().join("content");
        let Some(path) = self.pick(Prompt::Executable(content.clone()))? else {
            let current = zip_game_install::reopen_same(&view)?;
            self.check_window()?;
            return Ok(current);
        };
        // Map the native pick to an exact candidate from this reopened receipt.
        // No arbitrary path or case-folded alias becomes a selection.
        let candidate = view
            .candidates()
            .iter()
            .find(|candidate| {
                let expected = candidate
                    .split('/')
                    .fold(content.clone(), |path, part| path.join(part));
                expected.as_os_str() == path.as_os_str()
            })
            .ok_or_else(|| CommandError::other("choose an exact EXE from this installation"))?;
        self.check_window()?;
        zip_game_install::select(&view, candidate)
    }
}

fn display_path(path: &Path) -> CommandResult<&str> {
    path.to_str()
        .ok_or_else(|| CommandError::other("the ZIP dialog path is not valid Unicode"))
}

struct NativeDialogs<'a, R: Runtime>(&'a WebviewWindow<R>);

/// Resolve the original Tauri window and the live main-window registration.
/// The native HWND must still be a top-level window belonging to this process.
fn checked_owner<R: Runtime>(window: &WebviewWindow<R>) -> CommandResult<HWND> {
    if window.label() != MAIN_WINDOW_LABEL {
        return Err(CommandError::other(
            "only the main window can open ZIP dialogs",
        ));
    }
    let handle = window
        .hwnd()
        .map_err(|error| CommandError::other(error.to_string()))?;
    let current = window
        .app_handle()
        .get_webview_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| CommandError::other("the ZIP dialog window closed"))?
        .hwnd()
        .map_err(|error| CommandError::other(error.to_string()))?;
    let owner = handle.0 as HWND;
    let mut process = 0;
    // SAFETY: these APIs inspect an HWND and write to a valid process ID slot.
    let valid = unsafe {
        !owner.is_null()
            && IsWindow(owner) != 0
            && GetWindowThreadProcessId(owner, &mut process) != 0
            && process == std::process::id()
            && GetAncestor(owner, GA_ROOT) == owner
    };
    if handle != current || !valid {
        return Err(CommandError::other("the ZIP dialog window changed"));
    }
    Ok(owner)
}

fn prompt_owner<R: Runtime>(window: &WebviewWindow<R>, ticket: Ticket) -> CommandResult<HWND> {
    let owner = checked_owner(window)?;
    // SAFETY: the HWND is checked above; the null out-pointer is optional.
    let on_owner_thread =
        unsafe { GetWindowThreadProcessId(owner, std::ptr::null_mut()) == GetCurrentThreadId() };
    if owner as usize != ticket.window || !on_owner_thread {
        return Err(CommandError::other("the ZIP dialog owner changed"));
    }
    Ok(owner)
}

const CONFIRM_STYLE: MESSAGEBOX_STYLE = MB_OKCANCEL | MB_DEFBUTTON2 | MB_ICONWARNING;

fn confirmation_answer(result: i32) -> CommandResult<Answer> {
    match result {
        IDOK => Ok(Answer::Confirmed(true)),
        IDCANCEL => Ok(Answer::Confirmed(false)),
        _ => Err(CommandError::other("the native ZIP confirmation failed")),
    }
}

fn confirm_install<R: Runtime>(
    window: &WebviewWindow<R>,
    ticket: Ticket,
    message: &str,
) -> CommandResult<Answer> {
    let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    let caption: Vec<u16> = "Confirm ZIP installation"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let owner = prompt_owner(window, ticket)?;
    // SAFETY: the validated, non-null HWND belongs to this UI thread.
    // Both NUL-terminated buffers remain alive throughout the modal call.
    // Cancel is button 2 (default); only an explicit OK authorizes installation.
    let result = unsafe { MessageBoxW(owner, text.as_ptr(), caption.as_ptr(), CONFIRM_STYLE) };
    prompt_owner(window, ticket)?;
    confirmation_answer(result)
}

impl<R: Runtime> Dialogs for NativeDialogs<'_, R> {
    fn window_id(&self) -> CommandResult<usize> {
        Ok(checked_owner(self.0)? as usize)
    }

    fn ask(&mut self, ticket: Ticket, prompt: Prompt) -> CommandResult<Reply> {
        // One private channel and FnOnce callback per native prompt. Only the
        // worker waits. Dispatch and parent resolution happen on the UI thread.
        let window = self.0.clone();
        let (sender, receiver) = mpsc::channel();
        let deliver = move |answer: CommandResult<Answer>| {
            let _ = sender.send(answer.map(|answer| Reply { ticket, answer }));
        };
        self.0
            .run_on_main_thread(move || {
                if let Err(error) = prompt_owner(&window, ticket) {
                    deliver(Err(error));
                    return;
                }
                if let Prompt::Confirm(ref message) = prompt {
                    deliver(confirm_install(&window, ticket, message));
                    return;
                }
                if let Prompt::Parent(Some(ref directory)) = prompt {
                    deliver(parent_picker::pick(&window, ticket, directory).map(Answer::Path));
                    return;
                }
                // The locked Windows plugin obtains the same raw window handle
                // as hwnd(); resolve it on the owner thread and recheck after
                // set_parent. The picker callback is checked again by Flow.
                let file = window.dialog().file().set_parent(&window);
                if let Err(error) = prompt_owner(&window, ticket) {
                    deliver(Err(error));
                    return;
                }
                match prompt {
                    Prompt::Source => file
                        .set_title("Choose a local ZIP")
                        .add_filter("ZIP archive", &["zip"])
                        .pick_file(move |path| deliver(local_path(path).map(Answer::Path))),
                    Prompt::Parent(None) => file
                        .set_title("Choose the parent of the new installation folder")
                        .pick_folder(move |path| deliver(local_path(path).map(Answer::Path))),
                    Prompt::Executable(content) => file
                        .set_title("Choose an installed EXE")
                        .set_directory(content)
                        .add_filter("Executable", &["exe"])
                        .pick_file(move |path| deliver(local_path(path).map(Answer::Path))),
                    Prompt::Confirm(_) | Prompt::Parent(Some(_)) => {
                        deliver(Err(CommandError::other("unexpected ZIP dialog prompt")))
                    }
                }
            })
            .map_err(|error| CommandError::other(error.to_string()))?;
        receiver
            .recv()
            .map_err(|_| CommandError::other("the native ZIP dialog closed without a response"))?
    }
}

fn local_path(path: Option<FilePath>) -> CommandResult<Option<PathBuf>> {
    match path {
        Some(FilePath::Path(path)) => Ok(Some(path)),
        Some(FilePath::Url(_)) => Err(CommandError::other("choose a local filesystem path")),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests;
