//! Isolated synthetic indie experiment. See indie_cli/README.md.

#[cfg(any(target_os = "linux", windows))]
#[path = "indie_cli/fixture.rs"]
mod fixture;

#[cfg(target_os = "linux")]
#[path = "indie_cli/mod.rs"]
mod indie_cli;

#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = indie_cli::run() {
        eprintln!("indie experiment: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    // Windows shares the synthetic fixture only. The data-handling module
    // is not compiled here.
    #[cfg(windows)]
    {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        if matches!(args.as_slice(), [mode] if mode == fixture::ARGUMENT) {
            fixture::run();
            return;
        }
        if let [mode, directory] = args.as_slice() {
            let marker = match mode.to_str() {
                Some("--synthetic-fixture-write-first") => Some("first-marker.txt"),
                Some("--synthetic-fixture-write-second") => Some("second-marker.txt"),
                _ => None,
            };
            if let Some(name) = marker {
                if let Err(error) = fixture::write_marker(std::path::Path::new(directory), name) {
                    eprintln!("synthetic fixture marker: {error}");
                    std::process::exit(1);
                }
                fixture::run();
                return;
            }
        }
    }
    eprintln!("indie experiment: Linux only; no operation performed");
    std::process::exit(1);
}
