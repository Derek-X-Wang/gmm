//! Synthetic model of the Windows installation lock, launch reservation and
//! archive completion point. Included only by the standalone integration test.
//! All identities and fingerprints are generated evidence.

use std::collections::{btree_map::Entry, BTreeMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Identity(pub u64, pub u128); // volume and file ID, independent of spelling

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fingerprint(pub Identity, pub [u8; 32]);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub program: &'static str,
    pub ancestors: Vec<Identity>,
    pub image: Fingerprint,
}

/// Evidence from Installed::open and prepare_play, under the same lock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    pub root: Identity,
    pub parent: Identity,
    pub content: Identity,
    pub receipt: Fingerprint,
    pub selection: Selection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Revision {
    root: Identity,
    generation: u64,
}

/// The reservation token is fresh even when the same instance plays again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    revision: Revision,
    instance: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Process {
    pub handle: u64,
    pub created_at: u64,
    pub image: Fingerprint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Job {
    pub root: Process,
    pub handle: u64,
    pub private_from_creation: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootState {
    Running,
    ExitedCleanly,
    Crashed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accounting {
    pub job: Job,
    pub root: RootState,
    pub active_members: u32,
    pub known_live_helpers: u32,
    pub fresh: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    UnknownOrExternalWriter,
    QueryFailed,
    OwnerLost,
    Crash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Save {
    ConfirmedNone,
    Inside(&'static str, Identity),
    PrivateSibling(&'static str, Identity),
    UnknownOrOutsideInstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    GameAndSave,
    SaveOnly,
}

/// Generated evidence of source identities, inventory and bytes. The writer
/// contract must be positively established; an empty job cannot provide it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Live {
    pub installation: Installation,
    pub original: Fingerprint,
    pub inventory: [u8; 32],
    pub save: Save,
    pub cooperating_writers: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct OperationId(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    operation: OperationId,
    owner: Owner,
    live: Live,
    mode: Mode,
    archive: Fingerprint,
}

/// Equality of the entire synthetic pending value stands for exact byte and
/// fingerprint readback. Completion binds that value, including its ID.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Receipt {
    pending: Pending,
    completion: Option<Pending>,
}

#[derive(Debug)]
struct Preparation {
    owner: Owner,
    job: Job,
    operation: OperationId,
    capture: Live,
    mode: Mode,
}

#[derive(Debug)]
enum State {
    Ready,
    Pending(Owner),
    Running(Owner, Job, RootState),
    Idle(Owner, Job),
    Archiving(Box<Preparation>),
    Unverified,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    BusyOrUnverified,
    Stale,
    EvidenceChanged,
    InvalidScope,
    Exhausted,
}

type Result<T> = std::result::Result<T, Refused>;

/// Shared serialized namespace keyed by physical root identity. Every
/// cooperating caller borrows its authority exclusively from this registry.
#[derive(Default)]
pub struct Model {
    installations: BTreeMap<Identity, Authority>,
}

impl Model {
    /// Only a generated newly created fixture with continuous ownership and
    /// no launch history can register. Reopening a root uses authority().
    pub fn register_fresh(&mut self, installation: Installation) -> Result<()> {
        match self.installations.entry(installation.root) {
            Entry::Occupied(_) => Err(Refused::BusyOrUnverified),
            Entry::Vacant(entry) => {
                entry.insert(Authority {
                    installation,
                    generation: 0,
                    next_operation: 0,
                    state: State::Ready,
                    receipts: BTreeMap::new(),
                });
                Ok(())
            }
        }
    }

    pub fn authority(&mut self, root: Identity) -> Result<&mut Authority> {
        self.installations
            .get_mut(&root)
            .ok_or(Refused::BusyOrUnverified)
    }
}

pub struct Authority {
    installation: Installation,
    generation: u64,
    next_operation: u64,
    state: State,
    receipts: BTreeMap<OperationId, Receipt>,
}

impl Authority {
    pub fn revision(&self) -> Revision {
        Revision {
            root: self.installation.root,
            generation: self.generation,
        }
    }

    /// Only the matching, continuously owned drain may lend its generation.
    /// The native test refreshes accounting before each call and holds the
    /// authority exclusively throughout the checked archive operation.
    #[cfg(windows)]
    pub fn idle_generation(&self, owner: Owner) -> Result<u64> {
        match self.state {
            State::Idle(current, _) if current == owner => Ok(current.revision.generation),
            _ => Err(Refused::BusyOrUnverified),
        }
    }

    fn advance(&mut self) -> Result<Revision> {
        self.generation = self.generation.checked_add(1).ok_or_else(|| {
            self.state = State::Unverified;
            Refused::Exhausted
        })?;
        Ok(self.revision())
    }

    fn available_to(&self, instance: u64) -> Result<()> {
        match self.state {
            State::Ready => Ok(()),
            State::Idle(owner, _) if owner.instance == instance => Ok(()),
            _ => Err(Refused::BusyOrUnverified),
        }
    }

    /// Serialize selection and installation changes, including a change back
    /// to identical evidence. Asynchronous callbacks carry their old revision.
    pub fn reselect(
        &mut self,
        expected: Revision,
        instance: u64,
        installation: Installation,
    ) -> Result<Revision> {
        if expected != self.revision() || installation.root != expected.root {
            return Err(Refused::Stale);
        }
        self.available_to(instance)?;
        let revision = self.advance()?;
        self.installation = installation;
        self.state = State::Ready;
        Ok(revision)
    }

    /// Model begin_session_launch: reserve before any possible process start.
    pub fn reserve_play(
        &mut self,
        expected: Revision,
        instance: u64,
        pinned: &Installation,
        cooperating_writers: bool,
    ) -> Result<Owner> {
        if expected != self.revision() {
            return Err(Refused::Stale);
        }
        self.available_to(instance)?;
        if *pinned != self.installation || !cooperating_writers {
            self.state = State::Unverified;
            return Err(Refused::EvidenceChanged);
        }
        let owner = Owner {
            revision: self.advance()?,
            instance,
        };
        self.state = State::Pending(owner);
        Ok(owner)
    }

    pub fn started(&mut self, owner: Owner, job: Job) -> Result<()> {
        if !matches!(self.state, State::Pending(current) if current == owner) {
            return Err(Refused::Stale);
        }
        if !job.private_from_creation
            || job.handle == 0
            || job.root.handle == 0
            || job.root.created_at == 0
            || job.root.image != self.installation.selection.image
        {
            self.state = State::Unverified;
            return Err(Refused::EvidenceChanged);
        }
        self.state = State::Running(owner, job, RootState::Running);
        Ok(())
    }

    /// The retained process handle, creation identity and private job must
    /// match. Fresh active-member accounting includes any surviving helpers.
    pub fn account(&mut self, owner: Owner, accounting: Accounting) -> Result<()> {
        let (current, job, previous_root, already_drained) = match &self.state {
            State::Running(current, job, root) => (*current, *job, *root, false),
            State::Idle(current, job) => (*current, *job, RootState::ExitedCleanly, true),
            State::Archiving(preparation) => (
                preparation.owner,
                preparation.job,
                RootState::ExitedCleanly,
                true,
            ),
            _ => return Err(Refused::Stale),
        };
        if current != owner {
            return Err(Refused::Stale);
        }
        let drained = accounting.root == RootState::ExitedCleanly && accounting.active_members == 0;
        if accounting.job != job
            || !accounting.fresh
            || accounting.root == RootState::Crashed
            || (already_drained && !drained)
            || accounting.known_live_helpers > accounting.active_members
            || (accounting.root == RootState::Running
                && (previous_root == RootState::ExitedCleanly
                    || accounting.known_live_helpers >= accounting.active_members))
        {
            self.state = State::Unverified;
            return Err(Refused::EvidenceChanged);
        }
        if !already_drained {
            self.state = if drained {
                State::Idle(owner, job)
            } else {
                State::Running(owner, job, accounting.root)
            };
        }
        Ok(())
    }

    /// Loss of the lock, tracking or writer contract invalidates the entire
    /// in-memory history. Stale notifications are inert.
    pub fn lose(&mut self, owner: Owner, _reason: Loss) -> Result<()> {
        let current = match &self.state {
            State::Pending(current) | State::Running(current, _, _) | State::Idle(current, _) => {
                *current
            }
            State::Archiving(operation) => operation.owner,
            _ => return Err(Refused::Stale),
        };
        if current != owner {
            return Err(Refused::Stale);
        }
        self.state = State::Unverified;
        Ok(())
    }

    /// Fence may lend Session::Idle(g) only to this owner. The archival
    /// reservation excludes Play and selection for the entire operation.
    pub fn begin_archive(&mut self, owner: Owner, live: Live, mode: Mode) -> Result<OperationId> {
        let State::Idle(current, job) = self.state else {
            return Err(Refused::BusyOrUnverified);
        };
        if current != owner {
            return Err(Refused::BusyOrUnverified);
        }
        if live.installation != self.installation || !live.cooperating_writers {
            self.state = State::Unverified;
            return Err(Refused::EvidenceChanged);
        }
        if matches!(live.save, Save::UnknownOrOutsideInstall)
            || (mode == Mode::SaveOnly && live.save == Save::ConfirmedNone)
        {
            return Err(Refused::InvalidScope);
        }
        self.next_operation = self.next_operation.checked_add(1).ok_or_else(|| {
            self.state = State::Unverified;
            Refused::Exhausted
        })?;
        let operation = OperationId(self.next_operation);
        self.state = State::Archiving(Box::new(Preparation {
            owner,
            job,
            operation,
            capture: live,
            mode,
        }));
        Ok(operation)
    }

    fn preparation(&self, owner: Owner, operation: OperationId) -> Result<&Preparation> {
        match &self.state {
            State::Archiving(preparation)
                if preparation.owner == owner && preparation.operation == operation =>
            {
                Ok(preparation)
            }
            _ => Err(Refused::Stale),
        }
    }

    /// Record pending only after the stage matches the held published archive
    /// and a fresh live observation still matches the capture.
    pub fn record_pending(
        &mut self,
        owner: Owner,
        operation: OperationId,
        live: &Live,
        stage: Fingerprint,
        published: Fingerprint,
    ) -> Result<Pending> {
        let preparation = self.preparation(owner, operation)?;
        if self.receipts.contains_key(&operation) {
            return Err(Refused::Stale);
        }
        if preparation.capture != *live || stage != published {
            self.state = State::Unverified;
            return Err(Refused::EvidenceChanged);
        }
        let pending = Pending {
            operation,
            owner,
            live: live.clone(),
            mode: preparation.mode,
            archive: published,
        };
        self.receipts.insert(
            operation,
            Receipt {
                pending: pending.clone(),
                completion: None,
            },
        );
        Ok(pending)
    }

    /// Model the final checks inside Operation::record_verified, followed by
    /// the sole completion commit under the same exclusive ownership.
    /// A failed check leaves the pending observation in history and cannot
    /// be retried as the same operation.
    pub fn finish_archive(
        &mut self,
        owner: Owner,
        operation: OperationId,
        readback: &Pending,
        live: &Live,
        held_archive: Fingerprint,
        final_accounting: Accounting,
    ) -> Result<()> {
        let preparation = self.preparation(owner, operation)?;
        let job = preparation.job;
        let valid = self.receipts.get(&operation).is_some_and(|receipt| {
            receipt.completion.is_none()
                && receipt.pending == *readback
                && readback.owner == owner
                && readback.operation == operation
                && readback.live == *live
                && preparation.capture == *live
                && readback.archive == held_archive
        });
        if !valid {
            self.state = State::Unverified;
            return Err(Refused::EvidenceChanged);
        }
        self.account(owner, final_accounting)?;
        let receipt = self.receipts.get_mut(&operation).expect("checked pending");
        receipt.completion = Some(readback.clone());
        self.state = State::Idle(owner, job);
        Ok(())
    }

    /// History is never a session fence or deletion permission. Legacy v1
    /// has no completion entry in this model.
    pub fn history(&self, operation: OperationId) -> Option<(&Pending, bool)> {
        self.receipts.get(&operation).map(|receipt| {
            (
                &receipt.pending,
                receipt.completion.as_ref() == Some(&receipt.pending),
            )
        })
    }
}
