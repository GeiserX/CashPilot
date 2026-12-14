// Runs the real app/static/js/app.js in a node vm and calls its render functions,
// for tests/test_referral_render_matrix.py. Everything a call draws is recorded:
// its return value, every innerHTML it sets and every insertAdjacentHTML.
//
//   node --import scripts/i18n_stub.mjs tests/render_matrix_harness.cjs <app.js> <cases.json> <out.json>
//
// cases.json: {"api": {"/path": answer, ...}, "cases": [{"name", "call", "args", "api"?}]}; a
// case's own "api" answers win over the shared ones for that call.
// Writes {"<name>": {"html"} | {"error"}} to out.json, or {"error": "..."} when app.js cannot load.
// A file, not stdout: a large stdout write to a pipe can be cut short.
"use strict";
const fs = require("fs");
const vm = require("vm");

const [appPath, casesPath, outPath] = process.argv.slice(2);
const input = JSON.parse(fs.readFileSync(casesPath, "utf8"));
const EXPORTS = [
  "renderServiceSetupForm", "renderCatalogCard", "renderServiceDetail", "loadDailyRewardCard",
  "renderServiceRow", "openClaimModal", "_showDeviceLink", "obligationRow", "claimRow",
  "loadCollectorAlerts", "renderAttention", "signupLink", "accountLink",
];
let src = fs.readFileSync(appPath, "utf8");
const marker = "'use strict';";
if (!src.includes(marker)) throw new Error("app.js has no 'use strict'; marker");
// Function declarations are hoisted, so this runs before the rest of the IIFE.
src = src.replace(marker, `${marker}\n  globalThis.__cp = { ${EXPORTS.map((n) => `${n}: typeof ${n} === 'function' ? ${n} : undefined`).join(", ")} };`);

let written = [];
function any(name) {
  const f = function () {};
  return new Proxy(f, {
    get(_, key) {
      if (key === Symbol.toPrimitive) return () => "";
      if (key === "then") return undefined;
      if (key === Symbol.iterator) return function* () {};
      if (key === "length") return 0;
      return any(`${name}.${String(key)}`);
    },
    set: () => true,
    apply: () => any(`${name}()`),
    construct: () => any(`new ${name}`),
  });
}
const elements = new Map();
function element(id) {
  const node = {
    id, style: {}, dataset: {}, _html: "", textContent: "", title: "", value: "", parentElement: null,
    classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
    set innerHTML(html) { this._html = String(html); written.push(this._html); },
    get innerHTML() { return this._html; },
    insertAdjacentHTML(_, html) { written.push(String(html)); },
    setAttribute() {}, getAttribute: () => null, removeAttribute() {}, addEventListener() {}, remove() {},
    querySelector: () => null, querySelectorAll: () => [], closest: () => null, contains: () => false, appendChild() {}, focus() {},
  };
  return node;
}
const documentStub = new Proxy({
  getElementById(id) {
    if (!elements.has(id)) elements.set(id, element(id));
    return elements.get(id);
  },
  querySelector: () => null,
  querySelectorAll: () => [],
  createElement: () => element(""),
}, { get: (target, key) => (key in target ? target[key] : any(`document.${String(key)}`)) });

let answers = input.api || {};
async function fakeFetch(url) {
  const path = String(url).replace(/^https?:\/\/[^/]+/, "").split("?")[0];
  const key = Object.keys(answers).find((k) => k === path || k === String(url));
  const body = key === undefined ? {} : answers[key];
  return {
    ok: true, status: 200, headers: { get: () => "application/json" },
    json: async () => JSON.parse(JSON.stringify(body)), text: async () => JSON.stringify(body),
  };
}

const ctx = {
  t: globalThis.t, tn: globalThis.tn, CPI18N: globalThis.CPI18N, console: { log() {}, warn() {}, error() {}, info() {}, debug() {} },
  setTimeout: (fn) => 0, clearTimeout() {}, setInterval: () => 0, clearInterval() {}, queueMicrotask,
  URL, URLSearchParams, Intl, Date, Math, JSON, Promise, Map, Set, WeakMap, Array, Object, String, Number, Boolean,
  RegExp, Error, TypeError, Symbol, encodeURIComponent, decodeURIComponent, structuredClone, parseFloat, parseInt, isNaN, isFinite,
  document: documentStub, fetch: fakeFetch, CSS: { escape: (s) => String(s) },
};
ctx.window = ctx;
ctx._userRole = "owner"; // The owner sees every link, including the device links.
ctx.globalThis = ctx;
for (const key of ["localStorage", "sessionStorage", "navigator", "location", "history", "Chart", "matchMedia",
  "requestAnimationFrame", "getComputedStyle", "CustomEvent", "Event", "MutationObserver", "IntersectionObserver",
  "ResizeObserver", "HTMLElement", "Node", "addEventListener", "removeEventListener", "dispatchEvent", "performance",
  "crypto", "alert", "confirm", "prompt", "open", "screen", "scrollTo", "AbortController"]) ctx[key] = any(key);
vm.createContext(ctx);
try {
  vm.runInContext(src, ctx, { filename: "app.js" });
} catch (err) {
  fs.writeFileSync(outPath, JSON.stringify({ error: `app.js did not load: ${err && err.stack}` }));
  process.exit(0);
}

(async () => {
  const out = {};
  for (const c of input.cases) {
    const fn = ctx.__cp[c.call];
    if (typeof fn !== "function") { out[c.name] = { error: `${c.call} is not in app.js` }; continue; }
    written = [];
    answers = { ...(input.api || {}), ...(c.api || {}) };
    let args = c.args;
    // A row element for _showDeviceLink to write after.
    if (c.call === "_showDeviceLink") args = [args[0], { parentElement: element("row") }, args[2]];
    try {
      const value = await fn(...args);
      out[c.name] = { html: [typeof value === "string" ? value : "", ...written].join("\n") };
    } catch (err) {
      out[c.name] = { error: String(err && err.stack || err) };
    }
  }
  fs.writeFileSync(outPath, JSON.stringify(out));
})();
