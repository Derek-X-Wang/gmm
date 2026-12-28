type SaveSelection =
  | { kind: "unknown" }
  | { kind: "inside" | "outside"; location: string }
  | { kind: "no-save" };

export type ArchivePreparationDisplay = {
  mode: "game-and-save" | "save-only";
  archiveLocation: string;
  save: SaveSelection;
  phase:
    | "selection"
    | "confirmation"
    | "checking"
    | "verified-and-recorded"
    | "verification-failed"
    | "record-save-failed";
};

function saveDescription(save: SaveSelection) {
  switch (save.kind) {
    case "unknown": return "Unknown — no save choice made yet";
    case "inside": return "Selected inside the game folder";
    case "outside": return "Selected outside the game folder";
    case "no-save": return "Explicitly selected no save";
  }
}

function selectionProblem({ mode, archiveLocation, save }: ArchivePreparationDisplay) {
  if (!archiveLocation.trim()) return "Choose an archive location before continuing.";
  if (save.kind === "unknown") {
    return "Choose a save location or explicitly select no save before continuing.";
  }
  if (save.kind === "no-save" && mode === "save-only") {
    return "Save-only requires a selected save location.";
  }
  if ((save.kind === "inside" || save.kind === "outside") && !save.location.trim()) {
    return "Choose the exact save location before continuing.";
  }
  return null;
}

/**
 * Presentation-only archive preparation. The caller supplies the selected
 * values and display phase; callbacks are intents for that display alone.
 */
export function ArchivePreparation({
  display,
  onReview,
  onCancel,
  onConfirm,
}: {
  display: ArchivePreparationDisplay;
  onReview: () => void;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { mode, archiveLocation, save, phase } = display;
  const problem = selectionProblem(display);

  const summary = (
    <dl style={{ overflowWrap: "anywhere" }}>
      <dt>Archive mode</dt>
      <dd>{mode === "game-and-save" ? "Game and save" : "Save only"}</dd>
      <dt>Archive location</dt>
      <dd>{archiveLocation.trim() ? <code>{archiveLocation}</code> : "Not selected"}</dd>
      <dt>Save selection</dt>
      <dd>{saveDescription(save)}</dd>
      {save.kind === "inside" || save.kind === "outside" ? (
        <>
          <dt>Save location</dt>
          <dd>{save.location.trim() ? <code>{save.location}</code> : "Not selected"}</dd>
        </>
      ) : null}
    </dl>
  );

  return (
    <section className="card" aria-label="Archive preparation">
      <h2>Prepare archive</h2>
      {phase === "confirmation" ? (
        <div className="library-audit-warning" role="group" aria-label="Confirm archive preparation">
          <strong>Review what will be archived</strong>
          {summary}
          <p>Preparing the archive keeps your game files and saves in place.</p>
          {problem ? <p role="status">{problem}</p> : null}
          <div className="row">
            <button type="button" onClick={onConfirm} disabled={problem !== null}>
              Confirm archive preparation
            </button>
            <button type="button" onClick={onCancel}>Cancel</button>
          </div>
        </div>
      ) : (
        <>
          {summary}
          {phase === "selection" ? (
            <>
              {problem ? <p className="muted" role="status">{problem}</p> : null}
              <div className="row">
                <button type="button" onClick={onReview} disabled={problem !== null}>
                  Review archive…
                </button>
              </div>
            </>
          ) : null}
          {phase === "checking" ? (
            <p role="status">Checking archive and saving the verification record…</p>
          ) : null}
          {phase === "verified-and-recorded" && problem === null ? (
            <p role="status">Archive verified and recorded. Your game files and saves are still in place.</p>
          ) : null}
          {phase === "verified-and-recorded" && problem !== null ? (
            <p className="error" role="alert">Archive preparation unconfirmed. {problem}</p>
          ) : null}
          {phase === "verification-failed" || phase === "record-save-failed" ? (
            <p className="error" role="alert">
              {phase === "verification-failed"
                ? "Archive verification failed."
                : "Could not save the archive verification record."}{" "}
              Your game files and saves were kept.
            </p>
          ) : null}
        </>
      )}
      <p className="muted small">Game removal is unavailable.</p>
    </section>
  );
}
