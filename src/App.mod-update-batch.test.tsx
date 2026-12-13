import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { renderWithQuery } from "./test/harness";
import type { GameCode, GameSummary, ModUpdateBatchReport, ModUpdateProgress, ModUpdateRow } from "./api";

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn().mockResolvedValue(() => {}) }));
vi.mock("@tauri-apps/api/core", () => ({ invoke, Channel: class { onmessage?: (event: ModUpdateProgress) => void } }));
vi.mock("@tauri-apps/api/event", () => ({ listen }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn() }));
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: vi.fn() }));
vi.mock("./updater", () => {
  const idle = { kind: "idle" };
  return { updater: {
    getSnapshot: () => idle, subscribe: () => () => {}, checkForUpdates: vi.fn(),
    install: vi.fn(), decline: vi.fn(), reportRestartError: vi.fn(),
  } };
});
vi.mock("./LoaderVersionNote", () => ({ LoaderVersionNote: () => null }));
const { default: App } = await import("./App");

const games: GameSummary[] = [
  { code: "gimi", displayName: "Genshin Impact" },
  { code: "srmi", displayName: "Honkai: Star Rail" },
];
const paths: Partial<Record<GameCode, string>> = { gimi: "C:\\Genshin", srmi: "C:\\StarRail" };
const row = (game: GameCode, name: string): ModUpdateRow => ({
  modId: `${game}-${name}`, name, installedVersion: "1", upstreamVersion: "2", upstreamAhead: true, updateCheckEnabled: true,
});
const updates: Record<string, ModUpdateRow[]> = {
  gimi: [row("gimi", "First"), row("gimi", "Current"), row("gimi", "Later")],
  srmi: [row("srmi", "Rail")],
};
let progress: ((event: ModUpdateProgress) => void) | undefined;
let finish: (report: ModUpdateBatchReport) => void;

beforeEach(() => {
  progress = undefined;
  vi.stubGlobal("scrollTo", vi.fn());
  invoke.mockReset().mockImplementation(async (command: string, args?: {
    game: GameCode; batchId: string; onProgress: { onmessage: (event: ModUpdateProgress) => void };
  }) => {
    switch (command) {
      case "is_onboarding_complete": return { complete: true, skipped: false };
      case "list_supported_games": return games;
      case "get_game_install_path": return paths[args!.game] ?? null;
      case "check_importer_update": return { available: false, installedVersion: null, pinned: false };
      case "detect_conflicts": return { conflicts: [], omitted: [], per_mod_count: {} };
      case "mod_updates_globally_enabled": return true;
      case "list_mod_updates": return updates[args!.game];
      case "list_presets":
      case "list_mods":
      case "interrupted_session_launches": return [];
      case "apply_all_mod_updates":
        progress = args!.onProgress.onmessage;
        return new Promise<ModUpdateBatchReport>((resolve) => { finish = resolve; });
      case "stop_mod_update_batch": return null;
      default: return null;
    }
  });
});

const calls = (command: string) => invoke.mock.calls.filter(([name]) => name === command);
const panel = () => screen.getByRole("heading", { name: /^Mod updates/ }).closest("section")!;
const tab = (name: string) => screen.getByRole("tab", { name });

it("keeps a running batch visible and stoppable after switching Games through the tabs", async () => {
  renderWithQuery(<App />);
  await waitFor(() => expect(tab("Genshin Impact")).toHaveAttribute("aria-selected", "true"));
  const apply = await within(panel()).findByRole("button", { name: "Apply all Mod updates" });
  await waitFor(() => expect(apply).toBeEnabled());
  await userEvent.click(apply);
  await waitFor(() => expect(progress).toBeTypeOf("function"));
  act(() => {
    progress!({ phase: "started", mods: updates.gimi });
    progress!({ phase: "completed", result: { ...updates.gimi[0], status: "updated" } });
    progress!({ phase: "applying", item: updates.gimi[1] });
  });
  const [, { game, batchId }] = calls("apply_all_mod_updates")[0] as [string, { game: GameCode; batchId: string }];
  expect(game).toBe("gimi");

  // Another Game: it names the running batch, offers no Stop for it, shows
  // none of its results and refuses a second batch while it runs.
  await userEvent.click(tab("Honkai: Star Rail"));
  await waitFor(() => expect(tab("Honkai: Star Rail")).toHaveAttribute("aria-selected", "true"));
  // Exactly one panel: the previous Game's panel does not linger.
  expect(screen.getAllByRole("heading", { name: /^Mod updates/ })).toHaveLength(1);
  expect(screen.getAllByRole("heading", { name: "Saved presets" })).toHaveLength(1);
  expect(within(panel()).getByText("Mod updates are running for gimi.")).toBeVisible();
  expect(within(panel()).queryByRole("button", { name: "Stop after this Mod" })).not.toBeInTheDocument();
  expect(within(panel()).queryByText("First: Updated")).not.toBeInTheDocument();
  expect(within(panel()).getByRole("button", { name: "Applying Mod updates…" })).toBeDisabled();
  // Progress that arrives while the Game is not shown is not lost.
  act(() => progress!({ phase: "completed", result: { ...updates.gimi[1], status: "updated" } }));
  act(() => progress!({ phase: "applying", item: updates.gimi[2] }));

  // Back on the batch's Game: the same batch, its results so far and its Stop.
  await userEvent.click(tab("Genshin Impact"));
  await waitFor(() => expect(tab("Genshin Impact")).toHaveAttribute("aria-selected", "true"));
  expect(within(panel()).getByText(/Updating Later… 2 of 3 processed\./)).toBeVisible();
  expect(within(panel()).getByText("First: Updated")).toBeVisible();
  expect(within(panel()).getByText("Current: Updated")).toBeVisible();
  expect(within(panel()).getByRole("button", { name: "Applying Mod updates…" })).toBeDisabled();
  const stop = within(panel()).getByRole("button", { name: "Stop after this Mod" });
  await userEvent.click(stop);
  await waitFor(() => expect(stop).toBeDisabled());
  expect(within(panel()).getByText("Stop requested. Waiting for Later to finish; later Mods will not start.")).toBeVisible();
  expect(calls("stop_mod_update_batch")).toEqual([["stop_mod_update_batch", { batchId }]]);

  await act(async () => finish({
    stopped: true,
    results: [
      { ...updates.gimi[0], status: "updated" }, { ...updates.gimi[1], status: "updated" }, { ...updates.gimi[2], status: "updated" },
    ],
    conflicts: { conflicts: [], omitted: [], per_mod_count: {} },
    conflictError: null,
  }));
  expect(within(panel()).getByText(/^Batch stopped\./)).toBeVisible();
  expect(within(panel()).getByText("Later: Updated")).toBeVisible();
  expect(within(panel()).queryByRole("button", { name: "Stop after this Mod" })).not.toBeInTheDocument();

  // The finished report stays with its own Game across another round trip.
  await userEvent.click(tab("Honkai: Star Rail"));
  await waitFor(() => expect(tab("Honkai: Star Rail")).toHaveAttribute("aria-selected", "true"));
  expect(within(panel()).queryByText(/Batch stopped\./)).not.toBeInTheDocument();
  expect(within(panel()).queryByText("Mod updates are running for gimi.")).not.toBeInTheDocument();
  await userEvent.click(tab("Genshin Impact"));
  await waitFor(() => expect(within(panel()).getByText(/^Batch stopped\./)).toBeVisible());
  expect(calls("apply_all_mod_updates")).toHaveLength(1);
});
