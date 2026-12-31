//! First use of a ZIP game with the `indie_first_use` example, on generated
//! files only. The archive check runs everywhere, the flow only on Windows.

#[path = "../src/zip_game_install/archive.rs"]
mod archive;
#[cfg(windows)]
#[path = "../examples/indie_first_use/flow.rs"]
// The commands run in the built example; the test only starts the program.
#[allow(dead_code)]
mod flow;
#[cfg(windows)]
#[path = "../src/zip_game_install/private.rs"]
#[allow(dead_code)]
mod private;
#[cfg(windows)]
#[path = "../src/zip_game_install/reinstall_archive.rs"]
#[allow(dead_code)] // The save-only reader is covered by its own tests.
mod reinstall_archive;
#[path = "../src/zip_game_install/stream.rs"]
mod stream;
#[path = "indie_first_use/streaming.rs"]
mod streaming;
#[cfg(windows)]
#[path = "../examples/indie_first_use/uninstall_archive.rs"]
#[allow(dead_code)] // The standalone writer has additional negative cases.
mod uninstall_archive;
#[cfg(windows)]
#[path = "../examples/indie_first_use/uninstall_guard.rs"]
mod uninstall_guard;
#[cfg(windows)]
#[path = "indie_first_use/windows.rs"]
mod windows;
#[cfg(windows)]
#[path = "../src/zip_game_install/windows_files.rs"]
mod windows_files;
#[cfg(windows)]
#[path = "support/windows_process.rs"]
mod windows_process;
#[cfg(windows)]
#[path = "support/windows_spawn.rs"]
mod windows_spawn;

use std::io::{Cursor, Write as _};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// A generated archive; a name ending in `/` is a directory.
fn generated_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in entries {
        if name.ends_with('/') {
            zip.add_directory(*name, options).expect("directory entry");
        } else {
            zip.start_file(*name, options).expect("file entry");
            zip.write_all(bytes).expect("file bytes");
        }
    }
    zip.finish().expect("finish ZIP").into_inner()
}

/// Replace every occurrence of `from`, which must have the length of `to`.
fn patched(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut out = bytes.to_vec();
    let mut found = 0;
    for at in 0..=out.len() - from.len() {
        if out[at..].starts_with(from) {
            out[at..at + to.len()].copy_from_slice(to);
            found += 1;
        }
    }
    assert!(found > 0, "nothing to patch");
    out
}

fn position(bytes: &[u8], signature: &[u8]) -> usize {
    bytes
        .windows(signature.len())
        .position(|window| window == signature)
        .expect("signature")
}

fn with_byte(bytes: &[u8], at: usize, value: u8) -> Vec<u8> {
    let mut out = bytes.to_vec();
    assert_ne!(out[at], value);
    out[at] = value;
    out
}

/// Small archives of empty files: an ordinary one, then one exactly at each
/// path limit when `over` is 0, and one step beyond it when `over` is 1.
fn limit_archives(over: usize) -> [Vec<u8>; 5] {
    let zip = |paths: Vec<String>| {
        let entries: Vec<_> = paths.iter().map(|path| (path.as_str(), &b""[..])).collect();
        generated_zip(&entries)
    };
    let nested = |levels: usize| "d/".repeat(levels - 1);
    let half = archive::MAX_PATH / 2;
    // A directory of 120 bytes and a file path of 240 for each entry.
    let each = half + archive::MAX_PATH;
    [
        zip(vec!["one/a.txt".into(), "two/b.txt".into()]),
        zip(vec![
            format!("{}/{}", "a".repeat(half), "b".repeat(half - 1 + over)),
            "short".into(),
        ]),
        zip(vec![
            format!("{}f", nested(archive::MAX_DEPTH + over)),
            "short".into(),
        ]),
        zip((0..archive::MAX_PATHS / archive::MAX_DEPTH)
            .map(|i| format!("{i}/{}f", nested(archive::MAX_DEPTH - 1)))
            .chain((0..over).map(|_| "one-more".into()))
            .collect()),
        zip((0..archive::MAX_PATH_BYTES / each + over)
            .map(|i| format!("{i:0>half$}/{}", "b".repeat(half - 1)))
            .collect()),
    ]
}

/// Archives that must be refused, each one change away from an accepted one.
fn refused_archives() -> Vec<(&'static str, Vec<u8>)> {
    let good = generated_zip(&[("one/a.txt", b"first"), ("one/b.txt", b"second")]);
    archive::check(&good).expect("the unchanged archive");
    let renamed = |to: &str| patched(&good, b"one/a.txt", to.as_bytes());
    let central = position(&good, b"PK\x01\x02");
    let end = good.len() - 22;

    let mut link = ZipWriter::new(Cursor::new(Vec::new()));
    link.add_symlink("link", "target", SimpleFileOptions::default())
        .expect("link entry");
    let link = link.finish().expect("finish ZIP").into_inner();

    let mut commented = with_byte(&good, end + 20, 1);
    commented.push(b'x');
    let mut prefixed = b"x".to_vec();
    prefixed.extend(&good);
    let [_, long, deep, many, bytes] = limit_archives(1);

    vec![
        ("traversal", renamed("../../abc")),
        ("inner traversal", renamed("one/../ab")),
        ("absolute", renamed("/ne/a.txt")),
        ("backslash", renamed("one\\a.txt")),
        ("drive", renamed("C:/a.text")),
        ("stream", renamed("one/a:txt")),
        ("dot component", renamed("one/./abc")),
        ("empty component", renamed("one//a.tx")),
        ("trailing dot", renamed("one/a.tx.")),
        ("trailing space", renamed("one/a.tx ")),
        ("device", renamed("one/NUL.t")),
        ("short name", renamed("one/ABC~1")),
        ("control character", renamed("one/a\ntxt")),
        ("not ASCII", renamed("one/\u{e9}.tx")),
        ("same name twice", renamed("one/b.txt")),
        ("same name, other case", renamed("ONE/B.TXT")),
        (
            "file and directory",
            generated_zip(&[("one/a", b"x"), ("ONE/A/b", b"y")]),
        ),
        ("symlink", link),
        // The first local name only: readers would disagree.
        ("local name differs", with_byte(&good, 30, b'O')),
        ("local size differs", with_byte(&good, 22, 99)),
        ("encrypted", with_byte(&good, central + 8, 1)),
        ("reparse attribute", with_byte(&good, central + 39, 4)),
        (
            "hidden entry",
            with_byte(&with_byte(&good, end + 8, 1), end + 10, 1),
        ),
        ("comment", commented),
        ("data before the first record", prefixed),
        ("truncated", good[..good.len() - 1].to_vec()),
        ("not a ZIP", b"plain text".to_vec()),
        ("empty archive", generated_zip(&[])),
        ("long path", long),
        ("deep path", deep),
        ("many implied directories", many),
        ("much path text", bytes),
    ]
}

#[test]
fn only_unambiguous_archives_are_accepted() {
    let names = generated_zip(&[
        ("Generated Game/", b""),
        ("Generated Game/data/", b""),
        ("Generated Game/data/level 1.txt", b"level"),
        ("Generated Game/read-me.txt", b""),
    ]);
    archive::check(&names).expect("ordinary names");
    for (what, bytes) in refused_archives() {
        let refusal = archive::check(&bytes).expect_err(what);
        println!("{what}: {refusal}");
    }
}

#[test]
fn path_limits_are_exact_and_name_the_limit() {
    for (what, bytes) in ["ordinary", "long", "deep", "many", "path text"]
        .iter()
        .zip(limit_archives(0))
    {
        assert!(bytes.len() < 200_000, "{what}: keep the fixture small");
        archive::check(&bytes).unwrap_or_else(|error| panic!("{what}: {error}"));
    }
    let [_, long, deep, many, bytes] = limit_archives(1);
    for (bytes, reason) in [
        (long, "a path is longer than 240 bytes"),
        (deep, "a path has more than 16 levels"),
        (many, "more than 1024 files and directories"),
        (bytes, "all paths together exceed 65536 bytes"),
    ] {
        assert!(bytes.len() < 200_000, "{reason}: keep the fixture small");
        assert_eq!(archive::check(&bytes), Err(reason.to_owned()));
    }
}

#[test]
fn a_streamed_archive_needs_an_agreeing_data_descriptor() {
    // Rebuild a plain archive the way a streaming writer lays it out: sizes
    // after the data instead of in the local header.
    let plain = generated_zip(&[("a.txt", b"streamed bytes")]);
    let central = position(&plain, b"PK\x01\x02");
    let end = plain.len() - 22;
    let mut good = plain[..central].to_vec();
    good[6] |= 8;
    good[14..26].fill(0);
    let descriptor = good.len();
    good.extend(b"PK\x07\x08");
    good.extend(&plain[central + 16..central + 28]);
    let directory = u32::try_from(good.len()).expect("small archive");
    good.extend(&plain[central..end + 16]);
    good[directory as usize + 8] |= 8;
    good.extend(directory.to_le_bytes());
    good.extend(&plain[end + 20..]);
    archive::check(&good).expect("streamed archive");
    let changed = with_byte(&good, descriptor + 4, good[descriptor + 4] ^ 1);
    archive::check(&changed).expect_err("changed descriptor");
}
