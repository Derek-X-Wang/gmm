use super::*;

#[test]
fn ordinary_play_without_qualification_never_creates_a_reservation() {
    let mut chosen = Fixture::multiple();
    chosen.view = select(&chosen.view, "bin/chosen.exe").unwrap();
    for fixture in [
        Fixture::sole(),
        Fixture::multiple(),
        chosen,
        Fixture::new(&[("readme.txt", b"no EXE")]),
    ] {
        let before = inventory(fixture.source.parent().unwrap());
        let sessions = PlaySessions::default();
        let reason = if fixture.view.selected().is_some() {
            "no qualified execution adapter"
        } else {
            "select an exact EXE"
        };
        assert_eq!(
            historical_session_end(&fixture.view),
            HistoricalSessionEnd::Unknown
        );
        assert!(matches!(
            sessions.request_play(&fixture.view, None, || panic!("unqualified Play")),
            PlayAcknowledgement::NotAttempted { reason: actual } if actual.contains(reason)
        ));
        assert!(sessions.owners.lock().unwrap().is_empty());
        fixture.assert_no_claim();
        assert_eq!(
            historical_session_end(&fixture.view),
            HistoricalSessionEnd::Unknown
        );
        assert_eq!(inventory(fixture.source.parent().unwrap()), before);
    }
}

#[test]
fn managed_play_request_without_execution_persists_refusal_and_denies_replay() {
    let fixture = Fixture::sole();
    let before = inventory(fixture.root());
    let sessions = PlaySessions::default();
    let answer = sessions.request_play(
        &fixture.view,
        Some(QualifiedPlayAdapter::NoExecutionFixture),
        || Ok(()),
    );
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
        sessions.request_play(&fixture.view, None, || Ok(())),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    drop(sessions);
    let historical = terminal::reopen_terminal(&fixture.view).unwrap();
    assert_eq!(historical.outcome, terminal::Outcome::NeverStarted);
    assert!(acknowledgement::reopen_started(&fixture.view).is_err());
    let pending = fs::read(fixture.claim()).unwrap();
    let independent = PlaySessions::default();
    assert!(matches!(
        independent.request_play(&fixture.view, None, || Ok(())),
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
            sessions.request_play(&fixture.view, None, || Ok(())),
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
            PlaySessions::default().request_play(&fixture.view, None, || Ok(())),
            PlayAcknowledgement::Ambiguous { .. }
        ));
        fixture.assert_no_claim();
        assert!(acknowledgement::reopen_started(&fixture.view).is_err());
        assert_eq!(inventory(fixture.root()), before);
    }
}

#[test]
fn managed_play_preflight_refusals_preserve_selection_and_allow_later_explicit_attempt() {
    let fixture = Fixture::multiple();
    let sessions = PlaySessions::default();
    let adapter = || Some(QualifiedPlayAdapter::NoExecutionFixture);
    let assert_refused = |answer, reason: &str| {
        assert!(
            matches!(answer, PlayAcknowledgement::NotAttempted { reason: actual } if actual.contains(reason))
        );
        fixture.assert_no_claim();
    };
    let before = inventory(fixture.root());
    assert_refused(
        sessions.request_play(&fixture.view, adapter(), || Ok(())),
        "select an exact EXE",
    );
    assert_eq!(inventory(fixture.root()), before);

    let old = select(&fixture.view, "bin/chosen.exe").unwrap();
    // A freshly reopened view can inspect the same bytes at a different
    // identity, but an already displayed choice must refuse the replacement.
    let name = crate::zip_game_install::receipt::SELECTION;
    let path = fixture.root().join(name);
    let bytes = fs::read(&path).unwrap();
    fs::rename(&path, fixture.root().join("old-selection.json")).unwrap();
    let installed = Installed::open(fixture.root()).unwrap();
    private::write_file(&installed.root.dir, name, &bytes).unwrap();
    drop(installed);
    let selected = reopen(fixture.root()).unwrap();
    assert_ne!(selected.selection, old.selection);
    let before = inventory(fixture.root());
    assert_refused(
        sessions.request_play(&old, adapter(), || Ok(())),
        "selection changed",
    );
    assert_eq!(inventory(fixture.root()), before);
    assert_refused(
        sessions.request_play(&selected, None, || panic!("adapter unavailable")),
        "no qualified execution adapter",
    );
    assert_eq!(inventory(fixture.root()), before);
    let busy = sessions.owners.lock().unwrap();
    assert_refused(
        sessions.request_play(&selected, adapter(), || panic!("owner busy")),
        "ownership is busy",
    );
    drop(busy);
    assert_eq!(inventory(fixture.root()), before);
    assert_refused(
        sessions.request_play(&selected, adapter(), || {
            Err(CommandError::other("generated interaction closed"))
        }),
        "interaction closed",
    );
    assert_eq!(inventory(fixture.root()), before);
    windows_process::evidence("play-preflight missing/stale choice, unavailable adapter, busy owner and closed interaction refused before claim; folder unchanged");

    // A separately deliberate test request, with a test-local qualified
    // no-exec adapter, may now create the one-shot witness. No retry occurred.
    let result = sessions.request_play(&selected, adapter(), || Ok(()));
    assert_eq!(
        result,
        PlayAcknowledgement::NoExecutionRequested {
            selected: "bin/chosen.exe".into()
        }
    );
    assert!(matches!(
        sessions.request_play(&selected, adapter(), || panic!(
            "repeat reached interaction"
        )),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    drop(sessions);
    let terminal = terminal::reopen_terminal(&selected).unwrap();
    assert_eq!(terminal.outcome, terminal::Outcome::NeverStarted);
    let pending = fs::read(fixture.claim()).unwrap();
    let terminal_bytes = fs::read(fixture.root().join(terminal::RECORD)).unwrap();
    assert!(matches!(
        PlaySessions::default()
            .request_play(&selected, None, || panic!("history reached interaction")),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    assert_eq!(fs::read(fixture.claim()).unwrap(), pending);
    assert_eq!(
        fs::read(fixture.root().join(terminal::RECORD)).unwrap(),
        terminal_bytes
    );
    assert!(acknowledgement::reopen_started(&selected).is_err());
    let mut after = inventory(fixture.root());
    assert!(after.remove(Path::new(terminal::RECORD)).is_some());
    assert_eq!(after, before);
    windows_process::evidence("play-preflight later explicit qualified no-exec attempt durable NeverStarted; existing witness and history denied replay");
}

#[test]
fn managed_play_preflight_racing_witness_and_poisoned_owner_remain_ambiguous() {
    let fixture = Fixture::sole();
    let before = inventory(fixture.root());
    let sessions = PlaySessions::default();
    let installed = Installed::open(fixture.root()).unwrap();
    let result = sessions.request_play(
        &fixture.view,
        Some(QualifiedPlayAdapter::NoExecutionFixture),
        || {
            // Model another claimant publishing after the absence check.
            let mut file = private::create_exclusive(&installed.root.dir, CLAIM).unwrap();
            file.write_all(b"generated partial claim").unwrap();
            file.sync_all().unwrap();
            Ok(())
        },
    );
    assert!(
        matches!(result, PlayAcknowledgement::Ambiguous { reason } if reason.contains("reservation already exists"))
    );
    assert!(sessions.owners.lock().unwrap().is_empty());
    assert_eq!(
        fs::read(fixture.claim()).unwrap(),
        b"generated partial claim"
    );
    assert_eq!(inventory(fixture.root()), before);
    assert!(matches!(
        PlaySessions::default().request_play(&fixture.view, None, || panic!("claim adopted")),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    assert!(terminal::reopen_terminal(&fixture.view).is_err());
    assert!(acknowledgement::reopen_started(&fixture.view).is_err());
    windows_process::evidence("play-preflight racing partial claim remained ambiguous; no owner adopted or history written");

    let fixture = Fixture::sole();
    let before = inventory(fixture.root());
    let sessions = PlaySessions::default();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = sessions.owners.lock().unwrap();
        panic!("generated registry interruption");
    }));
    assert!(matches!(
        sessions.request_play(
            &fixture.view,
            Some(QualifiedPlayAdapter::NoExecutionFixture),
            || panic!("poisoned owner")
        ),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    fixture.assert_no_claim();
    assert_eq!(inventory(fixture.root()), before);
}
