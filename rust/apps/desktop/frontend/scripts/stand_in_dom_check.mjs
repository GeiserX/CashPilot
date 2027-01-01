// Run it with: node scripts/run_dom_checks.mjs stand_in
//
// THE RULE: a part that this version does not fill is told as that. The dashboard gets
// the answer of the shipped window: the names of the Rust table, and empty values. It
// shows "Not available yet" there, no zero, no "none", no "all good", and no Docker
// alert. A total with one missing part is missing. With every part ready the same page
// shows the numbers, so the check can tell the two apart.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { checkPages, openPage } from "./app_page.mjs";

const table = readFileSync(new URL("../../../../crates/desktop-app/src/not_ready.rs", import.meta.url), "utf8");
const NAMES = [...table.matchAll(/^ {4}(?:partly\()?entry\("([^"]+)"/gm)].map(([, name]) => name);
assert.ok(NAMES.length > 3 && NAMES.includes("stateBackups") && NAMES.includes("runtime"), "the names of the Rust table");

function scenario({ notReady, docker, summary = {}, change = {}, view }) {
  const off = { available: false, kind: "", reason: "not_implemented", nativeAvailable: false, nativeServices: null, message: "Container runtime is not available in this build." };
  const on = { available: true, kind: "docker", reason: "running", nativeAvailable: false, nativeServices: null, message: "" };
  const zero = { displayCurrency: "USD", total: 0, totalKnown: false, today: 0, month: 0, todayChange: 0, monthChange: 0, breakdown: [], points: [], daily: [], ratesStale: false, ratesUpdated: "", paidOut: null, earnedAllTime: null, unpricedPayouts: 0 };
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead" },
    runtime: docker ? on : off, services: [],
    deployments: [{ slug: "honeygain", containerId: "c", name: "cashpilot-honeygain", image: "example/honeygain:1", status: "running", runtime: "docker", cpuPercent: 3.5, memoryMb: 77, instances: 1 }],
    earnings: [{ platform: "honeygain", balance: 12.5, currency: "USD", createdAt: "" }],
    notifications: [], guides: [], currencies: ["USD"], outdatedServices: [], health: {}, producerStates: {}, copies: {}, drift: {}, scaling: {},
    summary: { ...zero, ...summary }, fleet: null, pairing: null, serverCommands: null, stalls: [], stateBackups: [], workerTargets: [],
    isolation: docker ? { mode: "on", setting: "auto", state: "applied", inside: ["honeygain"] } : { mode: "", setting: "", state: "n/a" },
    route: { proxies: [], refusals: {}, recorded: {}, running: {}, proxiedOnly: false },
    reminders: { joined: false, serverUrl: "", unknown: false, items: [], muted: [] }, notReady, ...change,
  };
  const answers = { GetAppState: () => structuredClone(state), HostCheck: () => ({ facts: {}, runtime: state.runtime, runtimeNotice: null, steps: null, setupFinished: false }) };
  window.answers = new Proxy({}, { get: (_, name) => async (...args) => answers[name]?.(...args) ?? null });
  const q = (selector) => document.querySelector(selector);
  const text = (node) => node?.textContent.replace(/\s+/g, " ").trim() ?? null;
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  (async () => {
    for (let i = 0; i < 500 && !q(".services-block"); i++) await wait(10);
    await wait(300);
    const row = q(".services-table tbody tr");
    const buttons = Object.fromEntries([...row.querySelectorAll("[data-row-action]")].map((b) => [b.dataset.rowAction, b.disabled]));
    return {
      cards: [...document.querySelectorAll(".money-strip .stat-card")].map((card) => text(card.querySelector(".stat-value"))),
      notes: [...document.querySelectorAll(".money-strip .stat-card")].map((card) => text(card.querySelector("[data-not-ready]"))),
      top: text(q(".topbar-earnings")),
      runtime: text(q(".topbar-runtime")),
      alerts: text(q(".notification-popover p")),
      attention: [...document.querySelectorAll(".attention:not(.money-waiting) .attn-row")].map((item) => text(item.querySelector(".attn-tag"))),
      quiet: text(q(".attention:not(.money-waiting) .attn-clear, .attention:not(.money-waiting) [data-not-ready]")),
      fence: text(q("[data-fence-status]")),
      waiting: text(q(".money-waiting [data-not-ready]")),
      missing: [...document.querySelectorAll("[data-missing] span")].map(text),
      status: text(row.children[1]),
      figures: [text(row.children[4]), text(row.children[5])],
      balance: text(row.children[3]),
      buttons,
      reason: text(q(".services-block [data-docker-blocked]")),
      chart: text(q(".earnings [data-not-ready]")),
      bars: Boolean(q(".earnings svg, .earnings .bar-chart, .earnings .chart-empty")),
    };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); });
}

const YET = "Not available yet";
// No rate was read, so the money is not known. That is not "not available yet".
const DOCKER = "This version cannot check yet whether Docker is ready on this computer.";
const money = { total: 42, totalKnown: true, today: 1.25, month: 9.5, paidOut: 0, earnedAllTime: 42 };

const stored = (status) => ({ deployments: [{ slug: "honeygain", containerId: "c", name: "cashpilot-honeygain", image: "example/honeygain:1", status, runtime: "docker", cpuPercent: 3.5, memoryMb: 77, instances: 1 }] });
await checkPages("stand-in DOM, the shipped window", { "stored as running": "running", "stored as stopped": "exited" }, async (_, status) => {
  const page = await openPage(scenario, { notReady: NAMES, docker: false, change: stored(status) });
  assert.equal(page.error, undefined);
  assert.deepEqual(page.cards, ["—", "—", "—", "—"]);
  assert.deepEqual(page.notes, [null, null, null, YET]);
  assert.equal(page.top, "—");
  assert.equal(page.runtime, "Runtime unknown");
  assert.equal(page.alerts, "No alerts right now.");
  assert.deepEqual(page.attention, [YET], "one row, about Docker, and none about a stored status");
  assert.ok(page.fence.endsWith(YET), page.fence);
  assert.equal(page.waiting, null, "the reminders are read");
  assert.deepEqual(page.missing.slice(0, 3), ["Docker", "LAN isolation", "Backup of service data"]);
  assert.equal(page.status, "Unknown");
  assert.deepEqual(page.figures, ["—", "—"]);
  assert.ok(page.balance.includes("12.5"), "a stored balance is real");
  assert.deepEqual(page.buttons, { collect: false, logs: false, start: true, stop: true, remove: true });
  assert.equal(page.reason, DOCKER);
  assert.equal(page.chart, null);
  assert.equal(page.bars, true);
});

const ready = { cards: ["$42.00", "$1.25", "$9.50", "1"], notes: [null, null, null, null] };
const one = {
  "nothing is missing": [[], ready],
  "the summary": [["summary"], { cards: ["—", "—", "—", "1"], notes: [YET, YET, YET, null] }],
  "the copies": [["copies"], { cards: ["$42.00", "$1.25", "$9.50", "—"], notes: [null, null, null, YET] }],
};
await checkPages("stand-in DOM, one part", one, async (_, [notReady, wanted]) => {
  const page = await openPage(scenario, { notReady, docker: true, summary: money });
  assert.deepEqual({ cards: page.cards, notes: page.notes }, wanted, page.error);
  assert.equal(page.status, "running");
  assert.equal(page.buttons.stop, false);
  assert.equal(page.reason, null);
});

// "Nothing needs you" and "no alerts" are claims about every source.
await checkPages("stand-in DOM, all good", { none: [], notifications: ["notifications"], health: ["health"], drift: ["drift"], producerStates: ["producerStates"] }, async (_, notReady) => {
  const page = await openPage(scenario, { notReady, docker: true, summary: money });
  assert.equal(page.quiet === YET, notReady.length > 0, page.quiet);
  assert.equal(page.alerts === YET, notReady.includes("notifications"), page.alerts);
  assert.deepEqual(page.missing, notReady.includes("health") ? ["Health"] : []);
});

// Settings and the Runtime page of the shipped window. Opening them says nothing went wrong,
// and offers nothing that Rust refuses.
function page({ view, notReady, helper, docker, flip, older, setupOpen = false }) {
  // Run the initial navigation scroll before the test scrolls to the switch.
  if (flip) window.requestAnimationFrame = (fn) => setTimeout(() => fn(performance.now()), 0);
  const runtime = docker ? { available: true, kind: "docker", reason: "running", nativeAvailable: false, nativeServices: null, message: "" }
    : { available: false, kind: "", reason: "not_implemented", nativeAvailable: false, nativeServices: null, message: "Container runtime is not available in this build." };
  const steps = [{ id: "docker-desktop", state: "todo", title: "Install Docker Desktop", text: "", action: { kind: "elevated", op: "install-docker" } }];
  const state = { config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead" }, runtime, services: [], deployments: [], earnings: [], notifications: [],
    guides: [{ id: "docker-engine", name: "Docker Engine", description: "", url: "https://docs.docker.com/engine/", commands: [], notes: [] }], currencies: ["USD"], outdatedServices: [], workerTargets: [], notReady };
  const sent = [];
  const answers = {
    GetAppState: () => structuredClone(state), GetSettingsState: () => ({ environment: [], collectors: [] }),
    HostCheck: () => ({ facts: { supported: true }, runtime, runtimeNotice: null, steps, setupFinished: false }),
    // This card above the switch loads after the page and takes up space.
    GetImageUpdates: () => ({ settings: { mode: "notify", hour: 4 }, settleSeconds: 120, apps: [], history: [] }),
    BackgroundHelperStatus: () => helper, InstallBackgroundHelper: () => { helper = { installed: true, running: true, label: "helper", version: "4.0.0", sameVersion: true }; }, RemoveBackgroundHelper: () => { helper = { installed: false, running: false, label: "", version: "", sameVersion: false }; },
    SetupResume: () => ({ active: setupOpen, step: "a3", restarted: "no", finish: "restart" }), CancelSetup: () => { setupOpen = false; },
  };
  window.answers = new Proxy({}, { get: (_, name) => async (...args) => { sent.push(name); return answers[name]?.(...args) ?? null; } });
  const q = (selector) => document.querySelector(selector);
  const text = (node) => node?.textContent.replace(/\s+/g, " ").trim() ?? null;
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const find = async (selector) => {
    for (let i = 0; i < 500 && !q(selector); i++) await wait(10);
    if (!q(selector)) throw Error(`no ${selector}`);
    return q(selector);
  };
  const card = () => ({ on: q("#bg-helper-toggle").checked, off: q("#bg-helper-toggle").disabled, title: text(q(".bg-toggle-status strong")), detail: text(q(".bg-toggle-status small")), other: text(q("[data-helper-version]")) });
  (async () => {
    (await find(`[data-view="${view}"]`)).click();
    await find({ settings: "#background-card", runtime: "#runtime-card-slot" }[view] ?? `main:not([inert]) .page-content, main.page-content:not([inert])`);
    await wait(500);
    const toasts = [...document.querySelectorAll("#toast-stack small")].map(text);
    if (view === "runtime" && setupOpen) {
      const offered = [...document.querySelectorAll("#docker-guide button")].map(text);
      q("[data-cancel-setup]")?.click();
      await wait(500);
      return { toasts, offered, guide: text(q("#docker-guide")), after: document.querySelectorAll("#docker-guide button").length, cancelled: sent.filter((name) => name === "CancelSetup").length };
    }
    if (view === "runtime") return { toasts, card: text(q("#runtime-card-slot")), guide: text(q("#docker-guide")), buttons: document.querySelectorAll("#docker-guide button").length, guides: document.querySelectorAll("#install-guides .guide").length };
    if (view !== "settings") return { toasts, page: text(q("main")), forms: document.querySelectorAll("main input, main select, main textarea").length, next: Boolean(q("#wizard-next")) };
    const before = card();
    if (older) {
      // Hold the first read until the other draw has shown the installed helper.
      let release;
      const off = helper;
      answers.BackgroundHelperStatus = () => new Promise((resolve) => {
        release = () => resolve(off);
        answers.BackgroundHelperStatus = () => helper;
      });
      answers.SaveSettings = answers.GetSettingsState;
      const full = () => q("#save-settings").click();
      const toggle = () => q("#bg-helper-toggle").click();
      (older === "page" ? full : toggle)();
      await wait(100);
      (older === "page" ? toggle : full)();
      await find("#background-card .is-on");
      release();
      await wait(500);
      return card();
    }
    if (flip) {
      const toggle = q("#bg-helper-toggle");
      await find("#image-updates-slot select");
      window.scrollTo(0, document.documentElement.scrollHeight - window.innerHeight - 60);
      toggle.focus({ preventScroll: true });
      const top = window.scrollY;
      toggle.click();
      await wait(500);
      if (top === 0 || window.scrollY !== top) throw Error(`scroll changed from ${top} to ${window.scrollY}`);
      if (!q("#bg-helper-toggle").disabled && document.activeElement !== q("#bg-helper-toggle")) throw Error("lost switch focus");
    }
    return { toasts, ...before, after: flip ? { ...card(), sent: sent.filter((name) => name.endsWith("BackgroundHelper")) } : null };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); });
}
const LATER = "This version's background helper does no work yet, so background earning cannot be turned on. A helper that is installed can be turned off.";
const helper = (installed, version, sameVersion, running = installed) => ({ installed, running, label: "helper", version, sameVersion });
const off = { on: false, off: false, title: "Off — earners stop when you quit", detail: "Turn on to keep earning after you close CashPilotClub. Registers a per-user helper the OS keeps alive and restarts — no admin required.", other: null };
const earns = { ...off, on: true, title: "Earning in the background", detail: "CashPilotClub keeps your earners running after you close the window, and starts them automatically when you sign in." };
const none = { toasts: [], ...off, after: null };
const on = { toasts: [], ...earns, after: null };
await checkPages("stand-in DOM, the background helper", {
  "none is installed": [{ helper: helper(false, "", false) }, none],
  "one of this version": [{ helper: helper(true, "4.0.0", true) }, on],
  "one of another version": [{ helper: helper(true, "2.9.1 <b>", false) }, { ...on, other: "The helper is running version 2.9.1 <b>. It switches to the new version automatically only if the update passes all checks." }],
  "one that does not tell its version": [{ helper: helper(true, "", false) }, { ...on, other: "The version of the installed helper is not known." }],
  "a computer where its version is not read": [{ helper: helper(true, null, false) }, on],
  "one that does not run now": [{ helper: helper(true, "", false, false) },
    { ...on, title: "Starting in the background…", detail: "The helper is registered with your operating system and will start momentarily." }],
  "it is turned on": [{ helper: helper(false, "", false), flip: true }, { ...none, after: { ...earns, sent: ["InstallBackgroundHelper"] } }],
  "it is turned off": [{ helper: helper(true, "4.0.0", true), flip: true }, { ...on, after: { ...off, sent: ["RemoveBackgroundHelper"] } }],
  "a version whose helper does no work": [{ helper: helper(false, "", false), notReady: ["backgroundHelper"] }, { ...none, off: true, title: YET, detail: LATER }],
  "a version whose helper does no work, installed": [{ helper: helper(true, "4.0.0", true), notReady: ["backgroundHelper"], flip: true },
    { ...on, title: "The background helper is installed", detail: LATER, after: { ...off, off: true, title: YET, detail: LATER, sent: ["RemoveBackgroundHelper"] } }],
}, async (_, [options, wanted]) => {
  assert.deepEqual(await openPage(page, { view: "settings", notReady: NAMES, ...options }), wanted);
});
await checkPages("a slower background status cannot undo the newer one", { page: "page", switch: "switch" }, async (_, older) => {
  assert.deepEqual(await openPage(page, { view: "settings", helper: helper(false, "", false), older }), earns);
});
// Every variable can be changed. And no collector is known, which is not "none".
function variables({ notReady }) {
  const runtime = { available: true, kind: "docker", reason: "running", nativeAvailable: false, nativeServices: null, message: "" };
  const state = { config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead" }, runtime, services: [], deployments: [], earnings: [], notifications: [], guides: [], currencies: ["USD"], outdatedServices: [], workerTargets: [], notReady };
  const row = (key, secret) => ({ key, secret, label: key, value: secret ? "" : "old", saved: secret ? true : undefined, source: "", readOnly: false, help: "" });
  const settings = { environment: [row("hostnamePrefix", false), row("upstreamUrl", false), row("upstreamKey", true), row("repocketFirebaseKey", true)], collectors: [] };
  let saved = null;
  const answers = { GetAppState: () => state, GetSettingsState: () => settings, SaveSettings: (values) => { saved = values; return settings; } };
  window.answers = new Proxy({}, { get: (_, name) => async (...args) => structuredClone(answers[name]?.(...args) ?? null) });
  const q = (selector) => document.querySelector(selector);
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  (async () => {
    for (let i = 0; i < 500 && !q('[data-view="settings"]'); i++) await wait(10);
    q('[data-view="settings"]').click();
    for (let i = 0; i < 500 && !q("#save-settings"); i++) await wait(10);
    await wait(300);
    const rows = Object.fromEntries([...document.querySelectorAll("#settings-variables .setting-row")].map((one) => {
      const controls = [...one.querySelectorAll("input, button")];
      return [one.querySelector("[data-setting]").dataset.setting, [controls.filter((control) => control.disabled).length, controls.length, one.querySelector("[data-not-ready]")?.textContent ?? null]];
    }));
    const collectors = q(".collector-grid") ? "a list" : [...document.querySelectorAll("main .card")].find((one) => one.querySelector(".card-title")?.textContent === "Earnings Collection").querySelector("[data-not-ready]").textContent;
    for (const input of document.querySelectorAll("#settings-variables [data-setting]:enabled")) input.value = "new";
    q("#save-settings").click();
    await wait(300);
    return { rows, collectors, saved };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); });
}
await checkPages("stand-in DOM, the variables", {
  "the shipped window": [NAMES, { rows: { hostnamePrefix: [0, 1, null], upstreamUrl: [0, 1, null], upstreamKey: [0, 3, null], repocketFirebaseKey: [0, 3, null] }, collectors: YET,
    saved: { hostnamePrefix: "new", upstreamUrl: "new", upstreamKey: "new", repocketFirebaseKey: "new" } }],
  "every part ready": [[], { rows: { hostnamePrefix: [0, 1, null], upstreamUrl: [0, 1, null], upstreamKey: [0, 3, null], repocketFirebaseKey: [0, 3, null] }, collectors: "a list",
    saved: { hostnamePrefix: "new", upstreamUrl: "new", upstreamKey: "new", repocketFirebaseKey: "new" } }],
}, async (_, [notReady, wanted]) => {
  assert.deepEqual(await openPage(variables, { notReady }), wanted);
});
await checkPages("stand-in DOM, the Runtime page", { "the shipped window": false, "with Docker": true }, async (_, docker) => {
  const { card, guide, buttons, ...rest } = await openPage(page, { view: "runtime", notReady: docker ? [] : NAMES, docker, helper: null });
  assert.deepEqual(rest, { toasts: [], guides: 1 });
  assert.equal(guide === "This version cannot set up Docker yet.", !docker, guide);
  assert.equal(card === `${YET} ${DOCKER}`, !docker, card);
  assert.equal(buttons > 0, docker);
});
// An earlier version left a setup open, which starts the app at each sign-in. It can be ended.
await checkPages("stand-in DOM, an open setup", { "the shipped window": NAMES }, async (_, notReady) => {
  const seen = await openPage(page, { view: "runtime", notReady, docker: false, helper: null, setupOpen: true });
  assert.deepEqual(seen, { toasts: [], offered: ["Stop guiding me after restarts"], guide: "This version cannot set up Docker yet.", after: 0, cancelled: 1 });
});
// Nobody read the catalog: "nothing matches" and an empty choice would be claims.
await checkPages("stand-in DOM, the catalog", { "the catalog": "catalog", "adding a service": "wizard" }, async (_, view) => {
  const { toasts, page: shown, forms, next } = await openPage(page, { view, notReady: ["services"], helper: null });
  assert.deepEqual({ toasts, forms, next }, { toasts: [], forms: 0, next: false }, shown);
  assert.ok(shown.endsWith(YET), shown);
  const ready = await openPage(page, { view, notReady: [], docker: true, helper: null });
  assert.ok(ready.page && !ready.page.includes(YET), ready.page ?? ready.error);
});

// A new folder is asked how this computer will run. Who finished the setup, also in an earlier
// version, is not. Nothing is stored before the answer.
function start({ finished }) {
  const runtime = { available: false, kind: "", reason: "not_implemented", nativeAvailable: false, nativeServices: null, message: "" };
  const state = { config: { firstRunComplete: finished, displayCurrency: "USD", mode: "" }, runtime, services: [], deployments: [], earnings: [], notifications: [], guides: [], currencies: ["USD"], outdatedServices: [], workerTargets: [], notReady: [] };
  const sent = [];
  window.answers = new Proxy({}, { get: (_, name) => async () => { sent.push(name); return name === "GetAppState" ? structuredClone(state) : name === "HostCheck" ? { facts: {}, runtime, runtimeNotice: null, steps: null, setupFinished: false } : null; } });
  const q = (selector) => document.querySelector(selector);
  (async () => {
    for (let i = 0; i < 500 && !q(".services-block, .gate-bar"); i++) await new Promise((resolve) => setTimeout(resolve, 10));
    await new Promise((resolve) => setTimeout(resolve, 300));
    return { app: Boolean(q(".services-block")), gate: Boolean(q(".gate-bar")),
      stored: sent.filter((name) => /^(CompleteOnboarding|StartAsLead|SaveSettings|JoinCashPilot)$/.test(name)) };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); });
}
await checkPages("stand-in DOM, the first run", {
  "a new folder": [false, { app: false, gate: true, stored: [] }],
  "a folder whose setup is finished": [true, { app: true, gate: false, stored: [] }],
}, async (_, [finished, wanted]) => {
  assert.deepEqual(await openPage(start, { finished }), wanted);
});
