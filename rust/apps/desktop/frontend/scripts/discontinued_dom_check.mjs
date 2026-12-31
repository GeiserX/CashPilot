// Run it with: node scripts/run_dom_checks.mjs discontinued
//
// THE RULE: a service that its provider ended is told at once on the Dashboard, and it
// goes only after the user's click and the question that is there for every service. While
// this version cannot remove, the notice stands there without a button. No other page
// offers the service.
import assert from "node:assert/strict";
import { bundle, checkPages, openPage } from "./app_page.mjs";

function scenario({ docker, answer, view }) {
  const runtime = docker ? { available: true, kind: "docker", reason: "running", nativeAvailable: false, nativeServices: null, message: "" }
    : { available: false, kind: "", reason: "not_implemented", nativeAvailable: false, nativeServices: null, message: "" };
  const deployment = { slug: "peer2profit", containerId: "c", name: "cashpilot-peer2profit", image: "example/peer2profit:1", status: "running", runtime: "docker", cpuPercent: 0, memoryMb: 0, instances: 1 };
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead" }, runtime,
    services: [{ slug: "honeygain", name: "Honeygain", category: "bandwidth", status: "active", website: "https://honeygain.example", description: "", shortDescription: "",
      docker: { image: "example/honeygain:1", env: [], volumes: [], ports: [] }, requirements: {}, manualOnly: false }],
    notOffered: [{ slug: "peer2profit", name: "Peer2Profit", status: "dead", discontinued: true }], deployments: [deployment],
    earnings: [{ platform: "peer2profit", balance: 4.5, currency: "USD", createdAt: "2026-11-24T10:00:00Z" }],
    notifications: [], guides: [], currencies: ["USD"], outdatedServices: [], workerTargets: [],
    // Rust leaves a service that ended out of this list (desktop-earnings, stall.rs).
    stalls: [{ slug: "honeygain", service: "Honeygain", copy: 1, message: "Almost no traffic.", since: 0 }],
    summary: { displayCurrency: "USD", total: 4.5, totalKnown: true, today: 0, month: 0, todayChange: 0, monthChange: 0, breakdown: [], daily: [], ratesStale: false, ratesUpdated: "", paidOut: 0, earnedAllTime: 4.5, unpricedPayouts: 0,
      points: [["peer2profit", "Peer2Profit"], ["honeygain", "Honeygain"]].map(([platform, name]) => ({ platform, name, balance: 9, currency: "POINTS" })) },
  };
  const sent = [];
  const questions = [];
  const answers = {
    GetAppState: () => structuredClone(state), ContainerCLI: () => "docker",
    HostCheck: () => ({ facts: {}, runtime, runtimeNotice: null, steps: null, setupFinished: false }),
    PlanServiceRemoval: () => ({ fingerprint: "f1", volumes: [], leftWhenKept: [], leftWhenDeleted: [] }),
    RemoveServiceReport: () => { state.deployments = []; return { checked: true, volumesPresent: [], cli: "docker", engine: "" }; },
  };
  window.answers = new Proxy({}, { get: (_, name) => async (...args) => { sent.push(name); return answers[name]?.(...args) ?? null; } });
  window.onQuestion = (question) => { questions.push(question); return answer; };
  const q = (selector) => document.querySelector(selector);
  const text = (node) => node?.textContent.replace(/\s+/g, " ").trim() ?? null;
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  (async () => {
    for (let i = 0; i < 500 && !q(".services-block"); i++) await wait(10);
    await wait(300);
    if (view) {
      q(`[data-view="${view}"]`).click();
      await wait(500);
      q("#wizard-next")?.click();
      await wait(500);
      return { page: text(q("main")) };
    }
    const rows = (name) => [...document.querySelectorAll(".attention .attn-row")].filter((item) => item.textContent.includes(name));
    const [row] = rows("Peer2Profit");
    const badge = q("[data-discontinued]");
    const before = {
      rows: [rows("Peer2Profit").length, rows("Honeygain").length],
      tag: text(row.querySelector(".attn-tag")), why: text(row.querySelector(".attn-why")), button: text(row.querySelector("button")),
      badge: text(badge), red: getComputedStyle(badge).color === getComputedStyle(row.querySelector(".attn-tag")).color,
      removeIcon: q('.services-table [data-row-action="remove"]').disabled ? "off" : "on",
      points: [...document.querySelectorAll(".earning-chip.points")].map((chip) => [...chip.querySelectorAll("small")].map(text)),
      links: document.querySelectorAll(":is(.attention, .services-table) :is(a, [data-url])").length,
    };
    const early = sent.filter((name) => name.includes("Remov"));
    row.querySelector("button")?.click();
    await wait(1500);
    return { before, early, questions, sent: sent.filter((name) => name.includes("Remov") || name === "CollectService"), left: text(q(".services-table")) };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); });
}

// The app's script without the removal in its list of ready commands.
const noRemoval = bundle.replace(/(new Set\(\[[^\]]*)"remove_service_report",?/, "$1");
assert.notEqual(noRemoval, bundle, "the removal is in the list");

const WHY = "Peer2Profit has discontinued this service, so it earns nothing and CashPilot Club stopped checking its balance. Your last recorded balance ($4.50, 24 Nov 2026) and earnings history stay in CashPilot Club. CashPilot Club leaves your containers alone until you remove them.";
const notice = (button) => ({ rows: [1, 1], tag: "Discontinued", why: WHY, button, badge: "Discontinued", red: true, links: 0,
  removeIcon: button ? "on" : "off", points: [["POINTS", "last known, 24 Nov 2026"], ["POINTS"]] });
const cases = {
  "Docker is a stand-in": [{ docker: false }, notice(null), 0, []],
  "the removal is missing": [{ docker: true }, notice(null), 0, [], noRemoval],
  "the user says no": [{ docker: true, answer: false }, notice("Remove"), 1, ["PlanServiceRemoval"]],
  "the user says yes": [{ docker: true, answer: true }, notice("Remove"), 1, ["PlanServiceRemoval", "RemoveServiceReport"]],
};
await checkPages("discontinued DOM, the Dashboard", cases, async (_, [options, before, asked, sent, script]) => {
  const page = await openPage(scenario, options, { script });
  assert.equal(page.error, undefined);
  assert.deepEqual(page.before, before);
  assert.deepEqual(page.early, [], "nothing is removed without a click");
  assert.equal(page.questions.length, asked, page.questions.join("\n"));
  assert.ok(page.questions.every((question) => question.includes("Peer2Profit")), "the question has its name");
  assert.deepEqual(page.sent, sent);
  // The balance stays after the removal.
  assert.ok(page.left.includes("$4.50"), page.left);
});
await checkPages("discontinued DOM, no other page offers it", { catalog: "catalog", wizard: "wizard" }, async (_, view) => {
  const { page, error } = await openPage(scenario, { docker: true, view });
  assert.equal(error, undefined);
  assert.ok(page.includes("Honeygain"), page);
  assert.ok(!page.includes("Peer2Profit"), page);
});
