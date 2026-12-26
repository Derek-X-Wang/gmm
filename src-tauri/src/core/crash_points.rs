//! Named points inside GMM's durable mutations where a test can kill the
//! process (issue #59).
//!
//! # Why this exists
//!
//! Every mutation that changes both the filesystem and the database does
//! so in two or more steps, and the process can die between any of them:
//! a crash, a `SIGKILL`, a power cut, or Windows killing the app during
//! shutdown. The invariant that matters — *never a DB row saying enabled
//! with a missing or wrong Junction* — was previously maintained only by
//! reading the code and believing it.
//!
//! `tests/session.rs` covers crash recovery for a Game Session because a
//! Game Session has an obvious external witness: a PID that is or is not
//! alive. Durable mutations either carry their own witness or rely on
//! startup reconciliation, and testing both shapes needs a way to stop the
//! process at a chosen instant.
//!
//! # The shape of the seam
//!
//! [`Core::with_crash_hook`] takes a callback invoked at each of the
//! points named below. Nothing sets it except `crates/probe`, which
//! installs a hook that calls `std::process::abort()` when the point
//! matches its `--crash-at` argument.
//!
//! Injection rather than a `cfg` flag or an environment variable, for
//! three reasons: a `cfg(test)` gate would not compile into the separate
//! probe binary that has to do the dying; a cargo feature would leak
//! across the workspace through feature unification and end up enabled in
//! the binary `cargo build --workspace` produces; and an environment
//! variable is a live footgun in a shipped app, where anything that sets
//! `GMM_CRASH_AT` would crash a user's install. An `Option` field on
//! `Core` cannot be switched on from outside the process, costs one
//! null check per durable step, and is dead weight nobody can trip over.
//!
//! # Reading the names
//!
//! `<mutation>.<the step that just completed>`. So
//! [`SET_ENABLED_AFTER_JUNCTION_CREATE`] fires once the Junction exists
//! on disk and before the row is updated — the window in which the
//! Library and the DB disagree.

/// Define every named seam and derive the registry from those same declarations.
///
/// Keeping the declarations inside one macro invocation makes registration a
/// consequence of defining a point: there is no second list for an author to
/// remember to update.
macro_rules! define_crash_points {
    ($(
        $(#[$attribute:meta])*
        pub const $name:ident: &str = $value:literal;
    )*) => {
        $(
            $(#[$attribute])*
            pub const $name: &str = $value;
        )*

        /// Every declared crash point. Adding a declaration above adds it here
        /// automatically, so the execution-coverage test cannot overlook it.
        pub const ALL: &[&str] = &[$($name),*];
    };
}

define_crash_points! {

/// `launch_game`: the durable pre-spawn claim has committed, so every later
/// Library writer must refuse even though no child PID or active session exists.
pub const SESSION_LAUNCH_AFTER_CLAIM: &str = "session_launch.after_claim";

/// `launch_game`: the spawned child PID is durable while injection and the
/// singleton active-session race are still outstanding. Startup preserves an
/// orphaned claim until this child exits.
pub const SESSION_LAUNCH_AFTER_CHILD_RECORD: &str = "session_launch.after_child_record";

/// `audit_library`: every database-backed ownership witness has been loaded,
/// while the immediate Library-root directory scan has not started yet.
pub const AUDIT_AFTER_OWNERSHIP_SNAPSHOT: &str = "audit.after_ownership_snapshot";

/// `reconcile_junctions`: the pass has snapshotted reinstall quarantine
/// state, while no Mod row has been inspected and no Junction has been
/// created yet. Tests pause here so recovery can quarantine and withdraw a
/// Mod before the pass reaches its deployment decision.
pub const RECONCILE_AFTER_QUARANTINE_SNAPSHOT: &str =
    "reconcile.after_quarantine_snapshot";

/// `reconcile_junctions`: the pass has cached every Mod row, including each
/// enabled flag, but has not inspected or mutated a Junction yet. Tests pause
/// here so an enable transition can complete its filesystem half after the
/// stale disabled decision was captured.
pub const RECONCILE_AFTER_MOD_SNAPSHOT: &str = "reconcile.after_mod_snapshot";

/// `rebuild_junctions`: the same barrier for the rebuild pass. It carries its
/// own name so a paused barrier identifies which operation reached it; the two
/// passes share a guard but must remain independently provable.
pub const REBUILD_AFTER_QUARANTINE_SNAPSHOT: &str =
    "rebuild.after_quarantine_snapshot";

/// `rebuild_junctions`: the pass has cached every Mod row but has not begun
/// target preflight or Junction withdrawal. This is the rebuild-specific
/// stale-enabled-state barrier.
pub const REBUILD_AFTER_MOD_SNAPSHOT: &str = "rebuild.after_mod_snapshot";

/// Startup has committed every recoverable reinstall rollback, while ordinary
/// intent-backed delete-quarantine cleanup has not started yet.
pub const STARTUP_AFTER_REINSTALL_RECOVERY: &str = "startup.after_reinstall_recovery";

/// Shared staged adopt/import setup: the empty ULID directory exists and its
/// durable ownership witness has committed, while no source byte has been
/// copied or extracted yet.
pub const STAGING_AFTER_WITNESS_COMMIT: &str = "staging.after_witness_commit";

/// `set_enabled`: the reinstall-quarantine guard passed while the Library
/// writer fence is already held, so recovery cannot quarantine this Mod before
/// the deployment-state transition commits.
pub const SET_ENABLED_AFTER_REINSTALL_GUARD: &str = "set_enabled.after_reinstall_guard";

/// `set_enabled`: the durable requested transition committed before the first
/// Junction mutation. A process death from here onward leaves startup a
/// durable instruction for completing the flag/Junction pair.
pub const SET_ENABLED_AFTER_WITNESS_COMMIT: &str = "set_enabled.after_witness_commit";

/// `set_enabled(true)`: the Junction now exists, the row still says
/// disabled. Recoverable — see the Junction, believe the row, remove it.
pub const SET_ENABLED_AFTER_JUNCTION_CREATE: &str = "set_enabled.after_junction_create";

/// `set_enabled(false)`: the Junction is gone, the row still says
/// enabled. Recoverable — reconcile recreates it.
pub const SET_ENABLED_AFTER_JUNCTION_REMOVE: &str = "set_enabled.after_junction_remove";

/// `set_enabled`: the row now matches the requested Junction state, while the
/// writer fence is still held until both halves commit together.
pub const SET_ENABLED_AFTER_DB_UPDATE: &str = "set_enabled.after_db_update";

/// `set_active_variant`: the reinstall-quarantine guard passed while the
/// Library writer fence is already held, so recovery cannot quarantine this
/// Mod before the Variant transition commits.
pub const SET_ACTIVE_VARIANT_AFTER_REINSTALL_GUARD: &str =
    "set_active_variant.after_reinstall_guard";

/// `set_active_variant`: the transaction names the new Variant, while the
/// Junction still points at the old one. A process death rolls the transaction
/// back, leaving the old persisted selection and old Junction in agreement.
pub const SET_ACTIVE_VARIANT_AFTER_DB_UPDATE: &str = "set_active_variant.after_db_update";

/// `set_active_variant`: the old Junction is gone and the new one is not
/// there yet. Recoverable — reconcile recreates it against the row.
pub const SET_ACTIVE_VARIANT_AFTER_JUNCTION_REMOVE: &str =
    "set_active_variant.after_junction_remove";

/// `resolve_duplicate_mods`: one rejected Mod's Junction was withdrawn, but
/// the row transaction is still open. Tests can recreate the entry here to
/// prove the post-withdrawal verification refuses row deletion.
pub const RESOLVE_DUPLICATES_AFTER_JUNCTION_WITHDRAWAL: &str =
    "resolve_duplicates.after_junction_withdrawal";

/// `adopt_folder`: the Library copy exists, no row references it. Leaves
/// an orphaned Library directory — see the module docs in
/// `tests/crash_recovery.rs` for why this is reported rather than
/// deleted.
pub const ADOPT_AFTER_LIBRARY_COPY: &str = "adopt.after_library_copy";

/// `adopt_folder`: at least one source file has been copied into the witnessed
/// stage, while later files and Variant detection remain outstanding. Tests
/// pause here to exercise audit/recovery/delete against a live producer.
pub const ADOPT_DURING_LIBRARY_COPY: &str = "adopt.during_library_copy";

/// `adopt_folder`: the Mod row has been inserted into the still-open
/// transaction, while the already-detected Variants and active selection have
/// not been persisted. A process death rolls the whole transaction back.
pub const ADOPT_AFTER_ROW_INSERT: &str = "adopt.after_row_insert";

/// `adopt_folder`: the Mod row, every detected Variant row, and the initial
/// active selection have committed together. A process death here must leave
/// that complete shape durable.
pub const ADOPT_AFTER_FENCE_COMMIT: &str = "adopt.after_fence_commit";

/// `import_zip`: the archive is extracted into the Library, no row
/// references it. Same orphan shape as [`ADOPT_AFTER_LIBRARY_COPY`].
pub const IMPORT_ZIP_AFTER_EXTRACT: &str = "import_zip.after_extract";

/// `import_zip`: the Mod row has been inserted into the still-open
/// transaction, while the already-detected Variants and active selection have
/// not been persisted. A process death rolls the whole transaction back.
pub const IMPORT_ZIP_AFTER_ROW_INSERT: &str = "import_zip.after_row_insert";

/// `import_zip`: the Mod row, every detected Variant row, and the initial
/// active selection have committed together. GameBanana import delegates to
/// this path, so it inherits the same completed-transaction seam, and its
/// Source and upstream metadata are already part of that commit.
pub const IMPORT_ZIP_AFTER_FENCE_COMMIT: &str = "import_zip.after_fence_commit";

/// `reinstall_gamebanana_mod`: the empty same-root stage and its durable
/// witness committed, and extraction has not started. Tests pause here to
/// interleave a Library relocation with the in-flight reinstall.
pub const REINSTALL_AFTER_WITNESS_COMMIT: &str = "reinstall.after_witness_commit";

/// `reinstall_gamebanana_mod`: the complete old tree has moved into its
/// previous-version directory, while the complete staged tree has not yet taken
/// the live Mod name. The durable swap witness requires startup to restore old.
pub const REINSTALL_AFTER_OLD_QUARANTINE_MOVE: &str = "reinstall.after_old_quarantine_move";

/// `reinstall_gamebanana_mod`: the complete replacement occupies the live Mod
/// name, but metadata/Variants and witness deletion have not committed. The
/// still-present witness requires startup to put the old tree back.
pub const REINSTALL_AFTER_REPLACEMENT_MOVE: &str = "reinstall.after_replacement_move";

/// `reinstall_gamebanana_mod`: replacement metadata/Variants and witness
/// deletion committed atomically with the disabled previous-version Mod.
/// Startup keeps both the live replacement and the previous version.
pub const REINSTALL_AFTER_METADATA_COMMIT: &str = "reinstall.after_metadata_commit";

/// `retry_reinstall_recovery`: the caller observed preliminary witness state
/// but has not yet entered the serialized recovery mutation. Absence is
/// revalidated under the fence before it can support any outcome. Tests pause
/// real processes here to prove a later retry verifies deployment after a
/// concurrent caller retires the row.
pub const RETRY_REINSTALL_AFTER_WITNESS_LOOKUP: &str =
    "retry_reinstall.after_witness_lookup";

/// Quarantine withdrawal: the validated witness still exists and is
/// quarantined, while its Junction has not yet been inspected or removed.
/// The Library writer fence is already held, so a retry cannot restore and
/// retire the witness before this withdrawal decision commits.
pub const WITHDRAW_REINSTALL_AFTER_WITNESS_LOOKUP: &str =
    "withdraw_reinstall.after_witness_lookup";

/// Failed adopt/ZIP cleanup: identity and database ownership have been
/// re-proved under the writer fence, immediately before the staged directory
/// is renamed into the durable delete quarantine.
pub const STAGED_CLEANUP_BEFORE_QUARANTINE_MOVE: &str = "staged_cleanup.before_quarantine_move";

/// Failed adopt/ZIP cleanup: this operation's staging witness has been
/// retired in the still-open writer transaction, but the pathname has not yet
/// been opened and compared with the producer's retained directory identity.
pub const STAGED_CLEANUP_AFTER_WITNESS_RETIRE: &str =
    "staged_cleanup.after_witness_retire";

/// Failed adopt/ZIP cleanup: the proven staged directory has moved into the
/// durable delete quarantine and still carries the writer fence. A restart
/// can finish the purge only while the reserved path still names that object.
pub const STAGED_CLEANUP_AFTER_QUARANTINE_MOVE: &str = "staged_cleanup.after_quarantine_move";

/// Failed adopt/ZIP cleanup: the durable quarantine is committed and the
/// identity handles used to prove it have been released, immediately before
/// the shared purge re-opens the reserved path.
pub const STAGED_CLEANUP_BEFORE_QUARANTINE_PURGE: &str = "staged_cleanup.before_quarantine_purge";

/// `set_library_path_for_game` / `set_library_root`: the Mod rows whose
/// paths need rewriting have been snapshotted, but no Library bytes have
/// moved yet. A concurrent row committer must not enter after this snapshot.
pub const RELOCATE_AFTER_MOD_SNAPSHOT: &str = "relocate.after_mod_snapshot";

/// One private relocation copy has been verified, with the old Library intact.
pub const RELOCATE_AFTER_STAGED_COPY: &str = "relocate.after_staged_copy";

/// The prepared journal is durable, but authority has not changed and the
/// writer fence is available to an explicit cancellation or concurrent retry.
pub const RELOCATE_AFTER_PREPARED_JOURNAL: &str = "relocate.after_prepared_journal";

/// A caller observed the pending request and outcome before obtaining the
/// writer fence for a fresh move. The receipt must still match at that fence.
pub const RELOCATE_AFTER_REQUEST_SNAPSHOT: &str = "relocate.after_request_snapshot";

/// The new root and Mod rows committed. Recovery still owns the original copies
/// and must finish the deployment projections before reclaiming them.
pub const RELOCATE_AFTER_AUTHORITY_COMMIT: &str = "relocate.after_authority_commit";


/// `set_library_path_for_game` / `set_library_root`: one previously-enabled
/// Mod's Junction has been restored while the relocation writer fence is
/// still held. Tests use the repeated point to inject a later restore failure
/// without a timing rendezvous.
pub const RELOCATE_AFTER_JUNCTION_RESTORE: &str = "relocate.after_junction_restore";

/// `set_library_path_for_game` / `set_library_root`: the Library move,
/// rewritten rows, and junction restoration have committed. A Game Session
/// may claim the database after this point without observing a half-restored
/// relocation.
pub const RELOCATE_AFTER_FENCE_COMMIT: &str = "relocate.after_fence_commit";

/// `recover_unreferenced_library_dir`: a Library-root directory whose
/// name was not a usable ULID has been renamed to the fresh one, and no
/// row references it yet. Leaves the same orphan shape as
/// [`ADOPT_AFTER_LIBRARY_COPY`], under the new name — recoverable a
/// second time by the same feature, which is why the rename goes first.
pub const RECOVER_AFTER_LIBRARY_MOVE: &str = "recover.after_library_move";

/// `recover_unreferenced_library_dir`: the Mod row has been inserted into the
/// still-open transaction, and the Variants detected outside the writer fence
/// have not been persisted. A process death rolls the transaction back,
/// leaving the directory visible as an orphan that recovery can complete on a
/// later attempt.
pub const RECOVER_AFTER_ROW_INSERT: &str = "recover.after_row_insert";

/// `delete_unreferenced_library_dir`: the durable ownership intent exists,
/// while the proven orphan is still at its original path. A restart may
/// remove the stranded intent, but must leave the directory intact.
pub const DELETE_AFTER_INTENT_WRITE: &str = "delete.after_intent_write";

/// `delete_unreferenced_library_dir`: the proven orphan has atomically moved
/// into GMM's reserved quarantine and can no longer be recovered as a Mod.
/// A restart can finish the purge only while the reserved path still names
/// that same filesystem object.
pub const DELETE_AFTER_QUARANTINE_MOVE: &str = "delete.after_quarantine_move";

/// `delete_unreferenced_library_dir`: the durable quarantine is committed and
/// the identity handle that proved it has been released, immediately before
/// the shared purge re-opens the reserved path.
pub const DELETE_BEFORE_QUARANTINE_PURGE: &str = "delete.before_quarantine_purge";

/// Shared delete-quarantine purge: the durable identity has been re-proved
/// and the handle that must anchor recursive removal is still open. Tests
/// swap the reserved pathname after this point to prove the final walk never
/// resolves that name again.
pub const QUARANTINE_PURGE_AFTER_ROOT_HANDLE_OPEN: &str =
    "quarantine_purge.after_root_handle_open";

/// Windows handle-anchored quarantine purge: one directory batch has been
/// enumerated from a proved parent handle, immediately before those names are
/// opened relative to that parent and their file IDs are compared.
pub const QUARANTINE_PURGE_AFTER_ENTRY_ENUMERATION: &str =
    "quarantine_purge.after_entry_enumeration";
}
