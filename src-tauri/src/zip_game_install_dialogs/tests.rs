use super::*;
use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{Cursor, Write as _};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

struct Fixture {
    _temp: TempDir,
    source: PathBuf,
    parent: PathBuf,
    original: Vec<u8>,
    gate: Mutex<()>,
}

impl Fixture {
    fn new(entries: &[(&str, &[u8])]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let canonical = fs::canonicalize(temp.path()).unwrap();
        let root = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let source = root.join("generated.zip");
        let parent = root.join("chosen folder");
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, bytes) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let original = zip.finish().unwrap().into_inner();
        fs::write(&source, &original).unwrap();
        fs::create_dir(&parent).unwrap();
        fs::write(parent.join("unrelated.txt"), b"keep").unwrap();
        Self {
            _temp: temp,
            source,
            parent,
            original,
            gate: Mutex::new(()),
        }
    }

    fn assert_preserved(&self, installations: usize) {
        assert_eq!(fs::read(&self.source).unwrap(), self.original);
        assert_eq!(
            fs::read(self.parent.join("unrelated.txt")).unwrap(),
            b"keep"
        );
        assert_eq!(
            fs::read_dir(&self.parent).unwrap().count(),
            installations + 1
        );
        assert_eq!(
            fs::read_dir(self.source.parent().unwrap()).unwrap().count(),
            2
        );
    }

    fn run_install(
        &self,
        mut confirm: impl FnMut(Ticket, &str) -> Reply,
    ) -> CommandResult<Option<InstallationView>> {
        Flow::begin(
            Fake::new(|ticket, prompt| match prompt {
                Prompt::Source => path_reply(ticket, Some(self.source.clone())),
                Prompt::Parent(None) => path_reply(ticket, Some(self.parent.clone())),
                Prompt::Confirm(message) => confirm(ticket, &message),
                Prompt::Executable(_) | Prompt::Parent(Some(_)) => panic!("unexpected picker"),
            }),
            &self.gate,
        )?
        .install(None)
    }

    fn install(&self) -> InstallationView {
        self.run_install(|ticket, _| confirmed(ticket, true))
            .unwrap()
            .unwrap()
    }
}

struct Fake<F>(F);

impl<F> Fake<F>
where
    F: FnMut(Ticket, Prompt) -> Reply,
{
    fn new(ask: F) -> Self {
        Self(ask)
    }
}

impl<F> Dialogs for Fake<F>
where
    F: FnMut(Ticket, Prompt) -> Reply,
{
    fn window_id(&self) -> CommandResult<usize> {
        Ok(42)
    }

    fn ask(&mut self, ticket: Ticket, prompt: Prompt) -> CommandResult<Reply> {
        Ok((self.0)(ticket, prompt))
    }
}

fn path_reply(ticket: Ticket, path: Option<PathBuf>) -> Reply {
    Reply {
        ticket,
        answer: Answer::Path(path),
    }
}

fn confirmed(ticket: Ticket, yes: bool) -> Reply {
    Reply {
        ticket,
        answer: Answer::Confirmed(yes),
    }
}

fn shown_destination(message: &str) -> PathBuf {
    let (_, tail) = message.split_once("\n\nDestination:\n").unwrap();
    let (destination, _) = tail.split_once("\n\n").unwrap();
    PathBuf::from(destination)
}

#[test]
fn exact_native_confirmation_consumes_the_displayed_plan_once() {
    let fixture = Fixture::new(&[("app.exe", b"inert bytes"), ("note.txt", b"data")]);
    let displayed = RefCell::new(None);
    let result = fixture
        .run_install(|ticket, message| {
            fixture.assert_preserved(0);
            assert!(message.contains(&format!("Source:\n{}\n\n", fixture.source.display())));
            assert!(message.contains("2 files, 0 directories, 1 EXE candidates."));
            let destination = shown_destination(message);
            assert_eq!(destination.parent(), Some(fixture.parent.as_path()));
            assert!(!destination.exists());
            *displayed.borrow_mut() = Some(destination);
            confirmed(ticket, true)
        })
        .unwrap()
        .unwrap();
    let destination = displayed.into_inner().unwrap();
    assert_eq!(result.installation(), destination);
    assert_eq!(result.selected(), Some("app.exe"));
    assert_eq!(
        fs::read(destination.join("archive.zip")).unwrap(),
        fixture.original
    );
    assert_eq!(
        fs::read(destination.join("content").join("app.exe")).unwrap(),
        b"inert bytes"
    );
    assert_eq!(
        zip_game_install::reopen(&destination).unwrap().selected(),
        Some("app.exe")
    );
    fixture.assert_preserved(1);
}

#[test]
fn valid_parent_hint_does_not_replace_the_actual_chosen_parent() {
    let fixture = Fixture::new(&[("app.exe", b"inert")]);
    let previous = Fixture::new(&[("old.txt", b"inert")]);
    let displayed = RefCell::new(None);
    let result = Flow::begin(
        Fake::new(|ticket, prompt| match prompt {
            Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
            Prompt::Parent(hint) => {
                assert_eq!(hint, Some(previous.parent.clone()));
                path_reply(ticket, Some(fixture.parent.clone()))
            }
            Prompt::Confirm(message) => {
                let destination = shown_destination(&message);
                assert_eq!(destination.parent(), Some(fixture.parent.as_path()));
                *displayed.borrow_mut() = Some(destination);
                confirmed(ticket, true)
            }
            Prompt::Executable(_) => panic!("unexpected EXE picker"),
        }),
        &fixture.gate,
    )
    .unwrap()
    .install(Some(previous.parent.clone()))
    .unwrap()
    .unwrap();
    assert_eq!(result.installation(), displayed.into_inner().unwrap());
    assert_eq!(
        zip_game_install::reopen(result.installation())
            .unwrap()
            .selected(),
        Some("app.exe")
    );
    fixture.assert_preserved(1);
    previous.assert_preserved(0);
}

#[test]
fn invalid_parent_hint_uses_the_ordinary_picker_and_cancel_stops() {
    let fixture = Fixture::new(&[("app.exe", b"inert")]);
    let previous = Fixture::new(&[("old.txt", b"inert")]);
    for (hint, expected) in [
        (fixture.parent.join("missing"), None),
        (previous.parent.clone(), Some(previous.parent.clone())),
    ] {
        let result = Flow::begin(
            Fake::new(|ticket, prompt| match prompt {
                Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
                Prompt::Parent(hint) => {
                    assert_eq!(hint, expected);
                    path_reply(ticket, None)
                }
                _ => panic!("the install continued after parent cancellation"),
            }),
            &fixture.gate,
        )
        .unwrap()
        .install(Some(hint))
        .unwrap();
        assert!(result.is_none());
        fixture.assert_preserved(0);
        previous.assert_preserved(0);
    }
}

#[test]
fn cancel_at_each_prompt_writes_nothing_and_a_fresh_retry_works() {
    let fixture = Fixture::new(&[("app.exe", b"inert")]);
    for stop in 0..3 {
        let mut step = 0;
        let canceled = Flow::begin(
            Fake::new(|ticket, prompt| {
                let current = step;
                step += 1;
                match prompt {
                    Prompt::Source if current == stop => path_reply(ticket, None),
                    Prompt::Parent(None) if current == stop => path_reply(ticket, None),
                    Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
                    Prompt::Parent(None) => path_reply(ticket, Some(fixture.parent.clone())),
                    Prompt::Confirm(_) if current == stop => confirmed(ticket, false),
                    _ => panic!("the dialog sequence continued after cancellation"),
                }
            }),
            &fixture.gate,
        )
        .unwrap()
        .install(None)
        .unwrap();
        assert!(canceled.is_none());
        assert_eq!(step, stop + 1);
        fixture.assert_preserved(0);
    }
    fixture.install();
    fixture.assert_preserved(1);
}

#[test]
fn stale_cross_window_and_duplicate_prompt_replies_cannot_install() {
    let fixture = Fixture::new(&[("app.exe", b"inert")]);
    let old = Cell::new(None);
    assert!(fixture
        .run_install(|ticket, _| {
            old.set(Some(ticket));
            confirmed(ticket, false)
        })
        .unwrap()
        .is_none());
    assert!(fixture
        .run_install(|_, _| confirmed(old.get().unwrap(), true))
        .is_err());
    fixture.assert_preserved(0);
    assert!(fixture
        .run_install(|mut ticket, _| {
            ticket.window += 1;
            confirmed(ticket, true)
        })
        .is_err());
    fixture.assert_preserved(0);
    let prior = Cell::new(None);
    let result = Flow::begin(
        Fake::new(|ticket, prompt| match prompt {
            Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
            Prompt::Parent(None) => {
                prior.set(Some(ticket));
                path_reply(ticket, Some(fixture.parent.clone()))
            }
            Prompt::Confirm(_) => confirmed(prior.get().unwrap(), true),
            Prompt::Executable(_) | Prompt::Parent(Some(_)) => panic!("unexpected picker"),
        }),
        &fixture.gate,
    )
    .unwrap()
    .install(None);
    assert!(result.is_err());
    fixture.assert_preserved(0);
    let accepted = Cell::new(None);
    fixture
        .run_install(|ticket, _| {
            accepted.set(Some(ticket));
            confirmed(ticket, true)
        })
        .unwrap()
        .unwrap();
    // A duplicate affirmative response to an already consumed plan cannot
    // publish another installation.
    assert!(fixture
        .run_install(|_, _| confirmed(accepted.get().unwrap(), true))
        .is_err());
    fixture.assert_preserved(1);
}

#[test]
fn overlapping_requests_and_changed_window_are_refused() {
    let fixture = Fixture::new(&[("app.exe", b"inert")]);
    let active = fixture.gate.lock().unwrap();
    assert!(fixture
        .run_install(|_, _| panic!("busy interaction opened a dialog"))
        .is_err());
    drop(active);

    struct ChangedWindow<'a> {
        fixture: &'a Fixture,
        window: usize,
    }
    impl Dialogs for ChangedWindow<'_> {
        fn window_id(&self) -> CommandResult<usize> {
            Ok(self.window)
        }
        fn ask(&mut self, ticket: Ticket, prompt: Prompt) -> CommandResult<Reply> {
            Ok(match prompt {
                Prompt::Source => path_reply(ticket, Some(self.fixture.source.clone())),
                Prompt::Parent(None) => path_reply(ticket, Some(self.fixture.parent.clone())),
                Prompt::Confirm(_) => {
                    self.window += 1;
                    confirmed(ticket, true)
                }
                Prompt::Executable(_) | Prompt::Parent(Some(_)) => panic!("unexpected picker"),
            })
        }
    }

    assert!(Flow::begin(
        ChangedWindow {
            fixture: &fixture,
            window: 42
        },
        &fixture.gate,
    )
    .unwrap()
    .install(None)
    .is_err());
    fixture.assert_preserved(0);
    fixture.install();
    fixture.assert_preserved(1);
}

#[test]
fn confirmation_rechecks_the_source_and_destination_before_writing() {
    let fixture = Fixture::new(&[("app.exe", b"inert")]);
    assert!(fixture
        .run_install(|ticket, _| {
            fs::write(&fixture.source, b"changed source").unwrap();
            confirmed(ticket, true)
        })
        .is_err());
    fs::write(&fixture.source, &fixture.original).unwrap();
    fixture.assert_preserved(0);
    assert!(fixture
        .run_install(|ticket, message| {
            let occupied = shown_destination(message);
            fs::create_dir(&occupied).unwrap();
            fs::write(occupied.join("sentinel.txt"), b"keep").unwrap();
            confirmed(ticket, true)
        })
        .is_err());
    fixture.assert_preserved(1);
    let occupied = fs::read_dir(&fixture.parent)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("sentinel.txt").exists())
        .unwrap();
    assert_eq!(fs::read(occupied.join("sentinel.txt")).unwrap(), b"keep");
}

#[test]
fn executable_picker_uses_the_reopened_receipt_and_can_retry_after_cancel() {
    let fixture = Fixture::new(&[
        ("one.exe", b"one"),
        ("bin/two.EXE", b"two"),
        ("note.txt", b"text"),
    ]);
    let installed = fixture.install();
    let content = installed.installation().join("content");
    let selection = installed.installation().join("zip-selection-v1.json");

    let choose = |path: Option<PathBuf>| {
        Flow::begin(
            Fake::new(|ticket, prompt| match prompt {
                Prompt::Executable(root) => {
                    assert_eq!(root, content);
                    path_reply(ticket, path.clone())
                }
                _ => panic!("unexpected prompt"),
            }),
            &fixture.gate,
        )
        .unwrap()
        .choose_executable(&installed)
    };
    assert_eq!(choose(None).unwrap().selected(), None);
    assert!(!selection.exists());
    assert!(choose(Some(fixture.source.clone())).is_err());
    assert!(choose(Some(content.join("ONE.EXE"))).is_err());
    assert!(choose(Some(content.join("note.txt"))).is_err());
    assert!(!selection.exists());
    let view = choose(Some(content.join("bin").join("two.EXE"))).unwrap();
    assert_eq!(view.selected(), Some("bin/two.EXE"));
    assert_eq!(
        zip_game_install::reopen(installed.installation())
            .unwrap()
            .selected(),
        Some("bin/two.EXE")
    );
    let before = fs::read(&selection).unwrap();
    let reopened = Flow::begin(
        Fake::new(|_, _| panic!("a persisted selection does not need a picker")),
        &fixture.gate,
    )
    .unwrap()
    .choose_executable(&installed)
    .unwrap();
    assert_eq!(reopened.selected(), Some("bin/two.EXE"));
    assert_eq!(fs::read(&selection).unwrap(), before);
    fixture.assert_preserved(1);
}

#[test]
fn executable_reply_cannot_choose_against_a_changed_receipt() {
    let fixture = Fixture::new(&[("one.exe", b"one"), ("two.exe", b"two")]);
    let installed = fixture.install();
    let receipt = installed.installation().join("zip-install-v1.json");
    let selection = installed.installation().join("zip-selection-v1.json");
    let result = Flow::begin(
        Fake::new(|ticket, prompt| match prompt {
            Prompt::Executable(root) => {
                let mut bytes = fs::read(&receipt).unwrap();
                bytes.push(b' ');
                fs::write(&receipt, bytes).unwrap();
                path_reply(ticket, Some(root.join("two.exe")))
            }
            _ => panic!("unexpected prompt"),
        }),
        &fixture.gate,
    )
    .unwrap()
    .choose_executable(&installed);
    assert!(result.is_err());
    assert!(!selection.exists());
    fixture.assert_preserved(1);
}

#[test]
fn no_executable_or_a_sole_preselection_needs_no_picker() {
    for name in ["note.txt", "only.exe"] {
        let fixture = Fixture::new(&[(name, b"inert")]);
        let installed = fixture.install();
        let view = Flow::begin(
            Fake::new(|_, _| panic!("the receipt does not need an EXE choice")),
            &fixture.gate,
        )
        .unwrap()
        .choose_executable(&installed)
        .unwrap();
        assert_eq!(view.selected(), installed.selected());
        assert!(!installed
            .installation()
            .join("zip-selection-v1.json")
            .exists());
        fixture.assert_preserved(1);
    }
}

#[test]
fn native_confirmation_defaults_to_cancel_and_only_ok_accepts() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDNO, IDYES};

    assert_eq!(CONFIRM_STYLE, MB_OKCANCEL | MB_DEFBUTTON2 | MB_ICONWARNING);
    assert!(matches!(
        confirmation_answer(IDOK),
        Ok(Answer::Confirmed(true))
    ));
    assert!(matches!(
        confirmation_answer(IDCANCEL),
        Ok(Answer::Confirmed(false))
    ));
    for unexpected in [0, IDNO, IDYES] {
        assert!(confirmation_answer(unexpected).is_err());
    }
}

#[test]
fn changed_receipt_before_reopening_is_refused_even_without_a_picker() {
    for entries in [
        vec![("note.txt", b"inert".as_slice())],
        vec![("only.exe", b"inert".as_slice())],
        vec![
            ("one.exe", b"inert".as_slice()),
            ("two.exe", b"inert".as_slice()),
        ],
    ] {
        let fixture = Fixture::new(&entries);
        let installed = fixture.install();
        let receipt = installed.installation().join("zip-install-v1.json");
        let mut bytes = fs::read(&receipt).unwrap();
        bytes.push(b' ');
        fs::write(&receipt, bytes).unwrap();
        // The replacement is still valid JSON and can be opened independently,
        // but it no longer matches the saved view's receipt fingerprint.
        assert!(zip_game_install::reopen(installed.installation()).is_ok());
        let result = Flow::begin(
            Fake::new(|_, _| panic!("a changed receipt must not open a picker")),
            &fixture.gate,
        )
        .unwrap()
        .choose_executable(&installed);
        assert!(result.is_err());
        assert!(!installed
            .installation()
            .join("zip-selection-v1.json")
            .exists());
        fixture.assert_preserved(1);
    }
}

#[test]
fn cancel_does_not_return_an_installation_whose_receipt_changed_during_picker() {
    let fixture = Fixture::new(&[("one.exe", b"one"), ("two.exe", b"two")]);
    let installed = fixture.install();
    let receipt = installed.installation().join("zip-install-v1.json");
    let result = Flow::begin(
        Fake::new(|ticket, prompt| match prompt {
            Prompt::Executable(_) => {
                let mut bytes = fs::read(&receipt).unwrap();
                bytes.push(b' ');
                fs::write(&receipt, bytes).unwrap();
                path_reply(ticket, None)
            }
            _ => panic!("unexpected prompt"),
        }),
        &fixture.gate,
    )
    .unwrap()
    .choose_executable(&installed);
    assert!(result.is_err());
    assert!(!installed
        .installation()
        .join("zip-selection-v1.json")
        .exists());
    fixture.assert_preserved(1);
}

#[test]
fn identical_receipt_bytes_in_a_different_file_are_refused_on_retry() {
    let fixture = Fixture::new(&[("one.exe", b"one"), ("two.exe", b"two")]);
    let installed = fixture.install();
    let receipt = installed.installation().join("zip-install-v1.json");
    let bytes = fs::read(&receipt).unwrap();
    // Use another generated install's receipt so the replacement starts with
    // the real backend's explicit private file security descriptor, including
    // on an administrator runner. Rewriting its bytes preserves that descriptor.
    let other = fixture.install();
    let replacement = other.installation().join("zip-install-v1.json");
    fs::write(&replacement, &bytes).unwrap();
    // Keep the original file alive so its filesystem identity cannot be reused.
    fs::rename(
        &receipt,
        installed.installation().join("original-receipt.json"),
    )
    .unwrap();
    fs::rename(&replacement, &receipt).unwrap();
    zip_game_install::reopen(installed.installation()).unwrap();
    let result = Flow::begin(
        Fake::new(|_, _| panic!("a replaced receipt must not open a picker")),
        &fixture.gate,
    )
    .unwrap()
    .choose_executable(&installed);
    assert!(result.is_err());
    assert!(!installed
        .installation()
        .join("zip-selection-v1.json")
        .exists());
    fixture.assert_preserved(2);
}
