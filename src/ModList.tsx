import React, { useEffect, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import {
  adoptFolder,
  applyModUpdate,
  detectConflicts,
  importGamebanana,
  importZip,
  listMods,
  listModUpdates,
  listVariants,
  retryReinstallRecovery,
  releaseEnabledTransition as releaseEnabledTransitionRequest,
  retireInterruptedEnabledTransition,
  setActiveVariant,
  setModEnabled,
  setModUpdateCheckEnabled,
  type Conflict,
  type GameCode as ApiGameCode,
  type Mod,
} from "./api";
import { SessionCheckNotice, useSessionCheck } from "./SessionCheckNotice";
import { useRecoveryOutcomes } from "./RecoveryOutcome";
import { EnabledTransitionRecoveryWarning } from "./EnabledTransitionRecoveryWarning";
import {
  ReinstallRecoveryNotices,
  ReinstallRecoveryWarning,
  type ReinstallRecoveryFeedback,
} from "./ReinstallRecoveryWarning";
import { CommandErrorNotice } from "./CommandErrorNotice";
import { commandFailureMessage } from "./commandError";
import { ModDetailPanel } from "./ModDetailPanel";
import { evidenceDetail, evidenceValue, readEvidence, type Evidence } from "./queryEvidence";
import {
  cancelConflictQueries,
  explainIniConflicts,
  hasOnlyInFlightOmissions,
  type IniConflictAction,
} from "./conflictExplanation";

export { hasOnlyInFlightOmissions };

/**
 * Per-mod badge that surfaces an available upstream version + Apply
 * + per-mod opt-out toggle. Renders nothing for mods without a
 * gamebanana_id.
 *
 * The update rows are one Game-wide read shared by every badge, so a Mod's
 * own badge used to disappear when that read failed — the same render as a Mod
 * with no upstream update, and the same render as a Mod the user opted out of
 * checking. The reading goes through `readEvidence` so that "no update" is only
 * ever said about a row GMM actually read, and so that the per-Mod check
 * control survives a failed read of someone else's data.
 */
function ModUpdateBadge({
  modId,
  modName,
  game,
  disabled = false,
}: {
  modId: string;
  modName: string;
  game: ApiGameCode;
  disabled?: boolean;
}) {
  const qc = useQueryClient();
  const rows = useQuery({
    queryKey: ["modUpdates", game],
    queryFn: () => listModUpdates(game),
  });
  const apply = useMutation({
    mutationFn: () => applyModUpdate(modId),
    onSettled: () => {
      qc.invalidateQueries({ queryKey: ["mods", game] });
      qc.invalidateQueries({ queryKey: ["modUpdates", game] });
      qc.invalidateQueries({ queryKey: ["variants", modId] });
      cancelConflictQueries(qc, game);
      qc.invalidateQueries({ queryKey: ["conflicts", game] });
    },
  });
  const toggle = useMutation({
    mutationFn: (enabled: boolean) => setModUpdateCheckEnabled(modId, enabled),
    onSuccess: () => qc.invalidateQueries({ queryKey: ["modUpdates", game] }),
  });

  const evidence = readEvidence(rows);
  const row = evidenceValue(evidence)?.find((r) => r.modId === modId);
  if (!row) {
    // A first read still in flight has nothing to report yet; the badge appears
    // when it lands. A read that succeeded and has no row for this Mod is the
    // one honest "no update here", and renders as it always did.
    if (evidence.kind === "pending" || evidence.kind === "fresh") {
      return <CommandErrorNotice error={apply.error} />;
    }
    return (
      <>
        <span className="conflict-inline">
          <span className="muted small">
            {`Update status unknown — GMM could not ${evidence.kind === "stale" ? "refresh" : "read"} `}
            {`this Game's Mod updates. ${evidenceDetail(evidence)}`}
          </span>
          {/* The check preference is this Mod's own setting. Offer it as the two
              states it can be set to, rather than a checkbox that would have to
              show one of them as current without having read it. */}
          <span className="toggle" role="group" aria-label={`Set update checks for ${modName}`}>
            {([true, false] as const).map((enabled) => (
              <button
                key={String(enabled)}
                type="button"
                disabled={disabled || toggle.isPending}
                onClick={() => toggle.mutate(enabled)}
              >
                {enabled ? "Check for updates" : "Don't check"}
              </button>
            ))}
          </span>
        </span>
        <CommandErrorNotice error={apply.error} />
      </>
    );
  }
  return (
    <>
      <span className="conflict-inline">
        {row.upstreamAhead ? (
          <button
            className="update-pill"
            onClick={() => apply.mutate()}
            disabled={disabled || apply.isPending}
            title={`Update to ${row.upstreamVersion}. Keeps the previous version as a disabled Mod. To restore it, disable the updated Mod and enable the previous version.`}
          >
            {apply.isPending ? "Applying…" : `Update → ${row.upstreamVersion}`}
          </button>
        ) : null}
        {row.upstreamAhead && <span className="muted small">Keeps previous version disabled in your Library.</span>}
        <label className="toggle" style={{ marginLeft: "0.4rem" }}>
          <input
            type="checkbox"
            checked={row.updateCheckEnabled}
            disabled={disabled || toggle.isPending}
            onChange={(e) => toggle.mutate(e.currentTarget.checked)}
          />
          <span className="muted small">check</span>
        </label>
        {evidence.kind === "stale" ? (
          <span className="muted small">
            {" · update status unverified: GMM could not re-read this Game's Mod updates. "}
            {evidenceDetail(evidence)}
          </span>
        ) : null}
      </span>
      <CommandErrorNotice error={apply.error} />
    </>
  );
}

/**
 * What GMM knows about this Game's Mod Library, said out loud.
 *
 * The heading beside this notice carries a Mod count, and may only carry one
 * for a read that is both established and current. This is where every other
 * case is accounted for: a failed read keeps rendering the command failure it
 * always did, and a paused read — which keeps `status: "success"` and sets only
 * `fetchStatus`, so nothing else notices it — used to show nothing at all.
 */
function LibraryReadNotice({ evidence }: { evidence: Evidence<Mod[]> }) {
  if (evidence.kind === "fresh" || evidence.kind === "pending") return null;
  const message = evidence.kind === "stale"
    ? "GMM could not refresh this Game's Mod Library, so the Mod count is withheld and the Mods listed are from the previous read."
    : "GMM could not read this Game's Mod Library. This is not an empty Library.";
  return (
    <>
      <CommandErrorNotice error={"error" in evidence ? evidence.error : null} />
      <p className="muted small" role="status">
        {/* A failed read already names its failure above; do not repeat it. */}
        {"error" in evidence ? message : `${message} ${evidenceDetail(evidence)}`}
      </p>
    </>
  );
}

export function ModList({ game, displayName }: { game: ApiGameCode; displayName: string }) {
  const queryClient = useQueryClient();
  const sectionRef = useRef<HTMLElement>(null);
  const [recoveryFeedback, setRecoveryFeedback] =
    useState<ReinstallRecoveryFeedback>(null);
  useEffect(() => setRecoveryFeedback(null), [game]);
  const mods = useQuery({
    queryKey: ["mods", game],
    queryFn: () => listMods(game),
  });
  // The whole Library reading goes through the evidence rule, so the heading
  // cannot state a count GMM has not just read. `establishedMods` is the list
  // a read did establish, stale or not, and is what the rows below show.
  const modsEvidence = readEvidence(mods);
  const establishedMods = evidenceValue(modsEvidence);
  const [selection, setSelection] = useState<{ game: ApiGameCode; id: string } | null>(null);
  // Keep identity through refreshes, but never resurrect a removed Mod or a
  // previous Game's selection. Unknown query data is not an empty Library.
  useEffect(() => {
    setSelection((previous) => previous && (previous.game !== game
      || (establishedMods !== undefined && !establishedMods.some((mod) => mod.id === previous.id)))
      ? null : previous);
  }, [game, establishedMods]);
  const selectedId = selection?.game === game
    && establishedMods?.some((mod) => mod.id === selection.id) ? selection.id : null;

  const renderedMods = establishedMods ?? [];
  const rowRefs = useRef(new Map<string, HTMLLIElement>());
  const [highlightedModId, setHighlightedModId] = useState<string | null>(null);
  const [conflictActionNotice, setConflictActionNotice] = useState("");
  const highlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => {
    setHighlightedModId(null);
    setConflictActionNotice("");
    if (highlightTimerRef.current !== null) {
      clearTimeout(highlightTimerRef.current);
      highlightTimerRef.current = null;
    }
  }, [game]);
  useEffect(() => () => {
    if (highlightTimerRef.current !== null) clearTimeout(highlightTimerRef.current);
  }, []);
  const focusModRow = (modId: string) => {
    const row = rowRefs.current.get(modId);
    const name = renderedMods.find((mod) => mod.id === modId)?.name ?? modId;
    if (row) {
      row.scrollIntoView?.({ block: "nearest" });
      row.focus();
    }
    setHighlightedModId(modId);
    setConflictActionNotice(`Focused ${name} in the Mod list. No Mod settings were changed.`);
    if (highlightTimerRef.current !== null) clearTimeout(highlightTimerRef.current);
    highlightTimerRef.current = setTimeout(() => {
      setHighlightedModId(null);
      highlightTimerRef.current = null;
    }, 1800);
  };
  const [inspectorOpen, setInspectorOpen] = useState(false);
  const [focusInspector, setFocusInspector] = useState(false);
  const inspectorCloseRef = useRef<HTMLButtonElement>(null);
  const inspectorId = React.useId();
  const selectionHintId = React.useId();
  const selectRow = (id: string) => {
    setSelection({ game, id });
    setFocusInspector(false);
    setInspectorOpen(true);
  };
  const closeInspector = () => {
    setInspectorOpen(false);
    (selectedId ? rowRefs.current.get(selectedId) : sectionRef.current)?.focus();
  };
  const navigateRows = (event: React.KeyboardEvent<HTMLLIElement>, id: string) => {
    // Inner controls keep their native keys, including Variant radio arrows.
    if (event.target !== event.currentTarget || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (event.key === "F6") {
      event.preventDefault();
      selectRow(id);
      if (inspectorOpen) inspectorCloseRef.current?.focus();
      else setFocusInspector(true);
      return;
    }
    if (event.key === "Escape" && inspectorOpen) {
      event.preventDefault();
      closeInspector();
      return;
    }
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      selectRow(id);
      return;
    }
    const index = renderedMods.findIndex((mod) => mod.id === id);
    if (index < 0) return;
    const next = event.key === "ArrowDown" ? Math.min(index + 1, renderedMods.length - 1)
      : event.key === "ArrowUp" ? Math.max(index - 1, 0)
      : event.key === "Home" ? 0
      : event.key === "End" ? renderedMods.length - 1 : null;
    if (next === null) return;
    event.preventDefault();
    const nextId = renderedMods[next].id;
    selectRow(nextId);
    rowRefs.current.get(nextId)?.focus();
  };

  const conflicts = useQuery({
    queryKey: ["conflicts", game],
    queryFn: () => detectConflicts(game),
  });
  const conflictEvidence = readEvidence(conflicts);
  const conflictReport = evidenceValue(conflictEvidence);
  const conflictUnverified = conflictEvidence.kind === "stale" || conflictEvidence.kind === "unavailable";
  // Like VariantSelector below, reading cached fetchStatus tracks the in-flight
  // request state without changing readEvidence; readEvidence already subscribes
  // to fetchStatus on both observers so ModList re-renders as each read settles.
  const modsSettled = queryClient.getQueryState(["mods", game])?.fetchStatus === "idle";
  const conflictsSettled = queryClient.getQueryState(["conflicts", game])?.fetchStatus === "idle";
  const conflictExplanation = explainIniConflicts(conflictEvidence, modsEvidence, {
    readsSettled: modsSettled && conflictsSettled,
  });
  const handleConflictAction = (action: IniConflictAction) => {
    if (action.kind === "retry") {
      void conflicts.refetch();
      return;
    }
    focusModRow(action.modId);
  };
  const check = useSessionCheck();
  const { session } = check;
  const sessionBlocked = !session.isSuccess || !!session.data;

  const toggle = useMutation({
    mutationFn: ({ id, enabled }: { id: string; enabled: boolean }) =>
      setModEnabled(id, enabled, game),
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: ["mods", game] });
      cancelConflictQueries(queryClient, game);
      queryClient.invalidateQueries({ queryKey: ["conflicts", game] });
    },
  });

  const retryRecovery = useMutation({
    mutationFn: ({ id }: { id: string; name: string }) => retryReinstallRecovery(id),
    onSuccess: (outcome, mod) => {
      // The callout/button can disappear after the refetch. Move focus to the
      // stable section, while the separately mounted live region announces.
      sectionRef.current?.focus();
      setRecoveryFeedback(
        outcome.status === "recovered" || outcome.status === "alreadyRecovered"
          ? {
              kind: outcome.status,
              modName: mod.name,
            }
          : {
              kind: "stillQuarantined",
              modName: mod.name,
              reason: outcome.recovery.reason,
            },
      );
    },
    onError: (error, mod) => {
      sectionRef.current?.focus();
      setRecoveryFeedback({
        kind: "stillQuarantined",
        modName: mod.name,
        reason: commandFailureMessage(error),
      });
    },
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: ["mods", game] });
      cancelConflictQueries(queryClient, game);
      queryClient.invalidateQueries({ queryKey: ["conflicts", game] });
    },
  });

  const retirement = useRecoveryOutcomes();
  const retireEnabledTransition = useMutation({
    mutationFn: ({ id }: { id: string; name: string; game: ApiGameCode }) =>
      retireInterruptedEnabledTransition(id),
    onMutate: ({ name, game }) => retirement.start(game, `Retiring the transition producer for ${name}…`),
    onSuccess: (_, { name, game }) => retirement.finish(game,
      `Transition producer retired or already absent for ${name}. GMM did not verify process identity; refreshed Mod status shows whether deployment recovery is still pending.`),
    onError: (error, { game }) => retirement.finish(game,
      `Could not retire the transition producer: ${commandFailureMessage(error)}`, true),
    onSettled: (_, __, { game }) => {
      queryClient.invalidateQueries({ queryKey: ["mods", game] });
      cancelConflictQueries(queryClient, game);
      queryClient.invalidateQueries({ queryKey: ["conflicts", game] });
    },
  });

  const releaseEnabledTransition = useMutation({
    mutationFn: ({ id }: { id: string; name: string; game: ApiGameCode }) =>
      releaseEnabledTransitionRequest(id),
    onMutate: ({ name, game }) => retirement.start(game, `Releasing the interrupted enable or disable for ${name}…`),
    onSuccess: (_, { name, game }) => retirement.finish(game,
      `Released the interrupted enable or disable for ${name}. GMM does not know whether ${name} is enabled; enable or disable it to settle that.`),
    onError: (error, { game }) => retirement.finish(game,
      `Could not release the interrupted enable or disable: ${commandFailureMessage(error)}`, true),
    onSettled: (_, __, { game }) => {
      queryClient.invalidateQueries({ queryKey: ["mods", game] });
      cancelConflictQueries(queryClient, game);
      queryClient.invalidateQueries({ queryKey: ["conflicts", game] });
    },
  });

  // "Your Library has no Mods" is a claim about now, so only a current read
  // may make it. A read whose refresh failed or paused falls back to the
  // ordinary list, where LibraryReadNotice says what GMM could not establish.
  const confirmedEmpty = modsEvidence.kind === "fresh" && modsEvidence.value.length === 0;

  const invalidate = () => {
    queryClient.invalidateQueries({ queryKey: ["mods", game] });
    queryClient.invalidateQueries({ queryKey: ["libraryAudit", game] });
    queryClient.invalidateQueries({ queryKey: ["modUpdates", game] });
  };

  return (
    <section ref={sectionRef} className="card" tabIndex={-1}>
      <ReinstallRecoveryNotices feedback={recoveryFeedback} />
      {retirement.region(game, `${displayName} deployment recovery outcome`)}
      <div className={confirmedEmpty ? "mod-import-landing" : "row row--between"}>
        <h2>
          {confirmedEmpty
            ? `Add Mods for ${displayName}`
            : modsEvidence.kind === "fresh" ? `Mods (${modsEvidence.value.length})` : "Mods"}
          {conflictReport && conflictReport.omitted.length > 0 ? (
            <span className="conflict-badge">
              {conflictReport.conflicts.length > 0
                ? <> · {conflictReport.conflicts.length} conflict{conflictReport.conflicts.length === 1 ? "" : "s"}</>
                : " · no conflicts found yet"}
              {" · "}{conflictReport.omitted.length} Mod{conflictReport.omitted.length === 1 ? "" : "s"} unscanned
            </span>
          ) : conflictReport && conflictReport.conflicts.length > 0 ? (
            <span className="conflict-badge"> · {conflictReport.conflicts.length} conflict{conflictReport.conflicts.length === 1 ? "" : "s"}</span>
          ) : null}
        </h2>
        {confirmedEmpty ? <p className="muted">Your Library has no Mods for {displayName}. Choose how to add your first Mod.</p> : null}
        <div className={confirmedEmpty ? "mod-import-routes" : "row"}>
          {/* Discard each import draft on a Game change, keeping ModList's own lifetime. */}
          <div className="mod-import-route">
            {confirmedEmpty ? <h3>Adopt for {displayName}</h3> : null}
            {confirmedEmpty ? <p className="muted small">Bring an existing Mod folder into your Library.</p> : null}
            <AdoptButton key={`adopt:${game}`} game={game} onAdopted={invalidate} />
          </div>
          <div className="mod-import-route">
            {confirmedEmpty ? <h3>Import ZIP for {displayName}</h3> : null}
            {confirmedEmpty ? <p className="muted small">Choose a downloaded Mod archive.</p> : null}
            <ImportZipButton key={`zip:${game}`} game={game} onImported={invalidate} />
          </div>
          <div className="mod-import-route">
            {confirmedEmpty ? <h3>GameBanana for {displayName}</h3> : null}
            {confirmedEmpty ? <p className="muted small">Paste a Mod URL or submission ID.</p> : null}
            <GameBananaImport key={`gamebanana:${game}`} game={game} onImported={invalidate} />
          </div>
        </div>
      </div>
      <ZipDropZone key={`drop:${game}`} game={game} displayName={displayName} onImported={invalidate} />

      {modsEvidence.kind === "pending" ? <p>Loading…</p> : null}
      <LibraryReadNotice evidence={modsEvidence} />
      <CommandErrorNotice
        error={conflictUnverified && "error" in conflictEvidence ? conflictEvidence.error : undefined}
        heading="GMM could not check this game's Mod conflicts."
        detail="Conflict information is unavailable; this is not a “no conflicts” result."
      />

      {conflictExplanation ? (
        <div
          className={`conflict-summary conflict-summary--${conflictExplanation.tone}`}
          data-conflict-outcome={conflictExplanation.kind}
        >
          <p className="conflict-summary__headline">{conflictExplanation.headline}</p>
          {conflictExplanation.action ? (
            <div className="conflict-summary__actions">
              <button
                type="button"
                onClick={() => handleConflictAction(conflictExplanation.action!)}
              >
                {conflictExplanation.action.label}
              </button>
            </div>
          ) : null}
          {conflictActionNotice ? (
            <p className="small muted" role="status" aria-live="polite">
              {conflictActionNotice}
            </p>
          ) : null}
          <details className="conflict-summary__details">
            <summary>Conflict evidence</summary>
            {conflictExplanation.statusDetail ? <p>{conflictExplanation.statusDetail}</p> : null}
            <p>{conflictExplanation.scopeNote}</p>
            {conflictExplanation.entries.length > 0 ? (
              <ul>
                {conflictExplanation.entries.map((entry) => (
                  <li key={entry.hash}>
                    Hash {entry.hash}
                    {entry.sections.length > 0 ? ` (${entry.sections.join(", ")})` : ""}:{" "}
                    {entry.modNames.join(", ")}
                  </li>
                ))}
              </ul>
            ) : null}
            {conflictExplanation.omissions.length > 0 ? (
              <ul>
                {conflictExplanation.omissions.map((entry) => (
                  <li key={entry.modId}>
                    {entry.modName}: {entry.reasonText}
                  </li>
                ))}
              </ul>
            ) : null}
          </details>
        </div>
      ) : null}
      <SessionCheckNotice check={check} />
      <div className="mod-workspace">
      <div className="mod-workspace__list">
      <p id={selectionHintId} className="muted small">
        Select a Mod to show its details. Use Up and Down to move between Mods, Enter or Space to select, F6 to focus details, and Escape to close them.
      </p>
      {renderedMods.length > 0 ? <ul className="mods" aria-describedby={selectionHintId}>
        {renderedMods.map((m) => (
          <li
            key={m.id}
            data-mod-id={m.id}
            ref={(row) => {
              if (row) rowRefs.current.set(m.id, row);
              else rowRefs.current.delete(m.id);
            }}
            aria-label={m.name}
            aria-current={selectedId === m.id ? "true" : undefined}
            aria-controls={inspectorId}
            tabIndex={0}
            onClick={(event) => {
              selectRow(m.id);
              // A background click focuses the row; controls retain focus and
              // their ordinary action when the click bubbles through the row.
              if (!(event.target as HTMLElement).closest("a, button, input, label, select, textarea, summary")) {
                event.currentTarget.focus();
              }
            }}
            onKeyDown={(event) => navigateRows(event, m.id)}
            className={`mods__row${selectedId === m.id ? " mods__row--selected" : ""}${m.reinstallRecovery || m.enabledTransitionRecovery ? " mods__row--quarantined" : ""}${highlightedModId === m.id ? " mods__row--conflict-focus" : ""}`}
          >
            <div className="mods__main">
              <strong>{m.name}</strong>
              <span className="muted"> · {m.source}</span>
              {m.source === "gamebanana" && m.sourceUrl ? (
                <>
                  {" · "}
                  <a href={m.sourceUrl} target="_blank" rel="noreferrer" className="muted small">
                    View on GameBanana
                  </a>
                  {m.version ? <span className="muted small"> · v{m.version}</span> : null}
                  <ModUpdateBadge
                    modId={m.id}
                    modName={m.name}
                    game={game}
                    disabled={
                      m.reinstallRecovery !== null || m.enabledTransitionRecovery !== null
                    }
                  />
                </>
              ) : null}
              <ConflictBadge
                modId={m.id}
                conflicts={conflictReport?.conflicts ?? []}
                count={conflictReport?.per_mod_count[m.id] ?? 0}
                omitted={conflictReport?.omitted.find((entry) => entry.mod_id === m.id)?.cause}
                incomplete={(conflictReport?.omitted.length ?? 0) > 0 || conflictUnverified}
                inFlightOnly={hasOnlyInFlightOmissions(conflictReport?.omitted ?? [])}
                stale={conflictEvidence.kind === "stale"}
              />
              <VariantSelector
                modId={m.id}
                game={game}
                disabled={
                  m.reinstallRecovery !== null || m.enabledTransitionRecovery !== null
                }
              />
              {m.reinstallRecovery ? (
                <ReinstallRecoveryWarning
                  modName={m.name}
                  recovery={m.reinstallRecovery}
                  pending={retryRecovery.isPending}
                  disabled={sessionBlocked}
                  onRetry={() => retryRecovery.mutate({ id: m.id, name: m.name })}
                />
              ) : null}
              {m.enabledTransitionRecovery ? (
                <EnabledTransitionRecoveryWarning
                  modName={m.name}
                  recovery={m.enabledTransitionRecovery}
                  pending={
                    (retireEnabledTransition.isPending &&
                      retireEnabledTransition.variables?.id === m.id) ||
                    (releaseEnabledTransition.isPending && releaseEnabledTransition.variables?.id === m.id)
                  }
                  onRetire={() =>
                    retireEnabledTransition.mutate({ id: m.id, name: m.name, game })
                  }
                  onRelease={() => releaseEnabledTransition.mutate({ id: m.id, name: m.name, game })}
                />
              ) : null}
            </div>
            <div>
              {m.enabledTransitionRecovery?.released ? (
                <div className="toggle" role="group" aria-label={`Set ${m.name} state`}>
                  <span>Unknown · GMM does not know if this Mod is enabled</span>
                  {([true, false] as const).map((enabled) => (
                    <button
                      key={String(enabled)}
                      type="button"
                      disabled={toggle.isPending || sessionBlocked || m.reinstallRecovery !== null}
                      onClick={() => toggle.mutate({ id: m.id, enabled })}
                    >
                      {enabled ? "Enable" : "Disable"}
                    </button>
                  ))}
                </div>
              ) : (
              <label className="toggle">
                <input
                  type="checkbox"
                  checked={m.enabled}
                  disabled={
                    toggle.isPending ||
                    sessionBlocked ||
                    m.reinstallRecovery !== null ||
                    m.enabledTransitionRecovery !== null
                  }
                  onChange={(e) =>
                    toggle.mutate({ id: m.id, enabled: e.currentTarget.checked })
                  }
                />
                <span>
                  {m.enabledTransitionRecovery
                    ? "Unavailable · deployment recovery pending"
                    : m.reinstallRecovery
                    ? m.reinstallRecovery.junctionWithdrawn
                      ? "Unavailable"
                      : "Unavailable · may still be loading"
                    : m.enabled
                      ? "Enabled"
                      : "Disabled"}
                </span>
              </label>
              )}
            </div>
          </li>
        ))}
      </ul> : null}
      <CommandErrorNotice error={toggle.error} />
      </div>
      <ModDetailPanel
        id={inspectorId}
        open={inspectorOpen}
        focusOnOpen={focusInspector}
        closeButtonRef={inspectorCloseRef}
        mod={renderedMods.find((mod) => mod.id === selectedId) ?? null}
        onClose={closeInspector}
      />
      </div>
      {!inspectorOpen && renderedMods.length > 0 ? <button type="button" className="mod-details-open" aria-controls={inspectorId}
        onClick={() => { setFocusInspector(true); setInspectorOpen(true); }}>Show Mod details</button> : null}
    </section>
  );
}

function AdoptButton({
  game,
  onAdopted,
}: {
  game: ApiGameCode;
  onAdopted: () => void;
}) {
  const [name, setName] = useState("");
  const [picked, setPicked] = useState<string | null>(null);
  const [open_, setOpen_] = useState(false);

  const adopt = useMutation({
    mutationFn: async () => {
      if (!picked || !name.trim()) throw new Error("pick a folder and enter a name");
      return adoptFolder(game, picked, name.trim());
    },
    onSuccess: () => {
      setPicked(null);
      setName("");
      setOpen_(false);
    },
    onSettled: onAdopted,
  });

  const pickFolder = async () => {
    const result = await open({ directory: true, multiple: false });
    if (typeof result === "string") setPicked(result);
  };

  if (!open_) {
    return <button onClick={() => setOpen_(true)}>Adopt folder…</button>;
  }

  return (
    <div className="adopt">
      <input
        placeholder="Display name (e.g. Hu Tao Skin)"
        value={name}
        onChange={(e) => setName(e.currentTarget.value)}
      />
      <button onClick={pickFolder}>{picked ? "Folder selected" : "Pick mod folder"}</button>
      {picked ? <code className="muted small">{picked}</code> : null}
      <div className="row">
        <button onClick={() => adopt.mutate()} disabled={adopt.isPending || !picked || !name.trim()}>
          {adopt.isPending ? "Adopting…" : "Adopt"}
        </button>
        <button onClick={() => setOpen_(false)} disabled={adopt.isPending}>
          Cancel
        </button>
      </div>
      <CommandErrorNotice error={adopt.error} />
    </div>
  );
}

/**
 * GameBanana URL paste form. User pastes a mod URL or bare submission
 * ID; backend resolves it via apiv11, downloads the first .zip, and
 * routes through the slice-1b ingest path. Network goes through the
 * configured proxy (slice 14).
 */
function GameBananaImport({
  game,
  onImported,
}: {
  game: ApiGameCode;
  onImported: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [input, setInput] = useState("");
  const ingest = useMutation({
    mutationFn: () => importGamebanana(game, input.trim()),
    onSuccess: () => {
      setInput("");
      setOpen(false);
    },
    onSettled: onImported,
  });

  if (!open) {
    return <button onClick={() => setOpen(true)}>Paste GameBanana URL…</button>;
  }
  return (
    <div className="adopt">
      <input
        placeholder="https://gamebanana.com/mods/1234567 or a bare ID"
        value={input}
        onChange={(e) => setInput(e.currentTarget.value)}
      />
      <div className="row">
        <button
          onClick={() => ingest.mutate()}
          disabled={ingest.isPending || !input.trim()}
        >
          {ingest.isPending ? "Resolving…" : "Import"}
        </button>
        <button onClick={() => setOpen(false)} disabled={ingest.isPending}>
          Cancel
        </button>
      </div>
      <CommandErrorNotice error={ingest.error} />
    </div>
  );
}

/**
 * Per-mod conflict count + click-to-expand list of the conflicting
 * hashes with which other Mods share them. v1 just shows the
 * information — priority-order resolution (MO2-style) is v1.1.
 */
function ConflictBadge({
  modId,
  conflicts,
  count,
  omitted,
  incomplete,
  inFlightOnly,
  stale,
}: {
  modId: string;
  conflicts: Conflict[];
  count: number;
  omitted: "inFlight" | "unestablished" | undefined;
  incomplete: boolean;
  inFlightOnly: boolean;
  stale: boolean;
}) {
  const [open, setOpen] = useState(false);
  if (omitted === "inFlight") return <span className="muted small">Conflicts unscanned — enable/disable transition in flight</span>;
  if (omitted) return <span className="muted small">Conflicts unscanned</span>;
  if (!count) return null;
  const mine = conflicts.filter((c) => c.mod_ids.includes(modId));
  return (
    <span className="conflict-inline">
      <button
        className="conflict-pill"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        title={stale ? "Previous Conflict reading; current impact unknown." : incomplete ? (inFlightOnly
          ? "A Mod with an enable/disable transition in flight was not scanned; the full result is unverified."
          : "A Mod needing recovery was not scanned; the full result is unverified.") : "Click for details"}
      >
        {count} conflict{count === 1 ? "" : "s"}{incomplete ? " (partial)" : ""}
      </button>
      {open ? (
        <div className="conflict-detail">
          {mine.map((c) => {
            const others = c.mod_ids.filter((m) => m !== modId);
            return (
              <p key={c.hash} className="muted small">
                <code>{c.hash}</code> shared with {others.length} other mod{others.length === 1 ? "" : "s"}.
              </p>
            );
          })}
        </div>
      ) : null}
    </span>
  );
}

/**
 * Inline radio list of Variants for a Mod. Renders nothing for Mods
 * with 0 or 1 Variants — the AC explicitly says single-folder mods
 * see no UI change. Switching the active Variant retargets the
 * junction in place; no full toggle cycle needed.
 *
 * "No Variant to choose" is a claim, so it is made only about a list GMM read.
 * The reading goes through `readEvidence`: an unread list says so instead of
 * rendering the single-folder Mod's silence, and a list whose refresh failed or
 * paused keeps its choice but stops presenting it as current.
 */
function VariantSelector({
  modId,
  game,
  disabled = false,
}: {
  modId: string;
  game: ApiGameCode;
  disabled?: boolean;
}) {
  const qc = useQueryClient();
  const v = useQuery({
    queryKey: ["variants", modId],
    queryFn: () => listVariants(modId),
  });
  const switchVariant = useMutation({
    mutationFn: (variantId: string) => setActiveVariant(modId, variantId, game),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ["variants", modId] });
      cancelConflictQueries(qc, game);
      qc.invalidateQueries({ queryKey: ["conflicts", game] });
    },
  });

  // A refresh in flight still holds off a switch, as it always has — including
  // the refresh this component's own switch triggers. That is a fact about the
  // request, not a claim about the value, which is why the evidence rule has no
  // case for it: the cached fetch status answers it directly. Reading the cache
  // rather than subscribing to it keeps this to the renders the observer below
  // already causes, since reading `fetchStatus` through `readEvidence` tracks
  // it. That indirect coupling is pinned by the ModList.evidence test "holds off
  // a Variant switch while a refresh of the Variant list is in flight"; without
  // it, a change to what `readEvidence` touches would stop the radios
  // disabling in silence.
  const refreshing = qc.getQueryState(["variants", modId])?.fetchStatus === "fetching";

  const evidence = readEvidence(v);
  if (evidence.kind === "pending") return null;
  const list = evidenceValue(evidence);
  if (!list) {
    // A successful read with no list reports nothing, as before.
    if (evidence.kind === "fresh") return null;
    return (
      <p className="muted small" role="status">
        {evidence.kind === "stale"
          ? "GMM could not refresh this Mod's Variants."
          : "GMM could not read this Mod's Variants, so it cannot tell whether there is a Variant to choose."}
        {" "}
        {evidenceDetail(evidence)}
      </p>
    );
  }
  // A Mod with no choice to offer stays silent, including when the read that
  // established that could not be refreshed. This renders once per Mod row, so
  // a line here would appear on every single-folder row at once, and a stale
  // "no choice to offer" changes nothing the user can act on. The unavailable
  // case above is the one that must speak, because the Variant count is
  // precisely what GMM does not know there.
  if (list.variants.length < 2) return null;

  return (
    <div className="variants">
      {list.variants.map((variant) => {
        const active = variant.id === list.activeVariantId;
        return (
          <label key={variant.id} className="variants__row">
            <input
              type="radio"
              name={`variant-${modId}`}
              checked={active}
              disabled={disabled || switchVariant.isPending || refreshing}
              onChange={() => switchVariant.mutate(variant.id)}
            />
            <span>{variant.name}</span>
          </label>
        );
      })}
      {evidence.kind === "stale" ? (
        <p className="muted small" role="status">
          GMM could not refresh this Mod's Variants; the choice above is from the previous read.
          {" "}
          {evidenceDetail(evidence)}
        </p>
      ) : null}
      <CommandErrorNotice error={switchVariant.error} />
    </div>
  );
}

/**
 * File-picker entry point for ZIP import. Mirrors the AdoptButton shape
 * — both flows produce a Mod row in the same list. The drop-zone below
 * calls the same `importZip` Tauri command.
 */
function ImportZipButton({
  game,
  onImported,
}: {
  game: ApiGameCode;
  onImported: () => void;
}) {
  const [name, setName] = useState("");
  const [picked, setPicked] = useState<string | null>(null);
  const [open_, setOpen_] = useState(false);

  const importMutation = useMutation({
    mutationFn: async () => {
      if (!picked || !name.trim()) throw new Error("pick a ZIP and enter a name");
      return importZip(game, picked, name.trim());
    },
    onSuccess: () => {
      setPicked(null);
      setName("");
      setOpen_(false);
    },
    onSettled: onImported,
  });

  const pickZip = async () => {
    const result = await open({
      multiple: false,
      filters: [{ name: "ZIP archive", extensions: ["zip"] }],
    });
    if (typeof result === "string") setPicked(result);
  };

  if (!open_) {
    return <button onClick={() => setOpen_(true)}>Import ZIP…</button>;
  }

  return (
    <div className="adopt">
      <input
        placeholder="Display name (e.g. Hu Tao Skin)"
        value={name}
        onChange={(e) => setName(e.currentTarget.value)}
      />
      <button onClick={pickZip}>{picked ? "ZIP selected" : "Pick .zip file"}</button>
      {picked ? <code className="muted small">{picked}</code> : null}
      <div className="row">
        <button
          onClick={() => importMutation.mutate()}
          disabled={importMutation.isPending || !picked || !name.trim()}
        >
          {importMutation.isPending ? "Importing…" : "Import"}
        </button>
        <button onClick={() => setOpen_(false)} disabled={importMutation.isPending}>
          Cancel
        </button>
      </div>
      <CommandErrorNotice error={importMutation.error} />
    </div>
  );
}

/**
 * Drop-zone for ZIP import when HTML drag-and-drop exposes a filesystem path.
 * Webviews that omit that path can use the Import ZIP picker above.
 */
function ZipDropZone({
  game,
  displayName,
  onImported,
}: {
  game: ApiGameCode;
  displayName: string;
  onImported: () => void;
}) {
  const [hover, setHover] = useState(false);
  const [pendingPath, setPendingPath] = useState<string | null>(null);
  const [name, setName] = useState("");

  const importMutation = useMutation({
    mutationFn: async () => {
      if (!pendingPath || !name.trim()) throw new Error("enter a name");
      return importZip(game, pendingPath, name.trim());
    },
    onSuccess: () => {
      setPendingPath(null);
      setName("");
    },
    onSettled: onImported,
  });

  // Browser-level drag events toggle the hover highlight.
  const onDragOver = (e: React.DragEvent) => {
    e.preventDefault();
    setHover(true);
  };
  const onDragLeave = () => setHover(false);
  const onDrop = async (e: React.DragEvent) => {
    e.preventDefault();
    setHover(false);
    // Accept a ZIP only when the HTML layer supplies its filesystem path.
    const file = e.dataTransfer?.files?.[0];
    if (file) {
      const path = (file as File & { path?: string }).path;
      if (path && path.endsWith(".zip")) {
        setPendingPath(path);
        if (!name) setName(file.name.replace(/\.zip$/i, ""));
      }
    }
  };

  return (
    <div
      className={`dropzone ${hover ? "dropzone--hover" : ""}`}
      onDragOver={onDragOver}
      onDragLeave={onDragLeave}
      onDrop={onDrop}
    >
      {pendingPath ? (
        <div className="adopt">
          <p className="muted small">Ready to import for {displayName}:</p>
          <code className="muted small">{pendingPath}</code>
          <input
            placeholder="Display name"
            value={name}
            onChange={(e) => setName(e.currentTarget.value)}
          />
          <div className="row">
            <button
              onClick={() => importMutation.mutate()}
              disabled={importMutation.isPending || !name.trim()}
            >
              {importMutation.isPending ? "Importing…" : "Import"}
            </button>
            <button
              onClick={() => {
                setPendingPath(null);
                setName("");
              }}
              disabled={importMutation.isPending}
            >
              Cancel
            </button>
          </div>
          <CommandErrorNotice error={importMutation.error} />
        </div>
      ) : (
        <p className="muted small">Drop a <code>.zip</code> for {displayName} here, or use the Import button above.</p>
      )}
    </div>
  );
}
