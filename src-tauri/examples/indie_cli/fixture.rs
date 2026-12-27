//! The inert synthetic fixture: two messages with a pause, and no data access.

use std::time::Duration;

pub const ARGUMENT: &str = "--synthetic-fixture";

pub fn run() {
    println!("synthetic fixture running");
    std::thread::sleep(Duration::from_secs(5));
    println!("synthetic fixture finished");
}
