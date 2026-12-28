import { useState } from "react";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";

import { ArchivePreparation, type ArchivePreparationDisplay } from "./ArchivePreparation";

const selected: ArchivePreparationDisplay = {
  mode: "game-and-save",
  archiveLocation: "D:\\Example\\Archives\\paper-lantern.zip",
  save: { kind: "inside", location: "C:\\Example\\Game\\Saves" },
  phase: "selection",
};

function callbacks() {
  return { onReview: vi.fn(), onCancel: vi.fn(), onConfirm: vi.fn() };
}

it.each([
  ["game-and-save", { kind: "inside", location: "C:\\Example\\Game\\Saves" }, "Game and save", "Selected inside the game folder"],
  ["game-and-save", { kind: "outside", location: "C:\\Example\\Documents\\Saves" }, "Game and save", "Selected outside the game folder"],
  ["game-and-save", { kind: "no-save" }, "Game and save", "Explicitly selected no save"],
  ["save-only", { kind: "inside", location: "C:\\Example\\Game\\Saves" }, "Save only", "Selected inside the game folder"],
  ["save-only", { kind: "outside", location: "C:\\Example\\Documents\\Saves" }, "Save only", "Selected outside the game folder"],
] as const)("shows the selected %s mode and %j save choice in one confirmation preview", (mode, save, modeLabel, saveLabel) => {
  const intents = callbacks();
  const display = { ...selected, mode, save } satisfies ArchivePreparationDisplay;
  const { rerender } = render(<ArchivePreparation display={display} {...intents} />);
  const card = screen.getByRole("region", { name: "Archive preparation" });
  expect(within(card).getByText(modeLabel)).toBeVisible();
  expect(within(card).getByText(display.archiveLocation)).toBeVisible();
  expect(within(card).getByText(saveLabel)).toBeVisible();
  expect(within(card).getByRole("button", { name: "Review archive…" })).toBeEnabled();
  expect(within(card).getAllByRole("button")).toHaveLength(1);
  expect(within(card).queryByText(/fingerprint|sha-256/i)).not.toBeInTheDocument();
  expect(within(card).queryByRole("group", { name: "Confirm archive preparation" })).not.toBeInTheDocument();

  rerender(<ArchivePreparation display={{ ...display, phase: "confirmation" }} {...intents} />);
  const preview = within(card).getByRole("group", { name: "Confirm archive preparation" });
  expect(within(preview).getByText(modeLabel)).toBeVisible();
  expect(within(preview).getByText(display.archiveLocation)).toBeVisible();
  expect(within(preview).getByText(saveLabel)).toBeVisible();
  if ("location" in save) {
    expect(within(preview).getByText(save.location)).toBeVisible();
  }
  expect(preview).toHaveTextContent("keeps your game files and saves in place");
  expect(within(preview).getByRole("button", { name: "Confirm archive preparation" })).toBeEnabled();
  expect(within(preview).getByRole("button", { name: "Cancel" })).toBeEnabled();
  expect(within(card).getAllByRole("button")).toHaveLength(2);
  expect(within(card).queryByRole("button", { name: "Review archive…" })).not.toBeInTheDocument();
  expect(within(card).getAllByText(display.archiveLocation)).toHaveLength(1);
  expect(within(card).queryByText(/fingerprint|sha-256|uninstall complete/i)).not.toBeInTheDocument();
});

it.each([
  [{ save: { kind: "unknown" } }, "Unknown — no save choice made yet", /choose a save location or explicitly select no save/i],
  [{ mode: "save-only", save: { kind: "no-save" } }, "Explicitly selected no save", /save-only requires a selected save location/i],
  [{ save: { kind: "outside", location: "" } }, "Selected outside the game folder", /choose the exact save location/i],
  [{ archiveLocation: "" }, "Not selected", /choose an archive location/i],
] as const)("blocks review and confirmation for incomplete selection %j", async (changes, label, reason) => {
  const intents = callbacks();
  const display = { ...selected, ...changes } satisfies ArchivePreparationDisplay;
  const { rerender } = render(<ArchivePreparation display={display} {...intents} />);
  expect(screen.getByText(label)).toBeVisible();
  expect(screen.getByRole("status")).toHaveTextContent(reason);
  const review = screen.getByRole("button", { name: "Review archive…" });
  expect(review).toBeDisabled();
  await userEvent.click(review);
  expect(intents.onReview).not.toHaveBeenCalled();

  rerender(<ArchivePreparation display={{ ...display, phase: "confirmation" }} {...intents} />);
  const confirm = screen.getByRole("button", { name: "Confirm archive preparation" });
  expect(confirm).toBeDisabled();
  await userEvent.click(confirm);
  expect(intents.onConfirm).not.toHaveBeenCalled();
});

it("cancels back to the same selection and sends confirmation only after a deliberate second click", async () => {
  const intents = callbacks();
  function GeneratedState() {
    const [phase, setPhase] = useState<ArchivePreparationDisplay["phase"]>("selection");
    return (
      <ArchivePreparation
        display={{ ...selected, phase }}
        onReview={() => { intents.onReview(); setPhase("confirmation"); }}
        onCancel={() => { intents.onCancel(); setPhase("selection"); }}
        onConfirm={() => { intents.onConfirm(); setPhase("checking"); }}
      />
    );
  }
  render(<GeneratedState />);
  await userEvent.click(screen.getByRole("button", { name: "Review archive…" }));
  expect(intents.onReview).toHaveBeenCalledOnce();
  expect(intents.onConfirm).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(intents.onCancel).toHaveBeenCalledOnce();
  expect(intents.onConfirm).not.toHaveBeenCalled();
  expect(screen.queryByRole("group", { name: "Confirm archive preparation" })).not.toBeInTheDocument();
  expect(screen.getByText(selected.archiveLocation)).toBeVisible();
  expect(screen.getByText("Selected inside the game folder")).toBeVisible();

  await userEvent.click(screen.getByRole("button", { name: "Review archive…" }));
  await userEvent.click(screen.getByRole("button", { name: "Confirm archive preparation" }));
  expect(intents.onConfirm).toHaveBeenCalledOnce();
  expect(screen.getByRole("status")).toHaveTextContent("Checking archive and saving the verification record");
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
});

it.each([
  ["verification-failed", "Archive verification failed."],
  ["record-save-failed", "Could not save the archive verification record."],
] as const)("keeps the game and saves visible as preserved on %s", (phase, message) => {
  const { rerender } = render(<ArchivePreparation display={{ ...selected, phase: "checking" }} {...callbacks()} />);
  expect(screen.getByRole("status")).toHaveTextContent("Checking archive");
  expect(screen.queryByText(/archive verified and recorded/i)).not.toBeInTheDocument();
  rerender(<ArchivePreparation display={{ ...selected, phase }} {...callbacks()} />);
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  expect(screen.getByRole("alert")).toHaveTextContent("Your game files and saves were kept.");
  expect(screen.queryByText(/archive verified and recorded/i)).not.toBeInTheDocument();
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
  expect(screen.getByText("Game removal is unavailable.")).toBeVisible();
});

it("only shows verified and recorded after the injected outcome says so, with no removal action", () => {
  const intents = callbacks();
  const { rerender } = render(<ArchivePreparation display={{ ...selected, phase: "checking" }} {...intents} />);
  expect(screen.getByRole("status")).toHaveTextContent("Checking archive");
  expect(screen.queryByText(/archive verified and recorded/i)).not.toBeInTheDocument();
  rerender(<ArchivePreparation display={{ ...selected, phase: "verified-and-recorded" }} {...intents} />);
  expect(screen.getByRole("status")).toHaveTextContent("Archive verified and recorded.");
  expect(screen.getByText("Game removal is unavailable.")).toBeVisible();
  expect(screen.queryByText(/uninstall complete/i)).not.toBeInTheDocument();
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
  expect(intents.onReview).not.toHaveBeenCalled();
  expect(intents.onCancel).not.toHaveBeenCalled();
  expect(intents.onConfirm).not.toHaveBeenCalled();

  rerender(<ArchivePreparation display={{ ...selected, save: { kind: "unknown" }, phase: "verified-and-recorded" }} {...intents} />);
  expect(screen.getByRole("alert")).toHaveTextContent("Archive preparation unconfirmed.");
  expect(screen.queryByText(/archive verified and recorded/i)).not.toBeInTheDocument();
});
