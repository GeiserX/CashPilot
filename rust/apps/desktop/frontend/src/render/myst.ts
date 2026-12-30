// The Mysterium per-node earnings list, extracted from main.ts so it can be
// TESTED.
//
// Same rule again, at the parsing boundary this time: a blob that is missing,
// unparseable, or not a non-empty array renders NOTHING -- never an empty
// header, never a NaN. The input is a JSON string the backend stashed from a
// third-party API, so "we could not read it" is a state that genuinely occurs
// and must not be dressed up as "you earned 0.0000 MYST".
//
// Pure: takes the raw JSON string (or undefined), returns an HTML string.

import type { MystNode } from "../wails";
import { UNKNOWN } from "./details.js";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht, t } from "./i18n.js";

// renderMystNodes turns the Mysterium per-node earnings blob — a JSON array of
// MystNode the backend stashes under serviceDetails["mysterium"] — into a
// compact per-node list: each node's name (or a shortened identity), an
// online/offline dot in the theme's success/muted colours, and its 30-day and
// lifetime MYST. It returns "" when the blob is missing, unparseable, or not a
// non-empty array, so a Mysterium row with no per-node detail renders nothing
// extra rather than an empty header or a NaN.
export function renderMystNodes(json: string | undefined): string {
  if (!json) return "";
  let nodes: MystNode[];
  try {
    const parsed: unknown = JSON.parse(json);
    if (!Array.isArray(parsed) || parsed.length === 0) return "";
    nodes = parsed as MystNode[];
  } catch {
    return "";
  }
  const items = nodes.map((node) => {
    const label = (node.name || "").trim() || shortenIdentity(node.identity);
    const dot = `<span class="myst-dot${node.online ? " online" : ""}" title="${node.online ? ht("myst.online") : ht("myst.offline")}"></span>`;
    return `
      <div class="myst-node">
        <span class="myst-name">${dot}${escapeHtml(label)}</span>
        <span class="myst-month" title="${ht("myst.last30Title")}">${ht("myst.last30", { amount: formatMyst(node.earnings30dMyst) })}</span>
        <span class="myst-lifetime" title="${ht("myst.lifetimeTitle")}">${ht("myst.lifetime", { amount: formatMyst(node.lifetimeMyst) })}</span>
      </div>
    `;
  }).join("");
  return `
    <div class="myst-nodes">
      <span class="myst-title">${ht("myst.perNode")}</span>
      ${items}
    </div>
  `;
}

// formatMyst renders a MYST amount to a few decimals. MYST is a reward token,
// not an ISO currency, so Intl currency formatting can't be used. An amount that
// is not known (null, or not a number) is a dash, never 0 or NaN.
function formatMyst(value: number | null) {
  if (value === null || !Number.isFinite(value)) return UNKNOWN;
  return `${value.toFixed(4)} MYST`;
}

// shortenIdentity collapses a long Mysterium identity (a 0x… hash) to
// "first6…last4" so an unnamed node still shows something readable. Short or
// empty identities are returned as-is (or a neutral placeholder).
function shortenIdentity(identity: string) {
  const id = (identity || "").trim();
  if (!id) return t("myst.unknownNode");
  if (id.length <= 12) return id;
  return `${id.slice(0, 6)}…${id.slice(-4)}`;
}
