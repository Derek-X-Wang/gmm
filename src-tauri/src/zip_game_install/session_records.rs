//! Ordinary ZIP v1 session records and historical interpretation of bounded,
//! independently verified reads. This module performs no filesystem access.

use serde::{Deserialize, Serialize};
use ulid::Ulid;

use super::windows_files::{FileIdentity, Fingerprint};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Candidate {
    pub(super) path: String,
    pub(super) file: Fingerprint,
    // Identities of the exact directory components below content, in order.
    pub(super) parents: Vec<FileIdentity>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ClaimEvidence {
    pub(super) version: u32,
    pub(super) token: String,
    pub(super) parent: FileIdentity,
    pub(super) root: FileIdentity,
    pub(super) content: FileIdentity,
    pub(super) receipt: Fingerprint,
    pub(super) selection: Option<Fingerprint>,
    pub(super) candidate: Candidate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Outcome {
    NeverStarted,
    Completed,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TerminalEvidence {
    pub(super) version: u32,
    pub(super) identity: FileIdentity,
    pub(super) pending: Fingerprint,
    pub(super) token: String,
    pub(super) outcome: Outcome,
}

/// Only the private owner adapter can supply a fresh observation. The
/// identity is historical evidence if persisted; it cannot reopen a process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StartedProcess {
    pub(super) pid: u32,
    pub(super) created: u64,
    pub(super) image: FileIdentity,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StartEvidence {
    pub(super) version: u32,
    pub(super) identity: FileIdentity,
    pub(super) pending: Fingerprint,
    pub(super) token: String,
    pub(super) process: StartedProcess,
}

/// Display-only evidence from a historical record. No process state or
/// operation authority can be recovered from these values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "assessment", rename_all = "camelCase")]
pub enum HistoricalSessionEnd {
    Unknown,
    RecordedNeverStarted,
    RecordedCompleted {
        #[serde(rename = "independentStartRecorded")]
        independent_start_recorded: bool,
    },
}

pub(super) fn decode_claim(bytes: &[u8], expected: &ClaimEvidence) -> Option<ClaimEvidence> {
    let claim: ClaimEvidence = serde_json::from_slice(bytes).ok()?;
    let mut expected = expected.clone();
    expected.token.clone_from(&claim.token);
    if claim.token.parse::<Ulid>().ok()?.to_string() != claim.token
        || claim != expected
        || serde_json::to_vec(&claim).ok()? != bytes
    {
        return None;
    }
    Some(claim)
}

pub(super) fn decode_terminal(
    fingerprint: &Fingerprint,
    bytes: &[u8],
    pending: &Fingerprint,
    claim: &ClaimEvidence,
) -> Option<TerminalEvidence> {
    let record: TerminalEvidence = serde_json::from_slice(bytes).ok()?;
    if record.version != 1
        || record.identity != fingerprint.identity
        || record.pending != *pending
        || record.token != claim.token
        || serde_json::to_vec(&record).ok()? != bytes
    {
        return None;
    }
    Some(record)
}

pub(super) fn decode_start(
    fingerprint: &Fingerprint,
    bytes: &[u8],
    pending: &Fingerprint,
    claim: &ClaimEvidence,
) -> Option<StartEvidence> {
    let record: StartEvidence = serde_json::from_slice(bytes).ok()?;
    if record.version != 1
        || record.identity != fingerprint.identity
        || record.pending != *pending
        || record.token != claim.token
        || record.process.pid == 0
        || record.process.created == 0
        || record.process.image != claim.candidate.file.identity
        || serde_json::to_vec(&record).ok()? != bytes
    {
        return None;
    }
    Some(record)
}

pub(super) type RecordRead = (Fingerprint, Vec<u8>);

/// All present records must have been independently read under native holds;
/// absent records and stages must have been proven absent. A failed native
/// verification cannot be represented as an absent optional start.
pub(super) fn interpret_history(
    expected: &ClaimEvidence,
    pending: Option<&RecordRead>,
    terminal: Option<&RecordRead>,
    start: Option<&RecordRead>,
    stages_clear: bool,
) -> HistoricalSessionEnd {
    use HistoricalSessionEnd::*;
    if !stages_clear {
        return Unknown;
    }
    let (Some((pending, pending_bytes)), Some((terminal, terminal_bytes))) = (pending, terminal)
    else {
        return Unknown;
    };
    let Some(claim) = decode_claim(pending_bytes, expected) else {
        return Unknown;
    };
    let Some(end) = decode_terminal(terminal, terminal_bytes, pending, &claim) else {
        return Unknown;
    };
    if let Some((fingerprint, bytes)) = start {
        if end.outcome != Outcome::Completed
            || decode_start(fingerprint, bytes, pending, &claim).is_none()
        {
            return Unknown;
        }
    }
    match end.outcome {
        Outcome::NeverStarted => RecordedNeverStarted,
        Outcome::Completed => RecordedCompleted {
            independent_start_recorded: start.is_some(),
        },
    }
}

#[cfg(test)]
#[path = "session_records_tests.rs"]
mod tests;
