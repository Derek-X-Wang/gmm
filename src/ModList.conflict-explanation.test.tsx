import { onlineManager } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ConflictReport } from "./api";
import { makeQueryClient, renderWithQuery } from "./test/harness";

const { invoke, openDialog } = vi.hoisted(() => ({ invoke: vi.fn(), openDialog: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: openDialog }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn().mockResolvedValue(() => {}) }));
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: vi.fn() }));

const { ModList } = await import("./ModList");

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

beforeEach(() => {
  modsResponse = () => [makeRawMod("mod-a", "March Coat"), makeRawMod("mod-b", "March Hair")];
  conflictsResponse = () => ({ conflicts: [], omitted: [], per_mod_count: {} } satisfies ConflictReport);
  invoke.mockReset().mockImplementation(async (command: string) => {
    switch (command) {
      case "list_mods":
        return modsResponse();
      case "detect_conflicts":
        return conflictsResponse();
      case "list_variants":
        return { variants: [], activeVariantId: null };
      case "list_mod_updates":
        return [];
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
