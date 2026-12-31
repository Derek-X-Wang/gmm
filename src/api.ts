import { Channel } from "@tauri-apps/api/core";
import {
  CommandFailure,
  commandFailureFrom,
  invoke,
  type SurfaceFailureKind,
} from "./commandError";
export type { SurfaceFailureKind } from "./commandError";

/** Version of the running binary, supplied by Tauri's compiled package info. */
export function getAppVersion(): Promise<string> {
  return invoke<string>("get_app_version");
}

export type GameCode = "gimi" | "srmi" | "zzmi" | "wwmi" | "himi" | "efmi";

export type Source = "manual" | "local" | "gamebanana";

export interface ReinstallRecovery {
  reason: string;
  attemptedAt: string;
  attempts: number;
  libraryPath: string;
  stagedPath: string;
  quarantinePath: string;
  junctionWithdrawn: boolean;
  junctionWithdrawalError: string | null;
}

export interface EnabledTransitionRecovery {
  intendedEnabled: boolean;
  reason: string;
  attemptedAt: string;
  attempts: number;
  junctionPath: string;
  ownerUncertain: boolean;
  /** The user released the transition: GMM does not know this Mod's enabled state. */
  released: boolean;
}

export type ReinstallRecoveryOutcome =
  | { status: "recovered" }
  | { status: "alreadyRecovered" }
  | { status: "quarantined"; recovery: ReinstallRecovery };

export interface Mod {
  id: string;
  game: GameCode;
  name: string;
  source: Source;
  libraryPath: string;
  enabled: boolean;
  gamebananaId: number | null;
  sourceUrl: string | null;
  author: string | null;
  version: string | null;
  screenshotUrl: string | null;
  reinstallRecovery: ReinstallRecovery | null;
  enabledTransitionRecovery: EnabledTransitionRecovery | null;
}

interface RawMod {
  id: string;
  game: GameCode;
  name: string;
  source: Source;
  library_path: string;
  enabled: boolean;
  gamebanana_id?: number | null;
  source_url?: string | null;
  author?: string | null;
  version?: string | null;
  screenshot_url?: string | null;
  reinstall_recovery?: ReinstallRecovery | null;
  enabled_transition_recovery?: EnabledTransitionRecovery | null;
}

const fromRaw = (m: RawMod): Mod => ({
  id: m.id,
  game: m.game,
  name: m.name,
  source: m.source,
  libraryPath: m.library_path,
  enabled: m.enabled,
  gamebananaId: m.gamebanana_id ?? null,
  sourceUrl: m.source_url ?? null,
  author: m.author ?? null,
  version: m.version ?? null,
  screenshotUrl: m.screenshot_url ?? null,
  reinstallRecovery: m.reinstall_recovery ?? null,
  enabledTransitionRecovery: m.enabled_transition_recovery ?? null,
});

export interface Preset {
  id: string;
  game: GameCode;
  name: string;
  createdAt: string;
  modCount: number;
}

export interface PresetApplyMod {
  modId: string;
  name: string;
  /** Requested state; only an applied result establishes completion. */
  targetEnabled: boolean;
}

export interface PresetApplyResult extends PresetApplyMod {
  status: "applied" | "skipped" | "failed" | "unknown";
  reason: string;
}

export type PresetApplyProgress =
  | { phase: "started"; mods: PresetApplyMod[] }
  | { phase: "applying"; item: PresetApplyMod }
  | { phase: "completed"; result: PresetApplyResult }
  | { phase: "checkingConflicts" };

export interface PresetApplyReport {
  results: PresetApplyResult[];
  conflicts: ConflictReport | null;
  conflictError: string | null;
}

export function applyPreset(
  game: GameCode,
  presetId: string,
  progress: (event: PresetApplyProgress) => void,
): Promise<PresetApplyReport> {
  const onProgress = new Channel<PresetApplyProgress>();
  onProgress.onmessage = progress;
  return invoke<PresetApplyReport>("apply_preset", { game, presetId, onProgress });
}

export function savePreset(game: GameCode, name: string): Promise<Preset> {
  return invoke<Preset>("save_preset", { game, name });
}

export function renamePreset(game: GameCode, presetId: string, name: string): Promise<void> {
  return invoke<void>("rename_preset", { game, presetId, name });
}

export function deletePreset(game: GameCode, presetId: string): Promise<void> {
  return invoke<void>("delete_preset", { game, presetId });
}

export function recapturePreset(game: GameCode, presetId: string): Promise<void> {
  return invoke<void>("recapture_preset", { game, presetId });
}

export function listPresets(game: GameCode): Promise<Preset[]> {
  return invoke<Preset[]>("list_presets", { game });
}

export async function listMods(game: GameCode): Promise<Mod[]> {
  const raw = await invoke<RawMod[]>("list_mods", { game });
  return raw.map(fromRaw);
}

export async function retryReinstallRecovery(
  modId: string,
): Promise<ReinstallRecoveryOutcome> {
  return invoke<ReinstallRecoveryOutcome>("retry_reinstall_recovery", { modId });
}

export async function retireInterruptedEnabledTransition(modId: string): Promise<void> {
  return invoke<void>("retire_interrupted_enabled_transition", { modId });
}

/**
 * Give up an interrupted enable/disable GMM cannot finish. Call only after the
 * user confirmed what GMM cannot prove; the Mod's enabled state is then unknown.
 */
export async function releaseEnabledTransition(modId: string): Promise<void> {
  return invoke<void>("release_enabled_transition", { modId, confirmed: true });
}

export async function adoptFolder(
  game: GameCode,
  sourcePath: string,
  name: string,
): Promise<Mod> {
  const raw = await invoke<RawMod>("adopt_folder", {
    args: { game, sourcePath, name },
  });
  return fromRaw(raw);
}

export async function importZip(
  game: GameCode,
  zipPath: string,
  name: string,
): Promise<Mod> {
  const raw = await invoke<RawMod>("import_zip", {
    args: { game, zipPath, name },
  });
  return fromRaw(raw);
}

export async function setModEnabled(
  id: string,
  enabled: boolean,
  game: GameCode,
): Promise<void> {
  await invoke("set_mod_enabled", { id, enabled, game });
}

export async function getGameInstallPath(game: GameCode): Promise<string | null> {
  return (await invoke<string | null>("get_game_install_path", { game })) ?? null;
}

/**
 * Prototype mapping (docs/design/main-screen.md):
 * noSavedPath -> `absent` (configuration only, never a disk absence claim).
 * unreadable -> `unreadable`; retain the saved path and configured tab.
 * savedPathAtWrongLevel -> saved path lacks the expected relative layout.
 * savedPathNotFound -> the saved Game directory itself was not found.
 * requiredEntriesNotFound -> named Game files/directories were not found in
 * an existing saved directory. Both retain the saved path/configured tab;
 * neither is the prototype `missing` row (which concerns the Model Importer).
 * readable + installed Model Importer -> `healthy`.
 * readable + damaged Model Importer -> recorded install with missing/unreadable entries.
 * No receipt remains uncertainty, including when no required entries were found.
 * readable + unverified Model Importer keeps the verified Game fact; it must
 * not render as prototype `missing`. invalid has no named prototype row.
 */
export type GamePathState =
  | { status: "noSavedPath" }
  | { status: "readable" }
  | { status: "savedPathAtWrongLevel"; path: string; expectedSuffix: string }
  | { status: "savedPathNotFound"; paths: string[] }
  | { status: "requiredEntriesNotFound"; paths: string[] }
  | { status: "invalid"; error: string }
  | { status: "unreadable"; path: string; error: string };

/** Local SQLite install evidence. Unknown origin is never filled from defaults. */
export interface ImporterInstallRecord {
  installedVersion: string | null;
  origin: InstalledOrigin;
}

export type ModelImporterState =
  | { status: "installed"; record: ImporterInstallRecord }
  | { status: "damaged"; record: ImporterInstallRecord; paths: string[]; error: string | null }
  /** No receipt and no required entries found; never proof of never installed. */
  | { status: "noImporterEntriesFound"; paths: string[] }
  /** Some required entries exist, possibly incomplete; no GMM receipt. */
  | { status: "unrecordedImporterPresent"; paths: string[] }
  | { status: "unverified"; path: string | null; error: string; record: ImporterInstallRecord | null };

/** Exhaustive local-only explanation; no release/update query is needed. */
export function modelImporterDetails(value: ModelImporterState): string | undefined {
  switch (value.status) {
    case "installed": return undefined;
    case "damaged": return [value.paths.join(", "), value.error].filter(Boolean).join(" · ");
    case "noImporterEntriesFound":
    case "unrecordedImporterPresent": return value.paths.length ? `Missing Model Importer entries: ${value.paths.join(", ")}` : undefined;
    case "unverified": return value.error;
  }
  const exhaustive: never = value;
  throw new Error(`Unhandled Model Importer state: ${exhaustive}`);
}

/** Explicit user actions, independent of whether GMM performed the install. */
export function modelImporterAction(value: ModelImporterState | undefined): "reinstall" | "install" | "unavailable" {
  if (!value) return "unavailable";
  switch (value.status) {
    case "installed":
    case "damaged":
    case "unrecordedImporterPresent": return "reinstall";
    case "noImporterEntriesFound": return "install";
    case "unverified": return "unavailable";
  }
}

export interface GamePathStatus {
  game: GameCode;
  /** Saved configuration, retained under absence or uncertainty. */
  savedPath: string | null;
  gamePath: GamePathState;
  /** Local install receipt plus filesystem evidence; never proof of launchability. */
  modelImporter: ModelImporterState;
  /** User intent, independent of the install receipt and filesystem evidence. */
  pinnedVersion: string | null;
  deploymentCleanupWarnings?: string[];
}

export async function getGamePathStatus(game: GameCode): Promise<GamePathStatus> {
  return invoke<GamePathStatus>("get_game_path_status", { game });
}

export async function setGameInstallPath(
  game: GameCode,
  path: string,
): Promise<void> {
  await invoke("set_game_install_path", { game, path });
}

export async function detectGameInstallPath(
  game: GameCode,
): Promise<string | null> {
  return (
    (await invoke<string | null>("detect_game_install_path", { game })) ?? null
  );
}

export interface ConflictingJunction {
  modId: string;
  link: string;
  expectedTarget: string;
}

export interface ReconcileResult {
  recreated: string[];
  healthy: string[];
  conflicting: ConflictingJunction[];
  /** Mod IDs whose stranded junction was deleted because the Mod is disabled. */
  removed: string[];
  skipped: string[];
  /** Mods whose uncertain reinstall state was deliberately left untouched. */
  quarantined: string[];
}

export interface StartupReconcileFailure {
  game: GameCode;
  kind: SurfaceFailureKind;
  error: string;
}

/** A link the startup check found but deliberately left alone. */
export interface StartupReconcileConflict {
  game: GameCode;
  modId: string;
  /** Null only when the Mod row could not be read back; `link` still names it. */
  modName: string | null;
  link: string;
  expectedTarget: string;
}

/**
 * `checking` until the pass ends. Only `completed` says games were checked;
 * `skippedForSession` and `failed` say why no per-game answer exists.
 */
export type StartupReconcilePhase = "checking" | "completed" | "skippedForSession" | "failed";

export interface StartupReconcileStatus {
  finished: boolean;
  phase: StartupReconcilePhase;
  failures: StartupReconcileFailure[];
  conflicts: StartupReconcileConflict[];
  /** The Game whose running session caused `skippedForSession`. */
  skippedForGame: GameCode | null;
  /** Why a `failed` pass stopped. */
  error: string | null;
}

export async function getStartupReconcileStatus(): Promise<StartupReconcileStatus> {
  return invoke<StartupReconcileStatus>("get_startup_reconcile_status");
}

interface RawReconcile {
  recreated: string[];
  healthy: string[];
  conflicting: { mod_id: string; link: string; expected_target: string }[];
  removed: string[];
  skipped: string[];
  quarantined?: string[];
}

const fromRawReconcile = (r: RawReconcile): ReconcileResult => ({
  recreated: r.recreated,
  healthy: r.healthy,
  conflicting: r.conflicting.map((c) => ({
    modId: c.mod_id,
    link: c.link,
    expectedTarget: c.expected_target,
  })),
  removed: r.removed,
  skipped: r.skipped,
  quarantined: r.quarantined ?? [],
});

export async function reconcileJunctions(game: GameCode): Promise<ReconcileResult> {
  return fromRawReconcile(
    await invoke<RawReconcile>("reconcile_junctions", { game }),
  );
}

export async function rebuildJunctions(game: GameCode): Promise<ReconcileResult> {
  return fromRawReconcile(
    await invoke<RawReconcile>("rebuild_junctions", { game }),
  );
}

export interface LibraryPaths {
  defaultRoot: string;
  rootOverride: string | null;
  effectiveRoot: string;
  perGameOverrides: Record<string, string | null>;
  perGameEffective: Record<string, string>;
  overlaps: LibraryRootOverlap[];
  modOverlaps: LibraryModPathOverlap[];
  pendingMove?: PendingLibraryMove | null;
}

export interface PendingLibraryMove {
  game: GameCode | null;
  path: string | null;
  token: string;
  canCancel: boolean;
}

export interface LibraryRootOverlap {
  game: GameCode | null;
  path: string;
  backups: string;
}

export interface LibraryModPathOverlap {
  modId: string;
  modName: string;
  game: GameCode;
  path: string;
  backups: string;
}

export interface MoveReport {
  relocated: string[];
  moved_directories: string[];
  failed_junction_restores: Array<{
    mod_id: string;
    game: GameCode;
    kind: SurfaceFailureKind;
    error: string;
  }>;
  overlap_repair: boolean;
}

export async function getLibraryPaths(): Promise<LibraryPaths> {
  return invoke<LibraryPaths>("get_library_paths");
}

export interface UnreferencedLibraryDir {
  directoryName: string;
  path: string;
  sizeBytes: number | null;
}

export interface DuplicateModVariant {
  id: string;
  name: string;
  subpath: string;
  active: boolean;
}

export interface DuplicateModRecord {
  id: string;
  game: GameCode;
  name: string;
  source: Source;
  libraryPath: string;
  junctionDirName: string;
  enabled: boolean;
  /** GMM does not know this Mod's enabled state; do not show `enabled`. */
  enabledStateUnknown: boolean;
  createdAt: string;
  gamebananaId: number | null;
  sourceUrl: string | null;
  author: string | null;
  version: string | null;
  upstreamVersion: string | null;
  updateCheckEnabled: boolean;
  screenshotUrl: string | null;
  variants: DuplicateModVariant[];
  reinstallInProgress: boolean;
  fingerprint: string;
}

export interface DuplicateModGroup {
  path: string;
  mods: DuplicateModRecord[];
}

export interface DuplicateResolution {
  keeperId: string;
  removedModIds: string[];
}

export interface LibraryAuditReport {
  game: GameCode;
  unreferenced: UnreferencedLibraryDir[];
  duplicates: DuplicateModGroup[];
  totalBytes: number;
}

export async function auditLibrary(game: GameCode): Promise<LibraryAuditReport> {
  return invoke<LibraryAuditReport>("audit_library", { game });
}

export async function resolveDuplicateMods(
  keeperId: string,
  reviewedMods: Array<{ id: string; fingerprint: string }>,
): Promise<DuplicateResolution> {
  return invoke<DuplicateResolution>("resolve_duplicate_mods", {
    args: { keeperId, reviewedMods },
  });
}

export interface DeletedLibraryDir {
  directoryName: string;
  path: string;
  sizeBytes: number | null;
  reclamation:
    | { status: "reclaimed" }
    | { status: "deferred"; path: string }
    | { status: "ownershipLost" };
}

/** Open the file manager on an unreferenced Library folder. */
export async function revealUnreferencedLibraryDir(
  game: GameCode,
  path: string,
): Promise<void> {
  return invoke<void>("reveal_unreferenced_library_dir", { game, path });
}

/**
 * Adopt an unreferenced Library folder as a Mod. The name is the user's —
 * nothing on disk records what the interrupted import was called. Copies
 * nothing: the bytes are already in the Library.
 */
export async function recoverUnreferencedLibraryDir(
  game: GameCode,
  path: string,
  name: string,
): Promise<Mod> {
  const raw = await invoke<RawMod>("recover_unreferenced_library_dir", {
    args: { game, path, name },
  });
  return fromRaw(raw);
}

/** Permanently delete one confirmed unreferenced Library folder. */
export async function deleteUnreferencedLibraryDir(
  game: GameCode,
  path: string,
): Promise<DeletedLibraryDir> {
  return invoke<DeletedLibraryDir>("delete_unreferenced_library_dir", { game, path });
}

/**
 * A relocation that could not restore every Junction still succeeded: the
 * rows, the settings and the bytes agree. Normalise the failure list at the
 * boundary so callers never have to guard an absent field — a payload
 * without it means "nothing failed", not "unknown".
 */
const fromRawMoveReport = (r: Partial<MoveReport>): MoveReport => ({
  relocated: r.relocated ?? [],
  moved_directories: r.moved_directories ?? [],
  failed_junction_restores: r.failed_junction_restores ?? [],
  overlap_repair: r.overlap_repair ?? false,
});

export async function setLibraryRoot(path: string | null): Promise<MoveReport> {
  return fromRawMoveReport(
    await invoke<Partial<MoveReport>>("set_library_root", { path }),
  );
}

export async function setLibraryPathForGame(
  game: GameCode,
  path: string | null,
): Promise<MoveReport> {
  return fromRawMoveReport(
    await invoke<Partial<MoveReport>>("set_library_path_for_game", { game, path }),
  );
}

export async function retryLibraryMove(token: string): Promise<MoveReport> {
  return fromRawMoveReport(await invoke<Partial<MoveReport>>("retry_library_move", { token }));
}

export async function cancelLibraryMove(token: string): Promise<void> {
  await invoke<void>("cancel_library_move", { token });
}

export interface LatestRelease {
  tag_name: string;
  asset_url: string;
  asset_name: string;
  sha256_digest: string | null;
}

export interface InstallReport {
  backup_dir: string | null;
  sha256: string;
  rewrote_files: string[];
}

export interface ImporterEvacuationRecovery {
  reason: string;
  attemptedAt: string;
  attempts: number;
  gamePath: string;
  backupPath: string;
  ownerUncertain: boolean;
  action: "retry" | "retireProducer" | "acknowledgeAndRelease";
}

export async function fetchLatestImporterRelease(
  game: GameCode,
): Promise<LatestRelease | null> {
  return (
    (await invoke<LatestRelease | null>("fetch_latest_importer_release", { game })) ?? null
  );
}

export async function installImporter(game: GameCode): Promise<InstallReport> {
  return invoke<InstallReport>("install_importer", { game });
}

export async function getImporterEvacuationRecovery(
  game: GameCode,
): Promise<ImporterEvacuationRecovery | null> {
  return (
    (await invoke<ImporterEvacuationRecovery | null>(
      "get_importer_evacuation_recovery",
      { game },
    )) ?? null
  );
}

export async function retryImporterEvacuationRecovery(game: GameCode): Promise<void> {
  return invoke<void>("retry_importer_evacuation_recovery", { game });
}

export async function retireInterruptedImporterEvacuation(game: GameCode): Promise<void> {
  return invoke<void>("retire_interrupted_importer_evacuation", { game });
}

export async function rollbackImporter(game: GameCode): Promise<string | null> {
  return (
    (await invoke<string | null>("rollback_importer", { game })) ?? null
  );
}

export interface ProxyConfigPublic {
  url: string | null;
  username: string | null;
  passwordSet: boolean;
}

export async function getProxyConfig(): Promise<ProxyConfigPublic> {
  return invoke<ProxyConfigPublic>("get_proxy_config");
}

export async function setProxyConfig(args: {
  url: string | null;
  username: string | null;
  /** Blank keeps the saved password unless clearPassword is true. */
  password: string | null;
  clearPassword: boolean;
}): Promise<ProxyConfigPublic> {
  return invoke<ProxyConfigPublic>("set_proxy_config", { args });
}

export async function testProxyConnection(): Promise<void> {
  await invoke("test_proxy_connection");
}

export interface Variant {
  id: string;
  mod_id: string;
  name: string;
  subpath: string;
}

export interface ModVariants {
  variants: Variant[];
  activeVariantId: string | null;
}

export async function listVariants(modId: string): Promise<ModVariants> {
  return invoke<ModVariants>("list_variants", { modId });
}

export async function setActiveVariant(
  modId: string,
  variantId: string,
  game: GameCode,
): Promise<void> {
  await invoke("set_active_variant", { modId, variantId, game });
}

export interface Conflict {
  hash: string;
  mod_ids: string[];
  sections: string[];
}

export interface ConflictReport {
  conflicts: Conflict[];
  per_mod_count: Record<string, number>;
  omitted: { mod_id: string; cause: "inFlight" | "unestablished" }[];
}

export async function detectConflicts(game: GameCode): Promise<ConflictReport> {
  return invoke<ConflictReport>("detect_conflicts", { game });
}

export async function importGamebanana(
  game: GameCode,
  urlOrId: string,
): Promise<Mod> {
  const raw = await invoke<RawMod>("import_gamebanana", {
    args: { game, urlOrId },
  });
  return fromRaw(raw);
}

/**
 * Importer update check. `checkError` being set means "we don't know" —
 * the origin was unreachable, or its release did not yield exactly one
 * asset matching the origin's anchored pattern (#79). That is a
 * different statement from `available: false` ("we checked, nothing to
 * apply"), and collapsing the two is the defect #78 fixed for the Loader
 * and #79 fixed here.
 */
export interface UpdateStatus {
  available: boolean;
  installedVersion: string | null;
  latestVersion: string | null;
  pinned: boolean;
  upstreamAhead: boolean;
  checkError: string | null;
}

export async function checkImporterUpdate(game: GameCode): Promise<UpdateStatus> {
  return invoke<UpdateStatus>("check_importer_update", { game });
}

/**
 * What GMM ships versus what upstream published. Purely
 * informational — the Loader is embedded via FFI (ADR 0001), so there
 * is no `available` flag and no Apply button. `checkError` being set
 * means "we don't know", which is not the same as `upstreamAhead:
 * false` ("we checked, we're current"). See #78.
 */
export interface LoaderVersionStatus {
  shippedVersion: string;
  latestVersion: string | null;
  upstreamAhead: boolean;
  checkError: string | null;
}

export async function checkLoaderUpdate(): Promise<LoaderVersionStatus> {
  return invoke<LoaderVersionStatus>("check_loader_update");
}

export async function setImporterPinned(
  game: GameCode,
  version: string | null,
): Promise<void> {
  await invoke("set_importer_pinned", { game, version });
}

/** Mod inspector width in CSS pixels; independent of native window geometry. */
export async function getModPanelWidth(): Promise<number | null> {
  return invoke<number | null>("get_mod_panel_width");
}

/**
 * The status describes the image, never the Mod. The Core fetches the bytes
 * through the user's proxy, so the WebView never loads a remote image itself.
 */
export type ModScreenshot =
  | { status: "image"; dataUri: string }
  | { status: "unavailable"; reason: string };

export async function getModScreenshot(modId: string): Promise<ModScreenshot> {
  return invoke<ModScreenshot>("get_mod_screenshot", { modId });
}

export async function setModPanelWidth(width: number): Promise<void> {
  await invoke("set_mod_panel_width", { width });
}

export interface ModUpdateRow {
  modId: string;
  name: string;
  installedVersion: string | null;
  upstreamVersion: string | null;
  upstreamAhead: boolean;
  updateCheckEnabled: boolean;
}

export async function listModUpdates(game: GameCode): Promise<ModUpdateRow[]> {
  return invoke<ModUpdateRow[]>("list_mod_updates", { game });
}

export interface ModCheckFailure {
  modId: string;
  name: string;
  reason: string;
}

/**
 * What one check did. `unchecked` is the Mods whose upstream fetch did not
 * complete; their `rows` entries are the earlier cached values. It is not a
 * field of `ModUpdateRow` because `listModUpdates` returns the same rows
 * without fetching, where it would always read as "fine".
 */
export interface ModUpdateCheckReport {
  rows: ModUpdateRow[];
  unchecked: ModCheckFailure[];
}

export async function checkModUpdatesNow(game: GameCode): Promise<ModUpdateCheckReport> {
  return invoke<ModUpdateCheckReport>("check_mod_updates_now", { game });
}

export async function setModUpdateCheckEnabled(
  modId: string,
  enabled: boolean,
): Promise<void> {
  await invoke("set_mod_update_check_enabled", { modId, enabled });
}

export async function setModUpdatesGloballyEnabled(enabled: boolean): Promise<void> {
  await invoke("set_mod_updates_globally_enabled", { enabled });
}

export async function modUpdatesGloballyEnabled(): Promise<boolean> {
  return invoke<boolean>("mod_updates_globally_enabled");
}

export async function applyModUpdate(modId: string): Promise<void> {
  await invoke("apply_mod_update", { modId });
}

// ---- slice 4b (#12) — game session ----

export interface SessionInfo {
  game: GameCode;
  pid: number;
  startedAt: string; // RFC 3339
}

interface RawSessionInfo {
  game: GameCode;
  pid: number;
  started_at: string;
}

const fromRawSession = (s: RawSessionInfo): SessionInfo => ({
  game: s.game,
  pid: s.pid,
  startedAt: s.started_at,
});

export async function currentSession(): Promise<SessionInfo | null> {
  const raw = await invoke<RawSessionInfo | null>("current_session");
  return raw ? fromRawSession(raw) : null;
}

export async function cleanStaleSession(): Promise<SessionInfo | null> {
  const raw = await invoke<RawSessionInfo | null>("clean_stale_session");
  return raw ? fromRawSession(raw) : null;
}

export interface InterruptedSessionLaunch {
  id: string;
  game: GameCode;
  childPid: number | null;
  startedAt: string;
}

interface RawInterruptedSessionLaunch {
  id: string;
  game: GameCode;
  child_pid: number | null;
  started_at: string;
}

export async function interruptedSessionLaunches(): Promise<InterruptedSessionLaunch[]> {
  const rows = await invoke<RawInterruptedSessionLaunch[]>("interrupted_session_launches");
  return rows.map((row) => ({
    id: row.id,
    game: row.game,
    childPid: row.child_pid,
    startedAt: row.started_at,
  }));
}

export async function retireInterruptedSessionLaunch(id: string): Promise<void> {
  return invoke<void>("retire_interrupted_session_launch", { id });
}

export async function launchGame(game: GameCode): Promise<SessionInfo> {
  const raw = await invoke<RawSessionInfo>("launch_game", { game });
  return fromRawSession(raw);
}

export const SESSION_STARTED_EVENT = "session-started";
export const SESSION_ENDED_EVENT = "session-ended";

/**
 * Sent after the weekly background Mod update check has tried one Game; the
 * payload is that Game's code. The check wrote that Game's update rows, so
 * the window re-reads them. Declared in
 * `src-tauri/src/core/mod_update_schedule.rs`.
 */
export const MOD_UPDATES_CHANGED_EVENT = "mod-updates-changed";

// ---- #351 — native File/Help menu ----

/**
 * Channel the native menu forwards a clicked item on. The payload is the
 * item's id. Declared in `src-tauri/src/menu.rs`; `tests/menu.rs` fails if
 * the two sides drift, because a renamed id clicks into nowhere.
 */
export const MENU_ACTION_EVENT = "menu://action";

/** Every menu item that reaches React. Exit and About are handled by the OS. */
export const MENU_ACTIONS = ["install-zip-game", "settings", "check-updates", "run-setup", "diagnostics"] as const;

export type MenuAction = (typeof MENU_ACTIONS)[number];

// ---- File → Install ZIP game… ----

/** What Rust published and verified. For display only; no command accepts it. */
export interface ZipGameInstalled {
  installation: string;
  executable:
    | { status: "selected"; program: string }
    | { status: "selectionNeeded"; candidates: number }
    | { status: "noneFound" };
}

/**
 * Run the native ZIP, location and confirmation dialogs, then install. Null
 * means the user cancelled. There is deliberately nothing to pass in: Rust
 * takes the ZIP, the location and the consent from its own dialogs.
 */
export async function installZipGame(): Promise<ZipGameInstalled | null> {
  return invoke<ZipGameInstalled | null>("install_zip_game");
}

/** Pick an EXE natively for the installation Rust holds from the call above. */
export async function chooseZipGameExecutable(): Promise<ZipGameInstalled> {
  return invoke<ZipGameInstalled>("choose_zip_game_executable");
}

// ---- slice 16-b (#24) — onboarding wizard ----

/**
 * Persistent onboarding state. The App router uses this on every
 * cold start to choose between rendering the wizard vs. the main
 * app.
 */
export interface OnboardingStatus {
  complete: boolean;
  /** `true` iff the user pressed Skip setup. The "Finish setup"
   * banner in Settings stays alive until they Resume. */
  skipped: boolean;
}

export async function isOnboardingComplete(): Promise<OnboardingStatus> {
  return invoke<OnboardingStatus>("is_onboarding_complete");
}

export async function markOnboardingComplete(skipped: boolean): Promise<void> {
  await invoke("mark_onboarding_complete", { skipped });
}

export async function resetOnboarding(): Promise<void> {
  await invoke("reset_onboarding");
}

/** Per-game detection result returned by `detect_all_games`. The
 * wizard's Step 2 renders one row per supported game. */
export interface GameDetection {
  code: GameCode;
  displayName: string;
  detectedPath: string | null;
  error?: { kind: SurfaceFailureKind; message: string };
}

export async function detectAllGames(): Promise<GameDetection[]> {
  return invoke<GameDetection[]>("detect_all_games");
}

// ---- slice 6 (#16) — per-game registry ----

/**
 * Backend-supported game summary. The UI offers all of these for setup
 * and uses saved install paths to decide which games receive tabs.
 */
export interface GameSummary {
  code: GameCode;
  displayName: string;
}

export async function listSupportedGames(): Promise<GameSummary[]> {
  return invoke<GameSummary[]>("list_supported_games");
}

// ---- slice NEW-AV (#13) — antivirus / SmartScreen guidance ----

/**
 * Structured payload backing the in-app antivirus / SmartScreen
 * guidance. The same shape is reused by the first-run onboarding
 * wizard (#24) so both render from a single source of truth in
 * `docs/antivirus-and-smartscreen.md`.
 */
export interface AvGuidance {
  headline: string;
  body: string;
  exclusionSteps: string[];
  docPath: string;
  /**
   * Sentinel prefix used on launch error strings classified as
   * AV-pattern. The launch button strips this prefix and renders the
   * structured guidance instead of dumping the raw error to the user.
   */
  sentinel: string;
}

export async function avGuidance(): Promise<AvGuidance> {
  return invoke<AvGuidance>("av_guidance");
}

/**
 * Inspect a structured failure from `launch_game`. If the backend
 * classifier matched a known AV / SmartScreen pattern, the message is
 * prefixed with the sentinel from `AvGuidance`; we return a new failure
 * carrying the original kind and sentinel-stripped message alongside an
 * `isAvPattern` flag. Non-AV errors round-trip unchanged.
 */
export function partitionLaunchError(
  raw: unknown,
  sentinel: string,
): { isAvPattern: boolean; failure: CommandFailure } {
  const failure = commandFailureFrom(raw);
  if (failure.message.startsWith(sentinel)) {
    return {
      isAvPattern: true,
      failure: new CommandFailure({
        kind: failure.kind,
        message: failure.message.slice(sentinel.length),
      }),
    };
  }
  return { isAvPattern: false, failure };
}

// ---- Importer Origin surface (ADR 0005 / #109) ----

/**
 * A GitHub Importer Origin. `asset_pattern` is snake_case because this
 * shape is also what GMM persists in its settings table — renaming the
 * field would make every already-recorded origin unreadable.
 */
export interface ImporterOriginRef {
  kind: "gitHubRelease";
  owner: string;
  repo: string;
  asset_pattern: string;
}

/** `owner/repo`, the form GitHub and the UI both use. */
export function originSlug(origin: ImporterOriginRef): string {
  return `${origin.owner}/${origin.repo}`;
}

/** Which precedence layer supplied the origin in effect. */
export type OriginLayer =
  | "userOverride"
  | "recommendedManifest"
  | "compiledInDefault";

/**
 * Which origin is in effect, or that none is. Deliberately not
 * `ImporterOriginRef | null`: "no origin is in effect" is a real state
 * with a reason to show, not a missing value.
 */
export type OriginResolution =
  | { state: "inEffect"; origin: ImporterOriginRef; layer: OriginLayer }
  | { state: "noneInEffect"; reason: string | null };

/**
 * The origin an install came from. `unknown` means no install GMM
 * performed — a first-class state, never "not installed" and never
 * backfilled. `unreadable` makes the opposite claim: GMM did perform the
 * install and can no longer say from where.
 */
export type InstalledOrigin =
  | ({ state: "known" } & Omit<ImporterOriginRef, "kind"> & { kind: "gitHubRelease" })
  | { state: "unknown" }
  | { state: "unreadable"; raw: string; error: string };

export type OverrideState =
  | { state: "notSet" }
  | ({ state: "set" } & ImporterOriginRef)
  | { state: "unreadable"; raw: string; error: string };

/** Which origin an ordinary Install / Update would act on. */
export type InstallTarget =
  | ({ state: "installed" } & ImporterOriginRef)
  | { state: "resolved"; origin: ImporterOriginRef; layer: OriginLayer }
  | { state: "noneInEffect"; reason: string | null }
  | { state: "installedUnreadable"; raw: string; error: string };

export interface OriginProposal {
  origin: ImporterOriginRef;
  /** The manifest entry's explanation, when it wrote one down. */
  reason: string | null;
  replaces: InstalledOrigin;
}

export interface ImporterOriginStatus {
  game: GameCode;
  displayName: string;
  resolved: OriginResolution;
  installTarget: InstallTarget;
  installed: InstalledOrigin;
  userOverride: OverrideState;
  compiledDefault: ImporterOriginRef | null;
  proposal: OriginProposal | null;
  dismissed: ImporterOriginRef[];
  /** GMM holds dismissal state it cannot read. Shown, never swallowed. */
  dismissalsError: string | null;
  recommendationsEnabled: boolean;
  recommendationsUnusableReason: string | null;
}

export async function importerOriginStatus(
  game: GameCode,
): Promise<ImporterOriginStatus> {
  return invoke<ImporterOriginStatus>("importer_origin_status", { game });
}

/** What the override editor collects. Validated in Rust, not here. */
export interface ImporterOriginInput {
  owner: string;
  repo: string;
  assetPattern: string;
}

export async function setImporterOriginOverride(
  game: GameCode,
  origin: ImporterOriginInput | null,
): Promise<void> {
  await invoke("set_importer_origin_override", { game, origin });
}

/**
 * Accept the proposed Importer Origin: install from it, backing up and
 * leaving the move rollbackable. There is deliberately no way to record
 * an origin without installing.
 */
export async function acceptImporterOriginProposal(
  game: GameCode,
): Promise<InstallReport> {
  return invoke<InstallReport>("accept_importer_origin_proposal", { game });
}

export async function dismissImporterOrigin(
  game: GameCode,
  origin: ImporterOriginInput,
): Promise<void> {
  await invoke("dismiss_importer_origin", { game, origin });
}

export async function restoreImporterOrigin(
  game: GameCode,
  origin: ImporterOriginInput,
): Promise<void> {
  await invoke("restore_importer_origin", { game, origin });
}

export async function importerRecommendationsEnabled(): Promise<boolean> {
  return invoke<boolean>("importer_recommendations_enabled");
}

export async function setImporterRecommendationsEnabled(
  enabled: boolean,
): Promise<void> {
  await invoke("set_importer_recommendations_enabled", { enabled });
}

/** An `ImporterOriginRef` as the commands want it. */
export function toOriginInput(origin: ImporterOriginRef): ImporterOriginInput {
  return {
    owner: origin.owner,
    repo: origin.repo,
    assetPattern: origin.asset_pattern,
  };
}

export interface AttentionLibraryRootOverlap extends LibraryRootOverlap {
  /** Backend identity of the exact Library path and backups pair. */
  cause: string;
}

/** The Core aggregate; advisory in the app, never a global control gate. */
export interface AttentionReport {
  safeToProceed: boolean;
  reinstalls: Array<{
    modId: string;
    game: GameCode;
    libraryPath: string;
    recovery: ReinstallRecovery | null;
  }>;
  enabledTransitions: Array<{
    modId: string;
    game: GameCode;
    intendedEnabled: boolean;
    junctionPath: string;
    recovery: EnabledTransitionRecovery | null;
  }>;
  importerEvacuations: Array<{
    game: GameCode;
    gamePath: string;
    backupPath: string;
    recovery: ImporterEvacuationRecovery | null;
  }>;
  stagedLibraryOperations: Array<{
    id: string;
    game: GameCode;
    operation: string;
    stagedPath: string;
    recoveryError: string | null;
  }>;
  sessionLaunches: InterruptedSessionLaunch[];
  activeSession: SessionInfo | null;
  libraryAudits: LibraryAuditReport[];
  libraryRootOverlaps: AttentionLibraryRootOverlap[];
  modPathOverlaps: LibraryModPathOverlap[];
}

interface RawAttentionReport extends Omit<AttentionReport, "sessionLaunches" | "activeSession"> {
  sessionLaunches: RawInterruptedSessionLaunch[];
  activeSession: RawSessionInfo | null;
}

/** An unavailable sub-report rejects the whole check; do not default it to clean. */
export async function attentionStatus(): Promise<AttentionReport> {
  const raw = await invoke<RawAttentionReport>("attention_status");
  return {
    ...raw,
    activeSession: raw.activeSession ? fromRawSession(raw.activeSession) : null,
    sessionLaunches: raw.sessionLaunches.map((row) => ({
      id: row.id,
      game: row.game,
      childPid: row.child_pid,
      startedAt: row.started_at,
    })),
  };
}

export interface BatchMod { modId: string; name: string }
export type BatchModResult = BatchMod & (
  | { status: "updated" }
  | { status: "failed" | "unknown" | "skipped"; reason: string }
);
export type ModUpdateProgress =
  | { phase: "started"; mods: BatchMod[] }
  | { phase: "applying"; item: BatchMod }
  | { phase: "completed"; result: BatchModResult }
  | { phase: "checkingConflicts" };
export interface ModUpdateBatchReport {
  stopped: boolean;
  results: BatchModResult[];
  conflicts: ConflictReport | null;
  conflictError: string | null;
}
export function applyAllModUpdates(
  game: GameCode,
  batchId: string,
  progress: (event: ModUpdateProgress) => void,
): Promise<ModUpdateBatchReport> {
  const onProgress = new Channel<ModUpdateProgress>();
  onProgress.onmessage = progress;
  return invoke<ModUpdateBatchReport>("apply_all_mod_updates", { game, batchId, onProgress });
}

/** Requests a boundary stop; it never interrupts the current Mod. */
export function stopModUpdateBatch(batchId: string): Promise<void> {
  return invoke("stop_mod_update_batch", { batchId });
}
