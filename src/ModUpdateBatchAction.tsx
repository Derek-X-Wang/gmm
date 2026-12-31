import { useRef, useState } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import {
  applyAllModUpdates, stopModUpdateBatch, type BatchMod, type BatchModResult, type GameCode,
  type Mod, type ModUpdateBatchReport, type ModUpdateProgress, type ModUpdateRow,
} from "./api";
import { SessionCheckNotice, useSessionCheck } from "./SessionCheckNotice";
import { commandFailureMessage } from "./commandError";
import { cancelConflictQueries } from "./conflictExplanation";

type BatchView = {
  mods: BatchMod[];
  results: BatchModResult[];
  reading: string;
  started?: boolean;
  batchId?: string;
  current?: BatchMod;
  scanning?: boolean;
  stopRequested?: boolean;
  stopError?: string;
  report?: ModUpdateBatchReport;
  error?: string;
};

/**
 * A batch outlives the per-Game Mod updates panel, which remounts on every
 * Game tab switch, so its id, progress and Stop live in the main screen.
 * `viewedGame` is the Game being viewed, which is the Game a Start click targets.
 */
export function useModUpdateBatches(viewedGame: GameCode) {
  const qc = useQueryClient();
  const requestedStops = useRef(new Set<string>());
  const [batches, setBatches] = useState<Partial<Record<GameCode, BatchView>>>({});
  // TanStack copies the observer's options, scope included, onto a pending
  // mutation, and settlement releases the queue its scope then names. Hold the
  // scope on the running batch's Game until the batch has released its queue.
  const [runningGame, setRunningGame] = useState<GameCode | null>(null);
  const game = runningGame ?? viewedGame;
  // Long-lived state needs a batch guard: a late event from an earlier batch
  // must never overwrite the Game's newer batch.
  const change = (selected: GameCode, batchId: string, update: (old: BatchView) => BatchView) => {
    setBatches((old) => {
      const current = old[selected];
      return current?.batchId === batchId ? { ...old, [selected]: update(current) } : old;
    });
  };
  const apply = useMutation({
    scope: { id: `conflicts-${game}` },
    mutationFn: ({ selected, batchId }: { selected: GameCode; batchId: string }) => applyAllModUpdates(selected, batchId, (event: ModUpdateProgress) => {
      change(selected, batchId, (previous) => {
        // Any progress proves the backend passed its preflight, even if the
        // initial started message was not received.
        const old = { ...previous, started: true };
        switch (event.phase) {
          case "started": return { ...old, mods: event.mods };
          case "applying": return { ...old, current: event.item, reading: `Updating ${event.item.name}…` };
          case "completed": return { ...old, results: [...old.results, event.result] };
          case "checkingConflicts": return { ...old, current: undefined, scanning: true, reading: "Checking Conflicts…" };
        }
      });
    }),
    onSuccess: (report, { selected, batchId }) => {
      change(selected, batchId, (old) => ({ ...old, current: undefined, stopError: undefined, results: report.results, report, reading: report.stopped ? "Batch stopped." : "Batch finished." }));
      if (report.conflicts && !report.conflictError) {
        qc.setQueryData(["conflicts", selected], report.conflicts);
      }
    },
    onError: (error, { selected, batchId }) => {
      change(selected, batchId, (old) => ({
        ...old,
        reading: old.started ? "Batch result unavailable." : "Batch refused before updates started.",
        error: commandFailureMessage(error),
        results: !old.started ? [] : old.mods.map((item) => old.results.find((result) => result.modId === item.modId) ?? {
          ...item, status: "unknown", reason: "No result received. Check the Library before retrying.",
        }),
      }));
    },
    onSettled: (_report, _error, { selected }) => {
      // A rejected command can still leave recovery state. Refresh on either outcome.
      cancelConflictQueries(qc, selected);
      for (const key of ["mods", "modUpdates", "conflicts"]) {
        void qc.invalidateQueries({ queryKey: [key, selected] });
      }
      for (const key of ["variants", "attentionStatus", "libraryAudit"]) {
        void qc.invalidateQueries({ queryKey: [key] });
      }
    },
  });
  const stop = async (selected: GameCode, batchId: string) => {
    if (requestedStops.current.has(batchId)) return;
    requestedStops.current.add(batchId);
    change(selected, batchId, (old) => ({ ...old, stopRequested: true, stopError: undefined }));
    try {
      await stopModUpdateBatch(batchId);
    } catch (error) {
      requestedStops.current.delete(batchId);
      change(selected, batchId, (old) => old.report || old.error ? old : ({
        ...old, stopRequested: false,
        stopError: `Stop request unverified: ${commandFailureMessage(error)} The batch may continue. Try again.`,
      }));
    }
  };
  const start = (selected: GameCode, mods: BatchMod[]) => {
    const batchId = crypto.randomUUID();
    setBatches((old) => ({ ...old, [selected]: {
      batchId, mods, results: [], reading: "Starting updates…",
    } }));
    setRunningGame(selected);
    // Outcomes are rendered by onSuccess/onError; this only ends the hold,
    // after the mutation has settled and released its queue.
    void apply.mutateAsync({ selected, batchId }).catch(() => undefined).finally(() => setRunningGame(null));
  };
  return { batches, apply, start, stop };
}
export type ModUpdateBatches = ReturnType<typeof useModUpdateBatches>;

export function ModUpdateBatchAction({ game, rows, mods, verified, checking, batches: { batches, apply, start: startBatch, stop } }: {
  game: GameCode;
  rows: ModUpdateRow[];
  mods: Pick<Mod, "id" | "name">[];
  verified: boolean;
  checking: boolean;
  batches: ModUpdateBatches;
}) {
  const sessionCheck = useSessionCheck();
  const ahead = rows.filter((row) => row.upstreamAhead);
  const batch = batches[game];
  const report = batch?.report;
  const conflictError = report?.conflictError;
  const conflictReadingUnverified = !!conflictError;
  const sessionBlocked = !sessionCheck.session.isSuccess || !!sessionCheck.session.data;
  const start = () => startBatch(game, ahead.map(({ modId, name }) => ({ modId, name })));
  return <div>
    <button onClick={start} disabled={apply.isPending || checking || !verified || !ahead.length || sessionBlocked}>
      {apply.isPending ? "Applying Mod updates…" : "Apply all Mod updates"}
    </button>
    {apply.isPending && batch && !batch.scanning && apply.variables?.selected === game &&
      <button onClick={() => void stop(game, apply.variables!.batchId)} disabled={batch.stopRequested}>
        Stop after this Mod
      </button>}
    <SessionCheckNotice check={sessionCheck} />
    {sessionCheck.session.isSuccess && sessionCheck.session.data &&
      <p className="muted small">End the Game Session before applying Mod updates.</p>}
    {!verified && <p className="muted small">Available Mod updates are unverified.</p>}
    <p className="muted small">Each update keeps the previous version as a disabled Mod in your Library. To restore it, disable the updated Mod and enable the previous version. Updates run one at a time. Stop after this Mod lets the current Mod finish its metadata fetch, download, and swap. Keep GMM open until it finishes.</p>
    {apply.isPending && apply.variables?.selected !== game &&
      <p role="status">Mod updates are running for {apply.variables?.selected}.</p>}
    {batch && <div>
      <p role="status">{batch.reading} {apply.isPending && apply.variables?.selected === game ? `${batch.results.length} of ${batch.mods.length} processed.` : null}</p>
      {apply.isPending && apply.variables?.selected === game && batch.stopRequested && batch.current &&
        <p>Stop requested. Waiting for {batch.current.name} to finish; later Mods will not start.</p>}
      {batch.stopError && <p role="alert">{batch.stopError}</p>}
      <ul>{batch.results.map((result) => <li key={result.modId}>
        {result.name}: {result.status === "updated" ? "Updated" :
          `${result.status === "failed" ? "Failed" : result.status === "skipped" ? "Skipped" : "Unknown"} — ${result.reason}`}
      </li>)}</ul>
      {batch.error && <p role="alert">{batch.error}{batch.started ? " Conflict check result unavailable." : ""}</p>}
      {conflictError && <p role="alert">Conflicts unverified: {conflictError}</p>}
      {batch.report?.conflicts && <div>
        {!conflictReadingUnverified && <p>{batch.report.conflicts.conflicts.length} Conflicts found after the batch.</p>}
        {conflictReadingUnverified &&
          <p>{batch.report.conflicts.conflicts.length} known Conflicts found; the full result is unverified.</p>}
        <ul>{batch.report.conflicts.conflicts.map((conflict) => <li key={conflict.hash}>
          Hash {conflict.hash}: {conflict.mod_ids.map((id) =>
            mods.find((mod) => mod.id === id)?.name ?? id).join(", ")}
        </li>)}</ul>
      </div>}
    </div>}
  </div>;
}
