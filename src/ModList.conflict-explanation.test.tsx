import { onlineManager } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ConflictReport, GameCode, GameSummary } from "./api";
import { makeQueryClient, renderWithQuery } from "./test/harness";

const { invoke, openDialog } = vi.hoisted(() => ({ invoke: vi.fn(), openDialog: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: openDialog }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn().mockResolvedValue(() => {}) }));
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: vi.fn() }));
vi.mock("./diagnostics", () => ({ diagnosticsLogDir: vi.fn().mockResolvedValue("C:/GMM/logs"), exportDiagnosticsBundle: vi.fn() }));
vi.mock("./updater", () => {
  const idle = { kind: "idle" };
  return {
    updater: {
      getSnapshot: () => idle,
      subscribe: () => () => {},
      checkForUpdates: vi.fn(),
      install: vi.fn(),
      decline: vi.fn(),
    },
  };
});
vi.mock("./LoaderVersionNote", () => ({ LoaderVersionNote: () => null }));

const { ModList } = await import("./ModList");
const { default: App } = await import("./App");

const makeRawMod = (id: string, name: string, enabled = true, extra: Record<string, unknown> = {}) => ({
  id,
  game: "srmi",
  name,
  source: "local",
  library_path: `C:/Library/srmi/${id}`,
  enabled,
  gamebanana_id: null,
  source_url: null,
  version: null,
  reinstall_recovery: null,
  enabled_transition_recovery: null,
  ...extra,
});

let modsResponse: () => unknown;
let conflictsResponse: () => unknown;
let variantsResponse: (args?: { modId?: string }) => unknown;
let modUpdatesResponse: () => unknown;
let setModEnabledImpl: (args: { id: string; enabled: boolean; game: string }) => unknown;
let setActiveVariantImpl: (args: { modId: string; variantId: string; game: string }) => unknown;
let applyModUpdateImpl: (args: { modId: string }) => unknown;

beforeEach(() => {
  modsResponse = () => [makeRawMod("mod-a", "March Coat"), makeRawMod("mod-b", "March Hair")];
  conflictsResponse = () => ({ conflicts: [], omitted: [], per_mod_count: {} } satisfies ConflictReport);
  variantsResponse = () => ({ variants: [], activeVariantId: null });
  modUpdatesResponse = () => [];
  setModEnabledImpl = () => null;
  setActiveVariantImpl = () => null;
  applyModUpdateImpl = () => null;
  invoke.mockReset().mockImplementation(async (command: string, args?: unknown) => {
    switch (command) {
      case "list_mods":
        return modsResponse();
      case "detect_conflicts":
        return conflictsResponse();
      case "list_variants":
        return variantsResponse(args as { modId?: string } | undefined);
      case "list_mod_updates":
        return modUpdatesResponse();
      case "set_mod_enabled":
        return setModEnabledImpl(args as { id: string; enabled: boolean; game: string });
      case "set_active_variant":
        return setActiveVariantImpl(args as { modId: string; variantId: string; game: string });
      case "apply_mod_update":
        return applyModUpdateImpl(args as { modId: string });
      default:
        return null;
    }
  });
});

afterEach(() => {
  onlineManager.setOnline(true);
});

function renderModList() {
  const client = makeQueryClient();
  client.setDefaultOptions({ queries: { retry: false, staleTime: 30_000 }, mutations: { retry: false } });
  return renderWithQuery(<ModList game="srmi" displayName="Honkai: Star Rail" />, { client });
}

it("explains an observed INI conflict, keeps technical hashes collapsed, and focuses the Mod row without mutating", async () => {
  conflictsResponse = () => ({
    conflicts: [
      {
        hash: "9f8e7d6c",
        mod_ids: ["mod-a", "mod-b"],
        sections: ["TextureOverrideMarchBody"],
      },
    ],
    per_mod_count: { "mod-a": 1, "mod-b": 1 },
    omitted: [],
  } satisfies ConflictReport);

  const { container } = renderModList();
  const summary = await waitFor(() => {
    const node = container.querySelector('[data-conflict-outcome="conflict"]');
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });

  expect(summary).toHaveTextContent(
    "INI conflict: “March Coat” and “March Hair” override the same 3dmigoto INI resource. GMM does not pick a winner—disable one Mod if visuals clash.",
  );

  // Technical hash and INI section stay collapsed inside details by default.
  const details = summary.querySelector("details")!;
  expect(details).not.toHaveAttribute("open");
  expect(within(summary).getByText(/Hash 9f8e7d6c/)).not.toBeVisible();

  // Safe read-only next action focuses the affected Mod row without modifying it.
  const action = within(summary).getByRole("button", { name: "Show March Coat in list" });
  await userEvent.click(action);
  const row = screen.getByRole("listitem", { name: "March Coat" });
  expect(row).toHaveFocus();
  expect(row).toHaveClass("mods__row--conflict-focus");
  expect(within(summary).getByRole("status")).toHaveTextContent(
    "Focused March Coat in the Mod list. No Mod settings were changed.",
  );
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "set_mod_enabled")).toHaveLength(0);

  // Expanding details reveals raw hash, INI section, and explicit 3dmigoto INI scope.
  await userEvent.click(within(summary).getByText("Conflict evidence"));
  expect(details).toHaveAttribute("open");
  expect(within(details).getByText(/Hash 9f8e7d6c \(TextureOverrideMarchBody\): March Coat, March Hair/)).toBeVisible();
  expect(within(details).getByText(/3dmigoto INI files/)).toBeVisible();
});

it("shows a scoped no-conflicts summary with no action button when two or more enabled Mods are cleanly scanned", async () => {
  const { container } = renderModList();
  const summary = await waitFor(() => {
    const node = container.querySelector('[data-conflict-outcome="no-conflicts"]');
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });

  expect(summary).toHaveTextContent(
    "No INI conflicts found across 2 enabled Mods (3dmigoto INI resource hashes only).",
  );
  expect(within(summary).queryByRole("button")).not.toBeInTheDocument();
  const details = summary.querySelector("details")!;
  expect(details).not.toHaveAttribute("open");
  await userEvent.click(within(summary).getByText("Conflict evidence"));
  expect(details).toHaveAttribute("open");
  expect(within(details).getByText(/Disabled Mods and non-INI files are not checked/)).toBeVisible();
});

it("never claims no conflicts while the conflict check is pending or when fewer than two Mods are enabled", async () => {
  let finishConflicts!: (report: ConflictReport) => void;
  conflictsResponse = () => new Promise<ConflictReport>((resolve) => { finishConflicts = resolve; });
  const { container } = renderModList();

  await screen.findByText("March Coat");
  expect(container.querySelector("[data-conflict-outcome]")).toBeNull();
  expect(screen.queryByText(/No INI conflicts found/i)).not.toBeInTheDocument();

  await act(async () => finishConflicts({ conflicts: [], omitted: [], per_mod_count: {} }));
  await waitFor(() => expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).not.toBeNull());

  // Re-render with only one enabled Mod: must not claim conflict-free.
  modsResponse = () => [
    makeRawMod("mod-a", "March Coat", true),
    makeRawMod("mod-b", "March Hair", false),
  ];
  const singleView = renderModList();
  await within(singleView.container).findByText("March Coat");
  await waitFor(() => expect(invoke).toHaveBeenCalledWith("detect_conflicts", { game: "srmi" }));
  expect(singleView.container.querySelector("[data-conflict-outcome]")).toBeNull();
});

it("distinguishes unavailable and stale conflict readings from no conflicts and retries read-only", async () => {
  let fail = true;
  conflictsResponse = () => {
    if (fail) throw new Error("INI folder unreadable");
    return { conflicts: [], omitted: [], per_mod_count: {} } satisfies ConflictReport;
  };

  const { container, client } = renderModList();
  const unavailable = await waitFor(() => {
    const node = container.querySelector('[data-conflict-outcome="unavailable"]');
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });
  expect(unavailable).toHaveTextContent(/INI conflict check unavailable/);
  expect(screen.queryByText(/No INI conflicts found/i)).not.toBeInTheDocument();

  // Retry read-only succeeds and transitions to no-conflicts.
  fail = false;
  await userEvent.click(within(unavailable).getByRole("button", { name: "Retry Conflict check" }));
  await waitFor(() => expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).not.toBeNull());

  // Pause refresh -> stale reading must withdraw no-conflicts claim.
  onlineManager.setOnline(false);
  await act(() => client.invalidateQueries({ queryKey: ["conflicts", "srmi"] }));
  const stale = await waitFor(() => {
    const node = container.querySelector('[data-conflict-outcome="stale"]');
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });
  expect(stale).toHaveTextContent(/Previous INI conflict check is out of date/);
  expect(stale).toHaveTextContent(/not a current “no conflicts” result/);
  expect(within(stale).getByRole("button", { name: "Retry Conflict check" })).toBeVisible();
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "set_mod_enabled")).toHaveLength(0);
});

it("distinguishes incomplete scans caused by omitted Mods and focuses an unestablished Mod read-only", async () => {
  conflictsResponse = () => ({
    conflicts: [],
    per_mod_count: {},
    omitted: [{ mod_id: "mod-b", cause: "unestablished" }],
  } satisfies ConflictReport);

  const { container } = renderModList();
  const summary = await waitFor(() => {
    const node = container.querySelector('[data-conflict-outcome="incomplete"]');
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });
  expect(summary).toHaveTextContent(/INI conflict check incomplete/);
  expect(summary).toHaveTextContent(/deployment status is unverified/);
  expect(screen.queryByText(/No INI conflicts found/i)).not.toBeInTheDocument();

  await userEvent.click(within(summary).getByRole("button", { name: "Show March Hair in list" }));
  expect(screen.getByRole("listitem", { name: "March Hair" })).toHaveFocus();
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "set_mod_enabled")).toHaveLength(0);
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const sampleConflict: ConflictReport = {
  conflicts: [
    {
      hash: "c0ffee42",
      mod_ids: ["mod-a", "mod-b"],
      sections: ["TextureOverrideMarchBody"],
    },
  ],
  per_mod_count: { "mod-a": 1, "mod-b": 1 },
  omitted: [],
};

it("withholds no-conflicts while a cached Conflict reading refreshes after enabling a Mod, then shows the fresh result", async () => {
  let modBEnabled = false;
  modsResponse = () => [
    makeRawMod("mod-a", "March Coat", true),
    makeRawMod("mod-b", "March Hair", modBEnabled),
  ];
  setModEnabledImpl = ({ id, enabled }) => {
    if (id === "mod-b") modBEnabled = enabled;
    return null;
  };

  let scanCount = 0;
  let secondScan = deferred<ConflictReport>();
  conflictsResponse = () => {
    scanCount += 1;
    if (scanCount === 1) return { conflicts: [], omitted: [], per_mod_count: {} } satisfies ConflictReport;
    return secondScan.promise;
  };

  const { container } = renderModList();
  const modBRow = await screen.findByRole("listitem", { name: "March Hair" });
  await waitFor(() => expect(scanCount).toBe(1));
  expect(container.querySelector("[data-conflict-outcome]")).toBeNull();

  // Enable Mod B: list_mods returns 2 enabled Mods while detect_conflicts #2 stays open.
  await userEvent.click(within(modBRow).getByRole("checkbox", { name: "Disabled" }));
  await waitFor(() => expect(within(modBRow).getByRole("checkbox", { name: "Enabled" })).toBeChecked());
  await waitFor(() => expect(scanCount).toBe(2));

  // Cached empty ConflictReport must not produce a green no-conflicts claim while scan #2 is pending.
  expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).toBeNull();
  expect(screen.queryByText(/No INI conflicts found/i)).not.toBeInTheDocument();

  // Resolving scan #2 with the real overlap surfaces the conflict and keeps the action read-only.
  await act(async () => secondScan.resolve(sampleConflict));
  const summary = await waitFor(() => {
    const node = container.querySelector('[data-conflict-outcome="conflict"]');
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });
  expect(summary).toHaveTextContent(/“March Coat” and “March Hair”/);
  const callsBeforeClick = invoke.mock.calls.filter(([cmd]) => cmd === "set_mod_enabled").length;
  await userEvent.click(within(summary).getByRole("button", { name: "Show March Coat in list" }));
  expect(screen.getByRole("listitem", { name: "March Coat" })).toHaveFocus();
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "set_mod_enabled")).toHaveLength(callsBeforeClick);

  // Also verify honest eventual no-conflicts once a same-state clean rescan settles.
  secondScan = deferred<ConflictReport>();
  await userEvent.click(within(modBRow).getByRole("checkbox", { name: "Enabled" }));
  await waitFor(() => expect(within(modBRow).getByRole("checkbox", { name: "Disabled" })).not.toBeChecked());
  await act(async () => secondScan.resolve({ conflicts: [], omitted: [], per_mod_count: {} }));

  const cleanScan = deferred<ConflictReport>();
  conflictsResponse = () => cleanScan.promise;
  await userEvent.click(within(modBRow).getByRole("checkbox", { name: "Disabled" }));
  await waitFor(() => expect(within(modBRow).getByRole("checkbox", { name: "Enabled" })).toBeChecked());
  expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).toBeNull();

  await act(async () => cleanScan.resolve({ conflicts: [], omitted: [], per_mod_count: {} }));
  await waitFor(() => expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).not.toBeNull());
});

it("drops a pre-change first Conflict scan when a Mod is enabled while the first scan is still pending", async () => {
  let modBEnabled = false;
  modsResponse = () => [
    makeRawMod("mod-a", "March Coat", true),
    makeRawMod("mod-b", "March Hair", modBEnabled),
  ];
  setModEnabledImpl = ({ id, enabled }) => {
    if (id === "mod-b") modBEnabled = enabled;
    return null;
  };

  const scans: ReturnType<typeof deferred<ConflictReport>>[] = [];
  conflictsResponse = () => {
    const d = deferred<ConflictReport>();
    scans.push(d);
    return d.promise;
  };

  const { container } = renderModList();
  const modBRow = await screen.findByRole("listitem", { name: "March Hair" });
  await waitFor(() => expect(scans).toHaveLength(1));

  // Enable Mod B before the Game's first detect_conflicts call finishes.
  await userEvent.click(within(modBRow).getByRole("checkbox", { name: "Disabled" }));
  await waitFor(() => expect(within(modBRow).getByRole("checkbox", { name: "Enabled" })).toBeChecked());
  await waitFor(() => expect(scans).toHaveLength(2));

  // Resolve the older pre-change first scan as empty: it must NOT win or show no-conflicts.
  await act(async () => {
    scans[0].resolve({ conflicts: [], omitted: [], per_mod_count: {} });
    await Promise.resolve();
  });
  expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).toBeNull();
  expect(screen.queryByText(/No INI conflicts found/i)).not.toBeInTheDocument();

  // Resolving the post-change second scan publishes the fresh conflict.
  await act(async () => scans[1].resolve(sampleConflict));
  await waitFor(() => expect(container.querySelector('[data-conflict-outcome="conflict"]')).not.toBeNull());
});

it("cancels pre-change scans and withholds no-conflicts across a Variant switch", async () => {
  let activeVariantId = "Red";
  variantsResponse = (args) =>
    args?.modId === "mod-a"
      ? {
          variants: ["Red", "Blue"].map((name) => ({ id: name, mod_id: "mod-a", name, subpath: name })),
          activeVariantId,
        }
      : { variants: [], activeVariantId: null };
  setActiveVariantImpl = ({ variantId }) => {
    activeVariantId = variantId;
    return null;
  };

  const scans: ReturnType<typeof deferred<ConflictReport>>[] = [];
  conflictsResponse = () => {
    const d = deferred<ConflictReport>();
    scans.push(d);
    return d.promise;
  };

  const { container } = renderModList();
  const blueRadio = await screen.findByRole("radio", { name: "Blue" });
  await waitFor(() => expect(scans).toHaveLength(1));

  // Switch Variant while first scan is still pending: old empty scan must be dropped.
  await userEvent.click(blueRadio);
  await waitFor(() => expect(scans).toHaveLength(2));
  await act(async () => {
    scans[0].resolve({ conflicts: [], omitted: [], per_mod_count: {} });
    await Promise.resolve();
  });
  expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).toBeNull();

  // Settle scan #2 cleanly, then switch back to Red and hold scan #3 open: green claim must withdraw.
  await act(async () => scans[1].resolve({ conflicts: [], omitted: [], per_mod_count: {} }));
  await waitFor(() => expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).not.toBeNull());

  const redRadio = await screen.findByRole("radio", { name: "Red" });
  await userEvent.click(redRadio);
  await waitFor(() => expect(scans).toHaveLength(3));
  expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).toBeNull();

  await act(async () => scans[2].resolve(sampleConflict));
  await waitFor(() => expect(container.querySelector('[data-conflict-outcome="conflict"]')).not.toBeNull());
});

it("cancels pre-change scans and withholds no-conflicts after a Mod update changes Mod files", async () => {
  modsResponse = () => [
    makeRawMod("mod-a", "March Coat", true, {
      source: "gamebanana",
      gamebanana_id: 42,
      source_url: "https://gamebanana.com/mods/42",
      version: "1.0",
    }),
    makeRawMod("mod-b", "March Hair", true),
  ];
  modUpdatesResponse = () => [
    {
      modId: "mod-a",
      name: "March Coat",
      installedVersion: "1.0",
      upstreamVersion: "2.0",
      upstreamAhead: true,
      updateCheckEnabled: true,
    },
  ];

  const scans: ReturnType<typeof deferred<ConflictReport>>[] = [];
  conflictsResponse = () => {
    const d = deferred<ConflictReport>();
    scans.push(d);
    return d.promise;
  };

  const { container } = renderModList();
  const updateBtn = await screen.findByRole("button", { name: "Update → 2.0" });
  await waitFor(() => expect(scans).toHaveLength(1));

  await userEvent.click(updateBtn);
  await waitFor(() => expect(scans).toHaveLength(2));

  // Pre-update empty scan must not publish a false no-conflicts claim.
  await act(async () => {
    scans[0].resolve({ conflicts: [], omitted: [], per_mod_count: {} });
    await Promise.resolve();
  });
  expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).toBeNull();

  // Post-update scan publishes the observed conflict.
  await act(async () => scans[1].resolve(sampleConflict));
  await waitFor(() => expect(container.querySelector('[data-conflict-outcome="conflict"]')).not.toBeNull());
});

it("cancelling one Game's Conflict scan on enable does not disrupt another Game's in-flight scan", async () => {
  let modBEnabled = false;
  modsResponse = () => [
    makeRawMod("mod-a", "March Coat", true),
    makeRawMod("mod-b", "March Hair", modBEnabled),
  ];
  setModEnabledImpl = ({ id, enabled }) => {
    if (id === "mod-b") modBEnabled = enabled;
    return null;
  };

  const srmiScans: ReturnType<typeof deferred<ConflictReport>>[] = [];
  conflictsResponse = () => {
    const d = deferred<ConflictReport>();
    srmiScans.push(d);
    return d.promise;
  };

  const { client } = renderModList();
  const otherGameScan = deferred<ConflictReport>();
  const otherGamePromise = client.fetchQuery({
    queryKey: ["conflicts", "gimi"],
    queryFn: () => otherGameScan.promise,
  });

  const modBRow = await screen.findByRole("listitem", { name: "March Hair" });
  await waitFor(() => expect(srmiScans).toHaveLength(1));

  await userEvent.click(within(modBRow).getByRole("checkbox", { name: "Disabled" }));
  await waitFor(() => expect(srmiScans).toHaveLength(2));

  // The other Game's in-flight scan was never cancelled and resolves intact.
  const otherReport: ConflictReport = { conflicts: [], omitted: [], per_mod_count: {} };
  await act(async () => otherGameScan.resolve(otherReport));
  await expect(otherGamePromise).resolves.toEqual(otherReport);
  expect(client.getQueryData(["conflicts", "gimi"])).toEqual(otherReport);
});

it("withholds no-conflicts immediately when returning to a previously read Game whose Conflicts are rescanning", async () => {
  const games: GameSummary[] = [
    { code: "gimi", displayName: "Genshin Impact" },
    { code: "srmi", displayName: "Honkai: Star Rail" },
  ];
  const gimiMods = [
    { ...makeRawMod("gimi-a", "Amber Cloak", true), game: "gimi", library_path: "C:/Library/gimi/gimi-a" },
    { ...makeRawMod("gimi-b", "Amber Hat", true), game: "gimi", library_path: "C:/Library/gimi/gimi-b" },
  ];
  const srmiMods = [makeRawMod("srmi-a", "March Coat", false)];
  let gimiConflictCalls = 0;
  let gimiRescan = deferred<ConflictReport>();

  invoke.mockReset().mockImplementation(async (command: string, args?: { game?: GameCode }) => {
    switch (command) {
      case "is_onboarding_complete":
        return { complete: true, skipped: false };
      case "list_supported_games":
        return games;
      case "get_game_install_path":
        return args?.game === "gimi" ? "C:/Genshin" : "C:/StarRail";
      case "get_game_path_status":
        return {
          game: args?.game ?? "gimi",
          savedPath: args?.game === "gimi" ? "C:/Genshin" : "C:/StarRail",
          gamePath: { status: "readable" },
          modelImporter: { status: "noImporterEntriesFound", paths: ["d3dx.ini"] },
        };
      case "attention_status":
        return {
          safeToProceed: true,
          reinstalls: [],
          enabledTransitions: [],
          importerEvacuations: [],
          stagedLibraryOperations: [],
          sessionLaunches: [],
          activeSession: null,
          libraryAudits: [],
          libraryRootOverlaps: [],
          modPathOverlaps: [],
        };
      case "get_startup_reconcile_status":
        return { finished: true, phase: "completed", failures: [], conflicts: [], skippedForGame: null, error: null };
      case "check_importer_update":
        return { available: false, installedVersion: null, pinned: false };
      case "get_proxy_config":
        return { url: null, username: null, passwordSet: false };
      case "get_library_paths":
        return {
          defaultRoot: "C:/GMM/library",
          effectiveRoot: "C:/GMM/library",
          rootOverride: null,
          perGameOverrides: {},
          perGameEffective: {},
        };
      case "mod_updates_globally_enabled":
        return true;
      case "interrupted_session_launches":
      case "list_presets":
      case "list_mod_updates":
        return [];
      case "list_variants":
        return { variants: [], activeVariantId: null };
      case "current_session":
      case "get_importer_evacuation_recovery":
        return null;
      case "list_mods":
        return args?.game === "gimi" ? gimiMods : srmiMods;
      case "detect_conflicts":
        if (args?.game === "gimi") {
          gimiConflictCalls += 1;
          if (gimiConflictCalls === 1) {
            return { conflicts: [], omitted: [], per_mod_count: {} } satisfies ConflictReport;
          }
          return gimiRescan.promise;
        }
        return { conflicts: [], omitted: [], per_mod_count: {} } satisfies ConflictReport;
      default:
        return null;
    }
  });

  const client = makeQueryClient();
  client.setDefaultOptions({ queries: { retry: false, staleTime: 30_000 }, mutations: { retry: false } });
  const { container } = renderWithQuery(<App />, { client });

  // 1. Game A (Genshin Impact) settles with a genuine clean scan across 2 enabled Mods.
  await waitFor(() =>
    expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).not.toBeNull(),
  );
  expect(gimiConflictCalls).toBe(1);

  // 2. Switch to Game B (Honkai: Star Rail) via the normal App tab control.
  await userEvent.click(screen.getByRole("tab", { name: "Honkai: Star Rail" }));
  await screen.findByRole("listitem", { name: "March Coat" });

  // 3. Invalidate Game A's Conflicts while Game A is inactive (leaving Game A's Mods fresh).
  await act(async () => {
    await client.invalidateQueries({ queryKey: ["conflicts", "gimi"] });
  });
  expect(gimiConflictCalls).toBe(1);

  // 4. Return to Game A via the normal App tab while Game A's rescan stays open.
  await userEvent.click(screen.getByRole("tab", { name: "Genshin Impact" }));
  await screen.findByRole("listitem", { name: "Amber Cloak" });
  await waitFor(() => expect(gimiConflictCalls).toBe(2));

  // Must NOT show the old green no-conflicts text while the revisit rescan is pending.
  expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).toBeNull();
  expect(screen.queryByText(/No INI conflicts found/i)).not.toBeInTheDocument();

  // 5. Resolving the up-to-date rescan publishes the new conflicting result.
  await act(async () => {
    gimiRescan.resolve({
      conflicts: [
        {
          hash: "faceb00c",
          mod_ids: ["gimi-a", "gimi-b"],
          sections: ["TextureOverrideAmberCloak"],
        },
      ],
      per_mod_count: { "gimi-a": 1, "gimi-b": 1 },
      omitted: [],
    });
  });
  const conflict = await waitFor(() => {
    const node = container.querySelector('[data-conflict-outcome="conflict"]');
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });
  expect(conflict).toHaveTextContent(/“Amber Cloak” and “Amber Hat”/);

  // 6. And when a later revisit rescan settles genuinely clean, no-conflicts returns honestly.
  gimiRescan = deferred<ConflictReport>();
  await userEvent.click(screen.getByRole("tab", { name: "Honkai: Star Rail" }));
  await screen.findByRole("listitem", { name: "March Coat" });
  await act(async () => {
    await client.invalidateQueries({ queryKey: ["conflicts", "gimi"] });
  });
  await userEvent.click(screen.getByRole("tab", { name: "Genshin Impact" }));
  await waitFor(() => expect(gimiConflictCalls).toBe(3));
  await act(async () => {
    gimiRescan.resolve({ conflicts: [], omitted: [], per_mod_count: {} });
  });
  await waitFor(() =>
    expect(container.querySelector('[data-conflict-outcome="no-conflicts"]')).not.toBeNull(),
  );
});
