//! A closed, generated Windows process tree. The copied test executable
//! enters one of two fixed subprocess roles through the same test entry.
//! The roles do no game, archive or receipt work.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead as _, Write as _};
use std::os::windows::io::{AsRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{
    DuplicateHandle, GetHandleInformation, DUPLICATE_SAME_ACCESS, ERROR_SHARING_VIOLATION, HANDLE,
    HANDLE_FLAG_INHERIT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, SYNCHRONIZE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, GetProcessId, ResumeThread,
};

use crate::private;
use crate::session_model::{self as model, Accounting, Authority, Loss, Owner, Refused, RootState};
use crate::windows_files::{
    directory_identity, ntstatus_to_io, regular_identity, AnchoredDir, FileIdentity, ALL_SHARE,
    FILE_NON_DIRECTORY_FILE, FILE_READ_DATA,
};
use crate::windows_process::{
    evidence, image_identity, owned_handle, process_creation_time, spawn_line_reader, wait_handle,
    Job,
};
use crate::windows_spawn::spawn_session_fixture;

const TIMEOUT: Duration = Duration::from_secs(30);
const IMAGE: &str = "session-fixture.exe";
const TEST: &str = "native::owned_windows_tree_blocks_archive_until_observed_drain";
// Keep the generated controller traces distinct and avoid concurrent large
// executable/archive copies. Each copied subprocess enters the role above
// its controller's acquisition of this mutex.
static NATIVE_CONTROLLER: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn args() -> Vec<OsString> {
    ["--exact", TEST, "--nocapture"]
        .into_iter()
        .map(OsString::from)
        .collect()
}

fn command() -> String {
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line).unwrap();
    line.trim_end().to_owned()
}

fn input(expected: &str) {
    assert_eq!(command(), expected, "fixture control message");
}

fn marker(text: &str) {
    // A leading newline isolates the marker from libtest's progress output.
    println!("\n{text}");
    io::stdout().flush().unwrap();
}

fn receive(lines: &Receiver<String>, prefix: &str) -> String {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let line = lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|error| panic!("waiting for {prefix}: {error}"));
        if line.starts_with(prefix) {
            return line;
        }
    }
}

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn non_inherited(handle: HANDLE) -> io::Result<()> {
    let mut flags = 0;
    // SAFETY: the retained handle and output storage are live.
    checked(unsafe { GetHandleInformation(handle, &mut flags) })?;
    if flags & HANDLE_FLAG_INHERIT != 0 {
        return Err(io::Error::other("unexpected inheritable handle"));
    }
    Ok(())
}

fn resume(thread: &OwnedHandle) {
    // SAFETY: this is the thread handle returned by our suspended creation.
    assert_eq!(unsafe { ResumeThread(thread.as_raw_handle()) }, 1);
}

/// This is an actual descendant of the test's root process. The root keeps
/// its creation handles until the controller has duplicated and checked the
/// helper's exact process handle and explicitly allowed it to run.
fn fixture_root(installed: bool) {
    let exe = std::env::current_exe().unwrap();
    assert_eq!(exe.file_name().unwrap(), IMAGE);
    let dir = AnchoredDir::open(exe.parent().unwrap()).unwrap();
    let image = if installed {
        // The ordinary extractor can inherit the owner's ACL. Use its
        // existing anchored source check; the controller still pins the
        // exact selected image and receipt before creating this process.
        crate::uninstall_archive::source_file(&dir, IMAGE, false).unwrap()
    } else {
        private::open_file(&dir, IMAGE).unwrap()
    };
    let (reader, writer) = io::pipe().unwrap();
    let nul = File::open("NUL").unwrap();
    let drive = PathBuf::from(dir.canonical.strip_prefix(r"\\?\").unwrap());
    let child = spawn_session_fixture(
        &drive.join(IMAGE),
        &args(),
        &drive,
        [reader.as_raw_handle(), io::stdout().as_raw_handle()],
        nul.as_raw_handle(),
        None,
    );
    drop(reader);
    let created = process_creation_time(child.process.as_raw_handle()).unwrap();
    assert_eq!(
        image_identity(&child.process).unwrap(),
        regular_identity(&image).unwrap()
    );
    marker(&format!(
        "helper-handoff {} {} {} {}",
        child.pid,
        created,
        child.process.as_raw_handle() as usize,
        writer.as_raw_handle() as usize,
    ));
    input("resume-helper");
    resume(&child.thread);
    input("exit-root");
    // The controller already owns the duplicated process and pipe handles.
    // Ending this root leaves the helper inside the original managed Job.
}

fn fixture_helper() {
    marker("helper-ready");
    input("exit-helper");
    marker("helper-finished");
}

/// Duplicate a handle from the known, retained root while it is blocked in
/// the fixed handoff protocol. No process is found or opened by PID.
fn duplicate(root: &OwnedHandle, reported: usize) -> OwnedHandle {
    let mut result = ptr::null_mut();
    // SAFETY: root is our own child; the protocol keeps the reported handle
    // open until acknowledgement. The resulting handle is non-inheritable.
    checked(unsafe {
        DuplicateHandle(
            root.as_raw_handle(),
            reported as HANDLE,
            GetCurrentProcess(),
            &mut result,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    })
    .expect("duplicate exact fixture handle");
    let handle = owned_handle(result, "duplicated fixture handle");
    non_inherited(handle.as_raw_handle()).unwrap();
    handle
}

fn id(identity: FileIdentity) -> model::Identity {
    model::Identity(identity.volume_serial.into(), identity.file_index.into())
}

struct Lock {
    file: File,
    identity: FileIdentity,
    root: FileIdentity,
    name: String,
}

impl Lock {
    fn new(root: &AnchoredDir) -> Self {
        let name = format!(
            "session-{:08x}-{:016x}.lock",
            root.identity.volume_serial, root.identity.file_index
        );
        let file = private::fixtures::create_exclusive(root, &name).unwrap();
        let identity = regular_identity(&file).unwrap();
        let lock = Self {
            file,
            identity,
            root: root.identity,
            name,
        };
        lock.verify(root).unwrap();
        lock
    }

    fn verify(&self, root: &AnchoredDir) -> io::Result<()> {
        non_inherited(self.file.as_raw_handle())?;
        private::fixtures::verify_private_file(&self.file)?;
        if directory_identity(&root.handle)? != self.root
            || regular_identity(&self.file)? != self.identity
        {
            return Err(io::Error::other("installation or lock identity changed"));
        }
        // A second cooperating opener of the exact physical root and fixed
        // lock must be refused by NTFS, even using a separate directory handle.
        let second = AnchoredDir::open(&root.path)?;
        if second.identity != self.root {
            return Err(io::Error::other("installation identity changed"));
        }
        match second.nt_open_relative(
            &self.name,
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            ALL_SHARE,
            FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        ) {
            Err(status)
                if ntstatus_to_io(status).raw_os_error()
                    == Some(ERROR_SHARING_VIOLATION as i32) =>
            {
                Ok(())
            }
            _ => Err(io::Error::other(
                "exclusive installation lock not established",
            )),
        }
    }
}

struct ExactProcess {
    handle: OwnedHandle,
    pid: u32,
    created: u64,
    image: FileIdentity,
}

impl ExactProcess {
    fn pin(handle: OwnedHandle, pid: u32, image: FileIdentity, job: &Job) -> Self {
        let created = process_creation_time(handle.as_raw_handle()).unwrap();
        assert_ne!(created, 0);
        let process = Self {
            handle,
            pid,
            created,
            image,
        };
        assert_eq!(process.observe(job).unwrap(), RootState::Running);
        evidence(&format!("session-member pid={pid} handle=0x{:x} created={created} image={image:?} verified-in-job=true", process.handle.as_raw_handle() as usize));
        process
    }

    fn observe(&self, job: &Job) -> io::Result<RootState> {
        let handle = self.handle.as_raw_handle();
        // SAFETY: the handle was returned at creation or duplicated from it.
        if unsafe { GetProcessId(handle) } != self.pid
            || process_creation_time(handle)? != self.created
        {
            return Err(io::Error::other("process identity changed"));
        }
        match wait_handle(handle, Duration::ZERO) {
            WAIT_TIMEOUT => {
                if !job.contains(handle)? || image_identity(&self.handle)? != self.image {
                    return Err(io::Error::other(
                        "live process image or Job membership changed",
                    ));
                }
                Ok(RootState::Running)
            }
            WAIT_OBJECT_0 => {
                let mut code = 0;
                // SAFETY: the exact process is signalled; output is writable.
                checked(unsafe { GetExitCodeProcess(handle, &mut code) })?;
                Ok(if code == 0 {
                    RootState::ExitedCleanly
                } else {
                    RootState::Crashed
                })
            }
            _ => Err(io::Error::last_os_error()),
        }
    }
}

struct Observations<'a> {
    job: &'a Job,
    root: &'a ExactProcess,
    helper: &'a ExactProcess,
    identity: model::Job,
    install: &'a AnchoredDir,
}

impl Observations<'_> {
    fn sample(&self, lock: Option<&Lock>) -> Result<Accounting, Loss> {
        lock.ok_or(Loss::OwnerLost)?
            .verify(self.install)
            .map_err(|error| {
                evidence(&format!("session-lock-check failed: {error}"));
                Loss::OwnerLost
            })?;
        let root = self.root.observe(self.job).map_err(|error| {
            evidence(&format!("session-root-observation failed: {error}"));
            Loss::QueryFailed
        })?;
        let helper = self.helper.observe(self.job).map_err(|error| {
            evidence(&format!("session-helper-observation failed: {error}"));
            Loss::QueryFailed
        })?;
        if root == RootState::Crashed || helper == RootState::Crashed {
            return Err(Loss::Crash);
        }
        let (total, active_members) = self.job.process_counts().map_err(|error| {
            evidence(&format!("session-job-accounting failed: {error}"));
            Loss::QueryFailed
        })?;
        let known_live_helpers = u32::from(helper == RootState::Running);
        evidence(&format!(
            "session-account root={root:?} helper={helper:?} active={active_members} total={total}"
        ));
        // Both processes are held at explicit protocol checkpoints. Any
        // unexplained member or contradictory active count voids the proof.
        if total != 2
            || active_members != u32::from(root == RootState::Running) + known_live_helpers
        {
            return Err(Loss::QueryFailed);
        }
        Ok(Accounting {
            job: self.identity,
            root,
            active_members,
            known_live_helpers,
            fresh: true,
        })
    }

    fn account(
        &self,
        authority: &mut Authority,
        owner: Owner,
        lock: Option<&Lock>,
    ) -> Result<Accounting, Refused> {
        match self.sample(lock) {
            Ok(accounting) => {
                authority.account(owner, accounting)?;
                Ok(accounting)
            }
            Err(loss) => {
                evidence(&format!("session-unverified {loss:?}"));
                authority.lose(owner, loss)?;
                Err(Refused::EvidenceChanged)
            }
        }
    }
}

/// Accounting may lag an exact exit signal. The deadline only bounds the
/// observation; reaching it gives no idle authority.
fn wait_active(job: &Job, expected: u32) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let active = job.active_processes().expect("query active Job members");
        if active == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Job active count {active}, expected {expected}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct OwnedTree {
    job: Job,
    root: ExactProcess,
    helper: ExactProcess,
    identity: model::Job,
    root_control: io::PipeWriter,
    helper_control: File,
    lines: Receiver<String>,
}

fn start_tree(
    directory: &AnchoredDir,
    image: FileIdentity,
    image_fingerprint: model::Fingerprint,
    authority: &mut Authority,
    owner: Owner,
    installed: bool,
) -> OwnedTree {
    let job = Job::create_owned();
    non_inherited(job.handle()).unwrap();
    let (stdin, mut root_control) = io::pipe().unwrap();
    let (stdout, writer) = io::pipe().unwrap();
    let nul = File::open("NUL").unwrap();
    let dir = Path::new(directory.canonical.strip_prefix(r"\\?\").unwrap());
    let child = spawn_session_fixture(
        &dir.join(IMAGE),
        &args(),
        dir,
        [stdin.as_raw_handle(), writer.as_raw_handle()],
        nul.as_raw_handle(),
        Some(job.handle()),
    );
    drop((stdin, writer, nul));
    let lines = spawn_line_reader(stdout);
    let root = ExactProcess::pin(child.process, child.pid, image, &job);
    let identity = model::Job {
        root: model::Process {
            handle: root.handle.as_raw_handle() as usize as u64,
            created_at: root.created,
            image: image_fingerprint,
        },
        handle: job.handle() as usize as u64,
        private_from_creation: true,
    };
    authority.started(owner, identity).unwrap();
    resume(&child.thread);
    let role = if installed {
        "fixture-root-installed"
    } else {
        "fixture-root"
    };
    writeln!(root_control, "{role}").unwrap();
    let handoff = receive(&lines, "helper-handoff ");
    let fields: Vec<u64> = handoff
        .split_whitespace()
        .skip(1)
        .map(|field| field.parse().unwrap())
        .collect();
    let [pid, created, handle, control] = fields.as_slice() else {
        panic!("invalid fixture handoff");
    };
    let helper = ExactProcess::pin(
        duplicate(&root.handle, *handle as usize),
        *pid as u32,
        image,
        &job,
    );
    assert_eq!(helper.created, *created);
    evidence(&format!(
        "session-owned controller_pid={} root_pid={} helper_pid={}",
        std::process::id(),
        root.pid,
        helper.pid
    ));
    let mut helper_control = File::from(duplicate(&root.handle, *control as usize));
    writeln!(root_control, "resume-helper").unwrap();
    writeln!(helper_control, "fixture-helper").unwrap();
    assert_eq!(receive(&lines, "helper-ready"), "helper-ready");
    OwnedTree {
        job,
        root,
        helper,
        identity,
        root_control,
        helper_control,
        lines,
    }
}

#[test]
fn owned_windows_tree_blocks_archive_until_observed_drain() {
    let exe = std::env::current_exe().unwrap();
    // The ordinary Cargo test binary runs the controller. Its private,
    // byte-identical copy runs only this exact test and a fixed pipe role.
    if exe.file_name().unwrap() == IMAGE {
        assert!(std::env::args_os().skip(1).eq(args()));
        match command().as_str() {
            "fixture-root" => fixture_root(false),
            "fixture-root-installed" => fixture_root(true),
            "fixture-helper" => fixture_helper(),
            _ => panic!("invalid fixture role"),
        }
        return;
    }
    let _one = NATIVE_CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let temp = tempfile::tempdir().unwrap();
    let parent = AnchoredDir::open(temp.path()).unwrap();
    let install = private::create(&parent, "generated-install").unwrap();
    let content = private::create(&install, "content").unwrap();
    // Like the existing pinned indie_cli fixture, only bytes of our own
    // source-built executable are accepted. Its fixed test-only modes allow
    // a pipe-controlled descendant instead of the five-second fixture pause.
    let bytes = fs::read(exe).unwrap();
    let pinned = private::fixtures::pin_executable(&content, IMAGE, &bytes).unwrap();
    let image = regular_identity(&pinned).unwrap();
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    drop(bytes);
    let lock = Lock::new(&install);
    evidence(&format!(
        "session-install root={:?} lock={:?} non-inherited=true",
        install.identity, lock.identity
    ));

    let (_, mut live) = super::fixture();
    live.installation.root = id(install.identity);
    live.installation.parent = id(parent.identity);
    live.installation.content = id(content.identity);
    live.installation.selection = model::Selection {
        program: "content/session-fixture.exe",
        ancestors: vec![id(content.identity)],
        image: model::Fingerprint(id(image), digest),
    };
    // Other fields are generated model values. The closed writer contract
    // applies only to this fixture; no outside-writer evidence is inferred.
    live.save = model::Save::ConfirmedNone;
    let mut model = model::Model::default();
    model.register_fresh(live.installation.clone()).unwrap();
    let authority = model.authority(live.installation.root).unwrap();
    let owner = authority
        .reserve_play(
            authority.revision(),
            1,
            &live.installation,
            live.cooperating_writers,
        )
        .unwrap();

    let OwnedTree {
        job,
        root,
        helper,
        identity,
        mut root_control,
        mut helper_control,
        lines,
    } = start_tree(
        &content,
        image,
        live.installation.selection.image,
        authority,
        owner,
        false,
    );
    let observations = Observations {
        job: &job,
        root: &root,
        helper: &helper,
        identity,
        install: &install,
    };
    let both = observations.account(authority, owner, Some(&lock)).unwrap();
    assert_eq!(
        (both.root, both.active_members, both.known_live_helpers),
        (RootState::Running, 2, 1)
    );
    assert_eq!(
        authority.begin_archive(owner, live.clone(), model::Mode::GameAndSave),
        Err(Refused::BusyOrUnverified)
    );

    writeln!(root_control, "exit-root").unwrap();
    assert_eq!(
        wait_handle(root.handle.as_raw_handle(), TIMEOUT),
        WAIT_OBJECT_0
    );
    wait_active(&job, 1);
    let surviving = observations.account(authority, owner, Some(&lock)).unwrap();
    assert_eq!(
        (
            surviving.root,
            surviving.active_members,
            surviving.known_live_helpers
        ),
        (RootState::ExitedCleanly, 1, 1)
    );
    assert_eq!(
        authority.begin_archive(owner, live.clone(), model::Mode::GameAndSave),
        Err(Refused::BusyOrUnverified)
    );
    evidence("session-archive-refused surviving helper");

    writeln!(helper_control, "exit-helper").unwrap();
    assert_eq!(receive(&lines, "helper-finished"), "helper-finished");
    assert_eq!(
        wait_handle(helper.handle.as_raw_handle(), TIMEOUT),
        WAIT_OBJECT_0
    );
    wait_active(&job, 0);
    assert_eq!(
        job.total_processes(),
        2,
        "lifetime count includes exited fixtures"
    );
    let drained = observations.account(authority, owner, Some(&lock)).unwrap();
    assert_eq!(
        (
            drained.root,
            drained.active_members,
            drained.known_live_helpers
        ),
        (RootState::ExitedCleanly, 0, 0)
    );
    // Reobserve immediately before lending authority to the synthetic probe.
    observations.account(authority, owner, Some(&lock)).unwrap();
    assert!(authority
        .begin_archive(owner, live.clone(), model::Mode::GameAndSave)
        .is_ok());
    evidence("session-archive-probe passed with fresh active=0; no archive work");

    // A real release of the non-inherited lock invalidates even this history.
    drop(lock);
    assert_eq!(
        observations.account(authority, owner, None),
        Err(Refused::EvidenceChanged)
    );
    assert_eq!(
        authority.begin_archive(owner, live, model::Mode::GameAndSave),
        Err(Refused::BusyOrUnverified)
    );
    evidence("session-archive-refused lock released");
}

/// Join the production reservation prerequisite to the already closed native
/// fixture protocol. The controller still owns the actual Job and process
/// handles. The reservation cannot consume the fixture's drain observation.
#[test]
fn managed_play_reservation_survives_exact_fixture_tree() {
    use crate::flow::install_play::GeneratedPlay;
    use gmm_lib::zip_game_install::{inspect, install, plan_install, PlaySessions};
    use std::io::Cursor;
    use zip::write::SimpleFileOptions;

    let _one = NATIVE_CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let temp = tempfile::tempdir().unwrap();
    let canonical = fs::canonicalize(temp.path()).unwrap();
    let parent = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    let source = parent.join("generated.zip");
    let image = fs::read(std::env::current_exe().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file(IMAGE, options).unwrap();
    zip.write_all(&image).unwrap();
    zip.start_file("data.txt", options).unwrap();
    zip.write_all(b"generated").unwrap();
    let original = zip.finish().unwrap().into_inner();
    fs::write(&source, &original).unwrap();
    let view = install(
        plan_install(&inspect(&source).unwrap(), &parent).unwrap(),
        true,
    )
    .unwrap();
    assert_eq!(view.selected(), Some(IMAGE));
    let child = view.installation();
    let claim = child.join("zip-play-pending-v1.json");
    assert!(!claim.try_exists().unwrap());

    let sessions = PlaySessions::default();
    let request = sessions.clone();
    let reservation = request.reserve_play(&view).unwrap();
    drop(request);
    assert!(sessions.retains(&reservation).unwrap());
    assert!(File::open(&claim).is_err());

    // GeneratedPlay independently proves the selected installed image is
    // our exact source-built test executable before start_tree can run it.
    let play = GeneratedPlay::open(child).unwrap();
    let mut digest = [0; 32];
    hex::decode_to_slice(&play.image().sha256, &mut digest).unwrap();
    let mut receipt_digest = [0; 32];
    hex::decode_to_slice(&play.receipt().sha256, &mut receipt_digest).unwrap();
    let installation = model::Installation {
        root: id(play.root().identity),
        parent: id(play.parent_identity()),
        content: id(play.content().identity),
        receipt: model::Fingerprint(id(play.receipt().identity), receipt_digest),
        selection: model::Selection {
            program: IMAGE,
            ancestors: vec![id(play.content().identity)],
            image: model::Fingerprint(id(play.image().identity), digest),
        },
    };
    let mut registry = model::Model::default();
    registry.register_fresh(installation.clone()).unwrap();
    let authority = registry.authority(installation.root).unwrap();
    let owner = authority
        .reserve_play(authority.revision(), 1, &installation, true)
        .unwrap();
    let OwnedTree {
        job,
        root,
        helper,
        mut root_control,
        mut helper_control,
        lines,
        ..
    } = start_tree(
        play.content(),
        play.image().identity,
        installation.selection.image,
        authority,
        owner,
        true,
    );
    wait_active(&job, 2);
    assert_eq!(root.observe(&job).unwrap(), RootState::Running);
    assert_eq!(helper.observe(&job).unwrap(), RootState::Running);
    assert!(PlaySessions::default().reserve_play(&view).is_err());

    writeln!(root_control, "exit-root").unwrap();
    assert_eq!(
        wait_handle(root.handle.as_raw_handle(), TIMEOUT),
        WAIT_OBJECT_0
    );
    wait_active(&job, 1);
    assert_eq!(root.observe(&job).unwrap(), RootState::ExitedCleanly);
    assert_eq!(helper.observe(&job).unwrap(), RootState::Running);
    assert!(sessions.retains(&reservation).unwrap());
    assert!(sessions.reserve_play(&view).is_err());
    assert!(File::open(&claim).is_err());
    evidence("production ZIP Play reservation retained after exact root exit and active helper");

    writeln!(helper_control, "exit-helper").unwrap();
    assert_eq!(receive(&lines, "helper-finished"), "helper-finished");
    assert_eq!(
        wait_handle(helper.handle.as_raw_handle(), TIMEOUT),
        WAIT_OBJECT_0
    );
    wait_active(&job, 0);
    assert_eq!(helper.observe(&job).unwrap(), RootState::ExitedCleanly);
    assert_eq!(job.total_processes(), 2);
    assert!(sessions.retains(&reservation).unwrap());
    assert!(sessions.reserve_play(&view).is_err());
    // There is no production drain/terminal adapter. The observation above
    // is about the fixture only. Even releasing the registry cannot authorize
    // another launch or any archive operation from the existing witness.
    drop(sessions);
    let bytes = fs::read(&claim).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        record["root"],
        serde_json::to_value(play.root().identity).unwrap()
    );
    assert_eq!(
        record["receipt"],
        serde_json::to_value(play.receipt()).unwrap()
    );
    assert_eq!(
        record["candidate"]["file"],
        serde_json::to_value(play.image()).unwrap()
    );
    assert_eq!(record["candidate"]["path"], IMAGE);
    assert!(PlaySessions::default().reserve_play(&view).is_err());
    assert_eq!(fs::read(&claim).unwrap(), bytes);
    assert_eq!(fs::read(&source).unwrap(), original);
    assert_eq!(fs::read(child.join("archive.zip")).unwrap(), original);
    assert_eq!(
        fs::read(child.join("content/data.txt")).unwrap(),
        b"generated"
    );
    assert_eq!(fs::read_dir(child.join("archives")).unwrap().count(), 0);
    evidence(
        "exact generated fixture tree drained; reservation remains denial-only after owner loss",
    );
}

#[path = "held_archive.rs"]
mod held_archive;
