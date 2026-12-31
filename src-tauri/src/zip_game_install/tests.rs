//! Generated ordinary ZIP fixtures, without executing an imported file.

use super::*;
use std::fs;
use std::io::{Cursor, Write as _};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    source: PathBuf,
    parent: PathBuf,
    review: StandaloneReview,
    bytes: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let source = root.join("generated.zip");
        let parent = root.join("parent");
        fs::create_dir(&parent).unwrap();
        fs::write(parent.join("unrelated.txt"), b"keep").unwrap();
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("app.exe", options).unwrap();
        zip.write_all(b"inert").unwrap();
        zip.start_file("data.txt", options).unwrap();
        zip.write_all(b"generated").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        fs::write(&source, &bytes).unwrap();
        let review = plan_standalone(&inspect(&source).unwrap(), &parent).unwrap();
        Self {
            _temp: temp,
            root,
            source,
            parent,
            review,
            bytes,
        }
    }

    fn apply(
        &self,
        checkpoint: impl FnMut(PublishPhase) -> Result<()>,
    ) -> CommandResult<InstallationView> {
        install_confirmed_with_hook(
            &self.source,
            &self.parent,
            &self.review.install_id,
            &self.review.confirmation_sha256,
            checkpoint,
        )
    }

    fn refuses_repeat(&self) {
        assert_eq!(
            self.apply(|_| panic!("a consumed attempt reached publication"))
                .unwrap_err()
                .kind,
            SurfaceFailureKind::ZipDestinationOccupied
        );
        assert_eq!(fs::read(&self.source).unwrap(), self.bytes);
        assert_eq!(
            fs::read(self.parent.join("unrelated.txt")).unwrap(),
            b"keep"
        );
        assert!(self.review.attempt_path.metadata().unwrap().is_file());
    }
}

#[test]
fn interrupted_before_rename_preserves_the_complete_stage_and_refuses_repeat() {
    let fixture = Fixture::new();
    let error = fixture
        .apply(|phase| {
            assert!(phase == PublishPhase::BeforeRename);
            Err("synthetic loss before publication".into())
        })
        .unwrap_err();
    assert_eq!(error.kind, SurfaceFailureKind::ZipInstallUncertain);
    assert!(!fixture.review.destination.try_exists().unwrap());
    assert_eq!(
        fs::read(fixture.review.stage_path.join("archive.zip")).unwrap(),
        fixture.bytes
    );
    let receipt = fs::read(fixture.review.stage_path.join("zip-install-v1.json")).unwrap();
    fixture.refuses_repeat();
    assert_eq!(
        fs::read(fixture.review.stage_path.join("zip-install-v1.json")).unwrap(),
        receipt
    );
    assert!(!fixture.review.destination.try_exists().unwrap());
}

#[test]
fn late_final_collision_and_replaced_stage_refuse_without_publishing() {
    let fixture = Fixture::new();
    let error = fixture
        .apply(|phase| {
            assert!(phase == PublishPhase::BeforeRename);
            fs::write(&fixture.review.destination, b"unrelated collision")?;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind, SurfaceFailureKind::ZipInstallUncertain);
    assert_eq!(
        fs::read(&fixture.review.destination).unwrap(),
        b"unrelated collision"
    );
    assert!(fixture.review.stage_path.metadata().unwrap().is_dir());
    fixture.refuses_repeat();

    let fixture = Fixture::new();
    let moved = fixture.root.join("moved stage");
    let error = fixture
        .apply(|phase| {
            assert!(phase == PublishPhase::BeforeRename);
            fs::rename(&fixture.review.stage_path, &moved)?;
            fs::create_dir(&fixture.review.stage_path)?;
            fs::write(fixture.review.stage_path.join("sentinel"), b"replacement")?;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind, SurfaceFailureKind::ZipInstallUncertain);
    assert_eq!(fs::read(moved.join("archive.zip")).unwrap(), fixture.bytes);
    assert_eq!(
        fs::read(fixture.review.stage_path.join("sentinel")).unwrap(),
        b"replacement"
    );
    assert!(!fixture.review.destination.try_exists().unwrap());
    fixture.refuses_repeat();
}

#[test]
fn loss_after_rename_and_before_reopen_is_not_success_and_retry_is_refused() {
    let fixture = Fixture::new();
    let error = fixture
        .apply(|phase| {
            if phase == PublishPhase::BeforeReopen {
                return Err("synthetic loss before verification".into());
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind, SurfaceFailureKind::ZipInstallUncertain);
    assert!(fixture.review.destination.metadata().unwrap().is_dir());
    assert!(!fixture.review.stage_path.try_exists().unwrap());
    let opened = reopen(&fixture.review.destination).unwrap();
    assert_eq!(opened.selected(), Some("app.exe"));
    let receipt = fs::read(fixture.review.destination.join("zip-install-v1.json")).unwrap();
    fixture.refuses_repeat();
    assert_eq!(
        fs::read(fixture.review.destination.join("zip-install-v1.json")).unwrap(),
        receipt
    );
}

#[test]
fn final_readback_rejects_changed_archive_non_candidate_payload_and_receipt() {
    for changed in ["archive.zip", "content/data.txt", "zip-install-v1.json"] {
        let fixture = Fixture::new();
        let path = fixture.review.destination.join(changed);
        let error = fixture
            .apply(|phase| {
                if phase == PublishPhase::BeforeReopen {
                    // Receipt case remains valid JSON; its fingerprint changed.
                    let mut bytes = fs::read(&path)?;
                    bytes.push(b' ');
                    fs::write(&path, bytes)?;
                }
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.kind, SurfaceFailureKind::ZipInstallUncertain);
        assert!(path.metadata().unwrap().is_file());
        assert!(!fixture.review.stage_path.try_exists().unwrap());
        let changed_bytes = fs::read(&path).unwrap();
        fixture.refuses_repeat();
        assert_eq!(fs::read(&path).unwrap(), changed_bytes);
    }
}

#[test]
fn desktop_plan_refuses_a_save_folder_that_appears_during_staging() {
    let fixture = Fixture::new();
    let plan = plan_install(&inspect(&fixture.source).unwrap(), &fixture.parent).unwrap();
    let destination = plan.destination().to_owned();
    let stage = fixture.parent.join(&plan.stage_name);
    let save = destination.join("saves").join("slot.sav");
    // The desktop route has no attempt record; the native create-only rename
    // alone must keep a folder that appears after the last absence check.
    let error = install_plan(plan, None, |phase| {
        assert!(phase == PublishPhase::BeforeRename);
        fs::create_dir_all(save.parent().unwrap())?;
        fs::write(&save, b"older save")?;
        Ok(())
    })
    .unwrap_err();
    assert_eq!(error.kind, SurfaceFailureKind::ZipInstallUncertain);
    assert_eq!(fs::read(&save).unwrap(), b"older save");
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
    assert_eq!(fs::read_dir(save.parent().unwrap()).unwrap().count(), 1);
    // The unpublished stage is retained, never merged into the save folder.
    assert_eq!(fs::read(stage.join("archive.zip")).unwrap(), fixture.bytes);
    assert_eq!(fs::read(&fixture.source).unwrap(), fixture.bytes);
    assert_eq!(
        fs::read(fixture.parent.join("unrelated.txt")).unwrap(),
        b"keep"
    );
    assert_eq!(fs::read_dir(&fixture.parent).unwrap().count(), 3);
}
