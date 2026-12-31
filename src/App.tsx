import { useEffect, useLayoutEffect, useRef, useState } from "react";

import { GameHeader } from "./GameHeader";
import { GlobalHeaderLine } from "./GlobalHeaderLine";
import { ModList } from "./ModList";
import { ModUpdateBatchAction, useModUpdateBatches, type ModUpdateBatches } from "./ModUpdateBatchAction";
import { GamePresets } from "./GamePresets";
import { SessionCheckNotice, useSessionCheck } from "./SessionCheckNotice";
import { useRecoveryOutcomes } from "./RecoveryOutcome";
import { GameTabs } from "./GameTabs";
import { GameStatusStrip } from "./GameStatusStrip";
import { GameRecoveryNotice } from "./GameRecoveryNotice";
import { AttentionView } from "./AttentionView";
import { SettingsDestination, type SettingsPage } from "./SettingsDestination";
import { StatusBarUpdateReading, useUpdateReading } from "./UpdatesPanel";
import { useMutation, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import {
  avGuidance,
  cleanStaleSession,
  currentSession,
  interruptedSessionLaunches,
  isOnboardingComplete,
  launchGame,
  listSupportedGames,
  partitionLaunchError,
  resetOnboarding,
  retireInterruptedSessionLaunch,
  SESSION_ENDED_EVENT,
  SESSION_STARTED_EVENT,
  type AvGuidance,
  type GameSummary,
  type InterruptedSessionLaunch,
  type OnboardingStatus,
  type SessionInfo,
  checkModUpdatesNow,
  getGameInstallPath,
  getStartupReconcileStatus,
  listMods,
  listModUpdates,
  MENU_ACTION_EVENT,
  MOD_UPDATES_CHANGED_EVENT,
  modUpdatesGloballyEnabled,
  setModUpdatesGloballyEnabled,
  type GameCode as ApiGameCode,
  type MenuAction,
  type Mod,
} from "./api";
import { InterruptedSessionLaunchWarning } from "./InterruptedSessionLaunchWarning";
import { OnboardingWizard } from "./OnboardingWizard";
import { useZipGameInstall } from "./ZipGameInstall";
import { CommandErrorNotice } from "./CommandErrorNotice";
import { commandFailureMessage, type CommandFailure } from "./commandError";
import { evidenceDetail, evidenceValue, readEvidence, type Evidence } from "./queryEvidence";
import "./App.css";

function App() {
  const qc = useQueryClient();
  const onboarding = useQuery<OnboardingStatus>({
    queryKey: ["onboarding", "status"],
    queryFn: isOnboardingComplete,
    refetchOnWindowFocus: false,
    staleTime: Infinity,
  });

  // The wizard can be force-opened from the main app (Help → Run setup
  // again, or the "Finish setup" banner's Resume button). The query
  // alone isn't enough — once `complete=true` we still need a way to
  // re-show the wizard without resetting state to "not complete".
  const [forceWizard, setForceWizard] = useState(false);
  const [setupError, setSetupError] = useState<unknown>(null);

  const onboardingEvidence = readEvidence(onboarding);
  if (onboardingEvidence.kind === "pending") {
    return (
      <main className="app">
        <p className="muted">Loading…</p>
      </main>
    );
  }
  // Only an established status that says setup is incomplete may open the
  // wizard. A status GMM could not read says nothing about setup, so it must
  // not replace the whole application with first-run setup.
  if (onboardingEvidence.kind === "unavailable" && !forceWizard) {
    return (
      <main className="app">
        <div className="error" role="alert">
          <strong>GMM could not read whether setup is finished.</strong>
          <p>GMM did not open first-run setup, because it cannot tell whether setup is already done.</p>
          <p className="small">{evidenceDetail(onboardingEvidence)}</p>
          <button onClick={() => void onboarding.refetch()}>Try again</button>
        </div>
      </main>
    );
  }

  const status = evidenceValue(onboardingEvidence);
  const showWizard = forceWizard || !status?.complete;

  if (showWizard) {
    return (
      <>
        <OnboardingWizard
          onFailure={setSetupError}
          onDone={() => {
            setSetupError(null);
            setForceWizard(false);
            qc.invalidateQueries({ queryKey: ["installPath"] });
            qc.invalidateQueries({ queryKey: ["gamePathStatus"] });
            qc.invalidateQueries({ queryKey: ["libraryPaths"] });
          }}
        />
        <CommandErrorNotice error={setupError} />
      </>
    );
  }

  return (
    <>
      <GameRegistryGate
        skipped={status?.skipped ?? false}
        onSetupFailure={setSetupError}
        onResumeWizard={() => {
          setSetupError(null);
          setForceWizard(true);
        }}
      />
      <CommandErrorNotice error={setupError} />
    </>
  );
}

type MainAppProps = {
  skipped: boolean;
  onResumeWizard: () => void;
  onSetupFailure: (error: unknown) => void;
};

/**
 * Reads the supported-Game registry and renders the main screen only from a
 * registry GMM actually read. Without one there is no honest tab strip to
 * draw, so it says so rather than substituting a list of its own.
 */
function GameRegistryGate(props: MainAppProps) {
  const games = useQuery<GameSummary[]>({
    queryKey: ["supportedGames"],
    queryFn: listSupportedGames,
    // The registry is static at build time; refetch on focus is wasteful.
    refetchOnWindowFocus: false,
    staleTime: Infinity,
  });
  const evidence = readEvidence(games);
  const registry = evidenceValue(evidence);
  if (evidence.kind === "pending") {
    return (
      <main className="app">
        <p className="muted">Loading…</p>
      </main>
    );
  }
  if (registry === undefined || registry.length === 0) {
    return (
      <main className="app">
        <div className="error" role="alert">
          <strong>GMM could not read the list of supported games.</strong>
          <p>No game tabs are shown, because GMM cannot tell which games it supports.</p>
          <p className="small">
            {evidence.kind === "unavailable" ? evidenceDetail(evidence) : "The list was empty."}
          </p>
          <button onClick={() => void games.refetch()}>Try again</button>
        </div>
      </main>
    );
  }
  return <MainApp {...props} registry={registry} />;
}

function MainApp({
  skipped,
  onResumeWizard,
  onSetupFailure,
  registry,
}: MainAppProps & { registry: GameSummary[] }) {
  const qc = useQueryClient();
  const list = registry;
  // Share Settings' query keys so path entry, detection, and setup refresh
  // the tab strip through their existing invalidation paths.
  const installPaths = useQueries({
    queries: list.map((game) => ({
      queryKey: ["installPath", game.code],
      queryFn: () => getGameInstallPath(game.code),
    })),
  });
  // A Game's saved path decides whether it has a tab. A path GMM could not
  // read says nothing either way, so that Game keeps its place and is marked
  // instead of vanishing: the tab strip and the notice below must agree.
  // A Game still being read waits for the checking line instead.
  const pathEvidence = installPaths.map((path) => readEvidence(path));
  const installed = list.filter((_, index) => {
    const path = pathEvidence[index];
    return path.kind === "unavailable" || (path.kind !== "pending" && Boolean(path.value?.trim()));
  });
  const pathsPending = pathEvidence.some((path) => path.kind === "pending");
  const unverifiedPaths = new Set(list.filter((_, index) => pathEvidence[index].kind === "unavailable")
    .map((game) => game.code));
  // A Game with an unverified path also stays in Add game, so its setup route
  // is reachable from there as well as from its own tab.
  const remaining = list.filter((game) => unverifiedPaths.has(game.code)
    || !installed.some((entry) => entry.code === game.code));
  const pathErrors = pathEvidence.flatMap((path, index) => path.kind === "unavailable" || path.kind === "stale"
    ? [`${list[index].displayName}: ${evidenceDetail(path)}`]
    : []);
  const [selectedGame, setActiveGame] = useState<ApiGameCode | null>(null);
  // Settings never writes this selection. Freeze the first installed Game
  // once paths load so adding an earlier registry entry cannot steal it.
  const active = installed.find((game) => game.code === selectedGame) ?? installed[0] ?? list[0];
  const hasActiveGame = installed.some((game) => game.code === active.code);
  const activePath = installPaths[list.findIndex((game) => game.code === active.code)];
  const activeGame = active.code;
  useEffect(() => {
    if (!pathsPending && selectedGame === null && installed.length > 0) setActiveGame(installed[0].code);
  }, [selectedGame, installed, pathsPending]);

  const [settingsPage, setSettingsPage] = useState<SettingsPage | null>(null);
  const returnPosition = useRef(0);
  const returnControl = useRef<string | null>(null);
  const returnAnchor = useRef<{ id: string; top: number } | null>(null);
  // Mirrors `settingsPage`, but synchronously. The menu can deliver two
  // actions before React commits the first, and a render value read in the
  // second would still say the visit had not started.
  const visiting = useRef(false);
  // Keep the current list's data observed across navigation. A long Settings
  // visit must not evict it and clamp the return scroll to an empty screen.
  const mods = useQuery({ queryKey: ["mods", activeGame], queryFn: () => listMods(activeGame) });
  const { staleSession, dismissStaleSession } = useSessionLifecycle();
  useScheduledModUpdateRefresh();
  const sessionSurface = useSessionPresentation({ games: list, staleSession, onDismiss: dismissStaleSession });
  const launchSurface = useLaunchGame({ game: activeGame, displayName: active.displayName });
  // Outside the keyed panel: switching tabs must not drop a running batch.
  const modUpdateBatches = useModUpdateBatches(activeGame);
  // An available GMM update is a reading in the status bar, not a card
  // floating over it (#357). The bar carries it, so the bar exists while
  // there is something to read even when no Game is configured yet; the
  // reading is the gate as well as the content, so a state with nothing to
  // read cannot leave an empty band pinned to the window.
  const updateReading = useUpdateReading();
  const zipGame = useZipGameInstall();
  // Snapshot the main screen on entry and only on entry. Every in-page
  // control is inert while the dialog is open, so each could only ever open
  // the first visit; the menu can fire during one, and a second snapshot
  // would overwrite the arrival control with `"global"` and the saved
  // position with whatever the window has scrolled to behind the dialog. A
  // menu action during a visit changes the page and nothing else.
  const openSettings = (page: SettingsPage, control = "game") => {
    if (!visiting.current) {
      visiting.current = true;
      returnControl.current = control;
      returnPosition.current = window.scrollY;
      const rows = Array.from(document.querySelectorAll<HTMLElement>("[data-mod-id]"));
      const anchor = rows.find((row) => row.getBoundingClientRect().bottom > 0);
      returnAnchor.current = anchor ? { id: anchor.dataset.modId!, top: anchor.getBoundingClientRect().top } : null;
    }
    setSettingsPage(page);
  };
  const closeSettings = () => {
    visiting.current = false;
    setSettingsPage(null);
  };
  // Opening the dialog scrolls nothing: the main screen stays in place behind
  // it and the dialog scrolls inside itself, so there is no entry scroll to
  // take and nothing to put back on exit in the ordinary case. The
  // restoration below still runs, because the main screen can reflow while
  // the dialog is open — a notice above the Mod list appears or clears — and
  // the anchored row is how the user's place survives that.
  useLayoutEffect(() => {
    if (settingsPage === null) {
      if (returnControl.current === null) return;
      const anchor = Array.from(document.querySelectorAll<HTMLElement>("[data-mod-id]"))
        .find((row) => row.dataset.modId === returnAnchor.current?.id);
      const top = anchor && returnAnchor.current
        ? window.scrollY + anchor.getBoundingClientRect().top - returnAnchor.current.top
        : returnPosition.current;
      window.scrollTo(0, top);
      // The menu's Settings item is not a control in the page, so the
      // `"global"` arrival has nothing of its own to return to and the chain
      // below has to end somewhere real: the selected Game tab, else Add game
      // when no Game is installed yet, else the main region itself. Falling
      // through to `<body>` would drop the user out of the tab order after
      // every visit opened from the menu.
      const control = document.querySelector<HTMLElement>(`[data-settings-arrival="${returnControl.current}"]`)
        ?? document.querySelector<HTMLElement>('.game-tabs__tab[aria-selected="true"]')
        ?? document.querySelector<HTMLElement>('[data-settings-arrival="add"]')
        ?? document.querySelector<HTMLElement>("main[data-main-screen]");
      control?.focus({ preventScroll: true });
    }
  }, [settingsPage]);

  // `reopenSetup.isPending` is a render value, so two menu actions delivered
  // before React commits would both read `false` and start two concurrent
  // `reset_onboarding` calls — two first-run setups, not a cosmetic race.
  // This flag is written before the call and cleared when it settles, so the
  // second delivery in the same tick already sees it.
  const resetInFlight = useRef(false);
  const reopenSetup = useMutation({
    mutationFn: () => resetOnboarding(),
    onSuccess: onResumeWizard,
    onError: onSetupFailure,
    onSettled: () => {
      resetInFlight.current = false;
      qc.invalidateQueries({ queryKey: ["onboarding", "status"] });
    },
  });

  // The File/Help menu is built in Rust (`src-tauri/src/menu.rs`), so a click
  // arrives here as an event. Every item routes to the handler its in-page
  // control used; the menu reimplements nothing. Held in a ref so the
  // subscription outlives the re-render each handler closes over.
  const onMenuAction = useRef<(action: MenuAction) => void>(() => {});
  useLayoutEffect(() => {
    onMenuAction.current = (action) => {
      switch (action) {
        case "install-zip-game":
          // Its result is a notice on the main screen, which an open Settings
          // dialog would cover and make inert.
          closeSettings();
          zipGame.startInstall();
          return;
        // Check for updates and Diagnostics are routes to the panels that
        // already live on the Settings GMM page, not second copies of them.
        case "settings":
        case "check-updates":
        case "diagnostics":
          openSettings("gmm", "global");
          return;
        case "run-setup":
          // Unavailable while a reset is already running, as the in-page
          // control was. The menu item cannot grey itself out from here: its
          // enabled state lives in the OS, not in a React render.
          if (resetInFlight.current) return;
          resetInFlight.current = true;
          reopenSetup.mutate();
          return;
      }
    };
  });
  useEffect(() => {
    const unlisten = listen<MenuAction>(MENU_ACTION_EVENT, (event) => onMenuAction.current(event.payload));
    return () => {
      unlisten.then((stop) => stop()).catch(() => {});
    };
  }, []);

  // Settings is a modal dialog drawn over the main screen, not a destination
  // that replaces it (#326, #353). The main screen and the status bar stay
  // mounted and in place behind it and are made inert for the duration, so
  // the window the user left is still the window they come back to. `inert`
  // is the browser's containment — no pointer events, no focus, no
  // accessibility tree — and `aria-hidden` states the same thing for
  // assistive technology that predates it. The dialog carries its own focus
  // cycle as well, so a missing attribute here cannot let Tab out of it.
  const behind = settingsPage !== null;
  return (
    <>
      <SettingsDestination
        games={list}
        page={settingsPage}
        returnGame={hasActiveGame ? active.displayName : null}
        onPageChange={setSettingsPage}
        onBack={closeSettings}
      />
      <main className="app" data-main-screen tabIndex={-1} inert={behind} aria-hidden={behind || undefined}>
        <nav className="library-navigation" aria-label="Library">
          <h2>Library</h2>
          <div aria-current="page" className="library-navigation__selected">Gacha</div>
        </nav>
        <GameTabs
          games={installed.map((game) => unverifiedPaths.has(game.code)
            ? { ...game, displayName: `${game.displayName} (path unverified)` }
            : game)}
          remaining={remaining}
          pending={pathsPending}
          pathsUnavailable={pathErrors.length > 0}
          active={activeGame}
          onChange={(game) => {
            setActiveGame(game);
            if (window.scrollY !== 0) window.scrollTo(0, 0);
          }}
          onAddGame={(game) => openSettings(game, "add")}
        />
        <section className="game-context" aria-label="Selected Game">
          {hasActiveGame ? <GameHeader displayName={active.displayName} action={launchSurface.action} /> : null}
          <GlobalHeaderLine>
            <AttentionView />
            {sessionSurface.context}
          </GlobalHeaderLine>
          <div className="main-screen__notices" role="region" aria-label="Game and operation notices">
            {skipped ? (
              <section className="card finish-setup-banner" role="status">
                <div>
                  <strong>Setup isn't finished yet.</strong>
                  <span className="muted small">
                    {" "}You skipped one or more steps. Resume any time.
                  </span>
                </div>
                <button onClick={onResumeWizard}>Resume setup</button>
              </section>
            ) : null}
            {zipGame.notice}
            <StartupReconcileNotice games={list} />
            {sessionSurface.notices}
            {hasActiveGame ? launchSurface.notice : null}
            {hasActiveGame ? <GameRecoveryNotice game={activeGame} displayName={active.displayName}
              onSettings={() => openSettings(activeGame)} /> : null}
            {pathErrors.length > 0 ? (
              <OperationFailureNotice
                heading="GMM could not read some game install paths."
                detail="Use a game tab or Add game to check the affected paths in Settings."
                errors={pathErrors}
              />
            ) : null}
          </div>
          {hasActiveGame ? <>
            <CurrentSetup mods={readEvidence(mods)} />
            <GamePresets key={`presets-${activeGame}`} game={activeGame} />
            <ModList game={activeGame} displayName={active.displayName} />
            {/* Sibling keys must differ: a shared key left the old Game's panel mounted. */}
            <ModUpdatesPanel key={`mod-updates-${activeGame}`} game={activeGame} mods={mods.data ?? []} batches={modUpdateBatches} />
          </> : null}
        </section>
      </main>
      {/*
        The per-Game status is window chrome, not a slot in the page, so it is
        a sibling of `<main>` rather than one of its children, pinned to the
        bottom of the window by `.status-bar` in App.css (#326, #352).
        `<footer>` is a direct child of the render root here, so it carries
        the `contentinfo` landmark on its own; wrapping it in sectioning
        content would silently drop that. Its controls stay routes into
        Settings: the strip's own Settings link, and the GMM update reading's
        link to the group that owns the install decision. The bar is not a
        second home for actions (#285, #326, #346, #357).

        It stays on screen while the Settings dialog is open, inert with the
        main screen. The bar is part of the window the dialog is drawn over: a
        bar that disappeared would change the shape of the window behind the
        dialog and pop back on Close, and `.app`'s bottom padding — the bar's
        scroll clearance — would become a gap with nothing in it (#352, #353).
      */}
      {hasActiveGame || updateReading !== null ? (
        <footer className="status-bar" inert={behind} aria-hidden={behind || undefined}>
          {hasActiveGame ? (
            <GameStatusStrip
              key={activeGame}
              game={activeGame}
              displayName={active.displayName}
              savedPath={activePath.data ?? null}
              pathReadError={activePath.error}
              pathReadPending={activePath.isFetching}
              onSettings={() => openSettings(activeGame)}
            />
          ) : null}
          {/* After the Game facts, never in place of them: their payload and
              wording are decided and do not move to make room (#285, #324,
              #348). The route is the GMM page, where the GMM updates group
              already lives, as Help → Check for updates… does (#351). */}
          <StatusBarUpdateReading onSettings={() => openSettings("gmm", "gmm-update")} />
        </footer>
      ) : null}
    </>
  );
}

/**
 * Fail closed at the smallest independently safe unit, then say what could
 * not be computed and preserve the backend's repair route. Conflict checks,
 * per-game startup reconcile, and per-Mod relocation restore all use this
 * presentation so uncertainty never turns into an empty/healthy answer.
 */
function OperationFailureNotice({
  heading,
  detail,
  errors,
}: {
  heading: string;
  detail: string;
  errors: string[];
}) {
  return (
    <div className="error" role="alert">
      <strong>{heading}</strong>
      <p>{detail}</p>
      <ul>
        {errors.map((error, index) => (
          <li key={`${index}:${error}`} className="small">
            {error}
          </li>
        ))}
      </ul>
    </div>
  );
}

function StartupReconcileNotice({ games }: { games: GameSummary[] }) {
  const status = useQuery({
    queryKey: ["startupReconcileStatus"],
    queryFn: getStartupReconcileStatus,
    refetchInterval: (query) => (query.state.data?.finished ? false : 250),
  });
  const evidence = readEvidence(status);
  const value = evidenceValue(evidence);
  const gameLabel = (code: ApiGameCode) =>
    `${games.find((game) => game.code === code)?.displayName ?? code.toUpperCase()} (${code.toUpperCase()})`;

  if (!value?.finished) {
    // A read that says the pass is still running is not a passed check, and
    // neither is a pass whose progress can no longer be read.
    return (
      <section className="card" aria-label="Startup game link check">
        <p className="muted small" role="status">
          {evidence.kind === "pending" || evidence.kind === "fresh"
            ? "Checking your game links at startup…"
            : `GMM could not confirm that your game links were checked at startup. ${evidenceDetail(evidence)}`}
        </p>
      </section>
    );
  }

  const { phase, skippedForGame, error } = value;
  // A reply without these lists (an older or mismatched backend) has not
  // reported them; it must not crash the screen or read as an empty list.
  const failures = value.failures ?? [];
  const conflicts = value.conflicts ?? [];
  // Silence says the check passed: only a completed pass that reported both
  // lists, and both empty, proves that.
  const listsReported = Array.isArray(value.failures) && Array.isArray(value.conflicts);
  if (phase === "completed" && listsReported && failures.length === 0 && conflicts.length === 0) return null;
  const knownPhase = phase === "completed" || phase === "skippedForSession" || phase === "failed";
  return (
    <section className="card" aria-label="Startup game link check">
      {!knownPhase ? (
        <p className="muted small" role="status">
          GMM could not confirm that your game links were checked at startup. The check finished without
          saying whether it completed, was skipped or failed.
        </p>
      ) : null}
      {phase === "completed" && !listsReported ? (
        <p className="muted small" role="status">
          GMM could not confirm that your game links were checked at startup. The check finished without
          reporting all of its results.
        </p>
      ) : null}
      {phase === "skippedForSession" ? (
        <p className="muted small" role="status">
          {`GMM skipped the startup game link check because ${skippedForGame ? gameLabel(skippedForGame) : "a game"} was running. No game links were checked or changed. They are checked the next time GMM starts while no game is running.`}
        </p>
      ) : null}
      {phase === "failed" ? (
        <OperationFailureNotice
          heading="GMM could not check your game links at startup."
          detail="The check stopped before reaching every game. Games it reached first may already have had links repaired; the rest were not checked. GMM checks again the next time it starts."
          errors={[error?.trim() || "No reason was reported."]}
        />
      ) : null}
      {failures.length > 0 ? (
        <OperationFailureNotice
          heading="GMM could not finish checking your game links at startup."
          detail="In each game below, links checked before the error may already have been repaired; the rest of that game was not checked. Other games were checked independently."
          errors={failures.map((failure) => `${gameLabel(failure.game)}: ${failure.error}`)}
        />
      ) : null}
      {conflicts.length > 0 ? (
        <OperationFailureNotice
          heading="GMM found game links it did not change."
          detail="Each link below is in the game's Mods folder but points somewhere other than that Mod's Library folder, or that folder is missing. GMM never replaces a link that points to another folder, so the game may not load these Mods the way GMM shows them."
          errors={conflicts.map(
            (conflict) => `${gameLabel(conflict.game)}: ${conflict.modName?.trim() || linkFolderName(conflict.link)} — ${conflict.link}`,
          )}
        />
      ) : null}
    </section>
  );
}

/** The Mod's folder name inside the game's Mods folder, from a link path. */
function linkFolderName(link: string): string {
  return link.split(/[\\/]/).filter(Boolean).pop() ?? link;
}

/**
 * Sticky session surface. It shows active sessions, an evicted stale session,
 * and interrupted launch reservations that require user confirmation.
 */
function useSessionLifecycle() {
  const queryClient = useQueryClient();
  useQuery({ queryKey: ["session"], queryFn: currentSession, refetchOnWindowFocus: true });
  const [staleSession, setStaleSession] = useState<SessionInfo | null>(null);
  // On first mount, ask the backend to clear any orphan row left by a
  // GMM crash mid-session. If we got something back, surface it.
  useEffect(() => {
    cleanStaleSession()
      .then((evicted) => {
        if (evicted) setStaleSession(evicted);
        queryClient.invalidateQueries({ queryKey: ["session"] });
        queryClient.invalidateQueries({ queryKey: ["interruptedSessionLaunches"] });
      })
      .catch(() => {
        /* best-effort */
      });
  }, [queryClient]);

  // Listen for backend session events; refetch the session query.
  useEffect(() => {
    const unlisteners: Promise<UnlistenFn>[] = [
      listen(SESSION_STARTED_EVENT, () => {
        queryClient.invalidateQueries({ queryKey: ["session"] });
      }),
      listen(SESSION_ENDED_EVENT, () => {
        queryClient.invalidateQueries({ queryKey: ["session"] });
      }),
    ];
    return () => {
      unlisteners.forEach((p) => {
        p.then((u) => u()).catch(() => {});
      });
    };
  }, [queryClient]);

  return { staleSession, dismissStaleSession: () => setStaleSession(null) };
}

/**
 * Keep update badges current after the weekly background Mod check.
 *
 * Nothing in the window asks for that check, so without this its results sat
 * in the database while an open Mod list kept showing the badges it read
 * before. The backend sends `MOD_UPDATES_CHANGED_EVENT` with a Game's code
 * after each Game it tries, including a check that reached only some Mods,
 * and only that Game's update rows are re-read.
 *
 * The check also runs at launch, possibly before this subscription exists,
 * and an event sent then is simply lost. So once the subscription is in place
 * every Game's update rows are re-read one time: anything written before is
 * picked up by that read, anything after by an event.
 *
 * A refresh must read after the write. A plain invalidation does not promise
 * that: a query with no data yet that is already fetching reuses that fetch,
 * which may have read the database before the write, and its late answer then
 * lands as fresh. A switched-away Game's pending read does the same once it
 * answers. So any read of these keys already in flight is cancelled first. A
 * cancelled fetch's answer is discarded whenever it arrives, and the
 * invalidation then sends a read that starts after the event. Both calls run
 * in the same tick, so nothing can start a fetch between them.
 *
 * Every re-read is the local `list_mod_updates` query; none reaches
 * GameBanana. The weekly-check preference is a different read and is left
 * alone, as are a running batch's own state and a "Check now" report, which
 * do not live in these queries.
 */
function useScheduledModUpdateRefresh() {
  const queryClient = useQueryClient();
  useEffect(() => {
    let active = true;
    const refreshRows = (game?: string) => {
      const rows = {
        predicate: ({ queryKey: [head, key] }: { queryKey: readonly unknown[] }) =>
          head === "modUpdates" && key !== "globalEnabled" && (game === undefined || key === game),
      };
      void queryClient.cancelQueries(rows);
      return queryClient.invalidateQueries(rows);
    };
    const subscription = listen<unknown>(MOD_UPDATES_CHANGED_EVENT, (event) => {
      void refreshRows(typeof event.payload === "string" ? event.payload : undefined);
    });
    subscription
      .then(() => {
        if (active) void refreshRows();
      })
      .catch(() => {
        /* No subscription: badges refresh on the next read, as before. */
      });
    return () => {
      active = false;
      subscription.then((unlisten) => unlisten()).catch(() => {});
    };
  }, [queryClient]);
}

/**
 * What GMM knows about this install's interrupted launch reservations, said
 * out loud.
 *
 * An outstanding reservation locks the Library, and the warning beside this
 * notice is the only surface that explains it and the only route to the
 * explicit confirmation that retires one. An unread list used to render
 * exactly like a read list with nothing in it — no warnings at all — so Mod
 * editing was refused with no explanation and no way out. A paused read is the
 * same silence: it keeps `status: "success"`, keeps `data` and sets only
 * `fetchStatus`, so nothing else notices it.
 */
function InterruptedLaunchReadNotice({ evidence }: { evidence: Evidence<InterruptedSessionLaunch[]> }) {
  // A first read still in flight has not failed; the warnings appear when it
  // lands, as they always did.
  if (evidence.kind === "fresh" || evidence.kind === "pending") return null;
  return (
    <section className="card" aria-label="Interrupted launch reservations">
      <CommandErrorNotice error={"error" in evidence ? evidence.error : null} />
      <p className="muted small" role="status">
        {evidence.kind === "stale"
          ? "GMM could not re-read whether an interrupted Game launch is outstanding. Any interrupted launch below is from the previous read."
          : "GMM could not read whether an interrupted Game launch is outstanding. If Mod changes are refused, an outstanding launch reservation may be why, and GMM cannot offer the confirmation that retires one until it can read the list."}
        {/* A failed read already names its failure above; do not repeat it. */}
        {"error" in evidence ? "" : ` ${evidenceDetail(evidence)}`}
      </p>
    </section>
  );
}

function useSessionPresentation({ games, staleSession, onDismiss }: {
  games: GameSummary[];
  staleSession: SessionInfo | null;
  onDismiss: () => void;
}) {
  const queryClient = useQueryClient();
  const session = useQuery({
    queryKey: ["session"],
    queryFn: currentSession,
    refetchOnWindowFocus: true,
  });
  const interruptedLaunches = useQuery({
    queryKey: ["interruptedSessionLaunches"],
    queryFn: interruptedSessionLaunches,
    refetchOnWindowFocus: true,
  });
  // The whole reservation reading goes through the evidence rule, so "no
  // interrupted launch" is only ever said about a list GMM read. A list a read
  // did establish still renders its warnings, stale or not: the user needs the
  // confirmation button, and the notice beside it says the list is not current.
  const launchesEvidence = readEvidence(interruptedLaunches);
  const establishedLaunches = evidenceValue(launchesEvidence) ?? [];
  const retirement = useRecoveryOutcomes();
  const retireLaunch = useMutation({
    mutationFn: ({ id }: { id: string; game: ApiGameCode }) => retireInterruptedSessionLaunch(id),
    onMutate: ({ game }) => retirement.start(game, `Retiring the ${game.toUpperCase()} launch reservation…`),
    onSuccess: (_, { game }) => retirement.finish(game,
      `${game.toUpperCase()} launch reservation retired or already absent. GMM did not verify process identity.`),
    onError: (error, { game }) => retirement.finish(game,
      `Could not retire the launch reservation: ${commandFailureMessage(error)}`, true),
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: ["interruptedSessionLaunches"] });
      queryClient.invalidateQueries({ queryKey: ["session"] });
    },
  });

  return {
    notices: <>
      {games.map(({ code, displayName }) => retirement.region(code, `${displayName} launch recovery outcome`))}
      <InterruptedLaunchReadNotice evidence={launchesEvidence} />
      {establishedLaunches.map((launch) => (
        <InterruptedSessionLaunchWarning
          key={launch.id}
          launch={launch}
          pending={retireLaunch.isPending && retireLaunch.variables?.id === launch.id}
          onRetire={() => retireLaunch.mutate({ id: launch.id, game: launch.game })}
        />
      ))}
    </>,
    context: <>
      {staleSession && !session.data ? (
        <section className="card session-banner session-banner--stale">
          <strong>{staleSession.game.toUpperCase()} ended unexpectedly last time.</strong>
          <span className="muted">
            GMM cleaned up the orphaned session record (started {staleSession.startedAt}).
          </span>
          <button onClick={onDismiss}>Dismiss</button>
        </section>
      ) : null}
      {session.isSuccess && session.data ? (
        <section className="card session-banner session-banner--active" role="status">
          <strong>{session.data.game.toUpperCase()} is running</strong>
          <span className="muted">
            Mod changes are locked. Close the game to re-enable editing. (PID {session.data.pid})
          </span>
        </section>
      ) : null}
    </>,
  };
}

function CurrentSetup({ mods }: { mods: Evidence<Mod[]> }) {
  const current = evidenceValue(mods);
  const uncertain = current?.filter((mod) => mod.enabledTransitionRecovery || mod.reinstallRecovery).length ?? 0;
  return <section className="card current-setup" aria-label="Current setup">
    <h2>Current setup</h2>
    {mods.kind === "fresh" && current ? <>
      <p>{current.filter((mod) => mod.enabled).length} Mods marked enabled · {current.length} Mods in Library</p>
      {uncertain > 0 && <p className="muted small">{uncertain} Mods have recovery warnings and their deployment may be uncertain. Review the Mod warnings below.</p>}
      <p className="muted small">Changes to Mods define this setup. Apply a saved preset explicitly to replace it.</p>
    </> : <p className="muted small">{mods.kind === "pending" ? "Reading current setup…" : "Current setup unknown. Review the Library reading below."}</p>}
  </section>;
}

/** Per-game Launch button. Available only after a verified inactive session check. */
function useLaunchGame({
  game,
  displayName,
}: {
  game: ApiGameCode;
  displayName: string;
}) {
  const queryClient = useQueryClient();
  const check = useSessionCheck();
  const { session } = check;
  const sessionBlocked = !session.isSuccess || !!session.data;

  // Lazy-load the structured AV / SmartScreen guidance only when we
  // need it (i.e. a launch failed with an AV-pattern error). The
  // payload is small + cheap; we still avoid the IPC round-trip on
  // happy-path launches.
  const guidance = useQuery<AvGuidance>({
    queryKey: ["avGuidance"],
    queryFn: avGuidance,
    enabled: false,
  });

  const launch = useMutation({
    mutationFn: (target: ApiGameCode) => launchGame(target),
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: ["session"] });
      queryClient.invalidateQueries({ queryKey: ["interruptedSessionLaunches"] });
    },
    onError: () => {
      // Fetch guidance on demand so the inline exclusion steps land in
      // the next render. The classifier might say not-AV; we still
      // refetch — it's idempotent and tiny.
      guidance.refetch();
    },
  });

  const ownLaunch = launch.variables === game;
  const partitioned = ownLaunch && launch.isError
    ? partitionLaunchError(launch.error, guidance.data?.sentinel ?? "AV-PATTERN: ")
    : null;

  return {
    action: <button
      className="game-header__launch"
      onClick={() => launch.mutate(game)}
      disabled={sessionBlocked || launch.isPending}
    >
      {session.isSuccess && session.data ? "Game running…" : ownLaunch && launch.isPending ? "Launching…" : `Launch ${displayName}`}
    </button>,
    notice: <>
      <SessionCheckNotice check={check} />
      {partitioned && partitioned.isAvPattern && guidance.data ? (
        <AvGuidanceCallout
          guidance={guidance.data}
          failure={partitioned.failure}
        />
      ) : partitioned ? (
        <CommandErrorNotice error={partitioned.failure} />
      ) : null}
    </>,
  };
}

/**
 * Inline AV / SmartScreen guidance shown when `launch_game` fails with
 * a classified AV-pattern error. Content comes verbatim from
 * `docs/antivirus-and-smartscreen.md` (slice NEW-AV / #13) via the
 * `av_guidance` Tauri command so the wizard (#24) and this component
 * cannot drift.
 */
function AvGuidanceCallout({
  guidance,
  failure,
}: {
  guidance: AvGuidance;
  failure: CommandFailure;
}) {
  return (
    <div
      className="av-guidance error"
      role="alert"
      data-command-failure-kind={failure.kind}
    >
      <strong>{guidance.headline}</strong>
      <p>{guidance.body}</p>
      <ul>
        {guidance.exclusionSteps.map((step) => (
          <li key={step}>{step}</li>
        ))}
      </ul>
      <p className="muted small">
        See{" "}
        <code>{guidance.docPath}</code>
        {" "}
        for the full guide (Defender, Norton, Bitdefender, Avast, AVG,
        ESET, Kaspersky, plus SmartScreen recovery).
      </p>
      <details>
        <summary className="muted small">Underlying error</summary>
        <pre className="muted small">{failure.message}</pre>
      </details>
    </div>
  );
}

/**
 * What GMM knows about the weekly Mod check preference, said out loud.
 *
 * The checkbox beside this notice may state the preference only from a read
 * that established it, so this is where every other case is accounted for: a
 * never-read preference says GMM does not know whether it is checking, and a
 * read whose refresh failed or paused keeps the value it read but marks it as
 * not re-read. Only `isPending` and a failure are visible to the observer's
 * own flags — a paused refresh keeps `status: "success"` and sets only
 * `fetchStatus` — which is why the evidence rule decides this, and not
 * `isFetching` as `ImporterRecommendations` still does.
 */
function WeeklyCheckReadNotice({ evidence }: { evidence: Evidence<boolean> }) {
  if (evidence.kind === "fresh") return null;
  if (evidence.kind === "pending") {
    return <p className="muted small" role="status">Reading the weekly Mod check preference…</p>;
  }
  return (
    <>
      <CommandErrorNotice error={"error" in evidence ? evidence.error : null} />
      <p className="muted small" role="status">
        {evidence.kind === "stale"
          ? "GMM could not re-read whether the weekly Mod check is enabled, so the setting above is from the previous read and cannot be changed until GMM can read it again."
          : "GMM could not read whether the weekly Mod check is enabled, so it is not shown. GMM cannot say whether it is checking weekly for Mod updates."}
        {/* A failed read already names its failure above; do not repeat it. */}
        {"error" in evidence ? "" : ` ${evidenceDetail(evidence)}`}
      </p>
    </>
  );
}

/**
 * Settings → Mod updates. Global toggle, "Check now" button, and a
 * status line showing how many mods have upstream updates available.
 * Per-mod badges live in each Mod row (see ModUpdateBadge).
 */
function ModUpdatesPanel({ game, mods, batches }: { game: ApiGameCode; mods: Mod[]; batches: ModUpdateBatches }) {
  const qc = useQueryClient();
  const global = useQuery({
    queryKey: ["modUpdates", "globalEnabled"],
    queryFn: modUpdatesGloballyEnabled,
  });
  const rows = useQuery({
    queryKey: ["modUpdates", game],
    queryFn: () => listModUpdates(game),
  });
  const check = useMutation({
    mutationFn: () => checkModUpdatesNow(game),
    onSettled: () => qc.invalidateQueries({ queryKey: ["modUpdates", game] }),
  });
  const toggleGlobal = useMutation({
    mutationFn: (enabled: boolean) => setModUpdatesGloballyEnabled(enabled),
    onSuccess: () => qc.invalidateQueries({ queryKey: ["modUpdates", "globalEnabled"] }),
  });
  // The weekly-check preference goes through the evidence rule. The checkbox
  // used to read `global.data ?? true`, which stated that GMM checks weekly
  // without having read the setting, and offered a write derived from that
  // invented value. A checkbox has no third state, so it appears only for a
  // value a read established, and only a current read may be changed from.
  const globalEvidence = readEvidence(global);
  const globalEnabled = evidenceValue(globalEvidence);
  const ahead = rows.data?.filter((r) => r.upstreamAhead).length ?? 0;
  // Only the last check's own report: the cached rows say nothing about
  // whether upstream was reached.
  const unchecked = check.data?.unchecked ?? [];
  const checkable = check.data?.rows.filter((r) => r.updateCheckEnabled).length ?? 0;
  return (
    <section className="card">
      <h2>
        Mod updates
        {ahead > 0 ? <span className="update-badge"> · {ahead}</span> : null}
      </h2>
      <p className="muted">
        About once a week, in the background, GMM checks every <code>source = gamebanana</code> Mod
        for a newer version. Updates never apply automatically — click a badge on the
        Mod row to review + Apply. Pin a Mod's check off via its row toggle. Network
        goes through the configured proxy.
      </p>
      <div className="row">
        <button onClick={() => check.mutate()} disabled={check.isPending}>
          {check.isPending ? "Checking…" : "Check now"}
        </button>
        {globalEnabled !== undefined ? (
          <label className="toggle">
            <input
              type="checkbox"
              checked={globalEnabled}
              disabled={toggleGlobal.isPending || globalEvidence.kind !== "fresh"}
              onChange={(e) => toggleGlobal.mutate(e.currentTarget.checked)}
            />
            <span>Weekly check enabled</span>
          </label>
        ) : null}
      </div>
      <WeeklyCheckReadNotice evidence={globalEvidence} />
      <ModUpdateBatchAction game={game} mods={mods} rows={rows.data ?? []} verified={rows.isSuccess} checking={check.isPending} batches={batches} />
      {unchecked.length > 0 ? (
        <div className="error" role="alert">
          <p>
            {unchecked.length === checkable
              ? "Couldn't check any Mod for updates."
              : `Couldn't check ${unchecked.length} of ${checkable} Mods for updates.`}
            {" "}Update counts for {unchecked.length === 1 ? "it" : "them"} may be out of date.
          </p>
          <ul>
            {unchecked.map((u) => (
              <li key={u.modId}>{u.name}: {u.reason}</li>
            ))}
          </ul>
        </div>
      ) : null}
      <CommandErrorNotice error={check.error} />
    </section>
  );
}

export default App;
