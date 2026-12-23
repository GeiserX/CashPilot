// Secrets stay in Rust: the window learns only that a value is saved.
//
// Rust sends "saved" and masked snippets, and copies the real value itself
// (CopySecret in bridge/app.ts). If an answer carries a value all the same, the page
// refuses it before anything draws or keeps it. The error never repeats the value.
//
// Pure: takes an answer, returns it, touches no global.

import type { FleetState, SettingsState } from "../wails";

/** What a snippet shows in place of the fleet key. */
export const KEY_MASK = "••••";

const HOLDS_A_KEY = "The app sent a saved key to the window. The page stays closed.";

/** The snippet as it is, when its key is masked or not set yet. */
export function maskedSnippet(snippet: string): string {
  for (const [, value] of snippet.matchAll(/^.*KEY=(.*)$/gm)) {
    if (value !== "" && value !== KEY_MASK) throw new Error(HOLDS_A_KEY);
  }
  return snippet;
}

/** The fleet as Rust sent it, when no key is in it. */
export function fleetWithoutKey(fleet: FleetState): FleetState {
  if ("apiKey" in fleet) throw new Error(HOLDS_A_KEY);
  maskedSnippet(fleet.workerSnippet);
  maskedSnippet(fleet.mobileSnippet);
  return fleet;
}

/** The settings as Rust sent them, when no secret setting has its value. */
export function settingsWithoutSecrets(settings: SettingsState): SettingsState {
  if (settings.environment.some((item) => item.secret && item.value !== "")) throw new Error(HOLDS_A_KEY);
  return settings;
}
