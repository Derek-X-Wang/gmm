import type { ReactNode } from "react";

export function GameIdentityMark({ displayName }: { displayName: string }) {
  const initials = displayName.split(/\s+/).filter(Boolean).slice(0, 3)
    .map((word) => word[0].toUpperCase()).join("");
  return <span className="game-identity-mark" aria-hidden="true" data-initials={initials} />;
}

export function GameHeader({ displayName, action }: { displayName: string; action: ReactNode }) {
  return <section className="game-header row row--between" aria-label={`${displayName} header`}>
    <div className="game-header__identity">
      <GameIdentityMark displayName={displayName} />
      <h1>{displayName}</h1>
    </div>
    {action}
  </section>;
}
