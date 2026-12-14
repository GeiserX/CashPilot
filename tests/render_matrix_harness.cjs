// Runs the real app/static/js/app.js in a node vm and calls its render functions,
// for tests/test_referral_render_matrix.py. Everything a call draws is recorded:
// its return value, every innerHTML it sets and every insertAdjacentHTML.
//
//   node --import scripts/i18n_stub.mjs tests/render_matrix_harness.cjs <app.js> <cases.json> <out.json>
//
// cases.json: {"api": {"/path": answer, ...}, "cases": [{"name", "call", "args", "api"?}]}; a
// case's own "api" answers win over the shared ones for that call.
//
// A case with "steps" instead of "call" is a live page: its steps run in order
// on one page that keeps what each drew, as a browser does between a deploy
// and the next read. A step is {"call", "args", "api"?, "into"?} ("into": an
// element id the call's returned HTML is written to) or {"together": [step,
// ...]}, started at once and awaited together. An answer {"__delay": ms,
// "__body": x} arrives ms later, so an older read can land after a newer one.
// The case's html is the whole page after the last step.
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
  "loadMoneyWaiting", "loadDailyRewards", "loadServicesTable", "refreshAccountLinks", "dropUsedSignups", "_applyDeployAnswer",
  "accountDisabledItem", "loadCatalog", "filterCatalog", "openServiceDetail", "refreshOpenServiceDetail",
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
// The page: every element's HTML and what was inserted after it, in the order
// first drawn. querySelectorAll('[data-signup]') and ('[data-signup="x"]')
// find the drawn elements, and remove() cuts each from the page's HTML.
function pageHtml() {
  return [...elements.values()].map((el) => [el._html, ...el._after].join("\n")).join("\n");
}
const VOID = new Set(["input", "img", "br", "hr", "meta", "link", "source", "wbr"]);
function cutElement(html, start) {
  const tag = /^<([a-zA-Z0-9-]+)/.exec(html.slice(start))[1].toLowerCase();
  const open = html.indexOf(">", start) + 1;
  if (VOID.has(tag)) return html.slice(0, start) + html.slice(open);
  const re = new RegExp(`<(/?)${tag}\\b[^>]*>`, "gi");
  re.lastIndex = open;
  let depth = 1, m;
  while ((m = re.exec(html))) {
    depth += m[1] ? -1 : 1;
    if (!depth) return html.slice(0, start) + html.slice(m.index + m[0].length);
  }
  return html.slice(0, start);
}
function signupNodes(slug) {
  const found = [];
  const attr = /<[a-zA-Z][^>]*\bdata-signup="([^"]*)"[^>]*>/g;
  for (const el of elements.values()) {
    for (const part of ["_html", ..._after(el)]) {
      for (const m of String(part === "_html" ? el._html : el._after[part]).matchAll(attr)) {
        if (slug === undefined || m[1] === slug) found.push({ el, part, at: m[0], slug: m[1] });
      }
    }
  }
  return found.map(({ el, part, at, slug: s }) => ({
    dataset: { signup: s },
    remove() {
      const text = part === "_html" ? el._html : el._after[part];
      const start = text.indexOf(at);
      if (start < 0) return;
      const cut = cutElement(text, start);
      if (part === "_html") el._html = cut; else el._after[part] = cut;
    },
  }));
}
function _after(el) { return el._after.map((_, i) => i); }
function querySelectorAll(selector) {
  const m = /^\[data-signup(?:="([^"]*)")?\]$/.exec(String(selector));
  return m ? signupNodes(m[1]) : [];
}
function element(id) {
  const classes = new Set();
  const node = {
    id, style: {}, dataset: {}, _html: "", _after: [], textContent: "", title: "", value: "", parentElement: null,
    classList: {
      add(...c) { c.forEach(x => classes.add(x)); },
      remove(...c) { c.forEach(x => classes.delete(x)); },
      toggle(c) { if (classes.has(c)) classes.delete(c); else classes.add(c); },
      contains: c => classes.has(c),
    },
    set innerHTML(html) { this._html = String(html); written.push(this._html); },
    get innerHTML() { return this._html; },
    insertAdjacentHTML(_, html) { this._after.push(String(html)); written.push(String(html)); },
    setAttribute() {}, getAttribute: () => null, removeAttribute() {}, addEventListener() {}, remove() {},
    querySelector(sel) {
      if (id === "service-detail-modal" && sel === ".sd-links") {
        const key = "service-detail-modal::.sd-links";
        if (!elements.has(key)) elements.set(key, element(key));
        return elements.get(key);
      }
      return null;
    },
    querySelectorAll: () => [], closest: () => null, contains: () => false, appendChild() {}, focus() {},
  };
  return node;
}
const documentStub = new Proxy({
  getElementById(id) {
    if (!elements.has(id)) elements.set(id, element(id));
    return elements.get(id);
  },
  querySelector: () => null,
  querySelectorAll,
  createElement: () => element(""),
}, { get: (target, key) => (key in target ? target[key] : any(`document.${String(key)}`)) });

const realTimeout = setTimeout;
const { AsyncLocalStorage } = require("async_hooks");
const stepAnswers = new AsyncLocalStorage();
let answers = input.api || {};
async function fakeFetch(url) {
  const path = String(url).replace(/^https?:\/\/[^/]+/, "").split("?")[0];
  const known = stepAnswers.getStore() || answers;
  const key = Object.keys(known).find((k) => k === path || k === String(url));
  let body = key === undefined ? {} : known[key];
  if (body && typeof body === "object" && "__delay" in body) {
    await new Promise((done) => realTimeout(done, body.__delay));
    body = body.__body;
  }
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

// Each call of a step reads its own answers: a step started earlier keeps
// the answers it began with, as a request already sent does.
async function runStep(step) {
  if (step.together) return Promise.all(step.together.map(runStep));
  const fn = ctx.__cp[step.call];
  if (typeof fn !== "function") throw new Error(`${step.call} is not in app.js`);
  const mine = { ...(input.api || {}), ...(step.api || {}) };
  let args = step.args || [];
  if (step.call === "_applyDeployAnswer") args = [args[0], { parentElement: document_el("deploy-row") }, ...args.slice(1)];
  const value = await stepAnswers.run(mine, () => fn(...args));
  if (step.into) ctx.document.getElementById(step.into).innerHTML = typeof value === "string" ? value : "";
}
function document_el(id) { return ctx.document.getElementById(id); }

(async () => {
  const out = {};
  for (const c of input.cases) {
    if (c.steps) {
      elements.clear();
      try {
        for (const step of c.steps) await runStep(step);
        out[c.name] = { html: pageHtml() };
      } catch (err) {
        out[c.name] = { error: String(err && err.stack || err) };
      }
      continue;
    }
    const fn = ctx.__cp[c.call];
    if (typeof fn !== "function") { out[c.name] = { error: `${c.call} is not in app.js` }; continue; }
    written = [];
    answers = { ...(input.api || {}), ...(c.api || {}) };
    let args = c.args;
    // A row element for _showDeviceLink to write after.
    if (c.call === "_showDeviceLink") args = [args[0], { parentElement: element("row") }, args[2]];
    try {
      const value = await fn(...args);
      // An attention item is an object: its buttons are its HTML.
      const html = typeof value === "string" ? value : (value && typeof value.actions === "string" ? value.actions : "");
      out[c.name] = { html: [html, ...written].join("\n") };
    } catch (err) {
      out[c.name] = { error: String(err && err.stack || err) };
    }
  }
  fs.writeFileSync(outPath, JSON.stringify(out));
})();
