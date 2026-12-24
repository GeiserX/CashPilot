// Fleet > Add Worker or Mobile: the two setup snippets and their Copy buttons.
//
// A snippet carries the fleet API key. Rust sends it with the key masked and copies
// the real one on a click, so the key is never in the window. A snippet with a key in
// it is refused (render/no_secrets.ts).
//
// Pure: takes the snippets Rust sent, returns HTML, touches no global.

import type { FleetState } from "../wails";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht } from "./i18n.js";
import { maskedSnippet } from "./no_secrets.js";

/** Which snippet a Copy button copies: the data-fleet-copy value. */
export type FleetSnippet = "worker" | "mobile";

export function renderFleetSnippets(fleet: Pick<FleetState, "workerSnippet" | "mobileSnippet">): string {
  const block = (which: FleetSnippet, title: string, snippet: string) => `
              <div>
                <div class="snippet-header"><strong>${title}</strong><button type="button" class="secondary compact-btn" data-fleet-copy="${which}">${ht("fleet_snippets.copy")}</button></div>
                <code>${escapeHtml(maskedSnippet(snippet))}</code>
              </div>`;
  return `
            <div class="fleet-snippets">${block("worker", ht("fleet_snippets.worker"), fleet.workerSnippet)}${block("mobile", ht("fleet_snippets.mobile"), fleet.mobileSnippet)}
            </div>
            <p class="muted compact-copy">${ht("fleet_snippets.hidden")}</p>`;
}
