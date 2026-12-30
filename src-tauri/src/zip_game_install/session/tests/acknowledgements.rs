use super::*;

#[test]
fn managed_play_request_without_execution_persists_refusal_and_denies_replay() {
    let fixture = Fixture::sole();
    let before = inventory(fixture.root());
    let sessions = PlaySessions::default();
    let answer = sessions.request_play(&fixture.view);
    assert_eq!(
        answer,
        PlayAcknowledgement::NoExecutionRequested {
            selected: "app.exe".to_owned(),
        }
    );
    assert!(File::open(fixture.claim()).is_err());
    // Model a lost caller reply. Neither a replay through the same registry
    // nor a new registry can interpret history as a new explicit request.
    assert!(matches!(
        PlayAcknowledgement::lost_reply(),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    assert!(matches!(
        sessions.request_play(&fixture.view),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    drop(sessions);
    let historical = terminal::reopen_terminal(&fixture.view).unwrap();
    assert_eq!(historical.outcome, terminal::Outcome::NeverStarted);
    assert!(acknowledgement::reopen_started(&fixture.view).is_err());
    let pending = fs::read(fixture.claim()).unwrap();
    let independent = PlaySessions::default();
    assert!(matches!(
        independent.request_play(&fixture.view),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    assert_eq!(fs::read(fixture.claim()).unwrap(), pending);
    let mut after = inventory(fixture.root());
    assert!(after.remove(Path::new(terminal::RECORD)).is_some());
    assert_eq!(after, before);
    windows_process::evidence(
        "play-ack no-execution request durable NeverStarted, lost reply modeled and repeat refused",
    );
}

#[test]
fn managed_play_acknowledgement_never_infers_start_from_active_or_lost_handoff() {
    for handoff_succeeds in [true, false] {
        let fixture = Fixture::sole();
        let sessions = PlaySessions::default();
        let reservation = sessions.reserve_play(&fixture.view).unwrap();
        // This deliberately has no process. Even successful attachment of
        // a recording adapter and active accounting cannot manufacture start.
        let result = sessions.handoff_fixture(&reservation, |_| {
            if handoff_succeeds {
                Ok(Box::new(GeneratedSession(Arc::new(Mutex::new(
                    VecDeque::from([Some(BOTH_ACTIVE)]),
                )))))
            } else {
                Err(CommandError::other("generated handoff reply lost"))
            }
        });
        assert_eq!(result.is_ok(), handoff_succeeds);
        if handoff_succeeds {
            assert_eq!(
                sessions
                    .with_owner(&reservation, Owner::observe_completion)
                    .unwrap(),
                Drain::Active
            );
        }
        let error = sessions
            .with_owner(&reservation, Owner::acknowledge_play)
            .unwrap_err();
        assert!(error.message.contains(if handoff_succeeds {
            "no positive selected process start evidence"
        } else {
            "no positive start or refusal evidence"
        }));
        assert_eq!(phase(&sessions, &reservation), Phase::Uncertain);
        assert!(sessions
            .with_owner(&reservation, Owner::acknowledge_play)
            .is_err());
        assert!(matches!(
            sessions.request_play(&fixture.view),
            PlayAcknowledgement::Ambiguous { .. }
        ));
        drop(sessions);
        assert!(fixture.claim().try_exists().unwrap());
        assert!(acknowledgement::reopen_started(&fixture.view).is_err());
        assert!(!fixture
            .root()
            .join(acknowledgement::RECORD)
            .try_exists()
            .unwrap());
        assert!(!fixture
            .root()
            .join(acknowledgement::STAGE)
            .try_exists()
            .unwrap());
        assert!(terminal::reopen_terminal(&fixture.view).is_err());
    }
}

#[test]
fn managed_play_orphan_start_evidence_refuses_even_a_fresh_reservation() {
    for name in [acknowledgement::STAGE, acknowledgement::RECORD] {
        let fixture = Fixture::sole();
        let installed = Installed::open(fixture.root()).unwrap();
        let mut file = private::create_exclusive(&installed.root.dir, name).unwrap();
        file.write_all(b"generated incomplete old evidence")
            .unwrap();
        file.sync_all().unwrap();
        drop((file, installed));
        let before = inventory(fixture.root());
        assert!(matches!(
            PlaySessions::default().request_play(&fixture.view),
            PlayAcknowledgement::Ambiguous { .. }
        ));
        fixture.assert_no_claim();
        assert!(acknowledgement::reopen_started(&fixture.view).is_err());
        assert_eq!(inventory(fixture.root()), before);
    }
}
