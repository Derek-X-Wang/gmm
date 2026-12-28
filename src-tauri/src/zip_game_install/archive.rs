//! Structural check of a ZIP held in memory, before GMM's own planner and
//! extractor see it. Platform-independent and without I/O.
//!
//! The extractor already refuses traversal, symlinks and many unsafe names. It
//! reads the central directory only, and its ZIP reader silently keeps one of
//! two entries with the same name. This check accepts only an archive that
//! every reader must understand the same way: one directory at the very end,
//! records that follow each other without gaps, local headers that agree with
//! it, and plain names. Some valid archives are therefore refused.

use std::collections::{BTreeMap, BTreeSet};

pub const MAX_ENTRIES: usize = 256;
/// Bytes in one whole relative path.
pub const MAX_PATH: usize = 240;
/// Components in one path, including the file name.
pub const MAX_DEPTH: usize = 16;
/// Files and directories together, including directories that are only implied
/// by the paths below them.
pub const MAX_PATHS: usize = 1024;
/// Bytes in all of those paths together.
pub const MAX_PATH_BYTES: usize = 64 * 1024;

const END: u32 = 0x0605_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;
const DESCRIPTOR: u32 = 0x0807_4b50;
const END_LEN: usize = 22;
const CENTRAL_LEN: usize = 46;
const LOCAL_LEN: usize = 30;

const FLAG_DESCRIPTOR: u16 = 1 << 3;
/// Deflate level hints, a data descriptor and UTF-8 names. Everything else,
/// such as encryption, is refused.
const FLAGS_ALLOWED: u16 = 0b0110 | FLAG_DESCRIPTOR | 1 << 11;

/// Extra fields that can replace the sizes (ZIP64) or the name (Unicode path).
const EXTRA_REFUSED: [u16; 2] = [0x0001, 0x7075];

type Result<T> = std::result::Result<T, String>;

/// Counts the distinct paths of one tree. Charge a path before storing it or
/// creating anything for it. The archive, the plan and the files on disk are
/// all held to these limits, so an accepted archive can also be read back.
#[derive(Default)]
pub struct Budget {
    paths: usize,
    bytes: usize,
}

impl Budget {
    pub fn charge(&mut self, path: &str) -> Result<()> {
        // Length first, so that nothing below handles or prints a long name.
        if path.len() > MAX_PATH {
            return Err(format!("a path is longer than {MAX_PATH} bytes"));
        }
        if path.split('/').count() > MAX_DEPTH {
            return Err(format!("a path has more than {MAX_DEPTH} levels"));
        }
        let within = |used: usize, more: usize, limit: usize| {
            used.checked_add(more).filter(|total| *total <= limit)
        };
        self.paths = within(self.paths, 1, MAX_PATHS)
            .ok_or_else(|| format!("more than {MAX_PATHS} files and directories"))?;
        self.bytes = within(self.bytes, path.len(), MAX_PATH_BYTES)
            .ok_or_else(|| format!("all paths together exceed {MAX_PATH_BYTES} bytes"))?;
        Ok(())
    }
}

fn take(bytes: &[u8], at: usize, len: usize) -> Result<&[u8]> {
    at.checked_add(len)
        .and_then(|end| bytes.get(at..end))
        .ok_or_else(|| "the archive is truncated".to_owned())
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    let raw = take(bytes, at, 2)?;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    let raw = take(bytes, at, 4)?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn len_at(bytes: &[u8], at: usize) -> Result<usize> {
    Ok(u32_at(bytes, at)? as usize)
}

/// Refuse a component that Windows could treat as another name, a device, a
/// stream or a different directory.
pub fn check_component(part: &str) -> Result<()> {
    let refuse = |why: &str| Err(format!("unsafe name {part:?}: {why}"));
    if part.is_empty() || part == "." || part == ".." {
        return refuse("empty or relative component");
    }
    if part.len() > 240 {
        return refuse("too long");
    }
    if !part.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        return refuse("only plain ASCII is accepted");
    }
    if part.contains(['<', '>', ':', '"', '|', '?', '*', '\\', '/']) {
        return refuse("reserved character");
    }
    if part.ends_with(['.', ' ']) {
        return refuse("trailing dot or space");
    }
    // `LONGNA~1.EXE` can already be another file's generated short name.
    if part
        .as_bytes()
        .windows(2)
        .any(|pair| pair[0] == b'~' && pair[1].is_ascii_digit())
    {
        return refuse("looks like a generated short name");
    }
    let stem = part.split('.').next().unwrap_or("").trim_end();
    let stem = stem.to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix)
            .is_some_and(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit())
    };
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || numbered("COM")
        || numbered("LPT")
    {
        return refuse("reserved device name");
    }
    Ok(())
}

fn check_extra(mut extra: &[u8]) -> Result<()> {
    while !extra.is_empty() {
        let id = u16_at(extra, 0).map_err(|_| "malformed extra field")?;
        let len = usize::from(u16_at(extra, 2).map_err(|_| "malformed extra field")?);
        take(extra, 4, len).map_err(|_| "malformed extra field")?;
        if EXTRA_REFUSED.contains(&id) {
            return Err(format!("extra field 0x{id:04x} is not supported"));
        }
        extra = &extra[4 + len..];
    }
    Ok(())
}

/// The entry must be a plain file or a directory by every attribute it has.
fn check_kind(name: &str, attributes: u32, is_dir: bool) -> Result<()> {
    let (unix, dos) = ((attributes >> 16) & 0o170_000, attributes & 0xffff);
    let plain = match unix {
        0 => true,
        0o040_000 => is_dir,
        0o100_000 => !is_dir,
        _ => false,
    };
    // Device 0x40 and reparse point 0x400; directory 0x10.
    if !plain || dos & 0x440 != 0 || (dos & 0x10 != 0 && !is_dir) {
        return Err(format!("{name:?} is a link, a special file or mislabelled"));
    }
    Ok(())
}

/// Check one local record against its central entry and return its byte range.
fn check_local(bytes: &[u8], central: &[u8], name: &[u8]) -> Result<(usize, usize)> {
    let start = len_at(central, 42)?;
    let header = take(bytes, start, LOCAL_LEN)?;
    if u32_at(header, 0)? != LOCAL {
        return Err("a local header is missing".into());
    }
    let (name_len, extra_len) = (
        usize::from(u16_at(header, 26)?),
        usize::from(u16_at(header, 28)?),
    );
    // Flags and method are next to each other in both headers.
    if take(bytes, start + LOCAL_LEN, name_len)? != name || header[6..10] != central[8..12] {
        return Err("a local header disagrees with the directory".into());
    }
    check_extra(take(bytes, start + LOCAL_LEN + name_len, extra_len)?)?;
    // CRC and both sizes, 12 bytes.
    let sizes = &central[16..28];
    let streamed = u16_at(central, 8)? & FLAG_DESCRIPTOR != 0;
    if header[14..26] != *sizes && !(streamed && header[14..26] == [0; 12]) {
        return Err("a local header disagrees with the directory".into());
    }
    let mut end = start + LOCAL_LEN + name_len + extra_len;
    take(bytes, end, len_at(central, 20)?)?;
    end += len_at(central, 20)?;
    if streamed {
        if u32_at(bytes, end)? == DESCRIPTOR {
            end += 4;
        }
        if take(bytes, end, 12)? != sizes {
            return Err("a data descriptor disagrees with the directory".into());
        }
        end += 12;
    }
    Ok((start, end))
}

/// Accept only an unambiguous archive; see the module text.
pub fn check(bytes: &[u8]) -> Result<()> {
    let end_at = bytes
        .len()
        .checked_sub(END_LEN)
        .ok_or("this is not a ZIP archive")?;
    let end = &bytes[end_at..];
    if u32_at(end, 0)? != END || u16_at(end, 20)? != 0 {
        return Err("expected a ZIP that ends with its directory and no comment".into());
    }
    let count = usize::from(u16_at(end, 10)?);
    let (size, directory) = (len_at(end, 12)?, len_at(end, 16)?);
    if u32_at(end, 4)? != 0
        || usize::from(u16_at(end, 8)?) != count
        || directory.checked_add(size) != Some(end_at)
    {
        return Err("split, ZIP64 or inconsistent archives are not supported".into());
    }
    if count == 0 || count > MAX_ENTRIES {
        return Err(format!(
            "expected 1 to {MAX_ENTRIES} entries, found {count}"
        ));
    }

    let mut at = directory;
    let mut ranges = Vec::with_capacity(count);
    // Lower-case path without its final slash, to whether it is a directory.
    let mut names = BTreeMap::new();
    let mut parents = BTreeSet::new();
    let mut budget = Budget::default();
    for _ in 0..count {
        let central = take(bytes, at, CENTRAL_LEN)?;
        if u32_at(central, 0)? != CENTRAL {
            return Err("a directory entry is missing".into());
        }
        let name_len = usize::from(u16_at(central, 28)?);
        let extra_len = usize::from(u16_at(central, 30)?);
        let comment_len = usize::from(u16_at(central, 32)?);
        // One more for the slash that ends a directory's name.
        if name_len > MAX_PATH + 1 {
            return Err(format!("a path is longer than {MAX_PATH} bytes"));
        }
        let raw = take(bytes, at + CENTRAL_LEN, name_len)?;
        check_extra(take(bytes, at + CENTRAL_LEN + name_len, extra_len)?)?;
        at += CENTRAL_LEN + name_len + extra_len + comment_len;

        let name = std::str::from_utf8(raw).map_err(|_| "a name is not plain ASCII")?;
        let (path, is_dir) = match name.strip_suffix('/') {
            Some(path) => (path, true),
            None => (name, false),
        };
        path.split('/').try_for_each(check_component)?;
        let (packed, unpacked) = (u32_at(central, 20)?, u32_at(central, 24)?);
        let supported = match u16_at(central, 10)? {
            0 => packed == unpacked,
            8 => true,
            _ => false,
        };
        if !supported
            || u16_at(central, 8)? & !FLAGS_ALLOWED != 0
            || u16_at(central, 34)? != 0
            || (is_dir && unpacked != 0)
        {
            return Err(format!("{name:?} uses an unsupported ZIP feature"));
        }
        check_kind(name, u32_at(central, 38)?, is_dir)?;

        let lower = path.to_ascii_lowercase();
        // The path itself is within its limits before its parents are stored.
        if !parents.contains(&lower) {
            budget.charge(&lower)?;
        }
        for (slash, _) in lower.match_indices('/') {
            let parent = &lower[..slash];
            if parents.contains(parent) {
                continue;
            }
            if !names.contains_key(parent) {
                budget.charge(parent)?;
            }
            parents.insert(parent.to_owned());
        }
        if names.insert(lower, is_dir).is_some() {
            return Err(format!("{name:?} appears twice, ignoring case"));
        }
        ranges.push(check_local(bytes, central, raw)?);
    }
    if at != end_at {
        return Err("the directory has unexpected data".into());
    }
    if let Some(name) = parents.iter().find(|name| names.get(*name) == Some(&false)) {
        return Err(format!("{name:?} is both a file and a directory"));
    }

    // Local records must cover everything before the directory, once.
    ranges.sort_unstable();
    let mut expected = 0;
    for (start, end) in ranges {
        if start != expected {
            return Err("local records overlap or hide other data".into());
        }
        expected = end;
    }
    if expected != directory {
        return Err("local records overlap or hide other data".into());
    }
    Ok(())
}
