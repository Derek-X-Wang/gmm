//! A separate, single-member experiment. Closing the last private Job handle
//! must leave the resumed fixture able to do new work. The controller owns
//! only a verified process handle and pipes, never a Job handle.

use super::*;
use windows_sys::Win32::System::Threading::{
    GetProcessIdOfThread, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

mod abrupt;
mod pre_resume;

const NATURAL_NONZERO: u32 = 7;
const CONTROLLER_CLEANUP: u32 = 77;

/// This role never creates a descendant. EOF releases it even on controller
/// unwind, without needing the Job or a process lookup.
pub(super) fn fixture_member() {
    marker("owner-loss-ready");
    match command().as_str() {
        "progress-after-owner-loss" => marker("owner-loss-progress"),
        "" => return,
        _ => panic!("unexpected owner-loss progress request"),
    }
    match command().as_str() {
        "finish-clean" | "" => marker("owner-loss-natural-clean"),
        "finish-nonzero" => {
            marker("owner-loss-natural-nonzero");
            std::process::exit(NATURAL_NONZERO as i32);
        }
        _ => panic!("unexpected owner-loss finish request"),
    }
}

struct Controller {
    process: Process,
    control: Option<io::PipeWriter>,
    lines: Receiver<String>,
    image: FileIdentity,
}

impl Controller {
    fn live(&self) -> Result<()> {
        let handle = self.process.handle.as_raw_handle();
        // Membership was established while the actual Job handle was held.
        // That association and the continuously held process object are the
        // provenance for these controller-only operations after owner loss.
        if !self.process.verified || !self.process.identity_matches() {
            return Err("lost exact owner-loss fixture identity".into());
        }
        non_inherited(handle)?;
        if wait_handle(handle, Duration::ZERO) != WAIT_TIMEOUT
            || image_identity(&self.process.handle)? != self.image
        {
            return Err("owner-loss fixture is no longer the live pinned image".into());
        }
        Ok(())
    }

    fn send(&mut self, message: &str) -> Result<()> {
        self.live()?;
        writeln!(
            self.control.as_mut().ok_or("fixture control closed")?,
            "{message}"
        )?;
        Ok(())
    }

    fn progress(&mut self) -> Result<()> {
        self.send("progress-after-owner-loss")?;
        if receive(&self.lines, "owner-loss-progress")? != "owner-loss-progress" {
            return Err("unexpected post-loss progress response".into());
        }
        self.live()?;
        Ok(())
    }

    fn finish(mut self, finish: Finish) -> Result<u32> {
        match finish {
            Finish::Clean => {
                self.send("finish-clean")?;
                assert_eq!(
                    receive(&self.lines, "owner-loss-natural-clean")?,
                    "owner-loss-natural-clean"
                );
            }
            Finish::Nonzero => {
                self.send("finish-nonzero")?;
                assert_eq!(
                    receive(&self.lines, "owner-loss-natural-nonzero")?,
                    "owner-loss-natural-nonzero"
                );
            }
            Finish::ControllerCleanup => {
                self.live()?;
                // SAFETY: this is the independent duplicate of the exact
                // creation handle, verified in the private Job before loss
                // and freshly identity/image checked above.
                checked(unsafe {
                    TerminateProcess(self.process.handle.as_raw_handle(), CONTROLLER_CLEANUP)
                })?;
            }
            Finish::ControllerDrop => {
                self.live()?;
                // Observe the controller's failure/unwind cleanup via a
                // separate observation witness to the same process object.
                // It has no cleanup authority and no Job handle.
                let mut witness = duplicate_fixture_process(&self.process, false)?;
                witness.cleanup = false;
                witness.created = self.process.created;
                non_inherited(witness.handle.as_raw_handle())?;
                if !witness.identity_matches() {
                    return Err("controller drop witness identity changed".into());
                }
                drop(self);
                return exit_code(&witness);
            }
        }
        exit_code(&self.process)
    }
}

fn exit_code(process: &Process) -> Result<u32> {
    let handle = process.handle.as_raw_handle();
    if wait_handle(handle, TIMEOUT) != WAIT_OBJECT_0 || !process.identity_matches() {
        return Err("no positive exit of the exact owner-loss fixture".into());
    }
    let mut code = 0;
    // SAFETY: the exact retained process is signalled and code is writable.
    checked(unsafe { GetExitCodeProcess(handle, &mut code) })?;
    Ok(code)
}

impl Drop for Controller {
    fn drop(&mut self) {
        // The control writer is never inherited or duplicated. Closing it
        // releases the sole resumed member on EOF, including on test failure.
        // Process's guard can still use the verified exact handle on unwind
        // if the fixture has not exited. No Job needs to be retained here.
        drop(self.control.take());
        wait_handle(self.process.handle.as_raw_handle(), Duration::from_secs(5));
    }
}

// Source is the exact already retained fixture process, never a PID lookup.
// Observation witnesses cannot terminate even if their handle escapes a guard.
fn duplicate_fixture_process(process: &Process, cleanup: bool) -> Result<Process> {
    if !process.verified || !process.identity_matches() {
        return Err("lost exact fixture creation identity".into());
    }
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    let access = if cleanup {
        access | PROCESS_TERMINATE
    } else {
        access
    };
    let mut raw = std::ptr::null_mut();
    // SAFETY: source is the continuously held, verified creation object.
    checked(unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            process.handle.as_raw_handle(),
            GetCurrentProcess(),
            &mut raw,
            access,
            0,
            0,
        )
    })?;
    // SAFETY: successful duplication returned a new owned handle.
    let mut duplicate = Process::retain(unsafe { OwnedHandle::from_raw_handle(raw) }, process.pid);
    duplicate.cleanup = false;
    Ok(duplicate)
}

struct OwnerLoss {
    process: Option<Process>,
    thread: Option<OwnedHandle>,
    resume_gate_attempted: bool,
    resumed_ready: bool,
    image: FileIdentity,
    job: Job,
}

impl OwnerLoss {
    fn prepare(&mut self, held: &HeldPlay) -> Result<Controller> {
        let dir = fixture_dir(held, self.image)?;
        non_inherited(self.job.handle())?;
        let (stdin, control) = io::pipe()?;
        non_inherited(control.as_raw_handle())?;
        let (stdout, writer) = io::pipe()?;
        let nul = File::open("NUL")?;
        let child = spawn_session_fixture(
            &dir.join(IMAGE),
            &args(),
            dir,
            [stdin.as_raw_handle(), writer.as_raw_handle()],
            nul.as_raw_handle(),
            Some(self.job.handle()),
        );
        self.process = Some(Process::retain(child.process, child.pid));
        self.thread = Some(child.thread);
        let process = self.process.as_mut().unwrap();
        // Owner loss must never explicitly terminate this member. The private
        // setup Job is still armed until independent cleanup is established.
        process.cleanup = false;
        process.pin(&self.job, self.image)?;
        let mut cleanup = duplicate_fixture_process(process, true)?;
        cleanup.pin(&self.job, self.image)?;
        if cleanup.created != process.created
            || cleanup.handle.as_raw_handle() == process.handle.as_raw_handle()
        {
            return Err("controller did not retain a distinct exact process handle".into());
        }
        cleanup.cleanup = true;
        drop((stdin, writer, nul));
        Ok(Controller {
            process: cleanup,
            control: Some(control),
            lines: spawn_line_reader(stdout),
            image: self.image,
        })
    }

    fn verify_suspended_custody(&self, controller: &Controller) -> Result<()> {
        let process = self.process.as_ref().ok_or("missing retained root")?;
        let thread = self.thread.as_ref().ok_or("missing original thread")?;
        non_inherited(self.job.handle())?;
        non_inherited(thread.as_raw_handle())?;
        // SAFETY: the thread is the continuously held creation handle.
        if unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } != process.pid
            || wait_handle(thread.as_raw_handle(), Duration::ZERO) != WAIT_TIMEOUT
            || process.cleanup
            || !controller.process.cleanup
            || process.pid != controller.process.pid
            || process.created != controller.process.created
            || process.handle.as_raw_handle() == controller.process.handle.as_raw_handle()
            || process.exited(&self.job, self.image)?
            || controller.process.exited(&self.job, self.image)?
            || self.job.process_counts()? != (1, 1)
        {
            return Err("suspended fixture custody not established".into());
        }
        Ok(())
    }

    fn resume_prepared(&mut self, controller: &mut Controller) -> Result<()> {
        let thread = self.thread.take().ok_or("missing original thread")?;
        resume(&thread)?;
        controller.send("fixture-owner-loss")?;
        if receive(&controller.lines, "owner-loss-ready")? != "owner-loss-ready" {
            return Err("missing owner-loss fixture readiness".into());
        }
        self.resumed_ready = true;
        Ok(())
    }

    fn start(&mut self, held: &HeldPlay) -> Result<Controller> {
        let mut controller = self.prepare(held)?;
        self.verify_suspended_custody(&controller)?;
        self.resume_prepared(&mut controller)?;
        // Keep the setup safety net through the last potentially suspended
        // state. Once the sole member is responding and both exact handles
        // are qualified, arm only the independent controller cleanup.
        if self
            .process
            .as_ref()
            .ok_or("missing retained root")?
            .exited(&self.job, self.image)?
            || controller.process.exited(&self.job, self.image)?
            || self.job.process_counts()? != (1, 1)
        {
            return Err("owner-loss fixture membership not established".into());
        }
        self.job.disarm_fixture_creation_cleanup()?;
        self.active()?;
        evidence("owner-loss-fixture resumed member verified, private Job limit_flags=0, controller has process and pipes only");
        Ok(controller)
    }

    fn active(&self) -> Result<Drain> {
        self.job.verify_fixture_non_killing()?;
        non_inherited(self.job.handle())?;
        if self
            .process
            .as_ref()
            .ok_or("missing owner-loss member")?
            .exited(&self.job, self.image)?
            || self.job.process_counts()? != (1, 1)
        {
            // This experiment cannot supply terminal or archive authority.
            return Err("owner-loss fixture has no verified active member".into());
        }
        Ok(Drain::Active)
    }
}

impl OwnedDrain for Arc<Mutex<OwnerLoss>> {
    fn observe(&self) -> Result<Drain> {
        self.lock().map_err(|_| "lost owner-loss session")?.active()
    }

    fn observed_start(&self) -> Result<acknowledgement::StartedProcess> {
        let native = self.lock().map_err(|_| "lost selected fixture owner")?;
        if !native.resumed_ready || native.thread.is_some() {
            return Err("selected fixture has no positive resume and readiness".into());
        }
        native.active()?;
        let member = native.process.as_ref().ok_or("missing selected fixture")?;
        Ok(acknowledgement::StartedProcess {
            pid: member.pid,
            created: member
                .created
                .ok_or("missing selected fixture creation identity")?,
            image: native.image,
        })
    }
}

fn retain_session(owner: &mut Owner) -> Arc<Mutex<OwnerLoss>> {
    let session = Arc::new(Mutex::new(OwnerLoss {
        process: None,
        thread: None,
        resume_gate_attempted: false,
        resumed_ready: false,
        image: owner.play.pinned.candidate.file.identity,
        job: Job::create_owned(),
    }));
    owner.session = Some(Box::new(Arc::clone(&session)));
    session
}

fn start(
    sessions: &PlaySessions,
    reservation: &PlayReservation,
) -> CommandResult<(Arc<Mutex<OwnerLoss>>, Controller)> {
    sessions.with_owner(reservation, |owner| {
        owner.consume_unstarted().map_err(reopen_error)?;
        let session = retain_session(owner);
        let controller = session
            .lock()
            .unwrap()
            .start(&owner.play)
            .map_err(reopen_error)?;
        owner.recheck().map_err(reopen_error)?;
        owner.phase = Phase::Owned;
        Ok((session, controller))
    })
}

#[derive(Debug, Clone, Copy)]
enum Finish {
    Clean,
    Nonzero,
    ControllerCleanup,
    ControllerDrop,
}

fn prove_loss(image: &[u8], finish: Finish, expected_code: u32) {
    let fixture = Fixture::new(&[(IMAGE, image), ("data.txt", b"generated")]);
    let before = inventory(fixture.root());
    let source = fs::read(&fixture.source).unwrap();
    let sessions = PlaySessions::default();
    let reservation = sessions.reserve_play(&fixture.view).unwrap();
    let claim = sessions
        .with_owner(&reservation, |owner| Ok(owner.claim.bytes.clone()))
        .unwrap();
    let (session, mut controller) = start(&sessions, &reservation).unwrap();
    assert_eq!(
        sessions
            .with_owner(&reservation, Owner::observe_completion)
            .unwrap(),
        Drain::Active
    );
    assert_eq!(phase(&sessions, &reservation), Phase::Owned);
    {
        let session = session.lock().unwrap();
        let member = session.process.as_ref().unwrap();
        assert!(controller.process.identity_matches());
        assert_eq!(
            (controller.process.pid, controller.process.created),
            (member.pid, member.created)
        );
        assert_ne!(
            controller.process.handle.as_raw_handle(),
            member.handle.as_raw_handle()
        );
        assert!(!controller
            .process
            .exited(&session.job, session.image)
            .unwrap());
        assert_eq!(session.active().unwrap(), Drain::Active);
        assert!(!member.cleanup);
        evidence(&format!(
            "owner-loss-fixture verified pid={} created={:?} owner_handle=0x{:x} controller_handle=0x{:x} private_job=0x{:x}",
            member.pid,
            member.created,
            member.handle.as_raw_handle() as usize,
            controller.process.handle.as_raw_handle() as usize,
            session.job.handle() as usize
        ));
    }
    assert!(File::open(fixture.claim()).is_err());
    assert_eq!(Arc::strong_count(&session), 2);
    let retained = Arc::downgrade(&session);
    drop(session);
    assert_eq!(retained.strong_count(), 1);
    drop(sessions);
    // The actual owner's session and sole unnamed, non-inherited Job handle
    // have dropped. The test controller holds only its process duplicate and
    // pipes. There is no other strong owner or Job handle to keep it alive.
    assert!(retained.upgrade().is_none());
    evidence("owner-loss-fixture retained owner dropped, sole Job handle released");
    let independent = PlaySessions::default();
    assert!(!independent.retains(&reservation).unwrap());
    assert_eq!(
        independent
            .with_owner(&reservation, Owner::observe_completion)
            .unwrap_err()
            .message,
        "ZIP Play reservation is stale or owner lost"
    );
    assert_eq!(fs::read(fixture.claim()).unwrap(), claim);
    assert!(independent
        .reserve_play(&fixture.view)
        .unwrap_err()
        .message
        .contains("a ZIP Play reservation already exists"));
    evidence("owner-loss-fixture old generation refused, exact denial witness retained while member active");
    // The child cannot print this response until the request below is sent.
    // Being alive or having a positive count alone proves nothing.
    controller.progress().unwrap();
    evidence("owner-loss-fixture exact previously resumed member answered fresh post-loss progress request");
    assert_eq!(controller.finish(finish).unwrap(), expected_code);
    evidence(&format!(
        "owner-loss-fixture exact process signalled finish={finish:?} exit_code={expected_code}"
    ));
    assert!(independent
        .with_owner(&reservation, Owner::observe_completion)
        .is_err());
    assert!(independent
        .reserve_play(&fixture.view)
        .unwrap_err()
        .message
        .contains("a ZIP Play reservation already exists"));
    assert_eq!(fs::read(fixture.claim()).unwrap(), claim);
    assert_eq!(inventory(fixture.root()), before);
    assert_eq!(fs::read(&fixture.source).unwrap(), source);
    evidence("owner-loss-fixture exit observed, stale generation and new reservation still refused, exact witness and payload preserved");
}

#[test]
fn managed_play_owner_loss_preserves_resumed_member_and_denial_witness() {
    let _one = CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let image = fs::read(std::env::current_exe().unwrap()).unwrap();
    for (finish, code) in [
        (Finish::Clean, 0),
        (Finish::Nonzero, NATURAL_NONZERO),
        (Finish::ControllerCleanup, CONTROLLER_CLEANUP),
        (Finish::ControllerDrop, 0),
    ] {
        prove_loss(&image, finish, code);
    }
}
