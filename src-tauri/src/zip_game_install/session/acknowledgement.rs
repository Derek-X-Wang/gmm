//! Rust-only answer to one deliberate Play request. A successful reply comes
//! from the still-held generation after durable readback, never from history.
//! Until a real native adapter is qualified, the application cannot cross
//! the reservation boundary. Only the sealed unit-test adapter can do so.

#![allow(dead_code)] // The application interaction is not registered.

use super::super::windows_files::regular_identity;
use super::{terminal::read_exact, *};

pub(super) const STAGE: &str = "zip-play-start-stage-v1.json";
pub(super) const RECORD: &str = "zip-play-start-v1.json";

/// A display result, not a process-control capability or a current-running
/// status. An ambiguous reply must not trigger a second Play.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlayAcknowledgement {
    // This request did not reach claim creation. It says nothing about an
    // earlier request's outcome and carries no permission to replay it.
    NotAttempted {
        reason: String,
    },
    NoExecutionRequested {
        selected: String,
    },
    Started {
        selected: String,
        pid: u32,
        created: u64,
    },
    Ambiguous {
        reason: String,
    },
}

impl PlayAcknowledgement {
    pub(crate) fn ambiguous(reason: impl Into<String>) -> Self {
        Self::Ambiguous {
            reason: reason.into(),
        }
    }

    pub(crate) fn lost_reply() -> Self {
        Self::ambiguous("ZIP Play reply unavailable; preserve the attempt and do not repeat it")
    }

    pub(super) fn from_result(result: CommandResult<Self>) -> Self {
        result.unwrap_or_else(|error| Self::ambiguous(error.message))
    }
}

/// Distinguish a definite pre-claim refusal from evidence that is already
/// uncertain (including an old witness or a poisoned owner/interaction).
pub(crate) enum PlayPreflightFailure {
    NotAttempted(CommandError),
    Ambiguous(CommandError),
}

impl PlayPreflightFailure {
    pub(crate) fn into_error(self) -> CommandError {
        match self {
            Self::NotAttempted(error) | Self::Ambiguous(error) => error,
        }
    }

    pub(crate) fn into_acknowledgement(self) -> PlayAcknowledgement {
        match self {
            Self::NotAttempted(error) => PlayAcknowledgement::NotAttempted {
                reason: error.message,
            },
            Self::Ambiguous(error) => PlayAcknowledgement::ambiguous(error.message),
        }
    }
}

/// An owned, non-replayable adapter qualification. There is no constructible
/// production adapter yet. The only test variant refuses before any spawn.
/// A future real one needs the reviewed native owner handoff, not a flag.
pub(crate) enum QualifiedPlayAdapter {
    #[cfg(test)]
    NoExecutionFixture,
}

impl QualifiedPlayAdapter {
    fn acknowledge(self, owner: &mut Owner) -> CommandResult<PlayAcknowledgement> {
        #[cfg(not(test))]
        let _ = owner;
        match self {
            #[cfg(test)]
            Self::NoExecutionFixture => {
                owner.refuse_before_spawn()?;
                owner.acknowledge_play()
            }
        }
    }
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
    version: u32,
    identity: FileIdentity,
    pub(super) pending: Fingerprint,
    pub(super) token: String,
    pub(super) process: StartedProcess,
}

impl PlaySessions {
    /// One explicit Rust-owned request. Hold the existing selection and
    /// registry, check old evidence, and require a locally owned adapter
    /// before creation. The interaction check is read-only and revalidates
    /// the window immediately before the held reservation is committed.
    pub(crate) fn request_play(
        &self,
        expected: &InstallationView,
        adapter: Option<QualifiedPlayAdapter>,
        check_interaction: impl FnOnce() -> CommandResult<()>,
    ) -> PlayAcknowledgement {
        let prepared = match self.prepare_reservation(expected) {
            Ok(prepared) => prepared,
            Err(error) => return error.into_acknowledgement(),
        };
        let Some(adapter) = adapter else {
            return PlayAcknowledgement::NotAttempted {
                reason: "ZIP Play has no qualified execution adapter".to_owned(),
            };
        };
        if let Err(error) = check_interaction() {
            return PlayPreflightFailure::NotAttempted(error).into_acknowledgement();
        }
        let reservation = match prepared.commit() {
            Ok(reservation) => reservation,
            Err(error) => return error.into_acknowledgement(),
        };
        PlayAcknowledgement::from_result(
            self.with_owner(&reservation, |owner| adapter.acknowledge(owner)),
        )
    }
}

impl Owner {
    pub(super) fn acknowledge_play(&mut self) -> CommandResult<PlayAcknowledgement> {
        self.acknowledge_play_with(|file, bytes| {
            file.write_all(bytes)?;
            Ok(())
        })
        .map_err(reopen_error)
    }

    pub(super) fn acknowledge_play_with(
        &mut self,
        write: impl FnOnce(&mut File, &[u8]) -> Result<()>,
    ) -> Result<PlayAcknowledgement> {
        if self.acknowledgement_attempted {
            return Err(
                "ZIP Play acknowledgement was already attempted; preserve its evidence".into(),
            );
        }
        self.acknowledgement_attempted = true;
        let selected = self.play.pinned.candidate.path.clone();
        match self.phase {
            Phase::NeverStarted => {
                // The existing positive pre-spawn refusal and durable
                // terminal verifier are sufficient, without a start record.
                let root = &self.play.installed.root.dir;
                if !root.is_proven_absent(STAGE)? || !root.is_proven_absent(RECORD)? {
                    self.phase = Phase::Uncertain;
                    return Err("Play refusal contradicts start evidence".into());
                }
                self.publish_terminal()?;
                let root = &self.play.installed.root.dir;
                if !root.is_proven_absent(STAGE)? || !root.is_proven_absent(RECORD)? {
                    self.phase = Phase::Uncertain;
                    return Err("Play refusal contradicts start evidence".into());
                }
                Ok(PlayAcknowledgement::NoExecutionRequested { selected })
            }
            Phase::Owned => {
                self.phase = Phase::Uncertain;
                let process = self.publish_started(write)?;
                self.phase = Phase::Owned;
                Ok(PlayAcknowledgement::Started {
                    selected,
                    pid: process.pid,
                    created: process.created,
                })
            }
            _ => {
                if self.phase == Phase::Reserved {
                    self.phase = Phase::Uncertain;
                }
                Err("ZIP Play acknowledgement has no positive start or refusal evidence".into())
            }
        }
    }

    fn recheck_started(&self) -> Result<StartedProcess> {
        self.recheck()?;
        let root = &self.play.installed.root.dir;
        if !root.is_proven_absent(terminal::STAGE)? || !root.is_proven_absent(terminal::RECORD)? {
            return Err("Play start contradicts terminal evidence".into());
        }
        let process = self
            .session
            .as_ref()
            .ok_or("missing retained process owner")?
            .observed_start()?;
        if process.pid == 0
            || process.created == 0
            || process.image != self.play.pinned.candidate.file.identity
        {
            return Err("selected process start identity changed".into());
        }
        self.recheck()?;
        Ok(process)
    }

    fn publish_started(
        &self,
        write: impl FnOnce(&mut File, &[u8]) -> Result<()>,
    ) -> Result<StartedProcess> {
        let process = self.recheck_started()?;
        let root = &self.play.installed.root.dir;
        if !root.is_proven_absent(STAGE)? || !root.is_proven_absent(RECORD)? {
            return Err("ZIP Play acknowledgement evidence already exists; preserve it".into());
        }
        let (pending, pending_bytes) = read_exact(root, CLAIM, &self.claim.file)?;
        if pending != self.claim.fingerprint || pending_bytes != self.claim.bytes {
            return Err("held Play reservation changed".into());
        }
        let mut stage = private::create_exclusive(root, STAGE)?;
        let record = StartEvidence {
            version: 1,
            identity: regular_identity(&stage)?,
            pending,
            token: self.reservation.token.clone(),
            process: process.clone(),
        };
        let bytes = serde_json::to_vec(&record)?;
        if bytes.len() as u64 > terminal::LIMIT {
            return Err("Play acknowledgement exceeds the record limit".into());
        }
        write(&mut stage, &bytes)?;
        stage.sync_all()?;
        let (fingerprint, readback) = read_exact(root, STAGE, &stage)?;
        if fingerprint.identity != record.identity || readback != bytes {
            return Err("Play acknowledgement stage readback changed".into());
        }
        drop(stage);

        // As with terminal publication, preserve partial/colliding evidence;
        // no in-place write or overwrite can upgrade it to a reply.
        let publishing = private::open_for_publish(root, STAGE)?;
        if read_exact(root, STAGE, &publishing)? != (fingerprint.clone(), bytes.clone()) {
            return Err("Play acknowledgement stage changed before publication".into());
        }
        if self.recheck_started()? != process {
            return Err("Play start evidence changed before publication".into());
        }
        root.rename_held_no_overwrite(&publishing, RECORD)
            .map_err(|error| format!("Play acknowledgement publication refused: {error:?}"))?;
        let final_file = private::reopen_published(root, RECORD)?;
        if read_exact(root, RECORD, &final_file)? != (fingerprint, bytes)
            || !root.is_proven_absent(STAGE)?
            || self.recheck_started()? != process
        {
            return Err("Play acknowledgement final evidence changed".into());
        }
        Ok(process)
    }
}

/// Historical evidence only, independently read once the owner has released
/// its pending-file handle. This never returns an application acknowledgement,
/// proves a currently live process, or adopts a generation.
pub(super) fn reopen_started(expected: &InstallationView) -> Result<StartEvidence> {
    let play = HeldPlay::open(expected)?;
    let root = &play.installed.root.dir;
    let (_pending_file, pending, claim) = terminal::reopen_pending(&play)?;
    if !root.is_proven_absent(STAGE)? || !root.is_proven_absent(terminal::STAGE)? {
        return Err("Play acknowledgement stage remains uncertain".into());
    }
    let file = private::open_file(root, RECORD)?;
    let (fingerprint, bytes) = read_exact(root, RECORD, &file)?;
    let record: StartEvidence = serde_json::from_slice(&bytes)?;
    if record.version != 1
        || record.identity != fingerprint.identity
        || record.pending != pending
        || record.token != claim.token
        || record.process.pid == 0
        || record.process.created == 0
        || record.process.image != play.pinned.candidate.file.identity
        || serde_json::to_vec(&record)? != bytes
    {
        return Err("Play acknowledgement evidence changed".into());
    }
    if !root.is_proven_absent(terminal::RECORD)?
        && terminal::reopen_terminal(expected)?.outcome != terminal::Outcome::Completed
    {
        return Err("Play acknowledgement contradicts terminal evidence".into());
    }
    play.recheck()?;
    if !root.is_proven_absent(STAGE)? || !root.is_proven_absent(terminal::STAGE)? {
        return Err("Play acknowledgement stage remains uncertain".into());
    }
    Ok(record)
}
