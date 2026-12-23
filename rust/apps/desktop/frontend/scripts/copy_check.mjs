#!/usr/bin/env node
// Browser-free checks on the Copy buttons' feedback (Settings secret Copy and
// the Fleet snippets' Copy): "Copied" after a copy, then "Copy" again.
//
//   node scripts/copy_check.mjs      # against ./.harness-build

import { COPIED_MS, flashCopied, wireCopyText } from "../.harness-build/render/copy.js";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const timers = [];
const schedule = (reset, ms) => timers.push({reset, ms});
const button = {textContent: "Copy"};

flashCopied(button, schedule);
check("a copy says Copied", button.textContent === "Copied", button.textContent);
check("one reset is scheduled", timers.length === 1, String(timers.length));
check("the reset comes after about 2 seconds", COPIED_MS >= 1500 && COPIED_MS <= 3000 && timers[0]?.ms === COPIED_MS, String(timers[0]?.ms));
timers[0]?.reset();
check("after the wait the button says Copy again", button.textContent === "Copy", button.textContent);

// Two copies within the wait: the first timer must not take the second one's word back.
timers.length = 0;
flashCopied(button, schedule);
flashCopied(button, schedule);
timers[0]?.reset();
check("the timer of an older copy leaves the newer Copied", button.textContent === "Copied", button.textContent);
timers[1]?.reset();
check("the newer copy's own timer ends it", button.textContent === "Copy", button.textContent);
flashCopied(button, schedule);
button.textContent = "Busy";
timers[2]?.reset();
check("a timer leaves another word alone", button.textContent === "Busy", button.textContent);

// wireCopyText: one listener on the root copies the value of the [data-copy-text]
// button a click lands in (or inside), once per click, even when the root is wired
// twice. A button drawn after the wiring works too: nothing is bound to it.
function fakeRoot() {
  const listeners = [];
  return {listeners, addEventListener: (event, fn) => listeners.push({event, fn}),
    click: (target) => Promise.all(listeners.filter((l) => l.event === "click").map((l) => l.fn({target})))};
}
// A node inside a button: closest() walks up to the button when it matches.
function node(button, inside = false) {
  const self = {closest: (selector) => (selector === "[data-copy-text]" && button.dataset.copyText !== undefined ? button : null)};
  return inside ? {closest: self.closest} : Object.assign(button, self);
}
const root = fakeRoot();
const written = [];
const failed = [];
wireCopyText(root, async (text) => { written.push(text); }, (error) => failed.push(error));
wireCopyText(root, async (text) => { written.push(text); }, (error) => failed.push(error));
check("a second wiring adds no second listener", root.listeners.length === 1, String(root.listeners.length));
const codeButton = node({dataset: {copyText: "2QLQV97F"}, textContent: "Copy"});
await root.click(codeButton);
check("the click copies the button's value", written.length === 1 && written[0] === "2QLQV97F", JSON.stringify(written));
check("the click says Copied", codeButton.textContent === "Copied", codeButton.textContent);
const later = {dataset: {copyText: "LATER"}, textContent: "Copy"};
await root.click(node(later, true));
check("a button drawn after the wiring copies, from a click on its inside", written.at(-1) === "LATER" && later.textContent === "Copied", JSON.stringify(written));
await root.click({closest: () => null});
await root.click(null);
check("a click elsewhere copies nothing", written.length === 2, JSON.stringify(written));

const deniedRoot = fakeRoot();
const denied = node({dataset: {copyText: "X"}, textContent: "Copy"});
wireCopyText(deniedRoot, async () => { throw new Error("denied"); }, (error) => failed.push(error));
await deniedRoot.click(denied);
check("a refused clipboard is reported, not hidden", failed.length === 1 && denied.textContent === "Copy", String(failed.length));

if (failures > 0) {
  console.error(`\n${failures} of ${checks} copy checks FAILED`);
  process.exit(1);
}
console.log(`copy_check: ${checks} checks passed`);
