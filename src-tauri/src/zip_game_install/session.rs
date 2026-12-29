//! Reservation prerequisite for a future managed ordinary ZIP Play.
//!
//! The desktop owner outlives a request and holds its receipt, selection,
//! image, and a create-only denial witness. There is no native execution or
//! terminal-session adapter here. Even a released handle never makes an
//! existing witness eligible for another reservation.

use std::collections::{btree_map::Entry, BTreeMap};
use std::fs::File;
use std::io::{Seek as _, Write as _};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use ulid::Ulid;

use crate::command_error::{CommandError, CommandResult};

use super::receipt::{Candidate, HeldSelection, Installed, Pinned};
use super::windows_files::{read_open_regular, FileIdentity, Fingerprint};
use super::{private, reopen_error, InstallationView, Result};

const CLAIM: &str = "zip-play-pending-v1.json";
type RootKey = (u32, u64);

/// Opaque reference to an exact reservation, never a launch result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayReservation {
    root: RootKey,
    token: String,
}

/// One long-lived host owns this registry independently of request lifetime.
/// Native exclusion and a durable denial witness also block other registries.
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

#[derive(Serialize)]
struct ClaimEvidence<'a> {
    version: u32,
    token: &'a str,
    parent: FileIdentity,
    root: FileIdentity,
    content: FileIdentity,
    receipt: &'a Fingerprint,
    selection: Option<&'a Fingerprint>,
    candidate: &'a Candidate,
}

struct HeldClaim {
    file: File,
    fingerprint: Fingerprint,
    bytes: Vec<u8>,
}

impl HeldClaim {
    fn create(play: &HeldPlay, reservation: &PlayReservation) -> Result<Self> {
        let root = &play.installed.root.dir;
        if !root.is_proven_absent(CLAIM)? {
            return Err("a ZIP Play reservation already exists; preserve its evidence".into());
        }
        let record = &play.installed.record;
        let bytes = serde_json::to_vec(&ClaimEvidence {
            version: 1,
            token: &reservation.token,
            parent: record.parent,
            root: record.root,
            content: record.content,
            receipt: &play.view.receipt,
            selection: play.view.selection.as_ref(),
            candidate: &play.pinned.candidate,
        })?;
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

struct Owner {
    reservation: PlayReservation,
    _play: HeldPlay,
    _claim: HeldClaim,
    #[cfg(test)]
    fixture: FixtureHandoff,
}

impl PlaySessions {
    /// Explicit Rust-owned reservation on an already displayed, verified
    /// selection. Install, choose, and reopen never call this. It intentionally
    /// stops before execution. The returned reference cannot end or take over
    /// a session, and does not carry a path or a launch callback.
    pub fn reserve_play(&self, expected: &InstallationView) -> CommandResult<PlayReservation> {
        let play = HeldPlay::open(expected).map_err(reopen_error)?;
        let identity = play.installed.root.dir.identity;
        let root = (identity.volume_serial, identity.file_index);
        let mut owners = self
            .owners
            .try_lock()
            .map_err(|_| CommandError::other("ZIP Play ownership is busy or uncertain"))?;
        let entry = match owners.entry(root) {
            Entry::Occupied(_) => {
                return Err(CommandError::other(
                    "this installation already has a Play owner",
                ));
            }
            Entry::Vacant(entry) => entry,
        };
        play.recheck().map_err(reopen_error)?;
        let reservation = PlayReservation {
            root,
            token: Ulid::new().to_string(),
        };
        let claim = HeldClaim::create(&play, &reservation).map_err(|error| {
            CommandError::other(format!("ZIP Play reservation refused: {error}"))
        })?;
        // A later failure preserves the denial witness. No native handoff
        // may be attempted without the exact held evidence.
        claim
            .recheck()
            .and_then(|()| play.recheck())
            .map_err(|error| {
                CommandError::other(format!(
                    "ZIP Play reservation uncertain; preserve its evidence: {error}"
                ))
            })?;
        entry.insert(Owner {
            reservation: reservation.clone(),
            _play: play,
            _claim: claim,
            #[cfg(test)]
            fixture: FixtureHandoff::default(),
        });
        Ok(reservation)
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

// A recording adapter for generated tests only. The production library has
// no caller-supplied handoff, execution or completion surface. In particular a
// successful fake callback cannot make an installation idle or release it.
#[cfg(test)]
#[derive(Default)]
struct FixtureHandoff {
    attempted: bool,
    _retained: Option<Arc<()>>,
}

#[cfg(test)]
impl PlaySessions {
    fn handoff_fixture(
        &self,
        reservation: &PlayReservation,
        handoff: impl FnOnce(&HeldPlay) -> CommandResult<Arc<()>>,
    ) -> CommandResult<()> {
        let mut owners = self
            .owners
            .try_lock()
            .map_err(|_| CommandError::other("ZIP Play ownership is busy or uncertain"))?;
        let owner = owners
            .get_mut(&reservation.root)
            .filter(|owner| owner.reservation == *reservation && !owner.fixture.attempted)
            .ok_or_else(|| {
                CommandError::other("ZIP Play reservation is stale or already attempted")
            })?;
        owner.fixture.attempted = true;
        owner._claim.recheck().map_err(reopen_error)?;
        owner._play.recheck().map_err(reopen_error)?;
        owner.fixture._retained = Some(handoff(&owner._play)?);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
