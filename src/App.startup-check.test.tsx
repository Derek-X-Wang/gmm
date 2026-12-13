import { screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { GameCode, GameSummary, StartupReconcileStatus } from "./api";
import { renderWithQuery } from "./test/harness";

// The startup link check as the main screen shows it. The backend publishes
// one status per pass (`get_startup_reconcile_status`); each test feeds the
// sequence a real pass would produce and asserts what the user can tell
// apart: still checking, skipped for a running game, failed outright,
// finished with a per-game failure, or finished with links GMM left alone.
// Only a completed pass with nothing to report may be silent.

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn().mockResolvedValue(() => {}) }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn() }));
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: vi.fn() }));
vi.mock("./diagnostics", () => ({ diagnosticsLogDir: vi.fn().mockResolvedValue("C:\\GMM\\logs"), exportDiagnosticsBundle: vi.fn() }));
vi.mock("./updater", () => {
  const idle = { kind: "idle" };
  return { updater: {
    getSnapshot: () => idle,
    subscribe: () => () => {},
    checkForUpdates: vi.fn(),
    install: vi.fn(),
    decline: vi.fn(),
    reportRestartError: vi.fn(),
  } };
});
vi.mock("./LoaderVersionNote", () => ({ LoaderVersionNote: () => null }));

const { default: App } = await import("./App");
const games: GameSummary[] = [
  { code: "gimi", displayName: "Genshin Impact" },
  { code: "srmi", displayName: "Honkai: Star Rail" },
];
let paths: Partial<Record<GameCode, string>>;
let failing: Record<string, unknown>;
let launches: unknown[];
/** Returned in order, one per poll; the last one repeats. */
let startupStatuses: StartupReconcileStatus[];

const checking = (): StartupReconcileStatus => ({
  finished: false, phase: "checking", failures: [], conflicts: [], skippedForGame: null, error: null,
});
const completed = (over: Partial<StartupReconcileStatus> = {}): StartupReconcileStatus => ({
  finished: true, phase: "completed", failures: [], conflicts: [], skippedForGame: null, error: null, ...over,
});

beforeEach(() => {
  invoke.mockReset();
  paths = { gimi: "C:\\Games\\GIMI", srmi: "C:\\Games\\SRMI" };
  failing = {};
  startupStatuses = [completed()];
  launches = [];
  invoke.mockImplementation(async (command: string, args?: { game: GameCode }) => {
    const failure = failing[args?.game ? `${command}:${args.game}` : command] ?? failing[command];
    if (failure !== undefined) throw failure;
    switch (command) {
      case "is_onboarding_complete": return { complete: true, skipped: false };
      case "list_supported_games": return games;
      case "get_game_install_path": return paths[args!.game] ?? null;
      case "get_game_path_status": return {
        game: args!.game, savedPath: paths[args!.game] ?? null,
        gamePath: { status: "readable" },
        modelImporter: { status: "noImporterEntriesFound", paths: ["d3dx.ini"] },
      };
      case "attention_status": return {
        safeToProceed: true, reinstalls: [], enabledTransitions: [], importerEvacuations: [],
        stagedLibraryOperations: [], sessionLaunches: [], activeSession: null,
        libraryAudits: [], libraryRootOverlaps: [], modPathOverlaps: [],
      };
      case "get_startup_reconcile_status": return startupStatuses.length > 1 ? startupStatuses.shift() : startupStatuses[0];
      case "check_importer_update": return { available: false, installedVersion: null, pinned: false };
      case "get_proxy_config": return { url: null, username: null, passwordSet: false };
      case "get_library_paths": return {
        defaultRoot: "C:\\GMM\\library", effectiveRoot: "C:\\GMM\\library",
        rootOverride: null, perGameOverrides: {}, perGameEffective: {},
      };
      case "detect_conflicts": return { conflicts: [], omitted: [], per_mod_count: {} };
      case "mod_updates_globally_enabled": return true;
      case "list_presets": return [];
      case "interrupted_session_launches": return launches;
      case "list_mods":
      case "list_mod_updates": return [];
      default: return null;
    }
  });
});

const statusReads = () =>
  invoke.mock.calls.filter(([command]) => command === "get_startup_reconcile_status").length;
const region = () => screen.findByRole("region", { name: "Startup game link check" });

it("says the check is still running, then goes quiet when it completes with nothing to report", async () => {
  startupStatuses = [checking()];
  renderWithQuery(<App />);

  // Past the first render's pending read: the backend has answered "checking"
  // at least twice, so this is what a fresh in-progress reply shows.
  await waitFor(() => expect(statusReads()).toBeGreaterThanOrEqual(2));
  expect(await region()).toHaveTextContent("Checking your game links at startup…");
  startupStatuses = [completed()];
  await waitFor(() =>
    expect(screen.queryByRole("region", { name: "Startup game link check" })).not.toBeInTheDocument(),
  );
});

it("says the check was skipped for a running game instead of reading as all clear", async () => {
  startupStatuses = [completed({ phase: "skippedForSession", skippedForGame: "srmi" })];
  renderWithQuery(<App />);

  const panel = await region();
  await waitFor(() => expect(panel).toHaveTextContent(/skipped the startup game link check/i));
  expect(panel).toHaveTextContent("Honkai: Star Rail (SRMI) was running");
  expect(panel).toHaveTextContent("No game links were checked or changed.");
  expect(panel).not.toHaveTextContent(/Checking your game links/);
});

it("says the whole check failed, with its reason and what may have changed", async () => {
  startupStatuses = [completed({ phase: "failed", error: "database is locked" })];
  renderWithQuery(<App />);

  const panel = await region();
  await waitFor(() => expect(panel).toHaveTextContent("GMM could not check your game links at startup."));
  const alert = screen.getByText("GMM could not check your game links at startup.").closest('[role="alert"]');
  expect(alert).toHaveTextContent("database is locked");
  expect(alert).toHaveTextContent(/may already have had links repaired; the rest were not checked/);
});

it("names the game and Mod of every link GMM left alone, by name or by folder", async () => {
  startupStatuses = [completed({
    conflicts: [
      { game: "gimi", modId: "01A", modName: "Raiden Outfit", link: "C:\\Games\\GIMI\\Mods\\Raiden Outfit", expectedTarget: "C:\\GMM\\library\\gimi\\01A" },
      { game: "srmi", modId: "01B", modName: null, link: "C:\\Games\\SRMI\\Mods\\Kafka Hair", expectedTarget: "C:\\GMM\\library\\srmi\\01B" },
    ],
  })];
  renderWithQuery(<App />);

  const panel = await region();
  await waitFor(() => expect(panel).toHaveTextContent("GMM found game links it did not change."));
  const items = Array.from(panel.querySelectorAll("li")).map((li) => li.textContent);
  expect(items).toEqual([
    "Genshin Impact (GIMI): Raiden Outfit — C:\\Games\\GIMI\\Mods\\Raiden Outfit",
    "Honkai: Star Rail (SRMI): Kafka Hair — C:\\Games\\SRMI\\Mods\\Kafka Hair",
  ]);
  expect(panel).toHaveTextContent(/never replaces a link that points to another folder/);
});

it("shows a partial failure and another game's link conflicts together, without claiming the failed game is unchanged", async () => {
  startupStatuses = [checking(), completed({
    failures: [{ game: "gimi", kind: "other", error: "Access is denied." }],
    conflicts: [
      { game: "srmi", modId: "01B", modName: "Kafka Hair", link: "C:\\Games\\SRMI\\Mods\\Kafka Hair", expectedTarget: "C:\\GMM\\library\\srmi\\01B" },
    ],
  })];
  renderWithQuery(<App />);

  const panel = await region();
  await waitFor(() => expect(panel).toHaveTextContent("GMM could not finish checking your game links at startup."));
  expect(panel).toHaveTextContent("Genshin Impact (GIMI): Access is denied.");
  expect(panel).toHaveTextContent(/links checked before the error may already have been repaired/);
  expect(panel).not.toHaveTextContent(/left unchanged/i);
  expect(panel).toHaveTextContent("GMM found game links it did not change.");
  expect(panel).toHaveTextContent("Honkai: Star Rail (SRMI): Kafka Hair");
});

it("fails closed instead of crashing on a finished reply without a phase or lists", async () => {
  // The shape before phases existed: no `phase`, no `conflicts`.
  startupStatuses = [{ finished: true, failures: [{ game: "gimi", kind: "other", error: "Access is denied." }] } as unknown as StartupReconcileStatus];
  renderWithQuery(<App />);

  const panel = await region();
  await waitFor(() => expect(panel).toHaveTextContent(/could not confirm that your game links were checked/));
  expect(panel).toHaveTextContent("Genshin Impact (GIMI): Access is denied.");
  expect(screen.getByRole("tab", { name: "Genshin Impact" })).toBeVisible();
});

it("does not read a finished reply with an unknown phase as all clear", async () => {
  startupStatuses = [{ ...completed(), phase: "somethingNew" as StartupReconcileStatus["phase"] }];
  renderWithQuery(<App />);

  const panel = await region();
  await waitFor(() => expect(panel).toHaveTextContent(/could not confirm that your game links were checked/));
});

it("falls back to the link folder and a stated reason when names or reasons are blank", async () => {
  startupStatuses = [completed({
    phase: "failed", error: "  ",
    conflicts: [{ game: "gimi", modId: "01A", modName: "", link: "C:\\Games\\GIMI\\Mods\\Raiden Outfit", expectedTarget: "C:\\GMM\\library\\gimi\\01A" }],
  })];
  renderWithQuery(<App />);

  const panel = await region();
  await waitFor(() => expect(panel).toHaveTextContent("No reason was reported."));
  expect(panel).toHaveTextContent("Genshin Impact (GIMI): Raiden Outfit — C:\\Games\\GIMI\\Mods\\Raiden Outfit");
});

// A `completed` reply proves a clean check only when it reports both lists.
// `failures` and `conflicts` are left out by deleting them from a real reply.
function completedWithout(lists: Array<"failures" | "conflicts">, over: Partial<StartupReconcileStatus> = {}) {
  const reply: Partial<StartupReconcileStatus> = completed(over);
  for (const list of lists) delete reply[list];
  return reply as StartupReconcileStatus;
}
const raidenConflict = {
  game: "gimi" as const, modId: "01A", modName: "Raiden Outfit",
  link: "C:\\Games\\GIMI\\Mods\\Raiden Outfit", expectedTarget: "C:\\GMM\\library\\gimi\\01A",
};

for (const [label, missing] of [
  ["both lists", ["failures", "conflicts"]],
  ["the failures list", ["failures"]],
  ["the conflicts list", ["conflicts"]],
] as const) {
  it(`does not read a completed reply without ${label} as all clear`, async () => {
    startupStatuses = [completedWithout([...missing])];
    renderWithQuery(<App />);

    const panel = await region();
    await waitFor(() => expect(panel).toHaveTextContent(/could not confirm that your game links were checked/));
    expect(panel).toHaveTextContent("The check finished without reporting all of its results.");
  });
}

it("keeps the conflicts a completed reply did report when its failures list is missing", async () => {
  startupStatuses = [completedWithout(["failures"], { conflicts: [raidenConflict] })];
  renderWithQuery(<App />);

  const panel = await region();
  await waitFor(() => expect(panel).toHaveTextContent(/could not confirm that your game links were checked/));
  expect(panel).toHaveTextContent("GMM found game links it did not change.");
  expect(panel).toHaveTextContent("Genshin Impact (GIMI): Raiden Outfit — C:\\Games\\GIMI\\Mods\\Raiden Outfit");
});

it("keeps the failures a completed reply did report when its conflicts list is missing", async () => {
  startupStatuses = [completedWithout(["conflicts"], { failures: [{ game: "gimi", kind: "other", error: "Access is denied." }] })];
  renderWithQuery(<App />);

  const panel = await region();
  await waitFor(() => expect(panel).toHaveTextContent(/could not confirm that your game links were checked/));
  expect(panel).toHaveTextContent("GMM could not finish checking your game links at startup.");
  expect(panel).toHaveTextContent("Genshin Impact (GIMI): Access is denied.");
});

it("stays silent on a completed reply with both lists present and empty", async () => {
  startupStatuses = [completed()];
  renderWithQuery(<App />);

  await screen.findAllByRole("tab");
  await waitFor(() => expect(statusReads()).toBeGreaterThanOrEqual(1));
  await waitFor(() =>
    expect(screen.queryByRole("region", { name: "Startup game link check" })).not.toBeInTheDocument(),
  );
});
