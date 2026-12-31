use super::*;
use terminal::{reopen_terminal, Outcome, RECORD, STAGE};

fn never_started(fixture: &Fixture) -> (PlaySessions, PlayReservation) {
    let sessions = PlaySessions::default();
    let reservation = sessions.reserve_play(&fixture.view).unwrap();
    sessions
        .with_owner(&reservation, Owner::refuse_before_spawn)
        .unwrap();
    (sessions, reservation)
}

fn publish(sessions: &PlaySessions, reservation: &PlayReservation) -> CommandResult<()> {
    sessions.with_owner(reservation, Owner::publish_terminal)
}

fn absent(fixture: &Fixture, name: &str) {
    let root = windows_files::AnchoredDir::open(fixture.root()).unwrap();
    assert!(root.is_proven_absent(name).unwrap());
}

fn write_private(fixture: &Fixture, name: &str, bytes: &[u8]) {
    let root = windows_files::AnchoredDir::open(fixture.root()).unwrap();
    private::write_file(&root, name, bytes).unwrap();
}

#[test]
fn managed_play_terminal_never_started_is_historical_only() {
    let fixture = Fixture::sole();
    let before = inventory(fixture.root());
    let (sessions, reservation) = never_started(&fixture);
    let other = PlaySessions::default();
    let stale = PlayReservation {
        root: reservation.root,
        token: Ulid::new().to_string(),
    };
    assert!(publish(&sessions, &stale).is_err());
    assert!(publish(&other, &reservation).is_err());
    absent(&fixture, RECORD);
    let pending = sessions
        .with_owner(&reservation, |owner| Ok(owner.claim.fingerprint.clone()))
        .unwrap();
    // The write result conveys no permission. A second owner still refuses.
    publish(&sessions, &reservation).unwrap();
    assert!(other.reserve_play(&fixture.view).is_err());
    assert!(reopen_terminal(&fixture.view).is_err());
    assert_eq!(
        historical_session_end(&fixture.view),
        HistoricalSessionEnd::Unknown
    );
    absent(&fixture, STAGE);
    let bytes = fs::read(fixture.root().join(RECORD)).unwrap();
    assert!(publish(&sessions, &reservation).is_err());
    assert_eq!(fs::read(fixture.root().join(RECORD)).unwrap(), bytes);
    drop(sessions);
    let historical = reopen_terminal(&fixture.view).unwrap();
    assert_eq!(historical.outcome, Outcome::NeverStarted);
    assert_eq!(
        historical_session_end(&fixture.view),
        HistoricalSessionEnd::RecordedNeverStarted
    );
    assert_eq!(historical.token, reservation.token);
    assert_eq!(historical.pending, pending);
    let (actual, _) = read_open_regular(&File::open(fixture.claim()).unwrap()).unwrap();
    assert_eq!(actual, pending);
    assert!(publish(&other, &reservation).is_err());
    assert!(other.reserve_play(&fixture.view).is_err());
    let mut after = inventory(fixture.root());
    assert!(after.remove(Path::new(RECORD)).is_some());
    assert_eq!(after, before);
}

#[test]
fn historical_end_requires_both_native_stage_checks() {
    for name in [STAGE, acknowledgement::STAGE] {
        let fixture = Fixture::sole();
        let (sessions, reservation) = never_started(&fixture);
        publish(&sessions, &reservation).unwrap();
        drop(sessions);
        assert_eq!(
            historical_session_end(&fixture.view),
            HistoricalSessionEnd::RecordedNeverStarted
        );
        write_private(&fixture, name, b"{");
        let before = inventory(fixture.root());
        let pending = fs::read(fixture.claim()).unwrap();
        assert_eq!(
            historical_session_end(&fixture.view),
            HistoricalSessionEnd::Unknown
        );
        assert_eq!(fs::read(fixture.claim()).unwrap(), pending);
        assert_eq!(inventory(fixture.root()), before);
    }
}

#[test]
fn ordinary_zip_show_reads_generated_completed_history_without_writes() {
    for independent_start_recorded in [false, true] {
        let fixture = Fixture::sole();
        let play = HeldPlay::open(&fixture.view).unwrap();
        let root = &play.installed.root.dir;
        let token = Ulid::new().to_string();
        // Generate stored history using the actual v1 record serializers and
        // file identities. No Play owner, process, or handoff is created.
        let claim = ClaimEvidence::new(&play, &token);
        private::write_file(root, CLAIM, &serde_json::to_vec(&claim).unwrap()).unwrap();
        let (held_pending, pending, claim) = terminal::reopen_pending(&play).unwrap();
        if independent_start_recorded {
            let mut file = private::create_exclusive(root, acknowledgement::RECORD).unwrap();
            let start = acknowledgement::StartEvidence {
                version: 1,
                identity: windows_files::regular_identity(&file).unwrap(),
                pending: pending.clone(),
                token: token.clone(),
                // Synthetic historical values; no real process is observed.
                process: acknowledgement::StartedProcess {
                    pid: 1,
                    created: 1,
                    image: claim.candidate.file.identity,
                },
            };
            file.write_all(&serde_json::to_vec(&start).unwrap())
                .unwrap();
            file.sync_all().unwrap();
        }
        let mut file = private::create_exclusive(root, RECORD).unwrap();
        let end = terminal::TerminalEvidence {
            version: 1,
            identity: windows_files::regular_identity(&file).unwrap(),
            pending,
            token,
            outcome: Outcome::Completed,
        };
        file.write_all(&serde_json::to_vec(&end).unwrap()).unwrap();
        file.sync_all().unwrap();
        drop(file);
        drop(held_pending);
        drop(play);

        let directory = fixture.source.parent().unwrap();
        let before = inventory(directory);
        let expected = HistoricalSessionEnd::RecordedCompleted {
            independent_start_recorded,
        };
        assert_eq!(historical_session_end(&fixture.view), expected);

        // The normal workspace build supplies the real CLI binary. The only
        // executable invoked is the read-only inspection command itself.
        let exe = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gmm-cli.exe");
        let profile = directory.join("unused-cli-profile");
        let output = std::process::Command::new(exe)
            .current_dir(directory)
            .env("HOME", &profile)
            .env("XDG_DATA_HOME", &profile)
            .env("APPDATA", &profile)
            .env("LOCALAPPDATA", &profile)
            .args(["zip-show", "--installation"])
            .arg(fixture.root())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let stdout = std::str::from_utf8(&output.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
        let reply: serde_json::Value = serde_json::from_str(stdout).unwrap();
        let install_id = fixture
            .root()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("zip-install-")
            .unwrap();
        assert_eq!(
            reply,
            serde_json::json!({
                "ok": true,
                "result": {
                    "installation": fixture.root(),
                    "sourcePath": fixture.source,
                    "archiveSha256": windows_files::sha256_hex(&fs::read(&fixture.source).unwrap()),
                    "installId": install_id,
                    "candidates": ["app.exe"],
                    "selected": "app.exe",
                    "selectionState": "preselected",
                    "assessment": "receiptReopened",
                    "readOnly": true,
                    "payloadVerified": false,
                    "historicalSessionEnd": {
                        "assessment": "recordedCompleted",
                        "independentStartRecorded": independent_start_recorded,
                    },
                },
            })
        );
        let sessions = PlaySessions::default();
        assert!(matches!(
            sessions.request_play(&fixture.view, None, || panic!(
                "history reached interaction"
            )),
            PlayAcknowledgement::Ambiguous { .. }
        ));
        assert!(sessions.owners.lock().unwrap().is_empty());
        assert!(sessions.reserve_play(&fixture.view).is_err());
        assert_eq!(historical_session_end(&fixture.view), expected);
        assert!(!profile.try_exists().unwrap());
        assert_eq!(inventory(directory), before);
    }
}

#[test]
fn managed_play_terminal_lost_owner_or_ambiguous_handoff_never_publishes() {
    for state in [Phase::Reserved, Phase::NeverStarted, Phase::Uncertain] {
        let fixture = Fixture::sole();
        let sessions = PlaySessions::default();
        let reservation = sessions.reserve_play(&fixture.view).unwrap();
        match state {
            Phase::NeverStarted => sessions
                .with_owner(&reservation, Owner::refuse_before_spawn)
                .unwrap(),
            Phase::Uncertain => assert!(sessions
                .handoff_fixture(&reservation, |_| Err(CommandError::other("lost handoff")))
                .is_err()),
            _ => {}
        }
        assert_eq!(phase(&sessions, &reservation), state);
        if state != Phase::NeverStarted {
            assert!(publish(&sessions, &reservation).is_err());
        }
        drop(sessions);
        let pending = fs::read(fixture.claim()).unwrap();
        let other = PlaySessions::default();
        assert!(publish(&other, &reservation).is_err());
        assert!(reopen_terminal(&fixture.view).is_err());
        assert!(other.reserve_play(&fixture.view).is_err());
        assert_eq!(fs::read(fixture.claim()).unwrap(), pending);
        absent(&fixture, RECORD);
        absent(&fixture, STAGE);
    }
}

#[test]
fn managed_play_terminal_refuses_missing_or_substituted_evidence() {
    for name in [CLAIM, RECORD] {
        let fixture = Fixture::sole();
        let (sessions, reservation) = never_started(&fixture);
        publish(&sessions, &reservation).unwrap();
        drop(sessions);
        assert!(reopen_terminal(&fixture.view).is_ok());
        let original = fixture.root().join(name);
        let parked = fixture.root().join("parked-generated-evidence.json");
        let bytes = fs::read(&original).unwrap();
        fs::rename(&original, &parked).unwrap();
        assert!(reopen_terminal(&fixture.view).is_err());
        assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
        write_private(&fixture, name, &bytes);
        assert!(reopen_terminal(&fixture.view).is_err());
        assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
        assert_eq!(fs::read(&original).unwrap(), bytes);
        assert_eq!(fs::read(&parked).unwrap(), bytes);
    }
    // A terminal from another installation or generation cannot be adopted.
    let old = Fixture::sole();
    let (sessions, reservation) = never_started(&old);
    publish(&sessions, &reservation).unwrap();
    drop(sessions);
    let old_bytes = fs::read(old.root().join(RECORD)).unwrap();
    let fixture = Fixture::sole();
    let (sessions, reservation) = never_started(&fixture);
    drop(sessions);
    write_private(&fixture, RECORD, &old_bytes);
    assert!(reopen_terminal(&fixture.view).is_err());
    assert!(publish(&PlaySessions::default(), &reservation).is_err());
    assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
}

#[test]
fn managed_play_terminal_preserves_collision_partial_and_readback_failures() {
    for fault in 0..3 {
        let fixture = Fixture::sole();
        let (sessions, reservation) = never_started(&fixture);
        let mut calls = 0;
        let error = sessions
            .with_owner(&reservation, |owner| {
                owner
                    .publish_terminal_with(|file, bytes| {
                        calls += 1;
                        match fault {
                            0 => {
                                file.write_all(&bytes[..bytes.len() / 2])?;
                                Err("injected partial terminal write".into())
                            }
                            1 => {
                                file.write_all(b"wrong terminal bytes")?;
                                Ok(())
                            }
                            _ => {
                                // Race the actual no-overwrite publication,
                                // after initial absence was established.
                                write_private(&fixture, RECORD, b"collision");
                                file.write_all(bytes)?;
                                Ok(())
                            }
                        }
                    })
                    .map_err(reopen_error)
            })
            .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(phase(&sessions, &reservation), Phase::Uncertain);
        match fault {
            0 => assert!(error.message.contains("injected partial terminal write")),
            1 => assert!(error.message.contains("stage readback changed")),
            _ => assert!(error.message.contains("publication refused")),
        }
        let stage = fs::read(fixture.root().join(STAGE)).unwrap();
        assert!(!stage.is_empty());
        assert!(publish(&sessions, &reservation).is_err());
        drop(sessions);
        assert_eq!(fs::read(fixture.root().join(STAGE)).unwrap(), stage);
        assert!(reopen_terminal(&fixture.view).is_err());
        assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
        if fault == 2 {
            assert_eq!(fs::read(fixture.root().join(RECORD)).unwrap(), b"collision");
        } else {
            absent(&fixture, RECORD);
        }
    }
}

#[test]
fn managed_play_terminal_rechecks_drain_and_selection_at_publication() {
    for last in [None, Some(HELPER_ACTIVE)] {
        let fixture = Fixture::sole();
        let sessions = PlaySessions::default();
        let reservation = sessions.reserve_play(&fixture.view).unwrap();
        let observations = Arc::new(Mutex::new(VecDeque::from([
            Some(DRAINED),
            Some(DRAINED),
            Some(DRAINED),
            last,
        ])));
        sessions
            .handoff_fixture(&reservation, |_| {
                Ok(Box::new(GeneratedSession(Arc::clone(&observations))))
            })
            .unwrap();
        assert_eq!(
            sessions
                .with_owner(&reservation, Owner::observe_completion)
                .unwrap(),
            Drain::Drained
        );
        assert_eq!(observations.lock().unwrap().len(), 2);
        assert!(publish(&sessions, &reservation).is_err());
        assert!(observations.lock().unwrap().is_empty());
        assert_eq!(phase(&sessions, &reservation), Phase::Uncertain);
        absent(&fixture, RECORD);
        assert!(fs::read(fixture.root().join(STAGE)).is_ok());
        drop(sessions);
        assert!(reopen_terminal(&fixture.view).is_err());
        assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
    }

    let fixture = Fixture::sole();
    let (sessions, reservation) = never_started(&fixture);
    let error = sessions
        .with_owner(&reservation, |owner| {
            owner
                .publish_terminal_with(|file, bytes| {
                    file.write_all(bytes)?;
                    write_private(&fixture, super::super::super::receipt::SELECTION, b"{}");
                    Ok(())
                })
                .map_err(reopen_error)
        })
        .unwrap_err();
    assert_eq!(error, reopen(fixture.root()).unwrap_err());
    assert_eq!(phase(&sessions, &reservation), Phase::Uncertain);
    absent(&fixture, RECORD);
    assert!(fs::read(fixture.root().join(STAGE)).is_ok());
    drop(sessions);
    assert!(reopen_terminal(&fixture.view).is_err());
    assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
}

#[test]
fn managed_play_terminal_refuses_changed_selection_and_malformed_history() {
    let fixture = Fixture::multiple();
    let view = select(&fixture.view, "bin/chosen.exe").unwrap();
    let sessions = PlaySessions::default();
    let reservation = sessions.reserve_play(&view).unwrap();
    sessions
        .with_owner(&reservation, Owner::refuse_before_spawn)
        .unwrap();
    publish(&sessions, &reservation).unwrap();
    drop(sessions);
    assert!(reopen_terminal(&view).is_ok());
    let name = super::super::super::receipt::SELECTION;
    let original = fixture.root().join(name);
    let bytes = fs::read(&original).unwrap();
    fs::rename(&original, fixture.root().join("parked-selection.json")).unwrap();
    write_private(&fixture, name, &bytes);
    let current = reopen(fixture.root()).unwrap();
    assert_ne!(view.selection, current.selection);
    assert!(reopen_terminal(&view).is_err());
    assert!(reopen_terminal(&current).is_err());
    assert!(PlaySessions::default().reserve_play(&current).is_err());

    for bytes in [b"{".to_vec(), vec![b'x'; 64 * 1024 + 1]] {
        let fixture = Fixture::sole();
        let (sessions, reservation) = never_started(&fixture);
        drop(sessions);
        write_private(&fixture, RECORD, &bytes);
        assert!(reopen_terminal(&fixture.view).is_err());
        assert!(publish(&PlaySessions::default(), &reservation).is_err());
        assert!(PlaySessions::default().reserve_play(&fixture.view).is_err());
        assert_eq!(fs::read(fixture.root().join(RECORD)).unwrap(), bytes);
    }
}
