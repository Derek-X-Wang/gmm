import type { QueryClient } from "@tanstack/react-query";
import type { Conflict, ConflictReport, GameCode, Mod } from "./api";
import { evidenceDetail, evidenceValue, type Evidence } from "./queryEvidence";

export interface ExplainIniConflictsOptions {
  /**
   * True only when both the `mods` and `conflicts` queries have settled
   * (`fetchStatus === "idle"`). An affirmative "no conflicts" claim is
   * withheld while either read is still refreshing.
   */
  readsSettled?: boolean;
}

/**
 * Cancel any in-flight Conflict scan before invalidating so TanStack Query
 * does not join a pre-change first scan whose cached data is still undefined.
 * Active queries cancel silently without reverting `fetchStatus` to `"idle"`
 * because `invalidateQueries` immediately starts the replacement fetch;
 * inactive queries revert to `"idle"` so a background tab is never left stuck
 * in a fetching state.
 */
export function cancelConflictQueries(
  queryClient: QueryClient,
  game?: GameCode,
): void {
  const queryKey = game ? (["conflicts", game] as const) : (["conflicts"] as const);
  void queryClient.cancelQueries({ queryKey, type: "active" }, { revert: false, silent: true });
  void queryClient.cancelQueries({ queryKey, type: "inactive" });
}

export type IniConflictOutcomeKind =
  | "conflict"
  | "conflict-partial"
  | "incomplete"
  | "stale"
  | "unavailable"
  | "no-conflicts";

export type IniConflictTone = "conflict" | "inconclusive" | "clear";

export type IniConflictAction =
  | { kind: "focus-mod"; modId: string; label: string }
  | { kind: "retry"; label: string };

export interface IniConflictEvidenceEntry {
  hash: string;
  modNames: string[];
  sections: string[];
}

export interface IniConflictOmissionEntry {
  modId: string;
  modName: string;
  cause: "inFlight" | "unestablished";
  reasonText: string;
}

export interface IniConflictExplanation {
  kind: IniConflictOutcomeKind;
  tone: IniConflictTone;
  headline: string;
  action: IniConflictAction | null;
  statusDetail: string | null;
  scopeNote: string;
  entries: IniConflictEvidenceEntry[];
  omissions: IniConflictOmissionEntry[];
}

const INI_SCOPE_NOTE =
  "Scope: checks enabled Mods' 3dmigoto INI files ([TextureOverride] and [ResourceOverride] resource hashes) only. Disabled Mods and non-INI files are not checked, and GMM does not resolve load order or pick a winner.";

export function hasOnlyInFlightOmissions(omitted: ConflictReport["omitted"]): boolean {
  return omitted.length > 0 && omitted.every((entry) => entry.cause === "inFlight");
}

function pluralMods(count: number): string {
  return `${count} ${count === 1 ? "Mod" : "Mods"}`;
}

function formatModNames(names: string[]): string {
  if (names.length === 0) return "multiple enabled Mods";
  if (names.length === 1) return `“${names[0]}”`;
  if (names.length === 2) return `“${names[0]}” and “${names[1]}”`;
  if (names.length === 3) return `“${names[0]}”, “${names[1]}”, and “${names[2]}”`;
  return `“${names[0]}”, “${names[1]}”, and ${names.length - 2} more Mods`;
}

function mapEntries(conflicts: Conflict[], resolveName: (id: string) => string): IniConflictEvidenceEntry[] {
  return conflicts.map((conflict) => ({
    hash: conflict.hash,
    modNames: conflict.mod_ids.map(resolveName),
    sections: conflict.sections ?? [],
  }));
}

function mapOmissions(
  omitted: ConflictReport["omitted"],
  resolveName: (id: string) => string,
): IniConflictOmissionEntry[] {
  return omitted.map((entry) => ({
    modId: entry.mod_id,
    modName: resolveName(entry.mod_id),
    cause: entry.cause,
    reasonText:
      entry.cause === "inFlight"
        ? "enable/disable transition in flight"
        : "deployment unestablished",
  }));
}

function uniqueConflictModIds(conflicts: Conflict[]): string[] {
  const seen = new Set<string>();
  const ordered: string[] = [];
  for (const conflict of conflicts) {
    for (const id of conflict.mod_ids) {
      if (!seen.has(id)) {
        seen.add(id);
        ordered.push(id);
      }
    }
  }
  return ordered;
}

/**
 * Derive a plain-language, read-only explanation from the real shared INI
 * conflict reading (`detect_conflicts`) and the Mod Library reading.
 *
 * Returns `null` while the first conflict check is pending or when fewer than
 * two scannable enabled Mods exist with no conflicts/omissions to report.
 */
export function explainIniConflicts(
  conflictEvidence: Evidence<ConflictReport>,
  modsEvidence: Evidence<Mod[]>,
  options: ExplainIniConflictsOptions = {},
): IniConflictExplanation | null {
  if (conflictEvidence.kind === "pending") return null;

  const readsSettled = options.readsSettled ?? true;

  const establishedMods = evidenceValue(modsEvidence) ?? [];
  const modById = new Map(establishedMods.map((mod) => [mod.id, mod]));
  const resolveName = (id: string) => modById.get(id)?.name ?? id;

  if (conflictEvidence.kind === "unavailable") {
    const headline =
      conflictEvidence.reason === "read-failed"
        ? "INI conflict check unavailable: GMM could not check enabled Mods' INI files, so it cannot tell whether they conflict."
        : "INI conflict check unavailable: GMM has not checked enabled Mods' INI files yet, so it cannot tell whether they conflict.";
    return {
      kind: "unavailable",
      tone: "inconclusive",
      headline,
      action: { kind: "retry", label: "Retry Conflict check" },
      statusDetail: `Conflict impact unknown. Retry the Conflict check before deciding whether to play. ${evidenceDetail(conflictEvidence)}`,
      scopeNote: INI_SCOPE_NOTE,
      entries: [],
      omissions: [],
    };
  }

  const report = conflictEvidence.value;
  const entries = mapEntries(report.conflicts, resolveName);
  const omissions = mapOmissions(report.omitted, resolveName);

  if (conflictEvidence.kind === "stale") {
    const headline =
      report.conflicts.length > 0
        ? `Previous INI conflict check is out of date: an earlier scan found ${
            report.conflicts.length === 1 ? "1 INI conflict" : `${report.conflicts.length} INI conflicts`
          }, and GMM could not re-check enabled Mods.`
        : report.omitted.length > 0
          ? "Previous INI conflict check is out of date: an earlier scan was incomplete, and GMM could not re-check enabled Mods."
          : "Previous INI conflict check is out of date: GMM could not re-check enabled Mods, so this is not a current “no conflicts” result.";
    return {
      kind: "stale",
      tone: "inconclusive",
      headline,
      action: { kind: "retry", label: "Retry Conflict check" },
      statusDetail: `Previous Conflict reading. Current impact unknown; retry the Conflict check. ${evidenceDetail(conflictEvidence)}`,
      scopeNote: INI_SCOPE_NOTE,
      entries,
      omissions,
    };
  }

  if (report.conflicts.length > 0) {
    const affectedIds = uniqueConflictModIds(report.conflicts);
    const affectedNames = affectedIds.map(resolveName);
    const focusableId = affectedIds.find((id) => modById.has(id));
    const partial = report.omitted.length > 0;
    const action: IniConflictAction | null = focusableId
      ? { kind: "focus-mod", modId: focusableId, label: `Show ${resolveName(focusableId)} in list` }
      : null;

    if (partial) {
      const resourcePhrase =
        report.conflicts.length === 1
          ? "a 3dmigoto INI resource"
          : `${report.conflicts.length} 3dmigoto INI resources`;
      return {
        kind: "conflict-partial",
        tone: "conflict",
        headline: `INI conflict (partial check): ${formatModNames(affectedNames)} share ${resourcePhrase}, and ${pluralMods(report.omitted.length)} could not be checked yet.`,
        action,
        statusDetail:
          "Shared resource hashes may cause Mods to override each other. The full Conflict reading is unverified because some Mods were not scanned.",
        scopeNote: INI_SCOPE_NOTE,
        entries,
        omissions,
      };
    }

    const headline =
      report.conflicts.length === 1
        ? `INI conflict: ${formatModNames(affectedNames)} override the same 3dmigoto INI resource. GMM does not pick a winner—disable one Mod if visuals clash.`
        : `INI conflicts: ${formatModNames(affectedNames)} share ${report.conflicts.length} 3dmigoto INI resources. GMM does not pick a winner—disable one conflicting Mod if visuals clash.`;

    return {
      kind: "conflict",
      tone: "conflict",
      headline,
      action,
      statusDetail:
        "Shared resource hashes may cause Mods to override each other. Review the affected Mods and disable one if needed.",
      scopeNote: INI_SCOPE_NOTE,
      entries,
      omissions,
    };
  }

  if (report.omitted.length > 0) {
    const inFlightOnly = hasOnlyInFlightOmissions(report.omitted);
    const firstUnestablishedId = report.omitted.find(
      (entry) => entry.cause === "unestablished" && modById.has(entry.mod_id),
    )?.mod_id;
    const action: IniConflictAction =
      !inFlightOnly && firstUnestablishedId
        ? {
            kind: "focus-mod",
            modId: firstUnestablishedId,
            label: `Show ${resolveName(firstUnestablishedId)} in list`,
          }
        : { kind: "retry", label: "Retry Conflict check" };

    return {
      kind: "incomplete",
      tone: "inconclusive",
      headline: inFlightOnly
        ? `INI conflict check incomplete: ${pluralMods(report.omitted.length)} ${
            report.omitted.length === 1 ? "is" : "are"
          } still finishing an enable or disable change, so GMM cannot confirm whether enabled Mods conflict yet.`
        : `INI conflict check incomplete: ${pluralMods(report.omitted.length)} could not be scanned because deployment status is unverified, so GMM cannot confirm whether enabled Mods conflict.`,
      action,
      statusDetail:
        "No INI hash overlaps were found among scanned Mods yet, but the full Conflict reading is unverified.",
      scopeNote: INI_SCOPE_NOTE,
      entries,
      omissions,
    };
  }

  // Only report "no conflicts" when both the Conflict check and the Mod Library
  // read are fresh, settled (neither is refreshing), and at least two scannable
  // enabled Mods were compared.
  if (!readsSettled || modsEvidence.kind !== "fresh") return null;
  const scannableEnabledCount = modsEvidence.value.filter(
    (mod) => mod.enabled && mod.reinstallRecovery === null && mod.enabledTransitionRecovery === null,
  ).length;
  if (scannableEnabledCount < 2) return null;

  return {
    kind: "no-conflicts",
    tone: "clear",
    headline: `No INI conflicts found across ${scannableEnabledCount} enabled Mods (3dmigoto INI resource hashes only).`,
    action: null,
    statusDetail: `Scanned ${scannableEnabledCount} enabled Mods and found no shared 3dmigoto INI resource hashes.`,
    scopeNote: INI_SCOPE_NOTE,
    entries: [],
    omissions: [],
  };
}
