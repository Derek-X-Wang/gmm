//! Pure evaluation of a normalized, synthetic profile snapshot.
//!
//! The integration tests include this module directly. A reader can later supply
//! the owned input types without coupling this model to desktop startup.

mod predictions;

use std::collections::{BTreeMap, BTreeSet};

mod types;

pub use types::*;

fn order_reason(order: OrderEvidence, unknown: Reason, conflicting: Reason) -> Option<Reason> {
    match order {
        OrderEvidence::Observed => None,
        OrderEvidence::Unknown => Some(unknown),
        OrderEvidence::Conflicting => Some(conflicting),
    }
}

fn normalized_path(path: &str) -> bool {
    path.split('/').all(|part| {
        !part.is_empty()
            && part.is_ascii()
            && part == part.to_ascii_lowercase()
            && part.trim() == part
            && !part.ends_with('.')
            && !part.bytes().any(|c| c < 32 || b"\\:*?\"<>|".contains(&c))
    })
}

// Compare separator aliases so a malformed spelling cannot disappear from
// an overlap. The original spelling still has to pass normalized_path.
fn comparison_path(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

fn plugin_name(name: &str) -> bool {
    normalized_path(name)
        && !name.contains('/')
        && [".esp", ".esm", ".esl"]
            .iter()
            .any(|ext| name.ends_with(ext))
}

struct Model<'a> {
    snapshot: &'a Snapshot,
    // Duplicates are ambiguous even when the repeated entry agrees.
    mods: BTreeMap<&'a str, Option<(usize, Activity)>>,
    plugins: BTreeMap<String, Option<usize>>,
    files: BTreeMap<String, BTreeSet<FileProvider>>,
    ambiguous_paths: BTreeSet<String>,
    exceptions: BTreeSet<Exception>,
}

impl<'a> Model<'a> {
    fn new(snapshot: &'a Snapshot) -> Self {
        let mut model = Self {
            snapshot,
            mods: BTreeMap::new(),
            plugins: BTreeMap::new(),
            files: BTreeMap::new(),
            ambiguous_paths: BTreeSet::new(),
            exceptions: BTreeSet::new(),
        };
        for (rank, item) in snapshot.mods.iter().enumerate() {
            let entry = model
                .mods
                .entry(&item.id)
                .or_insert(Some((rank, item.activity)));
            if *entry != Some((rank, item.activity)) {
                *entry = None;
                model.exception(&item.id, Reason::AmbiguousName);
            }
            if item.activity == Activity::Unknown {
                model.exception(&item.id, Reason::UnknownActivity);
            }
        }
        for (rank, item) in snapshot.plugins.iter().enumerate() {
            let name = item.file.path.to_ascii_lowercase();
            let entry = model.plugins.entry(name).or_insert(Some(rank));
            if *entry != Some(rank) || !plugin_name(&item.file.path) {
                *entry = None;
                model.exception(&item.file.path, Reason::AmbiguousName);
            }
        }
        for file in &snapshot.files {
            let path = comparison_path(&file.path);
            if !normalized_path(&file.path) {
                model.exception(&file.path, Reason::AmbiguousName);
                model.ambiguous_paths.insert(path.clone());
            }
            if model.activity(file) == Activity::Unknown {
                model.exception(&file.path, Reason::UnknownActivity);
            }
            if model.activity(file) == Activity::Inactive {
                continue;
            }
            let providers = model.files.entry(path.clone()).or_default();
            if !providers.insert(file.clone()) {
                model.exception(&file.path, Reason::AmbiguousName);
                model.ambiguous_paths.insert(path);
            }
        }
        // A path that is both a file and an ancestor of another file cannot
        // be resolved by ordinary file priority.
        for path in model.files.keys() {
            for (index, _) in path.match_indices('/') {
                let ancestor = &path[..index];
                if model.files.contains_key(ancestor) {
                    for subject in [path.as_str(), ancestor] {
                        model.exceptions.insert(Exception {
                            subject: subject.into(),
                            reason: Reason::AmbiguousName,
                        });
                        model.ambiguous_paths.insert(subject.into());
                    }
                }
            }
        }
        if let Some(reason) = order_reason(
            snapshot.mod_order,
            Reason::UnknownModOrder,
            Reason::ConflictingModOrder,
        ) {
            model.exception("mod order", reason);
        }
        model
    }

    fn exception(&mut self, subject: &str, reason: Reason) {
        self.exceptions.insert(Exception {
            subject: subject.into(),
            reason,
        });
    }

    fn activity(&self, file: &FileProvider) -> Activity {
        self.mods
            .get(file.mod_id.as_str())
            .and_then(|entry| *entry)
            .map_or(Activity::Unknown, |(_, activity)| activity)
    }

    fn loose_prediction(
        &self,
        path: &str,
        providers: &BTreeSet<FileProvider>,
    ) -> Prediction<ResourceProvider> {
        let mut reasons = BTreeSet::new();
        if providers.len() > 1 {
            reasons.extend(order_reason(
                self.snapshot.mod_order,
                Reason::UnknownModOrder,
                Reason::ConflictingModOrder,
            ));
        }
        if self.ambiguous_paths.contains(path)
            || providers.iter().any(|file| !normalized_path(&file.path))
        {
            reasons.insert(Reason::AmbiguousName);
        }
        if providers
            .iter()
            .any(|file| self.activity(file) != Activity::Active)
        {
            reasons.insert(Reason::UnknownActivity);
        }
        let candidate = if reasons.is_empty() {
            providers
                .iter()
                .min_by_key(|file| self.mods[file.mod_id.as_str()].map(|(rank, _)| rank))
                .cloned()
                .map(ResourceProvider::Loose)
        } else {
            None
        };
        if candidate.is_some() {
            reasons.insert(Reason::ObservedModPriority);
        }
        Prediction {
            confidence: if candidate.is_some() {
                Confidence::Observed
            } else {
                Confidence::Uncertain
            },
            candidate,
            reasons,
        }
    }

    fn effective_file(&self, file: &FileProvider) -> bool {
        self.files.get(&file.path).is_some_and(|providers| {
            self.loose_prediction(&file.path, providers).candidate
                == Some(ResourceProvider::Loose(file.clone()))
        })
    }
}

pub fn evaluate(snapshot: Snapshot) -> Report {
    let mut model = Model::new(&snapshot);
    let loose_overlaps = model
        .files
        .iter()
        .filter(|(_, providers)| providers.len() > 1)
        .map(|(path, providers)| FileOverlap {
            path: path.clone(),
            providers: providers
                .iter()
                .cloned()
                .map(ResourceProvider::Loose)
                .collect(),
            prediction: model.loose_prediction(path, providers),
        })
        .collect();
    let (requirements, record_overlaps) = predictions::records(&mut model);
    let archive_overlaps = predictions::archives(&mut model);
    Report {
        game: snapshot.game,
        profile: snapshot.profile.clone(),
        requirements,
        loose_overlaps,
        archive_overlaps,
        record_overlaps,
        exceptions: model.exceptions,
    }
}
