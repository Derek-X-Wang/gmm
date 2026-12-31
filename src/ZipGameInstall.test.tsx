import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";

import { renderWithQuery } from "./test/harness";
import { clickMenuItem, clickMenuItemsInOneTick } from "./test/menu";

const { invoke, listen, openDialog } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn(), openDialog: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: openDialog, save: openDialog }));
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: vi.fn() }));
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

// The shapes `src-tauri/src/zip_game_action.rs` pins on the Rust side.
const installation = "C:\\Games\\zip-install-1";
const selected = { installation, executable: { status: "selected", program: "bin/game.exe" } };
const needed = { installation, executable: { status: "selectionNeeded", candidates: 2 } };
const noneFound = { installation, executable: { status: "noneFound" } };

/** Results of the native flow, in order. A function result is awaited. */
let results: Record<"install_zip_game" | "choose_zip_game_executable", Array<() => unknown>>;

beforeEach(() => {
  results = { install_zip_game: [], choose_zip_game_executable: [] };
  vi.stubGlobal("scrollTo", vi.fn());
  openDialog.mockReset();
  listen.mockReset().mockResolvedValue(() => {});
  invoke.mockReset().mockImplementation(async (command: string) => {
    switch (command) {
      case "install_zip_game":
      case "choose_zip_game_executable": {
        const next = results[command].shift();
        if (!next) throw new Error(`unexpected ${command}`);
        return next();
      }
      case "is_onboarding_complete": return { complete: true, skipped: false };
      // No Game is configured: the action does not depend on one.
      case "list_supported_games": return [{ code: "srmi", displayName: "Honkai: Star Rail" }];
      case "list_mods": return [];
      case "interrupted_session_launches": return [];
      case "get_startup_reconcile_status":
        return { finished: true, phase: "completed", failures: [], conflicts: [], skippedForGame: null, error: null };
      default: return null;
    }
  });
});

const calls = (command: string) => invoke.mock.calls.filter(([name]) => name === command);
const card = () => screen.findByRole("region", { name: "ZIP game installation" });

async function openMainScreen() {
  renderWithQuery(<App />);
  await screen.findByRole("button", { name: "Add game" });
}

it("installs from the File menu without sending anything, and shows the location and EXE", async () => {
  results.install_zip_game = [() => selected];
  await openMainScreen();
  expect(calls("install_zip_game")).toHaveLength(0);
  await clickMenuItem(listen, "install-zip-game");

  const notice = within(await card());
  expect(await notice.findByText("ZIP game installed")).toBeVisible();
  expect(notice.getByText(installation)).toBeVisible();
  expect(notice.getByText("bin/game.exe")).toBeVisible();
  expect(notice.queryByRole("button", { name: "Choose EXE…" })).not.toBeInTheDocument();
  // No path, plan or consent crosses from the page, the page opens no picker
  // of its own, and nothing is started or offered to start.
  expect(calls("install_zip_game")).toEqual([["install_zip_game", undefined]]);
  expect(openDialog).not.toHaveBeenCalled();
  expect(calls("launch_game")).toHaveLength(0);
  expect(notice.queryByRole("button", { name: /play|launch/i })).not.toBeInTheDocument();

  await userEvent.click(notice.getByRole("button", { name: "Dismiss" }));
  expect(screen.queryByRole("region", { name: "ZIP game installation" })).not.toBeInTheDocument();
});

it("keeps a needed EXE choice reachable through cancellation and records the later choice", async () => {
  results.install_zip_game = [() => needed, () => null];
  results.choose_zip_game_executable = [() => needed, () => { throw { kind: "other", message: "Choose again." }; }, () => selected];
  await openMainScreen();
  await clickMenuItem(listen, "install-zip-game");
  const notice = within(await card());
  expect(await notice.findByText(/EXE selection needed: this game has 2 EXE files/)).toBeVisible();

  // Cancelling a second install says so without hiding the first one.
  await clickMenuItem(listen, "install-zip-game");
  expect(await notice.findByText("ZIP install cancelled. Nothing new was installed.")).toBeVisible();
  expect(notice.getByText(installation)).toBeVisible();
  await userEvent.click(notice.getByRole("button", { name: "Dismiss" }));
  expect(notice.queryByText(/cancelled/)).not.toBeInTheDocument();

  const choose = () => userEvent.click(notice.getByRole("button", { name: "Choose EXE…" }));
  await choose();
  await waitFor(() => expect(notice.getByRole("button", { name: "Choose EXE…" })).toBeEnabled());
  expect(notice.getByText(/EXE selection needed/)).toBeVisible();
  await choose();
  expect(await notice.findByText("Choose again.")).toBeVisible();
  expect(notice.getByText(/EXE selection needed/)).toBeVisible();
  await choose();
  expect(await notice.findByText("bin/game.exe")).toBeVisible();
  expect(notice.queryByText(/EXE selection needed|Choose again/)).not.toBeInTheDocument();
  expect(calls("choose_zip_game_executable")).toEqual(Array(3).fill(["choose_zip_game_executable", undefined]));
  expect(calls("launch_game")).toHaveLength(0);
});

it("reports a refusal without claiming success, then starts again or cancels", async () => {
  const refused = () => { throw { kind: "zipDestinationOccupied", message: "Something already exists there." }; };
  results.install_zip_game = [refused, () => null, () => noneFound];
  await openMainScreen();
  await clickMenuItem(listen, "install-zip-game");
  const notice = within(await card());
  expect(await notice.findByRole("alert")).toHaveTextContent("Something already exists there.");
  expect(notice.queryByText("ZIP game installed")).not.toBeInTheDocument();

  await userEvent.click(notice.getByRole("button", { name: "Start again…" }));
  expect(await notice.findByText("ZIP install cancelled. Nothing new was installed.")).toBeVisible();
  expect(notice.queryByRole("alert")).not.toBeInTheDocument();
  expect(notice.queryByText("ZIP game installed")).not.toBeInTheDocument();

  await clickMenuItem(listen, "install-zip-game");
  expect(await notice.findByText(/No EXE was found in this ZIP/)).toBeVisible();
  expect(notice.queryByRole("button", { name: "Choose EXE…" })).not.toBeInTheDocument();
});

it("starts one native flow for repeated clicks and shows it over an open Settings dialog", async () => {
  let finish!: (value: unknown) => void;
  results.install_zip_game = [() => new Promise((resolve) => { finish = resolve; })];
  await openMainScreen();
  await clickMenuItem(listen, "settings");
  expect(screen.getByRole("dialog", { name: "Settings" })).toBeVisible();

  await clickMenuItemsInOneTick(listen, "install-zip-game", "install-zip-game");
  await clickMenuItem(listen, "install-zip-game");
  expect(calls("install_zip_game")).toHaveLength(1);
  expect(screen.queryByRole("dialog", { name: "Settings" })).not.toBeInTheDocument();
  const notice = within(await card());
  expect(notice.getByText("Installing a ZIP game. Follow the Windows dialogs.")).toBeVisible();
  expect(notice.queryByRole("button")).not.toBeInTheDocument();

  await act(async () => finish(selected));
  expect(await notice.findByText("ZIP game installed")).toBeVisible();
});
