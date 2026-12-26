// Run it with: node scripts/run_dom_checks.mjs not_ready
//
// THE RULE: a read that is not ready says so where its answer would stand. No page takes
// it for an empty answer, and no page stays on "loading". The real app in Chromium, built
// with every command ready; each case takes some of them away.
// The start of the window is here too: what it shows while Rust still moves the data of
// an earlier version, after Rust refused to start, and with a note from the start.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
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

function scenario({ clicks = [], place = "[data-not-ready]", waitMs = 0, starts = [], setupAsked = false, late = false, hangs = null, fixed = {}, firstRun = false, noteFails = 0 }) {
  const state = {
    config: { firstRunComplete: !firstRun, displayCurrency: "USD", mode: "lead", sessionConsent: {} },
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
    ...Object.fromEntries(Object.entries(fixed).map(([name, value]) => [name, () => structuredClone(value)])),
  };
  const sent = [];
  // Whether the note was on the screen, each time that the page said so.
  const noted = [];
  window.noteShown = () => {
    noted.push(Boolean(document.querySelector(".start-note")?.textContent));
    if (noted.length <= noteFails) throw Error("the disk is full");
  };
  let asked = 0;
  window.answers = new Proxy({}, { get: (_, name) => async (...args) => {
    sent.push(name);
    if (name === hangs && sent.filter((one) => one === name).length === 1) await new Promise(() => {});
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
    if (hangs) {
      for (let i = 0; i < 800 && !q("[data-boot-retry]"); i++) await wait(100);
      q("[data-boot-retry]").click();
    }
    for (const step of clicks) {
      if (typeof step === "string") (await find(step)).click();
      else (await find(step[0])).value = step[1];
    }
    await find(place);
    await wait(300 + waitMs);
    return {
      heading: document.activeElement?.tagName === "H1" ? document.activeElement.textContent : document.activeElement?.tagName,
      role: q(place).closest('[role="status"], [role="alert"]')?.role ?? q(place).querySelector('[role="status"], [role="alert"]')?.role ?? null,
      direction: getComputedStyle(q(place)).direction,
      text: q(place).textContent.replace(/\s+/g, " ").trim(),
      page: q("main").textContent.replace(/\s+/g, " ").trim(),
      numbers: document.querySelectorAll("main .stat-value, main table").length,
      retry: Boolean(q("[data-boot-retry]")),
      view: q(".topnav .active")?.dataset.view ?? null,
      toasts: document.querySelectorAll("#toast-stack > *").length,
      asked, sent, seen, noted,
    };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); });
}
const run = (options, names = []) => openPage(scenario, options, { script: without(names) });

// A page whose first read is not ready: its title and the reason, nothing else.
const pages = { fleet: "GetFleetState", activity: "GetActivity", settings: "GetSettingsState" };
const headings = { fleet: "Fleet", activity: "Activity", settings: "Settings" };
await checkPages("not ready DOM, the page", pages, async (view, name) => {
  const { text, page, numbers, view: active, sent, error, heading, role } = await run({ clicks: [`[data-view="${view}"]`] }, [name]);
  assert.deepEqual({ text, numbers, active, error, heading, role }, { text: TEXT, numbers: 0, active: view, error: undefined, heading: headings[view], role: "status" });
  assert.ok(page.endsWith(TEXT), page);
  assert.ok(!sent.includes(name), "nothing was sent");
});

// A part of a page.
const setUp = ['[data-view="catalog"]', '[data-service="honeygain"]'];
const closedCard = { clicks: setUp, place: "[data-form-slug]:not(:has([data-wizard-action], [data-wizard-env])) [data-not-ready]" };
const parts = {
  "a setup that cannot save a login": [["SaveCredentials"], closedCard],
  "a setup that cannot deploy": [["DeployService"], closedCard],
  "resource use": [["GetUsage"], { place: "#usage-panel [data-not-ready]" }],
  "the Secure VM": [["SecureVMStatus"], { clicks: ['[data-view="security"]'], place: "#securevm-slot [data-not-ready]", waitMs: 10_000 }],
  "cash-outs": [["ListPayouts"], { clicks: setUp, place: "[data-payouts-slug] .tip" }],
  "the check before a deploy": [["PreflightService"], { clicks: setUp, place: "[data-preflight-slug] [data-not-ready]" }],
  "the mode": [["GetModeState"], { clicks: ['[data-view="settings"]'], place: "#mode-card-slot [data-not-ready]", fixed: { GetSettingsState: { environment: [], collectors: [] } } }],
  "the updates of app images": [["GetImageUpdates"], { clicks: ['[data-view="settings"]'], place: "#image-updates-slot [data-not-ready]", fixed: { GetSettingsState: { environment: [], collectors: [] } } }],
  "custom services": [["ListCustomServices"], { clicks: ['[data-view="catalog"]'], place: "main:not(:has([data-custom-new])) .custom-services [data-not-ready]" }],
  "the import": [["PreviewImport"], { clicks: ['[data-view="settings"]', '[data-view="import"]'], place: "main:not(:has(#import-input)) [data-not-ready]", fixed: { GetSettingsState: { environment: [], collectors: [] } } }],
  "the income for taxes": [["ExportIncomeCSV"], { place: ".income-export:not(:has(form, input, select)) [data-not-ready]" }],
  "restores that did not finish": [["UnfinishedRestores"], { clicks: ['[data-view="settings"]'], place: "#restore-card [data-not-ready]", fixed: { GetSettingsState: { environment: [], collectors: [] } } }],
};
await checkPages("not ready DOM, a part", parts, async (_, [names, options]) => {
  const { text, toasts, error, role } = await run(options, names);
  assert.deepEqual({ text, toasts, error, role }, { text: TEXT, toasts: 0, error: undefined, role: "status" });
});

// Refresh says whether it asked for new values or only read the stored ones again.
const refreshes = {
  "only stored values": [["RefreshDeployments"], "The page was drawn again from the stored values. No new balance was read."],
  "new values": [[], "Dashboard refreshed."],
};
await checkPages("not ready DOM, Refresh", refreshes, async (_, [names, said]) => {
  const { text, error } = await run({ clicks: ["#refresh"], place: "#toast-stack small", fixed: { RefreshDeployments: [] } }, names);
  assert.deepEqual({ text, error }, { text: said, error: undefined });
});

// Without the plan nobody can say what a removal keeps, so there is no question to answer.
const remove = { clicks: ['[data-row-action="remove"][data-slug="honeygain"]'], place: "#service-output:not(:empty)" };
const removals = { "the plan": "PlanServiceRemoval", "the command line": "ContainerCLI" };
await checkPages("not ready DOM, a removal", removals, async (_, name) => {
  const { text, asked, sent, error } = await run(remove, [name]);
  assert.deepEqual({ text, asked, error }, { text: `Error: ${TEXT}`, asked: 0, error: undefined });
  assert.ok(!sent.includes("RemoveServiceReport"));
});

// The same for a copy behind a proxy, whose question names the command line.
const copy = { slug: "earnapp", name: "EarnApp", status: "running", tunnelStatus: "running", exitIp: "", exitCountry: "", exitScore: null, stoppedByCap: false, tripped: false, reduced: [] };
const fleet = {
  GetFleetState: { workers: 0, mobiles: 0, online: 0, services: 0, uiUrl: "", localApiUrl: "", apiKeySaved: false, apiListening: true, workerSnippet: "", mobileSnippet: "",
    reach: { open: false, thisPcOnly: true, listen: "127.0.0.1:8090" }, thisLine: null, devices: [], workerCommands: null },
  GetProxiesState: { candidates: [], tunnelImage: "example/tunnel:1", tunnelImageError: "",
    proxies: [{ id: 1, name: "Rented", kind: "socks5", host: "proxy.example.net", port: 1080, exitNode: "", loginServer: "", rotating: false, secrets: {},
      cap: { enabled: false, capBytes: 0, thresholdPct: 90, resetDay: 0, usedBytes: 0, periodStart: "", cappedAt: "", capReason: "" },
      lastExitIp: "", lastCountry: "", lastCheckedAt: "", lastTest: null, lastExitScore: null, copies: [copy] }] },
};
// And a deploy after an import: the check before it must not be skipped without a word.
const imported = {
  PreviewImport: { source: "compose", sourceName: "Compose", notImported: [], notices: [],
    rows: [{ slug: "honeygain", name: "Honeygain", app: "Honeygain", selected: true, offInSource: false, state: "ready", reason: "", fields: [], existing: { configured: false, deployed: false } }] },
  ApplyImport: { saved: ["honeygain"], kept: {} },
};
const orWithout = {
  "remove a copy behind a proxy": ["ContainerCLI", "RemoveProxiedCopy",
    { clicks: ['[data-view="fleet"]', '[data-proxy-copy-remove="1"]'], place: "#toast-stack small", fixed: fleet }],
  "deploy an imported service": ["PreflightService", "DeployService",
    { clicks: ['[data-view="settings"]', '[data-view="import"]', ["#import-paste", "A=1"], "#import-preview-btn", "#import-apply-btn", '[data-import-deploy="honeygain"]'],
      place: '[data-import-deploy-panel="honeygain"] :not(:empty)', fixed: { ...imported, GetSettingsState: { environment: [], collectors: [] } } }],
};
await checkPages("not ready DOM, a step before a change", orWithout, async (_, [name, change, options]) => {
  const { text, asked, sent, error } = await run(options, [name]);
  assert.deepEqual({ told: text?.includes(TEXT), asked, error }, { told: true, asked: 0, error: undefined }, text);
  assert.ok(!sent.includes(change), "nothing was changed");
});

// A firewall rule that stayed: without the command there is no button, and the text says what
// to delete by hand.
const rule = { place: "[data-firewall-cleanup]", clicks: ['[data-view="settings"]'], fixed: { GetSettingsState: { environment: [], collectors: [] },
  GetModeState: { mode: "lead", name: "desk", pairing: null, hubOn: false, hubDevices: [], firewallCleanup: "The rule is still there." } } };
const rules = { "with the command": [[], true], "without it": [["RetryServerCommandsFirewallRemoval"], false] };
await checkPages("not ready DOM, a firewall rule that stayed", rules, async (_, [names, button]) => {
  const { text, page, error } = await run(rule, names);
  assert.deepEqual({ error, button: page.includes("Retry firewall removal"), byHand: text?.includes("delete it in Windows Defender Firewall") }, { error: undefined, button, byHand: !button }, text);
});

// THE LIST. Every place in the screens that tells a call that is not ready from an error is
// a case above: a page (renderPageError), a part (instanceof NotReady), and a step before a
// change (orWithout). The command is the last one that the code before the place names. A
// form that is not offered at all (lacks) names its command itself.
const source = new URL("../src/", import.meta.url);
const places = readdirSync(new URL("screens/", source)).filter((file) => file.endsWith(".ts")).flatMap((file) => {
  const code = readFileSync(new URL(`screens/${file}`, source), "utf8").replace(/^import [^;]*;/gm, "").replace(/\/\*.*?\*\/|(?<![:"])\/\/[^\n]*/gs, "");
  const forms = [...new Set([...code.matchAll(/\blacks\((\w+)\)/g)].map(([, name]) => `${file} lacks ${name}`))];
  return [...forms, ...code.matchAll(/\b(renderPageError\(|instanceof NotReady\b|orWithout\()/g)].map((found) => {
    if (typeof found === "string") return found;
    const { 1: how, index } = found;
    const named = [...code.slice(0, index).matchAll(/\b([A-Z]\w+)\b/g)].map(([, name]) => name).filter((name) => TABLE.has(name));
    return `${file} ${how.match(/\w+$|\w+(?=\()/)[0]} ${named.at(-1)}`;
  });
});
const page = { GetFleetState: "fleet", GetActivity: "activity", GetSettingsState: "settings" };
const part = { ExportIncomeCSV: "dashboard", ListCustomServices: "catalog", PreviewImport: "import", GetUsage: "dashboard", SecureVMStatus: "security", ListPayouts: "wizard", PreflightService: "wizard", SaveCredentials: "wizard", DeployService: "wizard", GetModeState: "settings", GetImageUpdates: "settings", UnfinishedRestores: "settings" };
const step = { PreflightService: "import", ContainerCLI: "fleet" };
assert.deepEqual(places.sort(), [
  ...Object.values(refreshes).flatMap(([names]) => names).map((name) => `dashboard.ts lacks ${name}`),
  // A button that is off: offered_dom_check.mjs finds these itself.
  "settings.ts lacks RetryServerCommandsFirewallRemoval", // rules
  "dashboard.ts lacks GetLogs", "settings.ts lacks RevokeSessionRisk", "wizard.ts lacks ExportCompose", "wizard.ts lacks AcceptSessionRisk",
  "dashboard.ts lacks RemoveServiceReport", // no Remove in the notice: discontinued_dom_check.mjs
  "catalog.ts lacks DeployService", // no Add in a row: catalog_dom_check.mjs
  "dashboard.ts lacks DeployService", // Redeploy is off: offered_dom_check.mjs
  ...Object.values(pages).map((name) => `${page[name]}.ts renderPageError ${name}`),
  ...Object.values(parts).map(([[name]]) => `${part[name]}.ts ${["ExportIncomeCSV", "ListCustomServices", "PreviewImport", "SaveCredentials", "DeployService"].includes(name) ? "lacks" : "NotReady"} ${name}`),
  ...Object.values(removals).map((name) => `dashboard.ts orWithout ${name}`),
  ...Object.values(orWithout).map(([name]) => `${step[name]}.ts orWithout ${name}`),
].sort(), "every place that knows of a call that is not ready is a case");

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
  "failed": [{ starts: [{ state: "failed", reason: "copy", detail: "the disk is full" }], place: '[data-boot="failed"]' },
    { text: "CashPilotClub failed to startCashPilotClub cannot start until this is solved. Close it, solve the problem below, then open it again.copy: the disk is full",
      seen: ["failed"], retry: false, view: null, read: false }],
  "asked to go on, and that read never ends": [{ setupAsked: true, hangs: "SetupResume", place: '.topbar-runtime.active' }, { text: "Runtime ready", seen: ["failed"], retry: false, view: null, read: true }],
  "asked to go on with the setup": [{ setupAsked: true, place: '.topnav [data-view="runtime"].active, .topbar-runtime.active' }, { text: "Runtime ready", seen: [], retry: false, view: null, read: true }],
};
await checkPages("start DOM", starts, async (_, [options, wanted]) => {
  const { text, seen, retry, view, sent, error } = await run(options);
  assert.deepEqual({ text, seen, retry, view, read: sent?.includes("GetAppState"), error }, { ...wanted, error: undefined });
});

// The page that replaced another one has the focus on its heading, and says its reason.
const headed = {
  "starting": [{ starts: [pending], place: '[data-boot="starting"]' }, { heading: "Starting CashPilotClub…", role: "status" }],
  "failed": [{ starts: [{ state: "refused", reason: "busy", detail: "" }], place: '[data-boot="failed"]' }, { heading: "CashPilotClub failed to start", role: "alert" }],
};
await checkPages("start DOM, the focus", headed, async (_, [options, wanted]) => {
  const { heading, role, error } = await run(options);
  assert.deepEqual({ heading, role, error }, { ...wanted, error: undefined });
});

// The note can be in the user's language or in English, whatever language the page has.
const notes = {
  "in Arabic": ["الربح في الخلفية مُعد لتشغيل نسخة أخرى من CashPilot", "rtl"],
  "in English": ["Background earning is set up to start another copy of CashPilot", "ltr"],
};
await checkPages("start DOM, the note", notes, async (_, [detail, wanted]) => {
  const { text, direction, error } = await run({ starts: [{ state: "done", reason: "ok", detail }], clicks: [dashboard], place: ".start-note" });
  assert.deepEqual({ text, direction, error }, { text: detail, direction: wanted, error: undefined });
});

// Rust gives the news of an update again until the page says that it showed them.
const news = [{ state: "done", reason: "ok", detail: "news of the update" }];
const [catalog, activity] = ["catalog", "activity"].map((view) => `.topnav [data-view="${view}"]`);
const shown = {
  "once, however often it is drawn": [{ starts: news, clicks: [catalog, activity, dashboard], place: ".start-note" }, [true]],
  "again after an error": [{ starts: news, clicks: [catalog, activity], place: ".start-note", noteFails: 1 }, [true, true]],
  "not without a note": [{ starts: [{ ...news[0], detail: "" }], clicks: [catalog], place: ".topnav" }, []],
  "not while the start runs": [{ starts: [{ ...news[0], state: "pending" }], place: '[data-boot="starting"]' }, []],
  "not in the first run, which has no place for it": [{ starts: news, firstRun: true, place: "main:not([data-boot])" }, []],
};
await checkPages("start DOM, the note was shown", shown, async (_, [options, wanted]) => {
  const { noted, toasts, error } = await run(options);
  assert.deepEqual({ noted, toasts, error }, { noted: wanted, toasts: 0, error: undefined });
});
