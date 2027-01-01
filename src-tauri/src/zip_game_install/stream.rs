//! Bounded-memory core of a fresh ordinary ZIP installation: what an archive
//! will create, how much space that needs, and its extraction.
//!
//! Platform-independent. Memory holds the checked entry list, whose size
//! `archive::INSTALL_LIMITS` bounds, and fixed buffers. Packed and unpacked
//! file contents only ever pass through one buffer.

// Each including crate uses a different part.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use gmm_lib::core::zip_import::{self, ListedEntry};
use sha2::{Digest as _, Sha256};
use zip::{CompressionMethod, ZipArchive};

use super::archive::{self, Budget, Entry, Paged, INSTALL_LIMITS, MAX_DEPTH};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub const BUFFER: usize = 64 * 1024;

/// No DEFLATE stream expands further: 258 bytes from two bits.
const DEFLATE_MAX_RATIO: u64 = 1032;

/// A fresh installation may expand at most this many times once it unpacks to
/// more than [`RATIO_EXEMPT`] bytes. This is a policy against ZIP bombs, not a
/// format limit: game data, much of it already compressed, stays far below it.
const MAX_RATIO: u64 = 200;

/// Sparse or padded files of up to this size may compress as well as they can.
const RATIO_EXEMPT: u64 = 64 * 1024 * 1024;

/// Most JSON bytes the receipt may spend on EXE candidates. The receipt has to
/// stay below the 64 MiB that a receipt reader accepts.
const MAX_CANDIDATE_BYTES: u64 = 60 * 1024 * 1024;

/// Bytes set aside for each file or directory record, on top of its content.
const RECORD: u64 = 4096;

/// Portable GMM packages are reserved for their verifying reader. Refuse one
/// before the ordinary importer can normalize or filter its entries.
pub fn refuse_gmm_package<'a>(names: impl Iterator<Item = (&'a str, bool)>) -> Result<()> {
    let (mut manifest, mut root) = (false, false);
    for (path, is_dir) in names {
        manifest |= path == "manifest.json" && !is_dir;
        root |= is_dir && matches!(path, "game" | "save");
    }
    if manifest && root {
        return Err("GMM package envelope requires archive-inspect and archive-reinstall".into());
    }
    Ok(())
}

/// Directories, then files with what the caller attached to them.
pub type Inventory<T> = (Vec<String>, Vec<(String, T)>);

/// What a list of entries creates, including implied directories, sorted.
/// Every directory comes after its parent.
pub fn inventory<T>(
    entries: impl IntoIterator<Item = (PathBuf, Option<T>)>,
    mut budget: Budget,
) -> Result<Inventory<T>> {
    let (mut directories, mut files) = (BTreeSet::new(), Vec::new());
    for (path, file) in entries {
        let parts: Vec<&str> = path
            .components()
            .map(|part| part.as_os_str().to_str().ok_or("a name is not Unicode"))
            .collect::<std::result::Result<_, _>>()?;
        for end in 1..=parts.len() - usize::from(file.is_some()) {
            let directory = parts[..end].join("/");
            if !directories.contains(&directory) {
                budget.charge(&directory)?;
                directories.insert(directory);
            }
        }
        if let Some(file) = file {
            let path = parts.join("/");
            budget.charge(&path)?;
            files.push((path, file));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if files.is_empty() {
        return Err("the archive has no files to import".into());
    }
    Ok((directories.into_iter().collect(), files))
}

/// What one checked archive creates. Sizes come from directory and local
/// records that agree; extraction holds the actual output to them.
#[derive(Debug)]
pub struct Plan {
    entries: Vec<Entry>,
    pub directories: Vec<String>,
    /// Each file's path, and the entry that supplies it.
    pub files: Vec<(String, usize)>,
    /// All file contents together.
    pub unpacked: u64,
    candidate_bytes: u64,
}

impl Plan {
    /// Reads headers only, and writes nothing.
    pub fn read<R: Read + Seek>(mut input: R) -> Result<Self> {
        Self::of(archive::read(&mut input, &INSTALL_LIMITS)?).and_then(|plan| {
            // The decoder must see the same archive before anything is written.
            plan.decoder(input)?;
            Ok(plan)
        })
    }

    pub fn of(entries: Vec<Entry>) -> Result<Self> {
        refuse_gmm_package(
            entries
                .iter()
                .map(|entry| (entry.path.as_str(), entry.is_dir)),
        )?;
        // No reader can produce this much, whatever its size.
        if let Some(entry) = entries.iter().find(|entry| {
            entry.deflated && entry.unpacked > entry.packed.saturating_mul(DEFLATE_MAX_RATIO)
        }) {
            let path = &entry.path;
            return Err(format!("{path:?} declares more data than it can contain").into());
        }
        let names = zip_import::listed_names(entries.iter().map(|entry| ListedEntry {
            name: entry.path.clone(),
            is_dir: entry.is_dir,
            // The structural check refused every link.
            is_symlink: false,
            size: entry.unpacked,
        }))?;
        let (directories, files) = inventory(names, Budget::new(INSTALL_LIMITS))?;
        // Only files that will be extracted count, stored ones at their size.
        // Headers, directories and skipped entries cannot dilute the ratio.
        let (mut packed, mut unpacked, mut candidate_bytes) = (0u64, 0u64, 0u64);
        for (path, index) in &files {
            let entry = &entries[*index];
            if expands_too_far(entry.packed, entry.unpacked) {
                return Err(format!("{path:?} expands more than {MAX_RATIO} times").into());
            }
            packed = packed
                .checked_add(entry.packed)
                .ok_or("the declared sizes overflow")?;
            unpacked = unpacked
                .checked_add(entry.unpacked)
                .ok_or("the declared sizes overflow")?;
            if is_exe(path) {
                // Fixed fields and digest, then one identity for each parent.
                let parents = path.matches('/').count();
                debug_assert!(parents < MAX_DEPTH);
                candidate_bytes += (256 + path.len() + 64 * parents) as u64;
            }
        }
        if expands_too_far(packed, unpacked) {
            return Err(format!("the archive expands more than {MAX_RATIO} times").into());
        }
        if candidate_bytes > MAX_CANDIDATE_BYTES {
            return Err("the archive has too many EXE files to record".into());
        }
        Ok(Self {
            entries,
            directories,
            files,
            unpacked,
            candidate_bytes,
        })
    }

    /// Open the payload decoder and hold its view of every entry to ours.
    fn decoder<R: Read + Seek>(&self, input: R) -> Result<ZipArchive<Paged<R>>> {
        let mut zip = ZipArchive::new(Paged::new(input)?)?;
        let mut same = zip.len() == self.entries.len();
        for (index, entry) in self.entries.iter().enumerate() {
            if !same {
                break;
            }
            let seen = zip.by_index_raw(index)?;
            let method = if entry.deflated {
                CompressionMethod::Deflated
            } else {
                CompressionMethod::Stored
            };
            same = seen.name().strip_suffix('/').unwrap_or(seen.name()) == entry.path
                && seen.is_dir() == entry.is_dir
                && seen.compression() == method
                && seen.crc32() == entry.crc32
                && seen.compressed_size() == entry.packed
                && seen.size() == entry.unpacked
                && seen.data_start() == entry.data;
        }
        if !same {
            return Err("the archive is ambiguous".into());
        }
        Ok(zip)
    }

    /// Extract into a new, empty directory that the caller holds. Every
    /// directory and file is created exclusively. Returns the SHA-256 of what
    /// was written for each of `files`.
    pub fn extract<R: Read + Seek>(&self, input: R, content: &Path) -> Result<Vec<String>> {
        let mut zip = self.decoder(input)?;
        // One component at a time: a verbatim path does not translate slashes.
        let below = |path: &str| {
            path.split('/')
                .fold(content.to_owned(), |at, part| at.join(part))
        };
        for directory in &self.directories {
            fs::create_dir(below(directory))?;
        }
        let mut left = self.unpacked;
        let mut buffer = vec![0; BUFFER];
        let mut digests = Vec::with_capacity(self.files.len());
        for (path, index) in &self.files {
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(below(path))?;
            let declared = self.entries[*index].unpacked;
            let digest = copy_declared(
                zip.by_index(*index)?,
                &mut output,
                declared,
                &mut left,
                &mut buffer,
            )
            .map_err(|error| -> Box<dyn Error> {
                // Keep a full disk recognizable; name the entry otherwise.
                if out_of_space(error.as_ref()) {
                    return error;
                }
                format!("{path:?}: {error}").into()
            })?;
            digests.push(digest);
        }
        if left != 0 {
            return Err("the archive produced less data than declared".into());
        }
        Ok(digests)
    }

    /// Upper estimate of what extraction and the receipt occupy. `None` when
    /// it cannot be represented.
    pub fn content_space(&self, cluster: u64) -> Option<u64> {
        let files = self.files.iter().try_fold(0u64, |total, (_, index)| {
            total
                .checked_add(allocated(self.entries[*index].unpacked, cluster)?)?
                .checked_add(RECORD)
        })?;
        let directories =
            (self.directories.len() as u64).checked_mul(cluster.checked_add(RECORD)?)?;
        // The stage, its two directories, the receipt and an attempt record.
        let own = allocated(self.candidate_bytes.checked_add(BUFFER as u64)?, cluster)?
            .checked_add(cluster.checked_add(RECORD)?.checked_mul(5)?)?;
        files.checked_add(directories)?.checked_add(own)
    }
}

/// Judges declared sizes, to which extraction then holds the actual output. If
/// nothing is packed, only the exemption is left. A saturated product is at
/// least as large as any declared size.
fn expands_too_far(packed: u64, unpacked: u64) -> bool {
    unpacked > RATIO_EXEMPT && unpacked > packed.saturating_mul(MAX_RATIO)
}

fn is_exe(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
}

fn allocated(bytes: u64, cluster: u64) -> Option<u64> {
    bytes.checked_next_multiple_of(cluster)
}

/// What the retained archive copy occupies.
pub fn copy_space(packed: u64, cluster: u64) -> Option<u64> {
    allocated(packed, cluster)?.checked_add(RECORD)
}

/// Copy exactly `declared` bytes through `buffer` and return their SHA-256.
/// Data beyond the declaration, or beyond what is `left` for the whole
/// archive, is refused before any of the buffer that holds it is written.
/// Reading to the end also makes a ZIP entry's reader verify its CRC-32.
pub fn copy_declared(
    mut input: impl Read,
    output: &mut impl Write,
    declared: u64,
    left: &mut u64,
    buffer: &mut [u8],
) -> Result<String> {
    let mut expected = declared;
    let mut digest = Sha256::new();
    loop {
        let read = match input.read(buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        expected = expected
            .checked_sub(read as u64)
            .ok_or("more data than declared")?;
        *left = left
            .checked_sub(read as u64)
            .ok_or("more data than declared for the whole archive")?;
        output.write_all(&buffer[..read])?;
        digest.update(&buffer[..read]);
    }
    if expected != 0 {
        return Err("less data than declared".into());
    }
    Ok(hex::encode(digest.finalize()))
}

/// What the caller may still use on the destination volume. An observation:
/// it reserves nothing, so a write can still fail later.
#[derive(Debug, Clone, Copy)]
pub struct Volume {
    pub available: u64,
    pub cluster: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum SpaceError {
    #[error(
        "not enough free space: {needed} bytes are needed, {available} are available and \
         {reserve} of those must stay free"
    )]
    Short {
        needed: u64,
        available: u64,
        reserve: u64,
    },
    #[error("the free space of the destination volume could not be measured: {0}")]
    Unmeasured(io::Error),
}

impl Volume {
    /// At least a tenth of the available bytes, rounded up, stays unused.
    pub fn require(&self, needed: Option<u64>) -> std::result::Result<(), SpaceError> {
        let needed = needed.unwrap_or(u64::MAX);
        let reserve = self.available.div_ceil(10);
        if needed > self.available - reserve {
            return Err(SpaceError::Short {
                needed,
                available: self.available,
                reserve,
            });
        }
        Ok(())
    }
}

/// Whether an operation stopped for lack of space, before or during a write.
pub fn out_of_space(error: &(dyn Error + 'static)) -> bool {
    error.is::<SpaceError>()
        || error.downcast_ref::<io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
            )
                // ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL, ERROR_DISK_QUOTA_EXCEEDED.
                || cfg!(windows) && matches!(error.raw_os_error(), Some(39 | 112 | 1295))
        })
}
