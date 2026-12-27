//! Isolated synthetic indie experiment. See indie_cli/README.md.

#[cfg(any(target_os = "linux", windows))]
#[path = "indie_cli/fixture.rs"]
mod fixture;

#[cfg(target_os = "linux")]
#[path = "indie_cli/mod.rs"]
mod indie_cli;

#[cfg(windows)]
#[path = "indie_cli/windows.rs"]
mod windows_launch;

#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = indie_cli::run() {
        eprintln!("indie experiment: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    // Windows runs only the inert fixture, for exactly that one argument, and
    // one launch of it. The Linux data-handling module is not compiled here.
    #[cfg(windows)]
    if std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsStr::new(fixture::ARGUMENT)])
    {
        fixture::run();
        return;
    }
    #[cfg(windows)]
    {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        if let Some(dir) = windows_launch::requested(&args) {
            if let Err(error) = windows_launch::launch(dir) {
                eprintln!("indie experiment: {error}");
                std::process::exit(1);
            }
            return;
        }
    }
    eprintln!("indie experiment: Linux only; no operation performed");
    std::process::exit(1);
}
