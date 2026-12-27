//! The synthetic fixture: two messages with a pause. On Windows the ZIP test
//! can also request a create-only marker in its separately owned directory.

use std::time::Duration;

pub const ARGUMENT: &str = "--synthetic-fixture";

pub fn run() {
    println!("synthetic fixture running");
    std::thread::sleep(Duration::from_secs(5));
    println!("synthetic fixture finished");
}

#[cfg(windows)]
pub fn write_marker(directory: &std::path::Path, name: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    // The Windows example supplies one of two fixed names, and the test
    // holds the generated destination directory for the child's lifetime.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(name))?;
    file.write_all(b"synthetic ZIP fixture marker\n")?;
    file.sync_all()
}
