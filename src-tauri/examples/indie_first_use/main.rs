//! Isolated Windows experiment for the first use of a ZIP game. See README.md.

#[cfg(windows)]
#[path = "../../src/zip_game_install/archive.rs"]
mod archive;
#[cfg(windows)]
mod changed_save_review;
#[cfg(windows)]
mod flow;
#[cfg(windows)]
#[path = "../../src/zip_game_install/private.rs"]
mod private;
#[cfg(windows)]
#[path = "../../src/zip_game_install/reinstall_archive.rs"]
#[allow(dead_code)] // The save-only reader is covered by its own tests.
mod reinstall_archive;
#[cfg(windows)]
#[allow(dead_code)] // Unknown selection is covered in the generated-data tests.
mod uninstall_archive;
#[cfg(windows)]
mod uninstall_guard;
#[cfg(windows)]
#[path = "../../src/zip_game_install/windows_files.rs"]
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

    use flow::{install_play, install_play::save_only, State};

    let args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().map_err(|_| "arguments must be Unicode"))
        .collect::<Result<Vec<_>, _>>()?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    fn save_choice<'a>(args: &[&'a str]) -> flow::Result<save_only::SaveChoice<'a>> {
        use save_only::SaveChoice;
        match args {
            ["--without-save"] => Ok(SaveChoice::WithoutSave),
            ["--save", archive, destination] => Ok(SaveChoice::Relative {
                archive: Path::new(*archive),
                destination,
            }),
            ["--history", archive, installation] => Ok(SaveChoice::History {
                archive: Path::new(*archive),
                installation: Path::new(*installation),
            }),
            _ => Err("explicitly choose --without-save, --save ARCHIVE RELATIVE or --history ARCHIVE OLD_CHILD".into()),
        }
    }

    match args[..] {
        ["generated-changed-save-review", ref request @ ..] => {
            println!("{}", changed_save_review::run(request)?);
            Ok(())
        }
        ["inspect", zip] => flow::inspect(Path::new(zip)),
        ["zip-install", zip, sha256, parent] => {
            let child = install_play::install(Path::new(zip), sha256, Path::new(parent))?;
            println!("installation {}", child.display());
            install_play::list(&child)
        }
        ["archive-inspect", zip] => install_play::inspect_archive(Path::new(zip)),
        ["archive-reinstall", zip, sha256, destination] => {
            let child = install_play::reinstall(Path::new(zip), sha256, Path::new(destination))?;
            println!("installation {}", child.display());
            install_play::list(&child)
        }
        ["zip-reinstall-plan", game, destination, ref choice @ ..] => save_only::inspect_pair(
            Path::new(game),
            Path::new(destination),
            save_choice(choice)?,
        ),
        ["zip-reinstall", game, destination, confirmation, ref choice @ ..] => {
            let child = save_only::reinstall_pair(
                Path::new(game),
                Path::new(destination),
                confirmation,
                save_choice(choice)?,
            )?;
            println!("installation {}", child.display());
            install_play::list(&child)
        }
        ["zip-prepare-uninstall-archive", child, mode, name, ref choice @ ..] => {
            install_play::prepare_archive::command(Path::new(child), mode, name, choice)?;
            println!("archive preparation recorded");
            Ok(())
        }
        ["zip-candidates", child] => install_play::list(Path::new(child)),
        ["zip-select", child, program] => install_play::select(Path::new(child), program),
        ["zip-play", child] => install_play::play(Path::new(child)),
        ["init", state] => flow::init(Path::new(state)),
        ["import", state, zip, sha256] => {
            State::open(Path::new(state))?.import(Path::new(zip), sha256)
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
                  copy-backup STATE_DIR BACKUP_ID | zip-install ZIP SHA256 PARENT | \
                  zip-prepare-uninstall-archive CHILD MODE NAME CHOICE | \
                  zip-candidates CHILD | zip-select CHILD PROGRAM | zip-play CHILD | \
                  archive-inspect ARCHIVE | archive-reinstall ARCHIVE SHA256 NEW_CHILD | \
                  zip-reinstall-plan GAME NEW_CHILD CHOICE | \
                  zip-reinstall GAME NEW_CHILD CONFIRMATION CHOICE (see README)"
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
