//! A real, programmed loss of a separately launched synthetic owner. The
//! watchdog's private outer Job is only failure containment and stays held
//! throughout every observation. No selected fixture is ever resumed.

use super::*;
use serde::{Deserialize, Serialize};
use windows_sys::Win32::System::Threading::{THREAD_QUERY_LIMITED_INFORMATION, THREAD_SYNCHRONIZE};

const OWNER_IMAGE: &str = "managed-play-sacrificial-owner.exe";
const OWNER_TEST: &str = "zip_game_install::session::tests::native::owner_loss::abrupt::managed_play_abrupt_owner_exit_keeps_suspended_fixture_denial";
const OWNER_EXIT: u32 = 83;
// JOB_OBJECT_QUERY, without rights to set limits, assign or terminate.
const JOB_QUERY: u32 = 0x0004;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Window {
    CleanupBaseline,
    Armed,
    Disarmed,
    BeforeControlTransfer,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    challenge: String,
    window: Window,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ready {
    challenge: String,
    owner_pid: u32,
    child_pid: u32,
    child_created: u64,
    child_process: usize,
    child_thread: usize,
    inner_job: usize,
    observation_only: bool,
    root: RootKey,
    token: String,
    claim: Fingerprint,
    claim_bytes: Vec<u8>,
}

fn owner_args() -> [OsString; 3] {
    ["--exact", OWNER_TEST, "--nocapture"].map(OsString::from)
}

fn message(action: &str, request: &Request) -> String {
    format!("{action} {}", request.challenge)
}

fn check_suspended(native: &OwnerLoss) -> Result<()> {
    let child = native.process.as_ref().ok_or("missing selected fixture")?;
    let thread = native.thread.as_ref().ok_or("missing original thread")?;
    non_inherited(thread.as_raw_handle())?;
    non_inherited(native.job.handle())?;
    exact_live(child, native.image, &native.job)?;
    // SAFETY: the sacrificial owner holds the original creation thread.
    if unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } != child.pid
        || wait_handle(thread.as_raw_handle(), Duration::ZERO) != WAIT_TIMEOUT
        || child.cleanup
        || native.resume_gate_attempted
        || native.job.process_counts()? != (1, 1)
    {
        return Err("sacrificial owner lost exact suspended custody".into());
    }
    Ok(())
}

// The creator can disclose a copy that can only be queried or waited on.
// Its original process, thread and Job handles stay private until exit.
fn local_observation(handle: HANDLE, rights: u32) -> Result<OwnedHandle> {
    let mut result = std::ptr::null_mut();
    // SAFETY: the source is a continuously held, verified fixture handle in
    // this process. The explicit access mask excludes control rights.
    checked(unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle,
            GetCurrentProcess(),
            &mut result,
            rights,
            0,
            0,
        )
    })?;
    // SAFETY: successful duplication returned a new owned handle.
    let duplicate = unsafe { OwnedHandle::from_raw_handle(result) };
    non_inherited(duplicate.as_raw_handle())?;
    Ok(duplicate)
}

fn sacrificial_owner(exe: &Path) {
    assert!(std::env::args_os().skip(1).eq(owner_args()));
    // The watchdog sets the generated installation as cwd. The separate
    // pinned copy lives in its sibling owner-role directory. No supplied
    // executable or arbitrary installation argument can enter this role.
    let exe = fs::canonicalize(exe).unwrap();
    let directory = exe.parent().unwrap();
    assert_eq!(directory.file_name().unwrap(), "owner-role");
    let root = fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
    assert_eq!(
        root.parent().unwrap(),
        directory.parent().unwrap().join("chosen")
    );
    let name = root.file_name().unwrap().to_str().unwrap();
    assert!(Ulid::from_string(name.strip_prefix("zip-install-").unwrap()).is_ok());

    let request: Request = serde_json::from_str(&command()).unwrap();
    assert!(Ulid::from_string(&request.challenge).is_ok());
    let view = reopen(Path::new(
        root.to_str().unwrap().strip_prefix(r"\\?\").unwrap(),
    ))
    .unwrap();
    let sessions = PlaySessions::default();
    let reservation = sessions.reserve_play(&view).unwrap();
    sessions
        .with_owner(&reservation, |owner| -> CommandResult<()> {
            owner.consume_unstarted().map_err(reopen_error)?;
            let retained = retain_session(owner);
            let mut native_guard = retained.lock().unwrap();
            let native = &mut *native_guard;
            native
                .job
                .verify_fixture_creation_cleanup()
                .map_err(|e| reopen_error(e.into()))?;
            non_inherited(native.job.handle()).map_err(|e| reopen_error(e.into()))?;
            let dir = fixture_dir(&owner.play, native.image).map_err(reopen_error)?;
            // Keep the fixed child's pipes separate from the owner protocol.
            // The selected role receives no command and is never resumed.
            let (stdin, _control) = io::pipe().unwrap();
            let (_stdout, writer) = io::pipe().unwrap();
            let nul = File::open("NUL").unwrap();
            let created = spawn_session_fixture(
                &dir.join(IMAGE),
                &args(),
                dir,
                [stdin.as_raw_handle(), writer.as_raw_handle()],
                nul.as_raw_handle(),
                Some(native.job.handle()),
            );
            native.process = Some(Process::retain(created.process, created.pid));
            native.thread = Some(created.thread);
            let image = native.image;
            let child = native.process.as_mut().unwrap();
            // The owner must never explicitly terminate the child on unwind;
            // the armed inner and independently held outer guard cover errors.
            child.cleanup = false;
            child.pin(&native.job, image).map_err(reopen_error)?;
            drop((stdin, writer, nul));
            owner.recheck().map_err(reopen_error)?;
            check_suspended(native).map_err(reopen_error)?;
            let child = native.process.as_ref().unwrap();
            let thread = native.thread.as_ref().unwrap().as_raw_handle();
            // The pre-transfer fault exposes only observation copies, never
            // the remote values of the original control handles. Retain the
            // copies in the creator until its actual process exit.
            let observation = if request.window == Window::BeforeControlTransfer {
                Some((
                    local_observation(
                        child.handle.as_raw_handle(),
                        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    )
                    .map_err(reopen_error)?,
                    local_observation(
                        thread,
                        THREAD_QUERY_LIMITED_INFORMATION | THREAD_SYNCHRONIZE,
                    )
                    .map_err(reopen_error)?,
                    local_observation(native.job.handle(), JOB_QUERY).map_err(reopen_error)?,
                ))
            } else {
                None
            };
            let (process, thread, job) = match &observation {
                Some((process, thread, job)) => (
                    process.as_raw_handle(),
                    thread.as_raw_handle(),
                    job.as_raw_handle(),
                ),
                None => (child.handle.as_raw_handle(), thread, native.job.handle()),
            };
            let ready = Ready {
                challenge: request.challenge.clone(),
                owner_pid: std::process::id(),
                child_pid: child.pid,
                child_created: child.created.unwrap(),
                child_process: process as usize,
                child_thread: thread as usize,
                inner_job: job as usize,
                observation_only: observation.is_some(),
                root: reservation.root,
                token: reservation.token.clone(),
                claim: owner.claim.fingerprint.clone(),
                claim_bytes: owner.claim.bytes.clone(),
            };
            marker(&format!(
                "abrupt-ready {}",
                serde_json::to_string(&ready).unwrap()
            ));

            if request.window == Window::Disarmed {
                assert_eq!(command(), message("disarm", &request));
                check_suspended(native).map_err(reopen_error)?;
                owner.recheck().map_err(reopen_error)?;
                native
                    .job
                    .disarm_fixture_creation_cleanup()
                    .map_err(|e| reopen_error(e.into()))?;
                check_suspended(native).map_err(reopen_error)?;
                marker(&message("abrupt-disarmed", &request));
            }

            assert_eq!(command(), message("exit", &request));
            owner.recheck().map_err(reopen_error)?;
            assert_eq!(owner.phase, Phase::Uncertain);
            assert!(!native.resume_gate_attempted && native.thread.is_some());
            if request.window == Window::CleanupBaseline {
                assert_eq!(
                    exit_code(native.process.as_ref().unwrap()).unwrap(),
                    CONTROLLER_CLEANUP
                );
            } else {
                check_suspended(native).map_err(reopen_error)?;
            }
            if request.window == Window::BeforeControlTransfer {
                native
                    .job
                    .verify_fixture_creation_cleanup()
                    .map_err(|error| reopen_error(error.into()))?;
                marker(&message("abrupt-pretransfer-armed", &request));
            }
            marker(&message("abrupt-exiting", &request));
            // Exit the entire sacrificial process, skipping Rust destructors
            // while the reservation, Job, child and thread are still held.
            // The test executable is the only process faulted this way.
            std::process::exit(OWNER_EXIT as i32);
        })
        .unwrap();
}

// Duplicate only from the continuous, verified watchdog-created owner.
// Unlike the older helper handoff, no full-access or inheritable duplicate
// leaves the owner. Unknown or contradictory provenance fails closed.
fn observe_handle(
    owner: &Process,
    remote: usize,
    requested_access: Option<u32>,
) -> Result<OwnedHandle> {
    if !owner.verified || !owner.identity_matches() || remote == 0 {
        return Err("lost sacrificial fixture owner or handle".into());
    }
    let mut result = std::ptr::null_mut();
    let (rights, options) = match requested_access {
        Some(rights) => (rights, 0),
        None => (0, DUPLICATE_SAME_ACCESS),
    };
    // SAFETY: the verified role holds its original handles until the exit
    // command. The pre-transfer role shares restricted copies with the same
    // access; older cases use their original fixed observation/cleanup mask.
    checked(unsafe {
        DuplicateHandle(
            owner.handle.as_raw_handle(),
            remote as HANDLE,
            GetCurrentProcess(),
            &mut result,
            rights,
            0,
            options,
        )
    })?;
    // SAFETY: successful duplication returned a new owned handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(result) };
    non_inherited(handle.as_raw_handle())?;
    Ok(handle)
}

fn exact_live(process: &Process, image: FileIdentity, job: &Job) -> Result<()> {
    if process.exited(job, image)? {
        return Err("expected the exact live suspended fixture".into());
    }
    Ok(())
}

fn suspended(
    process: &Process,
    thread: &OwnedHandle,
    image: FileIdentity,
    inner: &Job,
    outer: &Job,
) -> Result<()> {
    exact_live(process, image, inner)?;
    exact_live(process, image, outer)?;
    // SAFETY: this is a query-only duplicate of the retained original thread.
    if unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } != process.pid
        || wait_handle(thread.as_raw_handle(), Duration::ZERO) != WAIT_TIMEOUT
        || inner.process_counts()? != (1, 1)
        || outer.process_counts()? != (2, 2)
    {
        return Err("independent suspended custody is incomplete".into());
    }
    Ok(())
}

fn cleanup(process: &Process, image: FileIdentity, outer: &Job) -> Result<()> {
    exact_live(process, image, outer)?;
    // SAFETY: the watchdog holds the restricted verified creation duplicate,
    // and just rechecked its exact identity, live image and fixture membership.
    checked(unsafe { TerminateProcess(process.handle.as_raw_handle(), CONTROLLER_CLEANUP) })?;
    if exit_code(process)? != CONTROLLER_CLEANUP {
        return Err("exact fixture cleanup exit differs".into());
    }
    Ok(())
}

fn prove(image: &[u8], window: Window) {
    let fixture = Fixture::new(&[(IMAGE, image), ("data.txt", b"generated")]);
    let before = inventory(fixture.root());
    let source = fs::read(&fixture.source).unwrap();
    let generated = windows_files::AnchoredDir::open(fixture.source.parent().unwrap()).unwrap();
    let directory = private::create(&generated, "owner-role").unwrap();
    let pinned = private::fixtures::pin_executable(&directory, OWNER_IMAGE, image).unwrap();
    let owner_image = regular_identity(&pinned).unwrap();
    // Ordinary installed payload uses the canonical receipt/selection pin,
    // not the private-record ACL policy used for the sacrificial owner copy.
    let watchdog_play = HeldPlay::open(&fixture.view).unwrap();
    let selected_image = watchdog_play.pinned.candidate.file.identity;
    fixture_dir(&watchdog_play, selected_image).unwrap();
    assert_ne!(owner_image, selected_image);
    let dir = Path::new(directory.canonical.strip_prefix(r"\\?\").unwrap());

    // Armed before creating the owner. Windows child Job inheritance, with
    // no breakaway, covers the selected fixture even on partial handoff or
    // watchdog failure. Never close this distinct outer guard to observe loss.
    let outer = Job::create_owned();
    outer.verify_fixture_creation_cleanup().unwrap();
    non_inherited(outer.handle()).unwrap();
    if window == Window::BeforeControlTransfer {
        assert_eq!(outer.process_counts().unwrap(), (0, 0));
        // SAFETY: the current process pseudo-handle is used only for a query.
        assert!(!outer.contains(unsafe { GetCurrentProcess() }).unwrap());
    }
    let (stdin, mut control) = io::pipe().unwrap();
    let (stdout, writer) = io::pipe().unwrap();
    let nul = File::open("NUL").unwrap();
    let created = spawn_session_fixture(
        &dir.join(OWNER_IMAGE),
        &owner_args(),
        fixture.root(),
        [stdin.as_raw_handle(), writer.as_raw_handle()],
        nul.as_raw_handle(),
        Some(outer.handle()),
    );
    let mut owner = Process::retain(created.process, created.pid);
    owner.cleanup = false;
    owner.pin(&outer, owner_image).unwrap();
    assert_ne!(owner.pid, std::process::id());
    non_inherited(created.thread.as_raw_handle()).unwrap();
    // SAFETY: creation returned this continuously held original owner thread.
    assert_eq!(
        unsafe { GetProcessIdOfThread(created.thread.as_raw_handle()) },
        owner.pid
    );
    assert_eq!(outer.process_counts().unwrap(), (1, 1));
    drop((stdin, writer, nul));
    let lines = spawn_line_reader(stdout);
    let request = Request {
        challenge: Ulid::new().to_string(),
        window,
    };
    resume(&created.thread).unwrap(); // Only the separate owner may execute.
    writeln!(control, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    let line = receive(&lines, "abrupt-ready ").unwrap();
    let ready: Ready = serde_json::from_str(line.strip_prefix("abrupt-ready ").unwrap()).unwrap();
    assert_eq!(
        (ready.challenge.as_str(), ready.owner_pid),
        (request.challenge.as_str(), owner.pid)
    );
    exact_live(&owner, owner_image, &outer).unwrap();
    let before_control_transfer = window == Window::BeforeControlTransfer;
    assert_eq!(ready.observation_only, before_control_transfer);

    let inner = Job::fixture_observation(
        observe_handle(
            &owner,
            ready.inner_job,
            (!before_control_transfer).then_some(JOB_QUERY),
        )
        .unwrap(),
    );
    inner.verify_fixture_creation_cleanup().unwrap();
    assert!(!inner.contains(owner.handle.as_raw_handle()).unwrap());
    let handle = observe_handle(
        &owner,
        ready.child_process,
        (!before_control_transfer)
            .then_some(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE),
    )
    .unwrap();
    let mut child = Process::retain(handle, ready.child_pid);
    child.cleanup = false; // Unwind uses only the dedicated armed outer guard.
    child.pin(&inner, selected_image).unwrap();
    assert_ne!(child.pid, owner.pid);
    assert_eq!(child.created, Some(ready.child_created));
    let thread = observe_handle(
        &owner,
        ready.child_thread,
        (!before_control_transfer).then_some(THREAD_QUERY_LIMITED_INFORMATION | THREAD_SYNCHRONIZE),
    )
    .unwrap();
    suspended(&child, &thread, selected_image, &inner, &outer).unwrap();
    assert!(File::open(fixture.claim()).is_err());
    assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
    evidence(&format!(
        "abrupt-owner window={window:?} watchdog={} owner={} created={:?} owner_image={owner_image:?} owner_handle=0x{:x} selected={} created={:?} selected_image={selected_image:?} restricted_handle=0x{:x} observer_thread=0x{:x} inner_query=0x{:x} outer=0x{:x} image_bytes={} verified original suspended thread and both armed private Jobs, zero selected resume calls",
        std::process::id(), owner.pid, owner.created, owner.handle.as_raw_handle() as usize,
        child.pid, child.created, child.handle.as_raw_handle() as usize,
        thread.as_raw_handle() as usize, inner.handle() as usize, outer.handle() as usize, image.len()
    ));

    if window == Window::CleanupBaseline {
        // Prove independent cross-process cleanup before any later
        // disarmed experiment is permitted to run.
        suspended(&child, &thread, selected_image, &inner, &outer).unwrap();
        cleanup(&child, selected_image, &outer).unwrap();
        exact_live(&owner, owner_image, &outer).unwrap();
        evidence("abrupt-owner independent cleanup baseline exact exit=77 while owner active");
    } else if window == Window::Disarmed {
        writeln!(control, "{}", message("disarm", &request)).unwrap();
        assert_eq!(
            receive(&lines, "abrupt-disarmed ").unwrap(),
            message("abrupt-disarmed", &request)
        );
        inner.verify_fixture_non_killing().unwrap();
        suspended(&child, &thread, selected_image, &inner, &outer).unwrap();
        evidence("abrupt-owner independently verified disarmed inner Job, original child still suspended");
    } else if before_control_transfer {
        // Fresh exact identity and nested membership, inner armed, and no
        // selected process or thread control handle disclosed to the watcher.
        inner.verify_fixture_creation_cleanup().unwrap();
        outer.verify_fixture_creation_cleanup().unwrap();
        suspended(&child, &thread, selected_image, &inner, &outer).unwrap();
        evidence(&format!(
            "abrupt-owner pretransfer selected observation copies process_access=0x{:x} thread_access=0x{:x} inner_access=0x{:x}; original control handles remain with creator; inner armed, zero selected resumes",
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            THREAD_QUERY_LIMITED_INFORMATION | THREAD_SYNCHRONIZE,
            JOB_QUERY,
        ));
    }
    drop(inner); // No extraneous inner Job handles at the owner fault.
    evidence("abrupt-owner watchdog closed temporary inner Job query handle; outer guard retained");
    exact_live(&owner, owner_image, &outer).unwrap();
    writeln!(control, "{}", message("exit", &request)).unwrap();
    if before_control_transfer {
        assert_eq!(
            receive(&lines, "abrupt-pretransfer-armed ").unwrap(),
            message("abrupt-pretransfer-armed", &request),
        );
        evidence("abrupt-owner pretransfer creator rechecked armed Job and original suspended custody immediately before exit");
    }
    assert_eq!(
        receive(&lines, "abrupt-exiting ").unwrap(),
        message("abrupt-exiting", &request)
    );
    assert_eq!(exit_code(&owner).unwrap(), OWNER_EXIT);
    evidence(&format!(
        "abrupt-owner actual exact owner process exited code={OWNER_EXIT}"
    ));

    outer.verify_fixture_creation_cleanup().unwrap();
    if window == Window::Disarmed {
        // The child remains alive after the inner Job handle loss. This is
        // a live exact handle and membership check, not a timeout inference.
        exact_live(&child, selected_image, &outer).unwrap();
        // The same query-only original-thread duplicate also remains live.
        // SAFETY: this duplicate was retained and verified before owner exit.
        assert_eq!(
            unsafe { GetProcessIdOfThread(thread.as_raw_handle()) },
            child.pid
        );
        assert_eq!(
            wait_handle(thread.as_raw_handle(), Duration::ZERO),
            WAIT_TIMEOUT
        );
        let (fingerprint, claim) =
            read_open_regular(&File::open(fixture.claim()).unwrap()).unwrap();
        assert_eq!((&fingerprint, &claim), (&ready.claim, &ready.claim_bytes));
        assert!(PlaySessions::default()
            .reserve_play(&fixture.view)
            .unwrap_err()
            .message
            .contains("reservation already exists"));
        evidence("abrupt-owner exact still-suspended child live after actual owner exit");
        evidence(
            "abrupt-owner independently reopened pending denial while exact member still live",
        );
        cleanup(&child, selected_image, &outer).unwrap();
        evidence("abrupt-owner exact disarmed-window cleanup signalled exit=77");
    } else {
        let code = exit_code(&child).unwrap();
        if window == Window::CleanupBaseline {
            assert_eq!(code, CONTROLLER_CLEANUP);
        }
        evidence(&format!(
            "abrupt-owner window={window:?} exact suspended child signalled exit={code}"
        ));
        if before_control_transfer {
            evidence("abrupt-owner pretransfer exact selected process signalled without control transfer or explicit termination; outer guard still held");
        }
    }
    assert_eq!(wait_handle(thread.as_raw_handle(), TIMEOUT), WAIT_OBJECT_0);
    // Both exit observations precede dropping the outer guard. Accounting
    // independently agrees once Windows has published the two exit updates.
    let deadline = Instant::now() + TIMEOUT;
    while outer.active_processes().unwrap() != 0 {
        assert!(
            Instant::now() < deadline,
            "outer fixture accounting did not settle"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(outer.process_counts().unwrap(), (2, 0));
    if before_control_transfer {
        evidence("abrupt-owner pretransfer exact original thread signalled and outer accounting (2, 0) before outer guard release");
    }
    let (fingerprint, claim) = read_open_regular(&File::open(fixture.claim()).unwrap()).unwrap();
    assert_eq!((fingerprint, &claim), (ready.claim, &ready.claim_bytes));
    watchdog_play.recheck().unwrap();
    let expected = ClaimEvidence::new(&watchdog_play, &ready.token);
    assert!(serde_json::from_slice::<ClaimEvidence>(&claim).unwrap() == expected);
    assert_eq!(
        ready.root,
        (expected.root.volume_serial, expected.root.file_index)
    );
    let reservation = PlayReservation {
        root: ready.root,
        token: ready.token,
    };
    let independent = PlaySessions::default();
    assert!(!independent.retains(&reservation).unwrap());
    assert!(independent
        .with_owner(&reservation, Owner::refuse_before_spawn)
        .is_err());
    assert!(independent
        .with_owner(&reservation, Owner::publish_terminal)
        .is_err());
    assert!(independent
        .reserve_play(&fixture.view)
        .unwrap_err()
        .message
        .contains("reservation already exists"));
    assert!(terminal::reopen_terminal(&fixture.view).is_err());
    assert_eq!(
        regular_identity(&watchdog_play.pinned._file).unwrap(),
        selected_image
    );
    assert_eq!(inventory(fixture.root()), before);
    assert_eq!(fs::read(&fixture.source).unwrap(), source);
    evidence(&format!("abrupt-owner window={window:?} exact owner and member exited, unchanged pending denial and payload"));
}

#[test]
fn managed_play_abrupt_owner_exit_keeps_suspended_fixture_denial() {
    let exe = std::env::current_exe().unwrap();
    if exe.file_name().unwrap() == OWNER_IMAGE {
        sacrificial_owner(&exe);
        return;
    }
    let _one = CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let image = fs::read(exe).unwrap();
    for window in [Window::CleanupBaseline, Window::Armed, Window::Disarmed] {
        prove(&image, window);
    }
}

#[test]
fn managed_play_abrupt_creator_exit_before_control_transfer_cleans_suspended_fixture() {
    let _one = CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let image = fs::read(std::env::current_exe().unwrap()).unwrap();
    prove(&image, Window::BeforeControlTransfer);
}
