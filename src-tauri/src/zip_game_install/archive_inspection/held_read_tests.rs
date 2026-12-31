//! Generated acceptance of an already-open file. Acquisition and locality
//! are assumptions of this test, outside the reader's evidence.

use std::cell::Cell;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Seek as _, SeekFrom};
use std::os::windows::io::{AsRawHandle as _, RawHandle};
use std::path::PathBuf;
use std::time::SystemTime;

use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, SYNCHRONIZE,
};

use crate::zip_game_install::{
    common::{Held, OPEN_FILE},
    reinstall_archive::{self, Mode, Payload, VerifiedArchive},
    test_archive_fixture::{generated_archive, PAYLOAD},
    windows_files::{
        handle_info, normalized_handle_path, ntstatus_to_io, read_open_regular,
        regular_identity_from_info, sha256_hex, FileIdentity, Fingerprint, FILE_READ_DATA,
    },
    Result,
};

const UNAVAILABLE: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;

fn check_metadata(info: &BY_HANDLE_FILE_INFORMATION, expected: FileIdentity) -> Result<()> {
    if info.dwFileAttributes & UNAVAILABLE != 0 {
        return Err("held file is unavailable".into());
    }
    if regular_identity_from_info(info)? != expected {
        return Err("held file has the wrong identity".into());
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct ReadObservation {
    handle: RawHandle,
    before_rewind: u64,
    start: u64,
    end: u64,
}

#[derive(Default)]
struct Trace {
    checks: usize,
    reads: Vec<ReadObservation>,
    parses: usize,
    // A refusal at a given metadata check, injected as an inert value only.
    inert: Option<(usize, io::Result<BY_HANDLE_FILE_INFORMATION>)>,
}

impl Trace {
    fn check(&mut self, file: &File, expected: FileIdentity) -> Result<()> {
        self.checks += 1;
        check_metadata(&handle_info(file)?, expected)?;
        if self
            .inert
            .as_ref()
            .is_some_and(|(at, _)| *at == self.checks)
        {
            check_metadata(&self.inert.take().unwrap().1?, expected)?;
        }
        Ok(())
    }
}

fn read_pass(
    mut file: &File,
    expected: &Fingerprint,
    trace: &mut Trace,
) -> Result<(Fingerprint, Vec<u8>)> {
    trace.check(file, expected.identity)?;
    let before_rewind = file.stream_position()?;
    file.rewind()?;
    let start = file.stream_position()?;
    let result = read_open_regular(file);
    trace.reads.push(ReadObservation {
        handle: file.as_raw_handle(),
        before_rewind,
        start,
        end: file.stream_position()?,
    });
    trace.check(file, expected.identity)?;
    let (actual, bytes) = result?;
    if actual != *expected {
        return Err("held file fingerprint differs from the reviewed fingerprint".into());
    }
    Ok((actual, bytes))
}

// No name, opener, writer, layout, cached input bytes or owned file enters
// this seam. The trace records observations only; it cannot read payloads.
fn verify_save_only(
    file: &File,
    expected: &Fingerprint,
    trace: &mut Trace,
) -> Result<(VerifiedArchive, Vec<u8>)> {
    let first = read_pass(file, expected, trace)?;
    trace.parses += 1;
    let verified = reinstall_archive::read(&first.1)?;
    if verified.manifest.mode != Mode::SaveOnly || verified.digest != expected.sha256 {
        return Err("expected the reviewed save-only archive".into());
    }
    let second = read_pass(file, expected, trace)?;
    if first != second {
        return Err("held archive changed between reads".into());
    }
    Ok((verified, second.1))
}

const NAME: &str = "generated.zip";

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    bytes: Vec<u8>,
    acquisitions: Cell<usize>,
}

impl Fixture {
    fn new(mode: Mode) -> Self {
        Self::from_bytes(generated_archive(mode, "data.dat"))
    }

    fn from_bytes(bytes: Vec<u8>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let canonical = fs::canonicalize(temp.path()).unwrap();
        let root = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        fs::write(root.join(NAME), &bytes).unwrap();
        Self {
            _temp: temp,
            root,
            bytes,
            acquisitions: Cell::new(0),
        }
    }

    // Test-owned ordinary local fixture only. Hold the parent chain, and
    // acquire its known simple leaf once. This is not an acquisition proof.
    fn acquire(&self) -> (Held, File) {
        let held = Held::open(&self.root).unwrap();
        self.acquisitions.set(self.acquisitions.get() + 1);
        let file = held
            .dir
            .nt_open_relative(
                NAME,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ,
                OPEN_FILE,
            )
            .map_err(ntstatus_to_io)
            .unwrap();
        assert_eq!(
            PathBuf::from(normalized_handle_path(&file).unwrap()),
            held.dir.path.join(NAME)
        );
        (held, file)
    }

    fn pin(&self, file: &File) -> Fingerprint {
        Fingerprint {
            identity: regular_identity_from_info(&handle_info(file).unwrap()).unwrap(),
            sha256: sha256_hex(&self.bytes),
        }
    }

    // Enumerate fixture names independently, but inspect the payload file
    // through the existing handle. Do not reopen the leaf for the snapshot.
    fn snapshot(&self, file: &File) -> Snapshot {
        let mut names: Vec<_> = fs::read_dir(&self.root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        let info = handle_info(file).unwrap();
        let metadata = file.metadata().unwrap();
        Snapshot {
            names,
            identity: regular_identity_from_info(&info).unwrap(),
            attributes: info.dwFileAttributes,
            links: info.nNumberOfLinks,
            length: metadata.len(),
            modified: metadata.modified().unwrap(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    names: Vec<OsString>,
    identity: FileIdentity,
    attributes: u32,
    links: u32,
    length: u64,
    modified: SystemTime,
}

fn at_eof(mut file: &File, bytes: &[u8]) {
    assert_eq!(file.seek(SeekFrom::End(0)).unwrap(), bytes.len() as u64);
}

#[test]
fn generated_save_zip_is_read_twice_on_one_borrowed_file() {
    let fixture = Fixture::new(Mode::SaveOnly);
    let (_held, file) = fixture.acquire();
    let pin = fixture.pin(&file);
    let before = fixture.snapshot(&file);
    assert_eq!(before.names, vec![OsString::from(NAME)]);
    assert_eq!(before.length, fixture.bytes.len() as u64);
    at_eof(&file, &fixture.bytes);
    let mut trace = Trace::default();

    let (archive, bytes) = verify_save_only(&file, &pin, &mut trace).unwrap();

    assert_eq!(trace.checks, 4);
    assert_eq!(trace.parses, 1);
    assert_eq!(
        trace.reads,
        (0..2)
            .map(|_| ReadObservation {
                handle: file.as_raw_handle(),
                before_rewind: fixture.bytes.len() as u64,
                start: 0,
                end: fixture.bytes.len() as u64,
            })
            .collect::<Vec<_>>()
    );
    assert_eq!(fixture.acquisitions.get(), 1);
    assert_eq!(archive.digest, pin.sha256);
    assert_eq!(archive.manifest.mode, Mode::SaveOnly);
    assert_eq!(archive.payload().len(), 2);
    assert_eq!(archive.payload().get("save"), Some(&Payload::Directory));
    assert_eq!(
        archive.payload().get("save/slot.dat"),
        Some(&Payload::File(PAYLOAD.to_vec()))
    );
    // The first exact read had to equal the second, and the second equals
    // the original fixture bytes. Snapshot reads no extra payload bytes.
    assert_eq!(bytes, fixture.bytes);
    assert_eq!(fixture.snapshot(&file), before);
}

#[test]
fn equal_bytes_on_another_file_are_not_the_reviewed_identity() {
    let first = Fixture::new(Mode::SaveOnly);
    let second = Fixture::from_bytes(first.bytes.clone());
    let (_first_held, first_file) = first.acquire();
    let (_second_held, second_file) = second.acquire();
    let pin = first.pin(&first_file);
    let other = second.pin(&second_file);
    assert_eq!(first.bytes, second.bytes);
    assert_eq!(pin.sha256, other.sha256);
    assert_ne!(pin.identity, other.identity);
    at_eof(&second_file, &second.bytes);
    let before = second.snapshot(&second_file);
    let mut trace = Trace::default();

    let error = verify_save_only(&second_file, &pin, &mut trace).unwrap_err();

    assert_eq!(error.to_string(), "held file has the wrong identity");
    assert!(trace.reads.is_empty());
    assert_eq!(trace.parses, 0);
    assert_eq!(trace.checks, 1);
    assert_eq!(first.acquisitions.get(), 1);
    assert_eq!(second.acquisitions.get(), 1);
    assert_eq!(second.snapshot(&second_file), before);
}

#[test]
fn wrong_digest_and_wrong_mode_release_no_evidence() {
    let save = Fixture::new(Mode::SaveOnly);
    let (_held, file) = save.acquire();
    let mut pin = save.pin(&file);
    pin.sha256 = "0".repeat(64);
    let before = save.snapshot(&file);
    at_eof(&file, &save.bytes);
    let mut trace = Trace::default();
    let error = verify_save_only(&file, &pin, &mut trace).unwrap_err();
    assert_eq!(
        error.to_string(),
        "held file fingerprint differs from the reviewed fingerprint"
    );
    assert_eq!(trace.reads.len(), 1);
    assert_eq!(trace.parses, 0);
    assert_eq!(trace.checks, 2);
    assert_eq!(save.snapshot(&file), before);
    assert_eq!(save.acquisitions.get(), 1);

    let game = Fixture::new(Mode::GameAndSave);
    let (_game_held, game_file) = game.acquire();
    let pin = game.pin(&game_file);
    let before = game.snapshot(&game_file);
    at_eof(&game_file, &game.bytes);
    let mut trace = Trace::default();
    let error = verify_save_only(&game_file, &pin, &mut trace).unwrap_err();
    assert_eq!(error.to_string(), "expected the reviewed save-only archive");
    assert_eq!(trace.reads.len(), 1);
    assert_eq!(trace.parses, 1);
    assert_eq!(trace.checks, 2);
    assert_eq!(game.snapshot(&game_file), before);
    assert_eq!(game.acquisitions.get(), 1);
}

#[test]
fn inert_metadata_refusals_stop_at_each_pass_boundary() {
    let fixture = Fixture::new(Mode::SaveOnly);
    let (_held, file) = fixture.acquire();
    let pin = fixture.pin(&file);
    let before = fixture.snapshot(&file);
    let ordinary = handle_info(&file).unwrap();

    for (at, expected_reads, expected_parses) in [(1, 0, 0), (2, 1, 0), (3, 1, 1), (4, 2, 1)] {
        let mut cases = Vec::new();
        cases.push((
            Err(io::Error::other("synthetic unavailable metadata")),
            "synthetic unavailable metadata",
        ));
        for flag in [
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT,
        ] {
            let mut info = ordinary;
            info.dwFileAttributes |= flag;
            let reason = if flag & UNAVAILABLE != 0 {
                "held file is unavailable"
            } else {
                "expected one regular, non-reparse, single-link file"
            };
            cases.push((Ok(info), reason));
        }
        for links in [0, 2] {
            let mut info = ordinary;
            info.nNumberOfLinks = links;
            cases.push((
                Ok(info),
                "expected one regular, non-reparse, single-link file",
            ));
        }
        let mut changed = ordinary;
        changed.nFileIndexLow ^= 1;
        cases.push((Ok(changed), "held file has the wrong identity"));

        for (inert, reason) in cases {
            at_eof(&file, &fixture.bytes);
            let mut trace = Trace {
                inert: Some((at, inert)),
                ..Trace::default()
            };
            let error = verify_save_only(&file, &pin, &mut trace).unwrap_err();
            assert_eq!(error.to_string(), reason);
            assert!(trace.inert.is_none());
            assert_eq!(trace.checks, at);
            assert_eq!(trace.reads.len(), expected_reads);
            assert_eq!(trace.parses, expected_parses);
        }
    }
    assert_eq!(fixture.acquisitions.get(), 1);
    assert_eq!(fixture.snapshot(&file), before);
}
