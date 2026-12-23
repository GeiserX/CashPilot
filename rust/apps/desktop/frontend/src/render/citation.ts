// Every citation (a catalog *.source or mining.devFeeSource: the page a fact is
// taken from) renders here and nowhere else, as a plain text link, never as a
// primary button. scripts/referral_text_lint.py checks both.
//
// Pure: no DOM, no globals.

import { escapeHtml } from "./format.js";

const CLASSES: Record<string, string> = { rules: "mw-rules", fee: "btn btn-ghost btn-sm", source: "text-link" };

export function citationLink(url: string, labelHtml: string, kind: "rules" | "fee" | "source"): string {
  return `<button class="${CLASSES[kind] || "text-link"}" data-citation data-url="${escapeHtml(url)}">${labelHtml}</button>`;
}
