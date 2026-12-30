//! Serialized native identities and fingerprints. No filesystem access.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Stable NTFS object identity across renames (`dwVolumeSerialNumber` + 64-bit
/// `nFileIndex`). Deliberately excludes `ftCreationTime`, which NTFS filename
/// tunneling (KB 172190 / MS-FSA) can copy from a recent occupant when renaming
/// onto a recently vacated name; full SHA-256/byte checks and single-link /
/// non-reparse checks remain enforced on every read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub volume_serial: u32,
    pub file_index: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub identity: FileIdentity,
    pub sha256: String,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
