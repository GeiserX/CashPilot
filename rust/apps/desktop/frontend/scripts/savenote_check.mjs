#!/usr/bin/env node
// Browser-free checks on Settings' Save Variables note (src/render/savenote.ts).
//
//   1. A SAVE THAT WORKED SAYS SO.
//   2. A SAVE THAT FAILED SAYS WHY, with the error text escaped.
//   3. THE SLOT IS A LIVE REGION, so a screen reader reads the note.
//
// How a save runs is in late_answers_dom_check.mjs.
//
//   node scripts/savenote_check.mjs      # against ./.harness-build

import { renderSaveNote, saveNoteSlot } from "../.harness-build/render/savenote.js";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

check("RULE 1: a good save reads Saved", renderSaveNote({ state: "saved" }).includes(">Saved<"));
const failed = renderSaveNote({ state: "failed", error: "settings: the interval must be a number <b>" });
check("RULE 2: a failed save reads Not saved, with the error", failed.includes("Not saved") && failed.includes("must be a number"), failed);
check("RULE 2: the error text is escaped", !failed.includes("<b>") && failed.includes("&lt;b&gt;"), failed);

{
  const slot = saveNoteSlot("save-settings-note");
  check("RULE 3: the slot has the id main.ts fills", slot.includes('id="save-settings-note"'), slot);
  check("RULE 3: the slot is a polite live region", slot.includes('role="status"') && slot.includes('aria-live="polite"'), slot);
  check("RULE 3: no note before the first save", renderSaveNote(null) === "");
}

if (failures > 0) {
  console.error(`\n${failures} of ${checks} save note checks FAILED`);
  process.exit(1);
}
console.log(`save note checks: ${checks} passed`);
