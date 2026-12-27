//! Dormant, explicitly selected MO2 profile input. Compiled through the
//! dedicated integration test until a consumer is wired in.
//!
//! The snapshot describes saved profile lists, not the live virtual Data
//! directory or the game's effective runtime configuration.

mod read;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Game {
    SkyrimSe,
    Fallout4,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Name {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModState {
    Enabled,
    Disabled,
    Foreign,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModEntry {
    pub name: Name,
    pub state: ModState,
    pub separator: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginEntry {
    pub name: Name,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Warning {
    MissingModList,
    MissingPlugins,
    MissingLoadOrder,
    ForeignMods,
    PluginSetMismatch,
    PluginOrderMismatch,
    VirtualDataUnverified,
    ImplicitPluginsUnverified,
    ArchiveLoadsUnknown,
    EffectiveIniUnknown,
}

/// Names have ASCII lowercase identities and retain their original spelling.
/// A foreign mod entry may be an MO2 display label such as "DLC: Dawnguard",
/// which is not a folder name and must not be used to build a path.
/// Each list is optional so an absent file cannot imply an empty list.
/// The value owns its data and retains no path, handle or access capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub game: Game,
    pub profile: Name,
    /// Saved modlist.txt order: highest file priority first. Foreign entries
    /// and separators are retained as markers, not ordinary mod providers.
    pub mods_high_to_low: Option<Vec<ModEntry>>,
    /// Saved plugins.txt sequence and explicit asterisk enablement.
    pub plugins: Option<Vec<PluginEntry>>,
    /// Independent loadorder.txt sequence. Neither list repairs the other.
    pub load_order: Option<Vec<Name>>,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    UnsafePath,
    MissingInstance,
    MissingConfig,
    MissingProfile,
    AmbiguousConfig,
    RedirectedPath,
    UnsupportedGame,
    UnsupportedFormat,
    DuplicateName,
    TooLarge,
    ChangedInputs,
    Io(std::io::ErrorKind),
}

/// Read only the exact instance (portable or per-instance global directory)
/// and explicitly selected profile. No environment or registry discovery.
/// Only the standard directory layout within the supplied root is supported.
pub fn snapshot(instance: &Path, profile: &str) -> Result<Snapshot, Error> {
    snapshot_after_first(instance, profile, || {})
}

fn snapshot_after_first(
    instance: &Path,
    profile: &str,
    after_first: impl FnOnce(),
) -> Result<Snapshot, Error> {
    let profile = name(profile)?;
    let first = read::capture(instance, &profile.name)?;
    after_first();
    let second = read::capture(instance, &profile.name).map_err(|_| Error::ChangedInputs)?;
    if first != second {
        return Err(Error::ChangedInputs);
    }
    parse(first, profile)
}

fn valid_component(value: &str) -> bool {
    if value.is_empty()
        || value.len() > 255
        || !value.is_ascii()
        || value.starts_with(' ')
        || value.ends_with([' ', '.'])
        || value
            .bytes()
            .any(|b| b.is_ascii_control() || b"<>:\"/\\|?*~".contains(&b))
    {
        return false;
    }
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (stem.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.as_bytes()[3].is_ascii_digit());
    !reserved
}

fn name(value: &str) -> Result<Name, Error> {
    if !valid_component(value) {
        return Err(Error::UnsafePath);
    }
    Ok(Name {
        id: value.to_ascii_lowercase(),
        name: value.to_owned(),
    })
}

fn lines(bytes: &[u8]) -> Result<impl Iterator<Item = &str>, Error> {
    let content = std::str::from_utf8(bytes).map_err(|_| Error::UnsupportedFormat)?;
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    if content
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || content
            .as_bytes()
            .iter()
            .enumerate()
            .any(|(i, b)| *b == b'\r' && content.as_bytes().get(i + 1) != Some(&b'\n'))
    {
        return Err(Error::UnsupportedFormat);
    }
    Ok(content.lines().filter(|line| !line.trim().is_empty()))
}

// Check the syntax of ignored values too. Qt supports multiline quoted
// values and continuations, which could change the meaning of subsequent
// section headers. This reader accepts only single-line assignments.
fn single_line_ini_value(value: &str) -> bool {
    let mut quoted = false;
    let mut escaped = false;
    for byte in value.bytes() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            quoted = !quoted;
        }
    }
    !quoted && !escaped && !value.ends_with('\\')
}

fn configuration(bytes: &[u8], root: &Path) -> Result<Game, Error> {
    let mut section = "";
    let mut open_hash_line = false;
    let mut fields = BTreeMap::new();
    for raw in lines(bytes)? {
        let line = raw.trim();
        // Full-line comments may be indented. Only ';' starts a comment in Qt:
        // a '#' line with an open quote or continuation can absorb later lines.
        if line.starts_with(';') {
            continue;
        }
        if line.starts_with('#') {
            open_hash_line |= !single_line_ini_value(line);
            continue;
        }
        if line.starts_with('[') {
            // Do not guess where an open '#' line ends: this header may be
            // part of it, leaving subsequent keys in the previous section.
            if open_hash_line {
                return Err(Error::UnsupportedFormat);
            }
            let header = line
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .ok_or(Error::UnsupportedFormat)?;
            // The entire line must be a canonical header. In particular,
            // trailing text and whitespace inside brackets can alter which
            // section Qt assigns subsequent keys to.
            if raw != line
                || header.is_empty()
                || header.trim() != header
                || header.contains(['[', ']', '%', '\\', ';', '#', '=', '"'])
                || header.chars().any(char::is_control)
            {
                return Err(Error::UnsupportedFormat);
            }
            section = header;
            continue;
        }
        let (key, value) = line.split_once('=').ok_or(Error::UnsupportedFormat)?;
        let key = key.trim();
        let value = value.trim();
        if section.is_empty()
            || key.is_empty()
            || key.contains(['[', ']', '"', ';', '#'])
            || !single_line_ini_value(value)
        {
            return Err(Error::UnsupportedFormat);
        }
        // Qt's INI keys may be escaped, and '/' separates sections from keys.
        // Refuse both in the sections that control discovery because they
        // could conceal a second path key.
        if matches!(
            section.to_ascii_lowercase().as_str(),
            "general" | "settings"
        ) && key.contains(['%', '\\', '/'])
        {
            return Err(Error::UnsupportedFormat);
        }
        let field = match (
            section.to_ascii_lowercase().as_str(),
            key.to_ascii_lowercase().as_str(),
        ) {
            ("general", "gamename") => "game",
            ("settings", "base_directory") => "base",
            ("settings", "profiles_directory") => "profiles",
            ("settings", "mod_directory") => "mods",
            ("settings", "overwrite_directory") => "overwrite",
            _ => continue,
        };
        if fields.insert(field, value).is_some() {
            return Err(Error::AmbiguousConfig);
        }
    }
    let game = match fields.get("game").copied() {
        Some("Skyrim Special Edition") => Game::SkyrimSe,
        Some("Fallout 4") => Game::Fallout4,
        _ => return Err(Error::UnsupportedGame),
    };
    let root = root.to_str().ok_or(Error::UnsafePath)?.replace('\\', "/");
    if let Some(base) = fields.get("base") {
        if !base.is_empty() && *base != root {
            return Err(Error::RedirectedPath);
        }
    }
    for folder in ["profiles", "mods", "overwrite"] {
        if let Some(value) = fields.get(folder) {
            if !value.is_empty()
                && *value != format!("%BASE_DIR%/{folder}")
                && *value != format!("{root}/{folder}")
            {
                return Err(Error::RedirectedPath);
            }
        }
    }
    Ok(game)
}

fn unique<T>(
    bytes: &[u8],
    mut entry: impl FnMut(&str) -> Result<(String, T), Error>,
) -> Result<Vec<T>, Error> {
    let mut seen = BTreeSet::new();
    let mut output = Vec::new();
    for line in lines(bytes)?.filter(|line| !line.starts_with('#')) {
        let (id, value) = entry(line)?;
        if !seen.insert(id) {
            return Err(Error::DuplicateName);
        }
        output.push(value);
    }
    Ok(output)
}

// A '*' row is content MO2 does not manage. MO2 labels built-in DLC, Creation
// Club and other unmanaged content with these exact English prefixes. The label
// is display data, not a folder name; the rest must still pass the name check.
fn foreign_name(value: &str) -> Result<Name, Error> {
    let Some(rest) = ["DLC: ", "Creation Club: ", "Unmanaged: "]
        .iter()
        .find_map(|prefix| value.strip_prefix(prefix))
    else {
        return name(value);
    };
    name(rest)?;
    Ok(Name {
        id: value.to_ascii_lowercase(),
        name: value.to_owned(),
    })
}

fn mods(bytes: &[u8]) -> Result<Vec<ModEntry>, Error> {
    unique(bytes, |line| {
        let state = match line.as_bytes().first() {
            Some(b'+') => ModState::Enabled,
            Some(b'-') => ModState::Disabled,
            Some(b'*') => ModState::Foreign,
            _ => return Err(Error::UnsupportedFormat),
        };
        let name = match state {
            ModState::Foreign => foreign_name(&line[1..])?,
            ModState::Enabled | ModState::Disabled => name(&line[1..])?,
        };
        let separator = name.id.ends_with("_separator");
        Ok((
            name.id.clone(),
            ModEntry {
                name,
                state,
                separator,
            },
        ))
    })
}

fn plugin_name(value: &str) -> Result<Name, Error> {
    let name = name(value)?;
    if ![".esp", ".esm", ".esl"]
        .iter()
        .any(|ext| name.id.ends_with(ext) && name.id.len() > ext.len())
    {
        return Err(Error::UnsupportedFormat);
    }
    Ok(name)
}

fn plugins(bytes: &[u8]) -> Result<Vec<PluginEntry>, Error> {
    unique(bytes, |line| {
        let (enabled, value) = match line.strip_prefix('*') {
            Some(value) => (true, value),
            None => (false, line),
        };
        let name = plugin_name(value)?;
        Ok((name.id.clone(), PluginEntry { name, enabled }))
    })
}

fn load_order(bytes: &[u8]) -> Result<Vec<Name>, Error> {
    unique(bytes, |line| {
        let name = plugin_name(line)?;
        Ok((name.id.clone(), name))
    })
}

fn parse(input: read::Capture, profile: Name) -> Result<Snapshot, Error> {
    let mut warnings = vec![
        Warning::VirtualDataUnverified,
        Warning::ImplicitPluginsUnverified,
        Warning::ArchiveLoadsUnknown,
        Warning::EffectiveIniUnknown,
    ];
    let game = input.game;
    let mods_high_to_low = input.mods.as_deref().map(mods).transpose()?;
    let plugins = input.plugins.as_deref().map(plugins).transpose()?;
    let load_order = input.load_order.as_deref().map(load_order).transpose()?;
    match &mods_high_to_low {
        None => warnings.push(Warning::MissingModList),
        Some(mods) if mods.iter().any(|m| m.state == ModState::Foreign) => {
            warnings.push(Warning::ForeignMods)
        }
        Some(_) => (),
    }
    if plugins.is_none() {
        warnings.push(Warning::MissingPlugins);
    }
    if load_order.is_none() {
        warnings.push(Warning::MissingLoadOrder);
    }
    if let (Some(plugins), Some(order)) = (&plugins, &load_order) {
        let listed: Vec<_> = plugins.iter().map(|p| &p.name.id).collect();
        let ordered: Vec<_> = order.iter().map(|p| &p.id).collect();
        let listed_set: BTreeSet<_> = listed.iter().copied().collect();
        let ordered_set: BTreeSet<_> = ordered.iter().copied().collect();
        if listed_set != ordered_set {
            warnings.push(Warning::PluginSetMismatch);
        }
        if listed
            .iter()
            .copied()
            .filter(|id| ordered_set.contains(id))
            .ne(ordered.iter().copied().filter(|id| listed_set.contains(id)))
        {
            warnings.push(Warning::PluginOrderMismatch);
        }
    }
    Ok(Snapshot {
        game,
        profile,
        mods_high_to_low,
        plugins,
        load_order,
        warnings,
    })
}

#[cfg(test)]
mod tests;
