#!/usr/bin/env node
// THE RULE: a saved key never reaches a module that draws. The real Fleet and Settings
// pages run here on answers that carry a marker where a key could be, and every value
// given to a function in src/render is searched for it.
//
//   node scripts/marker_check.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { build } from "vite";
import { ALL_READY, fakeTauri } from "./fake_tauri.mjs";

const MARKER = "example-marker-value";
const RENDER = new URL("../src/render/", import.meta.url).pathname;
const ENTRY = "\0marker-entry";
const SPY = "\0spy:";

// Every import of a drawing module from outside src/render goes through a copy that
// reports its arguments. no_secrets.ts is the guard: it alone may see the marker.
const spies = {
  name: "spies",
  enforce: "pre",
  async resolveId(id, importer) {
    if (id === "marker-entry") return ENTRY;
    if (id.startsWith("/src/")) return new URL(`..${id}`, import.meta.url).pathname;
    if (!importer || importer.startsWith(SPY) || importer.startsWith(RENDER)) return null;
    const found = await this.resolve(id, importer, { skipSelf: true });
    if (!found?.id.startsWith(RENDER) || found.id.endsWith("/no_secrets.ts")) return found;
    return SPY + found.id.slice(RENDER.length, -".ts".length);
  },
  load(id) {
    if (id === ENTRY) {
      return `export { renderFleet } from "/src/screens/fleet.ts";
        export { renderSettings } from "/src/screens/settings.ts";
        export { setActiveView, setState } from "/src/app/store.ts";
        export { setAppHooks } from "/src/app/hooks.ts";`;
    }
    if (!id.startsWith(SPY)) return null;
    const name = id.slice(SPY.length);
    const source = readFileSync(`${RENDER}${name}.ts`, "utf8");
    const functions = [...source.matchAll(/^export (?:async )?function (\w+)/gm)].map((m) => m[1]);
    const path = JSON.stringify(`${RENDER}${name}.ts`);
    return `import * as real from ${path};\nexport * from ${path};\n${functions.map((fn) =>
      `export const ${fn} = (...args) => { globalThis.drawn("${name}.${fn}", args); return real.${fn}(...args); };`).join("\n")}`;
  },
};
const { output: [entry] } = await build({
  logLevel: "error",
  define: ALL_READY,
  plugins: [spies],
  build: { ssr: true, write: false, rollupOptions: { input: "marker-entry" } },
});

let toasts = "";
const element = () => ({
  style: {}, dataset: {}, classList: { toggle() {}, add() {}, remove() {} }, addEventListener() {}, remove() {},
  querySelector: () => null, querySelectorAll: () => [],
  appendChild(child) { toasts += child.innerHTML ?? ""; },
});
const page = { ...element(), innerHTML: "" };
globalThis.document = {
  body: element(), createElement: element, addEventListener() {},
  querySelector: (selector) => (selector === "#app" ? page : null),
  querySelectorAll: () => [],
};
const given = {};
const answers = {
  GetFleetState: async () => given.fleet,
  GetSettingsState: async () => given.settings,
  GetProxiesState: async () => null,
  BackgroundHelperStatus: async () => ({ installed: false, running: false }),
  UnfinishedRestores: async () => [],
  GetModeState: async () => null,
  GetImageUpdates: async () => { throw "not part of this check"; },
};
globalThis.window = { addEventListener() {}, setInterval: () => 0, clearInterval() {}, scrollTo() {}, __TAURI_INTERNALS__: fakeTauri(answers) };
globalThis.setTimeout = () => 0; // a toast stays
let drawn = [];
globalThis.drawn = (name, args) => drawn.push([name, JSON.stringify(args)]);

const app = await import(`data:text/javascript;base64,${Buffer.from(entry.code).toString("base64")}`);
const state = {
  config: { mode: "lead", firstRunComplete: true }, services: [], deployments: [], notifications: [], guides: [],
  runtime: { available: true, reason: "running", nativeAvailable: false, nativeServices: [], message: "" },
};
app.setState(state);
app.setAppHooks({ refreshRuntimeSnapshot: async () => {} });

/** Draws one page and returns the drawing functions it called. The marker is in none. */
async function draw(view, show, what) {
  drawn = [];
  toasts = page.innerHTML = "";
  app.setActiveView(view);
  await show(state);
  for (const [name, args] of drawn) assert.ok(!args.includes(MARKER), `${what} reached ${name}`);
  assert.ok(!(page.innerHTML + toasts).includes(MARKER), `${what} is on the page`);
  return drawn.map(([name]) => name);
}

const snippet = (key) => `CASHPILOT_UI_URL=http://192.168.1.10:8085\nCASHPILOT_API_KEY=${key}`;
const fleet = {
  workers: 0, mobiles: 0, online: 0, services: 0, devices: [], apiKeySaved: true, apiListening: true,
  uiUrl: "http://192.168.1.10:8085", localApiUrl: "http://127.0.0.1:8085", reach: { open: true, listen: "0.0.0.0" },
  workerSnippet: snippet("••••"), mobileSnippet: snippet("••••"),
};
const row = { key: "CASHPILOT_API_KEY", label: "Fleet key", description: "", secret: true, readOnly: true, saved: true, value: "" };
const settings = { environment: [row], collectors: [] };

// Without the marker both pages draw, so the search looks at the modules it names.
given.fleet = fleet;
const fleetDraws = await draw("fleet", app.renderFleet, "nothing");
for (const name of ["fleet_reach.renderFleetConnect", "fleet_snippets.renderFleetSnippets"]) assert.ok(fleetDraws.includes(name), `Fleet calls ${name}`);
assert.ok(page.innerHTML.includes("CASHPILOT_API_KEY=••••"), "Fleet shows the masked snippet");
given.settings = settings;
assert.ok((await draw("settings", app.renderSettings, "nothing")).includes("settings.renderEnvSetting"), "Settings calls settings.renderEnvSetting");
assert.ok(page.innerHTML.includes("data-secret-copy"), "Settings offers to copy the saved key");

for (const [what, extra] of Object.entries({
  "a fleet key": { apiKey: MARKER }, "a worker snippet's key": { workerSnippet: snippet(MARKER) }, "a mobile snippet's key": { mobileSnippet: snippet(MARKER) },
})) {
  given.fleet = { ...fleet, ...extra };
  await draw("fleet", app.renderFleet, what);
  assert.ok(page.innerHTML.includes("saved key"), `${what}: the page says why it stays closed`);
}
given.settings = { ...settings, environment: [{ ...row, value: MARKER }] };
await draw("settings", app.renderSettings, "a secret setting");
assert.ok(page.innerHTML.includes("saved key"), "a secret setting: the page says why it stays closed");
console.log("marker_check: passed");
