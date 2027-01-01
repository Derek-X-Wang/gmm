//! Structural check of a ZIP, before GMM's own planner and extractor see it.
//! Platform-independent. It reads headers only, through a few small pages, so
//! an archive of any size is checked without collecting its payload.
//!
//! The extractor already refuses traversal, symlinks and many unsafe names. It
//! reads the central directory only, and its ZIP reader silently keeps one of
//! two entries with the same name. This check accepts only an archive that
//! every reader must understand the same way: one directory at the very end,
//! records that follow each other without gaps, local headers that agree with
//! it, and plain names. Some valid archives are therefore refused.
//!
//! GMM backups, restores and saves keep the small [`BACKUP_LIMITS`]. Only a
//! fresh ordinary installation reads with [`INSTALL_LIMITS`], including ZIP64.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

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

/// How much one archive, and the tree it creates, may contain.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Archive entries, directories included.
    pub entries: usize,
    /// Files and directories, including directories only implied by a path.
    pub paths: usize,
    /// Bytes in all of those paths together.
    pub path_bytes: usize,
    /// Bytes in the central directory, which bounds all metadata kept in memory.
    pub directory_bytes: u64,
    /// Whether 64-bit counts, sizes and offsets are read.
    pub zip64: bool,
}

/// Backups, restores and saves.
pub const BACKUP_LIMITS: Limits = Limits {
    entries: MAX_ENTRIES,
    paths: MAX_PATHS,
    path_bytes: MAX_PATH_BYTES,
    directory_bytes: u64::MAX,
    zip64: false,
};

/// A fresh ordinary installation. Paths scale with the entries in the same
/// proportion as above; the payload is limited by the destination volume.
#[allow(dead_code)] // Only crates with the fresh installer use these.
pub const INSTALL_LIMITS: Limits = Limits {
    entries: 200_000,
    paths: 200_000 * (MAX_PATHS / MAX_ENTRIES),
    path_bytes: 200_000 * (MAX_PATH_BYTES / MAX_ENTRIES),
    directory_bytes: 200_000 * 512,
    zip64: true,
};

const END: u32 = 0x0605_4b50;
const END64: u32 = 0x0606_4b50;
const LOCATOR64: u32 = 0x0706_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;
const DESCRIPTOR: u32 = 0x0807_4b50;
const END_LEN: usize = 22;
const END64_LEN: usize = 56;
const LOCATOR64_LEN: usize = 20;
const CENTRAL_LEN: usize = 46;
const LOCAL_LEN: usize = 30;

const FLAG_DESCRIPTOR: u16 = 1 << 3;
/// Deflate level hints, a data descriptor and UTF-8 names. Everything else,
/// such as encryption, is refused.
const FLAGS_ALLOWED: u16 = 0b0110 | FLAG_DESCRIPTOR | 1 << 11;

/// Extra field that replaces 32-bit sizes and offsets.
const EXTRA_ZIP64: u16 = 0x0001;
/// Extra field that can replace the name.
const EXTRA_UNICODE_PATH: u16 = 0x7075;

type Result<T> = std::result::Result<T, String>;

/// Counts the distinct paths of one tree. Charge a path before storing it or
/// creating anything for it. The archive, the plan and the files on disk are
/// all held to these limits, so an accepted archive can also be read back.
pub struct Budget {
    limits: Limits,
    paths: usize,
    bytes: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self::new(BACKUP_LIMITS)
    }
}

impl Budget {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            paths: 0,
            bytes: 0,
        }
    }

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
        let Limits {
            paths, path_bytes, ..
        } = self.limits;
        self.paths = within(self.paths, 1, paths)
            .ok_or_else(|| format!("more than {paths} files and directories"))?;
        self.bytes = within(self.bytes, path.len(), path_bytes)
            .ok_or_else(|| format!("all paths together exceed {path_bytes} bytes"))?;
        Ok(())
    }
}

const PAGE: usize = 8 * 1024;

/// A seekable reader that keeps a few recent pages. ZIP readers alternate
/// between the directory and scattered local headers; an ordinary buffer would
/// be discarded by every one of those seeks. Larger reads bypass the pages.
pub struct Paged<R> {
    inner: R,
    len: u64,
    at: u64,
    /// Start and bytes, most recently used first.
    pages: [(u64, Vec<u8>); 4],
}

impl<R: Read + Seek> Paged<R> {
    pub fn new(mut inner: R) -> io::Result<Self> {
        Ok(Self {
            len: inner.seek(SeekFrom::End(0))?,
            inner,
            at: 0,
            pages: Default::default(),
        })
    }

    fn load(&mut self, start: u64) -> io::Result<()> {
        let page = &mut self.pages[3];
        page.1.clear();
        self.inner.seek(SeekFrom::Start(start))?;
        let expected = (self.len - start).min(PAGE as u64);
        self.inner
            .by_ref()
            .take(expected)
            .read_to_end(&mut page.1)?;
        if page.1.len() as u64 != expected {
            page.1.clear();
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        page.0 = start;
        self.pages.rotate_right(1);
        Ok(())
    }
}

impl<R: Read + Seek> Read for Paged<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.at >= self.len {
            return Ok(0);
        }
        let read = if buffer.len() >= PAGE {
            self.inner.seek(SeekFrom::Start(self.at))?;
            self.inner.read(buffer)?
        } else {
            let start = self.at - self.at % PAGE as u64;
            match self
                .pages
                .iter()
                .position(|(page, bytes)| *page == start && !bytes.is_empty())
            {
                Some(recent) => self.pages[..=recent].rotate_right(1),
                None => self.load(start)?,
            }
            let page = &self.pages[0].1[(self.at - start) as usize..];
            let read = page.len().min(buffer.len());
            buffer[..read].copy_from_slice(&page[..read]);
            read
        };
        self.at += read as u64;
        Ok(read)
    }
}

impl<R: Read + Seek> Seek for Paged<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.len.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

/// Bounds-checked reads at absolute positions.
struct Input<R>(Paged<R>);

impl<R: Read + Seek> Input<R> {
    fn fill(&mut self, at: u64, buffer: &mut [u8]) -> Result<()> {
        at.checked_add(buffer.len() as u64)
            .filter(|end| *end <= self.0.len)
            .ok_or("the archive is truncated")?;
        self.0
            .seek(SeekFrom::Start(at))
            .and_then(|_| self.0.read_exact(buffer))
            .map_err(|error| format!("the archive could not be read: {error}"))
    }

    fn fixed<const N: usize>(&mut self, at: u64) -> Result<[u8; N]> {
        let mut bytes = [0; N];
        self.fill(at, &mut bytes)?;
        Ok(bytes)
    }

    /// `len` comes from a 16-bit field, so this never collects a payload.
    fn bytes(&mut self, at: u64, len: u16) -> Result<Vec<u8>> {
        let mut bytes = vec![0; usize::from(len)];
        self.fill(at, &mut bytes)?;
        Ok(bytes)
    }
}

/// `N` bytes of a record whose length the caller has established.
fn part<const N: usize>(record: &[u8], at: usize) -> [u8; N] {
    let mut bytes = [0; N];
    bytes.copy_from_slice(&record[at..at + N]);
    bytes
}

fn u16_at(record: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(part(record, at))
}

fn u32_at(record: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(part(record, at))
}

fn u64_at(record: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(part(record, at))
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

/// Walk every extra field. Returns the ZIP64 one, if it may be present.
fn check_extra(mut extra: &[u8], zip64: bool) -> Result<Option<&[u8]>> {
    let mut wide = None;
    while !extra.is_empty() {
        if extra.len() < 4 {
            return Err("malformed extra field".into());
        }
        let (id, len) = (u16_at(extra, 0), usize::from(u16_at(extra, 2)));
        let body = extra.get(4..4 + len).ok_or("malformed extra field")?;
        if id == EXTRA_UNICODE_PATH || (id == EXTRA_ZIP64 && (!zip64 || wide.is_some())) {
            return Err(format!("extra field 0x{id:04x} is not supported"));
        }
        if id == EXTRA_ZIP64 {
            wide = Some(body);
        }
        extra = &extra[4 + len..];
    }
    Ok(wide)
}

/// Resolve 32-bit fields against their ZIP64 replacements, which are listed in
/// the same order. `all` says that every field is listed; otherwise only the
/// saturated ones are. A field that is not saturated must repeat its value.
fn widen<const N: usize>(short: [u32; N], wide: &[u8], all: bool) -> Result<[u64; N]> {
    let listed = short.map(|value| all || value == u32::MAX);
    if wide.is_empty() || wide.len() != 8 * listed.iter().filter(|listed| **listed).count() {
        return Err("a ZIP64 field has an ambiguous length".into());
    }
    let mut values = short.map(u64::from);
    let mut at = 0;
    for index in 0..N {
        if listed[index] {
            let value = u64_at(wide, at);
            if short[index] != u32::MAX && value != values[index] {
                return Err("a ZIP64 field disagrees with its 32-bit value".into());
            }
            values[index] = value;
            at += 8;
        }
    }
    Ok(values)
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

/// One entry whose directory and local records agree.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // The backup reader only needs the check.
pub struct Entry {
    /// The path without a directory's final slash.
    pub path: String,
    pub is_dir: bool,
    pub deflated: bool,
    pub crc32: u32,
    pub packed: u64,
    pub unpacked: u64,
    /// Where the packed bytes start.
    pub data: u64,
}

/// Check one local record against its central entry. Returns where the record
/// starts, where its data starts and where the record ends.
fn check_local<R: Read + Seek>(
    input: &mut Input<R>,
    central: &[u8; CENTRAL_LEN],
    name: &[u8],
    [unpacked, packed, start]: [u64; 3],
    zip64: bool,
) -> Result<(u64, u64, u64)> {
    let header: [u8; LOCAL_LEN] = input.fixed(start)?;
    if u32_at(&header, 0) != LOCAL {
        return Err("a local header is missing".into());
    }
    let (name_len, extra_len) = (u16_at(&header, 26), u16_at(&header, 28));
    // The header was just read there, so these small steps cannot overflow.
    let name_at = start + LOCAL_LEN as u64;
    let extra_at = name_at + u64::from(name_len);
    let data = extra_at + u64::from(extra_len);
    // Flags and method are next to each other in both headers.
    if usize::from(name_len) != name.len()
        || input.bytes(name_at, name_len)? != name
        || header[6..10] != central[8..12]
    {
        return Err("a local header disagrees with the directory".into());
    }
    let extra = input.bytes(extra_at, extra_len)?;
    let wide = check_extra(&extra, zip64)?;
    let short = [u32_at(&header, 22), u32_at(&header, 18)];
    let sizes = match wide {
        // A local ZIP64 field always has both sizes.
        Some(wide) => widen(short, wide, true)?,
        None => short.map(u64::from),
    };
    let (crc32, local_crc32) = (u32_at(central, 16), u32_at(&header, 14));
    let streamed = u16_at(central, 8) & FLAG_DESCRIPTOR != 0;
    if (local_crc32, sizes) != (crc32, [unpacked, packed])
        && !(streamed && (local_crc32, sizes) == (0, [0, 0]))
    {
        return Err("a local header disagrees with the directory".into());
    }
    let mut end = data
        .checked_add(packed)
        .filter(|end| *end <= input.0.len)
        .ok_or("the archive is truncated")?;
    if streamed {
        if u32::from_le_bytes(input.fixed(end)?) == DESCRIPTOR {
            end += 4;
        }
        let mut expected = crc32.to_le_bytes().to_vec();
        match [packed, unpacked].map(u32::try_from) {
            [Ok(packed), Ok(unpacked)] if wide.is_none() && packed.max(unpacked) < u32::MAX => {
                expected.extend(packed.to_le_bytes());
                expected.extend(unpacked.to_le_bytes());
            }
            _ => {
                expected.extend(packed.to_le_bytes());
                expected.extend(unpacked.to_le_bytes());
            }
        }
        if input.bytes(end, expected.len() as u16)? != expected {
            return Err("a data descriptor disagrees with the directory".into());
        }
        end += expected.len() as u64;
    }
    Ok((start, data, end))
}

/// The central directory: number of entries, first byte and end.
fn find_directory<R: Read + Seek>(
    input: &mut Input<R>,
    limits: &Limits,
) -> Result<(u64, u64, u64)> {
    let end_at = input
        .0
        .len
        .checked_sub(END_LEN as u64)
        .ok_or("this is not a ZIP archive")?;
    let end: [u8; END_LEN] = input.fixed(end_at)?;
    if u32_at(&end, 0) != END || u16_at(&end, 20) != 0 {
        return Err("expected a ZIP that ends with its directory and no comment".into());
    }
    let unsupported = || "split, ZIP64 or inconsistent archives are not supported".to_owned();
    if u32_at(&end, 4) != 0 || u16_at(&end, 8) != u16_at(&end, 10) {
        return Err(unsupported());
    }
    let short = [
        u64::from(u16_at(&end, 10)),
        u64::from(u32_at(&end, 12)),
        u64::from(u32_at(&end, 16)),
    ];
    let ([count, size, start], directory_end) = match end_at.checked_sub(LOCATOR64_LEN as u64) {
        Some(at) if limits.zip64 && u32::from_le_bytes(input.fixed(at)?) == LOCATOR64 => {
            let locator: [u8; LOCATOR64_LEN] = input.fixed(at)?;
            let record_at = u64_at(&locator, 8);
            // One disk, and the plain record directly before its locator.
            if u32_at(&locator, 4) != 0
                || u32_at(&locator, 16) != 1
                || record_at.checked_add(END64_LEN as u64) != Some(at)
            {
                return Err(unsupported());
            }
            let record: [u8; END64_LEN] = input.fixed(record_at)?;
            let wide = [32, 40, 48].map(|at| u64_at(&record, at));
            let saturated = [u64::from(u16::MAX), u32::MAX.into(), u32::MAX.into()];
            if u32_at(&record, 0) != END64
                || u64_at(&record, 4) != END64_LEN as u64 - 12
                || u64_at(&record, 16) != 0
                || u64_at(&record, 24) != wide[0]
                || (0..3).any(|i| short[i] != saturated[i] && short[i] != wide[i])
            {
                return Err(unsupported());
            }
            (wide, record_at)
        }
        _ => (short, end_at),
    };
    if start.checked_add(size) != Some(directory_end) {
        return Err(unsupported());
    }
    // Refuse by the declared count, before any entry is read or stored.
    if count == 0 || count > limits.entries as u64 {
        return Err(format!(
            "expected 1 to {} entries, found {count}",
            limits.entries
        ));
    }
    if size > limits.directory_bytes || count > size / CENTRAL_LEN as u64 {
        return Err("the directory has an unsupported size".into());
    }
    Ok((count, start, directory_end))
}

/// Accept only an unambiguous archive within the backup limits; see the
/// module text.
pub fn check(bytes: &[u8]) -> Result<()> {
    read(Cursor::new(bytes), &BACKUP_LIMITS).map(drop)
}

/// The entries of an unambiguous archive, in directory order. Only metadata
/// is read and kept, and `limits` bounds how much of that there is.
pub fn read<R: Read + Seek>(input: R, limits: &Limits) -> Result<Vec<Entry>> {
    let input = Paged::new(input).map_err(|error| format!("the archive is unreadable: {error}"))?;
    let mut input = Input(input);
    let (count, directory, directory_end) = find_directory(&mut input, limits)?;

    let mut at = directory;
    let mut entries = Vec::with_capacity(count as usize);
    let mut ranges = Vec::with_capacity(count as usize);
    // Lower-case path without its final slash, to whether it is a directory.
    let mut names = BTreeMap::new();
    let mut parents = BTreeSet::new();
    let mut budget = Budget::new(*limits);
    for _ in 0..count {
        let central: [u8; CENTRAL_LEN] = input.fixed(at)?;
        if u32_at(&central, 0) != CENTRAL {
            return Err("a directory entry is missing".into());
        }
        let [name_len, extra_len, comment_len] = [28, 30, 32].map(|at| u16_at(&central, at));
        // One more for the slash that ends a directory's name.
        if usize::from(name_len) > MAX_PATH + 1 {
            return Err(format!("a path is longer than {MAX_PATH} bytes"));
        }
        let name_at = at + CENTRAL_LEN as u64;
        let raw = input.bytes(name_at, name_len)?;
        let extra = input.bytes(name_at + u64::from(name_len), extra_len)?;
        let wide = check_extra(&extra, limits.zip64)?;
        at = name_at
            + [name_len, extra_len, comment_len]
                .map(u64::from)
                .iter()
                .sum::<u64>();

        let name = std::str::from_utf8(&raw).map_err(|_| "a name is not plain ASCII")?;
        let (path, is_dir) = match name.strip_suffix('/') {
            Some(path) => (path, true),
            None => (name, false),
        };
        path.split('/').try_for_each(check_component)?;
        let short = [24, 20, 42].map(|at| u32_at(&central, at));
        let sizes = match wide {
            // Some writers always list all three values.
            Some(wide) => widen(short, wide, wide.len() == 24)?,
            None if limits.zip64 && short.contains(&u32::MAX) => {
                return Err(format!("{name:?} lacks its ZIP64 field"));
            }
            None => short.map(u64::from),
        };
        let [unpacked, packed, _] = sizes;
        let method = u16_at(&central, 10);
        let supported = match method {
            0 => packed == unpacked,
            8 => true,
            _ => false,
        };
        if !supported
            || u16_at(&central, 8) & !FLAGS_ALLOWED != 0
            || u16_at(&central, 34) != 0
            || (is_dir && unpacked != 0)
        {
            return Err(format!("{name:?} uses an unsupported ZIP feature"));
        }
        check_kind(name, u32_at(&central, 38), is_dir)?;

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
        let (start, data, end) = check_local(&mut input, &central, &raw, sizes, limits.zip64)?;
        ranges.push((start, end));
        entries.push(Entry {
            path: path.to_owned(),
            is_dir,
            deflated: method == 8,
            crc32: u32_at(&central, 16),
            packed,
            unpacked,
            data,
        });
    }
    if at != directory_end {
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
    Ok(entries)
}
