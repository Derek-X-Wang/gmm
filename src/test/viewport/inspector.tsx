import { mockIPC } from "@tauri-apps/api/mocks";
import { QueryClientProvider } from "@tanstack/react-query";
import { createRoot } from "react-dom/client";
import App from "../../App";
import { makeQueryClient } from "../harness";
import type { GameCode, GameSummary } from "../../api";

const games: GameSummary[] = [
  { code: "gimi", displayName: "Genshin Impact" },
  { code: "srmi", displayName: "Honkai: Star Rail" },
];
const mods = Array.from({ length: 40 }, (_, index) => ({
  id: `mod-${index + 1}`, name: `Mod ${index + 1}`, game: "gimi",
  source: "local", enabled: false, author: `Author ${index + 1}`,
  library_path: `C:/Fixture/Library/gimi/mod-${index + 1}`,
}));
const path = (game: GameCode) => `C:/Fixture/${game}`;

mockIPC((command, payload) => {
  const game = (payload as { game: GameCode } | undefined)?.game;
  switch (command) {
    case "is_onboarding_complete": return { complete: true, skipped: false };
    case "list_supported_games": return games;
    case "get_game_install_path": return path(game!);
    case "get_game_path_status": return {
      game, savedPath: path(game!), gamePath: { status: "readable" },
      modelImporter: { status: "noImporterEntriesFound", paths: ["d3dx.ini"] },
    };
    case "attention_status": return {
      safeToProceed: true, reinstalls: [], enabledTransitions: [], importerEvacuations: [],
      stagedLibraryOperations: [], sessionLaunches: [], activeSession: null,
      libraryAudits: [], libraryRootOverlaps: [], modPathOverlaps: [],
    };
    case "get_startup_reconcile_status": return {
      finished: true, phase: "completed", failures: [], conflicts: [], skippedForGame: null, error: null,
    };
    case "list_mods": return game === "gimi" ? mods : [];
    case "detect_conflicts": return { conflicts: [], omitted: [], per_mod_count: {} };
    case "list_variants": return { variants: [], activeVariantId: null };
    case "list_presets": return [{ id: "preset", game, name: "Fixture preset", modCount: 0, createdAt: "fixture" }];
    case "list_mod_updates":
    case "interrupted_session_launches": return [];
    case "mod_updates_globally_enabled": return true;
    case "get_mod_panel_width": return 320;
    case "current_session": return null;
    case "get_importer_evacuation_recovery": return null;
    case "get_proxy_config": return { url: null, username: null, passwordSet: false };
    default: throw new Error(`Unexpected fixture IPC: ${command}`);
  }
}, { shouldMockEvents: true });

createRoot(document.getElementById("root")!).render(
  <QueryClientProvider client={makeQueryClient()}>
    <App />
  </QueryClientProvider>,
);
