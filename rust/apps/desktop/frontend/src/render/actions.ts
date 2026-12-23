// The icon buttons on a services-table row, shared by a service's own row and
// the rows of its copies. Each label is the button's title and accessible name.
//
// Pure: returns HTML.

import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { t } from "./i18n.js";

/**
 * Whether the backend can read slug's balance, so a Collect for it can work.
 * `readers` is AppState.balanceReaders. No list (an older backend, or a joined
 * Desktop, whose server reads the balances) is unknown: Collect stays.
 */
export function hasBalanceReader(slug: string, readers?: string[] | null): boolean {
  return !readers || readers.includes(slug);
}

/**
 * Whether CashPilotClub may promise to track slug's balance. Joined, the server
 * reads the balances (this Desktop's empty list says only that it collects nothing
 * itself), so that is unknown and nothing says otherwise; so is no list.
 */
export function tracksBalance(slug: string, readers?: string[] | null, joined = false): boolean {
  return joined || hasBalanceReader(slug, readers);
}

const ICON = {
  collect: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><polyline points="23 4 23 10 17 10"/><path d="M20.49 15a9 9 0 11-2.12-9.36L23 10"/></svg>',
  logs: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M14 2H6a2 2 0 00-2 2v16a2 2 0 002 2h12a2 2 0 002-2V8z"/><polyline points="14 2 14 8 20 8"/><line x1="16" y1="13" x2="8" y2="13"/><line x1="16" y1="17" x2="8" y2="17"/></svg>',
  stop: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="6" y="6" width="12" height="12" rx="1"/></svg>',
  start: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><polygon points="7 4 20 12 7 20 7 4"/></svg>',
  remove: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><polyline points="3 6 5 6 21 6"/><path d="M19 6l-1 14a2 2 0 01-2 2H8a2 2 0 01-2-2L5 6"/><path d="M10 11v6M14 11v6M9 6V4h6v2"/></svg>',
};

/**
 * One icon button in a row. The label is the title AND the accessible name.
 * `blocked` is why it cannot run now (render/runtime_state.ts dockerBlocked): the
 * button is then disabled and its title says why.
 */
export function rowButton(action: "collect" | "logs" | "stop" | "start" | "remove", slug: string, label: string, copy = 1, blocked = ""): string {
  const copyAttr = copy > 1 ? ` data-copy="${copy}"` : "";
  const danger = action === "remove" ? " btn-danger-icon" : "";
  const title = blocked ? t("actions.blockedTitle", { label, reason: blocked }) : label;
  return `<button class="btn btn-icon${danger}" data-row-action="${action}" data-slug="${escapeHtml(slug)}"${copyAttr}${blocked ? " disabled" : ""} title="${escapeHtml(title)}" aria-label="${escapeHtml(label)}">${ICON[action]}</button>`;
}

