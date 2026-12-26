import { useState } from "react";
import { GameIdentityMark } from "./GameHeader";
import type { GameCode as ApiGameCode, GameSummary } from "./api";

/**
 * Vertical Game selector. Switching Games keeps the desktop shell in place. Saved install paths determine tabs; supported games
 * without paths remain reachable through the separate Add game control.
 */
export function GameTabs({
  games,
  remaining,
  pending,
  pathsUnavailable,
  active,
  onChange,
  onAddGame,
}: {
  games: GameSummary[];
  remaining: GameSummary[];
  pending: boolean;
  pathsUnavailable: boolean;
  active: ApiGameCode;
  onChange: (next: ApiGameCode) => void;
  onAddGame: (next: ApiGameCode) => void;
}) {
  const [adding, setAdding] = useState(false);
  return (
    <section className="game-navigation" aria-label="Games">
      <h2>Games</h2>
      {pending ? <p className="muted small">Checking game install paths…</p> : null}
      {!pending && !pathsUnavailable && games.length === 0 ? (
        <p className="muted">No game install paths set. Add a game to get started.</p>
      ) : null}
      <div className="row">
        {games.length > 0 ? (
          <nav className="game-tabs" role="tablist" aria-label="Game" aria-orientation="vertical">
            {games.map((g) => {
              const isActive = g.code === active;
              return (
                <button
                  key={g.code}
                  role="tab"
                  aria-selected={isActive}
                  className={`game-tabs__tab${isActive ? " game-tabs__tab--active" : ""}`}
                  tabIndex={isActive ? 0 : -1}
                  onKeyDown={(event) => {
                    const index = games.indexOf(g);
                    const next = event.key === "ArrowDown" ? (index + 1) % games.length
                      : event.key === "ArrowUp" ? (index + games.length - 1) % games.length
                      : event.key === "Home" ? 0 : event.key === "End" ? games.length - 1 : null;
                    if (next === null) return;
                    event.preventDefault();
                    onChange(games[next].code);
                    event.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>('[role="tab"]')[next]?.focus();
                  }}
                  onClick={() => onChange(g.code)}
                >
                  <GameIdentityMark displayName={g.displayName.replace(/ \(path unverified\)$/, "")} />
                  <span>{g.displayName}</span>
                </button>
              );
            })}
          </nav>
        ) : null}
        {!pending && remaining.length > 0 ? (
          <button
            type="button"
            aria-expanded={adding}
            aria-controls="add-game-picker"
            data-settings-arrival="add"
            onClick={() => setAdding((open) => !open)}
          >
            Add game
          </button>
        ) : null}
      </div>
      {adding && remaining.length > 0 ? (
        <section id="add-game-picker" className="card" aria-label="Add a game">
          <p className="muted small">Choose a supported game to set its install path.</p>
          <div className="row game-navigation__choices">
            {remaining.map((game) => (
              <button key={game.code} type="button" onClick={() => {
                onAddGame(game.code);
                setAdding(false);
              }}>
                Set up {game.displayName}
              </button>
            ))}
          </div>
        </section>
      ) : null}
    </section>
  );
}
