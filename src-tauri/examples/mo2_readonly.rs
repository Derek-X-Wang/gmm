//! EXPERIMENTAL: show what one Mod Organizer 2 profile has saved. Read-only.
//!
//! Run from `src-tauri`, naming the instance folder and the profile yourself:
//!
//! ```text
//! cargo run --locked --example mo2_readonly -- --instance <full path> --profile <name>
//! ```
//!
//! Nothing is discovered or guessed, nothing is written, and the application
//! does not use this. Output contains mod and plugin names; keep it private.
//! A refusal prints no path and no name.

#[path = "../src/mo2_source/mod.rs"]
mod mo2_source;

use mo2_source::{Error, Game, ModState, Snapshot, Warning};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "EXPERIMENTAL read-only MO2 profile viewer\n\
usage: mo2_readonly --instance <full path to the MO2 instance folder> --profile <name>\n";

fn main() -> ExitCode {
    let Some((instance, profile)) = arguments(std::env::args_os().skip(1).collect()) else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    // A profile name that is not Unicode is refused like any other unsafe name.
    let result = profile
        .to_str()
        .ok_or(Error::UnsafePath)
        .and_then(|profile| mo2_source::snapshot(&instance, profile));
    match result {
        Ok(snapshot) => match io::stdout().write_all(render(&snapshot).as_bytes()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
        Err(error) => {
            eprintln!("REFUSED, no result shown: {}", refusal(&error));
            ExitCode::FAILURE
        }
    }
}

fn arguments(args: Vec<OsString>) -> Option<(PathBuf, OsString)> {
    let [instance_flag, instance, profile_flag, profile]: [OsString; 4] = args.try_into().ok()?;
    (instance_flag == "--instance" && profile_flag == "--profile")
        .then(|| (PathBuf::from(instance), profile))
}

fn section(out: &mut String, title: &str, file: &str, lines: Option<Vec<String>>) {
    out.push_str(&format!("\n{title}\n"));
    match lines {
        None => out.push_str(&format!("  NOT READ: {file} is missing\n")),
        Some(lines) if lines.is_empty() => out.push_str("  none listed\n"),
        Some(lines) => {
            for (index, line) in lines.iter().enumerate() {
                out.push_str(&format!("  {}. {line}\n", index + 1));
            }
        }
    }
}

fn render(snapshot: &Snapshot) -> String {
    let game = match snapshot.game {
        Game::SkyrimSe => "Skyrim Special Edition",
        Game::Fallout4 => "Fallout 4",
    };
    let mut out = format!(
        "EXPERIMENTAL read-only view of saved MO2 profile lists. Nothing was changed.\n\
         Game: {game}\nProfile: {}\n",
        snapshot.profile.name
    );
    let mods = |foreign: bool| {
        snapshot.mods_high_to_low.as_ref().map(|mods| {
            mods.iter()
                .filter(|entry| (entry.state == ModState::Foreign) == foreign)
                // A separator is a heading in MO2, not a mod.
                .filter(|entry| foreign || !entry.separator)
                .map(|entry| match entry.state {
                    ModState::Enabled => format!("[enabled]  {}", entry.name.name),
                    ModState::Disabled => format!("[disabled] {}", entry.name.name),
                    ModState::Foreign => entry.name.name.clone(),
                })
                .collect()
        })
    };
    section(
        &mut out,
        "Mods managed by MO2 (highest file priority first; separators not listed)",
        "modlist.txt",
        mods(false),
    );
    section(
        &mut out,
        "Entries MO2 does not manage (labels from modlist.txt)",
        "modlist.txt",
        mods(true),
    );
    section(
        &mut out,
        "Plugin on/off (plugins.txt; load order is the next list)",
        "plugins.txt",
        snapshot.plugins.as_ref().map(|plugins| {
            plugins
                .iter()
                .map(|plugin| {
                    let state = if plugin.enabled {
                        "[enabled] "
                    } else {
                        "[disabled]"
                    };
                    format!("{state} {}", plugin.name.name)
                })
                .collect()
        }),
    );
    section(
        &mut out,
        "Plugin load order (loadorder.txt, first loaded first)",
        "loadorder.txt",
        snapshot
            .load_order
            .as_ref()
            .map(|order| order.iter().map(|plugin| plugin.name.clone()).collect()),
    );
    out.push_str("\nNot checked or worth knowing\n");
    for warning in &snapshot.warnings {
        out.push_str(&format!("  - {}\n", warning_text(*warning)));
    }
    out
}

fn warning_text(warning: Warning) -> &'static str {
    match warning {
        Warning::MissingModList => "modlist.txt is missing, so no mod is listed.",
        Warning::MissingPlugins => "plugins.txt is missing, so plugin on/off is unknown.",
        Warning::MissingLoadOrder => "loadorder.txt is missing, so load order is unknown.",
        Warning::ForeignMods => "Some entries are not managed by MO2.",
        Warning::PluginSetMismatch => {
            "plugins.txt and loadorder.txt name different plugins. This can be normal."
        }
        Warning::PluginOrderMismatch => {
            "plugins.txt and loadorder.txt order shared plugins differently. Neither was corrected."
        }
        Warning::VirtualDataUnverified => "The files the game actually sees were not checked.",
        Warning::ImplicitPluginsUnverified => {
            "Plugins the game loads without listing them were not checked."
        }
        Warning::ArchiveLoadsUnknown => "Which archives the game loads is unknown.",
        Warning::EffectiveIniUnknown => "The game's effective INI settings are unknown.",
    }
}

// One fixed sentence per category. Nothing from the input is repeated.
fn refusal(error: &Error) -> String {
    let text = match error {
        Error::UnsafePath => {
            "a path or a name is not supported. Give the instance folder as a full path, spelled \
             and capitalised exactly as on disk, with no trailing slash. Not yet supported: \
             links, non-ASCII or localized names, names containing ~, and 'Unmanaged:' entries."
        }
        Error::MissingInstance => "the instance folder was not found.",
        Error::MissingConfig => "ModOrganizer.ini is not in that folder.",
        Error::MissingProfile => "that profile was not found in the instance.",
        Error::AmbiguousConfig => "ModOrganizer.ini sets the same value twice.",
        Error::RedirectedPath => {
            "this instance keeps profiles, mods or overwrite elsewhere. That is not supported."
        }
        Error::UnsupportedGame => "only Skyrim Special Edition and Fallout 4 are supported.",
        Error::UnsupportedFormat => "a file has a form this experiment cannot read safely.",
        Error::DuplicateName => "a list names the same item twice.",
        Error::TooLarge => "a file is larger than this experiment will read.",
        Error::ChangedInputs => "the files changed while being read. Close MO2 and try again.",
        Error::Io(kind) => return format!("a file could not be read ({kind:?})."),
    };
    text.to_owned()
}
