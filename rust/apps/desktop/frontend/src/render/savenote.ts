// The note next to Settings' Save Variables button: "Saved" or "Not saved" with the
// error. Before this, a save that worked redrew the page with no sign it had happened.
//
// Pure: takes how the save ended, returns HTML (screens/settings.ts).

import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node
import { ht } from "./i18n.js";

export type SaveNote =
  | { state: "saved" }
  | { state: "failed"; error: string };

/** The note's inner HTML. Empty before the first save. */
export function renderSaveNote(note: SaveNote | null): string {
  if (!note) return "";
  if (note.state === "saved") return `<span class="save-note save-note-ok" data-save-note="saved">${ht("savenote.saved")}</span>`;
  return `<span class="save-note save-note-fail" data-save-note="failed">${ht("savenote.failed", { error: note.error })}</span>`;
}

/** The empty slot the note goes into: a live region, so a screen reader says it too. */
export function saveNoteSlot(id: string): string {
  return `<span class="save-note-slot" id="${escapeHtml(id)}" role="status" aria-live="polite"></span>`;
}
