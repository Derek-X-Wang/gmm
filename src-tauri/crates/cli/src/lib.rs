//! JSON CLI for the bounded discovery-and-apply workflow.
//! `run` accepts arguments without the executable name. Exit codes follow the
//! probe: 0 success, 1 usage error, 2 operation failure (including refusal).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gmm_lib::command_error::{CommandError, CommandResult};
use gmm_lib::core::{
    gamebanana, games::GAME_PROFILES, instance_lock, Core, GameCode, ImportZipOptions, Mod,
};
use gmm_lib::runtime::{
    launch::{launch_headless, LaunchOptions},
    SessionRuntime,
};
use serde::Serialize;
use serde_json::{json, Value};

mod zip_preview;

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<CommandError>,
    #[serde(skip)]
    pub exit_code: i32,
}

impl Outcome {
    fn success(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
            exit_code: 0,
        }
    }
    fn failure(error: CommandError, exit_code: i32) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(error),
            exit_code,
        }
    }
}

struct Args {
    command: String,
    values: HashMap<String, String>,
    data_dir: Option<PathBuf>,
    dry_run: bool,
    confirm: bool,
    allow_attention: bool,
}

impl Args {
    fn parse(argv: Vec<String>) -> Result<Self, String> {
        let mut values = HashMap::new();
        let mut command = None;
        let mut dry_run = false;
        let mut confirm = false;
        let mut allow_attention = false;
        let mut args = argv.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--dry-run" | "--confirm" | "--allow-attention" => {
                    let flag = match arg.as_str() {
                        "--dry-run" => &mut dry_run,
                        "--confirm" => &mut confirm,
                        _ => &mut allow_attention,
                    };
                    if *flag {
                        return Err(format!("duplicate flag {arg}"));
                    }
                    *flag = true;
                }
                _ if arg.starts_with("--") => {
                    let value = args
                        .next()
                        .filter(|value| !value.starts_with("--"))
                        .ok_or_else(|| format!("{arg} requires a value"))?;
                    if values.insert(arg.clone(), value).is_some() {
                        return Err(format!("duplicate option {arg}"));
                    }
                }
                _ => {
                    if command.replace(arg).is_some() {
                        return Err("unexpected positional argument".into());
                    }
                }
            }
        }
        let command = command.ok_or("a command is required; see docs/cli.md")?;
        let required: &[&str] = match command.as_str() {
            "games" | "mods" | "status" | "catalog" => &[],
            "preset-plan" | "preset-apply-review" => &["--game", "--preset-id"],
            "preset-rename-plan" => &["--game", "--preset-id", "--name"],
            "preset-rename" => &["--game", "--preset-id", "--name", "--confirm-plan"],
            "preset-capture-plan" => &["--game", "--name"],
            "preset-capture" => &["--game", "--name", "--confirm-plan"],
            "importer" | "conflicts" | "launch" => &["--game"],
            "variants" | "enable" | "disable" => &["--mod-id"],
            "set-variant" => &["--mod-id", "--variant-id"],
            "import" => &["--game", "--source"],
            "import-zip" => &["--game", "--archive", "--name"],
            "zip-inspect" | "zip-archive-show" => &["--archive"],
            "zip-paired-save-collisions" => &[
                "--archive",
                "--expected-sha256",
                "--installation",
                "--save-destination",
            ],
            "zip-reinstall-plan" => &["--archive", "--destination"],
            "zip-reinstall" => &["--archive", "--destination", "--confirm-plan"],
            "zip-install-plan" => &["--archive", "--parent"],
            "zip-show" | "zip-archive-installed-show" | "zip-paired-installed-show" => {
                &["--installation"]
            }
            "zip-select-plan" | "zip-archive-select-plan" | "zip-paired-select-plan" => {
                &["--installation", "--candidate"]
            }
            "zip-select" | "zip-archive-select" | "zip-paired-select" => {
                &["--installation", "--candidate", "--confirm-plan"]
            }
            "zip-install" => &["--archive", "--parent", "--install-id", "--confirm-plan"],
            "adopt" => &["--game", "--from", "--name"],
            _ => return Err(format!("unknown command {command}")),
        };
        for key in required {
            if values.get(*key).is_none_or(|value| value.trim().is_empty()) {
                return Err(format!("{command} requires {key}"));
            }
        }
        for key in values.keys() {
            if key != "--data-dir"
                && !required.contains(&key.as_str())
                && !(matches!(command.as_str(), "mods" | "catalog") && key == "--game")
                && !(command == "preset-apply-review" && key == "--expected-review-sha256")
                && !(command == "zip-install-plan" && key == "--expected-sha256")
                && !(command == "zip-reinstall"
                    && matches!(key.as_str(), "--game-archive" | "--save-destination"))
                && !(command == "zip-reinstall-plan"
                    && matches!(
                        key.as_str(),
                        "--game-archive"
                            | "--expected-sha256"
                            | "--expected-game-sha256"
                            | "--save-choice"
                            | "--save-destination"
                    ))
            {
                return Err(format!("{command} does not accept {key}"));
            }
        }
        if let Some(game) = values.get("--game") {
            game.parse::<GameCode>().map_err(|e| e.to_string())?;
        }
        if command == "import" && gamebanana::parse_url_or_id(&values["--source"]).is_none() {
            return Err("--source must be a GameBanana Mod URL or submission ID".into());
        }
        for key in [
            "--expected-sha256",
            "--expected-game-sha256",
            "--expected-review-sha256",
            "--confirm-plan",
        ] {
            if values.get(key).is_some_and(|digest| {
                digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            }) {
                return Err(format!("{key} must be a 64-digit hexadecimal SHA-256"));
            }
        }
        if matches!(
            command.as_str(),
            "zip-show"
                | "zip-archive-installed-show"
                | "zip-paired-installed-show"
                | "zip-paired-save-collisions"
                | "zip-select-plan"
                | "zip-select"
                | "zip-archive-select-plan"
                | "zip-paired-select-plan"
                | "zip-archive-select"
                | "zip-paired-select"
        ) && values.contains_key("--data-dir")
        {
            return Err(format!(
                "{command} does not accept --data-dir; supply the exact installation child"
            ));
        }
        if command == "zip-archive-show" && values.contains_key("--data-dir") {
            return Err(
                "zip-archive-show does not accept --data-dir; supply the exact archive".into(),
            );
        }
        if matches!(command.as_str(), "zip-reinstall-plan" | "zip-reinstall")
            && values.contains_key("--data-dir")
        {
            return Err(format!("{command} does not accept --data-dir"));
        }
        if command == "zip-reinstall" {
            let original = values.get("--game-archive");
            let relative = values.get("--save-destination");
            if original.is_some() != relative.is_some()
                || [original, relative]
                    .into_iter()
                    .flatten()
                    .any(|value| value.trim().is_empty())
            {
                return Err(
                    "paired reinstall requires both --game-archive and --save-destination".into(),
                );
            }
        }
        if command == "zip-reinstall-plan" {
            for key in ["--game-archive", "--save-destination"] {
                if values.get(key).is_some_and(|value| value.trim().is_empty()) {
                    return Err(format!("{key} must not be empty"));
                }
            }
            if values
                .get("--save-choice")
                .is_some_and(|choice| !matches!(choice.as_str(), "skip" | "external"))
            {
                return Err("--save-choice must be skip or external".into());
            }
            if values.contains_key("--save-choice") && values.contains_key("--save-destination") {
                return Err("choose only one save disposition".into());
            }
            if values.contains_key("--expected-game-sha256")
                && !values.contains_key("--game-archive")
            {
                return Err("--expected-game-sha256 requires --game-archive".into());
            }
        }
        if command == "zip-install" {
            if values.contains_key("--data-dir") {
                return Err(
                    "zip-install does not accept --data-dir; supply the exact parent".into(),
                );
            }
            let id = values["--install-id"].as_bytes();
            if id.len() != 26
                || !(b'0'..=b'7').contains(&id[0])
                || !id
                    .iter()
                    .all(|byte| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(byte))
            {
                return Err("--install-id must be a canonical uppercase ULID".into());
            }
            if dry_run || confirm || allow_attention {
                return Err(
                    "zip-install requires --confirm-plan; use zip-install-plan for review".into(),
                );
            }
        }
        let changing = matches!(
            command.as_str(),
            "import" | "import-zip" | "adopt" | "enable" | "disable" | "set-variant" | "launch"
        );
        if !changing && (dry_run || confirm || allow_attention) {
            return Err(
                "--dry-run, --confirm and --allow-attention apply only to state-changing commands"
                    .into(),
            );
        }
        let data_dir = match values.remove("--data-dir") {
            Some(path) if !path.is_empty() => Some(PathBuf::from(path)),
            Some(_) => return Err("--data-dir must not be empty".into()),
            None => None,
        };
        Ok(Self {
            command,
            values,
            data_dir,
            dry_run,
            confirm,
            allow_attention,
        })
    }

    fn changing(&self) -> bool {
        matches!(
            self.command.as_str(),
            "import" | "import-zip" | "adopt" | "enable" | "disable" | "set-variant" | "launch"
        )
    }
    fn writes_game(&self) -> bool {
        // Variant selection can retarget an enabled Mod's Junction.
        matches!(self.command.as_str(), "enable" | "disable" | "set-variant")
    }
    fn requires_existing_profile(&self) -> bool {
        matches!(
            self.command.as_str(),
            "catalog"
                | "preset-plan"
                | "preset-rename-plan"
                | "preset-rename"
                | "preset-capture-plan"
                | "preset-capture"
        )
    }
    fn value(&self, key: &str) -> &str {
        &self.values[key]
    }
    fn game(&self) -> GameCode {
        self.value("--game").parse().expect("validated game")
    }
}

/// Parse and perform one bounded operation. Ordinary ZIP commands use only
/// explicitly supplied paths, before resolving or locking a profile. All
/// profile operations hold the instance lock through pool close and launch.
pub async fn run(argv: Vec<String>) -> Outcome {
    let args = match Args::parse(argv) {
        Ok(args) => args,
        Err(message) => return Outcome::failure(CommandError::other(message), 1),
    };
    if matches!(
        args.command.as_str(),
        "zip-inspect"
            | "zip-archive-show"
            | "zip-reinstall-plan"
            | "zip-reinstall"
            | "zip-install-plan"
            | "zip-install"
            | "zip-show"
            | "zip-archive-installed-show"
            | "zip-paired-installed-show"
            | "zip-paired-save-collisions"
            | "zip-select-plan"
            | "zip-select"
            | "zip-archive-select-plan"
            | "zip-paired-select-plan"
            | "zip-archive-select"
            | "zip-paired-select"
    ) {
        return match zip_preview::execute(&args) {
            Ok(result) => Outcome::success(result),
            Err(error) => Outcome::failure(error, 2),
        };
    }
    let Some(data_dir) = args
        .data_dir
        .clone()
        .or_else(|| dirs::data_dir().map(|path| path.join("GMM")))
    else {
        return Outcome::failure(
            CommandError::other("could not resolve OS data directory"),
            1,
        );
    };
    // The dedicated Core review owns its existing-only instance lock and
    // read-only snapshot for the entire review, including a pinned reread.
    if args.command == "preset-apply-review" {
        return match Core::review_existing_preset_apply(
            &data_dir,
            args.game(),
            args.value("--preset-id"),
            args.values
                .get("--expected-review-sha256")
                .map(String::as_str),
        )
        .await
        {
            Ok(result) => Outcome::success(json!(result)),
            Err(error) => Outcome::failure(error.into(), 2),
        };
    }
    let lock = if args.requires_existing_profile() {
        instance_lock::acquire_existing(&data_dir)
    } else {
        instance_lock::acquire(&data_dir)
    };
    let _lock = match lock {
        Ok(lock) => lock,
        Err(instance_lock::InstanceLockError::Io { source, .. })
            if args.requires_existing_profile()
                && source.kind() == std::io::ErrorKind::NotFound =>
        {
            let operation = match args.command.as_str() {
                "catalog" => "Catalog",
                "preset-plan" => "Preset preview",
                "preset-capture-plan" | "preset-capture" => "Preset capture",
                _ => "Preset rename",
            };
            return Outcome::failure(
                CommandError::other(format!(
                    "{operation} requires an initialized GMM profile. Open and close GMM first, or supply its existing --data-dir."
                )),
                2,
            );
        }
        Err(error) => return Outcome::failure(error.into(), 2),
    };
    if args.writes_game() && !args.dry_run && !args.confirm {
        return Outcome::failure(CommandError::other("This command writes inside the Game directory. Review --dry-run, then pass --confirm."), 2);
    }
    if args.command == "preset-rename" {
        return match Core::confirm_existing_preset_rename(
            &data_dir.join("gmm.db"),
            args.game(),
            args.value("--preset-id"),
            args.value("--name"),
            args.value("--confirm-plan"),
        )
        .await
        {
            Ok(result) => Outcome::success(json!(result)),
            Err(error) => Outcome::failure(error.into(), 2),
        };
    }
    if args.command == "preset-capture" {
        return match Core::confirm_existing_preset_capture(
            &data_dir.join("gmm.db"),
            args.game(),
            args.value("--name"),
            args.value("--confirm-plan"),
        )
        .await
        {
            Ok(result) => Outcome::success(json!(result)),
            Err(error) => Outcome::failure(error.into(), 2),
        };
    }
    let library = data_dir.join("library");
    let db_url = format!("sqlite://{}", data_dir.join("gmm.db").display());
    let core = if args.requires_existing_profile() {
        Core::for_existing_inspection(library, &data_dir.join("gmm.db")).await
    } else if args.changing() && !args.dry_run {
        Core::new_without_recovery(library, &db_url).await
    } else {
        Core::for_inspection(library, &db_url).await
    };
    let core = match core {
        Ok(core) => core,
        Err(error) => return Outcome::failure(error.into(), 2),
    };
    let result = execute(&core, &args).await;
    core.close().await;
    match result {
        Ok(result) => Outcome::success(result),
        Err(error) => Outcome::failure(error, 2),
    }
}

async fn find_mod(core: &Core, id: &str) -> CommandResult<Mod> {
    for profile in GAME_PROFILES {
        if let Some(item) = core
            .list_mods(profile.code)
            .await?
            .into_iter()
            .find(|item| item.id == id)
        {
            return Ok(item);
        }
    }
    Err(CommandError::other(format!("Mod {id} does not exist")))
}

async fn mods_dir(core: &Core, game: GameCode) -> CommandResult<PathBuf> {
    core.game_install_path(game)
        .await?
        .map(|path| path.join("Mods"))
        .ok_or_else(|| {
            CommandError::other(
                "Set the game install path in GMM before changing deployment or launching.",
            )
        })
}

async fn execute(core: &Core, args: &Args) -> CommandResult<Value> {
    // The instance lock is held. Only real writes may retire dead Game
    // Sessions and abandoned launch claims; inspection preserves every row.
    if args.changing() && !args.dry_run {
        core.clean_stale_session().await?;
        if let Some(session) = core.session_info().await? {
            return Err(CommandError::other(format!(
                "{} is running (PID {}). Close the game before launching or changing Mods, then retry.",
                session.game.as_str(), session.pid
            )));
        }
    }
    if args.changing()
        && !args.dry_run
        && !args.allow_attention
        && !core.attention_status().await?.safe_to_proceed
    {
        return Err(CommandError::other("GMM needs attention. Inspect status and resolve it in GMM, or explicitly pass --allow-attention after reviewing it. Core safety guards still apply."));
    }
    if args.dry_run {
        return dry_run(core, args).await;
    }
    match args.command.as_str() {
        "preset-capture-plan" => Ok(json!(
            core.plan_preset_capture(args.game(), args.value("--name"))
                .await?
        )),
        "preset-rename-plan" => Ok(json!(
            core.plan_preset_rename(args.game(), args.value("--preset-id"), args.value("--name"))
                .await?
        )),
        "preset-plan" => Ok(json!(
            core.preview_preset(args.game(), args.value("--preset-id"))
                .await?
        )),
        "catalog" => {
            let mut games = Vec::new();
            for profile in GAME_PROFILES {
                if args
                    .values
                    .get("--game")
                    .is_some_and(|game| game != profile.code.as_str())
                {
                    continue;
                }
                let mut mods = core.list_mods(profile.code).await?;
                mods.sort_by(|a, b| a.id.cmp(&b.id));
                let mut recorded_enabled_mods = Vec::new();
                for item in mods.into_iter().filter(|item| item.enabled) {
                    recorded_enabled_mods.push(json!({
                        "modId": item.id,
                        "activeVariantId": core.active_variant_id(&item.id).await?,
                    }));
                }
                games.push(json!({
                    "code": profile.code,
                    "displayName": profile.display_name,
                    "installPathConfigured": core.game_install_path(profile.code).await?.is_some(),
                    "presets": core.list_presets(profile.code).await?,
                    "recordedEnabledMods": recorded_enabled_mods,
                }));
            }
            // Presets are snapshots; there is no persisted active preset ID.
            Ok(json!({"games": games, "activePresetTracked": false}))
        }
        "games" => {
            let mut games = Vec::new();
            for profile in GAME_PROFILES {
                games.push(
                    json!({"code": profile.code, "displayName": profile.display_name,
                    "detectedPath": profile.detect.and_then(|detect| detect()),
                    "installPath": core.game_install_path(profile.code).await?}),
                );
            }
            Ok(json!({"games": games}))
        }
        "mods" => {
            let mut mods = Vec::new();
            for profile in GAME_PROFILES {
                if args
                    .values
                    .get("--game")
                    .is_some_and(|game| game != profile.code.as_str())
                {
                    continue;
                }
                for item in core.list_mods(profile.code).await? {
                    mods.push(
                        json!({"mod": item, "variants": core.list_variants(&item.id).await?,
                        "activeVariantId": core.active_variant_id(&item.id).await?}),
                    );
                }
            }
            Ok(json!({"mods": mods}))
        }
        "importer" => Ok(json!({"game": args.game(),
            "installedVersion": core.installed_importer_version(args.game()).await?,
            "installedOrigin": core.installed_importer_origin(args.game()).await?,
            "pinnedVersion": core.importer_pinned(args.game()).await?})),
        "status" => {
            let attention = core.attention_status().await?;
            let liveness = attention.active_session.as_ref().map(|session| {
                if gmm_lib::core::session::is_pid_alive(session.pid) {
                    json!({"state": "live", "remedy": "Close the game, then retry the command."})
                } else {
                    json!({"state": "stale", "remedy": "The game process has exited. Retry a state-changing command to clear this record; status and dry runs preserve it."})
                }
            });
            let mut status = serde_json::to_value(attention).expect("serialize status");
            status["activeSessionLiveness"] = json!(liveness);
            Ok(status)
        }
        "conflicts" => Ok(
            serde_json::to_value(core.detect_conflicts(args.game()).await?)
                .expect("serialize conflicts"),
        ),
        "variants" => {
            let item = find_mod(core, args.value("--mod-id")).await?;
            Ok(
                json!({"modId": item.id, "variants": core.list_variants(&item.id).await?, "activeVariantId": core.active_variant_id(&item.id).await?}),
            )
        }
        "adopt" => Ok(
            json!({"mod": core.adopt_folder(args.game(), Path::new(args.value("--from")), args.value("--name")).await?}),
        ),
        "import-zip" => Ok(
            json!({"mod": core.import_zip(args.game(), Path::new(args.value("--archive")), args.value("--name"), ImportZipOptions::default()).await?}),
        ),
        "import" => {
            Ok(json!({"mod": core.import_gamebanana(args.game(), args.value("--source")).await?}))
        }
        "enable" | "disable" | "set-variant" => {
            let item = find_mod(core, args.value("--mod-id")).await?;
            let dir = mods_dir(core, item.game).await?;
            if args.command == "set-variant" {
                core.set_active_variant(&item.id, Some(args.value("--variant-id")), &dir)
                    .await?;
            } else {
                std::fs::create_dir_all(&dir).map_err(|error| {
                    CommandError::other(format!("create {}: {error}", dir.display()))
                })?;
                core.set_enabled(&item.id, args.command == "enable", &dir)
                    .await?;
            }
            Ok(json!({"mod": find_mod(core, &item.id).await?}))
        }
        "launch" => {
            let runtime = SessionRuntime::new();
            let outcome =
                launch_headless(core, &runtime, args.game(), &LaunchOptions::default()).await?;
            // The process owns the Loader and instance lock until the Game exits.
            outcome.watcher.await.map_err(|error| {
                CommandError::other(format!("Game Session watcher failed: {error}"))
            })?;
            Ok(json!({"session": outcome.info, "ended": true}))
        }
        _ => unreachable!("validated command"),
    }
}

async fn dry_run(core: &Core, args: &Args) -> CommandResult<Value> {
    let effects = match args.command.as_str() {
        "adopt" | "import-zip" | "import" => {
            let root = core.resolved_library_root_for(args.game()).await?;
            match args.command.as_str() {
                "adopt" => {
                    let from = Path::new(args.value("--from"));
                    let metadata =
                        std::fs::metadata(from).map_err(|source| gmm_lib::core::Error::Io {
                            path: from.to_path_buf(),
                            source,
                        })?;
                    if !metadata.is_dir() {
                        return Err(CommandError::other("--from must name an existing folder"));
                    }
                    json!({"action": "copyFolderToLibrary", "from": from, "libraryRoot": root, "name": args.value("--name")})
                }
                "import-zip" => {
                    let archive = Path::new(args.value("--archive"));
                    let metadata =
                        std::fs::metadata(archive).map_err(|source| gmm_lib::core::Error::Io {
                            path: archive.to_path_buf(),
                            source,
                        })?;
                    if !metadata.is_file() {
                        return Err(CommandError::other("--archive must name an existing ZIP"));
                    }
                    json!({"action": "extractArchiveToLibrary", "archive": archive, "libraryRoot": root, "name": args.value("--name")})
                }
                _ => {
                    json!({"action": "downloadAndImportToLibrary", "submissionId": gamebanana::parse_url_or_id(args.value("--source")), "libraryRoot": root})
                }
            }
        }
        "enable" | "disable" | "set-variant" => {
            let item = find_mod(core, args.value("--mod-id")).await?;
            let dir = mods_dir(core, item.game).await?;
            let (junction_path, target) = core
                .mod_deployment_paths(
                    &item.id,
                    &dir,
                    args.values.get("--variant-id").map(String::as_str),
                )
                .await?;
            json!({"action": args.command, "modId": item.id, "game": item.game,
                "junctionPath": junction_path, "libraryTarget": target,
                "variantId": args.values.get("--variant-id"), "wasEnabled": item.enabled})
        }
        "launch" => {
            json!({"action": "launchGameSession", "game": args.game(), "installPath": mods_dir(core, args.game()).await?.parent(), "holdsLockUntilGameExits": true})
        }
        _ => unreachable!("dry run is limited to mutations"),
    };
    Ok(
        json!({"dryRun": true, "command": args.command, "requiresConfirmation": args.writes_game(),
        "effects": effects, "attention": core.attention_status().await?}),
    )
}
