import { modelImporterDetails } from "./api";
import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useMutation, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  detectGameInstallPath, getAppVersion, getGameInstallPath, getGamePathStatus, getProxyConfig,
  rebuildJunctions, setGameInstallPath, setProxyConfig, testProxyConnection,
  type GameCode, type GameCode as ApiGameCode, type GamePathStatus, type GameSummary,
} from "./api";
import { ImporterPanel } from "./ImporterPanel";
import { ImporterOriginPanel } from "./ImporterOriginPanel";
import { PathField } from "./PathField";
import { LibraryAuditWarning } from "./LibraryAuditWarning";
import { CommandErrorNotice } from "./CommandErrorNotice";
import { GlobalLibraryRootEditor, GameLibraryOverrideEditor } from "./LibraryPathEditors";

import { UpdatesPanel } from "./UpdatesPanel";
import { Diagnostics } from "./Diagnostics.tsx";
import { ImporterRecommendations } from "./ImporterRecommendations";
import { evidenceValue, readEvidence } from "./queryEvidence";

export type SettingsPage = GameCode | "gmm";

const TITLE = "settings-dialog-title";

/**
 * Elements that take focus. The retained Settings pages stay mounted and
 * `hidden`, so an ancestor check is what keeps a hidden page out of the tab
 * cycle; jsdom computes no layout, so an `offsetParent` or `getClientRects`
 * test would exclude everything instead. `[inert]` is honoured for the same
 * reason the main screen carries it: an inert subtree takes no focus.
 */
const FOCUSABLE = "a[href], button, input, select, textarea, summary, [tabindex]";

/**
 * The radio group one named radio belongs to, as HTML scopes it: the name
 * within the radio's form owner, which is `null` for every radio in this
 * dialog — the duplicate-Mod-record selector is a `fieldset`, not a form, so
 * its group is scoped to the document. A radio with no name is its own group,
 * which is why those get no key at all. The form owner is identity-compared
 * through `forms`, since a form element is not a usable map key on its own.
 */
function radioGroup(element: HTMLElement, forms: Array<HTMLFormElement | null>): string | null {
  const input = element as HTMLInputElement;
  if (input.type !== "radio" || !input.name) return null;
  let scope = forms.indexOf(input.form);
  if (scope === -1) scope = forms.push(input.form) - 1;
  return `${scope}\u0000${input.name}`;
}

/**
 * The dialog's own tab stops, in document order (#353).
 *
 * A radio group is one stop, not one per radio: Tab enters the group at the
 * checked radio and the next Tab leaves the group entirely, with the arrow
 * keys moving inside it. That is the platform's behaviour and the ARIA
 * radio-group pattern, and the cycle below intercepts every Tab press, so it
 * has to reproduce it rather than inherit it (#360). The arrow keys are
 * untouched: this handler only ever sees Tab.
 *
 * The stop a group contributes is the checked radio, or the first radio when
 * none is checked — so a group with no selection is still reachable, at its
 * first radio, exactly as in a browser. Disabled and hidden radios are
 * already out by then, so neither can become a group's only stop.
 */
function tabStops(container: HTMLElement): HTMLElement[] {
  const focusable = Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE)).filter((element) =>
    !(element as HTMLButtonElement).disabled
    && Number(element.getAttribute("tabindex") ?? "0") >= 0
    && (element as HTMLInputElement).type !== "hidden"
    && element.getAttribute("aria-hidden") !== "true"
    && element.closest("[hidden], [inert]") === null);
  const forms: Array<HTMLFormElement | null> = [];
  const stopPerGroup = new Map<string, HTMLElement>();
  for (const element of focusable) {
    const group = radioGroup(element, forms);
    if (group === null) continue;
    const held = stopPerGroup.get(group);
    if (held === undefined || (!(held as HTMLInputElement).checked && (element as HTMLInputElement).checked)) {
      stopPerGroup.set(group, element);
    }
  }
  return focusable.filter((element) => {
    const group = radioGroup(element, forms);
    return group === null || stopPerGroup.get(group) === element;
  });
}

/** Modal Settings dialog over the main screen (#326, #353). The owner outlives
 * visits: visited Settings pages retain drafts, pending operations and
 * feedback, and the main screen stays mounted behind the dialog, inert. */
export function SettingsDestination({ games, page, returnGame, onPageChange, onBack }: {
  games: GameSummary[];
  page: SettingsPage | null;
  returnGame: string | null;
  onPageChange: (page: SettingsPage) => void;
  onBack: () => void;
}) {
  const [visited, setVisited] = useState<Set<SettingsPage>>(new Set());
  const heading = useRef<HTMLHeadingElement>(null);
  const dialog = useRef<HTMLDivElement>(null);
  const previousPage = useRef<SettingsPage | null>(null);
  const statuses = useQueries({ queries: games.map((game) => ({
    queryKey: ["gamePathStatus", game.code],
    queryFn: () => getGamePathStatus(game.code),
    enabled: page !== null,
  })) });
  useLayoutEffect(() => {
    if (page !== null) {
      setVisited((previous) => new Set([...previous, page]));
      // Entry focuses the heading. A later page change does too, but only
      // when the focused control is inside the page being hidden. The native
      // menu can switch pages while focus sits in an editor (#351), and
      // unlike a navigation click there is no in-page control for focus to
      // land on, so it would be stranded on a hidden element and the next Tab
      // would restart at the top of the window. A navigation button stays
      // visible, so focus must not be taken from it.
      const active = document.activeElement;
      const strandedInHiddenPage = previousPage.current !== null
        && previousPage.current !== page
        && active instanceof HTMLElement
        && active.closest("[data-settings-page]") !== null;
      if (previousPage.current === null || strandedInHiddenPage) heading.current?.focus();
    }
    previousPage.current = page;
  }, [page]);
  useEffect(() => {
    if (page === null) return;
    const escape = (event: KeyboardEvent) => {
      // Library action forms consume Escape to cancel their own prompt first.
      if (event.key === "Escape" && !event.defaultPrevented) onBack();
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [page, onBack]);
  // Containment. Until #353 the main screen was unmounted while Settings was
  // open, so nothing behind Settings could take focus. The dialog leaves it
  // mounted, and `inert` plus `aria-modal` are what hold it out of the focus
  // order and the accessibility tree in the browser. Neither is implemented by
  // jsdom, and more importantly neither is a property this component owns: a
  // single missing attribute on the window chrome would let Tab walk out of
  // the dialog and into the screen behind it. The cycle below is the dialog's
  // own guarantee, independent of what the surrounding window did.
  useEffect(() => {
    if (page === null) return;
    const contain = (event: KeyboardEvent) => {
      const container = dialog.current;
      if (event.key !== "Tab" || event.defaultPrevented || container === null) return;
      const stops = tabStops(container);
      if (stops.length === 0) return;
      const active = document.activeElement;
      // Focus outside the dialog, or on the heading, which is a focus target
      // but not a tab stop: start the cycle rather than leaving the dialog.
      const index = active instanceof HTMLElement ? stops.indexOf(active) : -1;
      const next = index === -1
        ? stops[event.shiftKey ? stops.length - 1 : 0]
        : stops[(index + (event.shiftKey ? -1 : 1) + stops.length) % stops.length];
      event.preventDefault();
      next.focus();
    };
    window.addEventListener("keydown", contain);
    return () => window.removeEventListener("keydown", contain);
  }, [page]);
  const pages = new Set(visited);
  if (page !== null) pages.add(page);
  return (
    // The scrim covers the main screen; the dialog is the panel inside it.
    // `hidden` on the scrim is still what retires the whole surface between
    // visits, so the retained pages inside it keep their drafts (#309, #344).
    <div className="settings-screen" hidden={page === null}>
      <div className="settings-dialog" role="dialog" aria-modal="true" aria-labelledby={TITLE} ref={dialog}>
        {/* Close is the only dismissal, with Escape. There is no OK, Cancel or
            Apply: each editor commits its own change through its own mutation
            before the user reaches any button, so a Cancel would have to
            abandon changes that are already saved (#326). */}
        <header className="app__header row row--between">
          <h1 id={TITLE} ref={heading} tabIndex={-1}>Settings</h1>
          <div>
            <button onClick={onBack}>Close</button>
            {/* The Game behind the dialog is visible now, but naming it is
                still what states which Game Close returns to, and the line's
                absence when no Game is configured at all is what shows GMM
                does not invent one (#285, App.game-tabs.test.tsx). */}
            {returnGame ? <p className="muted small">Return to {returnGame}</p> : null}
          </div>
        </header>
        <div className="settings-layout">
          <nav className="settings-navigation" aria-label="Settings pages">
            <h2>Games</h2>
            {games.map((game, index) => {
              const status = statuses[index];
              const line = status.isPending ? "Checking Game and Model Importer…"
                : status.isError ? "Cannot tell · path check unavailable"
                : status.data ? gamePathLine(status.data) : "Cannot tell · path check unavailable";
              return <button key={game.code} aria-current={page === game.code ? "page" : undefined}
                onClick={() => onPageChange(game.code)}>
                <strong>{game.displayName}</strong>
                <span>{status.isFetching && status.data ? `Checking · Previous: ${line}` : line}</span>
              </button>;
            })}
            <h2>Application</h2>
            <button aria-current={page === "gmm" ? "page" : undefined} onClick={() => onPageChange("gmm")}>
              GMM settings
            </button>
          </nav>
          <div className="settings-content">
            {games.filter((game) => pages.has(game.code)).map((game) => (
              <div key={game.code} data-settings-page={game.code} hidden={page !== game.code}>
                <h2>{game.displayName}</h2>
                <GamePathPage game={game.code} displayName={game.displayName} />
                <ImporterPanel game={game.code} displayName={game.displayName} />
                <ImporterOriginPanel game={game.code} displayName={game.displayName} onRecommendationsPage={() => onPageChange("gmm")} />
                <GameLibraryOverrideEditor game={game.code} displayName={game.displayName} onGlobalPage={() => onPageChange("gmm")} />
                <LibraryAuditWarning game={game.code} />
              </div>
            ))}
            {pages.has("gmm") ? <div data-settings-page="gmm" hidden={page !== "gmm"}>
              <h2>GMM settings</h2>
              <ApplicationVersion />
              <GlobalLibraryRootEditor games={games} onGamePage={onPageChange} />
              <NetworkPanel />
              <UpdatesPanel />
              <ImporterRecommendations games={games} onGamePage={onPageChange} />
              <Diagnostics />
            </div> : null}
          </div>
        </div>
      </div>
    </div>
  );
}

function ApplicationVersion() {
  const version = useQuery({ queryKey: ["appVersion"], queryFn: getAppVersion, staleTime: Infinity });
  return <div aria-label="GMM version">
    {version.isPending ? <p role="status">Reading GMM version…</p> : null}
    {version.data ? <p>Version {version.data}</p> : null}
    <CommandErrorNotice error={version.error} />
  </div>;
}

export function gamePathLine(status: GamePathStatus): string {
  switch (status.gamePath.status) {
    case "noSavedPath": return "Absent · no saved path";
    case "savedPathAtWrongLevel": return "Saved Game path is at the wrong level · Model Importer unverified";
    case "savedPathNotFound": return "Saved Game installation cannot be found · Model Importer unverified";
    case "requiredEntriesNotFound": return "Required Game files or directories not found · Model Importer unverified";
    case "unreadable": return "Cannot tell · path unreadable; Model Importer unverified";
    case "invalid": return "Cannot verify Game layout · Model Importer unverified";
    case "readable":
      switch (status.modelImporter.status) {
        case "installed": return `${status.game.toUpperCase()} installed · Game readable`;
        case "damaged": return "Game readable · Model Importer damaged";
        case "noImporterEntriesFound": return "Cannot tell — no GMM install recorded; no Model Importer entries found";
        case "unrecordedImporterPresent": return "Cannot tell — Model Importer files found; no GMM install recorded";
        case "unverified": return "Game readable · Cannot verify Model Importer";
      }
  }
}

function GamePathExplanation({ game }: { game: GameCode }) {
  const status = useQuery({ queryKey: ["gamePathStatus", game], queryFn: () => getGamePathStatus(game) });
  const value = status.data;
  let details: string | undefined;
  if (value) {
    const path = value.gamePath;
    if ((path.status === "savedPathNotFound" || path.status === "requiredEntriesNotFound")) details = path.status === "requiredEntriesNotFound"
      ? `Missing Game entries: ${path.paths.join(", ")}` : path.paths.join(", ");
    else if (path.status === "savedPathAtWrongLevel") details = `Choose the Game folder ending in ${path.expectedSuffix}.`;
    else if (path.status === "invalid" || path.status === "unreadable") details = path.error;
    else details = modelImporterDetails(value.modelImporter);
  }
  return <div role="status">
    <p>{status.isPending ? "Checking Game and Model Importer…" : status.isError
      ? "Cannot tell · path check unavailable" : value ? gamePathLine(value) : "Cannot tell · path check unavailable"}</p>
    {value && (status.isFetching || status.isError) ? <p className="muted small">
      {status.isFetching ? "Checking again; the result below is previous." : "The details below are from the previous path check."}
    </p> : null}
    {details ? <p className="muted small">{details}</p> : null}
    {value?.deploymentCleanupWarnings?.map((warning) => <p key={warning} className="muted small">{warning}</p>)}
    <CommandErrorNotice error={status.error} />
  </div>;
}

/**
 * Settings → Network. HTTP / SOCKS5 proxy fields shared by every
 * outbound HTTP path in the backend. The password is write-only — the
 * UI never reads it back. A "Test connection" button hits api.github.com
 * through the configured proxy to validate.
 */
function NetworkPanel() {
  const qc = useQueryClient();
  const cfg = useQuery({ queryKey: ["proxyConfig"], queryFn: getProxyConfig });
  // "password" as the placeholder says none is saved. That is only known from
  // a read of the configuration, so without one the field says it cannot tell.
  const passwordSet = evidenceValue(readEvidence(cfg))?.passwordSet;
  const [url, setUrl] = useState<string>("");
  const [username, setUsername] = useState<string>("");
  const [password, setPassword] = useState<string>("");
  const [clearPassword, setClearPassword] = useState(false);

  React.useEffect(() => {
    if (cfg.data) {
      setUrl(cfg.data.url ?? "");
      setUsername(cfg.data.username ?? "");
      setPassword(""); // never seeded
      setClearPassword(false);
    }
  }, [cfg.data]);

  const save = useMutation({
    mutationFn: () =>
      setProxyConfig({
        url: url || null,
        username: username || null,
        password: password ? password : null,
        clearPassword,
      }),
    onSuccess: () => {
      setPassword("");
      setClearPassword(false);
    },
    // Settlement, not success: the URL, username and password are separate
    // writes, so a failed save may still have changed the effective proxy.
    // The Loader version check is refreshed here because a proxy change is
    // the event that makes a failed upstream read worth retrying, and that
    // check has no other trigger — it runs once per process, with retries
    // off, so without this a failure outlived the fix until the next launch
    // (#496).
    onSettled: () => {
      qc.invalidateQueries({ queryKey: ["proxyConfig"] });
      qc.invalidateQueries({ queryKey: ["loader", "version"] });
    },
  });
  const test = useMutation({
    mutationFn: testProxyConnection,
    meta: { noInvalidationReason: "Connection probe; no persisted query state to refresh." },
  });

  return (
    <section className="card">
      <h2>Network</h2>
      {cfg.isPending ? <p>Reading Network configuration…</p> : null}
      <CommandErrorNotice error={cfg.error} />
      <p className="muted">
        Optional HTTP or SOCKS5 proxy for GitHub release downloads and GameBanana
        traffic. Formats: <code>http://host:port</code> or <code>socks5://host:port</code>.
        Sensitive fields never reach the diagnostics bundle.
      </p>
      <div className="row">
        <input
          placeholder="proxy URL"
          value={url}
          onChange={(e) => setUrl(e.currentTarget.value)}
        />
      </div>
      <div className="row">
        <input
          placeholder="username (optional)"
          value={username}
          onChange={(e) => setUsername(e.currentTarget.value)}
        />
        <input
          type="password"
          placeholder={passwordSet === undefined ? "password (saved status unknown)"
            : passwordSet ? "(set — leave blank to keep)" : "password"}
          value={password}
          disabled={clearPassword}
          onChange={(e) => setPassword(e.currentTarget.value)}
        />
        {cfg.data?.passwordSet ? (
          <label>
            <input
              type="checkbox"
              checked={clearPassword}
              onChange={(e) => {
                setClearPassword(e.currentTarget.checked);
                if (e.currentTarget.checked) setPassword("");
              }}
            />
            Remove saved password
          </label>
        ) : null}
      </div>
      <div className="row">
        <button onClick={() => save.mutate()} disabled={save.isPending}>
          {save.isPending ? "Saving…" : "Save"}
        </button>
        <button onClick={() => test.mutate()} disabled={test.isPending}>
          {test.isPending ? "Testing…" : "Test connection"}
        </button>
        {test.isSuccess ? <span className="muted small">Proxy reachable.</span> : null}
      </div>
      <CommandErrorNotice error={save.error} />
      <CommandErrorNotice error={test.error} />
    </section>
  );
}

function GamePathPage({
  game,
  displayName,
}: {
  game: ApiGameCode;
  displayName: string;
}) {
  const queryClient = useQueryClient();
  const pathQuery = useQuery({
    queryKey: ["installPath", game],
    queryFn: () => getGameInstallPath(game),
  });

  const installPath = pathQuery.data;

  // Tracks whether the most recent path came from auto-detect, so we
  // can show the "Auto-detected" badge. Cleared as soon as the user
  // overrides it manually. Each Game owns its badge across page changes.
  const [lastSource, setLastSource] = useState<"manual" | "auto" | null>(null);
  const [detectFailed, setDetectFailed] = useState(false);
  useEffect(() => {
    setLastSource(null);
    setDetectFailed(false);
  }, [game]);

  const setPath = useMutation({
    mutationFn: (path: string) => setGameInstallPath(game, path),
    onSuccess: () => {
      setLastSource("manual");
      setDetectFailed(false);
    },
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: ["installPath", game] });
      queryClient.invalidateQueries({ queryKey: ["gamePathStatus", game] });
      queryClient.invalidateQueries({ queryKey: ["onboarding", "installPaths"] });
    },
  });

  const detect = useMutation({
    mutationFn: () => detectGameInstallPath(game),
    onSuccess: (path) => {
      if (path) {
        setLastSource("auto");
        setDetectFailed(false);
      } else {
        setDetectFailed(true);
      }
    },
    onSettled: () => {
      queryClient.invalidateQueries({ queryKey: ["installPath", game] });
      queryClient.invalidateQueries({ queryKey: ["gamePathStatus", game] });
      queryClient.invalidateQueries({ queryKey: ["onboarding", "installPaths"] });
    },
  });

  const label = pathQuery.isPending ? "Reading saved path…"
    : pathQuery.isError ? "Saved path unavailable"
    : lastSource === "auto"
      ? "Auto-detected"
      : lastSource === "manual"
        ? "Set manually"
        : installPath
          ? "Saved"
          : "No install path set";

  return (
    <section className="card">
      <h2>{displayName} install path</h2>
      <GamePathExplanation game={game} />
      {pathQuery.isPending ? <p>Reading saved install path…</p> : null}
      <CommandErrorNotice error={pathQuery.error} />
      {pathQuery.isError ? <p className="muted small">Path changes are unavailable until GMM can read the saved path.</p> : null}
      <p className="muted">
        GMM looks for the {displayName} executable and required Game files. Use <strong>Auto-detect</strong> to scan
        known install locations, or type or pick the folder manually.
      </p>
      <div className="row">
        <PathField
          key={game}
          label={`${displayName} install path`}
          value={installPath ?? ""}
          placeholder={pathQuery.isPending ? "Reading saved path…" : pathQuery.isError ? "Saved path unavailable" : "No install path set"}
          disabled={pathQuery.isPending || pathQuery.isError || setPath.isPending || detect.isPending}
          pickerLabel={installPath ? "Change…" : "Pick folder"}
          onApply={(path) => setPath.mutate(path)}
        />
        <span className="muted small">{label}</span>
      </div>
      <div className="row">
        <button onClick={() => detect.mutate()} disabled={detect.isPending || setPath.isPending || pathQuery.isError}>
          {detect.isPending ? "Scanning…" : installPath ? "Re-detect" : "Auto-detect"}
        </button>
      </div>
      {detectFailed ? (
        <p className="muted small">
          Couldn't find {displayName} automatically. Pick the install folder
          manually.
        </p>
      ) : null}
      <CommandErrorNotice error={setPath.error} />
      <CommandErrorNotice error={detect.error} />
      <RebuildJunctions game={game} />
    </section>
  );
}

/**
 * Manual "Rebuild junctions" action — drops every junction for the
 * active game and recreates one per enabled Mod against the current
 * Library. The hammer to use after relocating the Library directory.
 */
function RebuildJunctions({ game }: { game: ApiGameCode }) {
  const qc = useQueryClient();
  const rebuild = useMutation({
    mutationFn: () => rebuildJunctions(game),
    onSettled: () => qc.invalidateQueries({ queryKey: ["mods", game] }),
  });
  return (
    <div className="row">
      <button onClick={() => rebuild.mutate()} disabled={rebuild.isPending}>
        {rebuild.isPending ? "Rebuilding…" : "Rebuild junctions"}
      </button>
      {rebuild.data ? (
        <span className="muted small">
          Recreated {rebuild.data.recreated.length}, removed {rebuild.data.removed.length} stranded,
          skipped {rebuild.data.skipped.length} disabled, left {rebuild.data.quarantined.length}{" "}
          quarantined untouched.
        </span>
      ) : null}
      <CommandErrorNotice error={rebuild.error} />
    </div>
  );
}
