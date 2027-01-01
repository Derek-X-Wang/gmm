use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::instance_lock::InstanceLockError;

/// Stable classification for failures shown after an operation has already
/// failed closed. Surfaces use this to choose an honest repair path without
/// parsing user-facing error text.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SurfaceFailureKind {
    InvalidActiveVariant,
    AlreadyRunning,
    UnsupportedPlatform,
    ZipSourceUnavailable,
    ZipArchiveRejected,
    /// The ZIP source exceeded the read budget. The CLI presents this as an
    /// archive rejection with a size-specific remedy.
    ZipArchiveTooLarge,
    ZipSourceChanged,
    ZipParentRejected,
    ZipDestinationOccupied,
    /// The destination volume lacks the required free space, could not be
    /// measured, or filled up while staging. Nothing was published.
    ZipSpaceUnavailable,
    ZipPlanChanged,
    ZipInstallUncertain,
    ZipInstallationPathRejected,
    ZipInstallationMissing,
    ZipInstallationUnavailable,
    ZipInstallationUnsupported,
    ZipReceiptMissing,
    ZipReceiptMalformed,
    ZipReceiptStale,
    ZipReceiptUnreadable,
    ZipSelectionOccupied,
    ZipSelectionUncertain,
    Other,
}

/// The one sentence that points a stuck user at the Importer Origin
/// control, written down once.
///
/// #127 removed "choose one in Settings" from these messages because no
/// such control existed — a message that sends a user somewhere they
/// cannot go is worse than one that admits GMM cannot proceed. #109
/// built the control, so the copy can name it again; keeping it in a
/// single constant is what stops the two halves drifting apart a second
/// time, and gives the test that guards this something concrete to
/// assert against.
pub const SET_AN_ORIGIN_HINT: &str =
    "Set one under Model Importer → Importer Origin, or switch the game to a \
     package you choose yourself.";

pub const DUPLICATE_RESOLUTION_CHANGED_PREFIX: &str =
    "GMM could not resolve these duplicate Mod records because the report is no longer current:";
pub const DUPLICATE_RESOLUTION_REVIEW_AGAIN: &str =
    "Refresh the Library audit and review every record again.";
pub const DUPLICATE_RESOLUTION_REINSTALL_PREFIX: &str =
    "GMM cannot discard the duplicate Mod while it has an unfinished update.";
pub const DUPLICATE_RESOLUTION_REINSTALL_GUIDANCE: &str =
    "Let that update settle first; if the Mod shows a recovery warning, use Retry recovery, then review the duplicate records again. No Mod record, Variant, Junction, or Library byte was changed.";
pub const DUPLICATE_RESOLUTION_INSTALL_PATH_PREFIX: &str =
    "GMM cannot discard the enabled duplicate Mod because its game install path is not set, so GMM cannot locate its deployment Junction.";
pub const DUPLICATE_RESOLUTION_INSTALL_PATH_GUIDANCE: &str =
    "Set the game install path, then review the duplicate records again.";
pub const DUPLICATE_RESOLUTION_JUNCTION_CONFLICT_PREFIX: &str =
    "GMM cannot discard the duplicate Mod because its deployment path is not a Junction into that Mod's Library directory.";
pub const DUPLICATE_RESOLUTION_JUNCTION_CONFLICT_GUIDANCE: &str =
    "GMM left every duplicate record intact.";
pub const DUPLICATE_RESOLUTION_JUNCTION_STILL_PRESENT_PREFIX: &str =
    "GMM tried to withdraw the duplicate Mod's deployment Junction, but the path is still present.";
pub const DUPLICATE_RESOLUTION_JUNCTION_STILL_PRESENT_GUIDANCE: &str =
    "GMM left every duplicate record intact.";
pub const DUPLICATE_RESOLUTION_JUNCTION_SURVIVOR_PREFIX: &str =
    "GMM cannot discard the duplicate Mod because its deployment path is also claimed by a surviving Mod.";
pub const DUPLICATE_RESOLUTION_JUNCTION_SURVIVOR_GUIDANCE: &str =
    "GMM left every duplicate record and Junction intact.";

#[derive(Debug, Error)]
pub enum Error {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),

    #[error("io error at {path:?}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error(transparent)]
    InstanceLock(#[from] InstanceLockError),

    #[error("Enter a name for the preset.")]
    InvalidPresetName,

    #[error(
        "This preset is no longer available for this Game. Refresh the preset list and try again."
    )]
    PresetNotFound,

    #[error("{0}")]
    PresetPreviewRefused(String),

    #[error("Set this Game's install path and make sure its Mods directory exists before applying a preset.")]
    PresetGamePathMissing,

    #[error("This Game's Mods location exists but is not a directory. Choose a Game install path with a Mods directory before applying a preset.")]
    PresetModsPathNotDirectory,

    #[error("Preset name \"{name}\" is already taken. Choose another name.")]
    PresetNameTaken { name: String },

    #[error("invalid game code: {0}")]
    InvalidGameCode(String),

    #[error(
        "The path {path:?} does not contain {game}. Select the directory containing {expected} and its game data directory."
    )]
    InvalidGameInstallPath {
        path: PathBuf,
        game: &'static str,
        expected: String,
    },

    #[error("Cannot finish changing the game installation at {path:?}: {reason}")]
    GameInstallPathChange { path: PathBuf, reason: String },

    #[error("invalid mod source: {0}")]
    InvalidSource(String),

    #[error(
        "Mod \"{mod_name}\" has an invalid active Variant selection. Select a valid Variant for this Mod, or reinstall it."
    )]
    InvalidActiveVariant {
        mod_id: String,
        mod_name: String,
        variant_id: String,
    },

    #[error("zip error at {path:?}: {message}")]
    Zip { path: PathBuf, message: String },

    #[error(
        "zip entry escapes the import target (zip-slip): {0}. Aborted before any files were written."
    )]
    ZipSlip(String),

    #[error(
        "archive declares {actual} bytes uncompressed, but the import limit is {cap} bytes. \
         Raise the limit in settings if you trust this archive."
    )]
    ZipSizeCap { cap: u64, actual: u64 },

    #[error(
        "archive contains {actual} entries, but the import limit is {cap}. \
         Raise the limit in settings if you trust this archive."
    )]
    ZipEntryCap { cap: u32, actual: usize },

    #[error("zip entry {name:?} is unsafe: {reason}. Aborted before any files were written.")]
    ZipUnsafeEntry { name: String, reason: &'static str },

    #[error("{0}")]
    PathInspectionTask(String),

    #[error("diagnostics error: {0}")]
    Diagnostics(String),

    #[error(
        "the path {path:?} is on a {format} volume, but GMM junctions require NTFS. \
         Move the Library or the game install to an NTFS drive, or convert the volume."
    )]
    NonNtfsVolume { path: PathBuf, format: String },

    #[error("importer install error: {0}")]
    Importer(String),

    /// The archive does not have the shape of a Model Importer package.
    ///
    /// Its own variant rather than an IO or zip error, because "you
    /// picked the wrong file" and "the download is corrupt" need
    /// different actions from the user — hence `missing` naming exactly
    /// what was not found.
    #[error(
        "this archive does not look like a Model Importer package: {missing}. \
         A Model Importer ships {expected}. Nothing in the game directory was \
         changed."
    )]
    NotAModelImporter {
        missing: String,
        expected: &'static str,
    },

    /// The archive carries a compiled binary. A Model Importer is
    /// configuration and shaders; the DLLs it drives ship with the Loader
    /// package (ADR 0001), so an executable image here means the archive
    /// is something else — and one that would be dropped straight beside
    /// the game executable.
    #[error(
        "this archive contains compiled binaries ({entries}), which a Model \
         Importer never ships — the DLLs come with the Loader. Nothing in the \
         game directory was changed."
    )]
    ImporterArchiveHasBinaries { entries: String },

    /// Reading upstream release metadata failed. Distinct from
    /// [`Error::Importer`] because the release check also serves the
    /// Loader, which installs nothing — reporting a Loader check
    /// failure as an "importer install error" named the wrong
    /// subsystem to the user (#78).
    #[error("could not read the upstream release: {0}")]
    ReleaseMetadata(String),

    /// The origin's release-asset pattern is not a valid regular
    /// expression. Compiled-in patterns are covered by a test, but
    /// patterns also arrive from the recommended-importers manifest and
    /// from a user's own origin (ADR 0005), so this is reachable at
    /// runtime.
    #[error(
        "the release-asset pattern {pattern:?} is not a valid regular expression: {message}. \
         Fix the pattern for this Importer Origin."
    )]
    InvalidAssetPattern { pattern: String, message: String },

    /// No asset in the release matched the origin's pattern.
    ///
    /// Deliberately an error and never an empty result: `"Libs"` matched
    /// nothing in every `XXMI-Libs-Package` release ever published, and
    /// `.ok().flatten()` turned that into "up to date" for the entire
    /// life of the Loader update check (#78).
    #[error(
        "no asset in release {release} matched the pattern {pattern:?}. \
         That release publishes: {candidates}. Either upstream renamed its assets \
         or this Importer Origin's pattern is wrong."
    )]
    ReleaseAssetNoMatch {
        release: String,
        pattern: String,
        candidates: String,
    },

    /// More than one asset matched, so there is no single right answer.
    ///
    /// Never "first match wins": picking by release order is exactly how
    /// `SRMI-TEST-PACKAGE-v2.4.2.zip` would have been chosen over a real
    /// package had both existed (#79).
    #[error(
        "{count} assets in release {release} matched the pattern {pattern:?} ({matches}), \
         but exactly one must match. Narrow the pattern for this Importer Origin."
    )]
    ReleaseAssetAmbiguous {
        release: String,
        pattern: String,
        matches: String,
        count: usize,
    },

    /// No Importer Origin is in effect for the game, so there is
    /// nothing to install or check (ADR 0005 / #97). Either the
    /// recommended manifest retracted the compiled-in default, or the
    /// game never had one.
    ///
    /// The message now names a control, which #127 forbade *because the
    /// control did not exist*: no origin command was registered and
    /// nothing in the frontend exposed one, so the copy sent users
    /// somewhere they could not go. #109 built it. The rule #127 was
    /// really about — never point at a control that does not exist —
    /// holds either way, and `SET_AN_ORIGIN_HINT` is the single place
    /// that names it so the copy cannot drift out of step again.
    #[error(
        "GMM has no Model Importer origin for {game}, so there is nothing to \
         install from.{reason} {}",
        SET_AN_ORIGIN_HINT
    )]
    NoImporterOriginInEffect { game: String, reason: String },

    /// GMM recorded a Model Importer install and can no longer read the
    /// Importer Origin it came from (#124).
    ///
    /// Surfaced rather than worked around. Installing from whatever
    /// resolves would be exactly the silent origin switch #109 forbids,
    /// performed on the one install GMM understands least — and it is
    /// the project's recurring defect in its purest form: a read failure
    /// rendered as a perfectly ordinary install. The user's route out is
    /// the origin control, which also clears the unreadable record.
    #[error(
        "GMM recorded a Model Importer install for {game} but can no longer read \
         which Importer Origin it came from ({message}), so it will not install \
         over it from a different one. {}",
        SET_AN_ORIGIN_HINT
    )]
    InstalledImporterOriginUnreadable { game: String, message: String },

    /// The Model Importer files were installed, but GMM could not
    /// record what it installed.
    ///
    /// Never collapsed into success. The install command used to
    /// discard this failure and return the report anyway (#122), so the
    /// UI said "Installed" while GMM still held the previous version,
    /// the previous origin, or a mixture — and pin clearing, the update
    /// badge and the recommendation logic all went on reading it.
    #[error(
        "{game}'s Model Importer {version} was installed, but GMM could not record it: \
         {message}. The files are in place; GMM's record of the version and the \
         Importer Origin is not. Re-run the install once the problem is resolved."
    )]
    ImporterInstallNotRecorded {
        game: String,
        version: String,
        message: String,
    },

    /// The previous package was restored into the game directory, but
    /// GMM could not update its record of what is installed.
    ///
    /// Same rule as [`Self::ImporterInstallNotRecorded`] (#122), on the
    /// other path (#126): the files moved and the bookkeeping did not,
    /// which the caller has to be told rather than shown a success.
    #[error(
        "{game}'s Model Importer was rolled back to the backup at {backup}, but GMM \
         could not update its record of what is installed: {message}. The previous \
         package is in place; GMM's record still describes the install that was \
         undone."
    )]
    RollbackNotRecorded {
        game: String,
        backup: String,
        message: String,
    },

    #[error("network error: {0}")]
    Network(String),

    #[error("GameBanana error: {0}")]
    GameBanana(String),

    /// A reveal, recover or delete was asked for on a Library directory
    /// that does not (or no longer) qualifies.
    ///
    /// Always checked at the instant of the action rather than trusted
    /// from the report the user clicked: a Mod row can be created between
    /// the two, and delete is the one place GMM destroys Library bytes.
    #[error("{path:?} is not an unreferenced Library folder GMM can act on: {reason}.")]
    NotAnUnreferencedLibraryDir { path: PathBuf, reason: String },

    /// The durable staging ownership row vanished or changed before the Mod
    /// transaction could retire it. Committing without that proof would let a
    /// second actor treat the same directory as unowned.
    #[error(
        "the durable staging ownership witness for {path:?} changed before the import committed"
    )]
    StagingWitnessChanged { path: PathBuf },

    #[error(
        "GMM found corrupt staged Library state for operation {id}: {reason}. \
         GMM stopped the operation because database corruption is not evidence that Library \
         bytes are unowned."
    )]
    StagingWitnessCorrupt { id: String, reason: String },

    #[error(
        "GMM found corrupt enable/disable recovery state for Mod {mod_id}: {reason}. \
         GMM stopped because corrupt database state is not proof that a deployment entry is safe to change."
    )]
    EnabledTransitionWitnessCorrupt { mod_id: String, reason: String },

    /// The recovery record is well-formed, but a directory it names no longer
    /// is what the record saw. Blaming the database here would point the user
    /// at the one part that is intact.
    #[error(
        "GMM could not finish the interrupted enable/disable for Mod {mod_id}: {reason}. \
         The saved recovery record is intact, but a folder on disk changed since GMM recorded it, \
         so GMM stopped rather than change a deployment entry it cannot verify."
    )]
    EnabledTransitionFilesystemChanged { mod_id: String, reason: String },

    #[error(
        "GMM found corrupt Model Importer evacuation state for {game}: {reason}. \
         GMM stopped because corrupt database state is not proof that game-directory files are safe to change."
    )]
    ImporterEvacuationWitnessCorrupt { game: String, reason: String },

    #[error(
        "GMM could not safely restore an interrupted Model Importer evacuation for {game}: {reason}. \
         The durable recovery record was kept and GMM will retry at the next startup."
    )]
    ImporterEvacuationRecoveryUncertain { game: String, reason: String },

    #[error(
        "GMM cannot safely restore an interrupted Model Importer evacuation for {game}: {reason}. \
         GMM cannot presently prove the recorded state. If the original directory object was moved, restore it to the exact recorded path and retry; GMM will not search for it. If it cannot be restored, review both recorded locations, restore files by hand if needed, then explicitly acknowledge and release the block."
    )]
    ImporterEvacuationRecoveryUnresolvable { game: String, reason: String },

    #[error(
        "this Model Importer recovery cannot be retried while a recorded path does not contain the original directory object; restore that object to the exact recorded path first, or review both recorded locations and use the explicit acknowledge-and-release action"
    )]
    ImporterEvacuationRetryUnavailable,

    #[error(
        "{game} has an interrupted Model Importer evacuation that GMM must recover before changing or launching that game"
    )]
    ImporterEvacuationPending { game: String },

    #[error(
        "Mod {mod_id} has an interrupted enable/disable transition that GMM must recover before another Library or deployment change can start"
    )]
    EnabledTransitionPending { mod_id: String },

    #[error(
        "{prefix} {reason}. {guidance}",
        prefix = DUPLICATE_RESOLUTION_CHANGED_PREFIX,
        guidance = DUPLICATE_RESOLUTION_REVIEW_AGAIN
    )]
    DuplicateModResolutionChanged { reason: String },

    #[error(
        "{prefix} Mod ID: {mod_id}. {guidance}",
        prefix = DUPLICATE_RESOLUTION_REINSTALL_PREFIX,
        guidance = DUPLICATE_RESOLUTION_REINSTALL_GUIDANCE
    )]
    DuplicateModResolutionBlockedByReinstall { mod_id: String },

    #[error(
        "{prefix} Mod ID: {mod_id}; game: {game}. {guidance}",
        prefix = DUPLICATE_RESOLUTION_INSTALL_PATH_PREFIX,
        guidance = DUPLICATE_RESOLUTION_INSTALL_PATH_GUIDANCE
    )]
    DuplicateModInstallPathMissing { mod_id: String, game: String },

    #[error(
        "{prefix} Mod ID: {mod_id}; path: {path:?}. {guidance}",
        prefix = DUPLICATE_RESOLUTION_JUNCTION_CONFLICT_PREFIX,
        guidance = DUPLICATE_RESOLUTION_JUNCTION_CONFLICT_GUIDANCE
    )]
    DuplicateModJunctionConflict { mod_id: String, path: PathBuf },

    #[error(
        "{prefix} Rejected Mod ID: {mod_id}; surviving Mod ID: {surviving_mod_id}; path: {path:?}. {guidance}",
        prefix = DUPLICATE_RESOLUTION_JUNCTION_SURVIVOR_PREFIX,
        guidance = DUPLICATE_RESOLUTION_JUNCTION_SURVIVOR_GUIDANCE
    )]
    DuplicateModJunctionClaimedBySurvivor {
        mod_id: String,
        surviving_mod_id: String,
        path: PathBuf,
    },

    #[error(
        "{prefix} Mod ID: {mod_id}; path: {path:?}. {guidance}",
        prefix = DUPLICATE_RESOLUTION_JUNCTION_STILL_PRESENT_PREFIX,
        guidance = DUPLICATE_RESOLUTION_JUNCTION_STILL_PRESENT_GUIDANCE
    )]
    DuplicateModJunctionStillPresent { mod_id: String, path: PathBuf },

    #[error(
        "{mutation} stopped because the Library root changed from {previous:?} to {current:?} \
         while files were being prepared. No Mod row was committed."
    )]
    LibraryRootChangedDuringMutation {
        mutation: &'static str,
        previous: PathBuf,
        current: PathBuf,
    },

    #[error(
        "GMM cannot relocate this Library while Mod {mod_id} is being reinstalled. \
         Let the reinstall finish, then try the Library move again. No Library bytes were moved."
    )]
    LibraryRelocationBlockedByReinstall { mod_id: String },

    #[error(
        "GMM cannot relocate this Library while a folder or ZIP import is still running. \
         Let the import finish, then try the Library move again. No Library bytes were moved."
    )]
    LibraryRelocationBlockedByStaging,

    #[error(
        "GMM cannot relocate this Library while verified cleanup is pending. \
         Let cleanup finish, then try the Library move again. No Library bytes were moved."
    )]
    LibraryRelocationBlockedByCleanup,

    #[error("A Library move is awaiting recovery. Keep both copies, resolve any unavailable paths or obstructed Junctions, then restart GMM or retry the Library move in Settings.")]
    LibraryRelocationPending,

    #[error("The Library move was cancelled before switching paths. Existing and copied files remain in place.")]
    LibraryRelocationCancelled,

    #[error("This Library move has already switched paths and cannot be cancelled. Retry its recovery in Settings.")]
    LibraryRelocationAlreadyCommitted,

    #[error("This Library move request is no longer current. Refresh Library Settings before retrying or cancelling.")]
    LibraryRelocationRequestChanged,

    #[error(
        "GMM cannot use {path:?} as a Library root because it overlaps the Model Importer \
         backup tree at {backups:?}. Importer backups and their sidecar markers are app-owned \
         bookkeeping that GMM writes outside the Library writer fence, so the two trees must \
         stay disjoint: a Library root may neither sit inside the backup tree nor contain it. \
         Choose a Library root that does not overlap {backups:?}. No Library bytes were moved."
    )]
    LibraryRootOverlapsBackups { path: PathBuf, backups: PathBuf },

    #[error(
        "GMM found interrupted reinstall state for Mod {mod_id} that it could not safely resolve: \
         {reason}. GMM left every directory it could not prove untouched."
    )]
    ReinstallRecoveryUncertain { mod_id: String, reason: String },

    #[error(
        "GMM found corrupt reinstall state for Mod {mod_id}: {reason}. \
         GMM stopped the operation because database corruption is not evidence about one \
         Mod's filesystem bytes."
    )]
    ReinstallWitnessCorrupt { mod_id: String, reason: String },

    #[error(
        "Mod {mod_id} is unavailable because its interrupted reinstall could not be recovered. \
         Correct the filesystem problem shown on the Mod, then use Retry recovery."
    )]
    ReinstallRecoveryQuarantined { mod_id: String },

    #[error(
        "GMM could not confirm that Mod {mod_id}'s deployed Junction matches its enabled state: \
         {reason}. GMM did not report recovery as complete. Set the game install path if needed, \
         or use Rebuild junctions, then retry recovery."
    )]
    ReinstallRecoveryDeploymentUnverified { mod_id: String, reason: String },

    #[error(
        "the reinstall failed ({reinstall}), and GMM could not complete its verified rollback \
         ({rollback}). The Mod's final on-disk and Junction state could not be fully established."
    )]
    ReinstallRollbackFailed { reinstall: String, rollback: String },

    #[error(
        "{game} is running (game session active since {since}); close the game before changing mods."
    )]
    SessionActive { game: String, since: String },

    #[error(
        "a {game} launch is still in progress (started {since}); Library changes stay locked until the launch finishes"
    )]
    SessionLaunchInProgress { game: String, since: String },

    #[error(
        "GMM cannot determine whether a game from the interrupted {game} launch (started {since}) is still running. Review the interrupted-launch warning and retire it only after confirming the game is closed."
    )]
    SessionLaunchInterrupted { game: String, since: String },

    #[error("the launch reservation is still owned by the GMM process that created it")]
    SessionLaunchStillOwned,

    #[error("the enable/disable transition is still owned by the GMM process that created it")]
    EnabledTransitionStillOwned,

    #[error(
        "GMM did not release the interrupted enable/disable because the release was not confirmed. \
         Releasing gives up GMM's claim on that Mod's enabled state; confirm only after reading what GMM cannot prove."
    )]
    EnabledTransitionReleaseUnconfirmed,

    #[error(
        "GMM cannot release the interrupted enable/disable for Mod {mod_id} because no failed recovery is recorded for it. \
         GMM can still finish it by itself: it retries at startup, or after you retire an uncertain producer."
    )]
    EnabledTransitionReleaseUnavailable { mod_id: String },

    #[error(
        "GMM does not know whether Mod {mod_id} is enabled, because an interrupted enable or disable was released. \
         Enable or disable the Mod explicitly so GMM can re-establish its state by doing the work."
    )]
    EnabledStateUnknown { mod_id: String },

    #[error(
        "GMM cannot retire this Model Importer evacuation while its original process is still running"
    )]
    ImporterEvacuationStillOwned,

    #[error("the durable game-launch claim was lost before the session became active")]
    SessionLaunchClaimLost,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn surface_failure_kind(&self) -> SurfaceFailureKind {
        match self {
            Self::InvalidActiveVariant { .. } => SurfaceFailureKind::InvalidActiveVariant,
            Self::InstanceLock(InstanceLockError::AlreadyRunning { .. }) => {
                SurfaceFailureKind::AlreadyRunning
            }
            _ => SurfaceFailureKind::Other,
        }
    }

    /// Every Mod identifier this error's message mentions, in the order the
    /// message mentions them. Empty for every other variant.
    ///
    /// The command boundary uses this to put the Mod's name next to the
    /// identifier. `tests/mod_name_resolution.rs` parses this file and fails
    /// if a variant with a Mod identifier field has no arm here, so a new
    /// variant cannot reach the user with a bare ULID unnoticed.
    pub fn mod_ids(&self) -> Vec<&str> {
        match self {
            Self::EnabledTransitionWitnessCorrupt { mod_id, .. }
            | Self::EnabledTransitionFilesystemChanged { mod_id, .. }
            | Self::EnabledTransitionPending { mod_id }
            | Self::EnabledTransitionReleaseUnavailable { mod_id }
            | Self::EnabledStateUnknown { mod_id }
            | Self::DuplicateModResolutionBlockedByReinstall { mod_id }
            | Self::DuplicateModInstallPathMissing { mod_id, .. }
            | Self::DuplicateModJunctionConflict { mod_id, .. }
            | Self::DuplicateModJunctionStillPresent { mod_id, .. }
            | Self::LibraryRelocationBlockedByReinstall { mod_id }
            | Self::ReinstallRecoveryUncertain { mod_id, .. }
            | Self::ReinstallWitnessCorrupt { mod_id, .. }
            | Self::ReinstallRecoveryQuarantined { mod_id }
            | Self::ReinstallRecoveryDeploymentUnverified { mod_id, .. } => vec![mod_id],
            Self::DuplicateModJunctionClaimedBySurvivor {
                mod_id,
                surviving_mod_id,
                ..
            } => vec![mod_id, surviving_mod_id],
            // Carries a `mod_id`, but its message already names the Mod and
            // never prints the identifier, so there is nothing to annotate.
            Self::InvalidActiveVariant { .. } => Vec::new(),
            _ => Vec::new(),
        }
    }
}
