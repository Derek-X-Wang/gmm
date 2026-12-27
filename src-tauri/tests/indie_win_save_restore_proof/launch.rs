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
use std::io::{self, Cursor, Read as _, Write as _};
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use gmm_lib::core::zip_import::{self, ImportZipOptions};
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{ERROR_SHARING_VIOLATION, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_DATA, SYNCHRONIZE,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, QueryFullProcessImageNameW, ResumeThread, TerminateProcess,
    PROCESS_NAME_NATIVE,
};

use super::windows_spawn::{mark_inheritable, spawn_suspended};
use super::{
    dir_names, directory_identity, evidence, normalized_handle_path, ntstatus_to_io,
    process_creation_time, process_image_path, regular_identity, sha256_hex, spawn_line_reader,
    wait_handle, AnchoredDir, FileIdentity, Fingerprint, Job, ALL_SHARE, CLEANUP_TIMEOUT,
    DIR_ACCESS, DIR_SHARE, FILE_NON_DIRECTORY_FILE, FILE_READ_DATA, TIMEOUT,
};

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

/// Create a directory through its parent's handle. The returned handle is to
/// the directory this call created, and denies its rename and deletion.
fn create_dir(parent: &AnchoredDir, name: &str) -> io::Result<AnchoredDir> {
    let handle = parent
        .nt_relative(
            name,
            DIR_ACCESS,
            DIR_SHARE,
            FILE_CREATE,
            FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        )
        .map_err(ntstatus_to_io)?;
    let identity = directory_identity(&handle)?;
    let canonical = normalized_handle_path(&handle)?;
    let path = parent.path.join(name);
    if Path::new(&canonical) != path {
        return Err(io::Error::other("created directory path spelling changed"));
    }
    Ok(AnchoredDir {
        path,
        canonical,
        handle,
        identity,
    })
}

/// Create a file through its directory's handle and keep it pinned: from
/// creation on, some handle without delete sharing is always open. The final
/// one also denies writing, and the bytes are verified through it.
fn create_pinned(dir: &AnchoredDir, name: &str, bytes: &[u8]) -> io::Result<(File, Fingerprint)> {
    const READ: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    const OPTIONS: u32 =
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;
    let mut writer = dir
        .nt_relative(
            name,
            FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ,
            FILE_CREATE,
            OPTIONS,
        )
        .map_err(ntstatus_to_io)?;
    let created = regular_identity(&writer)?;
    writer.write_all(bytes)?;
    writer.sync_all()?;
    // A handle that denies writing cannot be opened while the writer is, so
    // this one keeps the name fixed in between.
    let bridge = dir
        .nt_open_relative(name, READ, FILE_SHARE_READ | FILE_SHARE_WRITE, OPTIONS)
        .map_err(ntstatus_to_io)?;
    drop(writer);
    let mut pin = dir
        .nt_open_relative(name, READ, FILE_SHARE_READ, OPTIONS)
        .map_err(ntstatus_to_io)?;
    drop(bridge);
    let mut pinned = Vec::new();
    pin.read_to_end(&mut pinned)?;
    if regular_identity(&pin)? != created || pinned != bytes {
        return Err(io::Error::other("pinned file is not the created file"));
    }
    let fingerprint = Fingerprint {
        identity: created,
        sha256: sha256_hex(&pinned),
    };
    Ok((pin, fingerprint))
}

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

/// NTFS identity of the file behind the image the kernel reports, by device
/// name, so that no drive letter is involved.
fn image_identity(process: &OwnedHandle) -> io::Result<FileIdentity> {
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: `process` is live and `length` is the capacity of `buffer`.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_NATIVE,
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let native = String::from_utf16(&buffer[..length as usize])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "image name is not UTF-16"))?;
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(ALL_SHARE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(format!(r"\\?\GLOBALROOT{native}"))?;
    regular_identity(&file)
}

/// A child created suspended by this process, guarded from creation.
struct Fixture {
    process: OwnedHandle,
    thread: OwnedHandle,
    pid: u32,
    /// Creation time and image path.
    identity: Option<(u64, PathBuf)>,
    stdout: Receiver<String>,
}

impl Fixture {
    fn create_suspended(job: &Job, dir: &AnchoredDir, fence: &File) -> Self {
        let (reader, writer) = io::pipe().expect("fixture stdout pipe");
        let nul = File::open("NUL").expect("NUL");
        // Process creation gets the drive form of the canonical path.
        let drive_form = dir.canonical.strip_prefix(r"\\?\").expect("verbatim path");
        let dir = Path::new(drive_form);
        let child = spawn_suspended(
            &dir.join(EXE),
            &[OsString::from(ARGUMENT)],
            dir,
            [nul.as_raw_handle(), writer.as_raw_handle()],
            fence.as_raw_handle(),
            true,
        );
        drop((nul, writer));
        let mut fixture = Self {
            process: child.process,
            thread: child.thread,
            pid: child.pid,
            identity: None,
            stdout: spawn_line_reader(reader),
        };
        fixture.identity = fixture.current_identity();
        let (created, image) = fixture.identity.as_ref().expect("child identity");
        job.assign_and_verify(fixture.process.as_raw_handle());
        evidence(&format!(
            "fixture-created suspended parent_pid={} pid={} handle=0x{:x} created={created} \
             image={image:?} in_job=true",
            std::process::id(),
            fixture.pid,
            fixture.process.as_raw_handle() as usize,
        ));
        fixture
    }

    fn current_identity(&self) -> Option<(u64, PathBuf)> {
        let handle = self.process.as_raw_handle();
        process_creation_time(handle)
            .ok()
            .zip(process_image_path(handle).ok())
    }

    /// The only way to let the child run. The caller must still hold the pins
    /// on the file and on every directory above it.
    fn resume_if_image_is(&self, pinned: FileIdentity) -> io::Result<()> {
        let image = image_identity(&self.process)?;
        if image != pinned {
            return Err(io::Error::other(format!(
                "suspended image {image:?} is not the pinned file {pinned:?}"
            )));
        }
        // SAFETY: the thread handle came from this child's creation.
        let previous = unsafe { ResumeThread(self.thread.as_raw_handle()) };
        assert_eq!(previous, 1, "child must have been suspended exactly once");
        evidence(&format!(
            "fixture-resumed pid={} after image identity {image:?} matched",
            self.pid
        ));
        Ok(())
    }

    fn alive(&self) -> bool {
        wait_handle(self.process.as_raw_handle(), Duration::ZERO) == WAIT_TIMEOUT
    }

    fn exit_code(&self, bound: Duration) -> u32 {
        let handle = self.process.as_raw_handle();
        assert_eq!(wait_handle(handle, bound), WAIT_OBJECT_0, "fixture exit");
        let mut code = 0;
        // SAFETY: the handle is live and `code` is a valid output.
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        assert_ne!(ok, 0, "exit code: {}", io::Error::last_os_error());
        code
    }

    /// Terminate through our own handle, only after re-reading its identity.
    fn terminate(&self, code: u32) -> io::Result<()> {
        if self.identity.is_none() || self.current_identity() != self.identity {
            return Err(io::Error::other("identity uncertain; not terminated"));
        }
        // SAFETY: our own handle, from this child's creation.
        if unsafe { TerminateProcess(self.process.as_raw_handle(), code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !self.alive() {
            return;
        }
        let outcome = self.terminate(1);
        let waited = wait_handle(self.process.as_raw_handle(), CLEANUP_TIMEOUT);
        evidence(&format!(
            "fixture-cleanup pid={} terminate={outcome:?} exited={}",
            self.pid,
            waited == WAIT_OBJECT_0
        ));
    }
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
    let game = create_dir(&root, "game").expect("create owned program directory");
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

    // Control: the same bytes in another file must be refused before running.
    {
        let decoy_dir = create_dir(&root, "decoy").expect("create decoy directory");
        let (_decoy_pin, decoy) =
            create_pinned(&decoy_dir, EXE, &program).expect("create pinned decoy");
        assert_eq!(decoy.sha256, exe.sha256);
        assert_ne!(decoy.identity, exe.identity);
        let child = Fixture::create_suspended(job, &decoy_dir, &fence);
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

    let child = Fixture::create_suspended(job, &game, &fence);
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
