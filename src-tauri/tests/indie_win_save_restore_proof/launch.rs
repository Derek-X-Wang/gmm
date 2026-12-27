//! Launch phase of the closed-loop test: generated ZIP to clean fixture exit.
//!
//! The test process is the launcher. No path, program or argument comes from a
//! caller, and `indie_cli` itself still refuses to launch anything on Windows.
//!
//! What is established before the child runs any code:
//! - The program directory and the program file are created by this process
//!   through a handle to their parent, so each handle is to the new object.
//! - The program file is held from creation without delete sharing, and without
//!   write sharing before it is hashed. Every directory above it is held
//!   without delete sharing. So the path given to process creation cannot be
//!   made to name another file by rename or replacement meanwhile.
//! - The program's bytes match the digest in the descriptor extracted from the
//!   generated ZIP.
//! - The child is in the job, and the file behind the image that the kernel
//!   reports for it has the pinned file's NTFS identity. Only then is it
//!   resumed. A suspended child of a byte-identical file elsewhere is refused.
//! - The child was given NUL, one pipe and one fence file, by explicit list,
//!   and an empty environment.
//!
//! Limits: owners and ACLs are not checked, and privileged or hostile
//! processes, modules that Windows loads, and a test process killed between
//! child creation and job assignment are not covered.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Write as _};
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::mpsc::RecvTimeoutError;

use gmm_lib::core::zip_import::{self, ImportZipOptions};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

use super::windows_files::{create_dir, create_pinned, sha256_hex, AnchoredDir};
use super::windows_process::{evidence, image_identity, Fixture, Job};
use super::windows_spawn::mark_inheritable;
use super::{dir_names, CLEANUP_TIMEOUT, TIMEOUT};

const EXE: &str = "indie_cli.exe";
const ARGUMENT: &str = "--synthetic-fixture";
const ZIP: &str = "generated.zip";
const DESCRIPTOR: &str = "fixture.json";
const NOTE: &str = "fixture.txt";
const NOTE_BYTES: &[u8] = b"GMM synthetic indie fixture v1\n";
const KIND: &str = "gmm-synthetic-fixture-v1";
const FENCE: &str = "fixture.lock";
const UNLISTED: &str = "unlisted.bin";
const ZIP_OPTIONS: ImportZipOptions = ImportZipOptions {
    max_uncompressed_bytes: 1024 * 1024,
    max_entries: 4,
};
const EXIT_REFUSED: u32 = 78;

fn create_exclusive(path: &Path) -> File {
    OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
        .expect("create generated exclusive file")
}

fn open_exclusive(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
}

fn assert_sharing_violation<T>(result: io::Result<T>, what: &str) {
    let error = result.err().unwrap_or_else(|| panic!("{what} must fail"));
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_SHARING_VIOLATION as i32),
        "{what}: {error}"
    );
    evidence(&format!("denied (os error 32): {what}"));
}

fn generated_zip(descriptor: &[u8]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in [(DESCRIPTOR, descriptor), (NOTE, NOTE_BYTES)] {
        zip.start_file(name, options).expect("start ZIP entry");
        zip.write_all(bytes).expect("write ZIP entry");
    }
    zip.finish().expect("finish ZIP").into_inner()
}

/// Run the whole launch phase below `root`, a directory this test owns.
pub(super) fn generated_zip_to_fixture_exit(root: &Path, job: &Job) {
    let root = AnchoredDir::open(root).expect("anchor owned root");
    let _ancestors: Vec<AnchoredDir> = root
        .path
        .ancestors()
        .skip(1)
        .map(|dir| AnchoredDir::open(dir).expect("hold ancestor directory"))
        .collect();

    // `cargo test --workspace` builds examples; `cargo build --workspace` does not.
    let built = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/debug/examples")
        .join(EXE);
    let program = fs::read(built).expect("run `cargo build --example indie_cli` before this test");

    // Generate the ZIP, then import it with GMM's own planner and extractor.
    // As on Linux it holds a descriptor and a note, never an executable.
    let descriptor = serde_json::to_vec(&serde_json::json!({
        "kind": KIND,
        "image_sha256": sha256_hex(&program),
    }))
    .expect("descriptor JSON");
    let (_zip_pin, zip) =
        create_pinned(&root, ZIP, &generated_zip(&descriptor)).expect("create generated ZIP");
    let zip_path = root.path.join(ZIP);
    let mut entries: Vec<_> = zip_import::entry_names(&zip_path, ZIP_OPTIONS)
        .expect("plan generated ZIP")
        .into_iter()
        .map(|entry| (entry.path, entry.is_dir))
        .collect();
    entries.sort();
    assert_eq!(
        entries,
        [
            (PathBuf::from(DESCRIPTOR), false),
            (PathBuf::from(NOTE), false)
        ]
    );
    let game = create_dir(&root, "game", ptr::null()).expect("create owned program directory");
    zip_import::extract(&zip_path, &game.path, ZIP_OPTIONS).expect("extract generated ZIP");
    let (_, extracted) = game.read_regular(DESCRIPTOR).expect("extracted descriptor");
    assert_eq!(extracted, descriptor);
    let (_, note) = game.read_regular(NOTE).expect("extracted note");
    assert_eq!(note, NOTE_BYTES);
    evidence(&format!("zip-imported sha256={}", zip.sha256));

    // Select: the extracted descriptor decides which bytes may be launched.
    let selected: serde_json::Value = serde_json::from_slice(&extracted).expect("descriptor");
    assert_eq!(selected["kind"], KIND);
    let (_exe_pin, exe) = create_pinned(&game, EXE, &program).expect("create pinned program");
    assert_eq!(selected["image_sha256"], exe.sha256.as_str());
    assert_eq!(
        dir_names(&game.path),
        [DESCRIPTOR, NOTE, EXE].map(OsString::from),
        "only test-created entries beside the program"
    );
    evidence(&format!(
        "program-pinned directory={:?} file={:?} sha256={}",
        game.identity, exe.identity, exe.sha256
    ));

    let fence_path = root.path.join(FENCE);
    let unlisted_path = root.path.join(UNLISTED);
    let fence = create_exclusive(&fence_path);
    let unlisted = create_exclusive(&unlisted_path);
    // Inheritable on purpose: only the explicit list keeps it from the child.
    mark_inheritable(unlisted.as_raw_handle());

    let arguments = [OsString::from(ARGUMENT)];
    // Control: the same bytes in another file must be refused before running.
    {
        let decoy_dir = create_dir(&root, "decoy", ptr::null()).expect("create decoy directory");
        let (_decoy_pin, decoy) =
            create_pinned(&decoy_dir, EXE, &program).expect("create pinned decoy");
        assert_eq!(decoy.sha256, exe.sha256);
        assert_ne!(decoy.identity, exe.identity);
        let child = Fixture::create_suspended(job, &decoy_dir, EXE, &arguments, &fence);
        assert_eq!(
            image_identity(&child.process).expect("decoy image identity"),
            decoy.identity
        );
        let refusal = child
            .resume_if_image_is(exe.identity)
            .expect_err("a decoy image must be refused");
        assert!(child.alive(), "refused child is still suspended");
        child.terminate(EXIT_REFUSED).expect("end refused child");
        assert_eq!(child.exit_code(CLEANUP_TIMEOUT), EXIT_REFUSED);
        assert_eq!(
            child.stdout.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected),
            "refused child must never have run"
        );
        evidence(&format!("decoy-refused-before-running: {refusal}"));
    }

    let child = Fixture::create_suspended(job, &game, EXE, &arguments, &fence);
    // Ours are closed while the child has not run, so what is still held now
    // is held only by what the child was given.
    drop((fence, unlisted));
    assert_sharing_violation(
        open_exclusive(&fence_path),
        "fence open, child suspended, launcher handle closed",
    );
    drop(open_exclusive(&unlisted_path).expect("unlisted handle must not reach the child"));
    evidence("unlisted inheritable file opens while the child is suspended");
    assert_sharing_violation(
        fs::rename(game.path.join(EXE), game.path.join("moved.exe")),
        "rename of the pinned program",
    );
    assert_sharing_violation(
        OpenOptions::new().write(true).open(game.path.join(EXE)),
        "write to the pinned program",
    );
    assert_sharing_violation(
        fs::rename(&game.path, root.path.join("moved-game")),
        "rename of the pinned program directory",
    );
    assert!(child.alive());
    child
        .resume_if_image_is(exe.identity)
        .expect("suspended child must be the pinned program");

    let line = || child.stdout.recv_timeout(TIMEOUT).expect("fixture output");
    assert_eq!(line(), "synthetic fixture running");
    assert_sharing_violation(open_exclusive(&fence_path), "fence open, fixture running");
    assert!(child.alive(), "fixture must be running at readiness");
    assert_eq!(line(), "synthetic fixture finished");
    assert_eq!(child.exit_code(TIMEOUT), 0);
    assert_eq!(
        child.stdout.recv_timeout(TIMEOUT),
        Err(RecvTimeoutError::Disconnected),
        "no further fixture output"
    );
    drop(open_exclusive(&fence_path).expect("fence opens once the fixture has exited"));
    assert_eq!(
        dir_names(&game.path),
        [DESCRIPTOR, NOTE, EXE].map(OsString::from),
        "fixture must not add files"
    );
    evidence(&format!("fixture-exited pid={} exit_code=0", child.pid));
}
