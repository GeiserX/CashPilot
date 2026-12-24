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
assert.ok(NAMES.length > 25 && NAMES.includes("summary") && NAMES.includes("runtime"), "the names of the Rust table");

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
const DOCKER = "This version cannot check yet whether Docker is ready on this computer.";
const money = { total: 42, totalKnown: true, today: 1.25, month: 9.5, paidOut: 0, earnedAllTime: 42 };

const stored = (status) => ({ deployments: [{ slug: "honeygain", containerId: "c", name: "cashpilot-honeygain", image: "example/honeygain:1", status, runtime: "docker", cpuPercent: 3.5, memoryMb: 77, instances: 1 }] });
await checkPages("stand-in DOM, the shipped window", { "stored as running": "running", "stored as stopped": "exited" }, async (_, status) => {
  const page = await openPage(scenario, { notReady: NAMES, docker: false, change: stored(status) });
  assert.equal(page.error, undefined);
  assert.deepEqual(page.cards, ["—", "—", "—", "—"]);
  assert.deepEqual(page.notes, [YET, YET, YET, YET]);
  assert.equal(page.top, "—");
  assert.equal(page.runtime, "Runtime unknown");
  assert.equal(page.alerts, YET);
  assert.deepEqual(page.attention, [YET], "one row, about Docker, and none about a stored status");
  assert.ok(page.fence.endsWith(YET), page.fence);
  assert.equal(page.waiting, YET);
  assert.deepEqual(page.missing.slice(0, 4), ["Docker", "Balance", "LAN isolation", "Money waiting"]);
  assert.equal(page.status, "Unknown");
  assert.deepEqual(page.figures, ["—", "—"]);
  assert.ok(page.balance.includes("12.5"), "a stored balance is real");
  assert.deepEqual(page.buttons, { logs: false, start: true, stop: true, remove: true });
  assert.equal(page.reason, DOCKER);
  assert.equal(page.chart, YET);
  assert.equal(page.bars, false);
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
