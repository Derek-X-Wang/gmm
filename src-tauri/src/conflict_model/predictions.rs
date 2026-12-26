use super::*;

fn plugin_format(game: Game, plugin: &Plugin) -> Result<(HeaderVersion, bool, bool), Reason> {
    let (version, master, light) = match plugin.format {
        PluginFormat::Supported {
            version,
            master,
            light,
        } => (version, master, light),
        PluginFormat::Unsupported => return Err(Reason::UnsupportedPlugin),
        PluginFormat::Unknown => return Err(Reason::UnknownPluginFormat),
    };
    let version_matches = matches!(
        (game, version),
        (
            Game::SkyrimSe,
            HeaderVersion::Skyrim170 | HeaderVersion::Skyrim171
        ) | (Game::Fallout4, HeaderVersion::Fallout100)
    );
    let name = &plugin.file.path;
    let master_name = name.ends_with(".esm") || name.ends_with(".esl");
    if !version_matches
        || !plugin_name(name)
        || (name.ends_with(".esl") && !light)
        || (master_name && !master)
        || (master && !master_name && !light)
        || plugin.masters.len() > 253
    {
        return Err(Reason::UnsupportedPlugin);
    }
    Ok((version, master, light))
}

fn requirement(
    model: &Model<'_>,
    consumer_rank: usize,
    name: &str,
    valid: &BTreeSet<usize>,
) -> Option<RequirementProblem> {
    if !plugin_name(name) {
        return Some(RequirementProblem::Unknown);
    }
    let rank = match model.plugins.get(name) {
        Some(Some(rank)) => *rank,
        Some(None) => return Some(RequirementProblem::Unknown),
        None => {
            let mut providers = model
                .snapshot
                .files
                .iter()
                .filter(|file| file.path.eq_ignore_ascii_case(name))
                .peekable();
            return Some(if providers.peek().is_none() {
                RequirementProblem::Missing
            } else if providers.all(|file| model.activity(file) == Activity::Inactive) {
                RequirementProblem::Inactive
            } else {
                RequirementProblem::Unknown
            });
        }
    };
    match model.snapshot.plugins[rank].activity {
        Activity::Inactive => return Some(RequirementProblem::Inactive),
        Activity::Unknown => return Some(RequirementProblem::Unknown),
        Activity::Active => {}
    }
    if model.activity(&model.snapshot.plugins[rank].file) == Activity::Inactive
        && !model.files.contains_key(name)
    {
        return Some(RequirementProblem::Inactive);
    }
    // Under inconsistent order evidence, an earlier usable origin can still
    // supply an identity chain. Its order prediction remains uncertain.
    if rank >= consumer_rank {
        return Some(if model.snapshot.plugin_order == OrderEvidence::Observed {
            RequirementProblem::LoadsTooLate
        } else {
            RequirementProblem::Unknown
        });
    }
    if !valid.contains(&rank) {
        return Some(RequirementProblem::Unusable);
    }
    None
}

fn record_key(
    snapshot: &Snapshot,
    plugin: &Plugin,
    record: &Record,
    valid: &BTreeSet<usize>,
    names: &BTreeMap<String, Option<usize>>,
) -> Option<RecordKey> {
    let ordinal = (record.local_form_id >> 24) as usize;
    let object_id = record.local_form_id & 0x00ff_ffff;
    if object_id == 0
        || ordinal > plugin.masters.len()
        || ordinal >= 254
        || !record
            .signature
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
    {
        return None;
    }
    let origin = if ordinal == plugin.masters.len() {
        plugin
    } else {
        let rank = names.get(&plugin.masters[ordinal]).copied().flatten()?;
        if !valid.contains(&rank) {
            return None;
        }
        &snapshot.plugins[rank]
    };
    let (origin_version, _, light) = plugin_format(snapshot.game, origin).ok()?;
    let (editor_version, _, _) = plugin_format(snapshot.game, plugin).ok()?;
    if light
        && (object_id > 0xfff
            || (object_id < 0x800
                && (origin_version == HeaderVersion::Skyrim170
                    || editor_version == HeaderVersion::Skyrim170
                    || origin.masters.is_empty())))
    {
        return None;
    }
    Some(RecordKey {
        origin: origin.file.path.clone(),
        object_id,
    })
}

pub(super) fn records(model: &mut Model<'_>) -> (Vec<RequirementIssue>, Vec<RecordOverlap>) {
    let snapshot = model.snapshot;
    let mut valid = BTreeSet::new();
    let mut requirements = BTreeSet::new();
    let mut chains: BTreeMap<RecordKey, Vec<RecordOccurrence>> = BTreeMap::new();
    let mut uncertainty = BTreeSet::new();
    uncertainty.extend(order_reason(
        snapshot.plugin_order,
        Reason::UnknownPluginOrder,
        Reason::ConflictingPluginOrder,
    ));
    uncertainty.extend(order_reason(
        snapshot.mod_order,
        Reason::UnknownModOrder,
        Reason::ConflictingModOrder,
    ));
    let mut seen_non_master = false;
    let (mut full_count, mut light_count) = (0, 0);
    for (rank, plugin) in snapshot.plugins.iter().enumerate() {
        if plugin.activity == Activity::Inactive {
            continue;
        }
        let name = &plugin.file.path;
        let mut problems = BTreeSet::new();
        if plugin.activity != Activity::Active {
            problems.insert(Reason::UnknownActivity);
        }
        if model.plugins.get(name) != Some(&Some(rank)) {
            problems.insert(Reason::AmbiguousName);
        }
        if !model.effective_file(&plugin.file) {
            problems.insert(Reason::UnknownProvider);
        }
        match plugin_format(snapshot.game, plugin) {
            Ok((_, master, light)) => {
                if master && seen_non_master {
                    problems.insert(Reason::UnsupportedMasterPartition);
                }
                seen_non_master |= !master;
                if light {
                    light_count += 1;
                } else {
                    full_count += 1;
                }
            }
            Err(reason) => {
                problems.insert(reason);
            }
        }
        let mut masters = BTreeSet::new();
        for master in &plugin.masters {
            let problem = if !masters.insert(master.to_ascii_lowercase()) {
                problems.insert(Reason::AmbiguousName);
                Some(RequirementProblem::Unknown)
            } else {
                requirement(model, rank, master, &valid)
            };
            if let Some(problem) = problem {
                requirements.insert(RequirementIssue {
                    consumer: plugin.file.clone(),
                    required: master.clone(),
                    problem,
                });
                problems.insert(Reason::UnresolvedRequirements);
            }
        }
        let mut entries = BTreeMap::new();
        if problems.is_empty() {
            for record in &plugin.records {
                let Some(key) = record_key(snapshot, plugin, record, &valid, &model.plugins) else {
                    problems.insert(Reason::InvalidRecordIdentity);
                    break;
                };
                // Overrides must refer to an actual origin occurrence with the
                // same signature. Validate the entire plugin before admitting it.
                if (key.origin != *name
                    && !chains
                        .get(&key)
                        .and_then(|chain| chain.first())
                        .is_some_and(|first| {
                            first.plugin.path == key.origin
                                && first.record.signature == record.signature
                        }))
                    || entries.insert(key, record).is_some()
                {
                    problems.insert(Reason::InvalidRecordIdentity);
                    break;
                }
            }
        }
        if problems.is_empty() {
            valid.insert(rank);
            for (key, record) in entries {
                chains.entry(key).or_default().push(RecordOccurrence {
                    plugin: plugin.file.clone(),
                    record: record.clone(),
                });
            }
        } else {
            uncertainty.extend(problems.iter().copied());
            for reason in problems {
                model.exception(name, reason);
            }
        }
    }
    if full_count > 254 || light_count > 4096 {
        uncertainty.insert(Reason::UnsupportedSlotCapacity);
        model.exception("plugin order", Reason::UnsupportedSlotCapacity);
    }
    // A listed file with unknown activation may edit any identity. Do not
    // upgrade known chains to definitive predictions in that case.
    for path in model
        .files
        .keys()
        .filter(|path| plugin_name(path) && !model.plugins.contains_key(*path))
    {
        uncertainty.insert(Reason::UnknownActivity);
        model.exceptions.insert(Exception {
            subject: path.clone(),
            reason: Reason::UnknownActivity,
        });
    }
    if let Some(reason) = order_reason(
        snapshot.plugin_order,
        Reason::UnknownPluginOrder,
        Reason::ConflictingPluginOrder,
    ) {
        model.exception("plugin order", reason);
    }
    let overlaps = chains
        .into_iter()
        .filter(|(_, chain)| chain.len() > 1)
        .map(|(key, occurrences)| {
            let mut reasons = uncertainty.clone();
            let candidate = if snapshot.plugin_order == OrderEvidence::Observed {
                reasons.insert(Reason::ObservedPluginOrder);
                occurrences
                    .last()
                    .map(|occurrence| occurrence.plugin.clone())
            } else {
                None
            };
            let confidence = if uncertainty.is_empty() {
                Confidence::Observed
            } else {
                reasons.insert(Reason::IncompleteRecordEvidence);
                Confidence::Uncertain
            };
            RecordOverlap {
                key,
                occurrences,
                prediction: Prediction {
                    candidate,
                    confidence,
                    reasons,
                },
            }
        })
        .collect();
    (requirements.into_iter().collect(), overlaps)
}

fn archive_matches_plugin(game: Game, archive: &str, plugin: &str) -> bool {
    let Some((stem, _)) = plugin.rsplit_once('.') else {
        return false;
    };
    let Some(suffix) = archive.strip_prefix(stem) else {
        return false;
    };
    match game {
        Game::SkyrimSe => matches!(suffix, ".bsa" | " - textures.bsa"),
        Game::Fallout4 => matches!(suffix, " - main.ba2" | " - textures.ba2"),
    }
}

fn mount_problem(model: &Model<'_>, archive: &Archive) -> Option<Reason> {
    let path = &archive.file.path;
    let suffix = match model.snapshot.game {
        Game::SkyrimSe => ".bsa",
        Game::Fallout4 => ".ba2",
    };
    if path.contains('/') || !path.ends_with(suffix) {
        return Some(Reason::UnsupportedArchive);
    }
    if !model.effective_file(&archive.file) {
        return Some(Reason::UnknownProvider);
    }
    match &archive.mount {
        ArchiveMount::Ini => None,
        ArchiveMount::Inactive => Some(Reason::InactiveArchive),
        ArchiveMount::Unknown => Some(Reason::UnknownArchiveMount),
        ArchiveMount::AmbiguousName => Some(Reason::AmbiguousName),
        ArchiveMount::Plugin(name) => {
            if !archive_matches_plugin(model.snapshot.game, path, name) {
                return Some(Reason::AmbiguousName);
            }
            let matches = model
                .snapshot
                .plugins
                .iter()
                .filter(|plugin| {
                    plugin.activity != Activity::Inactive
                        && archive_matches_plugin(model.snapshot.game, path, &plugin.file.path)
                })
                .count();
            if matches > 1 {
                return Some(Reason::AmbiguousName);
            }
            let Some(Some(rank)) = model.plugins.get(name) else {
                return Some(Reason::UnknownArchiveMount);
            };
            let plugin = &model.snapshot.plugins[*rank];
            match plugin.activity {
                Activity::Inactive => Some(Reason::InactiveArchive),
                Activity::Unknown => Some(Reason::UnknownArchiveMount),
                Activity::Active
                    if model.snapshot.plugin_order == OrderEvidence::Observed
                        && model.effective_file(&plugin.file)
                        && !model.exceptions.iter().any(|issue| issue.subject == *name) =>
                {
                    None
                }
                Activity::Active => Some(Reason::UnknownArchiveMount),
            }
        }
    }
}

fn loose_rule(snapshot: &Snapshot) -> Result<Reason, Reason> {
    match snapshot.ini {
        IniEvidence::VerifiedDefault if snapshot.game == Game::SkyrimSe => {
            Ok(Reason::SkyrimDefaultLooseOverrides)
        }
        IniEvidence::VerifiedDefault => Err(Reason::UnsupportedDefaultPolicy),
        IniEvidence::LooseOverridesEnabled => Ok(Reason::ObservedLooseOverrides),
        IniEvidence::OtherConfiguration => Err(Reason::OtherIniConfiguration),
        IniEvidence::Unknown => Err(Reason::UnknownIni),
        IniEvidence::Ambiguous => Err(Reason::AmbiguousIni),
    }
}

pub(super) fn archives(model: &mut Model<'_>) -> Vec<FileOverlap> {
    let snapshot = model.snapshot;
    let mut members: BTreeMap<String, BTreeSet<FileProvider>> = BTreeMap::new();
    let mut mount_problems = BTreeMap::new();
    let mut coverage = BTreeSet::new();
    for archive in &snapshot.archives {
        if model.activity(&archive.file) == Activity::Inactive {
            continue;
        }
        let problem = mount_problem(model, archive);
        if mount_problems
            .insert(archive.file.clone(), problem)
            .is_some()
        {
            mount_problems.insert(archive.file.clone(), Some(Reason::AmbiguousName));
            model.exception(&archive.file.path, Reason::AmbiguousName);
        }
        if let Some(reason) = problem {
            model.exception(&archive.file.path, reason);
        }
        match &archive.index {
            ArchiveIndex::Names(names) => {
                let mut seen = BTreeSet::new();
                for path in names {
                    let normalized = comparison_path(path);
                    if !normalized_path(path) || !seen.insert(normalized.clone()) {
                        model.exception(path, Reason::AmbiguousName);
                        mount_problems.insert(archive.file.clone(), Some(Reason::AmbiguousName));
                        coverage.insert(Reason::AmbiguousName);
                    }
                    members
                        .entry(normalized)
                        .or_default()
                        .insert(archive.file.clone());
                }
            }
            ArchiveIndex::Unknown | ArchiveIndex::Unsupported => {
                let reason = if archive.index == ArchiveIndex::Unsupported {
                    Reason::UnsupportedArchive
                } else {
                    Reason::UnknownArchiveIndex
                };
                coverage.insert(reason);
                model.exception(&archive.file.path, reason);
            }
        }
    }
    // An archive file without a corresponding index is an explicit coverage gap.
    for (path, providers) in &model.files {
        if path.ends_with(".bsa") || path.ends_with(".ba2") {
            for provider in providers {
                if !mount_problems.contains_key(provider) {
                    coverage.insert(Reason::UnknownArchiveIndex);
                    model.exceptions.insert(Exception {
                        subject: path.clone(),
                        reason: Reason::UnknownArchiveIndex,
                    });
                }
            }
        }
    }
    let mut archive_ranks = BTreeMap::new();
    for (rank, archive) in snapshot.ordered_archives.iter().enumerate() {
        if archive_ranks.insert(archive, rank).is_some() {
            coverage.insert(Reason::ConflictingArchiveOrder);
        }
        // An ordered container with no inventory can cover any resource path.
        if !mount_problems.contains_key(archive) {
            coverage.insert(Reason::UnknownArchiveIndex);
            model.exception(&archive.path, Reason::UnknownArchiveIndex);
        } else if !model
            .files
            .get(&archive.path)
            .is_some_and(|providers| providers.contains(archive))
        {
            coverage.insert(Reason::UnknownProvider);
            model.exception(&archive.path, Reason::UnknownProvider);
        }
    }
    if let Some(reason) = order_reason(
        snapshot.archive_order,
        Reason::UnknownArchiveOrder,
        Reason::ConflictingArchiveOrder,
    ) {
        model.exception("archive order", reason);
    }
    if coverage.contains(&Reason::ConflictingArchiveOrder) {
        model.exception("archive order", Reason::ConflictingArchiveOrder);
    }
    members
        .into_iter()
        .filter_map(|(path, archives)| {
            let loose = model.files.get(&path);
            if archives.len() == 1 && loose.is_none() {
                return None;
            }
            let mut providers: Vec<_> = archives
                .iter()
                .cloned()
                .map(ResourceProvider::Archive)
                .collect();
            let mut reasons = coverage.clone();
            reasons.extend(
                archives
                    .iter()
                    .filter_map(|archive| mount_problems[archive]),
            );
            reasons.extend(order_reason(
                snapshot.archive_order,
                Reason::UnknownArchiveOrder,
                Reason::ConflictingArchiveOrder,
            ));
            reasons.extend(order_reason(
                snapshot.plugin_order,
                Reason::UnknownPluginOrder,
                Reason::ConflictingPluginOrder,
            ));
            reasons.extend(order_reason(
                snapshot.mod_order,
                Reason::UnknownModOrder,
                Reason::ConflictingModOrder,
            ));
            if archives
                .iter()
                .any(|archive| !archive_ranks.contains_key(archive))
            {
                reasons.insert(Reason::UnknownArchiveOrder);
            }
            let mut confidence = Confidence::Observed;
            let mut candidate = None;
            if let Some(loose) = loose {
                providers.extend(loose.iter().cloned().map(ResourceProvider::Loose));
                let prediction = model.loose_prediction(&path, loose);
                match loose_rule(snapshot) {
                    Ok(reason)
                        if reasons.is_empty() && prediction.confidence == Confidence::Observed =>
                    {
                        candidate = prediction.candidate;
                        reasons.extend(prediction.reasons);
                        reasons.insert(reason);
                        confidence = if reason == Reason::SkyrimDefaultLooseOverrides {
                            Confidence::DefaultPolicy
                        } else {
                            Confidence::Observed
                        };
                    }
                    Ok(_) => {
                        reasons.extend(prediction.reasons);
                    }
                    Err(reason) => {
                        reasons.insert(reason);
                        reasons.extend(prediction.reasons);
                    }
                }
            } else if reasons.is_empty() {
                candidate = archives
                    .iter()
                    .max_by_key(|archive| archive_ranks[archive])
                    .cloned()
                    .map(ResourceProvider::Archive);
                reasons.insert(Reason::ObservedArchiveOrder);
            }
            if candidate.is_none() {
                confidence = Confidence::Uncertain;
            }
            Some(FileOverlap {
                path,
                providers,
                prediction: Prediction {
                    candidate,
                    confidence,
                    reasons,
                },
            })
        })
        .collect()
}
