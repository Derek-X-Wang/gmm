//! Generated read-only process boundary. The parent keeps the original #576
//! operation and session owner; only a description of historical bytes travels.

use super::*;
use install_play::prepare_archive::prepare_uninstall::{
    self, ArtifactEvidence, Request, SaveKnowledge, WriterScope,
};
use reinstall_archive::Mode;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

const READER_IMAGE: &str = "backup-reader-fixture.exe";
const READER: &str = "native::held_archive::cross_process::independently_reopened_backup_requires_the_same_live_owner_to_enable_next_step";
const ACK: &str = "artifact-reader-ack ";

fn reader_args() -> [OsString; 3] {
    ["--exact", READER, "--nocapture"].map(OsString::from)
}

pub(super) struct Reader {
    directory: AnchoredDir,
    image: File,
}

impl Reader {
    pub(super) fn new(output: &Path, bytes: &[u8]) -> Self {
        let parent = AnchoredDir::open(output.parent().unwrap()).unwrap();
        let directory = private::create(&parent, "independent-reader").unwrap();
        let image = private::fixtures::pin_executable(&directory, READER_IMAGE, bytes).unwrap();
        Self { directory, image }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum ReplyFault {
    None,
    Absent,
    Malformed,
    WrongChallenge,
    WrongArtifact,
    Nonzero,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadRequest {
    destination: PathBuf,
    operation: String,
    challenge: String,
    fault: ReplyFault,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    pid: u32,
    challenge: String,
    destination: PathBuf,
    operation: String,
    artifact: ArtifactEvidence,
}

// The exact source-built test role runs only in a separately launched child.
// It never opens the installation or receives the writer's archive handles,
// capture, lock, Job or session credential.
fn artifact_reader() {
    let input: ReadRequest = serde_json::from_str(&command()).unwrap();
    let operation = Ulid::from_string(&input.operation).unwrap();
    let artifact = match prepare_uninstall::reopen_artifact(&input.destination, operation) {
        Ok(artifact) => artifact,
        Err(error) => {
            marker(&format!("artifact-reader-rejected {error}"));
            panic!("independent artifact verification refused");
        }
    };
    marker(&format!(
        "artifact-reader-verified pid={} operation={operation}",
        std::process::id()
    ));
    let reply = Reply {
        pid: std::process::id(),
        challenge: if input.fault == ReplyFault::WrongChallenge {
            Ulid::new().to_string()
        } else {
            input.challenge
        },
        destination: input.destination,
        operation: input.operation,
        artifact,
    };
    match input.fault {
        ReplyFault::Absent => return,
        ReplyFault::Malformed => marker(&format!("{ACK}{{")),
        ReplyFault::WrongArtifact => {
            let mut value = serde_json::to_value(&reply).unwrap();
            value["artifact"]["record"]["archive"]["sha256"] = json!("0".repeat(64));
            marker(&format!("{ACK}{value}"));
        }
        _ => marker(&format!("{ACK}{}", serde_json::to_string(&reply).unwrap())),
    }
    assert_ne!(input.fault, ReplyFault::Nonzero, "generated reader failure");
}

pub(super) fn launch_reader(
    reader: &Reader,
    destination: &Path,
    operation: Ulid,
    fault: ReplyFault,
) -> flow::Result<ArtifactEvidence> {
    // The only executable is the pinned, byte-identical copy of the running
    // project-built test binary, outside the generated installation. Its
    // identity and private Job membership are checked before resumption.
    let directory = Path::new(reader.directory.canonical.strip_prefix(r"\\?\").unwrap());
    let exe = directory.join(READER_IMAGE);
    let identity = regular_identity(&reader.image)?;
    non_inherited(reader.image.as_raw_handle())?;
    let job = Job::create_owned();
    let (stdin, mut control) = io::pipe()?;
    let (stdout, writer) = io::pipe()?;
    let nul = File::open("NUL")?;
    let child = spawn_session_fixture(
        &exe,
        &reader_args(),
        directory,
        [stdin.as_raw_handle(), writer.as_raw_handle()],
        nul.as_raw_handle(),
        Some(job.handle()),
    );
    drop((stdin, writer, nul));
    let process = ExactProcess::pin(child.process, child.pid, identity, &job);
    assert_ne!(process.pid, std::process::id());
    non_inherited(process.handle.as_raw_handle())?;
    let lines = spawn_line_reader(stdout);
    let input = ReadRequest {
        destination: destination.to_owned(),
        operation: operation.to_string(),
        challenge: Ulid::new().to_string(),
        fault,
    };
    resume(&child.thread);
    writeln!(control, "{}", serde_json::to_string(&input)?)?;
    drop(control);
    if wait_handle(process.handle.as_raw_handle(), TIMEOUT) != WAIT_OBJECT_0 {
        return Err("independent reader did not exit".into());
    }
    let status = process.observe(&job)?;
    let mut replies = Vec::new();
    let expected_marker = format!(
        "artifact-reader-verified pid={} operation={operation}",
        process.pid
    );
    let mut verified = 0;
    let mut rejected = false;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(line) => {
                if let Some(reply) = line.strip_prefix(ACK) {
                    replies.push(reply.to_owned());
                } else if line == expected_marker {
                    verified += 1;
                    evidence(&line);
                } else if line.starts_with("artifact-reader-rejected ") {
                    rejected = true;
                    evidence(&line);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(error) => return Err(error.into()),
        }
    }
    evidence(&format!(
        "independent-reader parent={} child={} operation={operation} status={status:?} verified={verified} rejected={rejected} replies={}",
        std::process::id(), process.pid, replies.len()
    ));
    if status != RootState::ExitedCleanly {
        return Err(if rejected {
            "independent reader rejected artifact"
        } else {
            "independent reader process failed"
        }
        .into());
    }
    let [reply] = replies.as_slice() else {
        return Err("missing or repeated independent acknowledgement".into());
    };
    let reply: Reply =
        serde_json::from_str(reply).map_err(|_| "malformed independent acknowledgement")?;
    if verified != 1
        || reply.pid != process.pid
        || reply.challenge != input.challenge
        || reply.destination != input.destination
        || reply.operation != input.operation
    {
        return Err("independent acknowledgement binding differs".into());
    }
    Ok(reply.artifact)
}

fn request<'a>(child: &'a Path, destination: &'a Path, mode: Mode) -> Request<'a> {
    Request {
        installation: child,
        destination,
        mode,
        save: SaveKnowledge::Selected("content/saves"),
    }
}

pub(super) fn inventory(output: &Path) -> BTreeMap<String, (Fingerprint, Vec<u8>)> {
    names(output)
        .into_iter()
        .map(|name| {
            let file = read_file(&output.join(&name));
            (name, file)
        })
        .collect()
}

fn portable_only(path: &Path, expected: &Fingerprint) {
    // The standalone CLI is built by the ordinary workspace build. Its public
    // portable preview deliberately has no completion or owner assessment.
    let exe = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/gmm-cli.exe");
    let directory = path.parent().unwrap();
    let before = inventory(directory);
    let profile = directory.parent().unwrap().join("unused-cli-profile");
    let output = std::process::Command::new(exe)
        .current_dir(directory)
        .env("HOME", &profile)
        .env("XDG_DATA_HOME", &profile)
        .env("APPDATA", &profile)
        .env("LOCALAPPDATA", &profile)
        .args(["zip-archive-show", "--archive"])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["ok"], true);
    let result = &reply["result"];
    assert_eq!(result["archiveSha256"], expected.sha256);
    assert_eq!(result["payloadVerified"], true);
    assert_eq!(result["provenance"], "artifactOnly");
    assert_eq!(result["completionEvidence"], "notAssessed");
    assert_eq!(result["sessionState"], "notAssessed");
    assert_eq!(result["removalAuthority"], false);
    assert_eq!(inventory(directory), before);
    assert_eq!(
        fs::symlink_metadata(profile).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    evidence("portable CLI verified bytes with removalAuthority=false");
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CaseFault {
    None,
    Replace,
    Corrupt,
    Reader(ReplyFault),
    ReplaceAfterReply,
    ReplaceCompletion,
    OwnerLost,
}

fn replace(output: &AnchoredDir, path: &Path) {
    let (before, bytes) = read_file(path);
    let name = path.file_name().unwrap().to_str().unwrap();
    let retained = format!("retained-{name}");
    output
        .rename_no_overwrite(name, before.identity, false, &retained)
        .unwrap();
    let replacement = private::write_file(output, name, &bytes).unwrap();
    assert_ne!(replacement.identity, before.identity);
    assert_eq!(read_file(&output.path.join(retained)), (before, bytes));
}

pub(super) fn after_drain(
    child: &Path,
    output: &Path,
    image: &[u8],
    observe: &mut impl FnMut(&Path) -> flow::Result<u64>,
    lock: &RefCell<Option<Lock>>,
) {
    let dir = AnchoredDir::open(output).unwrap();
    let before = inventory(output);
    // Explicit skip must never enter the writer, reader, or enable callback.
    prepare_uninstall::prepare_independent(
        None,
        |_| panic!("skip observed authority"),
        |_| panic!("skip reviewed archive"),
        |_, _| panic!("skip reached writer"),
        |_, _| panic!("skip reached verifier"),
        WriterScope::Unverified,
        |_| panic!("skip enabled next step"),
    )
    .unwrap();
    assert_eq!(inventory(output), before);
    evidence("independent backup explicit skip: no fake enable");

    // NTFS case aliases must never replace an existing user-selected name.
    let occupied = output.join("EXISTING.zip");
    assert!(prepare_uninstall::prepare_independent(
        Some(request(child, &occupied, Mode::GameAndSave)),
        &mut *observe,
        |_| panic!("occupied alias reached review"),
        |_, _| panic!("occupied alias reached writer"),
        |_, _| panic!("occupied alias reached verifier"),
        WriterScope::DrainedGenerated,
        |_| panic!("occupied alias enabled next step"),
    )
    .is_err());
    assert_eq!(inventory(output), before);
    evidence("independent backup occupied case alias: preserved, no fake enable");

    let reader = Reader::new(output, image);
    for (name, mode, fault, expected_error) in [
        ("full.zip", Mode::GameAndSave, CaseFault::None, None),
        ("saves.zip", Mode::SaveOnly, CaseFault::None, None),
        (
            "replaced.zip",
            Mode::SaveOnly,
            CaseFault::Replace,
            Some("reader rejected artifact"),
        ),
        (
            "corrupt.zip",
            Mode::SaveOnly,
            CaseFault::Corrupt,
            Some("reader rejected artifact"),
        ),
        (
            "absent.zip",
            Mode::SaveOnly,
            CaseFault::Reader(ReplyFault::Absent),
            Some("missing or repeated independent acknowledgement"),
        ),
        (
            "malformed.zip",
            Mode::SaveOnly,
            CaseFault::Reader(ReplyFault::Malformed),
            Some("malformed independent acknowledgement"),
        ),
        (
            "wrong-challenge.zip",
            Mode::SaveOnly,
            CaseFault::Reader(ReplyFault::WrongChallenge),
            Some("acknowledgement binding differs"),
        ),
        (
            "wrong-artifact.zip",
            Mode::SaveOnly,
            CaseFault::Reader(ReplyFault::WrongArtifact),
            Some("independent reply differs from this preparation"),
        ),
        (
            "replaced-completion.zip",
            Mode::SaveOnly,
            CaseFault::ReplaceCompletion,
            Some("independent reply differs from this preparation"),
        ),
        (
            "nonzero.zip",
            Mode::SaveOnly,
            CaseFault::Reader(ReplyFault::Nonzero),
            Some("reader process failed"),
        ),
        (
            "late-replacement.zip",
            Mode::SaveOnly,
            CaseFault::ReplaceAfterReply,
            Some("archive identity or bytes differ"),
        ),
        (
            "lost-owner.zip",
            Mode::SaveOnly,
            CaseFault::OwnerLost,
            Some("held archive observation refused"),
        ),
    ] {
        let prior = inventory(output);
        let destination = output.join(name);
        let mut enabled = Vec::new();
        let mut reopened = None;
        let mut committed = None;
        let result = prepare_uninstall::prepare_independent(
            Some(request(child, &destination, mode)),
            &mut *observe,
            |review| {
                assert_eq!(review.installation, child);
                assert_eq!(review.destination, destination);
                assert_eq!(review.mode, mode);
                assert_eq!(
                    review.current.session,
                    crate::uninstall_guard::Session::Idle(1)
                );
                assert_eq!(review.destination_directory, dir.identity);
                Ok(true)
            },
            |_, _| Ok(()),
            |path, operation| {
                assert_eq!(path, destination);
                // Each write-capable probe must succeed after the writer's
                // final handles closed. No archive handle is passed to the
                // reader; its inherited list is only stdin/stdout/NUL.
                for file in [
                    path.to_owned(),
                    output.join(format!("prepare-{operation}.json")),
                    output.join(format!("complete-{operation}.json")),
                ] {
                    drop(fs::OpenOptions::new().write(true).open(&file).unwrap());
                }
                let (fingerprint, bytes) = read_file(path);
                assert_payload(
                    if mode == Mode::GameAndSave {
                        "game-and-save"
                    } else {
                        "save-only"
                    },
                    &bytes,
                    image,
                );
                committed = Some((operation, fingerprint.clone()));
                evidence(&format!(
                    "independent writer closed operation={operation} sha256={}",
                    fingerprint.sha256
                ));
                match fault {
                    CaseFault::Replace => replace(&dir, path),
                    CaseFault::Corrupt => fs::write(path, b"generated corrupt archive").unwrap(),
                    CaseFault::ReplaceCompletion => {
                        replace(&dir, &output.join(format!("complete-{operation}.json")))
                    }
                    _ => {}
                }
                let reply_fault = match fault {
                    CaseFault::Reader(value) => value,
                    _ => ReplyFault::None,
                };
                let reply = launch_reader(&reader, path, operation, reply_fault)?;
                reopened = Some(operation);
                if fault == CaseFault::ReplaceAfterReply {
                    replace(&dir, path);
                }
                if fault == CaseFault::OwnerLost {
                    // Release the actual retained owner only after a positive
                    // reply. A completed pair still verifies, but no new owner
                    // is acquired and no session permission crosses the pipe.
                    drop(lock.borrow_mut().take().unwrap());
                    evidence("independent reader acknowledged; original owner released");
                }
                Ok(reply)
            },
            WriterScope::DrainedGenerated,
            |notice| {
                lock.borrow()
                    .as_ref()
                    .unwrap()
                    .verify(&AnchoredDir::open(child).unwrap())
                    .unwrap();
                assert_eq!(notice.destination, destination);
                assert_eq!(notice.mode, mode);
                assert!(fs::OpenOptions::new()
                    .write(true)
                    .open(&destination)
                    .is_err());
                enabled.push(notice);
            },
        );
        let (operation, fingerprint) = committed.unwrap();
        if let Some(error) = expected_error {
            let actual = result.unwrap_err().to_string();
            assert!(actual.contains(error), "{fault:?}: {actual}");
            assert!(enabled.is_empty());
        } else {
            result.unwrap();
            assert_eq!(enabled.len(), 1);
            assert_eq!(enabled[0].operation, operation);
            assert_eq!(enabled[0].archive, fingerprint);
        }
        assert_eq!(
            reopened.is_some(),
            matches!(
                fault,
                CaseFault::None
                    | CaseFault::OwnerLost
                    | CaseFault::ReplaceAfterReply
                    | CaseFault::ReplaceCompletion
                    | CaseFault::Reader(ReplyFault::WrongArtifact)
            )
        );
        let mut expected_names: Vec<_> = prior.keys().cloned().collect();
        expected_names.extend([
            name.to_owned(),
            format!("prepare-{operation}.json"),
            format!("complete-{operation}.json"),
        ]);
        if matches!(fault, CaseFault::Replace | CaseFault::ReplaceAfterReply) {
            expected_names.push(format!("retained-{name}"));
        } else if fault == CaseFault::ReplaceCompletion {
            expected_names.push(format!("retained-complete-{operation}.json"));
        }
        expected_names.sort();
        assert_eq!(names(output), expected_names);
        for (prior_name, value) in prior {
            assert_eq!(read_file(&output.join(prior_name)), value);
        }
        // Completed history survives the failed authority check. A byte-copy
        // replacement remains portable, but its local completion must refuse.
        if matches!(fault, CaseFault::OwnerLost | CaseFault::Replace) {
            portable_only(&destination, &fingerprint);
        }
        if fault == CaseFault::OwnerLost {
            assert!(launch_reader(&reader, &destination, operation, ReplyFault::None).is_ok());
            let prior = inventory(output);
            assert!(prepare_uninstall::prepare_independent(
                Some(request(child, &output.join("after-loss.zip"), mode)),
                &mut *observe,
                |_| panic!("lost owner reached review"),
                |_, _| panic!("lost owner reached writer"),
                |_, _| panic!("lost owner reached verifier"),
                WriterScope::DrainedGenerated,
                |_| panic!("historical reply enabled next step"),
            )
            .is_err());
            assert_eq!(inventory(output), prior);
        }
        evidence(&format!(
            "independent backup {fault:?} {mode:?} operation={operation} fake-enable-count={}",
            enabled.len()
        ));
    }
}

#[test]
fn independently_reopened_backup_requires_the_same_live_owner_to_enable_next_step() {
    // Ordinary Cargo test execution is the controller. Only the fixed,
    // separately created image may enter the inert private-pipe reader role.
    if std::env::current_exe().unwrap().file_name().unwrap() == READER_IMAGE {
        assert!(std::env::args_os().skip(1).eq(reader_args()));
        artifact_reader();
        return;
    }
    held_case("save-only", false, Some(Case::CrossProcess));
}
