import { useIsMutating, useMutation, useMutationState, useQuery, useQueryClient } from "@tanstack/react-query";
import { cancelLibraryMove, getLibraryPaths, retryLibraryMove, setLibraryPathForGame, setLibraryRoot, type GameCode, type GameSummary, type MoveReport, type PendingLibraryMove } from "./api";
import { CommandErrorNotice } from "./CommandErrorNotice";
import { LibraryRootOverlapWarning } from "./LibraryRootOverlapWarning";
import { cancelConflictQueries } from "./conflictExplanation";
import { PathField } from "./PathField";

const moveKey = ["libraryMove"];
type RecoveryAction = { action: "retry" | "cancel"; token: string };
type MoveRequest = string | null | RecoveryAction;

async function recoverMove(request: RecoveryAction): Promise<MoveReport | null> {
  if (request.action === "retry") return retryLibraryMove(request.token);
  await cancelLibraryMove(request.token);
  return null;
}

export function GlobalLibraryRootEditor({ games, onGamePage }: {
  games: GameSummary[];
  onGamePage: (game: GameCode) => void;
}) {
  const qc = useQueryClient();
  const paths = useQuery({ queryKey: ["libraryPaths"], queryFn: getLibraryPaths });
  const busy = useIsMutating({ mutationKey: moveKey }) > 0;
  const refresh = () => {
    qc.invalidateQueries({ queryKey: ["libraryPaths"] });
    qc.invalidateQueries({ queryKey: ["mods"] });
    qc.invalidateQueries({ queryKey: ["libraryAudit"] });
    cancelConflictQueries(qc);
    qc.invalidateQueries({ queryKey: ["conflicts"] });
  };
  const setRoot = useMutation({
    mutationKey: moveKey,
    meta: { libraryMoveScope: "gmm", libraryMoveName: "the global Library root" },
    mutationFn: (next: MoveRequest) => next !== null && typeof next === "object" ? recoverMove(next) : setLibraryRoot(next),
    onSettled: refresh,
  });
  const p = paths.data;
  return <section className="card" aria-label="Global Library root settings">
    <h2>Global Library root</h2>
    <LibraryMoveExplanation />
    <p className="muted">Global changes affect only Games that inherit this root. Each Game override affects that Game only.</p>
    {p ? <p className="muted small">Games that inherit this root: {games.filter((game) => !p.perGameOverrides[game.code]).map((game) => game.displayName).join(", ") || "None"}.</p> : null}
    <div className="row">
      {games.map((game) => <a key={game.code} href={`#settings-${game.code}`} onClick={(event) => { event.preventDefault(); onGamePage(game.code); }}>
        Library override for {game.displayName}
      </a>)}
    </div>
    {paths.isError ? <CommandErrorNotice error={paths.error} heading="Could not resolve Library paths." detail="Library settings are unavailable until GMM can read their current paths." />
      : !p ? <p className="muted">Resolving paths…</p>
      : <>
        <LibraryRootOverlapWarning overlaps={(p.overlaps ?? []).filter((overlap) => overlap.game === null)} modOverlaps={(p.modOverlaps ?? []).filter((overlap) => !p.perGameOverrides[overlap.game])} />
        <p className="muted small">Default root: <code>{p.defaultRoot}</code></p>
        <p className="muted small">Global override: {p.rootOverride ?? "Not set"}</p>
        <div className="row">
          <PathField label="Global Library root" value={p.effectiveRoot} disabled={busy || !!p.pendingMove} pickerLabel="Change global root…" onApply={(path) => setRoot.mutate(path)} />
        </div>
        <button onClick={() => setRoot.mutate(null)} disabled={busy || !p.rootOverride || !!p.pendingMove}>Reset to default</button>
        {p.pendingMove && <LibraryMoveRecovery pending={p.pendingMove} scope="gmm" busy={busy} recover={(action) => setRoot.mutate(action)} />}
      </>}
    <LibraryMovePendingStatus scope="gmm" />
    <CommandErrorNotice error={setRoot.error} />
    <LibraryMoveResult report={busy ? undefined : setRoot.data} />
  </section>;
}

export function GameLibraryOverrideEditor({ game, displayName, onGlobalPage }: {
  game: GameCode;
  displayName: string;
  onGlobalPage: () => void;
}) {
  const qc = useQueryClient();
  const paths = useQuery({ queryKey: ["libraryPaths"], queryFn: getLibraryPaths });
  const busy = useIsMutating({ mutationKey: moveKey }) > 0;
  const refresh = () => {
    qc.invalidateQueries({ queryKey: ["libraryPaths"] });
    qc.invalidateQueries({ queryKey: ["mods"] });
    qc.invalidateQueries({ queryKey: ["libraryAudit"] });
    cancelConflictQueries(qc);
    qc.invalidateQueries({ queryKey: ["conflicts"] });
  };
  const setPerGame = useMutation({
    mutationKey: moveKey,
    meta: { libraryMoveScope: game, libraryMoveName: displayName },
    mutationFn: (path: MoveRequest) => path !== null && typeof path === "object" ? recoverMove(path) : setLibraryPathForGame(game, path),
    onSettled: refresh,
  });
  const p = paths.data;
  return <section className="card" aria-label={`Library for ${displayName}`}>
    <h2>Library for {displayName}</h2>
    <LibraryMoveExplanation />
    <p className="muted">This override affects {displayName} only.</p>
    <a href="#settings-gmm" onClick={(event) => { event.preventDefault(); onGlobalPage(); }}>View global Library root</a>
    {paths.isError ? <CommandErrorNotice error={paths.error} heading="Could not resolve Library paths." detail="Library settings are unavailable until GMM can read their current paths." />
      : !p ? <p className="muted">Resolving paths…</p>
      : <>
        <LibraryRootOverlapWarning overlaps={(p.overlaps ?? []).filter((overlap) => overlap.game === game || overlap.game === null && !p.perGameOverrides[game])} modOverlaps={(p.modOverlaps ?? []).filter((overlap) => overlap.game === game)} />
        <p className="muted small">{p.perGameOverrides[game] ? `Override for ${displayName}` : "Inherited from the global Library root"}</p>
        <div className="row">
          <PathField label={`${displayName} Library path`} value={p.perGameEffective[game] ?? ""} disabled={busy || !!p.pendingMove} pickerLabel="Change…" onApply={(path) => setPerGame.mutate(path)} />
        </div>
        <button onClick={() => setPerGame.mutate(null)} disabled={busy || !p.perGameOverrides[game] || !!p.pendingMove}>Reset override</button>
        {p.pendingMove && <LibraryMoveRecovery pending={p.pendingMove} scope={game} busy={busy} recover={(action) => setPerGame.mutate(action)} />}
      </>}
    <LibraryMovePendingStatus scope={game} />
    <CommandErrorNotice error={setPerGame.error} />
    <LibraryMoveResult report={busy ? undefined : setPerGame.data} />
  </section>;
}

function LibraryMoveRecovery({ pending, scope, busy, recover }: {
  pending: PendingLibraryMove;
  scope: GameCode | "gmm";
  busy: boolean;
  recover: (action: RecoveryAction) => void;
}) {
  const here = (pending.game ?? "gmm") === scope;
  return <div className="error">
    <p>A Library move is awaiting recovery. Keep both copies and resolve any unavailable path or obstructed Junction.</p>
    {here ? <>
      <button disabled={busy} onClick={() => recover({ action: "retry", token: pending.token })}>Retry Library move</button>
      {pending.canCancel ? <>
        <p>Cancel keeps your current Library and Junctions. Any copied or partial files on the destination drive will remain. GMM will not delete them.</p>
        <button disabled={busy} onClick={() => recover({ action: "cancel", token: pending.token })}>Cancel Library move</button>
      </> : <p>The Library paths have already switched. Finish recovery to use the new Library.</p>}
    </> : <p>Retry on {pending.game ? `${pending.game.toUpperCase()}'s Library override page` : "the global Library root page"}.</p>}
  </div>;
}

function LibraryMovePendingStatus({ scope }: { scope: GameCode | "gmm" }) {
  const pending = useMutationState({
    filters: { mutationKey: moveKey, status: "pending" },
    select: (mutation) => {
      if (mutation.meta?.libraryMoveScope === scope) {
        const request = mutation.state.variables as MoveRequest;
        if (request !== null && typeof request === "object" && request.action === "cancel") return "Cancelling…";
        return request === null ? "Resetting…" : "Moving…";
      }
      const name = mutation.meta?.libraryMoveName;
      return typeof name === "string"
        ? `Another Library operation is in progress for ${name}.`
        : "Another Library operation is in progress.";
    },
  });
  return pending.length > 0 ? <p role="status">{pending[0]}</p> : null;
}

function LibraryMoveExplanation() {
  return <p className="muted">
    Changing a safe path copies and verifies the Library before switching its files and
    Junctions to the new location. GMM keeps the original copies until recovery has
    finished. Repairing an overlap changes only the setting. Non-NTFS targets are refused.
  </p>;
}

function LibraryMoveResult({ report }: { report?: MoveReport | null }) {
  if (report === null) return <p role="status">Library move cancelled. The current Library and Junctions were kept. Copied or partial destination files were left in place.</p>;
  if (!report) return null;
  return <>
    {report.overlap_repair ? <div className="reinstall-action-notice error" role="alert">
      <strong>Library setting changed, but existing Mod folders were not moved.</strong>{" "}
      GMM did not read the overlapping path. The warning remains while any Mod is still
      recorded there; inspect and recover those folders manually.
    </div> : !report.failed_junction_restores.length ? <p role="status">Library move completed.</p> : null}
    <JunctionRestoreFailures failures={report.failed_junction_restores} />
  </>;
}

/** The bytes moved successfully; these individual deployment failures remain. */
function JunctionRestoreFailures({ failures }: { failures: MoveReport["failed_junction_restores"] }) {
  const invalidSelections = failures.filter((failure) => failure.kind === "invalidActiveVariant");
  const retryableRestores = failures.filter((failure) => failure.kind !== "invalidActiveVariant");
  return <>
    {invalidSelections.length > 0 ? <div className="error" role="alert">
      <strong>The Library moved, but some Mods have an invalid Variant selection.</strong>
      <p>GMM left those Mods unlinked. Rebuilding junctions cannot repair a saved Variant selection.</p>
      <ul>{invalidSelections.map((failure) => <li key={`${failure.game}:${failure.mod_id}`} className="small">
        {failure.game.toUpperCase()}: {failure.error}
      </li>)}</ul>
    </div> : null}
    {retryableRestores.length > 0 ? <div className="error">
      <p>The Library moved, but {retryableRestores.length} enabled Mod{retryableRestores.length === 1 ? "" : "s"} could not be linked back into the
        game folder. GMM keeps the original copies. Resolve the obstruction and use
        “Retry Library move” in Library Settings, or restart GMM.</p>
      <ul>{retryableRestores.map((failure) => <li key={`${failure.game}:${failure.mod_id}`} className="small">
        <code>{failure.game}</code> {failure.mod_id}: {failure.error}
      </li>)}</ul>
    </div> : null}
  </>;
}
