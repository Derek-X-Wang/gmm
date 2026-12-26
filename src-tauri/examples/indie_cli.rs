//! Isolated synthetic indie experiment. See indie_cli/README.md.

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
    eprintln!("indie experiment: Linux only; no operation performed");
    std::process::exit(1);
}
