import { useLayoutEffect, useRef, useSyncExternalStore } from "react";
import { ArchivePreparation, type ArchivePreparationDisplay } from "../ArchivePreparation";

type Selection = Omit<ArchivePreparationDisplay, "phase">;
export type FakeSession =
  | { kind: "idle"; owner: string }
  | { kind: "pending" | "running" | "unknown" };
export type FakeRequest = {
  operation: number;
  owner: string;
  selection: Selection;
};
export type FakeResult = Pick<FakeRequest, "operation" | "owner"> & (
  | { kind: "unknown" }
  | { kind: "known"; verified: boolean; recorded: boolean; originalsPreserved: boolean }
);
type Prepare = (request: FakeRequest, finish: (result: FakeResult) => void) => void;
type Phase = ArchivePreparationDisplay["phase"] | "unknown";
type Snapshot = {
  revision: number;
  selection: Selection;
  session: FakeSession;
  phase: Phase;
};

function completeSelection({ mode, archiveLocation, save }: Selection) {
  return Boolean(archiveLocation.trim()) && (
    (save.kind === "no-save" && mode === "game-and-save") ||
    ((save.kind === "inside" || save.kind === "outside") && Boolean(save.location.trim()))
  );
}

// Generated-state controller for an isolated acceptance harness. Revision-bound
// intents and an owner-bound result are valid only in their original phase.
export function createArchivePreparationHarness(session: FakeSession, prepare: Prepare) {
  let state: Snapshot = {
    revision: 0,
    session,
    selection: { mode: "game-and-save", archiveLocation: "", save: { kind: "unknown" } },
    phase: "selection",
  };
  const listeners = new Set<() => void>();
  function publish(changes: Partial<Omit<Snapshot, "revision">>) {
    state = { ...state, ...changes, revision: state.revision + 1 };
    listeners.forEach((listener) => listener());
  }
  function current(revision: number, phase: Phase) {
    return state.revision === revision && state.phase === phase;
  }
  return {
    getSnapshot: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    select(revision: number, selection: Selection) {
      if (current(revision, "selection")) publish({ selection });
    },
    setSession(session: FakeSession) {
      const previous = state.session;
      if (previous.kind === session.kind && (previous.kind !== "idle" ||
        (session.kind === "idle" && previous.owner === session.owner))) return;
      // Losing the reviewed authority invalidates confirmation. Losing it
      // during preparation leaves an unresolved attempt, even after recovery.
      const phase = state.phase === "confirmation" ? "selection"
        : state.phase === "checking" ? "unknown" : state.phase;
      publish({ session, phase });
    },
    review(revision: number) {
      if (current(revision, "selection") && state.session.kind === "idle" && completeSelection(state.selection)) {
        publish({ phase: "confirmation" });
      }
    },
    cancel(revision: number) {
      if (current(revision, "confirmation")) publish({ phase: "selection" });
    },
    confirm(revision: number) {
      if (!current(revision, "confirmation") || state.session.kind !== "idle" || !completeSelection(state.selection)) return;
      const request: FakeRequest = {
        operation: state.revision + 1,
        owner: state.session.owner,
        selection: { ...state.selection, save: { ...state.selection.save } },
      };
      // Reserve synchronously before calling the fake, including re-entrant calls.
      publish({ phase: "checking" });
      function finish(result: FakeResult) {
        if (!current(request.operation, "checking") || result.operation !== request.operation || result.owner !== request.owner) return;
        if (result.kind !== "known" || result.originalsPreserved !== true) {
          publish({ phase: "unknown" });
        } else if (result.verified !== true) {
          publish({ phase: "verification-failed" });
        } else if (result.recorded !== true) {
          publish({ phase: "record-save-failed" });
        } else {
          publish({ phase: "verified-and-recorded" });
        }
      }
      try {
        prepare(request, finish);
      } catch {
        // A lost response cannot authorize success or an automatic retry.
        if (current(request.operation, "checking")) publish({ phase: "unknown" });
      }
    },
  };
}

export const generatedChoices = {
  archive: "generated-archive",
  inside: "generated-inside-save",
  // A generated private sibling inside the owned installation, outside the game.
  outside: "generated-private-sibling-save",
};

export function ArchivePreparationHarness({ controller }: {
  controller: ReturnType<typeof createArchivePreparationHarness>;
}) {
  const { revision, selection, session, phase } = useSyncExternalStore(controller.subscribe, controller.getSnapshot);
  const card = useRef<HTMLDivElement>(null);
  const previousPhase = useRef(phase);
  // The reviewed component has no focus props. Exercise its existing buttons
  // through the harness wrapper; a production integration needs a focus contract.
  useLayoutEffect(() => {
    if (phase === previousPhase.current) return;
    previousPhase.current = phase;
    const label = phase === "confirmation" ? "Cancel" : "Review archive…";
    if (phase === "confirmation" || phase === "selection") {
      Array.from(card.current?.querySelectorAll("button") ?? [])
        .find((button) => button.textContent === label)?.focus();
    } else {
      card.current?.focus();
    }
  }, [phase]);

  return (
    <>
      {phase === "selection" && (
        <fieldset>
          <legend>Generated archive choices</legend>
          <label>Package mode
            <select value={selection.mode} onChange={(event) => controller.select(revision, {
              ...selection, mode: event.target.value as Selection["mode"],
            })}>
              <option value="game-and-save">Game and save</option>
              <option value="save-only">Save only</option>
            </select>
          </label>
          <label>Archive choice
            <select value={selection.archiveLocation} onChange={(event) => controller.select(revision, {
              ...selection, archiveLocation: event.target.value,
            })}>
              <option value="">Choose archive</option>
              <option value={generatedChoices.archive}>Generated archive</option>
            </select>
          </label>
          <label>Save choice
            <select value={selection.save.kind}
              onChange={(event) => {
                const choice = event.target.value;
                const save: Selection["save"] = choice === "inside" || choice === "outside"
                  ? { kind: choice, location: generatedChoices[choice] }
                  : choice === "no-save" ? { kind: "no-save" } : { kind: "unknown" };
                controller.select(revision, { ...selection, save });
              }}>
              <option value="unknown">Choose save</option>
              <option value="inside">Generated inside save</option>
              <option value="outside">Generated outside save</option>
              <option value="no-save">No save</option>
            </select>
          </label>
        </fieldset>
      )}
      {(phase === "selection" && session.kind !== "idle") && (
        <p role="alert">Managed session {session.kind}. Archive preparation is unavailable.</p>
      )}
      <div ref={card} tabIndex={-1} onKeyDown={(event) => {
        if (event.key === "Escape" && phase === "confirmation") {
          event.preventDefault();
          controller.cancel(revision);
        }
      }}>
        {phase === "unknown" ? (
          <section aria-label="Archive preparation" className="card">
            <h2>Prepare archive</h2>
            <p role="alert">Archive preparation outcome unknown. Completion could not be confirmed.</p>
            <p>Game removal is unavailable.</p>
          </section>
        ) : (
          <ArchivePreparation display={{ ...selection, phase }}
            onReview={() => controller.review(revision)}
            onCancel={() => controller.cancel(revision)}
            onConfirm={() => controller.confirm(revision)} />
        )}
      </div>
    </>
  );
}
