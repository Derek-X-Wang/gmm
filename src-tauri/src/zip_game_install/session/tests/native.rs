//! The #551/#552 suspended root/helper protocol, with the actual retained
//! session owner receiving the native observations. The only executable is a
//! byte-identical copy of this source-built unit test, with fixed pipe roles.

use super::windows_files::regular_identity;
use super::windows_process::{
    evidence, image_identity, process_creation_time, spawn_line_reader, wait_handle, Job,
};
use super::windows_spawn::spawn_session_fixture;
use super::*;
use std::ffi::OsString;
use std::io::{self, BufRead as _};
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    DuplicateHandle, GetHandleInformation, DUPLICATE_SAME_ACCESS, HANDLE, HANDLE_FLAG_INHERIT,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, GetProcessId, ResumeThread, TerminateProcess,
};

mod owner_loss;

const IMAGE: &str = "managed-play-fixture.exe";
const TEST: &str = "zip_game_install::session::tests::native::managed_play_native_tree_completion";
const TIMEOUT: Duration = Duration::from_secs(30);
static CONTROLLER: Mutex<()> = Mutex::new(());

fn args() -> Vec<OsString> {
    ["--exact", TEST, "--nocapture"]
        .into_iter()
        .map(OsString::from)
        .collect()
}

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn non_inherited(handle: HANDLE) -> io::Result<()> {
    let mut flags = 0;
    // SAFETY: the handle remains owned and the output is writable.
    checked(unsafe { GetHandleInformation(handle, &mut flags) })?;
    if flags & HANDLE_FLAG_INHERIT != 0 {
        return Err(io::Error::other("unexpected inheritable fixture handle"));
    }
    Ok(())
}

fn command() -> String {
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line).unwrap();
    line.trim_end().to_owned()
}

fn marker(text: &str) {
    println!("\n{text}");
    io::stdout().flush().unwrap();
}

fn receive(lines: &Receiver<String>, prefix: &str) -> Result<String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let line = lines.recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
        if line.starts_with(prefix) {
            return Ok(line);
        }
    }
}

fn resume(thread: &OwnedHandle) -> Result<()> {
    // SAFETY: this is the original suspended creation's thread handle.
    if unsafe { ResumeThread(thread.as_raw_handle()) } != 1 {
        return Err("fixture thread did not resume from its original suspension".into());
    }
    Ok(())
}

// The exact handle is guarded as soon as creation/duplication returns, before
// even querying its identity. Record PID and creation time before any further
// checks. An unknown identity never authorizes explicit termination.
struct Process {
    handle: OwnedHandle,
    pid: u32,
    created: Option<u64>,
    verified: bool,
    cleanup: bool,
}

impl Process {
    fn retain(handle: OwnedHandle, pid: u32) -> Self {
        Self {
            handle,
            pid,
            created: None,
            verified: false,
            cleanup: true,
        }
    }

    fn record(&mut self) -> Result<()> {
        // SAFETY: creation or duplication provided the continuously owned handle.
        if unsafe { GetProcessId(self.handle.as_raw_handle()) } != self.pid || self.pid == 0 {
            return Err("fixture PID does not match its handle".into());
        }
        let created = process_creation_time(self.handle.as_raw_handle())?;
        if created == 0 {
            return Err("missing fixture creation identity".into());
        }
        self.created = Some(created);
        Ok(())
    }

    fn identity_matches(&self) -> bool {
        // SAFETY: the held handle remains valid throughout these queries.
        (unsafe { GetProcessId(self.handle.as_raw_handle()) }) == self.pid
            && self.created.is_some()
            && process_creation_time(self.handle.as_raw_handle()).ok() == self.created
    }

    fn pin(&mut self, job: &Job, image: FileIdentity) -> Result<()> {
        self.record()?;
        non_inherited(self.handle.as_raw_handle())?;
        if wait_handle(self.handle.as_raw_handle(), Duration::ZERO) != WAIT_TIMEOUT
            || !job.contains(self.handle.as_raw_handle())?
            || image_identity(&self.handle)? != image
        {
            return Err("suspended fixture image or Job membership changed".into());
        }
        self.verified = true;
        evidence(&format!(
            "managed-play-native member pid={} created={:?} image={image:?} verified-in-job=true",
            self.pid, self.created
        ));
        Ok(())
    }

    fn exited(&self, job: &Job, image: FileIdentity) -> Result<bool> {
        if !self.verified || !self.identity_matches() {
            return Err("lost exact fixture process identity".into());
        }
        non_inherited(self.handle.as_raw_handle())?;
        match wait_handle(self.handle.as_raw_handle(), Duration::ZERO) {
            WAIT_TIMEOUT => {
                if !job.contains(self.handle.as_raw_handle())?
                    || image_identity(&self.handle)? != image
                {
                    return Err("live fixture image or Job membership changed".into());
                }
                Ok(false)
            }
            WAIT_OBJECT_0 => {
                // Membership/image were verified before resume and at each
                // live observation. The same retained object is now signalled.
                let mut code = 0;
                // SAFETY: the process handle and exit-code output are valid.
                checked(unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &mut code) })?;
                if code != 0 {
                    return Err("fixture exited abnormally".into());
                }
                Ok(true)
            }
            _ => Err(io::Error::last_os_error().into()),
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let handle = self.handle.as_raw_handle();
        if self.cleanup
            && wait_handle(handle, Duration::ZERO) == WAIT_TIMEOUT
            && self.identity_matches()
        {
            // SAFETY: only our retained creation/duplicate handle, with its
            // original identity rechecked. No PID lookup or shared Job control.
            let ok = unsafe { TerminateProcess(handle, 1) };
            if ok != 0 {
                wait_handle(handle, Duration::from_secs(5));
            }
        }
    }
}

// The helper's original handle stays with this root until the controller has
// received, recorded and verified its own duplicate. The controller's private
// kill-on-close Job is also containment for a partial/failing handoff.
fn fixture_root() {
    let exe = std::env::current_exe().unwrap();
    assert_eq!(exe.file_name().unwrap(), IMAGE);
    let image = File::open(&exe).unwrap();
    let dir = exe.parent().unwrap();
    let (reader, writer) = io::pipe().unwrap();
    let nul = File::open("NUL").unwrap();
    let child = spawn_session_fixture(
        &exe,
        &args(),
        dir,
        [reader.as_raw_handle(), io::stdout().as_raw_handle()],
        nul.as_raw_handle(),
        None,
    );
    let mut helper = Process::retain(child.process, child.pid);
    helper.record().unwrap();
    drop(reader);
    assert_eq!(
        image_identity(&helper.handle).unwrap(),
        regular_identity(&image).unwrap()
    );
    marker(&format!(
        "helper-handoff {} {} {} {}",
        helper.pid,
        helper.created.unwrap(),
        helper.handle.as_raw_handle() as usize,
        writer.as_raw_handle() as usize
    ));
    assert_eq!(command(), "resume-helper");
    resume(&child.thread).unwrap();
    // The controller already owns the verified duplicate, even on failure.
    helper.cleanup = false;
    assert_eq!(command(), "exit-root");
}

fn duplicate(root: &Process, reported: usize) -> Result<OwnedHandle> {
    if !root.identity_matches() || reported == 0 {
        return Err("lost fixture root or missing handoff handle".into());
    }
    let mut result = std::ptr::null_mut();
    // SAFETY: the known fixture root holds the reported handle until explicit
    // acknowledgement. No process lookup is involved.
    checked(unsafe {
        DuplicateHandle(
            root.handle.as_raw_handle(),
            reported as HANDLE,
            GetCurrentProcess(),
            &mut result,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    })?;
    // SAFETY: DuplicateHandle succeeded and returned our owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(result) })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    None,
    Root,
    Helper,
}

struct Tree {
    root: Option<Process>,
    helper: Option<Process>,
    root_control: Option<io::PipeWriter>,
    helper_control: Option<File>,
    lines: Option<Receiver<String>>,
    image: FileIdentity,
    observations: Vec<Sample>,
    // Drop the private Job after the exact process guards. Its only members
    // are the suspended root and the fixed descendant; it isolates unwind.
    job: Job,
}

fn fixture_dir(held: &HeldPlay, image: FileIdentity) -> Result<&Path> {
    let candidate = &held.pinned.candidate;
    (&held.pinned._file).rewind()?;
    let (actual, bytes) = read_open_regular(&held.pinned._file)?;
    if candidate.path != IMAGE
        || actual != candidate.file
        || actual.identity != image
        || bytes != fs::read(std::env::current_exe()?)?
    {
        return Err("only the exact source-built inert fixture may run".into());
    }
    let directory = held
        .pinned
        ._dirs
        .last()
        .ok_or("missing fixture directory")?;
    Ok(Path::new(
        directory
            .canonical
            .strip_prefix(r"\\?\")
            .ok_or("missing local path")?,
    ))
}

impl Tree {
    fn new(image: FileIdentity) -> Self {
        Self {
            root: None,
            helper: None,
            root_control: None,
            helper_control: None,
            lines: None,
            image,
            observations: Vec::new(),
            job: Job::create_owned(),
        }
    }

    fn start(&mut self, held: &HeldPlay, stop: Stop) -> Result<()> {
        let dir = fixture_dir(held, self.image)?;
        non_inherited(self.job.handle())?;
        let (stdin, root_control) = io::pipe()?;
        let (stdout, writer) = io::pipe()?;
        let nul = File::open("NUL")?;
        self.root_control = Some(root_control);
        let child = spawn_session_fixture(
            &dir.join(IMAGE),
            &args(),
            dir,
            [stdin.as_raw_handle(), writer.as_raw_handle()],
            nul.as_raw_handle(),
            Some(self.job.handle()),
        );
        self.root = Some(Process::retain(child.process, child.pid));
        let root = self.root.as_mut().unwrap();
        root.pin(&self.job, self.image)?;
        if stop == Stop::Root {
            return Err("generated failure after retaining suspended root".into());
        }
        drop((stdin, writer, nul));
        self.lines = Some(spawn_line_reader(stdout));
        resume(&child.thread)?;
        writeln!(self.root_control.as_mut().unwrap(), "fixture-root")?;
        let handoff = receive(self.lines.as_ref().unwrap(), "helper-handoff ")?;
        let fields: Vec<u64> = handoff
            .split_whitespace()
            .skip(1)
            .map(str::parse)
            .collect::<std::result::Result<_, _>>()?;
        let [pid, created, handle, control] = fields.as_slice() else {
            return Err("invalid fixture handoff".into());
        };
        let pid = u32::try_from(*pid)?;
        let handle = duplicate(root, usize::try_from(*handle)?)?;
        self.helper = Some(Process::retain(handle, pid));
        let helper = self.helper.as_mut().unwrap();
        // The duplicated handle is held even if its provenance contradicts
        // the handoff. Explicit cleanup is permitted only after verification.
        helper.cleanup = false;
        helper.pin(&self.job, self.image)?;
        if helper.created != Some(*created) || root.pid == helper.pid {
            return Err("fixture helper handoff identity changed".into());
        }
        helper.cleanup = true;
        if stop == Stop::Helper {
            return Err("generated failure after retaining suspended helper".into());
        }
        self.helper_control = Some(File::from(duplicate(root, usize::try_from(*control)?)?));
        non_inherited(self.helper_control.as_ref().unwrap().as_raw_handle())?;
        writeln!(self.root_control.as_mut().unwrap(), "resume-helper")?;
        writeln!(self.helper_control.as_mut().unwrap(), "fixture-helper")?;
        if receive(self.lines.as_ref().unwrap(), "helper-ready")? != "helper-ready" {
            return Err("unexpected helper readiness".into());
        }
        Ok(())
    }

    fn sample(&self) -> Result<Sample> {
        non_inherited(self.job.handle())?;
        let root_exited = self
            .root
            .as_ref()
            .ok_or("missing retained root")?
            .exited(&self.job, self.image)?;
        let helper_exited = self
            .helper
            .as_ref()
            .ok_or("missing retained helper")?
            .exited(&self.job, self.image)?;
        let (total, active) = self.job.process_counts()?;
        evidence(&format!("managed-play-native root_exited={root_exited} helper_exited={helper_exited} active={active} total={total}"));
        Ok(Sample {
            root_exited,
            helper_exited,
            active,
            total,
        })
    }

    // This wait only synchronizes generated checkpoints; the owner separately
    // queries both exact handles and fresh accounting in every observation.
    fn wait_active(&self, expected: u32) {
        let deadline = Instant::now() + TIMEOUT;
        while self.job.active_processes().unwrap() != expected {
            assert!(
                Instant::now() < deadline,
                "fixture accounting did not settle"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl OwnedDrain for Arc<Mutex<Tree>> {
    fn observe(&self) -> Result<Drain> {
        let mut tree = self.lock().map_err(|_| "lost fixture tree")?;
        let sample = tree.sample()?;
        tree.observations.push(sample);
        sample.drain()
    }
}

fn start(
    sessions: &PlaySessions,
    reservation: &PlayReservation,
    stop: Stop,
    retained: &mut Option<Arc<Mutex<Tree>>>,
) -> CommandResult<()> {
    sessions.with_owner(reservation, |owner| {
        owner.consume_unstarted().map_err(reopen_error)?;
        let tree = Arc::new(Mutex::new(Tree::new(
            owner.play.pinned.candidate.file.identity,
        )));
        // Install the native owner before any process can be created, and
        // keep it in the same generation even on a partial handoff error.
        owner.session = Some(Box::new(Arc::clone(&tree)));
        *retained = Some(Arc::clone(&tree));
        tree.lock()
            .unwrap()
            .start(&owner.play, stop)
            .map_err(reopen_error)?;
        owner.recheck().map_err(reopen_error)?;
        owner.phase = Phase::Owned;
        Ok(())
    })
}

/// The independently controlled fixture tree cannot confer drain authority
/// on a standalone reservation, even after its exact members have exited.
#[test]
fn managed_play_reservation_survives_exact_fixture_tree() {
    let _one = CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let image = fs::read(std::env::current_exe().unwrap()).unwrap();
    let fixture = Fixture::new(&[(IMAGE, &image), ("data.txt", b"generated")]);
    let original = fs::read(&fixture.source).unwrap();
    let view = &fixture.view;
    assert_eq!(view.selected(), Some(IMAGE));
    let child = fixture.root();
    let claim = fixture.claim();
    fixture.assert_no_claim();

    let sessions = PlaySessions::default();
    let request = sessions.clone();
    let reservation = request.reserve_play(view).unwrap();
    drop(request);
    assert!(sessions.retains(&reservation).unwrap());
    assert!(File::open(&claim).is_err());

    // Reopen independent held evidence and use the same exact-image fixture
    // verifier as the other native unit tests. The controller owns this tree;
    // the registry never receives it or its observations.
    let play = HeldPlay::open(view).unwrap();
    let mut tree = Tree::new(play.pinned.candidate.file.identity);
    tree.start(&play, Stop::None).unwrap();
    tree.wait_active(2);
    assert_eq!(tree.sample().unwrap(), BOTH_ACTIVE);
    assert!(PlaySessions::default().reserve_play(view).is_err());

    writeln!(tree.root_control.as_mut().unwrap(), "exit-root").unwrap();
    assert_eq!(
        wait_handle(tree.root.as_ref().unwrap().handle.as_raw_handle(), TIMEOUT),
        WAIT_OBJECT_0
    );
    tree.wait_active(1);
    assert_eq!(tree.sample().unwrap(), HELPER_ACTIVE);
    assert!(sessions.retains(&reservation).unwrap());
    assert!(sessions.reserve_play(view).is_err());
    assert!(File::open(&claim).is_err());
    evidence("production ZIP Play reservation retained after exact root exit and active helper");

    writeln!(tree.helper_control.as_mut().unwrap(), "exit-helper").unwrap();
    assert_eq!(
        receive(tree.lines.as_ref().unwrap(), "helper-finished").unwrap(),
        "helper-finished"
    );
    assert_eq!(
        wait_handle(
            tree.helper.as_ref().unwrap().handle.as_raw_handle(),
            TIMEOUT
        ),
        WAIT_OBJECT_0
    );
    tree.wait_active(0);
    assert_eq!(tree.sample().unwrap(), DRAINED);
    assert_eq!(tree.job.total_processes(), 2);
    assert!(sessions.retains(&reservation).unwrap());
    assert!(sessions.reserve_play(view).is_err());
    assert_eq!(phase(&sessions, &reservation), Phase::Reserved);
    assert!(sessions
        .with_owner(&reservation, |owner| Ok(owner.session.is_none()))
        .unwrap());
    // Releasing the registry cannot authorize another reservation or turn
    // the independent fixture observations into terminal evidence.
    drop(sessions);
    let bytes = fs::read(&claim).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        record["root"],
        serde_json::to_value(play.installed.root.dir.identity).unwrap()
    );
    assert_eq!(
        record["receipt"],
        serde_json::to_value(&play.installed.receipt).unwrap()
    );
    assert_eq!(
        record["candidate"]["file"],
        serde_json::to_value(&play.pinned.candidate.file).unwrap()
    );
    assert_eq!(record["candidate"]["path"], IMAGE);
    assert!(PlaySessions::default().reserve_play(view).is_err());
    assert_eq!(fs::read(&claim).unwrap(), bytes);
    assert_eq!(historical_session_end(view), HistoricalSessionEnd::Unknown);
    assert_eq!(fs::read(&fixture.source).unwrap(), original);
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

#[test]
fn managed_play_native_tree_completion() {
    let exe = std::env::current_exe().unwrap();
    if exe.file_name().unwrap() == IMAGE {
        assert!(std::env::args_os().skip(1).eq(args()));
        match command().as_str() {
            "fixture-root" => fixture_root(),
            "fixture-helper" => {
                marker("helper-ready");
                assert_eq!(command(), "exit-helper");
                marker("helper-finished");
            }
            "fixture-owner-loss" => owner_loss::fixture_member(),
            _ => panic!("invalid fixture role"),
        }
        return;
    }
    let _one = CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let image = fs::read(exe).unwrap();
    prove_tree(&image, true);
    prove_tree(&image, false);
}

fn prove_tree(image: &[u8], clean: bool) {
    let fixture = Fixture::new(&[(IMAGE, image), ("data.txt", b"generated")]);
    let before = inventory(fixture.root());
    let source = fs::read(&fixture.source).unwrap();
    let sessions = PlaySessions::default();
    let request = sessions.clone();
    let reservation = request.reserve_play(&fixture.view).unwrap();
    let claim = sessions
        .with_owner(&reservation, |owner| Ok(owner.claim.bytes.clone()))
        .unwrap();
    let mut tree = None;
    start(&request, &reservation, Stop::None, &mut tree).unwrap();
    drop(request);
    let tree = tree.unwrap();
    let stale = PlayReservation {
        root: reservation.root,
        token: Ulid::new().to_string(),
    };
    assert!(sessions
        .with_owner(&stale, Owner::observe_completion)
        .is_err());
    assert!(tree.lock().unwrap().observations.is_empty());
    tree.lock().unwrap().wait_active(2);
    assert_eq!(
        sessions
            .with_owner(&reservation, Owner::observe_completion)
            .unwrap(),
        Drain::Active
    );
    {
        let mut tree = tree.lock().unwrap();
        assert_eq!(tree.observations, [BOTH_ACTIVE]);
        writeln!(tree.root_control.as_mut().unwrap(), "exit-root").unwrap();
        assert_eq!(
            wait_handle(tree.root.as_ref().unwrap().handle.as_raw_handle(), TIMEOUT),
            WAIT_OBJECT_0
        );
        tree.wait_active(1);
    }
    assert_eq!(
        sessions
            .with_owner(&reservation, Owner::observe_completion)
            .unwrap(),
        Drain::Active
    );
    assert_eq!(phase(&sessions, &reservation), Phase::Owned);
    assert!(sessions.reserve_play(&fixture.view).is_err());
    assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
    assert!(File::open(fixture.claim()).is_err());
    {
        let mut tree = tree.lock().unwrap();
        assert_eq!(tree.observations, [BOTH_ACTIVE, HELPER_ACTIVE]);
        let command = if clean { "exit-helper" } else { "fail-helper" };
        writeln!(tree.helper_control.as_mut().unwrap(), "{command}").unwrap();
        if clean {
            assert_eq!(
                receive(tree.lines.as_ref().unwrap(), "helper-finished").unwrap(),
                "helper-finished"
            );
        }
        assert_eq!(
            wait_handle(
                tree.helper.as_ref().unwrap().handle.as_raw_handle(),
                TIMEOUT
            ),
            WAIT_OBJECT_0
        );
        tree.wait_active(0);
    }
    let completion = sessions.with_owner(&reservation, Owner::observe_completion);
    if clean {
        assert_eq!(completion.unwrap(), Drain::Drained);
        assert_eq!(phase(&sessions, &reservation), Phase::Completed);
        assert_eq!(
            tree.lock().unwrap().observations,
            [BOTH_ACTIVE, HELPER_ACTIVE, DRAINED, DRAINED]
        );
        evidence("managed-play-native exact owner completed after two fresh drain observations");
        sessions
            .with_owner(&reservation, Owner::publish_terminal)
            .unwrap();
        assert_eq!(
            tree.lock().unwrap().observations,
            [
                BOTH_ACTIVE,
                HELPER_ACTIVE,
                DRAINED,
                DRAINED,
                DRAINED,
                DRAINED
            ]
        );
        evidence("managed-play-native clean terminal published with two additional held drain observations");
    } else {
        assert_eq!(completion.unwrap_err().message, "fixture exited abnormally");
        assert_eq!(phase(&sessions, &reservation), Phase::Uncertain);
        assert_eq!(
            tree.lock().unwrap().observations,
            [BOTH_ACTIVE, HELPER_ACTIVE]
        );
        evidence(
            "managed-play-native exact owner refused signalled abnormal helper despite active=0",
        );
        assert!(sessions
            .with_owner(&reservation, Owner::publish_terminal)
            .is_err());
    }
    assert!(sessions
        .with_owner(&reservation, Owner::observe_completion)
        .is_err());
    assert!(sessions.reserve_play(&fixture.view).is_err());
    let retained = Arc::downgrade(&tree);
    drop(tree);
    assert!(retained.upgrade().is_some());
    drop(sessions);
    assert!(retained.upgrade().is_none());
    assert_eq!(fs::read(fixture.claim()).unwrap(), claim);
    let mut after = inventory(fixture.root());
    if clean {
        let historical = terminal::reopen_terminal(&fixture.view).unwrap();
        assert_eq!(historical.outcome, terminal::Outcome::Completed);
        assert_eq!(historical.token, reservation.token);
        assert!(after.remove(Path::new(terminal::RECORD)).is_some());
        evidence(
            "managed-play-native independent historical terminal reopen; pending denial retained",
        );
    } else {
        assert!(terminal::reopen_terminal(&fixture.view).is_err());
    }
    assert_eq!(after, before);
    assert_eq!(fs::read(&fixture.source).unwrap(), source);
    assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
}

#[test]
fn managed_play_native_partial_handoff_retains_exact_handles() {
    let _one = CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A matching filename alone cannot enter the native start path.
    {
        let fixture = Fixture::new(&[(IMAGE, b"not the source-built fixture")]);
        let sessions = PlaySessions::default();
        let reservation = sessions.reserve_play(&fixture.view).unwrap();
        let mut tree = None;
        assert_eq!(
            start(&sessions, &reservation, Stop::None, &mut tree)
                .unwrap_err()
                .message,
            "only the exact source-built inert fixture may run"
        );
        assert_eq!(phase(&sessions, &reservation), Phase::Uncertain);
        let tree = tree.unwrap();
        let tree = tree.lock().unwrap();
        assert!(tree.root.is_none() && tree.helper.is_none());
        assert_eq!(tree.job.process_counts().unwrap(), (0, 0));
    }
    let image = fs::read(std::env::current_exe().unwrap()).unwrap();
    for (stop, message) in [
        (
            Stop::Root,
            "generated failure after retaining suspended root",
        ),
        (
            Stop::Helper,
            "generated failure after retaining suspended helper",
        ),
    ] {
        let fixture = Fixture::new(&[(IMAGE, &image)]);
        let sessions = PlaySessions::default();
        let reservation = sessions.reserve_play(&fixture.view).unwrap();
        let mut tree = None;
        assert_eq!(
            start(&sessions, &reservation, stop, &mut tree)
                .unwrap_err()
                .message,
            message
        );
        assert_eq!(phase(&sessions, &reservation), Phase::Uncertain);
        let tree = tree.unwrap();
        let exact_handles = {
            let tree = tree.lock().unwrap();
            assert!(!tree
                .root
                .as_ref()
                .unwrap()
                .exited(&tree.job, tree.image)
                .unwrap());
            if stop == Stop::Helper {
                assert!(!tree
                    .helper
                    .as_ref()
                    .unwrap()
                    .exited(&tree.job, tree.image)
                    .unwrap());
                assert_eq!(tree.job.process_counts().unwrap(), (2, 2));
            } else {
                assert!(tree.helper.is_none());
                assert_eq!(tree.job.process_counts().unwrap(), (1, 1));
            }
            // Retain test-only duplicates to observe cleanup after owner loss.
            // These are never supplied to the owner's terminal transition.
            [tree.root.as_ref(), tree.helper.as_ref()]
                .into_iter()
                .flatten()
                .map(|process| {
                    (
                        process.handle.try_clone().unwrap(),
                        process.pid,
                        process.created.unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert!(sessions
            .with_owner(&reservation, Owner::observe_completion)
            .is_err());
        assert!(sessions.reserve_play(&fixture.view).is_err());
        let retained = Arc::downgrade(&tree);
        drop(tree);
        assert!(retained.upgrade().is_some());
        let claim = sessions
            .with_owner(&reservation, |owner| Ok(owner.claim.bytes.clone()))
            .unwrap();
        drop(sessions);
        assert!(retained.upgrade().is_none());
        for (handle, pid, created) in exact_handles {
            assert_eq!(wait_handle(handle.as_raw_handle(), TIMEOUT), WAIT_OBJECT_0);
            // SAFETY: this exact duplicate was held before the owner dropped.
            assert_eq!(unsafe { GetProcessId(handle.as_raw_handle()) }, pid);
            assert_eq!(
                process_creation_time(handle.as_raw_handle()).unwrap(),
                created
            );
        }
        assert_eq!(fs::read(fixture.claim()).unwrap(), claim);
        assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
    }
}
