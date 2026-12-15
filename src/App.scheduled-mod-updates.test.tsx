import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";

import type { GameCode, ModUpdateBatchReport, ModUpdateCheckReport, ModUpdateProgress, ModUpdateRow } from "./api";
import { MOD_UPDATES_CHANGED_EVENT } from "./api";
import { makeQueryClient, renderWithQuery } from "./test/harness";

// The weekly background check (#461) writes update rows without the window
// asking. These tests drive only the window's side of it: a synthetic
// `mod-updates-changed` event and a controllable subscription. No upstream
// request is ever made: `check_mod_updates_now` must never be invoked here.

type Handler = (event: { payload: unknown }) => void;
const { invoke, listen, handlers, subscribed } = vi.hoisted(() => {
  const handlers = new Map<string, Handler>();
  const subscribed: { gate: Promise<void> } = { gate: Promise.resolve() };
  const listen = vi.fn(async (event: string, handler: Handler) => {
    if (event === "mod-updates-changed") await subscribed.gate;
    handlers.set(event, handler);
    return () => { handlers.delete(event); };
  });
  return { invoke: vi.fn(), listen, handlers, subscribed };
});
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

const rawMod = (game: GameCode, id: string, name: string) => ({
  id, game, name, source: "gamebanana",
  library_path: `C:\\GMM\\library\\${game}\\${id}`,
  enabled: false, gamebanana_id: 1, source_url: `https://gamebanana.com/mods/${id}`,
  version: "1", reinstall_recovery: null, enabled_transition_recovery: null,
});
const row = (id: string, name: string, upstream: string): ModUpdateRow => ({
  modId: id, name, installedVersion: "1", upstreamVersion: upstream,
  upstreamAhead: upstream !== "1", updateCheckEnabled: true,
});

let updates: Record<string, ModUpdateRow[]>;
let checkNow: ModUpdateCheckReport | undefined;
let finishBatch: ((report: ModUpdateBatchReport) => void) | undefined;
let progress: ((event: ModUpdateProgress) => void) | undefined;

beforeEach(() => {
  handlers.clear();
  subscribed.gate = Promise.resolve();
  listen.mockClear();
  updates = {
    gimi: [row("outfit", "Outfit", "1"), row("hair", "Hair", "1")],
    srmi: [row("rail", "Rail", "1")],
  };
  checkNow = undefined;
  finishBatch = undefined;
  progress = undefined;
  vi.stubGlobal("scrollTo", vi.fn());
  invoke.mockReset().mockImplementation(async (command: string, args?: {
    game: GameCode; onProgress: { onmessage: (event: ModUpdateProgress) => void };
  }) => {
    switch (command) {
      case "is_onboarding_complete": return { complete: true, skipped: false };
      case "list_supported_games": return [
        { code: "gimi", displayName: "Genshin Impact" },
        { code: "srmi", displayName: "Honkai: Star Rail" },
      ];
      case "get_game_install_path": return "C:\\Game";
      case "check_importer_update": return { available: false, installedVersion: null, pinned: false };
      case "detect_conflicts": return { conflicts: [], omitted: [], per_mod_count: {} };
      case "mod_updates_globally_enabled": return true;
      case "list_mod_updates": return updates[args!.game];
      case "list_mods": return args!.game === "gimi"
        ? [rawMod("gimi", "outfit", "Outfit"), rawMod("gimi", "hair", "Hair")]
        : [rawMod("srmi", "rail", "Rail")];
      case "list_presets":
      case "interrupted_session_launches": return [];
      case "check_mod_updates_now": return checkNow;
      case "apply_all_mod_updates":
        progress = args!.onProgress.onmessage;
        return new Promise<ModUpdateBatchReport>((resolve) => { finishBatch = resolve; });
      default: return null;
    }
  });
});

const calls = (command: string) => invoke.mock.calls.filter(([name]) => name === command);
const reads = (game: GameCode) => calls("list_mod_updates").filter(([, args]) => args.game === game).length;
const panel = () => screen.getByRole("heading", { name: /^Mod updates/ }).closest("section")!;
const pill = (version: string) => screen.queryByRole("button", { name: `Update → ${version}` });

function renderApp() {
  const client = makeQueryClient();
  // Match main.tsx: cached data stays fresh for 30 s and nothing refetches on
  // focus, so only an invalidation can make the open badge change.
  client.setDefaultOptions({
    queries: { retry: false, gcTime: 0, staleTime: 30_000, refetchOnWindowFocus: false },
    mutations: { retry: false, networkMode: "always" },
  });
  return renderWithQuery(<App />, { client });
}

/** Rendered, subscribed, and settled after the one catch-up read. */
async function openApp() {
  renderApp();
  await screen.findByText("Outfit");
  await waitFor(() => expect(handlers.has(MOD_UPDATES_CHANGED_EVENT)).toBe(true));
  await waitFor(() => expect(reads("gimi")).toBeGreaterThan(0));
  await act(async () => {});
}

function backgroundCheckFinished(game: unknown) {
  act(() => handlers.get(MOD_UPDATES_CHANGED_EVENT)!({ payload: game }));
}

it("shows an open Mod list's new badge after the background check reports its Game", async () => {
  await openApp();
  expect(pill("2")).toBeNull();
  expect(within(panel()).getByRole("heading", { name: /^Mod updates/ })).toHaveTextContent(/^Mod updates$/);

  updates.gimi = [row("outfit", "Outfit", "2"), row("hair", "Hair", "1")];
  backgroundCheckFinished("gimi");

  expect(await screen.findByRole("button", { name: "Update → 2" })).toBeVisible();
  await waitFor(() => expect(within(panel()).getByRole("heading", { name: /^Mod updates/ })).toHaveTextContent(/^Mod updates · 1$/));
  expect(calls("check_mod_updates_now"), "a refresh is a local read, never an upstream check").toHaveLength(0);
});

it("refreshes a partial check like a full one and leaves other Games' rows alone", async () => {
  await openApp();
  const srmiBefore = reads("srmi");
  const gimiBefore = reads("gimi");

  // The check reached Outfit but not Hair; the event is the same.
  updates.gimi = [row("outfit", "Outfit", "3"), row("hair", "Hair", "1")];
  backgroundCheckFinished("gimi");
  expect(await screen.findByRole("button", { name: "Update → 3" })).toBeVisible();
  expect(reads("gimi")).toBe(gimiBefore + 1);

  backgroundCheckFinished("srmi");
  await act(async () => {});
  expect(reads("gimi"), "another Game's check does not re-read this Game").toBe(gimiBefore + 1);
  expect(reads("srmi"), "an unmounted Game's rows are not fetched eagerly").toBe(srmiBefore);
});

it("re-reads once after subscribing, so a check that finished before the window listened still shows", async () => {
  let open!: () => void;
  subscribed.gate = new Promise<void>((resolve) => { open = resolve; });
  renderApp();
  await screen.findByText("Outfit");
  await waitFor(() => expect(reads("gimi")).toBe(1));
  await act(async () => {});
  expect(pill("2")).toBeNull();

  // The launch-time check lands and its event goes out before anyone listens.
  updates.gimi = [row("outfit", "Outfit", "2"), row("hair", "Hair", "1")];
  expect(handlers.has(MOD_UPDATES_CHANGED_EVENT)).toBe(false);

  await act(async () => { open(); });
  expect(await screen.findByRole("button", { name: "Update → 2" })).toBeVisible();
  expect(reads("gimi")).toBe(2);
  expect(calls("check_mod_updates_now")).toHaveLength(0);
});

it("keeps the weekly-check setting read, a Check now report and a running batch intact", async () => {
  updates.gimi = [row("outfit", "Outfit", "2"), row("hair", "Hair", "2")];
  await openApp();
  const settingReads = calls("mod_updates_globally_enabled").length;

  // A manual check whose report names an unreached Mod.
  checkNow = {
    rows: updates.gimi,
    unchecked: [{ modId: "hair", name: "Hair", reason: "GameBanana did not answer" }],
  };
  await userEvent.click(within(panel()).getByRole("button", { name: "Check now" }));
  expect(await within(panel()).findByText("Hair: GameBanana did not answer")).toBeVisible();

  // A batch that is still applying.
  const apply = within(panel()).getByRole("button", { name: "Apply all Mod updates" });
  await waitFor(() => expect(apply).toBeEnabled());
  await userEvent.click(apply);
  await waitFor(() => expect(progress).toBeTypeOf("function"));
  act(() => {
    progress!({ phase: "started", mods: updates.gimi });
    progress!({ phase: "applying", item: updates.gimi[0] });
  });
  expect(within(panel()).getByRole("button", { name: "Applying Mod updates…" })).toBeDisabled();

  updates.gimi = [row("outfit", "Outfit", "2"), row("hair", "Hair", "4")];
  const gimiBefore = reads("gimi");
  backgroundCheckFinished("gimi");
  await waitFor(() => expect(reads("gimi")).toBe(gimiBefore + 1));
  await act(async () => {});

  expect(within(panel()).getByText("Hair: GameBanana did not answer"), "the manual report stays").toBeVisible();
  expect(within(panel()).getByRole("button", { name: "Applying Mod updates…" }), "the batch keeps running").toBeDisabled();
  expect(within(panel()).getByRole("button", { name: "Stop after this Mod" })).toBeVisible();
  expect(calls("mod_updates_globally_enabled"), "the setting is not re-read").toHaveLength(settingReads);
  expect(within(panel()).getByRole("checkbox", { name: "Weekly check enabled" })).toBeChecked();
  expect(calls("apply_all_mod_updates")).toHaveLength(1);
  expect(calls("check_mod_updates_now")).toHaveLength(1);

  await act(async () => finishBatch!({ stopped: false, results: [], conflicts: null, conflictError: null }));
});

it("stops listening when the window's app unmounts", async () => {
  const { unmount } = renderApp();
  await screen.findByText("Outfit");
  await waitFor(() => expect(handlers.has(MOD_UPDATES_CHANGED_EVENT)).toBe(true));
  unmount();
  await waitFor(() => expect(handlers.has(MOD_UPDATES_CHANGED_EVENT)).toBe(false));
});
