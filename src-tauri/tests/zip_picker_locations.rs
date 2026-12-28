//! Generated Windows directories and local SQLite preferences only.
#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};

use gmm_lib::core::{settings, zip_locations::ZipPickerLocation, Core};
use sqlx::SqlitePool;
use tempfile::TempDir;

use ZipPickerLocation::{ArchiveOutputDirectory, InstallationParent};

const INSTALL: &str = "zip.lastInstallationParent";
const ARCHIVE: &str = "zip.lastArchiveOutputDirectory";
const OTHER: &str = "unrelated.preference";

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    url: String,
    core: Core,
    pool: SqlitePool,
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let canonical = fs::canonicalize(temp.path()).unwrap();
        let root = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let url = format!("sqlite://{}/gmm.db?mode=rwc", root.display());
        let core = Core::new_without_recovery(root.join("library"), &url)
            .await
            .unwrap();
        let pool = SqlitePool::connect(&url).await.unwrap();
        Self {
            _temp: temp,
            root,
            url,
            core,
            pool,
        }
    }

    fn directory(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        fs::create_dir(&path).unwrap();
        path
    }

    async fn remember(&self, kind: ZipPickerLocation, path: &Path) -> bool {
        self.core
            .remember_zip_location_after_success(kind, path)
            .await
            .unwrap()
    }

    async fn rows(&self) -> Vec<(String, Option<String>)> {
        sqlx::query_as("SELECT key, value FROM settings ORDER BY key")
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn independent_successes_survive_reopening_and_competing_updates() {
    let fixture = Fixture::new().await;
    let parent = fixture.directory("install parent");
    let output = fixture.directory("archive output");
    let replacement = fixture.directory("另一个目录");
    settings::put(&fixture.pool, OTHER, Some("preserve me"))
        .await
        .unwrap();

    let before = fixture.rows().await;
    for kind in [InstallationParent, ArchiveOutputDirectory] {
        assert_eq!(fixture.core.zip_picker_suggestion(kind).await, None);
    }
    assert_eq!(fixture.rows().await, before);

    let (installed, archived, unrelated) = tokio::join!(
        fixture.remember(InstallationParent, &parent),
        fixture.remember(ArchiveOutputDirectory, &output),
        settings::put(&fixture.pool, OTHER, Some("competing change")),
    );
    assert!(installed && archived);
    unrelated.unwrap();
    assert!(fixture.remember(InstallationParent, &replacement).await);

    let reopened = Core::new_without_recovery(fixture.root.join("library"), &fixture.url)
        .await
        .unwrap();
    assert_eq!(
        reopened.zip_picker_suggestion(InstallationParent).await,
        Some(replacement)
    );
    assert_eq!(
        reopened.zip_picker_suggestion(ArchiveOutputDirectory).await,
        Some(output)
    );
    assert_eq!(
        settings::get(&fixture.pool, OTHER)
            .await
            .unwrap()
            .as_deref(),
        Some("competing change")
    );
}

#[tokio::test]
async fn unusable_values_fall_back_without_rewriting_either_key() {
    let fixture = Fixture::new().await;
    let valid = fixture.directory("valid");
    let file = fixture.root.join("generated.txt");
    fs::write(&file, b"generated sentinel").unwrap();
    let nested = fixture.directory("zip-install-generated");
    let stage = fixture.directory("stage-zip-install-generated");
    let marked = fixture.directory("marked");
    fs::write(marked.join("zip-install-v1.json"), b"generated marker").unwrap();
    let alias = fixture.root.join("junction");
    gmm_lib::core::junction::create(&alias, &valid).unwrap();
    let stale = fixture.root.join("missing");
    let path_with_dot = format!("{}\\.\\valid", fixture.root.display());
    let paths = [
        "",
        "relative",
        r"C:drive-relative",
        r"\root-relative",
        r"\\unavailable.invalid\share",
        r"\\?\C:\verbatim",
        r"\\.\C:\device",
        "bad\0path",
        &path_with_dot,
        file.to_str().unwrap(),
        stale.to_str().unwrap(),
        alias.to_str().unwrap(),
        nested.to_str().unwrap(),
        stage.to_str().unwrap(),
        marked.to_str().unwrap(),
    ];
    for (kind, key, other) in [
        (InstallationParent, INSTALL, ArchiveOutputDirectory),
        (ArchiveOutputDirectory, ARCHIVE, InstallationParent),
    ] {
        assert!(fixture.remember(other, &valid).await);
        for value in paths.into_iter().map(Some).chain(std::iter::once(None)) {
            settings::put(&fixture.pool, key, value).await.unwrap();
            let before = fixture.rows().await;
            assert_eq!(fixture.core.zip_picker_suggestion(kind).await, None);
            assert_eq!(
                fixture.core.zip_picker_suggestion(other).await,
                Some(valid.clone())
            );
            assert_eq!(fixture.rows().await, before);
        }
        assert!(fixture.remember(kind, &valid).await);
        let before = fixture.rows().await;
        for invalid in paths {
            assert!(!fixture.remember(kind, Path::new(invalid)).await);
            assert_eq!(fixture.rows().await, before);
        }
    }
    assert_eq!(fs::read(&file).unwrap(), b"generated sentinel");
    assert_eq!(
        fs::read(marked.join("zip-install-v1.json")).unwrap(),
        b"generated marker"
    );
}

#[tokio::test]
async fn installation_previews_cancellation_and_reopening_leave_preferences_alone() {
    use std::io::{Cursor, Write};

    use gmm_lib::zip_game_install;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    let fixture = Fixture::new().await;
    let previous = fixture.directory("previous parent");
    let chosen = fixture.directory("chosen parent");
    let output = fixture.directory("archive output");
    assert!(fixture.remember(InstallationParent, &previous).await);
    assert!(fixture.remember(ArchiveOutputDirectory, &output).await);
    let before = fixture.rows().await;

    let source = fixture.root.join("generated.zip");
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "inert.txt",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
    )
    .unwrap();
    zip.write_all(b"generated content").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    fs::write(&source, &bytes).unwrap();

    let inspection = zip_game_install::inspect(&source).unwrap();
    let preview = zip_game_install::plan_install(&inspection, &chosen).unwrap();
    drop(preview);
    let declined = zip_game_install::plan_install(&inspection, &chosen).unwrap();
    assert!(zip_game_install::install(declined, false).is_err());
    assert_eq!(fixture.rows().await, before);
    assert_eq!(fs::read_dir(&chosen).unwrap().count(), 0);

    let accepted = zip_game_install::plan_install(&inspection, &chosen).unwrap();
    let installed = zip_game_install::install(accepted, true).unwrap();
    assert_eq!(installed.installation().parent(), Some(chosen.as_path()));
    zip_game_install::reopen(installed.installation()).unwrap();
    assert_eq!(fixture.rows().await, before);
    // The future trusted caller updates only after this successful return.
    assert!(fixture.remember(InstallationParent, &chosen).await);
    assert_eq!(
        fixture.core.zip_picker_suggestion(InstallationParent).await,
        Some(chosen)
    );
    assert_eq!(
        fixture
            .core
            .zip_picker_suggestion(ArchiveOutputDirectory)
            .await,
        Some(output)
    );
    assert_eq!(fs::read(&source).unwrap(), bytes);
}
