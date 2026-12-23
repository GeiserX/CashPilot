// Run it with: node scripts/run_dom_checks.mjs crash_loop
//
// The real app in Chromium, with a stand-in for Rust. The backend works a
// crash loop out on every GetAppState, from what the runtime says now; nothing
// pushes it to the window. So the window must read the state again by itself while
// it shows the dashboard, and only then. Each scenario changes what GetAppState
// answers after the dashboard is drawn, fires no event, and lets virtual time pass:
//
//   1. loop: a looping verdict replaces the green health pill with the loop badge.
//   2. recovered: a row Degraded ("restarting") or Down ("exited") that now runs is
//      drawn as running, with no attention row left for it.
//   3. hidden: a hidden window reads nothing for a minute, and reads at once when
//      it is shown again.
//   4. keeps input: a read that finds nothing new leaves the page as it is, with
//      the open log and a half-typed backup passphrase; a read that finds a loop
//      redraws it.
//   5. hidden pending: a timer read queued behind a read in flight is dropped when
//      the window is hidden before that read ends.
//   6. tag fits: in a desktop and a narrow window, with the app's stylesheet, the
//      loop's attention tag wraps inside its own column and never runs over the
//      service name beside it. Headless Chrome draws a window at least 500px wide,
//      which is already the narrow layout (max-width: 900px) a phone gets.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";


function crashLoopScenario(scenario) {
  const initialStatus = { "recovered degraded": "restarting", "recovered down": "exited", "manual refresh": "restarting" }[scenario] || "running";
  const state = {
    config: { mode: "lead", firstRunComplete: true, displayCurrency: "USD" },
    runtime: { kind: "existing-docker", available: true, reason: "running", message: "Docker's engine answered.", nativeAvailable: false },
    notifications: [], guides: [], earnings: [], workerTargets: [],
    services: [{ slug: "honeygain", name: "Honeygain", category: "bandwidth", docker: { image: "honeygain/client:1", env: [] } }],
    deployments: [{
      slug: "honeygain", name: "cashpilot-honeygain", image: "honeygain/client:1", status: initialStatus, runtime: "existing-docker",
      containerId: "c1", cpuPercent: 0, memoryMb: 0, customImage: "", instances: 1,
    }],
    health: { honeygain: { score: 100, uptimePercent: 100, samples: 9, restarts: 0, crashes: 0, stops: 0 } },
    producerStates: scenario.startsWith("tag fits")
      ? { honeygain: { slug: "honeygain", state: "failing", looping: true, reasons: ["It keeps restarting, so it never runs long enough to earn."] } }
      : {},
    stateBackups: scenario === "keeps input"
      ? [{ slug: "honeygain", name: "Honeygain", volumes: [{ target: "/data", holds: "its node identity" }], state: "none", confirmedAt: "", method: "", tracksChanges: false }]
      : [],
  };
  // Hidden from the start in the hidden scenario: the first read still happens
  // (boot), and nothing periodic may follow it.
  let hidden = scenario === "hidden";
  Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => (hidden ? "hidden" : "visible") });
  let reads = 0;
  let holdRead = false;
  let finishRead = null;
  window.answers = new Proxy({
    GetAppState() {
      reads++;
      const snapshot = structuredClone(state);
      if (!holdRead) return snapshot;
      holdRead = false;
      return new Promise((resolve) => { finishRead = () => resolve(snapshot); });
    },
    GetLogs: () => "line one of its log\n",
    // The deployments as the store held them when Refresh asked: older than the
    // live status the full read after it returns.
    RefreshDeployments: () => structuredClone(state.deployments).map((dep) => ({ ...dep, status: "restarting" })),
  }, { get: (app, name) => async (...args) => app[name]?.(...args) ?? null });

  const q = (selector) => document.querySelector(selector);
  const pill = () => q(".services-table .badge-health")?.textContent || "";
  const green = () => !!q(".services-table .badge-health.tone-ok");
  const statusCell = () => q(".services-table .breakdown-row td:nth-child(2) .badge")?.textContent || "";
  const attention = () => [...document.querySelectorAll(".attn-row")].map((row) => row.textContent.replace(/\s+/g, " ").trim()).join(" | ");
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  async function until(predicate, label, tries = 200) {
    for (let i = 0; i < tries; i++) {
      if (predicate()) return;
      await wait(10);
    }
    throw Error("Waiting for " + label);
  }

  async function exercise() {
    await until(() => q(".services-table"), "the dashboard's services table");
    await wait(500);
    if (scenario.startsWith("tag fits")) {
      // Where the tag's text is drawn, against its own cell and the name beside it.
      const row = q(".attn-row.attn-fail");
      const tag = row.querySelector(".attn-tag");
      const range = document.createRange();
      range.selectNodeContents(tag);
      const text = range.getBoundingClientRect();
      const cell = tag.getBoundingClientRect();
      const name = row.querySelector(".attn-what").getBoundingClientRect();
      return [tag.textContent, text.right <= cell.right + 0.5, text.right <= name.left + 0.5 || text.bottom <= name.top + 0.5];
    }
    if (scenario === "loop") {
      const before = [pill(), green()];
      state.producerStates = { honeygain: { slug: "honeygain", state: "failing", looping: true, reasons: ["It keeps restarting, so it never runs long enough to earn."] } };
      await wait(31_000);
      return [before, pill(), green()];
    }
    if (scenario === "manual refresh") {
      // The service recovered; the owner presses Refresh.
      const before = statusCell();
      state.deployments[0].status = "running";
      q("#refresh").click();
      await wait(1_500);
      return [before, statusCell()];
    }
    if (scenario.startsWith("recovered")) {
      const before = [statusCell(), attention()];
      state.deployments[0].status = "running";
      await wait(31_000);
      return [before, statusCell(), attention()];
    }
    if (scenario === "keeps input") {
      q('.services-table [data-row-action="logs"][data-slug="honeygain"]').click();
      await until(() => (q("#service-output")?.textContent || "").includes("line one"), "the open log");
      q('[data-backup-action="export"]').click();
      await until(() => q('.backup-form input[name="secret"]'), "the passphrase field");
      const field = q('.backup-form input[name="secret"]');
      field.value = "half-typed";
      field.dispatchEvent(new Event("input", { bubbles: true }));
      const readsBefore = reads;
      await wait(31_000);
      const kept = [
        reads > readsBefore,
        (q("#service-output")?.textContent || "").includes("line one"),
        q('.backup-form input[name="secret"]') === field && field.value === "half-typed",
      ];
      state.producerStates = { honeygain: { slug: "honeygain", state: "failing", looping: true, reasons: ["It keeps restarting."] } };
      await wait(31_000);
      return [kept, pill()];
    }
    if (scenario === "hidden pending") {
      // The timer's next read is held open, and the timer fires again behind it.
      holdRead = true;
      await wait(31_000);
      await until(() => finishRead, "the held read");
      await wait(30_000);
      hidden = true;
      document.dispatchEvent(new Event("visibilitychange"));
      await wait(100);
      const before = reads;
      finishRead();
      await wait(2_000);
      return reads - before;
    }
    // hidden
    const booted = reads;
    state.producerStates = { honeygain: { slug: "honeygain", state: "failing", looping: true, reasons: ["It keeps restarting."] } };
    await wait(65_000);
    const whileHidden = [reads - booted, pill()];
    hidden = false;
    document.dispatchEvent(new Event("visibilitychange"));
    await wait(1_000);
    return [whileHidden, reads - booted > 0, pill()];
  }

  exercise().then(
    (result) => { q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); },
  );
}

const expected = {
  loop: [["100 · 100% up", true], "Restarting repeatedly", false],
  "recovered degraded": [["restarting", "Degraded Honeygain container is restarting (cashpilot-honeygain) Logs Start"], "running", ""],
  "recovered down": [["exited", "Down Honeygain container is exited (cashpilot-honeygain) Logs Start"], "running", ""],
  hidden: [[0, "100 · 100% up"], true, "Restarting repeatedly"],
  "keeps input": [[true, true, true], "Restarting repeatedly"],
  "hidden pending": 0,
  "manual refresh": ["restarting", "running"],
  "tag fits wide": ["Restarting repeatedly", true, true],
  "tag fits narrow": ["Restarting repeatedly", true, true],
};
// These scenarios measure, in a window of this size.
const windows = { "tag fits wide": "1280,900", "tag fits narrow": "390,900" };
await checkPages("crash loop DOM", expected, async (scenario, wanted) => {
  assert.deepEqual(await openPage(crashLoopScenario, scenario, { size: windows[scenario] }), wanted);
});
