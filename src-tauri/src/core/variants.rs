//! Mod Variants (slice 5).
//!
//! A Mod has zero, two, or more Variants — mutually-exclusive subfolders
//! that hold alternative looks (hair colours, costume variants, etc).
//! Exactly one Variant is active at any time when there are 2+; a Mod
//! with zero Variants behaves like a single-folder Mod.
//!
//! The detection heuristic in this module runs against an extracted
//! Library subtree right after import (slice 1a `adopt_folder`,
//! slice 1b `import_zip`). The shape we accept as multi-variant:
//!
//! * The Mod root contains no `.ini` files. A root-level `.ini` means
//!   the archive describes a single Mod, even if it has sibling
//!   directories beside it (typical "preview images + a single set
//!   of files" layout).
//! * Two or more first-level subdirectories each contain at least one
//!   `.ini` somewhere inside them.
//!
//! Anything else is treated as a single-folder Mod (empty Variant
//! list).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;
use ulid::Ulid;

use super::error::{Error, Result};

/// One detected Variant. `name` is the subdirectory name as it
/// appeared on disk; `subpath` is the path relative to the Mod root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedVariant {
    pub name: String,
    pub subpath: PathBuf,
}

/// A persisted Variant row, surfaced to the UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Variant {
    pub id: String,
    pub mod_id: String,
    pub name: String,
    pub subpath: PathBuf,
}

/// Match only exact relative directory spellings that are unique on both
/// sides. Case-folded collisions are ambiguous on the Windows Library.
pub(super) fn reinstall_ids(detected: &[DetectedVariant], previous: &[Variant]) -> Vec<String> {
    let mut previous_by_path = HashMap::new();
    for variant in previous {
        previous_by_path
            .entry(variant.subpath.to_string_lossy().to_lowercase())
            .and_modify(|entry| *entry = None)
            .or_insert(Some(variant));
    }

    let mut seen = HashSet::new();
    let mut ambiguous = HashSet::new();
    for variant in detected {
        let key = variant.subpath.to_string_lossy().to_lowercase();
        if !seen.insert(key.clone()) {
            ambiguous.insert(key);
        }
    }

    detected
        .iter()
        .map(|variant| {
            let key = variant.subpath.to_string_lossy().to_lowercase();
            previous_by_path
                .get(&key)
                .copied()
                .flatten()
                .filter(|old| {
                    !ambiguous.contains(&key)
                        && old.subpath.as_os_str() == variant.subpath.as_os_str()
                })
                .map_or_else(|| Ulid::new().to_string(), |old| old.id.clone())
        })
        .collect()
}

pub(super) async fn insert(
    connection: &mut SqliteConnection,
    mod_id: &str,
    id: &str,
    variant: &DetectedVariant,
) -> Result<()> {
    sqlx::query("INSERT INTO mod_variants (id, mod_id, name, subpath) VALUES (?, ?, ?, ?)")
        .bind(id)
        .bind(mod_id)
        .bind(&variant.name)
        .bind(variant.subpath.to_string_lossy().as_ref())
        .execute(connection)
        .await?;
    Ok(())
}

/// Detect Variants inside `mod_root`. Returns the list sorted by
/// name (lexicographic, case-sensitive). An empty list means the Mod
/// has no Variants — callers should treat it as a single-folder Mod.
pub fn detect_variants(mod_root: &Path) -> Result<Vec<DetectedVariant>> {
    let metadata = fs::metadata(mod_root).map_err(|source| Error::Io {
        path: mod_root.to_path_buf(),
        source,
    })?;
    // Safe: `metadata()` above propagated I/O uncertainty.
    if !metadata.is_dir() {
        return Ok(Vec::new());
    }

    let entries = fs::read_dir(mod_root).map_err(|source| Error::Io {
        path: mod_root.to_path_buf(),
        source,
    })?;

    let mut root_has_ini = false;
    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| Error::Io {
            path: mod_root.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        // Safe: `file_type()` above propagated I/O uncertainty.
        if file_type.is_file() {
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ini"))
            {
                root_has_ini = true;
            }
        } else if file_type.is_dir() {
            candidate_dirs.push(path);
        }
    }

    if root_has_ini {
        return Ok(Vec::new());
    }

    let mut variants = Vec::new();
    for dir in candidate_dirs {
        if has_ini_anywhere(&dir)? {
            let name = dir
                .file_name()
                .expect("a candidate Variant is a child of the Mod root")
                .to_string_lossy()
                .to_string();
            let subpath = PathBuf::from(&name);
            variants.push(DetectedVariant { name, subpath });
        }
    }

    variants.sort_by(|a, b| a.name.cmp(&b.name));

    if variants.len() >= 2 {
        Ok(variants)
    } else {
        Ok(Vec::new())
    }
}

/// Does `dir` contain at least one `.ini` file at any depth?
fn has_ini_anywhere(dir: &Path) -> Result<bool> {
    let entries = fs::read_dir(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| Error::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        // Safe: `file_type()` above propagated I/O uncertainty.
        if file_type.is_file() {
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ini"))
            {
                return Ok(true);
            }
        } else if file_type.is_dir() && has_ini_anywhere(&path)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reinstall_discards_ambiguous_directory_matches() {
        let previous = [
            ("old-blue", "First Blue", "Blue"),
            ("other-blue", "Other Blue", "Blue"),
            ("old-red", "Red", "Red"),
            ("old-green", "Green", "Green"),
        ]
        .map(|(id, name, subpath)| Variant {
            id: id.into(),
            mod_id: "mod".into(),
            name: name.into(),
            subpath: subpath.into(),
        });
        let detected = ["Blue", "Red", "red", "Green"].map(|name| DetectedVariant {
            name: name.into(),
            subpath: name.into(),
        });
        let ids = reinstall_ids(&detected, &previous);
        assert!(
            previous.iter().all(|old| old.id != ids[0]),
            "neither stored Blue ID can claim the replacement"
        );
        assert_ne!(
            ids[1], "old-red",
            "case aliases are ambiguous even with an exact match"
        );
        assert_ne!(ids[2], "old-red");
        assert_eq!(ids[3], "old-green", "a unique exact match remains valid");
    }
}
