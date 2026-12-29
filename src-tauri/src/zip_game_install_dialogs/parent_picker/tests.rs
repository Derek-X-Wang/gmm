use super::*;
use std::cell::RefCell;

const FAIL: HRESULT = HRESULT(0x80004005_u32 as i32);
const OWNER: usize = 42;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Create(usize),
    Hint(usize),
    Show(usize),
    ReadResult(usize),
    Drop(usize),
}

use Event::{Create, Drop, Hint, ReadResult, Show};

#[derive(Default)]
struct Scenario {
    hint_fails: bool,
    create_fails: Option<usize>,
    show_fails: Option<HRESULT>,
    result_fails: Option<HRESULT>,
    owner_fails: Option<usize>,
}

struct FakeDialog<'a> {
    number: usize,
    events: &'a RefCell<Vec<Event>>,
    scenario: &'a Scenario,
}

impl ParentDialog for FakeDialog<'_> {
    fn set_starting_directory(&self, directory: &Path) -> CommandResult<()> {
        assert_eq!(directory, Path::new(r"C:\remembered"));
        self.events.borrow_mut().push(Hint(self.number));
        if self.scenario.hint_fails {
            Err(native_error("set the starting folder for", FAIL))
        } else {
            Ok(())
        }
    }

    fn show(&self, owner: HWND) -> Result<(), HRESULT> {
        assert_eq!(owner.0 as usize, OWNER);
        self.events.borrow_mut().push(Show(self.number));
        self.scenario.show_fails.map_or(Ok(()), Err)
    }

    fn result(&self) -> CommandResult<PathBuf> {
        self.events.borrow_mut().push(ReadResult(self.number));
        match self.scenario.result_fails {
            Some(code) => Err(native_error("read the choice from", code)),
            None => local_selection(&r"C:\actual choice".encode_utf16().collect::<Vec<_>>()),
        }
    }
}

impl std::ops::Drop for FakeDialog<'_> {
    fn drop(&mut self) {
        self.events.borrow_mut().push(Drop(self.number));
    }
}

fn run(scenario: Scenario) -> (CommandResult<Option<PathBuf>>, Vec<Event>) {
    let events = RefCell::new(Vec::new());
    let mut creations = 0;
    let mut owner_checks = 0;
    let result = choose(
        Path::new(r"C:\remembered"),
        || {
            creations += 1;
            assert!(creations <= 2, "the picker was retried after exposure");
            events.borrow_mut().push(Create(creations));
            if scenario.create_fails == Some(creations) {
                Err(native_error("create", FAIL))
            } else {
                Ok(FakeDialog {
                    number: creations,
                    events: &events,
                    scenario: &scenario,
                })
            }
        },
        || {
            owner_checks += 1;
            if scenario.owner_fails == Some(owner_checks) {
                Err(CommandError::other("owner changed"))
            } else {
                Ok(HWND(OWNER as *mut _))
            }
        },
    );
    (result, events.into_inner())
}

#[test]
fn valid_hint_returns_only_the_actual_selection_after_one_show() {
    let (result, events) = run(Scenario::default());
    assert_eq!(result.unwrap(), Some(PathBuf::from(r"C:\actual choice")));
    assert_eq!(
        events,
        [Create(1), Hint(1), Show(1), ReadResult(1), Drop(1)]
    );
}

#[test]
fn failed_hint_discards_unshown_dialog_before_one_unhinted_show() {
    let (result, events) = run(Scenario {
        hint_fails: true,
        ..Scenario::default()
    });
    assert_eq!(result.unwrap(), Some(PathBuf::from(r"C:\actual choice")));
    assert_eq!(
        events,
        [
            Create(1),
            Hint(1),
            Drop(1),
            Create(2),
            Show(2),
            ReadResult(2),
            Drop(2)
        ]
    );
}

#[test]
fn cancel_and_other_show_errors_never_reopen_or_read_a_result() {
    for hint_fails in [false, true] {
        for code in [CANCELLED, FAIL] {
            let (result, events) = run(Scenario {
                hint_fails,
                show_fails: Some(code),
                ..Scenario::default()
            });
            if code == CANCELLED {
                assert!(result.unwrap().is_none());
            } else {
                assert!(result.is_err());
            }
            let expected = if hint_fails {
                vec![Create(1), Hint(1), Drop(1), Create(2), Show(2), Drop(2)]
            } else {
                vec![Create(1), Hint(1), Show(1), Drop(1)]
            };
            assert_eq!(events, expected);
        }
    }
}

#[test]
fn cancellation_code_from_result_is_an_error_not_user_cancellation() {
    for code in [CANCELLED, FAIL] {
        let (result, events) = run(Scenario {
            result_fails: Some(code),
            ..Scenario::default()
        });
        assert!(result.is_err());
        assert_eq!(
            events,
            [Create(1), Hint(1), Show(1), ReadResult(1), Drop(1)]
        );
    }
}

#[test]
fn base_setup_and_unhinted_setup_failures_are_terminal_before_exposure() {
    let (result, events) = run(Scenario {
        create_fails: Some(1),
        ..Scenario::default()
    });
    assert!(result.is_err());
    assert_eq!(events, [Create(1)]);

    let (result, events) = run(Scenario {
        hint_fails: true,
        create_fails: Some(2),
        ..Scenario::default()
    });
    assert!(result.is_err());
    assert_eq!(events, [Create(1), Hint(1), Drop(1), Create(2)]);
}

#[test]
fn owner_change_before_show_or_after_exposure_cannot_return_a_path() {
    for (check, expected) in [
        (1, vec![]),
        (2, vec![Create(1), Hint(1), Drop(1)]),
        (3, vec![Create(1), Hint(1), Show(1), Drop(1)]),
        (4, vec![Create(1), Hint(1), Show(1), ReadResult(1), Drop(1)]),
    ] {
        let (result, events) = run(Scenario {
            owner_fails: Some(check),
            ..Scenario::default()
        });
        assert!(result.is_err());
        assert_eq!(events, expected);
    }
    let (result, events) = run(Scenario {
        hint_fails: true,
        owner_fails: Some(2),
        ..Scenario::default()
    });
    assert!(result.is_err());
    assert_eq!(events, [Create(1), Hint(1), Drop(1)]);
}

#[test]
fn result_path_must_be_unicode_and_local_with_exact_spelling() {
    for path in [
        r"relative",
        r"C:relative",
        r"\\invalid.example\share",
        r"\\.\device",
    ] {
        assert!(local_selection(&path.encode_utf16().collect::<Vec<_>>()).is_err());
    }
    assert!(local_selection(&[0xd800]).is_err());
    let chosen = r"C:\Actual 目录";
    assert_eq!(
        local_selection(&chosen.encode_utf16().collect::<Vec<_>>()).unwrap(),
        PathBuf::from(chosen)
    );
}
