import { describe, expect, it } from "vitest";
import type { ConflictReport, Mod } from "./api";
import type { Evidence } from "./queryEvidence";
import { explainIniConflicts } from "./conflictExplanation";

function makeMod(overrides: Partial<Mod> & { id: string; name: string }): Mod {
  return {
    game: "srmi",
    source: "local",
    libraryPath: `C:/Library/srmi/${overrides.id}`,
    enabled: true,
    gamebananaId: null,
    sourceUrl: null,
    author: null,
    version: null,
    screenshotUrl: null,
    reinstallRecovery: null,
    enabledTransitionRecovery: null,
    ...overrides,
  };
}

const emptyReport: ConflictReport = { conflicts: [], per_mod_count: {}, omitted: [] };

describe("explainIniConflicts", () => {
  it("returns null while the first conflict check is pending", () => {
    const mods: Evidence<Mod[]> = {
      kind: "fresh",
      value: [makeMod({ id: "a", name: "Alpha" }), makeMod({ id: "b", name: "Beta" })],
    };
    expect(explainIniConflicts({ kind: "pending" }, mods)).toBeNull();
  });

  it.each([
    { kind: "unavailable", reason: "read-failed", error: new Error("Disk busy") } as const,
    { kind: "unavailable", reason: "read-paused" } as const,
    { kind: "unavailable", reason: "not-read" } as const,
  ])("marks $reason reads as unavailable with retry and INI scope", (evidence) => {
    const mods: Evidence<Mod[]> = {
      kind: "fresh",
      value: [makeMod({ id: "a", name: "Alpha" }), makeMod({ id: "b", name: "Beta" })],
    };
    const result = explainIniConflicts(evidence, mods);
    expect(result).not.toBeNull();
    expect(result!.kind).toBe("unavailable");
    expect(result!.tone).toBe("inconclusive");
    expect(result!.headline).toContain("INI conflict check unavailable");
    expect(result!.headline).not.toMatch(/no (?:ini )?conflicts found/i);
    expect(result!.action).toEqual({ kind: "retry", label: "Retry Conflict check" });
    expect(result!.scopeNote).toContain("3dmigoto INI");
  });

  it("never presents a stale empty reading as a current no-conflicts result", () => {
    const mods: Evidence<Mod[]> = {
      kind: "fresh",
      value: [makeMod({ id: "a", name: "Alpha" }), makeMod({ id: "b", name: "Beta" })],
    };
    const result = explainIniConflicts(
      { kind: "stale", value: emptyReport, reason: "refresh-paused" },
      mods,
    );
    expect(result).not.toBeNull();
    expect(result!.kind).toBe("stale");
    expect(result!.tone).toBe("inconclusive");
    expect(result!.headline).toContain("out of date");
    expect(result!.headline).toContain("not a current “no conflicts” result");
    expect(result!.action).toEqual({ kind: "retry", label: "Retry Conflict check" });
  });

  it("explains an observed INI conflict in plain language with a read-only focus action", () => {
    const mods: Evidence<Mod[]> = {
      kind: "fresh",
      value: [makeMod({ id: "a", name: "March Coat" }), makeMod({ id: "b", name: "March Hair" })],
    };
    const report: ConflictReport = {
      conflicts: [
        { hash: "a1b2c3d4", mod_ids: ["a", "b"], sections: ["TextureOverrideMarchBody"] },
      ],
      per_mod_count: { a: 1, b: 1 },
      omitted: [],
    };
    const result = explainIniConflicts({ kind: "fresh", value: report }, mods);
    expect(result).not.toBeNull();
    expect(result!.kind).toBe("conflict");
    expect(result!.tone).toBe("conflict");
    expect(result!.headline).toContain("“March Coat” and “March Hair”");
    expect(result!.headline).toContain("GMM does not pick a winner");
    expect(result!.headline).not.toContain("a1b2c3d4");
    expect(result!.action).toEqual({
      kind: "focus-mod",
      modId: "a",
      label: "Show March Coat in list",
    });
    expect(result!.entries).toEqual([
      {
        hash: "a1b2c3d4",
        modNames: ["March Coat", "March Hair"],
        sections: ["TextureOverrideMarchBody"],
      },
    ]);
  });

  it("omits the focus action when conflicting Mod IDs are not present in the loaded list", () => {
    const report: ConflictReport = {
      conflicts: [{ hash: "deadbeef", mod_ids: ["x", "y"], sections: [] }],
      per_mod_count: { x: 1, y: 1 },
      omitted: [],
    };
    const result = explainIniConflicts({ kind: "fresh", value: report }, { kind: "pending" });
    expect(result).not.toBeNull();
    expect(result!.kind).toBe("conflict");
    expect(result!.action).toBeNull();
  });

  it("distinguishes partial conflicts with omitted Mods from complete conflicts", () => {
    const mods: Evidence<Mod[]> = {
      kind: "fresh",
      value: [
        makeMod({ id: "a", name: "Alpha" }),
        makeMod({ id: "b", name: "Beta" }),
        makeMod({ id: "c", name: "Gamma" }),
      ],
    };
    const report: ConflictReport = {
      conflicts: [{ hash: "11223344", mod_ids: ["a", "b"], sections: ["ResourceOverrideCap"] }],
      per_mod_count: { a: 1, b: 1 },
      omitted: [{ mod_id: "c", cause: "unestablished" }],
    };
    const result = explainIniConflicts({ kind: "fresh", value: report }, mods);
    expect(result).not.toBeNull();
    expect(result!.kind).toBe("conflict-partial");
    expect(result!.headline).toContain("partial check");
    expect(result!.headline).toContain("1 Mod could not be checked yet");
    expect(result!.omissions).toEqual([
      { modId: "c", modName: "Gamma", cause: "unestablished", reasonText: "deployment unestablished" },
    ]);
  });

  it("treats zero-conflict reports with omitted Mods as incomplete, never conflict-free", () => {
    const mods: Evidence<Mod[]> = {
      kind: "fresh",
      value: [makeMod({ id: "a", name: "Alpha" }), makeMod({ id: "b", name: "Beta" })],
    };
    const inFlight = explainIniConflicts(
      {
        kind: "fresh",
        value: { conflicts: [], per_mod_count: {}, omitted: [{ mod_id: "a", cause: "inFlight" }] },
      },
      mods,
    );
    expect(inFlight!.kind).toBe("incomplete");
    expect(inFlight!.tone).toBe("inconclusive");
    expect(inFlight!.headline).toContain("still finishing an enable or disable change");
    expect(inFlight!.action).toEqual({ kind: "retry", label: "Retry Conflict check" });

    const unestablished = explainIniConflicts(
      {
        kind: "fresh",
        value: {
          conflicts: [],
          per_mod_count: {},
          omitted: [{ mod_id: "b", cause: "unestablished" }],
        },
      },
      mods,
    );
    expect(unestablished!.kind).toBe("incomplete");
    expect(unestablished!.headline).toContain("deployment status is unverified");
    expect(unestablished!.action).toEqual({
      kind: "focus-mod",
      modId: "b",
      label: "Show Beta in list",
    });
  });

  it("reports no INI conflicts only when both reads are fresh and at least two scannable Mods are enabled", () => {
    const twoEnabled: Evidence<Mod[]> = {
      kind: "fresh",
      value: [makeMod({ id: "a", name: "Alpha" }), makeMod({ id: "b", name: "Beta" })],
    };
    const clear = explainIniConflicts({ kind: "fresh", value: emptyReport }, twoEnabled);
    expect(clear).not.toBeNull();
    expect(clear!.kind).toBe("no-conflicts");
    expect(clear!.tone).toBe("clear");
    expect(clear!.headline).toBe(
      "No INI conflicts found across 2 enabled Mods (3dmigoto INI resource hashes only).",
    );
    expect(clear!.action).toBeNull();

    // Fewer than two scannable enabled Mods must not claim conflict-free.
    const oneEnabled: Evidence<Mod[]> = {
      kind: "fresh",
      value: [
        makeMod({ id: "a", name: "Alpha", enabled: true }),
        makeMod({ id: "b", name: "Beta", enabled: false }),
      ],
    };
    expect(explainIniConflicts({ kind: "fresh", value: emptyReport }, oneEnabled)).toBeNull();

    // A recovering Mod does not count as scannable.
    const oneRecovering: Evidence<Mod[]> = {
      kind: "fresh",
      value: [
        makeMod({ id: "a", name: "Alpha", enabled: true }),
        makeMod({
          id: "b",
          name: "Beta",
          enabled: true,
          reinstallRecovery: {
            reason: "Locked",
            attemptedAt: "2026-12-31T00:00:00Z",
            attempts: 1,
            libraryPath: "C:/Library/srmi/b",
            stagedPath: "C:/Library/srmi/.stage",
            quarantinePath: "C:/Library/srmi/.old",
            junctionWithdrawn: true,
            junctionWithdrawalError: null,
          },
        }),
      ],
    };
    expect(explainIniConflicts({ kind: "fresh", value: emptyReport }, oneRecovering)).toBeNull();

    // Non-fresh Mod Library reading must not claim conflict-free.
    expect(
      explainIniConflicts(
        { kind: "fresh", value: emptyReport },
        { kind: "stale", value: twoEnabled.value, reason: "refresh-paused" },
      ),
    ).toBeNull();

    // Unsettled (in-flight refresh) reads must withhold the affirmative clear claim.
    expect(
      explainIniConflicts({ kind: "fresh", value: emptyReport }, twoEnabled, {
        readsSettled: false,
      }),
    ).toBeNull();
  });

  it("retains observed conflicts even while a background refresh is in flight", () => {
    const twoEnabled: Evidence<Mod[]> = {
      kind: "fresh",
      value: [makeMod({ id: "a", name: "Alpha" }), makeMod({ id: "b", name: "Beta" })],
    };
    const report: ConflictReport = {
      conflicts: [{ hash: "abcd1234", mod_ids: ["a", "b"], sections: ["TextureOverrideBody"] }],
      per_mod_count: { a: 1, b: 1 },
      omitted: [],
    };
    const result = explainIniConflicts({ kind: "fresh", value: report }, twoEnabled, {
      readsSettled: false,
    });
    expect(result).not.toBeNull();
    expect(result!.kind).toBe("conflict");
  });
});
