//! Reservation prerequisite for a future managed ordinary ZIP Play.
//!
//! The desktop owner outlives a request and holds its receipt, selection,
//! image, and a create-only denial witness. Private terminal transitions
//! describe only the retained generation. A dormant separate terminal record
//! can preserve historical evidence; every existing claim still denies another
//! reservation, including after owner loss. No native product adapter exists.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Seek as _, Write as _};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use ulid::Ulid;

use crate::command_error::{CommandError, CommandResult};

use super::receipt::{HeldSelection, Installed, Pinned};
use super::session_records::{self, ClaimEvidence, HistoricalSessionEnd};
#[cfg(test)]
use super::windows_files::FileIdentity;
use super::windows_files::{read_open_regular, AnchoredDir, Fingerprint};
use super::{private, reopen_error, InstallationView, Result};

const CLAIM: &str = "zip-play-pending-v1.json";
mod acknowledgement;
mod terminal;
pub(crate) use acknowledgement::{PlayAcknowledgement, PlayPreflightFailure, QualifiedPlayAdapter};
type RootKey = (u32, u64);

/// Opaque reference to an exact reservation, never a launch result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayReservation {
    root: RootKey,
    token: String,
}

/// One long-lived host owns this registry independently of request lifetime.
/// Native exclusion and a durable denial witness also block other registries.
/// The ordinary library cannot make a standalone reservation:
///
/// ```compile_fail
/// use gmm_lib::zip_game_install::{InstallationView, PlaySessions};
/// fn reserve(sessions: &PlaySessions, view: &InstallationView) {
///     let _ = sessions.reserve_play(view);
/// }
/// ```
#[derive(Clone, Default)]
pub struct PlaySessions {
    owners: Arc<Mutex<BTreeMap<RootKey, Owner>>>,
}

struct HeldPlay {
    view: InstallationView,
    installed: Installed,
    _selection: HeldSelection,
    pinned: Pinned,
}

impl HeldPlay {
    fn open(expected: &InstallationView) -> Result<Self> {
        let expected_program = expected
            .selected()
            .ok_or("select an exact EXE before Play")?;
        let installed = Installed::open(expected.installation())?;
        let (view, selection, pinned) = InstallationView::read_held(&installed)?;
        if view.receipt != expected.receipt
            || view.selection != expected.selection
            || view.selected() != Some(expected_program)
        {
            return Err("the displayed installation or EXE selection changed; reopen it".into());
        }
        let pinned = pinned.ok_or("select an exact EXE before Play")?;
        Ok(Self {
            view,
            installed,
            _selection: selection,
            pinned,
        })
    }

    fn recheck(&self) -> Result<()> {
        // Keep the original pins while reopening the receipt and selection.
        // In particular a sole preselection still requires proven absence of
        // an explicit selection record.
        let current = Self::open(&self.view)?;
        if current.installed.record != self.installed.record
            || current.pinned.candidate != self.pinned.candidate
        {
            return Err("the held Play evidence changed".into());
        }
        Ok(())
    }
}

impl ClaimEvidence {
    fn new(play: &HeldPlay, token: &str) -> Self {
        let record = &play.installed.record;
        Self {
            version: 1,
            token: token.to_owned(),
            parent: record.parent,
            root: record.root,
            content: record.content,
            receipt: play.view.receipt.clone(),
            selection: play.view.selection.clone(),
            candidate: play.pinned.candidate.clone(),
        }
    }
}

/// Inspect historical records for exactly this ordinary installation view.
/// Missing, conflicting or unverifiable evidence yields the same sanitized
/// unknown assessment. The registry and operation authority are untouched.
pub fn historical_session_end(expected: &InstallationView) -> HistoricalSessionEnd {
    read_history(expected).unwrap_or(HistoricalSessionEnd::Unknown)
}

struct HeldHistoryRecord {
    _file: File,
    read: session_records::RecordRead,
}

impl HeldHistoryRecord {
    fn open(root: &AnchoredDir, name: &str) -> Result<Option<Self>> {
        if root.is_proven_absent(name)? {
            return Ok(None);
        }
        let file = private::open_file(root, name)?;
        let read = terminal::read_exact(root, name, &file)?;
        Ok(Some(Self { _file: file, read }))
    }
}

fn read_history(expected: &InstallationView) -> Result<HistoricalSessionEnd> {
    let play = HeldPlay::open(expected)?;
    let root = &play.installed.root.dir;
    let stages_clear = || -> Result<bool> {
        Ok(root.is_proven_absent(terminal::STAGE)?
            && root.is_proven_absent(acknowledgement::STAGE)?)
    };
    if !stages_clear()? {
        return Ok(HistoricalSessionEnd::Unknown);
    }
    let pending = HeldHistoryRecord::open(root, CLAIM)?;
    let terminal = HeldHistoryRecord::open(root, terminal::RECORD)?;
    let start = HeldHistoryRecord::open(root, acknowledgement::RECORD)?;
    // Retain every present file's private no-write/no-delete hold together
    // with the pinned installation and selection through the final checks.
    play.recheck()?;
    if start.is_none() && !root.is_proven_absent(acknowledgement::RECORD)? {
        return Ok(HistoricalSessionEnd::Unknown);
    }
    Ok(session_records::interpret_history(
        &ClaimEvidence::new(&play, ""),
        pending.as_ref().map(|record| &record.read),
        terminal.as_ref().map(|record| &record.read),
        start.as_ref().map(|record| &record.read),
        stages_clear()?,
    ))
}

struct HeldClaim {
    file: File,
    fingerprint: Fingerprint,
    bytes: Vec<u8>,
}

impl HeldClaim {
    fn prove_absent(play: &HeldPlay) -> Result<()> {
        let root = &play.installed.root.dir;
        if !root.is_proven_absent(CLAIM)?
            || !root.is_proven_absent(terminal::STAGE)?
            || !root.is_proven_absent(terminal::RECORD)?
            || !root.is_proven_absent(acknowledgement::STAGE)?
            || !root.is_proven_absent(acknowledgement::RECORD)?
        {
            return Err("a ZIP Play reservation already exists; preserve its evidence".into());
        }
        Ok(())
    }

    fn create(play: &HeldPlay, reservation: &PlayReservation) -> Result<Self> {
        Self::prove_absent(play)?;
        let root = &play.installed.root.dir;
        let bytes = serde_json::to_vec(&ClaimEvidence::new(play, &reservation.token))?;
        // FILE_CREATE is the cross-process arbitration. No retry, truncate,
        // deletion or reopen-to-own after a collision or partial write.
        let mut file = private::create_exclusive(root, CLAIM)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        file.rewind()?;
        let (fingerprint, readback) = read_open_regular(&file)?;
        if readback != bytes {
            return Err("Play reservation readback changed".into());
        }
        if !root.is_proven_absent(terminal::STAGE)?
            || !root.is_proven_absent(terminal::RECORD)?
            || !root.is_proven_absent(acknowledgement::STAGE)?
            || !root.is_proven_absent(acknowledgement::RECORD)?
        {
            return Err("Play historical evidence appeared during reservation; preserve it".into());
        }
        Ok(Self {
            file,
            fingerprint,
            bytes,
        })
    }

    fn recheck(&self) -> Result<()> {
        (&self.file).rewind()?;
        let (fingerprint, bytes) = read_open_regular(&self.file)?;
        if fingerprint != self.fingerprint || bytes != self.bytes {
            return Err("held Play reservation changed".into());
        }
        Ok(())
    }
}

// These private transitions are dormant until a reviewed native adapter can
// supply continuous Job and process-handle evidence. No observation or phase
// can be constructed by an app/CLI caller or recovered from stored bytes.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Reserved,
    Uncertain,
    Owned,
    NeverStarted,
    Completed,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drain {
    Active,
    Drained,
}

// Only an adapter inside this module can implement this contract. Drained
// requires the original Job and process handles held continuously since
// creation, verified identity/membership, positive exit observations and
// consistent fresh Job accounting. A count or root exit alone is insufficient.
// The sealed native fixture implements this contract only in unit tests.
// No production implementation exists yet.
#[allow(dead_code)]
trait OwnedDrain: Send {
    fn observe(&self) -> Result<Drain>;

    // Active accounting, or an adapter returning success, cannot establish
    // that the exact selected process actually started.
    fn observed_start(&self) -> Result<acknowledgement::StartedProcess> {
        Err("no positive selected process start evidence".into())
    }
}

struct Owner {
    // On owner loss, drop the session before releasing the installation pins.
    session: Option<Box<dyn OwnedDrain>>,
    reservation: PlayReservation,
    play: HeldPlay,
    claim: HeldClaim,
    phase: Phase,
    acknowledgement_attempted: bool,
}

// Internal transitions only. The registry holds its exclusive borrow through
// every check and change; the retained session is kept even on uncertainty.
#[allow(dead_code)]
impl Owner {
    fn recheck(&self) -> Result<()> {
        self.claim.recheck()?;
        self.play.recheck()
    }

    fn consume_unstarted(&mut self) -> Result<()> {
        if self.phase != Phase::Reserved {
            return Err("ZIP Play reservation was already attempted or settled".into());
        }
        // Any failed recheck or ambiguous handoff leaves a permanent blocker.
        self.phase = Phase::Uncertain;
        self.recheck()
    }

    // Explicit refusal while still on the pre-spawn side of the boundary.
    // Once handoff is attempted, even a returned error cannot establish this.
    fn refuse_before_spawn(&mut self) -> CommandResult<()> {
        self.consume_unstarted().map_err(reopen_error)?;
        self.phase = Phase::NeverStarted;
        Ok(())
    }

    fn observe_completion(&mut self) -> CommandResult<Drain> {
        if self.phase != Phase::Owned {
            return Err(CommandError::other(
                "ZIP Play has no unsettled retained process owner",
            ));
        }
        self.phase = Phase::Uncertain;
        self.recheck().map_err(reopen_error)?;
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| CommandError::other("missing held process owner"))?;
        if session.observe().map_err(reopen_error)? == Drain::Active {
            self.phase = Phase::Owned;
            return Ok(Drain::Active);
        }
        // Preliminary drain is never a terminal result. Recheck the same
        // held installation and ask the same retained session again before
        // committing the in-memory transition. Any contradiction stays uncertain.
        self.recheck().map_err(reopen_error)?;
        if session.observe().map_err(reopen_error)? != Drain::Drained {
            return Err(CommandError::other("ZIP Play drain evidence changed"));
        }
        self.recheck().map_err(reopen_error)?;
        self.phase = Phase::Completed;
        Ok(Drain::Drained)
    }
}

impl PlaySessions {
    /// Generated experiments may exercise the reservation independently of
    /// execution. The application must use the qualified request boundary.
    #[cfg(test)]
    pub(crate) fn reserve_play(
        &self,
        expected: &InstallationView,
    ) -> CommandResult<PlayReservation> {
        self.prepare_reservation(expected)
            .and_then(PreparedReservation::commit)
            .map_err(PlayPreflightFailure::into_error)
    }

    // Read-only preflight. Retain the exact selection and registry guard
    // through the decision to create a new claim; never adopt old evidence.
    fn prepare_reservation(
        &self,
        expected: &InstallationView,
    ) -> std::result::Result<PreparedReservation<'_>, PlayPreflightFailure> {
        let play = HeldPlay::open(expected)
            .map_err(|error| PlayPreflightFailure::NotAttempted(reopen_error(error)))?;
        let identity = play.installed.root.dir.identity;
        let root = (identity.volume_serial, identity.file_index);
        let owners = self.owners.try_lock().map_err(|error| {
            let reason = CommandError::other("ZIP Play ownership is busy or uncertain");
            match error {
                TryLockError::WouldBlock => PlayPreflightFailure::NotAttempted(reason),
                TryLockError::Poisoned(_) => PlayPreflightFailure::Ambiguous(reason),
            }
        })?;
        if owners.contains_key(&root) {
            return Err(PlayPreflightFailure::Ambiguous(CommandError::other(
                "this installation already has a Play owner",
            )));
        }
        HeldClaim::prove_absent(&play).map_err(reservation_uncertain)?;
        Ok(PreparedReservation { play, owners, root })
    }

    /// Check reference identity against this live host only. This says
    /// nothing about process state, a completed launch, or archive authority.
    pub fn retains(&self, reservation: &PlayReservation) -> CommandResult<bool> {
        let owners = self
            .owners
            .try_lock()
            .map_err(|_| CommandError::other("ZIP Play ownership is busy or uncertain"))?;
        Ok(owners
            .get(&reservation.root)
            .is_some_and(|owner| owner.reservation == *reservation))
    }
}

struct PreparedReservation<'a> {
    play: HeldPlay,
    owners: MutexGuard<'a, BTreeMap<RootKey, Owner>>,
    root: RootKey,
}

fn reservation_uncertain(error: Box<dyn std::error::Error>) -> PlayPreflightFailure {
    PlayPreflightFailure::Ambiguous(CommandError::other(format!(
        "ZIP Play reservation refused or uncertain; preserve any evidence: {error}"
    )))
}

impl PreparedReservation<'_> {
    fn commit(self) -> std::result::Result<PlayReservation, PlayPreflightFailure> {
        let Self {
            play,
            mut owners,
            root,
        } = self;
        play.recheck()
            .map_err(|error| PlayPreflightFailure::NotAttempted(reopen_error(error)))?;
        let reservation = PlayReservation {
            root,
            token: Ulid::new().to_string(),
        };
        // From this call onward even a returned error may leave a persistent
        // claim. Never turn it into a definite pre-reservation refusal.
        let claim = HeldClaim::create(&play, &reservation).map_err(reservation_uncertain)?;
        // A later failure preserves the denial witness. No native handoff
        // may be attempted without the exact held evidence.
        claim
            .recheck()
            .and_then(|()| play.recheck())
            .map_err(|error| {
                PlayPreflightFailure::Ambiguous(CommandError::other(format!(
                    "ZIP Play reservation uncertain; preserve its evidence: {error}"
                )))
            })?;
        owners.insert(
            root,
            Owner {
                reservation: reservation.clone(),
                play,
                claim,
                phase: Phase::Reserved,
                acknowledgement_attempted: false,
                session: None,
            },
        );
        Ok(reservation)
    }
}

// Keep the private transition gate bound to the original live registry and
// exact generation. No lookup by path, witness token parsing or owner adoption.
impl PlaySessions {
    #[allow(dead_code)]
    fn with_owner<T>(
        &self,
        reservation: &PlayReservation,
        action: impl FnOnce(&mut Owner) -> CommandResult<T>,
    ) -> CommandResult<T> {
        let mut owners = self
            .owners
            .try_lock()
            .map_err(|_| CommandError::other("ZIP Play ownership is busy or uncertain"))?;
        let owner = owners
            .get_mut(&reservation.root)
            .filter(|owner| owner.reservation == *reservation)
            .ok_or_else(|| CommandError::other("ZIP Play reservation is stale or owner lost"))?;
        action(owner)
    }
}

// Only generated tests can attach a session. Normal builds have no handoff,
// completion entrypoint or repeat permission, even for terminal phases.
#[cfg(test)]
impl PlaySessions {
    fn handoff_fixture(
        &self,
        reservation: &PlayReservation,
        handoff: impl FnOnce(&HeldPlay) -> CommandResult<Box<dyn OwnedDrain>>,
    ) -> CommandResult<()> {
        // Preserve the original error from the recording adapter. It may have
        // attempted creation before failing, so the owner remains uncertain.
        self.with_owner(reservation, |owner| {
            owner.consume_unstarted().map_err(reopen_error)?;
            owner.session = Some(handoff(&owner.play)?);
            owner.phase = Phase::Owned;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
