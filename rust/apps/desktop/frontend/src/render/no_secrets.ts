// Secrets stay in Rust: the window learns only that a value is saved.
//
// The pages need only "saved" and masked snippets, and Rust copies the real value
// (CopySecret in bridge/app.ts). The adapter checks every answer with these functions
// before a screen gets it. The error never repeats the value.
//
// Pure: takes an answer, returns it, touches no global.

import type { FleetState, SettingsState } from "../wails";

/** What a snippet shows in place of the fleet key. */
export const KEY_MASK = "••••";

const HOLDS_A_KEY = "The page stays closed: its answer had a saved key in it.";

// A name with KEY, TOKEN, SECRET or PASSWORD in it, then = or :, then its value. The name
// starts a word: the host in http://token:8080 is not one.
const SECRET_LINE = /(?<![\w./:@-])[\w.-]*(?:KEY|TOKEN|SECRET|PASSWORD)[\w.-]*["']?[ \t]*[:=](.*)$/gim;

/** The snippet as it is, when every key in it is masked or not set yet. */
export function maskedSnippet(snippet: string): string {
  for (const [, text] of snippet.matchAll(SECRET_LINE)) {
    const value = text.trim().replace(/^(["'])(.*)\1$/, "$2");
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
