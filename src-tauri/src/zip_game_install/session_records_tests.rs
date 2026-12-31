//! Tiny generated records use the actual writer types, field order and
//! serializer. Native ownership/handle acquisition is tested separately.
use super::*;
use crate::zip_game_install::windows_files::sha256_hex;
use serde_json::json;

const TOKEN: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const OLDER: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";

fn identity(index: u64) -> FileIdentity {
    FileIdentity {
        volume_serial: 42,
        file_index: index,
    }
}

fn fingerprint(index: u64, bytes: &[u8]) -> Fingerprint {
    Fingerprint {
        identity: identity(index),
        sha256: sha256_hex(bytes),
    }
}

fn observed(index: u64, record: &impl Serialize) -> RecordRead {
    let bytes = serde_json::to_vec(record).unwrap();
    (fingerprint(index, &bytes), bytes)
}

struct Fixture {
    claim: ClaimEvidence,
    pending: RecordRead,
    terminal: TerminalEvidence,
    start: StartEvidence,
}

impl Fixture {
    fn new() -> Self {
        let claim = ClaimEvidence {
            version: 1,
            token: TOKEN.to_owned(),
            parent: identity(1),
            root: identity(2),
            content: identity(3),
            receipt: fingerprint(4, b"receipt"),
            selection: Some(fingerprint(5, b"selection")),
            candidate: Candidate {
                path: "bin/inert.exe".to_owned(),
                file: fingerprint(6, b"inert"),
                parents: vec![identity(7)],
            },
        };
        let pending = observed(8, &claim);
        let terminal = TerminalEvidence {
            version: 1,
            identity: identity(9),
            pending: pending.0.clone(),
            token: TOKEN.to_owned(),
            outcome: Outcome::Completed,
        };
        let start = StartEvidence {
            version: 1,
            identity: identity(10),
            pending: pending.0.clone(),
            token: TOKEN.to_owned(),
            process: StartedProcess {
                pid: 2,
                created: 3,
                image: claim.candidate.file.identity,
            },
        };
        Self {
            claim,
            pending,
            terminal,
            start,
        }
    }

    fn end(&self) -> RecordRead {
        observed(9, &self.terminal)
    }

    fn begin(&self) -> RecordRead {
        observed(10, &self.start)
    }

    fn classify(&self, start: Option<&RecordRead>) -> HistoricalSessionEnd {
        let mut expected = self.claim.clone();
        expected.token.clear();
        interpret_history(
            &expected,
            Some(&self.pending),
            Some(&self.end()),
            start,
            true,
        )
    }

    fn unknown(&self, start: Option<&RecordRead>) {
        assert_eq!(self.classify(start), HistoricalSessionEnd::Unknown);
    }
}

#[test]
fn legacy_completed_and_matching_start_are_historical_only() {
    let mut fixture = Fixture::new();
    assert_eq!(
        serde_json::to_value(fixture.classify(None)).unwrap(),
        json!({"assessment":"recordedCompleted", "independentStartRecorded":false})
    );
    assert_eq!(
        serde_json::to_value(fixture.classify(Some(&fixture.begin()))).unwrap(),
        json!({"assessment":"recordedCompleted", "independentStartRecorded":true})
    );
    fixture.terminal.outcome = Outcome::NeverStarted;
    assert_eq!(
        serde_json::to_value(fixture.classify(None)).unwrap(),
        json!({"assessment":"recordedNeverStarted"})
    );
    fixture.unknown(Some(&fixture.begin()));
}

#[test]
fn absent_terminal_or_pending_and_partial_stages_stay_unknown() {
    let fixture = Fixture::new();
    let terminal = fixture.end();
    let start = fixture.begin();
    for (pending, terminal, start, stages_clear) in [
        (Some(&fixture.pending), None, None, true),
        (None, Some(&terminal), Some(&start), true),
        (Some(&fixture.pending), None, Some(&start), true),
        (Some(&fixture.pending), Some(&terminal), None, false),
        (Some(&fixture.pending), Some(&terminal), Some(&start), false),
    ] {
        assert_eq!(
            serde_json::to_value(interpret_history(
                &fixture.claim,
                pending,
                terminal,
                start,
                stages_clear,
            ))
            .unwrap(),
            json!({"assessment":"unknown"})
        );
    }
}

#[test]
fn older_attempts_and_substituted_fingerprints_stay_unknown() {
    let mut fixture = Fixture::new();
    fixture.terminal.token = OLDER.to_owned();
    fixture.unknown(None);
    fixture.terminal.token = TOKEN.to_owned();
    fixture.terminal.pending = fingerprint(8, b"older pending bytes");
    fixture.unknown(None);
    fixture.terminal.pending = fixture.pending.0.clone();
    fixture.terminal.identity = identity(19);
    fixture.unknown(None);
    fixture.terminal.identity = identity(9);

    fixture.start.token = OLDER.to_owned();
    fixture.unknown(Some(&fixture.begin()));
    fixture.start.token = TOKEN.to_owned();
    fixture.start.pending = fingerprint(18, &fixture.pending.1);
    fixture.unknown(Some(&fixture.begin()));
    fixture.start.pending = fixture.pending.0.clone();
    fixture.start.identity = identity(20);
    fixture.unknown(Some(&fixture.begin()));
    fixture.start.identity = identity(10);
    fixture.start.process.image = identity(16);
    fixture.unknown(Some(&fixture.begin()));
    fixture.start.process.image = fixture.claim.candidate.file.identity;
    fixture.start.process.pid = 0;
    fixture.unknown(Some(&fixture.begin()));
    fixture.start.process.pid = 2;
    fixture.start.process.created = 0;
    fixture.unknown(Some(&fixture.begin()));
}

#[test]
fn mismatched_installation_receipt_selection_and_candidate_stay_unknown() {
    let fixture = Fixture::new();
    let mut expected = fixture.claim.clone();
    let classify = |expected: &ClaimEvidence| {
        assert_eq!(
            interpret_history(
                expected,
                Some(&fixture.pending),
                Some(&fixture.end()),
                Some(&fixture.begin()),
                true,
            ),
            HistoricalSessionEnd::Unknown
        );
    };
    expected.root = identity(22);
    classify(&expected);
    expected = fixture.claim.clone();
    expected.receipt = fingerprint(4, b"new receipt");
    classify(&expected);
    expected = fixture.claim.clone();
    expected.selection = None;
    classify(&expected);
    expected = fixture.claim.clone();
    expected.selection = Some(fingerprint(15, b"selection"));
    classify(&expected);
    expected = fixture.claim.clone();
    expected.candidate.path = "other.exe".to_owned();
    classify(&expected);
    expected = fixture.claim.clone();
    expected.candidate.file = fingerprint(6, b"changed image");
    classify(&expected);
    expected = fixture.claim.clone();
    expected.candidate.parents = vec![identity(17)];
    classify(&expected);
}

#[test]
fn corrupt_noncanonical_and_unknown_versions_stay_unknown() {
    let mut fixture = Fixture::new();
    fixture.terminal.version = 2;
    fixture.unknown(None);
    fixture.terminal.version = 1;
    fixture.start.version = 2;
    fixture.unknown(Some(&fixture.begin()));
    fixture.start.version = 1;

    let mut claim = fixture.claim.clone();
    claim.version = 2;
    let pending = observed(8, &claim);
    // Even a terminal bound to the unknown-format pending record refuses.
    fixture.terminal.pending = pending.0.clone();
    assert_eq!(
        interpret_history(
            &fixture.claim,
            Some(&pending),
            Some(&fixture.end()),
            None,
            true
        ),
        HistoricalSessionEnd::Unknown
    );
    fixture.terminal.pending = fixture.pending.0.clone();

    for (slot, bytes) in [
        (0, b"{".to_vec()),
        (1, b"{".to_vec()),
        (2, b"{".to_vec()),
        (0, [fixture.pending.1.as_slice(), b" "].concat()),
        (1, [fixture.end().1.as_slice(), b" "].concat()),
        (2, [fixture.begin().1.as_slice(), b" "].concat()),
    ] {
        let record = (fingerprint(8 + slot, &bytes), bytes);
        let terminal = fixture.end();
        let start = fixture.begin();
        assert_eq!(
            interpret_history(
                &fixture.claim,
                Some(if slot == 0 { &record } else { &fixture.pending }),
                Some(if slot == 1 { &record } else { &terminal }),
                Some(if slot == 2 { &record } else { &start }),
                true,
            ),
            HistoricalSessionEnd::Unknown
        );
    }
    claim.version = 1;
    claim.token = TOKEN.to_ascii_lowercase();
    let pending = observed(8, &claim);
    assert!(decode_claim(&pending.1, &fixture.claim).is_none());
}
