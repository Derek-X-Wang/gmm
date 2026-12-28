//! Internal archive writer for the isolated experiment.
//! The caller owns the private scratch root and keeps its trees quiescent.
//! No application entry point, restoration or source cleanup is provided.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::Path;

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_SHARE_READ, SYNCHRONIZE};

use serde::{Deserialize, Serialize};
use ulid::Ulid;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

use crate::windows_files::{
    normalized_handle_path, ntstatus_to_io, read_open_regular, regular_identity, sha256_hex,
    AnchoredDir, FILE_NON_DIRECTORY_FILE, FILE_READ_DATA, READ_LIMIT,
};
use crate::{archive, private};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MANIFEST: &str = "manifest.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    GameAndSave,
    SaveOnly,
}

/// Physical installation layout; the portable archive always uses `game` and
/// `save`. The normal install's extracted files are read through exact anchored
/// handles, since the existing extractor does not assign explicit child ACLs.
#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Each standalone integration crate uses its own layout.
pub enum Layout {
    Fixture,
    Installation,
}

impl Layout {
    pub fn game(self) -> &'static str {
        match self {
            Self::Fixture => "game",
            Self::Installation => "content",
        }
    }

    #[allow(dead_code)] // Used by the guard, not the standalone writer test.
    pub fn original(self) -> &'static str {
        match self {
            Self::Fixture => "original.zip",
            Self::Installation => "archive.zip",
        }
    }

    pub fn private_children(self, game: bool) -> bool {
        self == Self::Fixture || !game
    }
}

pub fn source_dir(parent: &AnchoredDir, name: &str, private_source: bool) -> Result<AnchoredDir> {
    archive::check_component(name)?;
    Ok(if private_source {
        private::open_directory(parent, name)?
    } else {
        parent.open_child_dir(name)?
    })
}

pub fn source_file(parent: &AnchoredDir, name: &str, private_source: bool) -> Result<File> {
    archive::check_component(name)?;
    let file = if private_source {
        private::open_file(parent, name)?
    } else {
        parent
            .nt_open_relative(
                name,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ,
                FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            )
            .map_err(ntstatus_to_io)?
    };
    regular_identity(&file)?;
    if Path::new(&normalized_handle_path(&file)?) != parent.path.join(name) {
        return Err("file spelling differs".into());
    }
    Ok(file)
}

#[derive(Clone, Copy)]
pub enum SaveSelection<'a> {
    Unknown,
    NoSave,
    Selected(&'a str),
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub mode: Mode,
    pub game_root: Option<String>,
    pub save_root: Option<String>,
    pub entries: Vec<Entry>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    // Both absent for a directory, including an empty directory.
    pub bytes: Option<u64>,
    pub sha256: Option<String>,
}

#[derive(Default)]
struct Snapshot {
    entries: BTreeMap<String, Option<Vec<u8>>>,
    budget: archive::Budget,
    bytes: u64,
    files: Vec<File>,
    directories: Vec<AnchoredDir>,
}

impl Snapshot {
    fn insert(&mut self, path: String, bytes: Option<Vec<u8>>) -> Result<()> {
        self.budget.charge(&path)?;
        // Reserve one explicit ZIP entry for the manifest.
        if self.entries.len() >= archive::MAX_ENTRIES - 1 {
            return Err("too many archive entries".into());
        }
        if self.entries.insert(path, bytes).is_some() {
            return Err("duplicate source path".into());
        }
        Ok(())
    }

    fn collect(&mut self, dir: AnchoredDir, prefix: &str, private_source: bool) -> Result<()> {
        self.insert(prefix.to_owned(), None)?;
        for entry in fs::read_dir(&dir.path)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or("non-Unicode source name")?;
            archive::check_component(name)?;
            let path = format!("{prefix}/{name}");
            if entry.file_type()?.is_dir() {
                self.collect(
                    source_dir(&dir, name, private_source)?,
                    &path,
                    private_source,
                )?;
            } else {
                let file = source_file(&dir, name, private_source)?;
                if file.metadata()?.len() > READ_LIMIT - self.bytes {
                    return Err("source bytes exceed the limit".into());
                }
                let (_, bytes) = read_open_regular(&file)?;
                if bytes.len() as u64 > READ_LIMIT - self.bytes {
                    return Err("source bytes exceed the limit".into());
                }
                self.bytes += bytes.len() as u64;
                self.insert(path, Some(bytes))?;
                self.files.push(file);
            }
        }
        self.directories.push(dir);
        Ok(())
    }

    fn manifest(&self, mode: Mode, save_root: Option<String>) -> Manifest {
        Manifest {
            version: 1,
            mode,
            game_root: (mode == Mode::GameAndSave).then(|| "game".to_owned()),
            save_root,
            entries: self
                .entries
                .iter()
                .map(|(path, bytes)| Entry {
                    path: path.clone(),
                    bytes: bytes.as_ref().map(|bytes| bytes.len() as u64),
                    sha256: bytes.as_ref().map(|bytes| sha256_hex(bytes)),
                })
                .collect(),
        }
    }
}

/// Source roots are relative to the owned synthetic fixture, under `game` or
/// `external`. Hold each ancestor by its exact, non-reparse name.
fn selected(
    root: &AnchoredDir,
    layout: Layout,
    path: &str,
    snapshot: &mut Snapshot,
) -> Result<AnchoredDir> {
    let mut budget = archive::Budget::default();
    budget.charge(path)?;
    let mut parts = path.split('/');
    let top = parts.next().ok_or("missing save root")?;
    if !["game", "external"].contains(&top) {
        return Err("save must be in the owned fixture's game or external tree".into());
    }
    let mut dir = private::open_directory(root, if top == "game" { layout.game() } else { top })?;
    let private_source = layout.private_children(top == "game");
    for name in parts {
        archive::check_component(name)?;
        let child = source_dir(&dir, name, private_source)?;
        snapshot.directories.push(dir);
        dir = child;
    }
    Ok(dir)
}

fn capture(
    root: &AnchoredDir,
    layout: Layout,
    mode: Mode,
    save: SaveSelection<'_>,
) -> Result<(Snapshot, Manifest)> {
    let mut snapshot = Snapshot::default();
    let save_root = match save {
        SaveSelection::Unknown => return Err("save location is unknown".into()),
        SaveSelection::NoSave if mode == Mode::SaveOnly => {
            return Err("save-only requires a selected tree".into())
        }
        SaveSelection::NoSave => None,
        SaveSelection::Selected(path) => {
            if path == "game" {
                return Err("select a save directory within the game".into());
            }
            let dir = selected(root, layout, path, &mut snapshot)?;
            if mode == Mode::GameAndSave && path.starts_with("game/") {
                // The complete game tree already contains these exact bytes.
                snapshot.directories.push(dir);
                Some(path.to_owned())
            } else {
                snapshot.collect(
                    dir,
                    "save",
                    layout.private_children(path.starts_with("game/")),
                )?;
                Some("save".to_owned())
            }
        }
    };
    if mode == Mode::GameAndSave {
        snapshot.collect(
            private::open_directory(root, layout.game())?,
            "game",
            layout.private_children(true),
        )?;
    }
    let manifest = snapshot.manifest(mode, save_root);
    if let Some(path) = &manifest.save_root {
        if snapshot.entries.get(path) != Some(&None) {
            return Err("selected save directory is missing from the snapshot".into());
        }
    }
    Ok((snapshot, manifest))
}

fn encode(snapshot: &Snapshot, manifest: &Manifest) -> Result<Vec<u8>> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file(MANIFEST, options)?;
    writer.write_all(&serde_json::to_vec(manifest)?)?;
    for (name, bytes) in &snapshot.entries {
        match bytes {
            Some(bytes) => {
                writer.start_file(name, options)?;
                writer.write_all(bytes)?;
            }
            None => writer.add_directory(format!("{name}/"), options)?,
        }
    }
    let bytes = writer.finish()?.into_inner();
    if bytes.len() as u64 > READ_LIMIT {
        return Err("archive exceeds the read limit".into());
    }
    Ok(bytes)
}

/// Verify against the captured source inventory, including exact manifest,
/// names, kinds, lengths and bytes. The ZIP structural check uses the same
/// limits and interpretation as the existing first-use experiment.
fn verify(bytes: &[u8], snapshot: &Snapshot, manifest: &Manifest) -> Result<()> {
    if bytes.len() as u64 > READ_LIMIT {
        return Err("archive exceeds the read limit".into());
    }
    archive::check(bytes)?;
    let mut zip = ZipArchive::new(Cursor::new(bytes))?;
    if zip.len() != snapshot.entries.len() + 1 {
        return Err("archive inventory length differs".into());
    }
    let expected_manifest = serde_json::to_vec(manifest)?;
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let expected = if entry.name() == MANIFEST {
            Some(expected_manifest.as_slice())
        } else if let Some(path) = entry.name().strip_suffix('/') {
            if snapshot.entries.get(path) != Some(&None) || !entry.is_dir() {
                return Err("unexpected archive directory".into());
            }
            None
        } else {
            Some(
                snapshot
                    .entries
                    .get(entry.name())
                    .and_then(Option::as_deref)
                    .ok_or("unexpected archive file")?,
            )
        };
        let expected = expected.unwrap_or(&[]);
        if entry.size() != expected.len() as u64 {
            return Err("archive entry size differs".into());
        }
        let mut actual = Vec::new();
        entry
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut actual)?;
        if actual != expected {
            return Err("archive entry bytes differ".into());
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    StageWritten,
    StageVerified,
}

/// The hook models interruption, a failed stage, or a late collision. Only the
/// generated-data test calls this function. Publication is create-only and a
/// final name is reported ready only after reopening and checking its bytes.
#[allow(dead_code)] // Standalone generated fixture entry point.
pub fn write(
    root: &AnchoredDir,
    mode: Mode,
    save: SaveSelection<'_>,
    name: &str,
    checkpoint: impl FnMut(Phase, &AnchoredDir, &str) -> Result<()>,
) -> Result<Manifest> {
    write_in(root, Layout::Fixture, mode, save, name, checkpoint)
}

pub fn write_in(
    root: &AnchoredDir,
    layout: Layout,
    mode: Mode,
    save: SaveSelection<'_>,
    name: &str,
    mut checkpoint: impl FnMut(Phase, &AnchoredDir, &str) -> Result<()>,
) -> Result<Manifest> {
    archive::check_component(name)?;
    if !name.ends_with(".zip") {
        return Err("expected a new ZIP name".into());
    }
    private::verify(root)?;
    let output = private::open_directory(root, "archives")?;
    if !output.is_proven_absent(name)? {
        return Err("archive destination already exists".into());
    }
    let (snapshot, manifest) = capture(root, layout, mode, save)?;
    let bytes = encode(&snapshot, &manifest)?;
    archive::check(&bytes)?;
    let stage = format!("stage-{}", Ulid::new());
    let identity = private::write_file(&output, &stage, &bytes)?.identity;
    checkpoint(Phase::StageWritten, &output, &stage)?;
    let file = private::open_file(&output, &stage)?;
    let (fingerprint, actual) = read_open_regular(&file)?;
    if fingerprint.identity != identity {
        return Err("staged archive identity changed".into());
    }
    verify(&actual, &snapshot, &manifest)?;
    checkpoint(Phase::StageVerified, &output, &stage)?;
    // Re-enumerate the source, including newly created files, before publish.
    let (current, current_manifest) = capture(root, layout, mode, save)?;
    if current.entries != snapshot.entries || current_manifest != manifest {
        return Err("source inventory changed".into());
    }
    drop(file);
    output
        .rename_no_overwrite(&stage, identity, false, name)
        .map_err(|error| format!("archive publish failed: {error:?}"))?;
    let published = private::open_file(&output, name)?;
    let (fingerprint, actual) = read_open_regular(&published)?;
    if fingerprint.identity != identity {
        return Err("published archive identity changed".into());
    }
    verify(&actual, &snapshot, &manifest)?;
    Ok(manifest)
}
