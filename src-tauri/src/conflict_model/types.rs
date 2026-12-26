//! Owned input and output types for the synthetic conflict model.

use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Game {
    SkyrimSe,
    Fallout4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Active,
    Inactive,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderEvidence {
    Observed,
    Unknown,
    Conflicting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IniEvidence {
    /// The relevant effective settings are positively known to equal defaults.
    VerifiedDefault,
    /// Both effective loose-loading settings are positively known to enable
    /// loose overrides (including an empty resource data directory list).
    LooseOverridesEnabled,
    OtherConfiguration,
    Unknown,
    Ambiguous,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mod {
    pub id: String,
    pub activity: Activity,
}

/// Data-relative, ASCII names normalized to lowercase and forward slashes.
/// Mod IDs are opaque and case-sensitive.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileProvider {
    pub mod_id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveMount {
    /// Known mounted through an active associated plugin or explicit INI entry.
    Plugin(String),
    Ini,
    Inactive,
    Unknown,
    AmbiguousName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveIndex {
    Names(Vec<String>),
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    pub file: FileProvider,
    pub mount: ArchiveMount,
    pub index: ArchiveIndex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderVersion {
    Skyrim170,
    Skyrim171,
    Fallout100,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginFormat {
    /// Explicit header flags in the supported file-local ordinal layout.
    Supported {
        version: HeaderVersion,
        master: bool,
        light: bool,
    },
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub local_form_id: u32,
    pub signature: [u8; 4],
    pub flags: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    pub file: FileProvider,
    pub activity: Activity,
    pub format: PluginFormat,
    /// Ordered, normalized master names, including unused requirements.
    pub masters: Vec<String>,
    pub records: Vec<Record>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Inventory completeness is scoped to the supplied synthetic profile. Unknown
/// activation, order, mount and format evidence must be explicit.
pub struct Snapshot {
    pub game: Game,
    pub profile: String,
    /// MO2 highest priority first. Includes inactive entries.
    pub mods: Vec<Mod>,
    pub mod_order: OrderEvidence,
    /// Early to late, including inactive entries. Each active entry identifies
    /// the effective file provider, established separately by the reader.
    pub plugins: Vec<Plugin>,
    pub plugin_order: OrderEvidence,
    pub files: Vec<FileProvider>,
    pub archives: Vec<Archive>,
    /// Evidence of effective mounted archive order, early to late, independent
    /// of plugin order. Each entry needs corresponding file and archive evidence.
    pub archive_order: OrderEvidence,
    pub ordered_archives: Vec<FileProvider>,
    pub ini: IniEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    ObservedModPriority,
    ObservedPluginOrder,
    ObservedArchiveOrder,
    ObservedLooseOverrides,
    SkyrimDefaultLooseOverrides,
    UnknownModOrder,
    UnknownPluginOrder,
    UnknownArchiveOrder,
    ConflictingModOrder,
    ConflictingPluginOrder,
    ConflictingArchiveOrder,
    UnknownActivity,
    UnknownProvider,
    AmbiguousName,
    InactiveArchive,
    UnknownArchiveMount,
    UnsupportedArchive,
    UnknownArchiveIndex,
    UnknownIni,
    AmbiguousIni,
    OtherIniConfiguration,
    UnsupportedDefaultPolicy,
    UnsupportedPlugin,
    UnknownPluginFormat,
    UnsupportedMasterPartition,
    UnsupportedSlotCapacity,
    UnresolvedRequirements,
    InvalidRecordIdentity,
    IncompleteRecordEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    /// Prediction based on observed input facts, within the synthetic snapshot.
    Observed,
    DefaultPolicy,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prediction<T> {
    /// A best candidate when the supplied order can support one.
    pub candidate: Option<T>,
    pub confidence: Confidence,
    pub reasons: BTreeSet<Reason>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResourceProvider {
    Loose(FileProvider),
    Archive(FileProvider),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileOverlap {
    pub path: String,
    pub providers: Vec<ResourceProvider>,
    pub prediction: Prediction<ResourceProvider>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RequirementProblem {
    Missing,
    Inactive,
    Unknown,
    LoadsTooLate,
    Unusable,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RequirementIssue {
    pub consumer: FileProvider,
    pub required: String,
    pub problem: RequirementProblem,
}

/// The origin plugin name and full unmasked object ID are the identity.
/// Light IDs use the same key space, bounded by the origin's explicit flags.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RecordKey {
    pub origin: String,
    pub object_id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordOccurrence {
    pub plugin: FileProvider,
    pub record: Record,
}

/// Occurrence overlap only. The model never inspects record fields or payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordOverlap {
    pub key: RecordKey,
    pub occurrences: Vec<RecordOccurrence>,
    pub prediction: Prediction<FileProvider>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Exception {
    pub subject: String,
    pub reason: Reason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub game: Game,
    pub profile: String,
    pub requirements: Vec<RequirementIssue>,
    pub loose_overlaps: Vec<FileOverlap>,
    /// Includes indexed archive members, independently of loose-file overlaps.
    pub archive_overlaps: Vec<FileOverlap>,
    pub record_overlaps: Vec<RecordOverlap>,
    pub exceptions: BTreeSet<Exception>,
}
