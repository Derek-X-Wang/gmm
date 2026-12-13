//! Atomic Mod/Variant persistence for every Library ingest path (#186).
//!
//! Variant detection is an unbounded filesystem traversal, so adopt and ZIP
//! import complete it before acquiring the Library writer fence. These tests
//! pin both sides of that staged design: ordinary detection failures never
//! expose a referenced Mod, and successful adopt, ZIP, GameBanana, and
//! recovery paths persist the same Variant shape and initial selection.
//!
//! The detection-error cases are Unix-only because their injection method
//! removes directory permissions. The cleanup and transaction mechanisms are
//! platform-independent, but these tests do not exercise that error guarantee
//! on Windows, which is GMM's shipping platform. The real-process crash
//! atomicity cases in `crash_recovery.rs` are unconditional and do run there.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::{Arc, Mutex};

#[cfg(unix)]
use gmm_lib::core::{crash_points, Error};
use gmm_lib::core::{Core, GameCode, Mod, Source};
use tempfile::TempDir;
use ulid::Ulid;
use zip::write::SimpleFileOptions;

async fn fresh_core(tmp: &TempDir) -> Core {
    let library_root = tmp.path().join("library");
    let db_url = format!("sqlite://{}/gmm.db?mode=rwc", tmp.path().display());
    Core::new(library_root, &db_url).await.expect("init core")
}

fn write_tree(root: &Path, files: &[(&str, &[u8])]) {
    for (relative, contents) in files {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().expect("fixture parent")).expect("fixture directory");
        fs::write(path, contents).expect("fixture file");
    }
}

fn build_zip(path: &Path, files: &[(&str, &[u8])]) {
    let file = File::create(path).expect("create ZIP");
    let mut archive = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (relative, contents) in files {
        archive.start_file(relative, options).expect("ZIP entry");
        archive.write_all(contents).expect("ZIP contents");
    }
    archive.finish().expect("finish ZIP");
}

async fn import_gamebanana_archive(
    core: &Core,
    archive_path: &Path,
    id: u64,
) -> gmm_lib::core::Result<Mod> {
    import_gamebanana_submission(
        core,
        archive_path,
        id,
        r#""_sVersion": "1.0.0", "_aSubmitter": { "_sName": "Author" },
           "_aPreviewMedia": { "_aImages": [] },"#,
    )
    .await
}

/// Serve one synthetic submission from a local mock server. `metadata` is
/// spliced into the payload so a test can supply or omit the optional
/// upstream fields (version, submitter, preview images).
async fn import_gamebanana_submission(
    core: &Core,
    archive_path: &Path,
    id: u64,
    metadata: &str,
) -> gmm_lib::core::Result<Mod> {
    let archive_bytes = fs::read(archive_path).expect("GameBanana ZIP bytes");
    let api_path = format!("/apiv11/Mod/{id}");
    let file_path = format!("/file/{id}/mod.zip");
    let mut server = mockito::Server::new_async().await;
    let _api = server
        .mock("GET", mockito::Matcher::Regex(format!("{api_path}.*")))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(format!(
            r#"{{
                "_idRow": {id}, "_sName": "Equivalent GameBanana",
                "_sProfileUrl": "https://gamebanana.com/mods/{id}", {metadata}
                "_aFiles": [{{ "_sFile": "mod.zip", "_sDownloadUrl": "{base}{file_path}" }}]
            }}"#,
            base = server.url(),
        ))
        .create_async()
        .await;
    let _file = server
        .mock("GET", file_path.as_str())
        .with_status(200)
        .with_header("content-type", "application/zip")
        .with_body(archive_bytes)
        .create_async()
        .await;

    core.import_gamebanana_with_endpoints(
        GameCode::Gimi,
        &id.to_string(),
        &gmm_lib::core::gamebanana::Endpoints {
            api_base: server.url(),
        },
    )
    .await
}

#[derive(Debug, PartialEq, Eq)]
struct RecordedShape {
    variants: Vec<(String, PathBuf)>,
    active_name: Option<String>,
}

async fn recorded_shape(core: &Core, imported: &Mod) -> RecordedShape {
    let variants = core
        .list_variants(&imported.id)
        .await
        .expect("list recorded Variants");
    let active_id = core
        .active_variant_id(&imported.id)
        .await
        .expect("read active Variant");
    let active_name = active_id.map(|active_id| {
        variants
            .iter()
            .find(|variant| variant.id == active_id)
            .expect("active Variant belongs to the Mod")
            .name
            .clone()
    });
    RecordedShape {
        variants: variants
            .into_iter()
            .map(|variant| (variant.name, variant.subpath))
            .collect(),
        active_name,
    }
}

async fn import_all_four_shapes(
    tmp: &TempDir,
    core: &Core,
    files: &[(&str, &[u8])],
) -> Vec<RecordedShape> {
    let source = tmp.path().join(format!("adopt-source-{}", Ulid::new()));
    write_tree(&source, files);
    let adopted = core
        .adopt_folder(GameCode::Gimi, &source, "Equivalent Adopt")
        .await
        .expect("adopt fixture");

    let archive = tmp.path().join(format!("equivalent-{}.zip", Ulid::new()));
    build_zip(&archive, files);
    let imported = core
        .import_zip(
            GameCode::Gimi,
            &archive,
            "Equivalent ZIP",
            Default::default(),
        )
        .await
        .expect("import ZIP fixture");
    let gamebanana = import_gamebanana_archive(core, &archive, 186_100)
        .await
        .expect("import GameBanana fixture");

    let root = core
        .resolved_library_root_for(GameCode::Gimi)
        .await
        .expect("resolved game Library root");
    let orphan = root.join(Ulid::new().to_string());
    write_tree(&orphan, files);
    let recovered = core
        .recover_unreferenced_library_dir(GameCode::Gimi, &orphan, "Equivalent Recovery")
        .await
        .expect("recover fixture");

    let mut shapes = Vec::new();
    for imported in [&adopted, &imported, &gamebanana, &recovered] {
        shapes.push(recorded_shape(core, imported).await);
    }
    shapes
}

#[tokio::test]
async fn all_four_ingest_paths_record_the_same_multi_variant_shape() {
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    let files: &[(&str, &[u8])] = &[
        ("Red/merged.ini", b"hash=Red\n"),
        ("Blue/merged.ini", b"hash=Blue\n"),
        ("Green/merged.ini", b"hash=Green\n"),
    ];

    let shapes = import_all_four_shapes(&tmp, &core, files).await;
    let expected = RecordedShape {
        variants: vec![
            ("Blue".to_string(), PathBuf::from("Blue")),
            ("Green".to_string(), PathBuf::from("Green")),
            ("Red".to_string(), PathBuf::from("Red")),
        ],
        active_name: Some("Blue".to_string()),
    };
    for (path, shape) in ["adopt", "ZIP", "GameBanana", "recovery"]
        .into_iter()
        .zip(shapes)
    {
        assert_eq!(shape, expected, "{path} recorded a different Variant shape");
    }
}

#[tokio::test]
async fn all_four_ingest_paths_record_the_same_zero_variant_shape() {
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    // Root-level INI wins over otherwise Variant-looking subdirectories: this
    // is a single-folder Mod and every path must persist zero Variant rows.
    let shapes = import_all_four_shapes(
        &tmp,
        &core,
        &[
            ("merged.ini", b"hash=root\n"),
            ("PreviewA/merged.ini", b"hash=preview-a\n"),
            ("PreviewB/merged.ini", b"hash=preview-b\n"),
        ],
    )
    .await;
    let expected = RecordedShape {
        variants: Vec::new(),
        active_name: None,
    };
    for (path, shape) in ["adopt", "ZIP", "GameBanana", "recovery"]
        .into_iter()
        .zip(shapes)
    {
        assert_eq!(
            shape, expected,
            "{path} recorded a different zero-Variant shape"
        );
    }
}

#[cfg(unix)]
fn inject_detection_error(
    core: Core,
    game_root: PathBuf,
    after_filesystem_step: &'static str,
) -> (Core, Arc<Mutex<Option<PathBuf>>>) {
    use std::os::unix::fs::PermissionsExt as _;

    let inaccessible = Arc::new(Mutex::new(None));
    let observed = Arc::clone(&inaccessible);
    let hooked = core.with_crash_hook(Arc::new(move |point| {
        if point != after_filesystem_step {
            return;
        }
        let staged = fs::read_dir(&game_root)
            .expect("read staged game root")
            .map(|entry| entry.expect("staged entry").path())
            .find(|path| path.is_dir())
            .expect("one staged Mod directory");
        let path = staged.join("Red");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o0))
            .expect("make one copied Variant unreadable before detection");
        *observed.lock().expect("inaccessible path lock") = Some(path);
    }));
    (hooked, inaccessible)
}

#[cfg(unix)]
fn restore_detection_fixture(inaccessible: &Arc<Mutex<Option<PathBuf>>>) {
    use std::os::unix::fs::PermissionsExt as _;

    if let Some(path) = inaccessible
        .lock()
        .expect("inaccessible path lock")
        .as_ref()
        .filter(|path| path.exists())
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .expect("restore unreadable Variant fixture");
    }
}

#[cfg(unix)]
async fn assert_detection_error_left_no_mod(
    core: &Core,
    result: gmm_lib::core::Result<Mod>,
    inaccessible: &Arc<Mutex<Option<PathBuf>>>,
) {
    assert!(
        matches!(result, Err(Error::Io { ref path, .. }) if path.ends_with("Red")),
        "Variant detection must surface the injected unreadable subtree, got {result:?}",
    );
    let mods = core.list_mods(GameCode::Gimi).await.expect("list Mods");
    assert!(
        mods.is_empty(),
        "a Variant-detection error must not expose a referenced Mod: {mods:?}",
    );
    let inaccessible = inaccessible
        .lock()
        .expect("inaccessible path lock")
        .clone()
        .expect("the injection observed the staged directory");
    let staged = inaccessible
        .parent()
        .expect("inaccessible Variant has a staged parent");
    assert!(
        !staged.exists(),
        "a Variant-detection error must remove its staged Library directory: {staged:?}",
    );
}

#[cfg(unix)]
#[tokio::test]
async fn adopt_variant_detection_error_leaves_no_referenced_mod() {
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    let source = tmp.path().join("adopt-detection-error");
    write_tree(
        &source,
        &[
            ("Blue/merged.ini", b"hash=Blue\n"),
            ("Red/merged.ini", b"hash=Red\n"),
        ],
    );
    let game_root = core
        .resolved_library_root_for(GameCode::Gimi)
        .await
        .expect("game root");
    let (hooked, inaccessible) = inject_detection_error(
        core.clone(),
        game_root,
        crash_points::ADOPT_AFTER_LIBRARY_COPY,
    );

    let result = hooked
        .adopt_folder(GameCode::Gimi, &source, "Detection Error Adopt")
        .await;
    restore_detection_fixture(&inaccessible);
    assert_detection_error_left_no_mod(&core, result, &inaccessible).await;
}

#[cfg(unix)]
#[tokio::test]
async fn zip_variant_detection_error_leaves_no_referenced_mod() {
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    let archive = tmp.path().join("zip-detection-error.zip");
    build_zip(
        &archive,
        &[
            ("Blue/merged.ini", b"hash=Blue\n"),
            ("Red/merged.ini", b"hash=Red\n"),
        ],
    );
    let game_root = core
        .resolved_library_root_for(GameCode::Gimi)
        .await
        .expect("game root");
    let (hooked, inaccessible) = inject_detection_error(
        core.clone(),
        game_root,
        crash_points::IMPORT_ZIP_AFTER_EXTRACT,
    );

    let result = hooked
        .import_zip(
            GameCode::Gimi,
            &archive,
            "Detection Error ZIP",
            Default::default(),
        )
        .await;
    restore_detection_fixture(&inaccessible);
    assert_detection_error_left_no_mod(&core, result, &inaccessible).await;
}

#[cfg(unix)]
#[tokio::test]
async fn gamebanana_variant_detection_error_leaves_no_referenced_mod() {
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    let archive = tmp.path().join("gamebanana-detection-error.zip");
    build_zip(
        &archive,
        &[
            ("Blue/merged.ini", b"hash=Blue\n"),
            ("Red/merged.ini", b"hash=Red\n"),
        ],
    );
    let game_root = core
        .resolved_library_root_for(GameCode::Gimi)
        .await
        .expect("game root");
    let (hooked, inaccessible) = inject_detection_error(
        core.clone(),
        game_root,
        crash_points::IMPORT_ZIP_AFTER_EXTRACT,
    );

    let result = import_gamebanana_archive(&hooked, &archive, 186_200).await;
    restore_detection_fixture(&inaccessible);
    assert_detection_error_left_no_mod(&core, result, &inaccessible).await;
}

/// A second connection to the Core's database, so a test can install
/// triggers that make SQLite itself witness or refuse a write.
async fn side_pool(tmp: &TempDir) -> sqlx::SqlitePool {
    let db_url = format!("sqlite://{}/gmm.db", tmp.path().display());
    sqlx::SqlitePool::connect(&db_url)
        .await
        .expect("open side connection to the Core database")
}

/// The provenance columns a GameBanana import records.
const PROVENANCE_COLUMNS: &str =
    "source, gamebanana_id, source_url, author, version, screenshot_url";

/// GameBanana provenance is part of the INSERT that creates the Mod row. A
/// trigger refuses any later UPDATE of a provenance column, so an import that
/// still committed the row as `local` and then rewrote it would fail here.
/// Known and absent upstream metadata keep their meaning, and local ZIP and
/// folder imports keep their own Sources in the same database.
#[tokio::test]
async fn gamebanana_import_records_provenance_without_a_follow_up_update() {
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    let side = side_pool(&tmp).await;
    sqlx::query(&format!(
        "CREATE TRIGGER forbid_provenance_rewrite
         BEFORE UPDATE OF {PROVENANCE_COLUMNS} ON mods
         BEGIN SELECT RAISE(ABORT, 'provenance rewritten after insert'); END"
    ))
    .execute(&side)
    .await
    .expect("install provenance witness trigger");

    let files: &[(&str, &[u8])] = &[
        ("Blue/merged.ini", b"hash=Blue\n"),
        ("Red/merged.ini", b"hash=Red\n"),
    ];
    let archive = tmp.path().join("provenance.zip");
    build_zip(&archive, files);

    let known = import_gamebanana_submission(
        &core,
        &archive,
        186_300,
        r#""_sVersion": "2.1.0", "_aSubmitter": { "_sName": "Known Author" },
           "_aPreviewMedia": { "_aImages": [
               { "_sBaseUrl": "https://images.example/ss", "_sFile": "shot.jpg" }
           ] },"#,
    )
    .await
    .expect("GameBanana import with known metadata");
    let absent = import_gamebanana_submission(&core, &archive, 186_301, "")
        .await
        .expect("GameBanana import with absent metadata");
    let local = core
        .import_zip(GameCode::Gimi, &archive, "Local ZIP", Default::default())
        .await
        .expect("local ZIP import");
    let folder = tmp.path().join("adopt-provenance");
    write_tree(&folder, files);
    let adopted = core
        .adopt_folder(GameCode::Gimi, &folder, "Local Folder")
        .await
        .expect("folder adopt");

    let stored = core.list_mods(GameCode::Gimi).await.expect("list Mods");
    let row = |id: &str| {
        stored
            .iter()
            .find(|m| m.id == id)
            .unwrap_or_else(|| panic!("Mod {id} was not persisted: {stored:?}"))
    };
    for (returned, persisted) in [
        (&known, row(&known.id)),
        (&absent, row(&absent.id)),
        (&local, row(&local.id)),
        (&adopted, row(&adopted.id)),
    ] {
        assert_eq!(
            (
                &persisted.source,
                persisted.gamebanana_id,
                &persisted.source_url,
                &persisted.author,
                &persisted.version,
                &persisted.screenshot_url,
            ),
            (
                &returned.source,
                returned.gamebanana_id,
                &returned.source_url,
                &returned.author,
                &returned.version,
                &returned.screenshot_url,
            ),
            "the returned Mod must match what was committed for {}",
            returned.name,
        );
    }

    let known = row(&known.id);
    assert_eq!(known.source, Source::Gamebanana);
    assert_eq!(known.gamebanana_id, Some(186_300));
    assert_eq!(
        known.source_url.as_deref(),
        Some("https://gamebanana.com/mods/186300")
    );
    assert_eq!(known.author.as_deref(), Some("Known Author"));
    assert_eq!(known.version.as_deref(), Some("2.1.0"));
    assert_eq!(
        known.screenshot_url.as_deref(),
        Some("https://images.example/ss/shot.jpg")
    );

    let absent = row(&absent.id);
    assert_eq!(absent.source, Source::Gamebanana);
    assert_eq!(absent.gamebanana_id, Some(186_301));
    assert_eq!(
        absent.source_url.as_deref(),
        Some("https://gamebanana.com/mods/186301")
    );
    assert_eq!(absent.author, None, "an absent submitter stays unknown");
    assert_eq!(absent.version, None, "an absent version stays unknown");
    assert_eq!(absent.screenshot_url, None);

    for (local, source) in [
        (row(&local.id), Source::Local),
        (row(&adopted.id), Source::Manual),
    ] {
        assert_eq!(local.source, source, "{} keeps its own Source", local.name);
        assert_eq!(local.gamebanana_id, None);
        assert_eq!(local.source_url, None);
        assert_eq!(local.author, None);
        assert_eq!(local.version, None);
        assert_eq!(local.screenshot_url, None);
    }

    let mut eligible = core
        .list_mod_updates(GameCode::Gimi)
        .await
        .expect("list Mod updates")
        .into_iter()
        .map(|update| (update.mod_id, update.installed_version))
        .collect::<Vec<_>>();
    eligible.sort();
    let mut expected = vec![
        (known.id.clone(), Some("2.1.0".to_string())),
        (absent.id.clone(), None),
    ];
    expected.sort();
    assert_eq!(
        eligible, expected,
        "exactly the GameBanana imports are eligible for update checks",
    );
}

/// A database failure at the provenance write rolls the whole import back:
/// no Mod row, Variant rows, or staged Library directory survive, and once the
/// fault is gone the same submission imports cleanly. An import that committed
/// a `local` row before writing provenance would leave that row behind.
#[tokio::test]
async fn gamebanana_provenance_write_failure_rolls_back_and_retry_succeeds() {
    let tmp = TempDir::new().expect("tmp");
    let core = fresh_core(&tmp).await;
    let side = side_pool(&tmp).await;
    for trigger in [
        "CREATE TRIGGER refuse_gamebanana_insert
         BEFORE INSERT ON mods WHEN NEW.source = 'gamebanana'
         BEGIN SELECT RAISE(ABORT, 'synthetic provenance refusal'); END",
        "CREATE TRIGGER refuse_gamebanana_update
         BEFORE UPDATE OF source ON mods WHEN NEW.source = 'gamebanana'
         BEGIN SELECT RAISE(ABORT, 'synthetic provenance refusal'); END",
    ] {
        sqlx::query(trigger)
            .execute(&side)
            .await
            .expect("install synthetic fault");
    }
    let archive = tmp.path().join("provenance-fault.zip");
    build_zip(
        &archive,
        &[
            ("Blue/merged.ini", b"hash=Blue\n"),
            ("Red/merged.ini", b"hash=Red\n"),
        ],
    );

    let refused = import_gamebanana_archive(&core, &archive, 186_310).await;
    assert!(
        refused
            .as_ref()
            .is_err_and(|error| error.to_string().contains("synthetic provenance refusal")),
        "the provenance write failure must surface, got {refused:?}",
    );
    let mods = core.list_mods(GameCode::Gimi).await.expect("list Mods");
    assert!(
        mods.is_empty(),
        "a refused provenance write must not leave a Mod behind: {mods:?}",
    );
    let (variant_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM mod_variants")
        .fetch_one(&side)
        .await
        .expect("count Variant rows");
    assert_eq!(variant_rows, 0, "no Variant rows survive the rollback");
    let report = core
        .audit_library(GameCode::Gimi)
        .await
        .expect("audit after refused import");
    assert!(
        report.unreferenced.is_empty(),
        "the rolled-back stage is cleaned up: {:?}",
        report.unreferenced,
    );

    for trigger in ["refuse_gamebanana_insert", "refuse_gamebanana_update"] {
        sqlx::query(&format!("DROP TRIGGER {trigger}"))
            .execute(&side)
            .await
            .expect("remove synthetic fault");
    }
    let retried = import_gamebanana_archive(&core, &archive, 186_310)
        .await
        .expect("retry after the fault clears");
    let mods = core.list_mods(GameCode::Gimi).await.expect("list Mods");
    assert_eq!(mods.len(), 1, "the retry commits exactly one Mod: {mods:?}");
    assert_eq!(mods[0].id, retried.id);
    assert_eq!(mods[0].source, Source::Gamebanana);
    assert_eq!(mods[0].gamebanana_id, Some(186_310));
    assert_eq!(mods[0].version.as_deref(), Some("1.0.0"));
    assert_eq!(
        recorded_shape(&core, &retried).await.active_name.as_deref(),
        Some("Blue"),
    );
}
