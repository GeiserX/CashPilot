#!/usr/bin/env node
// The currency box in the top bar, built as the app is built: while its command is not
// ready, a change sends nothing, shows the error and puts the old currency back.
//
//   node scripts/currency_check.mjs
import assert from "node:assert/strict";
import { setImmediate } from "node:timers/promises";
import { build } from "vite";

const { output: [entry] } = await build({ logLevel: "error", build: { ssr: "src/app/shell.ts", write: false } });
const element = () => ({ style: {}, setAttribute() {}, after() {}, appended: [], appendChild(child) { this.appended.push(child); }, remove() {} });
globalThis.document = { body: element(), querySelector: () => null, querySelectorAll: () => [], addEventListener() {}, createElement: element };
globalThis.setTimeout = () => 0; // a toast stays
const sent = [];
globalThis.window = { __TAURI_INTERNALS__: { invoke: async (command) => { sent.push(command); } } };
const { wireShellNav } = await import(`data:text/javascript;base64,${Buffer.from(entry.code).toString("base64")}`);

const box = { value: "USD", addEventListener(_, listener) { this.change = listener; } };
wireShellNav({ querySelectorAll: () => [], querySelector: (selector) => (selector === "#currency-select" ? box : null) });
box.value = "EUR";
box.change({ target: box });
await setImmediate();
await setImmediate();
const shown = document.body.appended.flatMap((stack) => stack.appended.map((toast) => toast.innerHTML)).join();
assert.deepEqual({ sent, box: box.value }, { sent: [], box: "USD" });
assert.match(shown, /Not available in this version yet/);
console.log("currency_check: passed");
