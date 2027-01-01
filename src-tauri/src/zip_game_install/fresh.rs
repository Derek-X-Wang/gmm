//! Windows side of a fresh ordinary installation: the held source ZIP, its
//! verified private copy, free space and the stage. The archive and its
//! contents are streamed; neither is ever collected in memory.

use std::fs::File;
use std::io::{self, Seek as _};
use std::ptr;

use gmm_lib::command_error::{CommandError, CommandResult};
use gmm_lib::core::error::SurfaceFailureKind::{self, ZipArchiveRejected, ZipSourceUnavailable};
use std::path::Path;
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetVolumePathNameW,
};

use super::common::{open_source, Held, HeldArchive, Tree, TreeScope};
use super::receipt::StagedInstall;
use super::stream::{self, Plan, SpaceError, Volume};
use super::windows_files::{
    fingerprint_open_regular, regular_identity, AnchoredDir, FileIdentity, Fingerprint,
};
use super::{private, Result, ARCHIVE, CONTENT};

/// A caller's ordinary ZIP, checked and digested. As with every held source,
/// nobody can write, rename or delete it or its parents while this lives.
pub(super) struct FreshSource {
    _held: Held,
    file: File,
    path: String,
    length: u64,
    fingerprint: Fingerprint,
    plan: Plan,
}

impl FreshSource {
    pub(super) fn open(path: &Path) -> CommandResult<Self> {
        let failed = |kind: SurfaceFailureKind| {
            move |error: Box<dyn std::error::Error>| CommandError {
                kind,
                message: error.to_string(),
            }
        };
        let source = open_source(path).map_err(failed(ZipSourceUnavailable))?;
        // Headers first: an unsupported archive is refused without reading
        // through all of its data.
        let plan = Plan::read(&source.file).map_err(failed(ZipArchiveRejected))?;
        let (length, fingerprint) =
            digest(&source.file, u64::MAX).map_err(failed(ZipSourceUnavailable))?;
        Ok(Self {
            _held: source.held,
            file: source.file,
            path: source.path,
            length,
            fingerprint,
            plan,
        })
    }

    #[allow(dead_code)] // The example confirms the digest alone.
    pub(super) fn directories(&self) -> &[String] {
        &self.plan.directories
    }

    pub(super) fn files(&self) -> impl Iterator<Item = &String> {
        self.plan.files.iter().map(|(path, _)| path)
    }

    /// The archive copy and its extraction exist together from staging on;
    /// the later rename copies nothing.
    pub(super) fn require_space(&self, parent: &AnchoredDir) -> Result<()> {
        let volume = measure(parent)?;
        let needed = stream::copy_space(self.length, volume.cluster)
            .and_then(|copy| copy.checked_add(self.plan.content_space(volume.cluster)?));
        Ok(volume.require(needed)?)
    }

    /// Copy the held ZIP into the stage, then verify the closed copy through
    /// the handle that pins it until publication.
    fn copy_into(&self, stage: &AnchoredDir) -> Result<File> {
        let written = private::write_new(stage, ARCHIVE, |output| {
            (&self.file).rewind()?;
            let mut buffer = vec![0; stream::BUFFER];
            let mut left = self.length;
            let read =
                stream::copy_declared(&self.file, output, self.length, &mut left, &mut buffer)?;
            if read != self.fingerprint.sha256 {
                return Err("the source file changed while it was used".into());
            }
            Ok(())
        })?;
        let pin = private::open_file(stage, ARCHIVE)?;
        if regular_identity(&pin)? != written || !self.matches_copy(&pin)? {
            return Err("staged archive file differs from its verified write".into());
        }
        Ok(pin)
    }
}

fn digest(file: &File, limit: u64) -> Result<(u64, Fingerprint)> {
    let mut start = file;
    start.rewind()?;
    fingerprint_open_regular(file, limit)?.ok_or_else(|| "the file is longer than expected".into())
}

impl HeldArchive for FreshSource {
    fn path(&self) -> &str {
        &self.path
    }

    fn identity(&self) -> FileIdentity {
        self.fingerprint.identity
    }

    fn sha256(&self) -> String {
        self.fingerprint.sha256.clone()
    }

    fn check_unchanged(&mut self) -> Result<()> {
        if digest(&self.file, self.length)? != (self.length, self.fingerprint.clone()) {
            return Err("the source file changed while it was used".into());
        }
        Ok(())
    }

    fn matches_copy(&self, copy: &File) -> Result<bool> {
        let (length, copy) = digest(copy, self.length)?;
        Ok(length == self.length && copy.sha256 == self.fingerprint.sha256)
    }
}

/// Free bytes for this user on the volume that really holds `directory`,
/// including one mounted below another drive. The held directory and its
/// parents keep the path from meaning anything else.
fn measure(directory: &AnchoredDir) -> std::result::Result<Volume, SpaceError> {
    #[cfg(test)]
    if let Some(available) = test_space::next() {
        let available = available.map_err(SpaceError::Unmeasured)?;
        return Ok(Volume {
            available,
            cluster: 4096,
        });
    }
    let checked = |ok: i32| match ok {
        0 => Err(SpaceError::Unmeasured(io::Error::last_os_error())),
        _ => Ok(()),
    };
    let path: Vec<u16> = directory.canonical.encode_utf16().chain([0]).collect();
    let mut available = 0;
    // SAFETY: `path` is NUL-terminated, the output is valid and the others are optional.
    checked(unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    })?;
    // Allocation is in clusters, whose size only the volume root reports.
    let mut root = vec![0u16; path.len() + 2];
    // SAFETY: both buffers are live, and the length is that of `root`.
    checked(unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) })?;
    let (mut sectors, mut bytes, mut free, mut total) = (0, 0, 0, 0);
    // SAFETY: the call above NUL-terminated `root`, and all outputs are valid.
    checked(unsafe {
        GetDiskFreeSpaceW(
            root.as_ptr(),
            &mut sectors,
            &mut bytes,
            &mut free,
            &mut total,
        )
    })?;
    let cluster = u64::from(sectors) * u64::from(bytes);
    if cluster == 0 {
        return Err(SpaceError::Unmeasured(io::ErrorKind::InvalidData.into()));
    }
    Ok(Volume { available, cluster })
}

/// Stage an ordinary ZIP only after the caller has confirmed its input and
/// destination. Nothing is created unless the volume has room for all of it.
/// A failure keeps what was staged, as everywhere in this module.
pub(super) fn stage_plain(
    source: &FreshSource,
    parent: &Held,
    stage_name: &str,
) -> Result<StagedInstall> {
    source.require_space(&parent.dir)?;
    let stage = private::create(&parent.dir, stage_name)?;
    let content = private::create(&stage, CONTENT)?;
    let pin = source.copy_into(&stage)?;
    // Reserve a private archive output directory during the ordinary install.
    private::create(&stage, "archives")?;
    // The copy took its share. What follows must still fit.
    let volume = measure(&stage)?;
    volume.require(source.plan.content_space(volume.cluster))?;
    let digests = source.plan.extract(&pin, &content.path)?;
    let tree = Tree::read(&content, TreeScope::installed(source.plan.unpacked))?;
    if tree.directories != source.plan.directories
        || !tree
            .files
            .iter()
            .map(|file| (&file.path, &file.file.sha256))
            .eq(source.files().zip(&digests))
    {
        return Err("the extracted files are not the planned ones".into());
    }
    Ok(StagedInstall {
        stage,
        content,
        pin,
        tree,
        save: None,
    })
}

/// Generated free-space measurements for the current test thread, used before
/// real ones.
#[cfg(test)]
#[allow(dead_code)] // Only the library's own tests use it.
pub(super) mod test_space {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::io;

    thread_local! {
        static NEXT: RefCell<VecDeque<io::Result<u64>>> = const { RefCell::new(VecDeque::new()) };
    }

    pub fn set(measurements: impl IntoIterator<Item = io::Result<u64>>) {
        NEXT.with_borrow_mut(|next| *next = measurements.into_iter().collect());
    }

    pub fn next() -> Option<io::Result<u64>> {
        NEXT.with_borrow_mut(VecDeque::pop_front)
    }

    pub fn unused() -> usize {
        NEXT.with_borrow(VecDeque::len)
    }
}
