//! Generated next-step notification; the native fixture's original Job, exact
//! members and exclusive installation lock supply every session observation.

use super::*;
use crate::uninstall_guard::{Save, Session};
use install_play::prepare_archive::prepare_uninstall::{self, Request, SaveKnowledge};
use install_play::prepare_archive::Checkpoint;
use reinstall_archive::Mode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Case {
    Full,
    External,
    None,
    Refusals,
    OwnerLoss,
    LossAfterCompletion,
    LossBeforeNotice,
    CrossProcess,
    WriterFence,
}

impl Case {
    fn request<'a>(self, child: &'a Path, destination: &'a Path) -> Request<'a> {
        let mode = if matches!(self, Self::Full | Self::None) {
            Mode::GameAndSave
        } else {
            Mode::SaveOnly
        };
        let save = match self {
            Self::None => SaveKnowledge::ConfirmedNone,
            Self::External | Self::WriterFence => SaveKnowledge::Selected("external"),
            _ => SaveKnowledge::Selected("content/saves"),
        };
        Request {
            installation: child,
            destination,
            mode,
            save,
        }
    }
}

pub(super) fn refused_busy(
    case: Case,
    child: &Path,
    output: &Path,
    observe: impl FnMut(&Path) -> flow::Result<u64>,
) -> Box<dyn std::error::Error> {
    let error = prepare_uninstall::prepare(
        case.request(child, &output.join("blocked.zip")),
        observe,
        |_| panic!("active writer reached review"),
        |_, _| panic!("active writer reached publication"),
        |_| panic!("active writer reached next step"),
    )
    .unwrap_err();
    assert!(names(output).is_empty());
    error
}

pub(super) fn after_drain(
    case: Case,
    child: &Path,
    output: &Path,
    image: &[u8],
    observe: &mut impl FnMut(&Path) -> flow::Result<u64>,
    lock: &RefCell<Option<Lock>>,
) {
    let dir = AnchoredDir::open(output).unwrap();
    private::write_file(&dir, "existing.zip", b"generated existing file").unwrap();
    let existing = read_file(&output.join("existing.zip"));
    if case == Case::CrossProcess {
        super::cross_process::after_drain(child, output, image, observe, lock);
    } else if case == Case::WriterFence {
        super::writer_fence::after_drain(child, output, image, observe, lock);
    } else if case == Case::Refusals {
        refusals(child, output, observe);
    } else if matches!(
        case,
        Case::OwnerLoss | Case::LossAfterCompletion | Case::LossBeforeNotice
    ) {
        owner_loss(case, child, output, observe, lock);
    } else {
        success(case, child, output, image, observe, lock);
    }
    assert_eq!(read_file(&output.join("existing.zip")), existing);
}

fn success(
    case: Case,
    child: &Path,
    output: &Path,
    image: &[u8],
    observe: &mut impl FnMut(&Path) -> flow::Result<u64>,
    lock: &RefCell<Option<Lock>>,
) {
    let destination = output.join("chosen.zip");
    let mut notices = Vec::new();
    let request = case.request(child, &destination);
    let mode = request.mode;
    if case == Case::None {
        let mut invalid = case.request(child, &destination);
        invalid.mode = Mode::SaveOnly;
        assert!(prepare_uninstall::prepare(
            invalid,
            &mut *observe,
            |_| panic!("no saves reached saves-only review"),
            |_, _| panic!("no saves reached publication"),
            |_| panic!("no saves reached next step")
        )
        .is_err());
        assert_eq!(names(output), ["existing.zip"]);
    }
    prepare_uninstall::prepare(
        request,
        &mut *observe,
        |review| {
            assert_eq!(review.installation, child);
            assert_eq!(review.destination, destination);
            assert_eq!(review.mode, mode);
            assert_eq!(review.current.session, Session::Idle(1));
            assert_eq!(review.installation_receipt, &read_file(&child.join("zip-install-v1.json")).0);
            assert_eq!(review.destination_directory, AnchoredDir::open(output).unwrap().identity);
            match case {
                Case::Full => assert!(matches!(&review.current.save, Save::Inside { path, .. } if path == "game/saves")),
                Case::External => assert!(matches!(&review.current.save, Save::Outside { path, .. } if path == "external")),
                Case::None => assert_eq!(review.current.save, Save::ConfirmedNone),
                _ => unreachable!(),
            }
            Ok(true)
        },
        |_, _| Ok(()),
        |notice| {
            // The actual retained lock and final archive/record pins still
            // exclude other cooperating owners and competing file writers.
            lock.borrow().as_ref().unwrap().verify(&AnchoredDir::open(child).unwrap()).unwrap();
            assert_eq!(notice.destination, destination);
            assert_eq!(notice.mode, mode);
            assert!(fs::OpenOptions::new().write(true).open(&destination).is_err());
            let (archive, bytes) = read_file(&destination);
            assert_eq!(archive, notice.archive);
            if case == Case::None {
                let verified = reinstall_archive::read(&bytes).unwrap();
                assert_eq!(verified.payload(), &BTreeMap::from([
                    ("game".to_owned(), Payload::Directory),
                    (format!("game/{IMAGE}"), Payload::File(image.to_vec())),
                    ("game/level.txt".to_owned(), Payload::File(LEVEL.to_vec())),
                ]));
                assert!(verified.manifest.save_root.is_none());
            } else {
                assert_payload(if case == Case::Full { "game-and-save" } else { "save-only" }, &bytes, image);
            }
            let pending_path = output.join(format!("prepare-{}.json", notice.operation));
            let complete_path = output.join(format!("complete-{}.json", notice.operation));
            let (pending, bytes) = read_file(&pending_path);
            let record: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(record["archive"], json!(archive));
            assert_eq!(record["save"], json!(notice.save));
            assert_eq!(record["idle_generation"], 1);
            assert_eq!(record["output"], json!(AnchoredDir::open(output).unwrap().identity));
            assert_eq!(record["installation"], json!(read_file(&child.join("zip-install-v1.json")).0));
            assert_eq!(record["original"], json!(read_file(&child.join("archive.zip")).0));
            assert_eq!(serde_json::from_slice::<Value>(&fs::read(&complete_path).unwrap()).unwrap(), json!({
                "version": 2, "completed": true, "operation": notice.operation.to_string(), "pending": pending
            }));
            assert!(!output.join(format!("stage-complete-{}.json", notice.operation)).exists());
            assert!(fs::OpenOptions::new().write(true).open(&complete_path).is_err());
            notices.push(notice);
        },
    ).unwrap();
    assert_eq!(notices.len(), 1);
    let prior = names(output);
    assert_eq!(prior.len(), 4);
    // A previous completion and exactly matching portable bytes cannot
    // supply a new next-step notification, even under the retained owner.
    assert!(prepare_uninstall::prepare(
        case.request(child, &destination),
        &mut *observe,
        |_| panic!("occupied path reached review"),
        |_, _| panic!("occupied path reached publication"),
        |_| panic!("historical backup reached next step")
    )
    .is_err());
    assert_eq!(names(output), prior);
    evidence(&format!(
        "prepare-uninstall {case:?} exact verified completion notified once"
    ));
}

fn refusals(child: &Path, output: &Path, observe: &mut impl FnMut(&Path) -> flow::Result<u64>) {
    let destination = output.join("cancelled.zip");
    for mode in [Mode::GameAndSave, Mode::SaveOnly] {
        let mut unknown = Case::Refusals.request(child, &destination);
        unknown.mode = mode;
        unknown.save = SaveKnowledge::Unknown;
        assert!(prepare_uninstall::prepare(
            unknown,
            &mut *observe,
            |_| panic!("unknown saves reached review"),
            |_, _| panic!("unknown saves reached publication"),
            |_| panic!("unknown saves reached next step")
        )
        .unwrap_err()
        .to_string()
        .contains("unknown"));
    }
    prepare_uninstall::prepare(
        Case::Refusals.request(child, &destination),
        &mut *observe,
        |_| Ok(false),
        |_, _| panic!("cancelled reached publication"),
        |_| panic!("cancelled reached next step"),
    )
    .unwrap();
    assert_eq!(names(output), ["existing.zip"]);

    let destination = output.join("late-collision.zip");
    let dir = AnchoredDir::open(output).unwrap();
    let mut occupant = None;
    assert!(prepare_uninstall::prepare(
        Case::Refusals.request(child, &destination),
        &mut *observe,
        |_| {
            occupant = Some(private::write_file(
                &dir,
                "late-collision.zip",
                b"existing collision",
            )?);
            Ok(true)
        },
        |_, _| panic!("collision reached final publication"),
        |_| panic!("collision reached next step")
    )
    .is_err());
    assert_eq!(
        read_file(&destination),
        (occupant.unwrap(), b"existing collision".to_vec())
    );

    for fault in ["replaced", "interrupted", "completion-collision"] {
        let destination = output.join(format!("{fault}.zip"));
        let mut completion = None;
        let mut replacement = None;
        let mut occupied_completion = None;
        let error = prepare_uninstall::prepare(
            Case::Refusals.request(child, &destination),
            &mut *observe,
            |_| Ok(true),
            |phase, name| {
                if phase == Checkpoint::Published && fault == "replaced" {
                    let (before, bytes) = read_file(&destination);
                    dir.rename_no_overwrite("replaced.zip", before.identity, false, "retained.zip")
                        .unwrap();
                    let created = private::write_file(&dir, "replaced.zip", &bytes)?;
                    assert_ne!(before.identity, created.identity);
                    replacement = Some((before, created, bytes));
                }
                if phase == Checkpoint::BeforeFinalRecheck {
                    completion = Some(name.to_owned());
                    if fault == "interrupted" {
                        return Err("generated interruption before completion".into());
                    }
                    if fault == "completion-collision" {
                        occupied_completion = Some(private::write_file(
                            &dir,
                            name,
                            b"prior completion occupant",
                        )?);
                    }
                }
                Ok(())
            },
            |_| panic!("{fault} reached next step"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("incomplete"));
        if let Some((before, after, bytes)) = replacement {
            assert_eq!(
                read_file(&output.join("retained.zip")),
                (before, bytes.clone())
            );
            assert_eq!(read_file(&destination), (after, bytes));
            assert!(completion.is_none());
        } else {
            let completion = completion.expect("reached final recheck");
            let token = completion.strip_prefix("complete-").unwrap();
            assert!(output.join(format!("prepare-{token}")).is_file());
            assert!(output.join(format!("stage-{completion}")).is_file());
            if let Some(occupied) = occupied_completion {
                assert_eq!(
                    read_file(&output.join(completion)),
                    (occupied, b"prior completion occupant".to_vec())
                );
            } else {
                assert!(!output.join(completion).exists());
            }
            assert!(reinstall_archive::read(&fs::read(destination).unwrap()).is_ok());
        }
    }
    let before = names(output);
    let destination = output.join("stale.zip");
    let save = child.join("content/saves/late.dat");
    let changed = prepare_uninstall::prepare(
        Case::Refusals.request(child, &destination),
        &mut *observe,
        |_| {
            // New real save entry after the exact review. The generated fault
            // itself creates this entry; preparation must preserve it.
            let parent = AnchoredDir::open(&child.join("content/saves"))?;
            private::write_file(&parent, "late.dat", b"new generated save")?;
            Ok(true)
        },
        |_, _| panic!("stale confirmation reached publication"),
        |_| panic!("stale confirmation reached next step"),
    )
    .unwrap_err();
    assert!(changed
        .to_string()
        .contains("live identities or bytes changed"));
    assert_eq!(fs::read(save).unwrap(), b"new generated save");
    assert_eq!(names(output), before);
    evidence("prepare-uninstall refused unknown, cancel, collision, replacement, interruption and stale review");
}

fn owner_loss(
    case: Case,
    child: &Path,
    output: &Path,
    observe: &mut impl FnMut(&Path) -> flow::Result<u64>,
    lock: &RefCell<Option<Lock>>,
) {
    let destination = output.join("lost.zip");
    let completion = RefCell::new(None::<String>);
    let mut reached_notice_boundary = false;
    let error = prepare_uninstall::prepare(
        case.request(child, &destination),
        |path| {
            if case == Case::LossAfterCompletion
                && completion
                    .borrow()
                    .as_ref()
                    .is_some_and(|name| output.join(name).is_file())
            {
                drop(lock.borrow_mut().take().unwrap());
            }
            observe(path)
        },
        |_| Ok(true),
        |phase, name| {
            if phase == Checkpoint::BeforeFinalRecheck {
                *completion.borrow_mut() = Some(name.to_owned());
                if case == Case::OwnerLoss {
                    drop(lock.borrow_mut().take().unwrap());
                }
            }
            if phase == Checkpoint::BeforeNotice && case == Case::LossBeforeNotice {
                assert_eq!(completion.borrow().as_deref(), Some(name));
                assert!(output.join(name).is_file());
                let pending = name.replacen("complete-", "prepare-", 1);
                // These three exact final files are still pinned at the
                // boundary after all independent verification has succeeded.
                for path in [&destination, &output.join(name), &output.join(pending)] {
                    assert!(fs::OpenOptions::new().write(true).open(path).is_err());
                }
                reached_notice_boundary = true;
                evidence("prepare-uninstall final reads finished; releasing original owner before notice");
                drop(lock.borrow_mut().take().unwrap());
            }
            Ok(())
        },
        |_| panic!("lost owner reached next step"),
    )
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("held archive observation refused"));
    let completion = completion.into_inner().unwrap();
    assert_eq!(reached_notice_boundary, case == Case::LossBeforeNotice);
    assert_eq!(
        output.join(&completion).is_file(),
        matches!(case, Case::LossAfterCompletion | Case::LossBeforeNotice)
    );
    assert_eq!(
        output.join(format!("stage-{completion}")).is_file(),
        case == Case::OwnerLoss
    );
    assert!(reinstall_archive::read(&fs::read(&destination).unwrap()).is_ok());
    if case == Case::LossBeforeNotice {
        let operation = completion
            .strip_prefix("complete-")
            .unwrap()
            .strip_suffix(".json")
            .unwrap();
        let (pending, bytes) = read_file(&output.join(format!("prepare-{operation}.json")));
        let record: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(record["archive"], json!(read_file(&destination).0));
        assert_eq!(record["operation"], operation);
        assert_eq!(record["completed"], false);
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(output.join(&completion)).unwrap()).unwrap(),
            json!({"version": 2, "completed": true, "operation": operation, "pending": pending})
        );
    }
    let before = names(output);
    assert!(prepare_uninstall::prepare(
        case.request(child, &output.join("after-loss.zip")),
        &mut *observe,
        |_| panic!("lost owner reached review"),
        |_, _| panic!("lost owner reached writer"),
        |_| panic!("completed history supplied next step after owner loss")
    )
    .is_err());
    assert_eq!(names(output), before);
    evidence(&format!(
        "prepare-uninstall {case:?} final authority refused despite independently readable archive"
    ));
}

#[test]
fn prepare_uninstall_game_and_save_notifies_only_exact_verified_completion() {
    held_case("game-and-save", false, Some(Case::Full));
}

#[test]
fn prepare_uninstall_saves_only_known_external_notifies_only_exact_verified_completion() {
    held_case("save-only", false, Some(Case::External));
}

#[test]
fn prepare_uninstall_confirmed_none_allows_full_archive_only() {
    held_case("game-and-save", false, Some(Case::None));
}

#[test]
fn prepare_uninstall_refuses_unknown_cancel_collision_replacement_incomplete_and_stale_confirmation(
) {
    held_case("save-only", false, Some(Case::Refusals));
}

#[test]
fn prepare_uninstall_refuses_active_writer_and_owner_loss_before_final_completion() {
    held_case("save-only", false, Some(Case::OwnerLoss));
}

#[test]
fn prepare_uninstall_refuses_owner_loss_after_completion_before_notification() {
    held_case("save-only", false, Some(Case::LossAfterCompletion));
}

#[test]
fn prepare_uninstall_refuses_owner_loss_after_final_reads_before_notification() {
    held_case("save-only", false, Some(Case::LossBeforeNotice));
}
