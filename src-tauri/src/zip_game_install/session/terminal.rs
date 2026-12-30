//! Dormant historical evidence only. The pending reservation remains the
//! denial witness; this module never adopts an owner or grants an operation.
#![allow(dead_code)]

use std::path::Path;

use super::super::windows_files::{normalized_handle_path, regular_identity, AnchoredDir};
use super::*;

pub(super) const STAGE: &str = "zip-play-terminal-stage-v1.json";
pub(super) const RECORD: &str = "zip-play-terminal-v1.json";
pub(super) const LIMIT: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Outcome {
    NeverStarted,
    Completed,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TerminalEvidence {
    version: u32,
    identity: FileIdentity,
    pub(super) pending: Fingerprint,
    pub(super) token: String,
    pub(super) outcome: Outcome,
}

pub(super) fn read_exact(
    root: &AnchoredDir,
    name: &str,
    mut file: &File,
) -> Result<(Fingerprint, Vec<u8>)> {
    if Path::new(&normalized_handle_path(file)?) != root.path.join(name) {
        return Err("Play evidence spelling changed".into());
    }
    if file.metadata()?.len() > LIMIT {
        return Err("Play evidence exceeds the record limit".into());
    }
    file.rewind()?;
    Ok(read_open_regular(file)?)
}

impl Owner {
    // Only the retained owner can reach this method through with_owner.
    // The outcome comes from the previous private, positive transition.
    pub(super) fn publish_terminal(&mut self) -> CommandResult<()> {
        self.publish_terminal_with(|file, bytes| {
            file.write_all(bytes)?;
            Ok(())
        })
        .map_err(reopen_error)
    }

    pub(super) fn publish_terminal_with(
        &mut self,
        write: impl FnOnce(&mut File, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let (phase, outcome) = match self.phase {
            Phase::NeverStarted if self.session.is_none() => {
                (Phase::NeverStarted, Outcome::NeverStarted)
            }
            Phase::Completed if self.session.is_some() => (Phase::Completed, Outcome::Completed),
            _ => return Err("ZIP Play has no positively proved terminal outcome".into()),
        };
        // Every failed attempt remains uncertain even if bytes were created.
        self.phase = Phase::Uncertain;
        self.recheck_terminal(outcome)?;
        let root = &self.play.installed.root.dir;
        if !root.is_proven_absent(RECORD)? || !root.is_proven_absent(STAGE)? {
            return Err("ZIP Play terminal evidence already exists; preserve it".into());
        }
        let (pending, pending_bytes) = read_exact(root, CLAIM, &self.claim.file)?;
        if pending != self.claim.fingerprint || pending_bytes != self.claim.bytes {
            return Err("held Play reservation changed".into());
        }
        let mut stage = private::create_exclusive(root, STAGE)?;
        let record = TerminalEvidence {
            version: 1,
            identity: regular_identity(&stage)?,
            pending,
            token: self.reservation.token.clone(),
            outcome,
        };
        let bytes = serde_json::to_vec(&record)?;
        if bytes.len() as u64 > LIMIT {
            return Err("Play terminal evidence exceeds the record limit".into());
        }
        write(&mut stage, &bytes)?;
        stage.sync_all()?;
        let (fingerprint, readback) = read_exact(root, STAGE, &stage)?;
        if fingerprint.identity != record.identity || readback != bytes {
            return Err("Play terminal stage readback changed".into());
        }
        drop(stage);
        // Same existing native publication protocol as archive export: keep
        // the exact reopened stage fenced across the no-overwrite rename.
        let publishing = private::open_for_publish(root, STAGE)?;
        if read_exact(root, STAGE, &publishing)? != (fingerprint.clone(), bytes.clone()) {
            return Err("Play terminal stage changed before publication".into());
        }
        self.recheck_terminal(outcome)?;
        root.rename_held_no_overwrite(&publishing, RECORD)
            .map_err(|error| format!("Play terminal publication refused: {error:?}"))?;
        let final_file = private::reopen_published(root, RECORD)?;
        if read_exact(root, RECORD, &final_file)? != (fingerprint, bytes) {
            return Err("Play terminal final readback changed".into());
        }
        self.recheck()?;
        if !root.is_proven_absent(STAGE)? {
            return Err("Play terminal stage remains uncertain".into());
        }
        self.phase = phase;
        Ok(())
    }

    fn recheck_terminal(&self, outcome: Outcome) -> Result<()> {
        self.recheck()?;
        if outcome == Outcome::Completed {
            let session = self.session.as_ref().ok_or("missing held process owner")?;
            if session.observe()? != Drain::Drained {
                return Err("Play terminal drain evidence changed".into());
            }
            self.recheck()?;
        }
        Ok(())
    }
}

// Independently reopen the pending and terminal files after owner release.
// The pending file is still the blocker; an absent or bad file is an error.
// No owner/token is reconstructed. The terminal identity detects same-byte
// replacement; exact pending bytes and fingerprint bind all installation and
// selection evidence. The owner-only directory is the existing trust boundary.
pub(super) fn reopen_terminal(expected: &super::InstallationView) -> Result<TerminalEvidence> {
    let play = HeldPlay::open(expected)?;
    let root = &play.installed.root.dir;
    let (_pending_file, pending, claim) = reopen_pending(&play)?;
    if !root.is_proven_absent(STAGE)? {
        return Err("Play terminal stage remains uncertain".into());
    }
    let final_file = private::open_file(root, RECORD)?;
    let (final_fingerprint, bytes) = read_exact(root, RECORD, &final_file)?;
    let record: TerminalEvidence = serde_json::from_slice(&bytes)?;
    if record.version != 1
        || record.identity != final_fingerprint.identity
        || record.pending != pending
        || record.token != claim.token
        || serde_json::to_vec(&record)? != bytes
    {
        return Err("Play terminal evidence changed".into());
    }
    play.recheck()?;
    if !root.is_proven_absent(STAGE)? {
        return Err("Play terminal stage remains uncertain".into());
    }
    Ok(record)
}

// Historical readers share the exact pending verifier and retain the
// independent read handle through the final evidence check.
pub(super) fn reopen_pending(play: &HeldPlay) -> Result<(File, Fingerprint, ClaimEvidence)> {
    let root = &play.installed.root.dir;
    let file = private::open_file(root, CLAIM)?;
    let (pending, bytes) = read_exact(root, CLAIM, &file)?;
    let claim: ClaimEvidence = serde_json::from_slice(&bytes)?;
    if claim.token.parse::<Ulid>()?.to_string() != claim.token
        || claim != ClaimEvidence::new(play, &claim.token)
        || serde_json::to_vec(&claim)? != bytes
    {
        return Err("Play pending evidence changed".into());
    }
    Ok((file, pending, claim))
}
