use super::*;
use crate::core::settings;
use sqlx::SqlitePool;
use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{Cursor, Write as _};
use tauri::async_runtime::block_on;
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
        .install(None, None)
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

const INSTALL_PARENT: &str = "zip.lastInstallationParent";
const ARCHIVE_OUTPUT: &str = "zip.lastArchiveOutputDirectory";

// Use the real Core and a generated database alongside the fake dialogs.
// These are worker-flow tests, not tests of a desktop or Shell window.
struct Preferences {
    core: Core,
    pool: SqlitePool,
    _temp: TempDir,
}

impl Preferences {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let canonical = fs::canonicalize(temp.path()).unwrap();
        let root = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let url = format!("sqlite://{}/gmm.db?mode=rwc", root.display());
        let (core, pool) = block_on(async {
            let core = Core::new_without_recovery(root.join("library"), &url)
                .await
                .unwrap();
            let pool = SqlitePool::connect(&url).await.unwrap();
            (core, pool)
        });
        let preferences = Self {
            core,
            pool,
            _temp: temp,
        };
        preferences.put(ARCHIVE_OUTPUT, Some("independent archive value"));
        preferences.put("unrelated.preference", Some("keep"));
        preferences
    }

    fn put(&self, key: &str, value: Option<&str>) {
        block_on(settings::put(&self.pool, key, value)).unwrap();
    }

    fn rows(&self) -> Vec<(String, Option<String>)> {
        block_on(
            sqlx::query_as("SELECT key, value FROM settings ORDER BY key").fetch_all(&self.pool),
        )
        .unwrap()
    }

    fn execute(&self, sql: &str) {
        block_on(sqlx::query(sql).execute(&self.pool)).unwrap();
    }

    fn run(
        &self,
        fixture: &Fixture,
        ask: impl FnMut(Ticket, Prompt) -> Reply,
    ) -> CommandResult<Option<InstallationView>> {
        Flow::begin(Fake::new(ask), &fixture.gate)?.install(None, Some(&self.core))
    }
}

#[test]
fn managed_hint_is_read_at_parent_prompt_and_only_chosen_parent_is_saved() {
    let fixture = Fixture::new(&[("app.exe", b"inert")]);
    let previous = Fixture::new(&[("old.txt", b"inert")]);
    let preferences = Preferences::new();
    let initial = preferences.rows();
    let displayed = RefCell::new(None);
    let result = preferences
        .run(&fixture, |ticket, prompt| {
            assert!(fixture.gate.try_lock().is_err());
            match prompt {
                Prompt::Source => {
                    // A read before the source picker would miss this setting.
                    preferences.put(INSTALL_PARENT, previous.parent.to_str());
                    path_reply(ticket, Some(fixture.source.clone()))
                }
                Prompt::Parent(hint) => {
                    assert_eq!(hint, Some(previous.parent.clone()));
                    path_reply(ticket, Some(fixture.parent.clone()))
                }
                Prompt::Confirm(message) => {
                    assert_eq!(
                        block_on(settings::get(&preferences.pool, INSTALL_PARENT)).unwrap(),
                        Some(previous.parent.to_str().unwrap().to_owned())
                    );
                    fixture.assert_preserved(0);
                    let destination = shown_destination(&message);
                    assert_eq!(destination.parent(), Some(fixture.parent.as_path()));
                    *displayed.borrow_mut() = Some(destination);
                    confirmed(ticket, true)
                }
                Prompt::Executable(_) => panic!("unexpected EXE picker"),
            }
        })
        .unwrap()
        .unwrap();
    assert!(fixture.gate.try_lock().is_ok());
    assert_eq!(result.installation(), displayed.into_inner().unwrap());
    assert_eq!(
        zip_game_install::reopen(result.installation())
            .unwrap()
            .selected(),
        Some("app.exe")
    );
    let mut expected = initial;
    expected.push((
        INSTALL_PARENT.to_owned(),
        fixture.parent.to_str().map(str::to_owned),
    ));
    expected.sort();
    assert_eq!(preferences.rows(), expected);
    fixture.assert_preserved(1);
    previous.assert_preserved(0);
}

#[test]
fn missing_stale_and_unreadable_managed_hints_use_one_unhinted_picker() {
    let fixture = Fixture::new(&[("app.exe", b"inert")]);
    let preferences = Preferences::new();
    let stale = fixture.parent.join("missing");
    for value in [None, stale.to_str()] {
        if value.is_some() {
            preferences.put(INSTALL_PARENT, value);
        }
        let before = preferences.rows();
        let mut parents = 0;
        let result = preferences
            .run(&fixture, |ticket, prompt| match prompt {
                Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
                Prompt::Parent(None) => {
                    parents += 1;
                    path_reply(ticket, None)
                }
                _ => panic!("unexpected prompt after missing or stale hint"),
            })
            .unwrap();
        assert!(result.is_none());
        assert_eq!(parents, 1);
        assert_eq!(preferences.rows(), before);
    }
    let before = preferences.rows();
    preferences.execute("ALTER TABLE settings RENAME TO hidden_settings");
    assert!(block_on(settings::get(&preferences.pool, INSTALL_PARENT)).is_err());
    let result = preferences
        .run(&fixture, |ticket, prompt| match prompt {
            Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
            Prompt::Parent(None) => {
                preferences.execute("ALTER TABLE hidden_settings RENAME TO settings");
                assert_eq!(preferences.rows(), before);
                path_reply(ticket, Some(fixture.parent.clone()))
            }
            Prompt::Confirm(_) => confirmed(ticket, true),
            _ => panic!("unexpected prompt after failed hint read"),
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        result.installation().parent(),
        Some(fixture.parent.as_path())
    );
    let mut expected = before;
    expected
        .iter_mut()
        .find(|(key, _)| key == INSTALL_PARENT)
        .unwrap()
        .1 = fixture.parent.to_str().map(str::to_owned);
    assert_eq!(preferences.rows(), expected);
    fixture.assert_preserved(1);
}

#[test]
fn managed_preference_is_unchanged_on_cancel_or_source_plan_and_publish_errors() {
    let fixture = Fixture::new(&[("app.exe", b"inert")]);
    let previous = Fixture::new(&[("old.txt", b"inert")]);
    let preferences = Preferences::new();
    preferences.put(INSTALL_PARENT, previous.parent.to_str());
    let before = preferences.rows();
    {
        let _active = fixture.gate.lock().unwrap();
        assert!(preferences
            .run(&fixture, |_, _| panic!("busy interaction opened a dialog"))
            .is_err());
        assert_eq!(preferences.rows(), before);
    }
    for stop in 0..3 {
        let mut step = 0;
        let result = preferences
            .run(&fixture, |ticket, prompt| {
                let current = step;
                step += 1;
                match prompt {
                    Prompt::Source if current == stop => path_reply(ticket, None),
                    Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
                    Prompt::Parent(hint) => {
                        assert_eq!(hint, Some(previous.parent.clone()));
                        path_reply(ticket, (current != stop).then(|| fixture.parent.clone()))
                    }
                    Prompt::Confirm(_) if current == stop => confirmed(ticket, false),
                    _ => panic!("continued after cancellation"),
                }
            })
            .unwrap();
        assert!(result.is_none());
        assert_eq!(step, stop + 1);
        assert_eq!(preferences.rows(), before);
        fixture.assert_preserved(0);
    }
    assert!(preferences
        .run(&fixture, |ticket, prompt| match prompt {
            Prompt::Source =>
                path_reply(ticket, Some(fixture.source.with_file_name("missing.zip"))),
            _ => panic!("continued after source failure"),
        })
        .is_err());
    assert_eq!(preferences.rows(), before);
    assert!(preferences
        .run(&fixture, |ticket, prompt| match prompt {
            Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
            Prompt::Parent(_) => path_reply(ticket, Some(fixture.parent.join("missing"))),
            _ => panic!("continued after plan failure"),
        })
        .is_err());
    assert_eq!(preferences.rows(), before);
    fixture.assert_preserved(0);
    assert!(preferences
        .run(&fixture, |ticket, prompt| match prompt {
            Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
            Prompt::Parent(_) => path_reply(ticket, Some(fixture.parent.clone())),
            Prompt::Confirm(_) => {
                fs::write(&fixture.source, b"changed source").unwrap();
                confirmed(ticket, true)
            }
            _ => panic!("unexpected prompt"),
        })
        .is_err());
    fs::write(&fixture.source, &fixture.original).unwrap();
    assert_eq!(preferences.rows(), before);
    fixture.assert_preserved(0);
    assert!(preferences
        .run(&fixture, |ticket, prompt| match prompt {
            Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
            Prompt::Parent(_) => path_reply(ticket, Some(fixture.parent.clone())),
            Prompt::Confirm(message) => {
                let occupied = shown_destination(&message);
                fs::create_dir(&occupied).unwrap();
                fs::write(occupied.join("sentinel.txt"), b"keep").unwrap();
                confirmed(ticket, true)
            }
            _ => panic!("unexpected prompt"),
        })
        .is_err());
    assert_eq!(preferences.rows(), before);
    fixture.assert_preserved(1);
    let occupied = fs::read_dir(&fixture.parent)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("sentinel.txt").exists())
        .unwrap();
    assert_eq!(fs::read(occupied.join("sentinel.txt")).unwrap(), b"keep");
    previous.assert_preserved(0);
}

#[test]
fn managed_store_failure_keeps_verified_install_and_exe_choice_does_not_save_parent() {
    let fixture = Fixture::new(&[("one.exe", b"one"), ("two.exe", b"two")]);
    let previous = Fixture::new(&[("old.txt", b"inert")]);
    let preferences = Preferences::new();
    preferences.put(INSTALL_PARENT, previous.parent.to_str());
    let before = preferences.rows();
    preferences.execute("CREATE TRIGGER fail_parent_write BEFORE INSERT ON settings WHEN NEW.key = 'zip.lastInstallationParent' BEGIN SELECT RAISE(ABORT, 'generated write failure'); END");
    assert!(block_on(settings::put(
        &preferences.pool,
        INSTALL_PARENT,
        fixture.parent.to_str()
    ))
    .is_err());
    let installed = preferences
        .run(&fixture, |ticket, prompt| match prompt {
            Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
            Prompt::Parent(hint) => {
                assert_eq!(hint, Some(previous.parent.clone()));
                path_reply(ticket, Some(fixture.parent.clone()))
            }
            Prompt::Confirm(_) => confirmed(ticket, true),
            _ => panic!("unexpected prompt"),
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        installed.installation().parent(),
        Some(fixture.parent.as_path())
    );
    assert_eq!(
        zip_game_install::reopen(installed.installation())
            .unwrap()
            .selected(),
        None
    );
    assert_eq!(preferences.rows(), before);
    preferences.execute("DROP TRIGGER fail_parent_write");
    for candidate in [None, Some("two.exe")] {
        let view = Flow::begin(
            Fake::new(|ticket, prompt| match prompt {
                Prompt::Executable(root) => {
                    path_reply(ticket, candidate.map(|name| root.join(name)))
                }
                _ => panic!("unexpected prompt"),
            }),
            &fixture.gate,
        )
        .unwrap()
        .choose_executable(&installed)
        .unwrap();
        assert_eq!(view.selected(), candidate);
        assert_eq!(preferences.rows(), before);
    }
    assert_eq!(
        zip_game_install::reopen(installed.installation())
            .unwrap()
            .selected(),
        Some("two.exe")
    );
    assert_eq!(preferences.rows(), before);
    fixture.assert_preserved(1);
    previous.assert_preserved(0);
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
    .install(Some(previous.parent.clone()), None)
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
        .install(Some(hint), None)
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
        .install(None, None)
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
    .install(None, None);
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
    .install(None, None)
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

#[test]
fn play_reservation_is_separate_from_install_and_choose_and_opens_no_prompt() {
    let fixture = Fixture::new(&[("one.exe", b"one"), ("two.exe", b"two")]);
    let installed = fixture.install();
    let claim = installed.installation().join("zip-play-pending-v1.json");
    assert!(!claim.try_exists().unwrap());
    let sessions = PlaySessions::default();
    assert!(Flow::begin(
        Fake::new(|_, _| panic!("Play must not open a picker")),
        &fixture.gate,
    )
    .unwrap()
    .reserve_play(&installed, &sessions)
    .is_err());
    assert!(!claim.try_exists().unwrap());
    let selected = Flow::begin(
        Fake::new(|ticket, prompt| match prompt {
            Prompt::Executable(content) => path_reply(ticket, Some(content.join("two.exe"))),
            _ => panic!("unexpected prompt"),
        }),
        &fixture.gate,
    )
    .unwrap()
    .choose_executable(&installed)
    .unwrap();
    assert_eq!(selected.selected(), Some("two.exe"));
    assert!(!claim.try_exists().unwrap());

    let reservation = Flow::begin(
        Fake::new(|_, _| panic!("Play must not open a picker")),
        &fixture.gate,
    )
    .unwrap()
    .reserve_play(&selected, &sessions)
    .unwrap();
    assert!(sessions.retains(&reservation).unwrap());
    // The short interaction gate is released, but the separate host still
    // owns the reservation. A later UI request cannot replace that owner.
    assert!(Flow::begin(
        Fake::new(|_, _| panic!("Play must not open a picker")),
        &fixture.gate,
    )
    .unwrap()
    .reserve_play(&selected, &sessions)
    .is_err());
    assert!(sessions.retains(&reservation).unwrap());
    drop(sessions);
    assert!(claim.try_exists().unwrap());
    fixture.assert_preserved(1);
}

#[test]
fn play_request_reports_no_execution_and_never_replays_a_lost_reply() {
    let fixture = Fixture::new(&[("game.exe", b"generated inert bytes")]);
    let installed = fixture.install();
    let sessions = PlaySessions::default();
    let result = Flow::begin(
        Fake::new(|_, _| panic!("explicit Play must not open a picker")),
        &fixture.gate,
    )
    .unwrap()
    .request_play(
        &installed,
        &sessions,
        Some(QualifiedPlayAdapter::NoExecutionFixture),
    );
    assert_eq!(
        result,
        PlayAcknowledgement::NoExecutionRequested {
            selected: "game.exe".to_owned(),
        }
    );
    // This fake worker flow exercises only the no-execution application
    // boundary. A lost result does not replay the explicit interaction.
    assert!(matches!(
        PlayAcknowledgement::lost_reply(),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    assert!(matches!(
        Flow::begin(
            Fake::new(|_, _| panic!("a replay must not open a picker")),
            &fixture.gate,
        )
        .unwrap()
        .request_play(&installed, &sessions, None),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    drop(sessions);
    let root = installed.installation();
    assert!(root.join("zip-play-pending-v1.json").try_exists().unwrap());
    assert!(root.join("zip-play-terminal-v1.json").try_exists().unwrap());
    assert!(!root.join("zip-play-start-v1.json").try_exists().unwrap());
    fixture.assert_preserved(1);
}

#[test]
fn play_preflight_busy_closed_and_changed_window_leave_no_witness() {
    struct ChangedWindow {
        reads: Cell<usize>,
        fail_at: usize,
        closed: bool,
    }
    impl Dialogs for ChangedWindow {
        fn window_id(&self) -> CommandResult<usize> {
            let reads = self.reads.get() + 1;
            self.reads.set(reads);
            if reads != self.fail_at {
                return Ok(42);
            }
            if self.closed {
                Err(CommandError::other("generated window closed"))
            } else {
                Ok(43)
            }
        }
        fn ask(&mut self, _: Ticket, _: Prompt) -> CommandResult<Reply> {
            panic!("Play must not open a picker")
        }
    }

    let fixture = Fixture::new(&[("game.exe", b"generated inert bytes")]);
    let installed = fixture.install();
    let root = installed.installation();
    let entries = || {
        fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = entries();
    let receipt = fs::read(root.join("zip-install-v1.json")).unwrap();
    let adapter = || Some(QualifiedPlayAdapter::NoExecutionFixture);
    let sessions = PlaySessions::default();
    let active = fixture.gate.lock().unwrap();
    assert!(
        matches!(play_interaction(Fake::new(|_, _| panic!("busy picker")), &fixture.gate, &installed, &sessions, adapter()), PlayAcknowledgement::NotAttempted { reason } if reason.contains("already active"))
    );
    drop(active);
    assert_eq!(entries(), before);
    for (fail_at, closed) in [(1, true), (2, false), (3, true), (3, false)] {
        let answer = play_interaction(
            ChangedWindow {
                reads: Cell::new(0),
                fail_at,
                closed,
            },
            &fixture.gate,
            &installed,
            &sessions,
            adapter(),
        );
        assert!(
            matches!(answer, PlayAcknowledgement::NotAttempted { reason } if reason.contains(if closed { "window closed" } else { "window changed" }))
        );
        assert_eq!(entries(), before);
        assert_eq!(fs::read(root.join("zip-install-v1.json")).unwrap(), receipt);
        assert_eq!(
            fs::read(root.join("content/game.exe")).unwrap(),
            b"generated inert bytes"
        );
    }
    assert!(
        matches!(play_interaction(Fake::new(|_, _| panic!("missing adapter picker")), &fixture.gate, &installed, &sessions, None), PlayAcknowledgement::NotAttempted { reason } if reason.contains("no qualified execution adapter"))
    );
    assert_eq!(entries(), before);
    let poison = Mutex::new(());
    let _ = std::panic::catch_unwind(|| {
        let _guard = poison.lock().unwrap();
        panic!("generated interaction interruption");
    });
    assert!(matches!(
        play_interaction(
            Fake::new(|_, _| panic!("poisoned picker")),
            &poison,
            &installed,
            &sessions,
            adapter()
        ),
        PlayAcknowledgement::Ambiguous { .. }
    ));
    assert_eq!(entries(), before);
    fixture.assert_preserved(1);
    // A new deliberate request with a fresh valid window can cross the
    // boundary. Its no-exec result is durable and not a retry permission.
    assert_eq!(
        play_interaction(
            Fake::new(|_, _| panic!("valid Play picker")),
            &fixture.gate,
            &installed,
            &sessions,
            adapter()
        ),
        PlayAcknowledgement::NoExecutionRequested {
            selected: "game.exe".into()
        }
    );
    drop(sessions);
    assert!(root.join("zip-play-pending-v1.json").try_exists().unwrap());
    assert!(root.join("zip-play-terminal-v1.json").try_exists().unwrap());
    assert!(!root.join("zip-play-start-v1.json").try_exists().unwrap());
    fixture.assert_preserved(1);
}

// The desktop action, from native dialog results to what the window shows.
// `ZipGameAction` is what the registered commands call; only the dialogs and
// the window handle are generated here.
mod desktop_action {
    use super::*;
    use crate::core::error::SurfaceFailureKind;
    use crate::zip_game_action::{
        finish_choice, ZipGameAction, ZipGameExecutable, ZipGameInstalled,
    };
    use std::collections::BTreeMap;

    /// Every path below a directory, with file bytes.
    fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut found = BTreeMap::new();
        let mut pending = vec![root.to_owned()];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(&directory).unwrap() {
                let path = entry.unwrap().path();
                let relative = path.strip_prefix(root).unwrap().to_owned();
                if path.is_dir() {
                    found.insert(relative, None);
                    pending.push(path);
                } else {
                    found.insert(relative, Some(fs::read(&path).unwrap()));
                }
            }
        }
        found
    }

    /// An older game folder with a save. No action may read or change it.
    fn old_game(directory: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fs::create_dir_all(directory.join("saves")).unwrap();
        fs::write(directory.join("saves").join("slot.sav"), b"older save").unwrap();
        fs::write(directory.join("backup.zip"), b"older backup").unwrap();
        snapshot(directory)
    }

    fn install(
        fixture: &Fixture,
        action: &ZipGameAction,
        parent: Option<&Path>,
        mut confirm: impl FnMut(&str) -> bool,
    ) -> CommandResult<Option<ZipGameInstalled>> {
        action.finish_install(
            Flow::begin(
                Fake::new(|ticket, prompt| match prompt {
                    Prompt::Source => path_reply(ticket, Some(fixture.source.clone())),
                    Prompt::Parent(None) => path_reply(ticket, parent.map(Path::to_owned)),
                    Prompt::Confirm(message) => confirmed(ticket, confirm(&message)),
                    Prompt::Executable(_) | Prompt::Parent(Some(_)) => panic!("unexpected picker"),
                }),
                &fixture.gate,
            )
            .and_then(|flow| flow.install(None, None)),
        )
    }

    fn choose(
        fixture: &Fixture,
        action: &ZipGameAction,
        pick: impl Fn(PathBuf) -> Option<PathBuf>,
    ) -> CommandResult<ZipGameInstalled> {
        let held = action.current()?;
        finish_choice(
            Flow::begin(
                Fake::new(|ticket, prompt| match prompt {
                    Prompt::Executable(content) => path_reply(ticket, pick(content)),
                    _ => panic!("unexpected prompt"),
                }),
                &fixture.gate,
            )
            .and_then(|flow| flow.choose_executable(&held)),
        )
    }

    fn assert_no_local_detail(error: &CommandError, fixture: &Fixture) {
        let root = fixture.source.parent().unwrap().to_str().unwrap();
        for detail in [root, "generated", "chosen folder", "os error"] {
            assert!(!error.message.contains(detail), "{error}");
        }
    }

    #[test]
    fn installs_the_sole_exe_and_reports_the_confirmed_location_without_a_launch() {
        let fixture = Fixture::new(&[
            ("bin/game.exe", b"inert generated bytes"),
            ("data.txt", b"data"),
        ]);
        let old = fixture.parent.join("old game");
        let before = old_game(&old);
        let action = ZipGameAction::default();
        let displayed = RefCell::new(None);
        let installed = install(&fixture, &action, Some(&fixture.parent), |message| {
            *displayed.borrow_mut() = Some(shown_destination(message));
            true
        })
        .unwrap()
        .unwrap();
        let destination = displayed.into_inner().unwrap();
        assert_eq!(
            installed,
            ZipGameInstalled {
                installation: destination.to_str().unwrap().into(),
                executable: ZipGameExecutable::Selected {
                    program: "bin/game.exe".into()
                },
            }
        );
        assert_eq!(
            fs::read(destination.join("content").join("bin").join("game.exe")).unwrap(),
            b"inert generated bytes"
        );
        // Exactly the ordinary installation: no Play witness, process output
        // or explicit selection record was created.
        let mut names: Vec<_> = fs::read_dir(&destination)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["archive.zip", "archives", "content", "zip-install-v1.json"]
        );
        assert_eq!(fs::read(&fixture.source).unwrap(), fixture.original);
        assert_eq!(snapshot(&old), before);
    }

    #[test]
    fn several_exes_stay_unselected_until_an_exact_native_choice() {
        let fixture = Fixture::new(&[("one.exe", b"one"), ("two.exe", b"two")]);
        let action = ZipGameAction::default();
        assert!(choose(&fixture, &action, |_| panic!("nothing is installed")).is_err());
        let installed = install(&fixture, &action, Some(&fixture.parent), |_| true)
            .unwrap()
            .unwrap();
        let needed = ZipGameExecutable::SelectionNeeded { candidates: 2 };
        assert_eq!(installed.executable, needed);
        // A later cancelled install leaves this choice available.
        assert_eq!(
            install(&fixture, &action, Some(&fixture.parent), |_| false).unwrap(),
            None
        );
        assert_eq!(choose(&fixture, &action, |_| None).unwrap(), installed);
        let error = choose(&fixture, &action, |_| Some(fixture.source.clone())).unwrap_err();
        assert_no_local_detail(&error, &fixture);
        assert_eq!(choose(&fixture, &action, |_| None).unwrap(), installed);

        let chosen = choose(&fixture, &action, |content| Some(content.join("two.exe"))).unwrap();
        assert_eq!(chosen.installation, installed.installation);
        assert_eq!(
            chosen.executable,
            ZipGameExecutable::Selected {
                program: "two.exe".into()
            }
        );
        assert_eq!(
            zip_game_install::reopen(Path::new(&installed.installation))
                .unwrap()
                .selected(),
            Some("two.exe")
        );
        fixture.assert_preserved(1);
    }

    #[test]
    fn a_target_created_after_confirmation_is_untouched_and_another_parent_works() {
        let fixture = Fixture::new(&[("readme.txt", b"no exe here")]);
        let action = ZipGameAction::default();
        let occupied = RefCell::new(None);
        let error = install(&fixture, &action, Some(&fixture.parent), |message| {
            let destination = shown_destination(message);
            let before = old_game(&destination);
            *occupied.borrow_mut() = Some((destination, before));
            true
        })
        .unwrap_err();
        assert_eq!(error.kind, SurfaceFailureKind::ZipDestinationOccupied);
        assert_no_local_detail(&error, &fixture);
        assert!(action.current().is_err());
        let (occupied, before) = occupied.into_inner().unwrap();
        assert_eq!(snapshot(&occupied), before);
        // Only the occupant was added: no stage and no installation.
        fixture.assert_preserved(1);

        // The user may stop at the location picker, or choose another one.
        assert_eq!(install(&fixture, &action, None, |_| true).unwrap(), None);
        fixture.assert_preserved(1);
        let other = tempfile::tempdir().unwrap();
        let other = fs::canonicalize(other.path()).unwrap();
        let other = Path::new(other.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let installed = install(&fixture, &action, Some(other), |_| true)
            .unwrap()
            .unwrap();
        assert_eq!(Path::new(&installed.installation).parent(), Some(other));
        assert_eq!(installed.executable, ZipGameExecutable::NoneFound);
        assert_eq!(snapshot(&occupied), before);
        fixture.assert_preserved(1);
    }

    #[test]
    fn a_junction_parent_and_an_escaping_zip_are_refused_before_confirmation() {
        let fixture = Fixture::new(&[("app.exe", b"inert")]);
        let action = ZipGameAction::default();
        let link = fixture.parent.join("link");
        let target = fixture.parent.join("old game");
        let before = old_game(&target);
        junction::create(&target, &link).unwrap();
        let error = install(&fixture, &action, Some(&link), |_| {
            panic!("a junction parent reached confirmation")
        })
        .unwrap_err();
        assert_eq!(error.kind, SurfaceFailureKind::ZipParentRejected);
        assert_no_local_detail(&error, &fixture);
        assert_eq!(snapshot(&target), before);

        let escaping = Fixture::new(&[("../escaped.exe", b"inert")]);
        let error = install(&escaping, &action, Some(&escaping.parent), |_| {
            panic!("an escaping ZIP reached confirmation")
        })
        .unwrap_err();
        assert_eq!(error.kind, SurfaceFailureKind::ZipArchiveRejected);
        assert_no_local_detail(&error, &escaping);
        escaping.assert_preserved(0);
        assert!(action.current().is_err());
    }
}
