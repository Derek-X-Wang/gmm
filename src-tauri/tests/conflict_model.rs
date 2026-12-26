#[path = "../src/conflict_model/mod.rs"]
mod conflict_model;

use conflict_model::*;

fn file(mod_id: &str, path: &str) -> FileProvider {
    FileProvider {
        mod_id: mod_id.into(),
        path: path.into(),
    }
}

fn version(game: Game) -> HeaderVersion {
    match game {
        Game::SkyrimSe => HeaderVersion::Skyrim171,
        Game::Fallout4 => HeaderVersion::Fallout100,
    }
}

fn plugin(
    game: Game,
    mod_id: &str,
    name: &str,
    master: bool,
    light: bool,
    masters: &[&str],
    ids: &[u32],
) -> Plugin {
    Plugin {
        file: file(mod_id, name),
        activity: Activity::Active,
        format: PluginFormat::Supported {
            version: version(game),
            master,
            light,
        },
        masters: masters.iter().map(|name| (*name).into()).collect(),
        records: ids
            .iter()
            .map(|id| Record {
                local_form_id: *id,
                signature: *b"GLOB",
                flags: 0,
            })
            .collect(),
    }
}

const RESOURCE: &str = "textures/example.dds";
const GAMES: [Game; 2] = [Game::SkyrimSe, Game::Fallout4];

fn snapshot(game: Game) -> Snapshot {
    let plugins = vec![
        plugin(
            game,
            "base",
            "origin.esm",
            true,
            false,
            &[],
            &[0x800, 0x1234],
        ),
        plugin(game, "base", "extra.esm", true, false, &[], &[0x800]),
        plugin(
            game,
            "one",
            "one.esp",
            false,
            false,
            &["origin.esm"],
            &[0x800, 0x01000800],
        ),
        plugin(
            game,
            "two",
            "two.esp",
            false,
            false,
            &["extra.esm", "origin.esm"],
            &[0x01000800, 0x02000800],
        ),
    ];
    let files = plugins
        .iter()
        .map(|plugin| plugin.file.clone())
        .chain([file("one", RESOURCE), file("two", RESOURCE)])
        .collect();
    Snapshot {
        game,
        profile: "example".into(),
        mods: ["two", "one", "base"]
            .into_iter()
            .map(|id| Mod {
                id: id.into(),
                activity: Activity::Active,
            })
            .collect(),
        mod_order: OrderEvidence::Observed,
        plugins,
        plugin_order: OrderEvidence::Observed,
        files,
        archives: vec![],
        archive_order: OrderEvidence::Observed,
        ordered_archives: vec![],
        ini: IniEvidence::VerifiedDefault,
    }
}

fn assert_file_winner(report: &Report, provider: &str) {
    assert_eq!(report.loose_overlaps.len(), 1);
    let overlap = &report.loose_overlaps[0];
    assert_eq!(overlap.path, RESOURCE);
    assert_eq!(
        overlap.prediction.candidate,
        Some(ResourceProvider::Loose(file(provider, RESOURCE)))
    );
    assert_eq!(overlap.prediction.confidence, Confidence::Observed);
    assert_eq!(
        overlap.prediction.reasons,
        [Reason::ObservedModPriority].into()
    );
}

fn assert_record_winner(report: &Report, name: &str, mod_id: &str) {
    assert_eq!(report.record_overlaps.len(), 1);
    let overlap = &report.record_overlaps[0];
    assert_eq!(
        overlap.key,
        RecordKey {
            origin: "origin.esm".into(),
            object_id: 0x800
        }
    );
    assert_eq!(overlap.occurrences.len(), 3);
    assert_eq!(overlap.prediction.candidate, Some(file(mod_id, name)));
    assert_eq!(overlap.prediction.confidence, Confidence::Observed);
    assert_eq!(
        overlap.prediction.reasons,
        [Reason::ObservedPluginOrder].into()
    );
}

#[test]
fn independent_priorities_and_distinct_record_identities() {
    for game in GAMES {
        let original = snapshot(game);
        for reverse_mods in [false, true] {
            for reverse_plugins in [false, true] {
                let mut input = original.clone();
                if reverse_mods {
                    input.mods.swap(0, 1);
                }
                if reverse_plugins {
                    input.plugins.swap(2, 3);
                }
                let report = evaluate(input);
                assert!(report.requirements.is_empty());
                assert!(report.exceptions.is_empty());
                assert_eq!(report.game, game);
                assert_eq!(report.profile, "example");
                assert_file_winner(&report, if reverse_mods { "one" } else { "two" });
                let (name, id) = if reverse_plugins {
                    ("one.esp", "one")
                } else {
                    ("two.esp", "two")
                };
                assert_record_winner(&report, name, id);
                let occurrences = &report.record_overlaps[0].occurrences;
                assert_eq!(
                    occurrences
                        .iter()
                        .find(|item| item.plugin.path == "two.esp")
                        .unwrap()
                        .record
                        .local_form_id,
                    0x01000800
                );
            }
        }
    }
}

#[test]
fn requirement_failures_are_separate_and_block_record_predictions() {
    for game in GAMES {
        for (master, activity, problem) in [
            ("missing.esm", Activity::Active, RequirementProblem::Missing),
            (
                "extra.esm",
                Activity::Inactive,
                RequirementProblem::Inactive,
            ),
            ("extra.esm", Activity::Unknown, RequirementProblem::Unknown),
            (
                "two.esp",
                Activity::Active,
                RequirementProblem::LoadsTooLate,
            ),
        ] {
            let mut input = snapshot(game);
            input.plugins[1].activity = activity;
            // An unused master is still a prerequisite.
            input.plugins[2].masters.push(master.into());
            input.plugins[2].records.truncate(1);
            let report = evaluate(input);
            assert!(
                report.requirements.contains(&RequirementIssue {
                    consumer: file("one", "one.esp"),
                    required: master.into(),
                    problem
                }),
                "{report:?}"
            );
            assert_file_winner(&report, "two");
            for overlap in &report.record_overlaps {
                assert_eq!(overlap.prediction.confidence, Confidence::Uncertain);
                assert!(!overlap
                    .occurrences
                    .iter()
                    .any(|item| item.plugin.path == "one.esp"));
            }
        }
    }
}

#[test]
fn disabled_mod_and_shadowed_plugin_provider_are_not_used() {
    let mut input = snapshot(Game::SkyrimSe);
    input.mods[1].activity = Activity::Inactive;
    let report = evaluate(input.clone());
    assert!(report.loose_overlaps.is_empty());
    assert_eq!(report.record_overlaps[0].occurrences.len(), 2);
    assert_eq!(
        report.record_overlaps[0].prediction.confidence,
        Confidence::Uncertain
    );
    input.mods[1].activity = Activity::Active;
    input.files.push(file("two", "one.esp"));
    let report = evaluate(input);
    assert_eq!(report.record_overlaps[0].occurrences.len(), 2);
    assert!(report.exceptions.contains(&Exception {
        subject: "one.esp".into(),
        reason: Reason::UnknownProvider
    }));
}

#[test]
fn conflicting_plugin_order_preserves_identity_overlap_without_winner() {
    let mut input = snapshot(Game::SkyrimSe);
    input.plugin_order = OrderEvidence::Conflicting;
    let report = evaluate(input);
    assert_file_winner(&report, "two");
    assert_eq!(report.record_overlaps.len(), 1);
    let prediction = &report.record_overlaps[0].prediction;
    assert_eq!(prediction.candidate, None);
    assert_eq!(prediction.confidence, Confidence::Uncertain);
    assert!(prediction.reasons.contains(&Reason::ConflictingPluginOrder));
}

#[test]
fn unknown_mod_order_does_not_erase_unique_plugin_provenance() {
    let mut input = snapshot(Game::SkyrimSe);
    input.mod_order = OrderEvidence::Unknown;
    let report = evaluate(input);
    assert_eq!(report.loose_overlaps[0].prediction.candidate, None);
    assert_eq!(
        report.record_overlaps[0].prediction.confidence,
        Confidence::Uncertain
    );
    assert_eq!(
        report.record_overlaps[0].prediction.candidate,
        Some(file("two", "two.esp"))
    );
}

fn light_snapshot(game: Game) -> Snapshot {
    let mut input = snapshot(game);
    let light = plugin(
        game,
        "base",
        "light.esl",
        true,
        true,
        &["origin.esm"],
        &[0x01000001, 0x01000800, 0x1234],
    );
    let editor = plugin(
        game,
        "one",
        "light-edit.esp",
        false,
        true,
        &["light.esl", "origin.esm"],
        &[1, 0x800, 0x01001234, 0x02000800],
    );
    input
        .files
        .extend([light.file.clone(), editor.file.clone()]);
    input.plugins.insert(2, light);
    input.plugins.push(editor);
    input
}

#[test]
fn explicit_light_flags_keep_canonical_origin_and_do_not_mask_object_id() {
    for game in GAMES {
        let input = light_snapshot(game);
        let report = evaluate(input.clone());
        assert!(report.exceptions.is_empty(), "{report:?}");
        let keys: Vec<_> = report
            .record_overlaps
            .iter()
            .map(|overlap| (&*overlap.key.origin, overlap.key.object_id))
            .collect();
        assert_eq!(
            keys,
            [
                ("light.esl", 1),
                ("light.esl", 0x800),
                ("origin.esm", 0x800),
                ("origin.esm", 0x1234)
            ]
        );
        assert_eq!(
            report.record_overlaps[1].prediction.candidate,
            Some(file("one", "light-edit.esp"))
        );
        assert_eq!(report.record_overlaps[3].occurrences.len(), 3);
        for id in [0x1800, 0, 0xfe000800, 0xff000800, 0x03000800] {
            let mut bad = input.clone();
            bad.plugins.last_mut().unwrap().records.push(Record {
                local_form_id: id,
                signature: *b"GLOB",
                flags: 0,
            });
            let report = evaluate(bad);
            assert!(report.exceptions.contains(&Exception {
                subject: "light-edit.esp".into(),
                reason: Reason::InvalidRecordIdentity
            }));
            assert!(report
                .record_overlaps
                .iter()
                .all(
                    |overlap| overlap.prediction.confidence == Confidence::Uncertain
                        && !overlap
                            .occurrences
                            .iter()
                            .any(|entry| entry.plugin.path == "light-edit.esp")
                ));
        }
        // A bad light-origin record must itself be rejected, even when every
        // referencing editor is otherwise structurally valid.
        let mut too_large = input.clone();
        too_large.plugins[2].records.push(Record {
            local_form_id: 0x01001800,
            signature: *b"GLOB",
            flags: 0,
        });
        too_large.plugins.last_mut().unwrap().records.push(Record {
            local_form_id: 0x1800,
            signature: *b"GLOB",
            flags: 0,
        });
        let report = evaluate(too_large);
        assert!(report.exceptions.contains(&Exception {
            subject: "light.esl".into(),
            reason: Reason::InvalidRecordIdentity,
        }));
        assert!(report
            .record_overlaps
            .iter()
            .all(|overlap| overlap.key.object_id != 0x1800));
    }
}

#[test]
fn unsupported_or_unknown_formats_and_legacy_light_ranges_are_explicit() {
    let input = light_snapshot(Game::SkyrimSe);
    for (format, reason) in [
        (
            PluginFormat::Supported {
                version: HeaderVersion::Skyrim171,
                master: true,
                light: false,
            },
            Reason::UnsupportedPlugin,
        ),
        (
            PluginFormat::Supported {
                version: HeaderVersion::Skyrim170,
                master: true,
                light: true,
            },
            Reason::InvalidRecordIdentity,
        ),
        (PluginFormat::Unsupported, Reason::UnsupportedPlugin),
        (PluginFormat::Unknown, Reason::UnknownPluginFormat),
    ] {
        let mut bad = input.clone();
        bad.plugins[2].format = format;
        let report = evaluate(bad);
        assert!(report.exceptions.contains(&Exception {
            subject: "light.esl".into(),
            reason
        }));
        assert!(report
            .record_overlaps
            .iter()
            .all(|overlap| overlap.prediction.confidence == Confidence::Uncertain));
    }
    let mut legacy = input;
    legacy.plugins[2].format = PluginFormat::Supported {
        version: HeaderVersion::Skyrim170,
        master: true,
        light: true,
    };
    legacy.plugins[2].records.remove(0);
    legacy.plugins.last_mut().unwrap().records.remove(0);
    let report = evaluate(legacy);
    assert!(report.exceptions.is_empty());
    assert!(report
        .record_overlaps
        .iter()
        .any(|overlap| overlap.key.origin == "light.esl" && overlap.key.object_id == 0x800));
}

fn with_archive(game: Game) -> Snapshot {
    let mut input = snapshot(game);
    let name = match game {
        Game::SkyrimSe => "two.bsa",
        Game::Fallout4 => "two - main.ba2",
    };
    let archive = file("two", name);
    input.files.push(archive.clone());
    input.ordered_archives.push(archive.clone());
    input.archives.push(Archive {
        file: archive,
        mount: ArchiveMount::Plugin("two.esp".into()),
        index: ArchiveIndex::Names(vec![RESOURCE.into()]),
    });
    input
}

#[test]
fn mixed_archive_prediction_requires_positive_game_specific_conditions() {
    for game in GAMES {
        let mut input = with_archive(game);
        let default = evaluate(input.clone());
        let prediction = &default.archive_overlaps[0].prediction;
        if game == Game::SkyrimSe {
            assert_eq!(
                prediction.candidate,
                Some(ResourceProvider::Loose(file("two", RESOURCE)))
            );
            assert_eq!(prediction.confidence, Confidence::DefaultPolicy);
            assert!(prediction
                .reasons
                .contains(&Reason::SkyrimDefaultLooseOverrides));
        } else {
            assert_eq!(prediction.candidate, None);
            assert!(prediction
                .reasons
                .contains(&Reason::UnsupportedDefaultPolicy));
        }
        input.ini = IniEvidence::LooseOverridesEnabled;
        let observed = evaluate(input.clone());
        assert_eq!(
            observed.archive_overlaps[0].prediction.confidence,
            Confidence::Observed
        );
        assert!(observed.archive_overlaps[0]
            .prediction
            .reasons
            .contains(&Reason::ObservedLooseOverrides));
        input.mods.swap(0, 1);
        let reversed = evaluate(input.clone());
        assert_eq!(
            reversed.archive_overlaps[0].prediction.candidate,
            Some(ResourceProvider::Loose(file("one", RESOURCE)))
        );
        for (ini, reason) in [
            (IniEvidence::Unknown, Reason::UnknownIni),
            (IniEvidence::Ambiguous, Reason::AmbiguousIni),
            (
                IniEvidence::OtherConfiguration,
                Reason::OtherIniConfiguration,
            ),
        ] {
            input.ini = ini;
            let report = evaluate(input.clone());
            let prediction = &report.archive_overlaps[0].prediction;
            assert_eq!(prediction.candidate, None);
            assert_eq!(prediction.confidence, Confidence::Uncertain);
            assert!(prediction.reasons.contains(&reason));
            assert_file_winner(&report, "one");
        }
    }
}

#[test]
fn ambiguous_or_inactive_archive_and_conflicting_order_cannot_win() {
    let original = with_archive(Game::SkyrimSe);
    for (mount, reason) in [
        (ArchiveMount::Inactive, Reason::InactiveArchive),
        (ArchiveMount::Unknown, Reason::UnknownArchiveMount),
        (ArchiveMount::AmbiguousName, Reason::AmbiguousName),
        (
            ArchiveMount::Plugin("one.esp".into()),
            Reason::AmbiguousName,
        ),
    ] {
        let mut input = original.clone();
        input.archives[0].mount = mount;
        let report = evaluate(input);
        let prediction = &report.archive_overlaps[0].prediction;
        assert_eq!(prediction.confidence, Confidence::Uncertain);
        assert_eq!(prediction.candidate, None);
        assert!(prediction.reasons.contains(&reason));
    }
    let mut inactive = original.clone();
    inactive.plugins[3].activity = Activity::Inactive;
    let report = evaluate(inactive);
    assert!(report.archive_overlaps[0]
        .prediction
        .reasons
        .contains(&Reason::InactiveArchive));
    for order in [OrderEvidence::Unknown, OrderEvidence::Conflicting] {
        let mut input = original.clone();
        input.archive_order = order;
        let report = evaluate(input);
        assert_eq!(report.archive_overlaps[0].prediction.candidate, None);
    }
    let mut inconsistent = original;
    inconsistent.ordered_archives.clear();
    let report = evaluate(inconsistent);
    assert!(report.archive_overlaps[0]
        .prediction
        .reasons
        .contains(&Reason::UnknownArchiveOrder));
}

#[test]
fn archive_order_is_independent_of_mod_and_plugin_order() {
    let mut input = with_archive(Game::SkyrimSe);
    input.files.retain(|file| file.path != RESOURCE);
    let other = file("one", "extra.bsa");
    input.files.push(other.clone());
    // Explicit INI registration supplies positive mount evidence independent of naming.
    input.archives.push(Archive {
        file: other.clone(),
        mount: ArchiveMount::Ini,
        index: ArchiveIndex::Names(vec![RESOURCE.into()]),
    });
    input.ordered_archives.push(other.clone());
    let report = evaluate(input.clone());
    assert_eq!(
        report.archive_overlaps[0].prediction.candidate,
        Some(ResourceProvider::Archive(other))
    );
    input.ordered_archives.reverse();
    let report = evaluate(input.clone());
    assert_eq!(
        report.archive_overlaps[0].prediction.candidate,
        Some(ResourceProvider::Archive(input.archives[0].file.clone()))
    );
    input.archives[1].index = ArchiveIndex::Unsupported;
    let report = evaluate(input.clone());
    assert!(report.exceptions.contains(&Exception {
        subject: "extra.bsa".into(),
        reason: Reason::UnsupportedArchive
    }));
    input.archives[1].index = ArchiveIndex::Unknown;
    let report = evaluate(input);
    assert!(report.exceptions.contains(&Exception {
        subject: "extra.bsa".into(),
        reason: Reason::UnknownArchiveIndex
    }));
    assert_record_winner(&report, "two.esp", "two");
}

#[test]
fn name_collisions_and_unsupported_inputs_are_reported_deterministically() {
    let mut input = with_archive(Game::SkyrimSe);
    input.files.push(file("one", "Textures/example.dds"));
    input.archives[0].index =
        ArchiveIndex::Names(vec![RESOURCE.into(), RESOURCE.to_ascii_uppercase()]);
    input.plugins.push(plugin(
        Game::SkyrimSe,
        "one",
        "ORIGIN.ESM",
        true,
        false,
        &[],
        &[0x800],
    ));
    let report = evaluate(input.clone());
    assert_eq!(report.loose_overlaps[0].prediction.candidate, None);
    assert_eq!(report.archive_overlaps[0].prediction.candidate, None);
    assert!(report.requirements.iter().any(
        |issue| issue.required == "origin.esm" && issue.problem == RequirementProblem::Unknown
    ));
    input.files.reverse();
    if let ArchiveIndex::Names(names) = &mut input.archives[0].index {
        names.reverse();
    }
    assert_eq!(report, evaluate(input));
}

#[test]
fn ordered_archive_missing_from_inventory_leaves_archive_prediction_unknown() {
    let mut input = with_archive(Game::SkyrimSe);
    input.ini = IniEvidence::LooseOverridesEnabled;
    let absent = file("one", "absent.bsa");
    input.ordered_archives.push(absent.clone());
    let report = evaluate(input.clone());
    assert_file_winner(&report, "two");
    assert_record_winner(&report, "two.esp", "two");
    let prediction = &report.archive_overlaps[0].prediction;
    assert_eq!(prediction.candidate, None);
    assert_eq!(prediction.confidence, Confidence::Uncertain);
    assert!(prediction.reasons.contains(&Reason::UnknownArchiveIndex));
    assert!(report.exceptions.contains(&Exception {
        subject: "absent.bsa".into(),
        reason: Reason::UnknownArchiveIndex,
    }));

    input.archives.push(Archive {
        file: absent,
        mount: ArchiveMount::Ini,
        index: ArchiveIndex::Names(vec!["textures/other.dds".into()]),
    });
    let report = evaluate(input);
    let prediction = &report.archive_overlaps[0].prediction;
    assert_eq!(prediction.candidate, None);
    assert_eq!(prediction.confidence, Confidence::Uncertain);
    assert!(prediction.reasons.contains(&Reason::UnknownProvider));
}

#[test]
fn nonnormalized_separator_aliases_leave_comparable_paths_uncertain() {
    let mut input = with_archive(Game::SkyrimSe);
    input.ini = IniEvidence::LooseOverridesEnabled;
    let alternate = RESOURCE.replace('/', "\\");
    let provider = input
        .files
        .iter_mut()
        .find(|provider| **provider == file("one", RESOURCE))
        .unwrap();
    provider.path = alternate.clone();
    let report = evaluate(input);
    assert_eq!(report.loose_overlaps.len(), 1, "{report:?}");
    assert_eq!(report.loose_overlaps[0].path, RESOURCE);
    assert_eq!(report.loose_overlaps[0].providers.len(), 2);
    for overlap in [&report.loose_overlaps[0], &report.archive_overlaps[0]] {
        assert_eq!(overlap.prediction.candidate, None);
        assert_eq!(overlap.prediction.confidence, Confidence::Uncertain);
        assert!(overlap.prediction.reasons.contains(&Reason::AmbiguousName));
    }

    let mut input = with_archive(Game::SkyrimSe);
    input.ini = IniEvidence::LooseOverridesEnabled;
    input.archives[0].index = ArchiveIndex::Names(vec![alternate]);
    let report = evaluate(input);
    assert_file_winner(&report, "two");
    assert_eq!(report.archive_overlaps.len(), 1);
    assert_eq!(report.archive_overlaps[0].path, RESOURCE);
    let prediction = &report.archive_overlaps[0].prediction;
    assert_eq!(prediction.candidate, None);
    assert_eq!(prediction.confidence, Confidence::Uncertain);
    assert!(prediction.reasons.contains(&Reason::AmbiguousName));
}
