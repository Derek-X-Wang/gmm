//! Isolated Windows experiment for the first use of a ZIP game. See README.md.

#[cfg(windows)]
mod archive;
#[cfg(windows)]
mod flow;
#[cfg(windows)]
mod folder;
#[cfg(windows)]
mod private;
#[cfg(windows)]
#[path = "../../tests/support/windows_files.rs"]
mod windows_files;
#[cfg(windows)]
#[path = "../../tests/support/windows_process.rs"]
mod windows_process;
#[cfg(windows)]
#[path = "../../tests/support/windows_spawn.rs"]
mod windows_spawn;

#[cfg(windows)]
fn run() -> flow::Result<()> {
    use std::path::Path;

    use flow::{FolderSave, State};

    let args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().map_err(|_| "arguments must be Unicode"))
        .collect::<Result<Vec<_>, _>>()?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["inspect", zip] => flow::inspect(Path::new(zip)),
        ["init", state] => flow::init(Path::new(state)),
        ["import", state, zip, sha256] => {
            State::open(Path::new(state))?.import(Path::new(zip), sha256)
        }
        ["prepare-folder", state, save] => {
            State::open(Path::new(state))?.prepare_folder(Path::new(save))
        }
        ["open-folder", state, "--backup", id] => {
            State::open(Path::new(state))?.open_folder(FolderSave::Backup(id), folder::explore)
        }
        ["open-folder", state, "--no-save-yet"] => {
            State::open(Path::new(state))?.open_folder(FolderSave::NoSaveYet, folder::explore)
        }
        ["launch", state, program] => {
            // No trusted files exist here, so this can only refuse.
            State::open(Path::new(state))?.start(program, None)?;
            Err("unexpected launch".into())
        }
        ["backup", state, save, label] => {
            State::open(Path::new(state))?.backup(Path::new(save), label)
        }
        ["list", state] => State::open(Path::new(state))?.list(),
        ["copy-backup", state, id] => State::open(Path::new(state))?.copy_backup(id),
        ["restore", ..] => {
            Err("restore is not supported on Windows; nothing was read or changed".into())
        }
        _ => Err("usage: inspect ZIP | init NEW_STATE_DIR | \
                  import STATE_DIR ZIP SHA256 | launch STATE_DIR PROGRAM | \
                  backup STATE_DIR SAVE_FILE LABEL | list STATE_DIR | \
                  copy-backup STATE_DIR BACKUP_ID | prepare-folder STATE_DIR SAVE_FILE | \
                  open-folder STATE_DIR --backup BACKUP_ID | open-folder STATE_DIR --no-save-yet"
            .into()),
    }
}

#[cfg(windows)]
fn main() {
    if let Err(error) = run() {
        eprintln!("first use: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("first use: Windows only; no operation performed");
    std::process::exit(1);
}
