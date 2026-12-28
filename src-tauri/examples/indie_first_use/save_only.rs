//! A fresh original game ZIP with an optional, separately selected save-only
//! package. The confirmation binds the exact held inputs and target plan.

use super::*;
use std::io::Read;

pub enum SaveChoice<'a> {
    WithoutSave,
    Relative {
        archive: &'a Path,
        destination: &'a str,
    },
    History {
        archive: &'a Path,
        installation: &'a Path,
    },
}

struct CheckedHistory {
    installed: Installed,
    _game_copy: File,
    _save_copy: File,
    _content: AnchoredDir,
}

impl CheckedHistory {
    fn open(path: &Path, game: &Source, save: &Source) -> Result<(Self, String)> {
        let installed = Installed::open(path)?;
        let Some(SaveImport::Imported {
            archive_sha256,
            destination,
            ..
        }) = &installed.record.save_import
        else {
            return Err("local history has no completed save import".into());
        };
        if installed.record.gmm_archive_v1.is_some()
            || installed.record.archive_sha256 != sha256_hex(&game.bytes)
            || *archive_sha256 != sha256_hex(&save.bytes)
        {
            return Err("local history does not match both selected archives".into());
        }
        let destination = destination.clone();
        let game_copy = private::open_file(&installed.root.dir, ARCHIVE)?;
        let save_copy = private::open_file(&installed.root.dir, SAVE_ARCHIVE)?;
        if read_open_regular(&game_copy)?.1 != game.bytes
            || read_open_regular(&save_copy)?.1 != save.bytes
        {
            return Err("local history archive copies differ from selected bytes".into());
        }
        let content = private::open_directory(&installed.root.dir, CONTENT)?;
        if content.identity != installed.record.content {
            return Err("local history installation ownership changed".into());
        }
        Ok((
            Self {
                installed,
                _game_copy: game_copy,
                _save_copy: save_copy,
                _content: content,
            },
            destination,
        ))
    }
}

struct ChosenSave {
    source: Source,
    verified: VerifiedArchive,
    destination: String,
    history: Option<CheckedHistory>,
}

impl ChosenSave {
    fn payload_at_destination(&self) -> (&str, &VerifiedArchive) {
        (&self.destination, &self.verified)
    }

    fn open(game: &Source, choice: SaveChoice<'_>) -> Result<Option<Self>> {
        let (source, destination, history) = match choice {
            SaveChoice::WithoutSave => return Ok(None),
            SaveChoice::Relative {
                archive,
                destination,
            } => (Source::open(archive)?, destination.to_owned(), None),
            SaveChoice::History {
                archive,
                installation,
            } => {
                let source = Source::open(archive)?;
                let (history, destination) = CheckedHistory::open(installation, game, &source)?;
                (source, destination, Some(history))
            }
        };
        let (verified, needs) = reinstall_archive::read_saved(
            Some(&sha256_hex(&source.bytes)),
            Some(&source.bytes),
            None,
            ExternalDestination::Unchosen,
        )?;
        if needs.new_game || needs.save != SaveNeed::ChooseSaveDestination {
            return Err("expected a GMM save-only archive".into());
        }
        archive::Budget::default().charge(&destination)?;
        destination
            .split('/')
            .try_for_each(archive::check_component)?;
        Ok(Some(Self {
            source,
            verified,
            destination,
            history,
        }))
    }
}

/// Preserve the original game's literal relative paths, including its outer
/// directory and normally filtered files. Every accepted file is read from
/// the checked held ZIP, bounded and CRC-checked before any staging.
pub(super) fn game_payload(source: &Source) -> Result<BTreeMap<String, Payload>> {
    check_plain_zip(&source.bytes)?;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&source.bytes))?;
    let mut entries = BTreeMap::new();
    let mut remaining = READ_LIMIT;
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let path = entry.name().trim_end_matches('/').to_owned();
        let directory = entry.is_dir();
        let size = entry.size();
        if size > remaining {
            return Err("game payload exceeds byte limit".into());
        }
        let mut bytes = Vec::new();
        Read::take(entry, size + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size {
            return Err("game ZIP entry byte count differs".into());
        }
        remaining -= size;
        for (slash, _) in path.match_indices('/') {
            entries
                .entry(path[..slash].to_owned())
                .or_insert(Payload::Directory);
        }
        let payload = if directory {
            Payload::Directory
        } else {
            Payload::File(bytes)
        };
        entries.insert(path, payload);
    }
    if !entries
        .values()
        .any(|payload| matches!(payload, Payload::File(_)))
    {
        return Err("the game archive has no files to install".into());
    }
    Ok(entries)
}

pub(super) fn combined_payload<'a>(
    game: &'a BTreeMap<String, Payload>,
    save: Option<(&str, &'a VerifiedArchive)>,
) -> Result<BTreeMap<String, &'a Payload>> {
    let mut entries: BTreeMap<_, _> = game
        .iter()
        .map(|(path, payload)| (path.clone(), payload))
        .collect();
    if let Some((destination, save)) = save {
        let lower = destination.to_ascii_lowercase();
        let prefix = format!("{lower}/");
        if game.keys().any(|path| {
            let path = path.to_ascii_lowercase();
            path == lower || path.starts_with(&prefix)
        }) {
            return Err("game ZIP already supplies the chosen save path; choose install without save to continue".into());
        }
        for (slash, _) in destination.match_indices('/') {
            let parent = &destination[..slash];
            if let Some(payload) = game.get(parent) {
                if *payload != Payload::Directory {
                    return Err("game ZIP supplies a file above the chosen save path".into());
                }
            } else {
                entries.insert(parent.to_owned(), &Payload::Directory);
            }
        }
        for (path, payload) in save.payload() {
            let path = if path == "save" {
                destination.to_owned()
            } else {
                format!(
                    "{destination}/{}",
                    path.strip_prefix("save/")
                        .ok_or("unexpected non-save payload")?
                )
            };
            if entries.insert(path, payload).is_some() {
                return Err("save destination collides with game payload".into());
            }
        }
    }
    // The combined inventory must fit the same limits as its disk readback.
    // Refuse case aliases also between implied ancestors and across packages.
    let mut budget = archive::Budget::default();
    let mut seen = BTreeSet::new();
    let mut remaining = READ_LIMIT;
    for (path, payload) in &entries {
        budget.charge(path)?;
        if !seen.insert(path.to_ascii_lowercase()) {
            return Err("game or save path has a case-insensitive collision".into());
        }
        if let Payload::File(bytes) = payload {
            remaining = remaining
                .checked_sub(bytes.len() as u64)
                .ok_or("combined payload exceeds byte limit")?;
        }
    }
    Ok(entries)
}

struct Plan {
    game: Source,
    payload: BTreeMap<String, Payload>,
    save: Option<ChosenSave>,
    parent: Held,
    final_name: String,
    confirmation: String,
}

impl Plan {
    fn open(game_path: &Path, destination: &Path, choice: SaveChoice<'_>) -> Result<Self> {
        let game = Source::open(game_path)?;
        let payload = game_payload(&game)?;
        let save = ChosenSave::open(&game, choice)?;
        combined_payload(
            &payload,
            save.as_ref().map(ChosenSave::payload_at_destination),
        )?;
        let (parent, final_name) = split(destination)?;
        installation_name(final_name)?;
        let parent = Held::open(parent)?;
        if parent.dir.path.ancestors().any(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    installation_name(name).is_ok() || name.starts_with("stage-zip-install-")
                })
        }) {
            return Err("choose a parent outside previous installations and stages".into());
        }
        if !parent.dir.is_proven_absent(final_name)? {
            return Err("installation child already exists".into());
        }
        let save_confirmation = save.as_ref().map(|save| {
            (
                &save.source.path,
                save.source.identity,
                sha256_hex(&save.source.bytes),
                &save.destination,
                save.history.as_ref().map(|history| {
                    (
                        &history.installed.record.root_path,
                        &history.installed.receipt,
                    )
                }),
            )
        });
        let confirmation = sha256_hex(&serde_json::to_vec(&(
            "original-game-and-optional-save-v1",
            &game.path,
            game.identity,
            sha256_hex(&game.bytes),
            &parent.dir.canonical,
            parent.dir.identity,
            final_name,
            save_confirmation,
        ))?);
        Ok(Self {
            game,
            payload,
            save,
            parent,
            final_name: final_name.to_owned(),
            confirmation,
        })
    }

    fn describe(&self) -> Result<()> {
        println!("game sha256 {}", sha256_hex(&self.game.bytes));
        println!(
            "installation {}",
            self.parent.dir.path.join(&self.final_name).display()
        );
        if let Some(save) = &self.save {
            println!("save archive sha256 {}", sha256_hex(&save.source.bytes));
            println!("save destination content/{}", save.destination);
            println!(
                "save destination chosen by {}",
                if save.history.is_some() {
                    "checked local history"
                } else {
                    "explicit selection"
                }
            );
        } else {
            println!("install without importing a save");
        }
        for (path, payload) in combined_payload(
            &self.payload,
            self.save.as_ref().map(ChosenSave::payload_at_destination),
        )? {
            let kind = match payload {
                Payload::Directory => "directory",
                Payload::File(_) => "file",
            };
            println!("{kind} {path}");
        }
        println!("confirmation sha256 {}", self.confirmation);
        Ok(())
    }

    fn install(self, confirmation: &str) -> Result<PathBuf> {
        if self.confirmation != confirmation {
            return Err("the confirmed game, save, history or destination plan changed".into());
        }
        let stage_name = format!("stage-zip-install-{}", Ulid::new());
        let stage = private::create(&self.parent.dir, &stage_name)?;
        let content = private::create(&stage, CONTENT)?;
        let (pin, _) = write_archive_file(&stage, ARCHIVE, &self.game.bytes)?;
        let tree = stage_payload(
            &content,
            combined_payload(
                &self.payload,
                self.save.as_ref().map(ChosenSave::payload_at_destination),
            )?,
        )?;
        // Retain the verified history handles until the publication returns.
        let (save, _history) = match self.save {
            Some(save) => {
                let (pin, _) = write_archive_file(&stage, SAVE_ARCHIVE, &save.source.bytes)?;
                (
                    StagedSave::Imported {
                        source: Box::new(save.source),
                        pin,
                        destination: save.destination,
                    },
                    save.history,
                )
            }
            None => (StagedSave::Skipped, None),
        };
        publish(
            self.game,
            self.parent,
            &stage_name,
            &self.final_name,
            StagedInstall {
                stage,
                content,
                pin,
                tree,
                save: Some(save),
            },
            None,
        )
    }
}

pub fn inspect_pair(game: &Path, destination: &Path, choice: SaveChoice<'_>) -> Result<()> {
    Plan::open(game, destination, choice)?.describe()
}

pub fn reinstall_pair(
    game: &Path,
    destination: &Path,
    confirmation: &str,
    choice: SaveChoice<'_>,
) -> Result<PathBuf> {
    Plan::open(game, destination, choice)?.install(confirmation)
}
