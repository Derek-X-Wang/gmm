//! In-memory writer-format ZIP shared by generated acceptance fixtures.

use std::io::{Cursor, Write as _};

use zip::write::SimpleFileOptions;

use super::reinstall_archive::{Entry, Manifest, Mode};
use super::sha256_hex;

pub(super) const PAYLOAD: &[u8] = b"generated inert payload";

pub(super) fn generated_archive(mode: Mode, name: &str) -> Vec<u8> {
    let paired = mode == Mode::SaveOnly;
    let archive_root = if paired { "save" } else { "game" };
    let archive_file = if paired {
        "save/slot.dat".to_owned()
    } else {
        format!("game/{name}")
    };
    let manifest = Manifest {
        version: 1,
        mode,
        game_root: (!paired).then(|| "game".into()),
        save_root: paired.then(|| "save".into()),
        entries: vec![
            Entry {
                path: archive_root.into(),
                bytes: None,
                sha256: None,
            },
            Entry {
                path: archive_file.clone(),
                bytes: Some(PAYLOAD.len() as u64),
                sha256: Some(sha256_hex(PAYLOAD)),
            },
        ],
    };
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("manifest.json", options).unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.add_directory(format!("{archive_root}/"), options)
        .unwrap();
    zip.start_file(archive_file, options).unwrap();
    zip.write_all(PAYLOAD).unwrap();
    zip.finish().unwrap().into_inner()
}
