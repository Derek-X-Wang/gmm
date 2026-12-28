//! Bounded private snapshots of explicitly selected save directories. The
//! caller holds the state lock and exact directory/ancestor handles for the
//! entire operation. A game-content identity comes from the imported game's
//! receipt; checking whether the game can be handed off is a separate action.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _};
use std::mem::{offset_of, size_of, MaybeUninit};
use std::os::windows::io::AsRawHandle as _;
use std::path::Path;

use serde::{Deserialize, Serialize};
use ulid::Ulid;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::ERROR_HANDLE_EOF;
use windows_sys::Win32::Storage::FileSystem::{
    FileBasicInfo, FileStreamInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_STREAM_INFO, SYNCHRONIZE,
};

use crate::archive::{self, Budget};
use crate::private;
use crate::windows_files::{
    directory_identity, normalized_handle_path, ntstatus_to_io, regular_identity, sha256_hex,
    AnchoredDir, FileIdentity, Fingerprint, FILE_NON_DIRECTORY_FILE, FILE_READ_DATA, READ_LIMIT,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CONTENT: &str = "content";
const RECEIPT: &str = "tree-receipt-v1.json";
const BACKUP_PREFIX: &str = "tree-save-";
const COPY_PREFIX: &str = "tree-copy-";
const RECEIPT_LIMIT: u64 = 512 * 1024;
const SOURCE_PATH_LIMIT: usize = 4096;
const ANCESTOR_LIMIT: usize = 64;
const OPEN_FILE: u32 =
    FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    version: u8,
    state: FileIdentity,
    directory: FileIdentity,
    content: FileIdentity,
    id: String,
    original_backup: String,
    source_path: String,
    source: FileIdentity,
    entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum Entry {
    Directory {
        path: String,
        identity: FileIdentity,
    },
    File {
        path: String,
        size: u64,
        file: Fingerprint,
    },
}

/// The exact directory and immediate-parent-first ancestors from the existing
/// held-directory opener. Neither argument is an unverified user path.
#[derive(Clone, Copy)]
pub struct Location<'a> {
    pub dir: &'a AnchoredDir,
    pub above: &'a [AnchoredDir],
}

impl Location<'_> {
    fn check(&self) -> Result<()> {
        if self.dir.canonical.len() > SOURCE_PATH_LIMIT || self.above.len() > ANCESTOR_LIMIT {
            return Err("directory location exceeds the save-tree limit".into());
        }
        let dirs = std::iter::once(self.dir).chain(self.above);
        let paths = self.dir.path.ancestors();
        let mut count = 0;
        for (dir, path) in dirs.zip(paths) {
            if dir.path != path
                || normalized_handle_path(&dir.handle)? != dir.canonical
                || directory_identity(&dir.handle)? != dir.identity
                || Path::new(&dir.canonical) != path
            {
                return Err("directory location changed or is ambiguous".into());
            }
            count += 1;
        }
        if count != self.above.len() + 1 || count != self.dir.path.ancestors().count() {
            return Err("directory location lacks its held ancestors".into());
        }
        Ok(())
    }

    fn contains(&self, identity: FileIdentity) -> bool {
        self.dir.identity == identity || self.above.iter().any(|dir| dir.identity == identity)
    }
}

fn check_selection(
    state: Location<'_>,
    game: Option<&AnchoredDir>,
    source: Location<'_>,
) -> Result<()> {
    state.check()?;
    source.check()?;
    if source.above.is_empty() || state.contains(source.dir.identity) {
        return Err(
            "select a save directory separate from the managed state and volume root".into(),
        );
    }
    if source.contains(state.dir.identity) {
        let game = game.ok_or("selected directory is inside managed state")?;
        if game.path != state.dir.path.join("game").join(CONTENT)
            || directory_identity(&game.handle)? != game.identity
            || normalized_handle_path(&game.handle)? != game.canonical
            || !source.above.iter().any(|dir| dir.identity == game.identity)
        {
            return Err("select a proper descendant of the imported game content".into());
        }
    }
    Ok(())
}

fn check_id(id: &str) -> Result<()> {
    let (label, token) = id
        .strip_prefix(BACKUP_PREFIX)
        .and_then(|rest| rest.split_once('-'))
        .ok_or("expected tree backup ID")?;
    if label.is_empty()
        || label.len() > 32
        || !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        || token.len() != 26
        || !Ulid::from_string(token).is_ok_and(|parsed| parsed.to_string() == token)
    {
        return Err("expected tree backup ID".into());
    }
    Ok(())
}

pub fn new_id(label: &str) -> Result<String> {
    let id = format!("{BACKUP_PREFIX}{label}-{}", Ulid::new());
    check_id(&id)?;
    Ok(id)
}

/// Query the opened object, using a fixed buffer. NTFS files have one unnamed
/// data stream; directories have none. Named streams cannot be represented by
/// this format. A larger response or a query error is also a refusal.
fn plain_streams(file: &File, directory: bool) -> Result<()> {
    let mut buffer = [0u64; 16];
    // SAFETY: the file is live and the aligned buffer has its declared size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStreamInfo,
            buffer.as_mut_ptr().cast(),
            size_of::<[u64; 16]>() as u32,
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        if directory && error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
            return Ok(());
        }
        return Err(error.into());
    }
    // SAFETY: success initialized the stream header in an aligned buffer.
    let info = unsafe { &*buffer.as_ptr().cast::<FILE_STREAM_INFO>() };
    let name: Vec<u16> = "::$DATA".encode_utf16().collect();
    let offset = offset_of!(FILE_STREAM_INFO, StreamName);
    if directory || info.NextEntryOffset != 0 || info.StreamNameLength as usize != name.len() * 2 {
        return Err("named data streams are not supported".into());
    }
    // SAFETY: the fixed expected name length fits the buffer after the header.
    let actual = unsafe {
        std::slice::from_raw_parts(
            buffer.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
            name.len(),
        )
    };
    if actual != name.as_slice() {
        return Err("named data streams are not supported".into());
    }
    Ok(())
}

/// Directory change timestamps catch ordinary additions/removals between the
/// two bounded enumerations. Handles prevent rename/delete of captured objects.
fn directory_stamp(dir: &AnchoredDir) -> Result<(i64, i64)> {
    if directory_identity(&dir.handle)? != dir.identity
        || normalized_handle_path(&dir.handle)? != dir.canonical
    {
        return Err("save directory changed".into());
    }
    plain_streams(&dir.handle, true)?;
    let mut info = MaybeUninit::<FILE_BASIC_INFO>::uninit();
    // SAFETY: the handle is live and info is a writable FILE_BASIC_INFO.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            dir.handle.as_raw_handle(),
            FileBasicInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: the successful query initialized the structure.
    let info = unsafe { info.assume_init() };
    Ok((info.LastWriteTime, info.ChangeTime))
}

fn read_file(mut file: &File, limit: u64) -> Result<(Fingerprint, Vec<u8>)> {
    let identity = regular_identity(file)?;
    plain_streams(file, false)?;
    file.rewind()?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit || regular_identity(file)? != identity {
        return Err("save file exceeds the byte budget or changed identity".into());
    }
    Ok((
        Fingerprint {
            identity,
            sha256: sha256_hex(&bytes),
        },
        bytes,
    ))
}

struct HeldFile {
    file: File,
    fingerprint: Fingerprint,
    bytes: Vec<u8>,
}

impl HeldFile {
    fn read(parent: &AnchoredDir, name: &str, limit: u64, private_tree: bool) -> Result<Self> {
        let file = if private_tree {
            private::open_file(parent, name)?
        } else {
            parent
                .nt_open_relative(
                    name,
                    FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                    FILE_SHARE_READ,
                    OPEN_FILE,
                )
                .map_err(ntstatus_to_io)?
        };
        if Path::new(&normalized_handle_path(&file)?) != parent.path.join(name) {
            return Err("save file spelling is ambiguous".into());
        }
        let (fingerprint, bytes) = read_file(&file, limit)?;
        Ok(Self {
            file,
            fingerprint,
            bytes,
        })
    }

    fn check(&self) -> Result<()> {
        let (fingerprint, bytes) = read_file(&self.file, self.bytes.len() as u64)?;
        if fingerprint != self.fingerprint || bytes != self.bytes {
            return Err("held save file changed".into());
        }
        Ok(())
    }
}

enum Node {
    Directory { dir: AnchoredDir, tree: Tree },
    File(HeldFile),
}

struct Tree {
    stamp: (i64, i64),
    entries: BTreeMap<String, Node>,
}

fn relative(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

impl Tree {
    fn hold(dir: &AnchoredDir, private_tree: bool) -> Result<Self> {
        let mut remaining = READ_LIMIT;
        Self::read(
            dir,
            "",
            &mut Budget::default(),
            &mut remaining,
            private_tree,
        )
    }

    fn read(
        dir: &AnchoredDir,
        prefix: &str,
        budget: &mut Budget,
        remaining: &mut u64,
        private_tree: bool,
    ) -> Result<Self> {
        let stamp = directory_stamp(dir)?;
        let mut entries = BTreeMap::new();
        let mut folded = BTreeSet::new();
        for entry in fs::read_dir(&dir.path)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "non-Unicode save name")?;
            archive::check_component(&name)?;
            let path = relative(prefix, &name);
            budget.charge(&path)?;
            if !folded.insert(name.to_ascii_lowercase()) {
                return Err("ambiguous case-insensitive save names".into());
            }
            let node = if entry.file_type()?.is_dir() {
                let child = if private_tree {
                    private::open_directory(dir, &name)?
                } else {
                    dir.open_child_dir(&name)?
                };
                let tree = Self::read(&child, &path, budget, remaining, private_tree)?;
                Node::Directory { dir: child, tree }
            } else {
                let file = HeldFile::read(dir, &name, *remaining, private_tree)?;
                *remaining -= file.bytes.len() as u64;
                Node::File(file)
            };
            entries.insert(name, node);
        }
        if directory_stamp(dir)? != stamp {
            return Err("save directory changed during enumeration".into());
        }
        Ok(Self { stamp, entries })
    }

    fn check(&self, dir: &AnchoredDir) -> Result<()> {
        if directory_stamp(dir)? != self.stamp {
            return Err("save directory changed".into());
        }
        // Stop at the first unexpected entry, even if a directory grew huge.
        let mut seen = BTreeSet::new();
        for entry in fs::read_dir(&dir.path)? {
            let name = entry?
                .file_name()
                .into_string()
                .map_err(|_| "non-Unicode save name")?;
            let node = self.entries.get(&name).ok_or("unexpected save entry")?;
            if !seen.insert(name) {
                return Err("repeated save entry".into());
            }
            match node {
                Node::Directory { dir, tree } => tree.check(dir)?,
                Node::File(file) => file.check()?,
            }
        }
        if seen.len() != self.entries.len() || directory_stamp(dir)? != self.stamp {
            return Err("save directory changed".into());
        }
        Ok(())
    }

    fn manifest(&self, prefix: &str, entries: &mut Vec<Entry>) {
        for (name, node) in &self.entries {
            let path = relative(prefix, name);
            match node {
                Node::Directory { dir, tree } => {
                    entries.push(Entry::Directory {
                        path: path.clone(),
                        identity: dir.identity,
                    });
                    tree.manifest(&path, entries);
                }
                Node::File(file) => entries.push(Entry::File {
                    path,
                    size: file.bytes.len() as u64,
                    file: file.fingerprint.clone(),
                }),
            }
        }
    }

    fn write(&self, dir: &AnchoredDir, prefix: &str, entries: &mut Vec<Entry>) -> Result<()> {
        for (name, node) in &self.entries {
            let path = relative(prefix, name);
            match node {
                Node::Directory { tree, .. } => {
                    let child = private::create(dir, name)?;
                    entries.push(Entry::Directory {
                        path: path.clone(),
                        identity: child.identity,
                    });
                    tree.write(&child, &path, entries)?;
                }
                Node::File(file) => entries.push(Entry::File {
                    path,
                    size: file.bytes.len() as u64,
                    file: private::write_file(dir, name, &file.bytes)?,
                }),
            }
        }
        Ok(())
    }

    fn same_bytes(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .all(|(name, node)| match (node, other.entries.get(name)) {
                    (Node::Directory { tree, .. }, Some(Node::Directory { tree: other, .. })) => {
                        tree.same_bytes(other)
                    }
                    (Node::File(file), Some(Node::File(other))) => file.bytes == other.bytes,
                    _ => false,
                })
    }
}

struct HeldBackup {
    dir: AnchoredDir,
    content: AnchoredDir,
    receipt_file: HeldFile,
    receipt: Receipt,
    tree: Tree,
}

fn exact_wrapper(dir: &AnchoredDir) -> Result<()> {
    let mut seen = BTreeSet::new();
    for entry in fs::read_dir(&dir.path)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| "non-Unicode backup entry")?;
        if ![CONTENT, RECEIPT].contains(&name.as_str()) || !seen.insert(name) {
            return Err("unexpected entry in tree backup".into());
        }
    }
    if seen.len() != 2 {
        return Err("incomplete tree backup".into());
    }
    Ok(())
}

impl HeldBackup {
    fn open(root: &AnchoredDir, name: &str, id: &str) -> Result<Self> {
        let dir = private::open_directory(root, name)?;
        let stamp = directory_stamp(&dir)?;
        exact_wrapper(&dir)?;
        let receipt_file = HeldFile::read(&dir, RECEIPT, RECEIPT_LIMIT, true)?;
        let receipt: Receipt = serde_json::from_slice(&receipt_file.bytes)?;
        let content = private::open_directory(&dir, CONTENT)?;
        check_id(&receipt.original_backup)?;
        if receipt.version != 1
            || receipt.state != root.identity
            || receipt.id != id
            || (id != receipt.original_backup
                && id != format!("{COPY_PREFIX}{}", receipt.original_backup))
            || receipt.directory != dir.identity
            || receipt.content != content.identity
            || receipt.source_path.is_empty()
            || receipt.source_path.len() > SOURCE_PATH_LIMIT
            || receipt.entries.len() > archive::MAX_PATHS
        {
            return Err("tree receipt does not bind this backup".into());
        }
        let tree = Tree::hold(&content, true)?;
        let mut entries = Vec::new();
        tree.manifest("", &mut entries);
        if entries != receipt.entries || directory_stamp(&dir)? != stamp {
            return Err("tree backup does not match its receipt".into());
        }
        let held = Self {
            dir,
            content,
            receipt_file,
            receipt,
            tree,
        };
        held.check()?;
        Ok(held)
    }

    fn check(&self) -> Result<()> {
        exact_wrapper(&self.dir)?;
        self.receipt_file.check()?;
        self.tree.check(&self.content)
    }
}

/// Verify the durable manifest and every individually opened file. Never opens
/// the historical source path. Callers can dispatch only this versioned ID.
pub fn verify(root: &AnchoredDir, id: &str) -> Result<Receipt> {
    let original = id.strip_prefix(COPY_PREFIX).unwrap_or(id);
    check_id(original)?;
    private::verify(root)?;
    Ok(HeldBackup::open(root, id, id)?.receipt)
}

/// Private staging and verification shared with copying an existing backup.
/// `publish` is the existing state no-replace publication function. It must
/// receive the stage identity, never replace a destination, and return errors.
fn stage_and_publish(
    root: &AnchoredDir,
    tree: &Tree,
    mut receipt: Receipt,
    recheck_source: impl FnOnce() -> Result<()>,
    publish: impl FnOnce(&str, FileIdentity, &str) -> Result<()>,
) -> Result<Receipt> {
    if !root.is_proven_absent(&receipt.id)? {
        return Err("tree destination already exists".into());
    }
    let stage_name = format!("stage-{}", Ulid::new());
    let stage = private::create(root, &stage_name)?;
    let content = private::create(&stage, CONTENT)?;
    receipt.directory = stage.identity;
    receipt.content = content.identity;
    receipt.entries.clear();
    tree.write(&content, "", &mut receipt.entries)?;
    let bytes = serde_json::to_vec(&receipt)?;
    if bytes.len() as u64 > RECEIPT_LIMIT {
        return Err("tree receipt exceeds its budget".into());
    }
    private::write_file(&stage, RECEIPT, &bytes)?;
    drop((content, stage));
    let readback = |name: &str| -> Result<()> {
        let held = HeldBackup::open(root, name, &receipt.id)?;
        if held.receipt != receipt || !tree.same_bytes(&held.tree) {
            return Err("tree copy readback mismatch".into());
        }
        Ok(())
    };
    readback(&stage_name)?;
    recheck_source()?;
    publish(&stage_name, receipt.directory, &receipt.id)?;
    readback(&receipt.id)?;
    Ok(receipt)
}

/// Back up only a selected external directory or proper game-content descendant.
/// All source checks happen before creating the stage; failed/partial stages
/// are retained and never become a backup. No game trust or launch check here.
pub fn backup(
    state: Location<'_>,
    game: Option<&AnchoredDir>,
    source: Location<'_>,
    id: &str,
    publish: impl FnOnce(&str, FileIdentity, &str) -> Result<()>,
) -> Result<Receipt> {
    check_id(id)?;
    check_selection(state, game, source)?;
    private::verify(state.dir)?;
    let tree = Tree::hold(source.dir, false)?;
    tree.check(source.dir)?;
    let receipt = Receipt {
        version: 1,
        state: state.dir.identity,
        directory: state.dir.identity,
        content: source.dir.identity,
        id: id.into(),
        original_backup: id.into(),
        source_path: source.dir.canonical.clone(),
        source: source.dir.identity,
        entries: Vec::new(),
    };
    stage_and_publish(
        state.dir,
        &tree,
        receipt,
        || tree.check(source.dir),
        publish,
    )
}

/// Make another private tree from a verified immutable backup, with a distinct
/// deterministic destination. The historical source need not exist.
pub fn copy_backup(
    root: &AnchoredDir,
    id: &str,
    publish: impl FnOnce(&str, FileIdentity, &str) -> Result<()>,
) -> Result<Receipt> {
    check_id(id)?;
    private::verify(root)?;
    let held = HeldBackup::open(root, id, id)?;
    let receipt = Receipt {
        id: format!("{COPY_PREFIX}{id}"),
        ..held.receipt.clone()
    };
    stage_and_publish(root, &held.tree, receipt, || held.check(), publish)
}
