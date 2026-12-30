//! Sealed composition for the generated native fixture only. The fixture owns
//! every cooperating writer, including its private sibling save tree. No
//! ordinary install has a provider for those facts yet.

use super::*;
use std::io::Seek as _;
use std::path::PathBuf;

pub enum SaveKnowledge<'a> {
    Unknown,
    // Trusted knowledge from the closed fixture that created every save.
    // It is not a disk scan or an inference from an absent directory.
    ConfirmedNone,
    // Known generated placement, including the private external sibling.
    // Its selection alone supplies no writer evidence.
    Selected(&'a str),
}

// Scope evidence for this test-only composition. The drained fixture has
// no other writer roles. The coordinated fixture additionally checks its
// original scope lease, bound to the exact installation, save and generation.
// Neither path snapshots nor read-sharing handles establish this premise:
// all possible creation, stream and mapped writes must be accounted for by
// the closed fixture. Ordinary installations have no such provider.
type WriterObservation<'a> = dyn FnMut(&Current) -> Result<()> + 'a;

pub enum WriterScope<'a> {
    Unverified,
    DrainedGenerated,
    CoordinatedGenerated(&'a mut WriterObservation<'a>),
}

impl WriterScope<'_> {
    fn verify(&mut self, current: &Current) -> Result<()> {
        match self {
            Self::Unverified => Err("save writer scope is unverified".into()),
            Self::DrainedGenerated => Ok(()),
            Self::CoordinatedGenerated(observe) => observe(current),
        }
    }
}

pub struct Request<'a> {
    pub installation: &'a Path,
    pub destination: &'a Path,
    pub mode: Mode,
    pub save: SaveKnowledge<'a>,
}

pub struct Review<'a> {
    pub installation: &'a Path,
    pub destination: &'a Path,
    pub mode: Mode,
    pub current: &'a Current,
    pub installation_receipt: &'a Fingerprint,
    pub destination_directory: FileIdentity,
}

/// A display-only notification from this exact completed invocation. The
/// synthetic consumer has no installation mutation or removal operation.
#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedBackup {
    pub destination: PathBuf,
    pub mode: Mode,
    pub save: Save,
    pub operation: Ulid,
    pub archive: Fingerprint,
}

/// A read-only description of the exact completed artifact. This is wire
/// evidence, never a session credential. Only the still-held Operation can
/// compare it to the writer's capture and reach the synthetic notification.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactEvidence {
    record: PendingReceipt,
    pending: Fingerprint,
    completion: Fingerprint,
}

impl ArtifactEvidence {
    fn operation(&self) -> Result<Ulid> {
        Ok(Ulid::from_string(&self.record.operation)?)
    }
}

fn publish(mut publication: PendingPublication, output: &AnchoredDir) -> Result<ArtifactEvidence> {
    publication._pending.rewind()?;
    publication.stage.rewind()?;
    let (pending, bytes) = read_open_regular(&publication._pending)?;
    let record: PendingReceipt = serde_json::from_slice(&bytes)?;
    Ulid::from_string(&record.operation)?;
    let (completion, _) = read_open_regular(&publication.stage)?;
    publication.publish(output)?;
    Ok(ArtifactEvidence {
        record,
        pending,
        completion,
    })
}

fn reopen_pair(
    output: &AnchoredDir,
    name: &str,
    operation: Ulid,
) -> Result<completed_archive::Completed> {
    let (record, pending, pending_file) =
        completed_archive::pending(output, operation)?.ok_or("missing version-2 preparation")?;
    let (completion, completion_file) =
        completed_archive::completed(output, operation, &record, &pending)?;
    if record.output != output.identity || record.archive_name != name {
        return Err("completion names a different archive or directory".into());
    }
    Ok(completed_archive::Completed {
        record,
        operation,
        pending,
        completion,
        _pins: (pending_file, completion_file),
    })
}

/// The separate inert reader enters here with the explicit final path and
/// operation ID. It opens its own directory, receipt and ZIP handles. The
/// portable reader checks the complete manifest and payload; the returned
/// fingerprints bind those exact bytes and the historical completion pair.
pub fn reopen_artifact(destination: &Path, operation: Ulid) -> Result<ArtifactEvidence> {
    let (directory, name) = split(destination)?;
    let destination = crate::flow::picker_locations::open_directory(directory)?;
    let output = &destination.dir;
    private::verify(output)?;
    let item = reopen_pair(output, name, operation)?;
    let (_file, _bytes, _verified) = completed_archive::verified_archive(output, &item)?;
    Ok(ArtifactEvidence {
        record: item.record,
        pending: item.pending,
        completion: item.completion,
    })
}

/// Cancellation returns normally without notifying. Only the notification
/// represents verified completion; a successful review is merely consent.
pub fn prepare(
    request: Request<'_>,
    observe: impl FnMut(&Path) -> Result<u64>,
    confirm: impl FnOnce(&Review<'_>) -> Result<bool>,
    checkpoint: impl FnMut(Checkpoint, &str) -> Result<()>,
    notify: impl FnOnce(VerifiedBackup),
) -> Result<()> {
    prepare_inner(
        request,
        observe,
        confirm,
        checkpoint,
        None,
        WriterScope::DrainedGenerated,
        notify,
    )
}

type IndependentReader<'a> = dyn FnMut(&Path, Ulid) -> Result<ArtifactEvidence> + 'a;

/// An explicit skip performs no capture or publication and cannot notify.
/// The fixture supplies the separately launched, fixed reader. Its reply
/// must be bound to that launch before returning it to this operation.
pub fn prepare_independent(
    request: Option<Request<'_>>,
    observe: impl FnMut(&Path) -> Result<u64>,
    confirm: impl FnOnce(&Review<'_>) -> Result<bool>,
    checkpoint: impl FnMut(Checkpoint, &str) -> Result<()>,
    mut verify: impl FnMut(&Path, Ulid) -> Result<ArtifactEvidence>,
    writers: WriterScope<'_>,
    notify: impl FnOnce(VerifiedBackup),
) -> Result<()> {
    let Some(request) = request else {
        return Ok(());
    };
    prepare_inner(
        request,
        observe,
        confirm,
        checkpoint,
        Some(&mut verify),
        writers,
        notify,
    )
}

fn prepare_inner(
    request: Request<'_>,
    mut observe: impl FnMut(&Path) -> Result<u64>,
    confirm: impl FnOnce(&Review<'_>) -> Result<bool>,
    checkpoint: impl FnMut(Checkpoint, &str) -> Result<()>,
    verify: Option<&mut IndependentReader<'_>>,
    mut writers: WriterScope<'_>,
    notify: impl FnOnce(VerifiedBackup),
) -> Result<()> {
    let scope = match request.save {
        SaveKnowledge::Unknown => return Err("save location is unknown".into()),
        SaveKnowledge::ConfirmedNone => Scope::None,
        SaveKnowledge::Selected(path) => Scope::Selected(path),
    };
    let fence = Fence::Observed(std::cell::RefCell::new(&mut observe));
    let install = Installed::open(request.installation)?;
    let initial = current(&install, request.installation, scope, &fence)?;
    writers.verify(&initial)?;
    let (directory, name) = split(request.destination)?;
    let destination = crate::flow::picker_locations::open_directory(directory)?;
    let output = &destination.dir;
    // Only a separate generated private directory is supported here. Its
    // exact path and all ancestors remain held through the notification.
    private::verify(output)?;
    if destination.is_or_is_below(install.root.dir.identity)
        || install.root.is_or_is_below(output.identity)
    {
        return Err("backup directory overlaps installation".into());
    }
    let guard = Operation::begin_at(
        &install.root.dir,
        Layout::Installation,
        initial.clone(),
        Some(request.mode),
        name,
        Some(output),
    )?;
    let preparation = Preparation {
        path: request.installation,
        mode: request.mode,
        name,
        scope,
        fence: &fence,
        install: &install,
        initial: &initial,
        output,
    };
    if !confirm(&Review {
        installation: request.installation,
        destination: request.destination,
        mode: request.mode,
        current: &initial,
        installation_receipt: &install.receipt,
        destination_directory: output.identity,
    })? {
        return Ok(());
    }
    // The review is tied to the capture made before the callback, including
    // live bytes and identities. Consent alone can never renew that capture.
    guard.recheck(preparation.current()?)?;
    let checkpoint = std::cell::RefCell::new(checkpoint);
    let archive_checkpoint = |phase, name: &str| checkpoint.borrow_mut()(phase, name);
    let finish = |guard: &Operation<'_>, expected: ArtifactEvidence| -> Result<()> {
        let operation = expected.operation()?;
        let item = reopen_pair(output, name, operation)?;
        if item.record != expected.record
            || item.pending != expected.pending
            || item.completion != expected.completion
        {
            return Err("published completion differs from this preparation".into());
        }
        // The archive writer has closed. The guard independently reopened
        // and verified the actual final name before committing; reopen again
        // against the exact completed pair and retain all pins through notice.
        let (_file, bytes, _verified) = completed_archive::verified_archive(output, &item)?;
        guard.with_completed_live(preparation.current()?, &item.record.archive, &bytes, || {
            let notice = VerifiedBackup {
                destination: request.destination.to_owned(),
                mode: item.record.mode,
                save: item.record.save.clone(),
                operation,
                archive: item.record.archive.clone(),
            };
            // All independent reads are complete; the exact artifact and
            // live file pins remain held through this boundary and sink.
            checkpoint.borrow_mut()(
                Checkpoint::BeforeNotice,
                &format!("complete-{operation}.json"),
            )?;
            if confirmed_save(&install.root.dir, scope)? != initial.save {
                return Err("save scope changed before notification".into());
            }
            // The fixture's original writer lease (if applicable) and
            // session owner must still be held. No further reads or
            // callbacks intervene between the last owner query and notice.
            writers.verify(&initial)?;
            if fence.session(request.installation)? != initial.session {
                return Err("session changed before notification".into());
            }
            notify(notice);
            Ok(())
        })
    };
    if let Some(verify) = verify {
        preparation.run_then(
            guard,
            archive_checkpoint,
            |publication, _| publish(publication, output),
            |guard, expected| {
                // The archive, pending and completion handles from writing
                // are all closed here. The installation owner, fence and
                // original captured operation remain local and continuous.
                let reply = verify(request.destination, expected.operation()?)?;
                if reply != expected {
                    return Err("independent reply differs from this preparation".into());
                }
                // Reopen once more in the parent to close the gap after the
                // reader exited; keep these pins through the fresh fence check.
                finish(guard, expected)
            },
        )
    } else {
        preparation.run(guard, archive_checkpoint, |publication, guard| {
            finish(guard, publish(publication, output)?)
        })
    }
}
