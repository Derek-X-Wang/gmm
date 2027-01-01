//! Refusals and interruptions of a fresh installation, with generated ZIPs
//! and generated free-space measurements. No imported file is executed.

use std::fs;
use std::io::{self, Cursor, Write as _};
use std::path::PathBuf;

use tempfile::TempDir;
use zip::write::SimpleFileOptions;

use super::fresh::test_space;
use super::*;

/// Room for any fixture here.
const ROOM: u64 = 1 << 30;

struct Fixture {
    _temp: TempDir,
    source: PathBuf,
    parent: PathBuf,
    bytes: Vec<u8>,
}

impl Fixture {
    /// `change` edits the finished ZIP.
    fn new(content: &[u8], change: impl FnOnce(&mut Vec<u8>)) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let (source, parent) = (root.join("generated.zip"), root.join("parent"));
        // An earlier installation with a save, and an unrelated file.
        let earlier = parent.join("earlier game").join("saves");
        fs::create_dir_all(&earlier).unwrap();
        fs::write(earlier.join("slot.sav"), b"older save").unwrap();
        fs::write(parent.join("unrelated.txt"), b"keep").unwrap();
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("app.exe", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(content).unwrap();
        let mut bytes = zip.finish().unwrap().into_inner();
        change(&mut bytes);
        fs::write(&source, &bytes).unwrap();
        Self {
            _temp: temp,
            source,
            parent,
            bytes,
        }
    }

    fn review(&self) -> StandaloneReview {
        plan_standalone(&inspect(&self.source).unwrap(), &self.parent).unwrap()
    }

    fn confirm(&self, review: &StandaloneReview) -> CommandError {
        install_confirmed(
            &self.source,
            &self.parent,
            &review.install_id,
            &review.confirmation_sha256,
        )
        .unwrap_err()
    }

    fn preserved(&self, new_children: usize) {
        assert_eq!(fs::read(&self.source).unwrap(), self.bytes);
        let save = self.parent.join("earlier game").join("saves");
        assert_eq!(fs::read(save.join("slot.sav")).unwrap(), b"older save");
        assert_eq!(
            fs::read(self.parent.join("unrelated.txt")).unwrap(),
            b"keep"
        );
        assert_eq!(
            fs::read_dir(&self.parent).unwrap().count(),
            2 + new_children
        );
    }
}

#[test]
fn missing_or_unmeasured_space_is_refused_before_any_write() {
    let fixture = Fixture::new(b"generated", |_| {});
    let inspection = inspect(&fixture.source).unwrap();
    for measured in [Ok(0), Err(io::ErrorKind::PermissionDenied.into())] {
        test_space::set([measured]);
        let error = plan_standalone(&inspection, &fixture.parent).unwrap_err();
        assert_eq!(error.kind, SurfaceFailureKind::ZipSpaceUnavailable);
        assert!(error.message.starts_with("Nothing was written"), "{error}");
        fixture.preserved(0);
    }
    // Room at review time is no promise: confirmation measures again.
    let review = fixture.review();
    test_space::set([Ok(ROOM), Ok(0)]);
    let error = fixture.confirm(&review);
    assert_eq!(error.kind, SurfaceFailureKind::ZipSpaceUnavailable);
    assert_eq!(test_space::unused(), 0);
    fixture.preserved(0);
    // The desktop route takes the same way.
    let plan = plan_install(&inspection, &fixture.parent).unwrap();
    test_space::set([Ok(0)]);
    install(plan, true).unwrap_err();
    fixture.preserved(0);
}

#[test]
fn space_lost_after_the_copy_keeps_the_stage_and_publishes_nothing() {
    let fixture = Fixture::new(b"generated", |_| {});
    let review = fixture.review();
    // Rebuilt plan, confirmation and stage have room; extraction has none.
    test_space::set([Ok(ROOM), Ok(ROOM), Ok(ROOM), Ok(0)]);
    let error = fixture.confirm(&review);
    assert_eq!(error.kind, SurfaceFailureKind::ZipSpaceUnavailable);
    assert!(error.message.contains("before publication"), "{error}");
    assert_eq!(test_space::unused(), 0);
    assert_eq!(
        fs::read(review.stage_path.join("archive.zip")).unwrap(),
        fixture.bytes
    );
    let content = review.stage_path.join("content");
    assert_eq!(fs::read_dir(content).unwrap().count(), 0);
    assert!(!review.destination.try_exists().unwrap());
    // The attempt record and the stage.
    fixture.preserved(2);
    let error = fixture.confirm(&review);
    assert_eq!(error.kind, SurfaceFailureKind::ZipDestinationOccupied);
    fixture.preserved(2);
}

#[test]
fn a_false_declared_size_stops_extraction_without_publishing() {
    const REAL: u32 = 300_000;
    const DECLARED: u32 = 70_000;
    let fixture = Fixture::new(&vec![0; REAL as usize], |bytes| {
        let mut changed = 0;
        for at in 0..bytes.len() - 4 {
            if bytes[at..at + 4] == REAL.to_le_bytes() {
                bytes[at..at + 4].copy_from_slice(&DECLARED.to_le_bytes());
                changed += 1;
            }
        }
        assert_eq!(changed, 2, "local and central size");
    });
    let review = fixture.review();
    let error = fixture.confirm(&review);
    assert_eq!(error.kind, SurfaceFailureKind::ZipInstallUncertain);
    assert!(error.message.contains("more data than declared"), "{error}");
    let staged = review.stage_path.join("content").join("app.exe");
    assert!(fs::metadata(staged).unwrap().len() <= u64::from(DECLARED));
    assert!(!review.destination.try_exists().unwrap());
    fixture.preserved(2);
}
