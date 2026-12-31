//! Deterministic generated evidence only. Runs on every CI platform.

#[path = "../examples/indie_first_use/session_model.rs"]
mod session_model;

#[cfg(windows)]
#[path = "../src/zip_game_install/archive.rs"]
#[allow(dead_code)]
mod archive;
#[cfg(windows)]
#[path = "../examples/indie_first_use/flow.rs"]
#[allow(dead_code)]
mod flow;
#[cfg(windows)]
#[path = "indie_session_model/native.rs"]
mod native;
#[cfg(windows)]
#[path = "../src/zip_game_install/private.rs"]
#[allow(dead_code)]
mod private;
#[cfg(windows)]
#[path = "../src/zip_game_install/reinstall_archive.rs"]
#[allow(dead_code)]
mod reinstall_archive;
#[cfg(windows)]
#[path = "../src/zip_game_install/stream.rs"]
mod stream;
#[cfg(windows)]
#[path = "../examples/indie_first_use/uninstall_archive.rs"]
#[allow(dead_code)]
mod uninstall_archive;
#[cfg(windows)]
#[path = "../examples/indie_first_use/uninstall_guard.rs"]
#[allow(dead_code)]
mod uninstall_guard;
#[cfg(windows)]
#[path = "../src/zip_game_install/windows_files.rs"]
mod windows_files;
#[cfg(windows)]
#[path = "support/windows_process.rs"]
mod windows_process;
#[cfg(windows)]
#[path = "support/windows_spawn.rs"]
mod windows_spawn;

use session_model::*;

fn identity(n: u64) -> Identity {
    Identity(1, n.into())
}

fn fingerprint(n: u8) -> Fingerprint {
    Fingerprint(identity(n.into()), [n; 32])
}

fn fixture() -> (Model, Live) {
    let installation = Installation {
        root: identity(1),
        parent: identity(2),
        content: identity(3),
        receipt: fingerprint(4),
        selection: Selection {
            program: "bin/generated.exe",
            ancestors: vec![identity(3), identity(5)],
            image: fingerprint(6),
        },
    };
    let mut model = Model::default();
    model.register_fresh(installation.clone()).unwrap();
    let live = Live {
        installation,
        original: fingerprint(7),
        inventory: [8; 32],
        save: Save::Inside("game/saves", identity(9)),
        cooperating_writers: true,
    };
    (model, live)
}

fn reserve(authority: &mut Authority, live: &Live) -> (Owner, Job) {
    let owner = authority
        .reserve_play(
            authority.revision(),
            1,
            &live.installation,
            live.cooperating_writers,
        )
        .unwrap();
    let job = Job {
        root: Process {
            handle: 10,
            created_at: 11,
            image: live.installation.selection.image,
        },
        handle: 12,
        private_from_creation: true,
    };
    (owner, job)
}

fn accounting(job: Job, root: RootState, active_members: u32, helpers: u32) -> Accounting {
    Accounting {
        job,
        root,
        active_members,
        known_live_helpers: helpers,
        fresh: true,
    }
}

fn drain(authority: &mut Authority, live: &Live) -> (Owner, Job) {
    let (owner, job) = reserve(authority, live);
    authority.started(owner, job).unwrap();
    authority
        .account(owner, accounting(job, RootState::Running, 1, 0))
        .unwrap();
    authority
        .account(owner, accounting(job, RootState::ExitedCleanly, 0, 0))
        .unwrap();
    (owner, job)
}

#[test]
fn pinned_play_clean_drain_and_completion_exactly_once() {
    let (mut model, live) = fixture();
    // Another spelling of the same physical root cannot create another gate.
    assert_eq!(
        model.register_fresh(live.installation.clone()),
        Err(Refused::BusyOrUnverified)
    );
    let authority = model.authority(live.installation.root).unwrap();
    let (owner, job) = drain(authority, &live);
    #[cfg(windows)]
    assert_eq!(authority.idle_generation(owner), Ok(1));
    let operation = authority
        .begin_archive(owner, live.clone(), Mode::GameAndSave)
        .unwrap();
    let archive = fingerprint(13);
    let pending = authority
        .record_pending(owner, operation, &live, archive, archive)
        .unwrap();
    assert_eq!(authority.history(operation), Some((&pending, false)));
    assert_eq!(
        authority.record_pending(owner, operation, &live, archive, archive),
        Err(Refused::Stale)
    );
    authority
        .finish_archive(
            owner,
            operation,
            &pending,
            &live,
            archive,
            accounting(job, RootState::ExitedCleanly, 0, 0),
        )
        .unwrap();
    assert_eq!(authority.history(operation), Some((&pending, true)));
    assert_eq!(
        authority.finish_archive(
            owner,
            operation,
            &pending,
            &live,
            archive,
            accounting(job, RootState::ExitedCleanly, 0, 0)
        ),
        Err(Refused::Stale)
    );
    let (next, _) = reserve(authority, &live);
    assert_ne!(next, owner);
    assert_eq!(
        authority.begin_archive(owner, live.clone(), Mode::GameAndSave),
        Err(Refused::BusyOrUnverified)
    );
    assert_eq!(authority.history(operation), Some((&pending, true)));
}

#[test]
fn main_exit_with_helper_and_uncertain_tracking_refuse() {
    for loss in [
        Loss::UnknownOrExternalWriter,
        Loss::QueryFailed,
        Loss::OwnerLost,
        Loss::Crash,
    ] {
        let (mut model, live) = fixture();
        let authority = model.authority(live.installation.root).unwrap();
        let (owner, job) = reserve(authority, &live);
        assert_eq!(
            authority.begin_archive(owner, live.clone(), Mode::GameAndSave),
            Err(Refused::BusyOrUnverified)
        );
        authority.started(owner, job).unwrap();
        authority
            .account(owner, accounting(job, RootState::ExitedCleanly, 1, 1))
            .unwrap();
        assert_eq!(
            authority.begin_archive(owner, live.clone(), Mode::GameAndSave),
            Err(Refused::BusyOrUnverified)
        );
        authority.lose(owner, loss).unwrap();
        assert_eq!(
            authority.account(owner, accounting(job, RootState::ExitedCleanly, 0, 0)),
            Err(Refused::Stale)
        );
        assert_eq!(
            authority.begin_archive(owner, live.clone(), Mode::GameAndSave),
            Err(Refused::BusyOrUnverified)
        );
        assert_eq!(
            authority.reserve_play(authority.revision(), 1, &live.installation, true),
            Err(Refused::BusyOrUnverified)
        );
    }

    let (mut model, mut live) = fixture();
    assert!(model.authority(identity(99)).is_err()); // missing history
    let authority = model.authority(live.installation.root).unwrap();
    let (owner, job) = reserve(authority, &live);
    authority.started(owner, job).unwrap();
    authority
        .account(owner, accounting(job, RootState::ExitedCleanly, 1, 1))
        .unwrap();
    authority
        .account(owner, accounting(job, RootState::ExitedCleanly, 0, 0))
        .unwrap();
    live.save = Save::UnknownOrOutsideInstall;
    assert_eq!(
        authority.begin_archive(owner, live.clone(), Mode::SaveOnly),
        Err(Refused::InvalidScope)
    );
    live.save = Save::ConfirmedNone;
    assert_eq!(
        authority.begin_archive(owner, live.clone(), Mode::SaveOnly),
        Err(Refused::InvalidScope)
    );
    live.cooperating_writers = false;
    assert_eq!(
        authority.begin_archive(owner, live, Mode::GameAndSave),
        Err(Refused::EvidenceChanged)
    );

    let (mut model, live) = fixture();
    let authority = model.authority(live.installation.root).unwrap();
    let (owner, job) = reserve(authority, &live);
    authority.started(owner, job).unwrap();
    assert_eq!(
        authority.account(owner, accounting(job, RootState::Crashed, 0, 0)),
        Err(Refused::EvidenceChanged)
    );
    assert_eq!(
        authority.begin_archive(owner, live, Mode::GameAndSave),
        Err(Refused::BusyOrUnverified)
    );

    let (mut model, live) = fixture();
    let authority = model.authority(live.installation.root).unwrap();
    let (owner, job) = drain(authority, &live);
    let operation = authority
        .begin_archive(owner, live.clone(), Mode::GameAndSave)
        .unwrap();
    let archive = fingerprint(13);
    let pending = authority
        .record_pending(owner, operation, &live, archive, archive)
        .unwrap();
    authority.lose(owner, Loss::OwnerLost).unwrap();
    assert_eq!(
        authority.finish_archive(
            owner,
            operation,
            &pending,
            &live,
            archive,
            accounting(job, RootState::ExitedCleanly, 0, 0)
        ),
        Err(Refused::Stale)
    );
    assert_eq!(authority.history(operation), Some((&pending, false)));
}

#[test]
fn archival_excludes_play_and_stale_selection_or_process_callbacks() {
    let (mut model, mut live) = fixture();
    let authority = model.authority(live.installation.root).unwrap();
    let (old, old_job) = reserve(authority, &live);
    authority.started(old, old_job).unwrap();
    authority
        .account(old, accounting(old_job, RootState::ExitedCleanly, 0, 0))
        .unwrap();
    let old_revision = authority.revision();
    let operation = authority
        .begin_archive(old, live.clone(), Mode::SaveOnly)
        .unwrap();
    let archive = fingerprint(13);
    let pending = authority
        .record_pending(old, operation, &live, archive, archive)
        .unwrap();
    for instance in [1, 2] {
        assert_eq!(
            authority.reserve_play(old_revision, instance, &live.installation, true),
            Err(Refused::BusyOrUnverified)
        );
        assert_eq!(
            authority.reselect(old_revision, instance, live.installation.clone()),
            Err(Refused::BusyOrUnverified)
        );
    }
    assert_eq!(
        authority.begin_archive(old, live.clone(), Mode::SaveOnly),
        Err(Refused::BusyOrUnverified)
    );
    authority
        .finish_archive(
            old,
            operation,
            &pending,
            &live,
            archive,
            accounting(old_job, RootState::ExitedCleanly, 0, 0),
        )
        .unwrap();

    let original = live.installation.clone();
    live.installation.selection.program = "bin/another.exe";
    live.installation.selection.image = fingerprint(14);
    let changed = authority
        .reselect(old_revision, 1, live.installation.clone())
        .unwrap();
    // The gate is available for a current selection callback here. A
    // delayed callback must still refuse, even before the next Play.
    assert_eq!(
        authority.reselect(old_revision, 1, original.clone()),
        Err(Refused::Stale)
    );
    assert_eq!(authority.revision(), changed);
    let restored = authority.reselect(changed, 1, original.clone()).unwrap();
    assert_ne!(old_revision, restored);
    live.installation = original;
    assert_eq!(
        authority.begin_archive(old, live.clone(), Mode::GameAndSave),
        Err(Refused::BusyOrUnverified)
    );
    let (new, job) = reserve(authority, &live);
    assert_eq!(
        authority.reselect(old_revision, 1, live.installation.clone()),
        Err(Refused::Stale)
    );
    assert_eq!(authority.started(old, old_job), Err(Refused::Stale));
    authority.started(new, job).unwrap();
    assert_eq!(
        authority.account(old, accounting(old_job, RootState::ExitedCleanly, 0, 0)),
        Err(Refused::Stale)
    );
    assert_eq!(authority.lose(old, Loss::OwnerLost), Err(Refused::Stale));
    assert_eq!(
        authority.begin_archive(new, live.clone(), Mode::GameAndSave),
        Err(Refused::BusyOrUnverified)
    );
    authority
        .account(new, accounting(job, RootState::ExitedCleanly, 0, 0))
        .unwrap();
    live.save = Save::PrivateSibling("external/saves", identity(15));
    assert!(authority.begin_archive(new, live, Mode::SaveOnly).is_ok());
}

#[test]
fn mutation_after_pending_readback_never_completes() {
    // Each tuple injects one independent fault after successful pending
    // readback: changed inventory, contradictory job accounting, or no
    // fresh job query. Even matching evidence on a retry cannot complete it.
    for (mutate_inventory, active_helpers, fresh) in
        [(true, 0, true), (false, 1, true), (false, 0, false)]
    {
        let (mut model, mut live) = fixture();
        let root = live.installation.root;
        let authority = model.authority(root).unwrap();
        let (owner, job) = drain(authority, &live);
        let operation = authority
            .begin_archive(owner, live.clone(), Mode::GameAndSave)
            .unwrap();
        let archive = fingerprint(13);
        let pending = authority
            .record_pending(owner, operation, &live, archive, archive)
            .unwrap();
        let readback = authority.history(operation).unwrap().0.clone();
        assert_eq!(readback, pending);
        if mutate_inventory {
            live.inventory = [99; 32];
        }
        let mut final_accounting = accounting(
            job,
            RootState::ExitedCleanly,
            active_helpers,
            active_helpers,
        );
        final_accounting.fresh = fresh;
        assert_eq!(
            authority.finish_archive(
                owner,
                operation,
                &readback,
                &live,
                archive,
                final_accounting
            ),
            Err(Refused::EvidenceChanged)
        );
        let reopened = model.authority(root).unwrap();
        assert_eq!(reopened.history(operation), Some((&pending, false)));
        live.inventory = [8; 32];
        assert_eq!(
            reopened.finish_archive(
                owner,
                operation,
                &readback,
                &live,
                archive,
                accounting(job, RootState::ExitedCleanly, 0, 0)
            ),
            Err(Refused::Stale)
        );
        assert_eq!(reopened.history(operation), Some((&pending, false)));
    }
}
