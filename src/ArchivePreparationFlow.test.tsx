import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import {
  ArchivePreparationHarness, createArchivePreparationHarness, generatedChoices,
  type FakeRequest, type FakeResult, type FakeSession,
} from "./test/ArchivePreparationHarness";

const idle = { kind: "idle", owner: "generated-owner-1" } as const;
const success = /Archive verified and recorded\./i;
const reviewButton = () => screen.getByRole("button", { name: "Review archive…" });
const confirmButton = () => screen.getByRole("button", { name: "Confirm archive preparation" });
const cancelButton = () => screen.getByRole("button", { name: "Cancel" });

// All values are generated in memory. The original archive is an existing
// input; the new candidate and its completion record have distinct storage.
function generatedFixture(session: FakeSession = idle) {
  const originals = {
    game: [3, 1, 4], inside: [1, 5, 9], outside: [2, 6, 5], archive: [3, 5, 8],
  };
  const before = structuredClone(originals);
  let attempt: { request: FakeRequest; finish: (result: FakeResult) => void } | undefined;
  let candidate: number[] | undefined;
  let record: { operation: number; owner: string; candidate: number[] } | undefined;
  const prepare = vi.fn((request: FakeRequest, finish: (result: FakeResult) => void) => {
    attempt = { request, finish };
    const { mode, save } = request.selection;
    const selectedSave = save.kind === "inside" || save.kind === "outside" ? originals[save.kind] : [];
    candidate = [...(mode === "game-and-save" ? originals.game : []), ...selectedSave];
  });
  const controller = createArchivePreparationHarness(session, prepare);
  const user = userEvent.setup();
  render(<ArchivePreparationHarness controller={controller} />);
  function deliver(result: FakeResult) {
    if (!attempt) throw new Error("No generated preparation started");
    act(() => attempt!.finish(result));
  }
  function complete(outcome: "success" | "verification-failed" | "record-save-failed") {
    if (!attempt || !candidate) throw new Error("No generated candidate");
    const { request } = attempt;
    const { mode, save } = request.selection;
    const selectedSave = save.kind === "inside" || save.kind === "outside" ? before[save.kind] : [];
    const expected = [...(mode === "game-and-save" ? before.game : []), ...selectedSave];
    if (outcome === "verification-failed") candidate.push(0);
    const verified = JSON.stringify(candidate) === JSON.stringify(expected);
    if (verified && outcome !== "record-save-failed") {
      record = { operation: request.operation, owner: request.owner, candidate: [...candidate] };
    }
    deliver({
      kind: "known", operation: request.operation, owner: request.owner,
      verified, recorded: record !== undefined,
      originalsPreserved: JSON.stringify(originals) === JSON.stringify(before),
    });
  }
  return {
    user, controller, prepare, originals, before, deliver, complete,
    request: () => attempt!.request,
    candidate: () => candidate,
    record: () => record,
  };
}

type Fixture = ReturnType<typeof generatedFixture>;
async function select(fixture: Fixture, mode: "game-and-save" | "save-only", save: "inside" | "outside" | "no-save" | "unknown") {
  await fixture.user.selectOptions(screen.getByRole("combobox", { name: "Package mode" }), mode);
  await fixture.user.selectOptions(screen.getByRole("combobox", { name: "Archive choice" }), generatedChoices.archive);
  await fixture.user.selectOptions(screen.getByRole("combobox", { name: "Save choice" }), save);
}
async function confirm(fixture: Fixture) {
  await fixture.user.click(reviewButton());
  expect(fixture.prepare).not.toHaveBeenCalled();
  expect(screen.getByRole("group", { name: "Confirm archive preparation" })).toBeVisible();
  await fixture.user.click(confirmButton());
  expect(fixture.prepare).toHaveBeenCalledOnce();
  expect(screen.getByRole("status")).toHaveTextContent("Checking archive and saving the verification record");
  expect(screen.queryByText(success)).not.toBeInTheDocument();
}
function expectNoCompletion(fixture: Fixture) {
  expect(screen.queryByText(success)).not.toBeInTheDocument();
  expect(screen.getByText("Game removal is unavailable.")).toBeVisible();
  expect(fixture.originals).toEqual(fixture.before);
  expect(fixture.record()).toBeUndefined();
}

it.each([
  ["game-and-save", "inside", [3, 1, 4, 1, 5, 9]],
  ["game-and-save", "outside", [3, 1, 4, 2, 6, 5]],
  ["game-and-save", "no-save", [3, 1, 4]],
  ["save-only", "inside", [1, 5, 9]],
  ["save-only", "outside", [2, 6, 5]],
] as const)("requires explicit review and confirmation, then displays a completed %s / %s result", async (mode, save, bytes) => {
  const fixture = generatedFixture();
  expect(reviewButton()).toBeDisabled();
  await select(fixture, mode, save);
  expect(fixture.prepare).not.toHaveBeenCalled();
  await fixture.user.click(reviewButton());
  const preview = screen.getByRole("group", { name: "Confirm archive preparation" });
  expect(within(preview).getByText(generatedChoices.archive)).toBeVisible();
  expect(within(preview).getByText(mode === "game-and-save" ? "Game and save" : "Save only")).toBeVisible();
  if (save === "no-save") expect(within(preview).getByText("Explicitly selected no save")).toBeVisible();
  else expect(within(preview).getByText(generatedChoices[save])).toBeVisible();
  expect(fixture.prepare).not.toHaveBeenCalled();
  await fixture.user.click(confirmButton());
  expect(fixture.prepare).toHaveBeenCalledOnce();
  expect(fixture.request()).toEqual({
    owner: idle.owner, operation: expect.any(Number),
    selection: { mode, archiveLocation: generatedChoices.archive,
      save: save === "no-save" ? { kind: save } : { kind: save, location: generatedChoices[save] } },
  });
  expect(fixture.candidate()).toEqual(bytes);
  expectNoCompletion(fixture);
  fixture.complete("success");
  expect(fixture.record()).toEqual({ owner: idle.owner, operation: fixture.request().operation, candidate: bytes });
  expect(screen.getByRole("status")).toHaveTextContent(success);
  expect(screen.getByText("Game removal is unavailable.")).toBeVisible();
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
  expect(fixture.originals).toEqual(fixture.before);
});

it.each([["game-and-save", "unknown"], ["save-only", "unknown"], ["save-only", "no-save"]] as const)(
  "refuses incomplete %s / %s selections even if a review intent is delivered directly", async (mode, save) => {
    const fixture = generatedFixture();
    await select(fixture, mode, save);
    expect(reviewButton()).toBeDisabled();
    act(() => fixture.controller.review(fixture.controller.getSnapshot().revision));
    expect(screen.queryByRole("group", { name: "Confirm archive preparation" })).not.toBeInTheDocument();
    expect(fixture.prepare).not.toHaveBeenCalled();
    expectNoCompletion(fixture);
  },
);

it("cancels without preparing, restores focus and selection, and requires a new confirmation", async () => {
  const fixture = generatedFixture();
  await select(fixture, "save-only", "inside");
  await fixture.user.click(reviewButton());
  const canceledRevision = fixture.controller.getSnapshot().revision;
  expect(cancelButton()).toHaveFocus();
  await fixture.user.keyboard("{Escape}");
  expect(reviewButton()).toHaveFocus();
  expect(screen.getByRole("combobox", { name: "Save choice" })).toHaveValue("inside");
  expect(fixture.prepare).not.toHaveBeenCalled();
  expectNoCompletion(fixture);
  await fixture.user.keyboard("{Enter}");
  expect(cancelButton()).toHaveFocus();
  act(() => fixture.controller.confirm(canceledRevision));
  expect(fixture.prepare).not.toHaveBeenCalled();
  await fixture.user.click(cancelButton());
  expect(reviewButton()).toHaveFocus();
  expect(fixture.prepare).not.toHaveBeenCalled();
  await confirm(fixture);
});

it.each(["pending", "unknown", "running"] as const)("refuses a %s managed session and requires a new review once idle", async (kind) => {
  const fixture = generatedFixture({ kind });
  await select(fixture, "game-and-save", "inside");
  await fixture.user.click(reviewButton());
  act(() => fixture.controller.review(fixture.controller.getSnapshot().revision));
  expect(screen.getByRole("alert")).toHaveTextContent(`Managed session ${kind}`);
  expect(screen.queryByRole("group", { name: "Confirm archive preparation" })).not.toBeInTheDocument();
  expect(fixture.prepare).not.toHaveBeenCalled();
  expectNoCompletion(fixture);
  act(() => fixture.controller.setSession(idle));
  await confirm(fixture);
});

it.each([{ kind: "pending" }, { kind: "unknown" }, { kind: "idle", owner: "generated-owner-2" }] as const)(
  "invalidates a reviewed confirmation when session authority changes to %j", async (session) => {
    const fixture = generatedFixture();
    await select(fixture, "game-and-save", "outside");
    await fixture.user.click(reviewButton());
    const oldRevision = fixture.controller.getSnapshot().revision;
    act(() => {
      fixture.controller.setSession(session);
      fixture.controller.confirm(oldRevision);
    });
    expect(screen.queryByRole("group", { name: "Confirm archive preparation" })).not.toBeInTheDocument();
    expect(fixture.prepare).not.toHaveBeenCalled();
    expectNoCompletion(fixture);
  },
);

it.each([
  ["game-and-save", "verification-failed", "Archive verification failed."],
  ["game-and-save", "record-save-failed", "Could not save the archive verification record."],
  ["save-only", "verification-failed", "Archive verification failed."],
  ["save-only", "record-save-failed", "Could not save the archive verification record."],
] as const)("preserves generated originals and refuses completion for %s / %s", async (mode, outcome, message) => {
  const fixture = generatedFixture();
  await select(fixture, mode, "outside");
  await confirm(fixture);
  const checking = fixture.controller.getSnapshot().revision;
  fixture.complete(outcome);
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  expect(screen.getByRole("alert")).toHaveTextContent("Your game files and saves were kept.");
  expectNoCompletion(fixture);
  const expected = mode === "game-and-save" ? [...fixture.before.game, ...fixture.before.outside] : fixture.before.outside;
  expect(fixture.candidate()).toEqual(outcome === "verification-failed" ? [...expected, 0] : expected);
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
  // A delayed contradictory completion cannot convert an observed failure to success.
  fixture.deliver({ kind: "known", operation: checking, owner: idle.owner, verified: true, recorded: true, originalsPreserved: true });
  act(() => fixture.controller.confirm(checking));
  expect(fixture.prepare).toHaveBeenCalledOnce();
  expectNoCompletion(fixture);
});

it("refuses a recorded value without verification evidence", async () => {
  const fixture = generatedFixture();
  await select(fixture, "save-only", "inside");
  await confirm(fixture);
  const { operation, owner } = fixture.request();
  fixture.deliver({ kind: "known", operation, owner, verified: false, recorded: true, originalsPreserved: true });
  expect(screen.getByRole("alert")).toHaveTextContent("Archive verification failed.");
  expectNoCompletion(fixture);
});

it("reserves the attempt synchronously and refuses repeated confirmation and stale results", async () => {
  const fixture = generatedFixture();
  await select(fixture, "game-and-save", "inside");
  await fixture.user.click(reviewButton());
  const revision = fixture.controller.getSnapshot().revision;
  act(() => {
    fixture.controller.confirm(revision);
    fixture.controller.confirm(revision);
  });
  expect(fixture.prepare).toHaveBeenCalledOnce();
  const request = fixture.request();
  const evidence = { kind: "known", verified: true, recorded: true, originalsPreserved: true } as const;
  fixture.deliver({ ...evidence, operation: request.operation - 1, owner: request.owner });
  fixture.deliver({ ...evidence, operation: request.operation, owner: "stale-owner" });
  expect(screen.getByRole("status")).toHaveTextContent("Checking archive");
  expectNoCompletion(fixture);
  fixture.complete("success");
  fixture.deliver({ ...evidence, operation: request.operation, owner: request.owner, recorded: false });
  act(() => fixture.controller.confirm(revision));
  expect(screen.getByRole("status")).toHaveTextContent(success);
  expect(fixture.prepare).toHaveBeenCalledOnce();
});

it.each(["unknown-result", "unproven-originals", "lost-session"] as const)("keeps an interrupted or uncertain attempt terminal (%s)", async (loss) => {
  const fixture = generatedFixture();
  await select(fixture, "save-only", "inside");
  await fixture.user.click(reviewButton());
  const revision = fixture.controller.getSnapshot().revision;
  await fixture.user.click(confirmButton());
  const { operation, owner } = fixture.request();
  if (loss === "unknown-result") fixture.deliver({ kind: "unknown", operation, owner });
  if (loss === "unproven-originals") fixture.deliver({ kind: "known", operation, owner, verified: true, recorded: true, originalsPreserved: false });
  if (loss === "lost-session") act(() => fixture.controller.setSession({ kind: "unknown" }));
  expect(screen.getByRole("alert")).toHaveTextContent("Archive preparation outcome unknown");
  expect(screen.queryByText(/Your game files and saves were kept/i)).not.toBeInTheDocument();
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
  act(() => {
    fixture.controller.setSession({ kind: "idle", owner: "generated-owner-2" });
    fixture.controller.review(fixture.controller.getSnapshot().revision);
    fixture.controller.confirm(revision);
  });
  fixture.deliver({ kind: "known", operation, owner, verified: true, recorded: true, originalsPreserved: true });
  expect(fixture.prepare).toHaveBeenCalledOnce();
  expectNoCompletion(fixture);
  expect(screen.getByRole("alert")).toHaveTextContent("Archive preparation outcome unknown");
});

it("does not restart preparation after a thrown fake result delivery", async () => {
  const prepare = vi.fn(() => { throw new Error("Generated response interrupted"); });
  const controller = createArchivePreparationHarness(idle, prepare);
  const user = userEvent.setup();
  render(<ArchivePreparationHarness controller={controller} />);
  await user.selectOptions(screen.getByRole("combobox", { name: "Archive choice" }), generatedChoices.archive);
  await user.selectOptions(screen.getByRole("combobox", { name: "Save choice" }), "inside");
  await user.click(reviewButton());
  const revision = controller.getSnapshot().revision;
  await user.click(confirmButton());
  expect(screen.getByRole("alert")).toHaveTextContent("Archive preparation outcome unknown");
  expect(screen.queryByText(success)).not.toBeInTheDocument();
  act(() => controller.confirm(revision));
  expect(prepare).toHaveBeenCalledOnce();
});
