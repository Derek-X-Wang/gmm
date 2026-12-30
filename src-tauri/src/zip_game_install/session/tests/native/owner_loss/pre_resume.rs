//! Sealed pre-resume custody prerequisite. Keep the existing fixture-only
//! creation safety net until an independent exact cleanup handle is qualified.
//! This does not establish a non-killing Job from creation, or crash recovery.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    ArmedRefusal,
    PendingRefusal,
    IdentityRefusal,
    LoseSuspended,
    DropControllerSuspended,
    Resume,
}

fn resume_verified(
    owner: &mut Owner,
    native: &mut OwnerLoss,
    controller: &mut Controller,
) -> Result<()> {
    if owner.phase != Phase::Uncertain || native.resume_gate_attempted {
        return Err("pre-resume fixture gate unavailable or already consumed".into());
    }
    native.resume_gate_attempted = true;
    owner.recheck()?;
    native.job.verify_fixture_non_killing()?;
    native.verify_suspended_custody(controller)?;
    owner.recheck()?;
    evidence(
        "pre-resume-fixture positive owner, pending, image, thread and Job custody before resume",
    );
    // Takes the original thread handle exactly once. An error will not
    // authorize a second resume or a never-started terminal record.
    native.resume_prepared(controller)?;
    owner.recheck()?;
    native.active()?;
    owner.phase = Phase::Owned;
    evidence("pre-resume-fixture verified original suspension resumed, fresh fixture readiness");
    Ok(())
}

fn prove_pre_resume(image: &[u8], case: Case) {
    let fixture = Fixture::new(&[(IMAGE, image), ("data.txt", b"generated")]);
    let before = inventory(fixture.root());
    let source = fs::read(&fixture.source).unwrap();
    let sessions = PlaySessions::default();
    let reservation = sessions.reserve_play(&fixture.view).unwrap();
    let claim = sessions
        .with_owner(&reservation, |owner| Ok(owner.claim.bytes.clone()))
        .unwrap();
    let stale = PlayReservation {
        root: reservation.root,
        token: Ulid::new().to_string(),
    };
    assert!(sessions
        .with_owner(&stale, |_| -> CommandResult<()> {
            panic!("stale generation entered the pre-resume gate")
        })
        .is_err());
    let (retained, mut controller) = sessions
        .with_owner(&reservation, |owner| {
            owner.consume_unstarted().map_err(reopen_error)?;
            // Install custody before creating the suspended root. The
            // controller gets its verified restricted duplicate while the
            // existing creation Job is still armed.
            let retained = retain_session(owner);
            let mut native = retained.lock().unwrap();
            let mut controller = native.prepare(&owner.play).map_err(reopen_error)?;
            owner.recheck().map_err(reopen_error)?;
            native
                .verify_suspended_custody(&controller)
                .map_err(reopen_error)?;
            let member = native.process.as_ref().unwrap();
            evidence(&format!(
                "pre-resume-fixture case={case:?} original suspended custody pid={} created={:?} owner_process=0x{:x} owner_thread=0x{:x} controller_process=0x{:x} private_job=0x{:x} (restricted cleanup, no controller Job or thread)",
                member.pid,
                member.created,
                member.handle.as_raw_handle() as usize,
                native.thread.as_ref().unwrap().as_raw_handle() as usize,
                controller.process.handle.as_raw_handle() as usize,
                native.job.handle() as usize
            ));
            if case != Case::ArmedRefusal {
                // This is a prerequisite for non-killing creation, not that
                // proof itself. Do not disarm before qualified cleanup.
                native.job.disarm_fixture_creation_cleanup().map_err(|error| reopen_error(error.into()))?;
                native
                    .verify_suspended_custody(&controller)
                    .map_err(reopen_error)?;
                evidence("pre-resume-fixture verified Job limit_flags=0 while original thread still suspended");
            }
            match case {
                Case::LoseSuspended | Case::DropControllerSuspended => {}
                Case::Resume => resume_verified(owner, &mut native, &mut controller)
                    .map_err(reopen_error)?,
                Case::ArmedRefusal | Case::PendingRefusal | Case::IdentityRefusal => {
                    // Inject independent missing proof, leaving on-disk
                    // claim bytes and the controller's original identity intact.
                    if case == Case::PendingRefusal {
                        owner.claim.fingerprint.sha256 = "generated mismatch".to_owned();
                    }
                    if case == Case::IdentityRefusal {
                        native.process.as_mut().unwrap().created = None;
                    }
                    let error = resume_verified(owner, &mut native, &mut controller)
                        .unwrap_err()
                        .to_string();
                    let expected = match case {
                        Case::ArmedRefusal => "fixture Job is not non-killing",
                        Case::PendingRefusal => "held Play reservation changed",
                        Case::IdentityRefusal => "suspended fixture custody not established",
                        _ => unreachable!(),
                    };
                    assert_eq!(error, expected);
                    assert_eq!(
                        resume_verified(owner, &mut native, &mut controller)
                            .unwrap_err()
                            .to_string(),
                        "pre-resume fixture gate unavailable or already consumed"
                    );
                    evidence(&format!("pre-resume-fixture case={case:?} refused prior to resume: {error}"));
                }
            }
            if case == Case::Resume {
                assert!(native.thread.is_none());
                assert_eq!(owner.phase, Phase::Owned);
            } else {
                assert!(native.thread.is_some());
                assert_eq!(owner.phase, Phase::Uncertain);
                evidence(&format!("pre-resume-fixture case={case:?} original thread retained, zero resume calls"));
            }
            drop(native);
            Ok((retained, controller))
        })
        .unwrap();
    assert!(sessions
        .with_owner(&reservation, Owner::refuse_before_spawn)
        .is_err());
    assert!(sessions
        .with_owner(&reservation, Owner::publish_terminal)
        .is_err());
    assert!(File::open(fixture.claim()).is_err());
    assert!(sessions.reserve_play(&fixture.view).is_err());
    assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
    assert_eq!(Arc::strong_count(&retained), 2);
    let witness = Arc::downgrade(&retained);
    drop(retained);
    drop(sessions);
    assert!(witness.upgrade().is_none());
    evidence(&format!(
        "pre-resume-fixture case={case:?} modeled owner dropped, sole private Job handle released"
    ));
    let independent = PlaySessions::default();
    assert!(!independent.retains(&reservation).unwrap());
    assert!(independent
        .with_owner(&reservation, Owner::refuse_before_spawn)
        .is_err());
    assert!(independent.reserve_play(&fixture.view).is_err());
    assert_eq!(fs::read(fixture.claim()).unwrap(), claim);
    match case {
        Case::ArmedRefusal => {
            // The existing private setup Job releases its sole suspended
            // member. Controller observes positive exact exit, no resume.
            let code = exit_code(&controller.process).unwrap();
            evidence(&format!(
                "pre-resume-fixture armed setup loss exact process signalled exit_code={code}"
            ));
        }
        Case::DropControllerSuspended => {
            // Exercise the controller's bounded Drop fallback as well as
            // explicit cleanup. EOF cannot wake this still-suspended fixture.
            controller.live().unwrap();
            assert_eq!(controller.finish(Finish::ControllerDrop).unwrap(), 1);
            evidence("pre-resume-fixture controller drop cleaned exact still-suspended member exit_code=1");
        }
        Case::Resume => {
            controller.progress().unwrap();
            evidence(
                "pre-resume-fixture verified resumed member answered fresh post-loss progress",
            );
            assert_eq!(controller.finish(Finish::Clean).unwrap(), 0);
        }
        _ => {
            // A non-killing Job cannot clean a suspended child on last
            // handle loss. The already qualified restricted controller
            // owns the exact cleanup capability and no thread to resume.
            controller.live().unwrap();
            assert_eq!(
                controller.finish(Finish::ControllerCleanup).unwrap(),
                CONTROLLER_CLEANUP
            );
            evidence(&format!("pre-resume-fixture case={case:?} exact still-suspended member cleaned by controller exit_code={CONTROLLER_CLEANUP}"));
        }
    }
    assert!(independent.reserve_play(&fixture.view).is_err());
    assert_eq!(fs::read(fixture.claim()).unwrap(), claim);
    assert_eq!(inventory(fixture.root()), before);
    assert_eq!(fs::read(&fixture.source).unwrap(), source);
    evidence(&format!(
        "pre-resume-fixture case={case:?} durable denial and payload retained"
    ));
}

#[test]
fn managed_play_pre_resume_custody_refuses_or_hands_off_exact_fixture() {
    let _one = CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let image = fs::read(std::env::current_exe().unwrap()).unwrap();
    for case in [
        Case::ArmedRefusal,
        Case::PendingRefusal,
        Case::IdentityRefusal,
        Case::LoseSuspended,
        Case::DropControllerSuspended,
        Case::Resume,
    ] {
        prove_pre_resume(&image, case);
    }
}

// Exercise the acknowledgement boundary, not another owner-loss scenario.
// Only the established fixed inert member can provide positive readiness.
fn prove_acknowledgement(image: &[u8], partial: bool) {
    let fixture = Fixture::new(&[(IMAGE, image), ("data.txt", b"generated")]);
    let before = inventory(fixture.root());
    let source = fs::read(&fixture.source).unwrap();
    let sessions = PlaySessions::default();
    let reservation = sessions.reserve_play(&fixture.view).unwrap();
    let (controller, pid, created) = sessions
        .with_owner(&reservation, |owner| {
            owner.consume_unstarted().map_err(reopen_error)?;
            let retained = retain_session(owner);
            let mut native = retained.lock().unwrap();
            let mut controller = native.prepare(&owner.play).map_err(reopen_error)?;
            native
                .verify_suspended_custody(&controller)
                .map_err(reopen_error)?;
            owner.recheck().map_err(reopen_error)?;
            native
                .job
                .disarm_fixture_creation_cleanup()
                .map_err(|error| reopen_error(error.into()))?;
            resume_verified(owner, &mut native, &mut controller).map_err(reopen_error)?;
            let member = native.process.as_ref().unwrap();
            Ok((controller, member.pid, member.created.unwrap()))
        })
        .unwrap();
    let stale = PlayReservation {
        root: reservation.root,
        token: Ulid::new().to_string(),
    };
    assert!(sessions
        .with_owner(&stale, Owner::acknowledge_play)
        .is_err());
    assert!(PlaySessions::default()
        .with_owner(&reservation, Owner::acknowledge_play)
        .is_err());
    let response = PlayAcknowledgement::from_result(if partial {
        sessions.with_owner(&reservation, |owner| {
            owner
                .acknowledge_play_with(|file, bytes| {
                    file.write_all(&bytes[..bytes.len() / 2])?;
                    Err("generated acknowledgement write interrupted".into())
                })
                .map_err(reopen_error)
        })
    } else {
        sessions.with_owner(&reservation, Owner::acknowledge_play)
    });
    if partial {
        assert!(
            matches!(response, PlayAcknowledgement::Ambiguous { reason } if reason.contains("generated acknowledgement write interrupted"))
        );
        assert_eq!(phase(&sessions, &reservation), Phase::Uncertain);
        evidence("play-ack fixture selected start observed; interrupted durable acknowledgement is ambiguous");
    } else {
        assert_eq!(
            response,
            PlayAcknowledgement::Started {
                selected: IMAGE.to_owned(),
                pid,
                created,
            }
        );
        assert_eq!(phase(&sessions, &reservation), Phase::Owned);
        evidence(&format!("play-ack fixture exact selected start acknowledged pid={pid} created={created} image_bytes={}; durable final readback, owner retained", image.len()));
    }
    // Model reply loss without dropping the owner or re-running the handoff.
    assert!(matches!(
        PlayAcknowledgement::lost_reply(),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    assert!(matches!(
        sessions.request_play(&fixture.view, None, || Ok(())),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    assert!(sessions
        .with_owner(&reservation, Owner::acknowledge_play)
        .is_err());
    assert!(sessions
        .with_owner(&reservation, Owner::publish_terminal)
        .is_err());
    assert!(sessions.retains(&reservation).unwrap());
    evidence("play-ack lost reply modeled; exact owner retained and repeat refused");

    // Only existing exact controlled fixture cleanup; no owner loss scenario.
    assert_eq!(
        controller.finish(Finish::ControllerCleanup).unwrap(),
        CONTROLLER_CLEANUP
    );
    drop(sessions);
    let pending = fs::read(fixture.claim()).unwrap();
    let durable = fixture.root().join(if partial {
        acknowledgement::STAGE
    } else {
        acknowledgement::RECORD
    });
    let durable_bytes = fs::read(&durable).unwrap();
    if partial {
        assert!(acknowledgement::reopen_started(&fixture.view).is_err());
        assert!(!fixture
            .root()
            .join(acknowledgement::RECORD)
            .try_exists()
            .unwrap());
    } else {
        let history = acknowledgement::reopen_started(&fixture.view).unwrap();
        assert_eq!(history.token, reservation.token);
        assert_eq!(
            (history.process.pid, history.process.created),
            (pid, created)
        );
        evidence("play-ack independent historical start reopen; no reconstructed live owner or permission");
    }
    assert!(terminal::reopen_terminal(&fixture.view).is_err());
    let independent = PlaySessions::default();
    assert!(!independent.retains(&reservation).unwrap());
    assert!(matches!(
        independent.request_play(&fixture.view, None, || Ok(())),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    assert_eq!(fs::read(fixture.claim()).unwrap(), pending);
    assert_eq!(fs::read(&durable).unwrap(), durable_bytes);
    let mut after = inventory(fixture.root());
    assert!(after
        .remove(Path::new(if partial {
            acknowledgement::STAGE
        } else {
            acknowledgement::RECORD
        }))
        .is_some());
    assert_eq!(after, before);
    assert_eq!(fs::read(&fixture.source).unwrap(), source);
    evidence("play-ack fixture cleanup exact exit 77; denial and payload retained");
    if !partial {
        // A different file containing the same historical bytes cannot
        // replace the exact acknowledgement; keep both generated files.
        let parked = fixture.root().join("parked-start-evidence.json");
        fs::rename(&durable, &parked).unwrap();
        let installed = Installed::open(fixture.root()).unwrap();
        let mut replacement =
            private::create_exclusive(&installed.root.dir, acknowledgement::RECORD).unwrap();
        replacement.write_all(&durable_bytes).unwrap();
        replacement.sync_all().unwrap();
        drop((replacement, installed));
        assert!(acknowledgement::reopen_started(&fixture.view).is_err());
        assert!(matches!(
            independent.request_play(&fixture.view, None, || Ok(())),
            PlayAcknowledgement::Ambiguous { .. }
        ));
        assert_eq!(fs::read(&durable).unwrap(), durable_bytes);
        assert_eq!(fs::read(&parked).unwrap(), durable_bytes);
        assert_eq!(fs::read(fixture.claim()).unwrap(), pending);
        evidence("play-ack same-byte replacement refused, both historical files and pending denial retained");
    }
}

#[test]
fn managed_play_acknowledgement_binds_positive_fixture_start_and_failed_publication() {
    let _one = CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let image = fs::read(std::env::current_exe().unwrap()).unwrap();
    prove_acknowledgement(&image, false);
    prove_acknowledgement(&image, true);
}
