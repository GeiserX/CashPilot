// Run it with: node scripts/run_dom_checks.mjs not_ready
//
// THE RULE: a read that is not ready says so where its answer would stand. No page takes
// it for an empty answer, and no page stays on "loading". The real app in Chromium, built
// with every command ready; each case takes some of them away.
// The start of the window is here too: what it shows while Rust still moves the data of
// an earlier version, after Rust refused to start, and with a note from the start.
import assert from "node:assert/strict";
import { bundle, checkPages, openPage } from "./app_page.mjs";
import { TABLE } from "./fake_tauri.mjs";

const TEXT = "Not available in this version yet. Nothing was changed.";

/** The app's script without these commands in its list of ready ones. */
function without(names) {
  const [list] = bundle.match(/new Set\(\[[^\]]*"get_app_state"[^\]]*\]\)/);
  const shorter = names.reduce((text, name) => {
    const quoted = `"${TABLE.get(name).rust}"`;
    assert.ok(text.includes(quoted), `${name} is in the list`);
    return text.replace(new RegExp(`${quoted},?`), "");
  }, list);
  return bundle.replace(list, () => shorter);
}

function scenario({ clicks = [], place = "[data-not-ready]", waitMs = 0, starts = [], setupAsked = false, late = false }) {
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead", sessionConsent: {} },
    runtime: { available: true, kind: "docker", reason: "running", nativeAvailable: false, nativeServices: null, message: "" },
    services: [{ slug: "honeygain", name: "Honeygain", category: "bandwidth", status: "active", website: "https://honeygain.example", description: "", shortDescription: "",
      docker: { image: "example/honeygain:1", env: [], volumes: [], ports: [] }, requirements: {}, manualOnly: false }],
    deployments: [{ slug: "honeygain", containerId: "honeygain0123", name: "cashpilot-honeygain", image: "example/honeygain:1", status: "running", runtime: "docker", cpuPercent: 0, memoryMb: 0, instances: 1 }],
    earnings: [], notifications: [], guides: [], currencies: ["USD"], outdatedServices: [], workerTargets: [],
  };
  const answers = {
    GetAppState: () => structuredClone(state),
    HostCheck: () => ({ facts: {}, runtime: state.runtime, runtimeNotice: null, steps: null, setupFinished: false }),
    ContainerCLI: () => "docker",
    PlanServiceRemoval: () => { throw Error("the runtime does not answer"); },
    ListPayouts: () => [],
    GetCredentials: () => ({ values: {}, savedSecrets: {} }),
  };
  const sent = [];
  let asked = 0;
  window.answers = new Proxy({}, { get: (_, name) => async (...args) => {
    sent.push(name);
    return answers[name]?.(...args) ?? null;
  } });
  window.onQuestion = () => { asked++; return false; };
  window.start = () => starts.length > 1 ? starts.shift() : starts[0];
  // The start takes longer than the wait, and the first read after that hangs.
  let endLate;
  if (late) {
    const done = (detail) => ({ state: "done", reason: "ok", detail });
    let reads = 0;
    window.start = () => {
      if (!document.querySelector('[data-boot="failed"]')) return reads ? done("the newer read") : { state: "pending", reason: "in_progress", detail: "" };
      return reads++ ? done("the newer read") : new Promise((resolve) => { endLate = () => resolve(done("the older read")); });
    };
  }
  window.setupAsked = () => { const answer = setupAsked; setupAsked = false; return answer; };
  const q = (selector) => document.querySelector(selector);
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const seen = [];
  new MutationObserver(() => {
    const page = q("[data-boot]")?.dataset.boot;
    if (page && seen.at(-1) !== page) seen.push(page);
  }).observe(document, { childList: true, subtree: true });
  async function find(selector) {
    for (let i = 0; i < 500 && !q(selector); i++) await wait(10);
    if (!q(selector)) throw Error(`no ${selector}: ${q("#app").textContent.replace(/\s+/g, " ").slice(0, 300)}`);
    return q(selector);
  }
  (async () => {
    if (late) {
      for (let i = 0; i < 800 && !endLate; i++) await wait(100);
      q("[data-boot-retry]").click();
      await find(".start-note");
      endLate();
    }
    for (const selector of clicks) (await find(selector)).click();
    await find(place);
    await wait(300 + waitMs);
    return {
      text: q(place).textContent.replace(/\s+/g, " ").trim(),
      page: q("main").textContent.replace(/\s+/g, " ").trim(),
      numbers: document.querySelectorAll("main .stat-value, main table").length,
      retry: Boolean(q("[data-boot-retry]")),
      view: q(".topnav .active")?.dataset.view ?? null,
      toasts: document.querySelectorAll("#toast-stack > *").length,
      asked, sent, seen,
    };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); });
}
const run = (options, names = []) => openPage(scenario, options, { script: without(names) });

// A page whose first read is not ready: its title and the reason, nothing else.
const pages = { fleet: "GetFleetState", activity: "GetActivity", settings: "GetSettingsState" };
await checkPages("not ready DOM, the page", pages, async (view, name) => {
  const { text, page, numbers, view: active, sent, error } = await run({ clicks: [`[data-view="${view}"]`] }, [name]);
  assert.deepEqual({ text, numbers, active, error }, { text: TEXT, numbers: 0, active: view, error: undefined });
  assert.ok(page.endsWith(TEXT), page);
  assert.ok(!sent.includes(name), "nothing was sent");
});

// A part of a page.
const setUp = ['[data-view="catalog"]', '[data-service="honeygain"]'];
const parts = {
  "resource use": [["GetUsage"], { place: "#usage-panel [data-not-ready]" }],
  "the Secure VM": [["SecureVMStatus"], { clicks: ['[data-view="security"]'], place: "#securevm-slot [data-not-ready]", waitMs: 10_000 }],
  "cash-outs": [["ListPayouts"], { clicks: setUp, place: "[data-payouts-slug] .tip" }],
  "the check before a deploy": [["PreflightService"], { clicks: setUp, place: "[data-preflight-slug] [data-not-ready]" }],
};
await checkPages("not ready DOM, a part", parts, async (_, [names, options]) => {
  const { text, toasts, error } = await run(options, names);
  assert.deepEqual({ text, toasts, error }, { text: TEXT, toasts: 0, error: undefined });
});

// Without the plan nobody can say what a removal keeps, so there is no question to answer.
const remove = { clicks: ['[data-row-action="remove"][data-slug="honeygain"]'], place: "#service-output:not(:empty)" };
await checkPages("not ready DOM, a removal", { "the plan": "PlanServiceRemoval", "the command line": "ContainerCLI" }, async (_, name) => {
  const { text, asked, sent, error } = await run(remove, [name]);
  assert.deepEqual({ text, asked, error }, { text: `Error: ${TEXT}`, asked: 0, error: undefined });
  assert.ok(!sent.includes("RemoveServiceReport"));
});

const pending = { state: "pending", reason: "in_progress", detail: "Checking" };
const dashboard = '.topnav [data-view="dashboard"]';
const starts = {
  "waits, then opens with the note": [{ starts: [pending, pending, { state: "done", reason: "ok", detail: "kept 2 rows <as they are>" }], clicks: [dashboard], place: ".start-note" },
    { text: "kept 2 rows <as they are>", seen: ["starting"], retry: false, view: "dashboard", read: true }],
  "a read that ends after Try again": [{ late: true, place: ".start-note" },
    { text: "the newer read", seen: ["starting", "failed"], retry: false, view: "dashboard", read: true }],
  "refused": [{ starts: [{ state: "refused", reason: "lock_timeout", detail: "another program holds <the folder>" }], place: '[data-boot="failed"]' },
    { text: "CashPilotClub failed to startCashPilotClub cannot start until this is solved. Close it, solve the problem below, then open it again.lock_timeout: another program holds <the folder>",
      seen: ["failed"], retry: false, view: null, read: false }],
  "asked to go on with the setup": [{ setupAsked: true, place: '.topnav [data-view="runtime"].active, .topbar-runtime.active' }, { text: "Runtime ready", seen: [], retry: false, view: null, read: true }],
};
await checkPages("start DOM", starts, async (_, [options, wanted]) => {
  const { text, seen, retry, view, sent, error } = await run(options);
  assert.deepEqual({ text, seen, retry, view, read: sent?.includes("GetAppState"), error }, { ...wanted, error: undefined });
});
