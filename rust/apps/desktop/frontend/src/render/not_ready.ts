// What this version does not fill yet (AppState.notReady, desktop-app/src/not_ready.rs).
//
// The value of a named part is empty because nobody computed it. So no screen draws it:
// "Not available yet" stands in its place, never a zero, "none" or "all good". A number
// that uses a named part is not ready either.
//
// Pure: takes the state, returns HTML.

import type { AppState } from "../wails";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht, t } from "./i18n.js";

type Named = Pick<AppState, "notReady"> | null | undefined;

/** Whether one of these parts is not filled in this version. */
export function notReady(state: Named, ...parts: string[]): boolean {
  return parts.some((part) => state?.notReady?.includes(part));
}

/** The line that stands in the place of a named part. */
export function notReadyLine(tag: "p" | "div" = "p"): string {
  return `<${tag} class="muted compact-copy" data-not-ready>${ht("notReady.short")}</${tag}>`;
}

/** The same for a call that this version lacks: its text stands where the form would. */
export function lacksLine(why: string): string {
  return `<p class="tip" role="status" data-not-ready>${escapeHtml(why)}</p>`;
}

// The parts a user knows by a name on the screens, in the order of the dashboard.
const NAMES: [part: string, text: string][] = [
  ["runtime", "runtime_state.attention.what.docker"],
  ["summary", "main.dashboard.balance"],
  ["isolation", "attention.lanIsolation"],
  ["reminders", "reminders.title"],
  ["stateBackups", "notReady.stateBackups"],
  ["health", "services.col.health"],
  ["services", "topbar.catalog"],
  ["backgroundHelper", "main.background.title"],
];

/** One line for the dashboard with what is missing, or "" when nothing is. No date. */
export function missingLine(state: Named): string {
  const names = NAMES.filter(([part]) => notReady(state, part)).map(([, text]) => t(text));
  if (names.length === 0) return "";
  return `<p class="tip" role="status" data-missing>${ht("notReady.short")}: ${names.map((name) => `<span>${escapeHtml(name)}</span>`).join(" · ")}</p>`;
}
