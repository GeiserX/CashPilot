// Run it with: node scripts/run_dom_checks.mjs late_answers
//
// THE RULE: of all reads of one kind of data only the one that began last counts. A late
// answer changes nothing, no data, no button and no message, also when it is an error.
//
// The real pages with a stand-in for Rust. A case holds the answers of a command and
// gives them in the order it wants. Each one returns what the user then sees.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";

function scenario(name) {
  const noCap = { enabled: false, capBytes: 0, thresholdPct: 90, resetDay: 0, usedBytes: 0, periodStart: "", cappedAt: "", capReason: "" };
  const service = {
    slug: "honeygain", name: "Honeygain", category: "bandwidth", status: "active", website: "", description: "", shortDescription: "", manualOnly: false, requirements: {},
    docker: { image: "example/honeygain:1", env: [{ key: "EMAIL", label: "Email", required: true }], volumes: [], ports: [] },
  };
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead", sessionConsent: {} }, services: [service],
    deployments: [1, 2].map((n) => ({ slug: "honeygain", containerId: `honeygain012${n}`, name: `cashpilot-honeygain-${n}`, image: "example/honeygain:1", status: "running", runtime: "docker", cpuPercent: 0, memoryMb: 0, instances: 1 })).slice(0, 1),
    earnings: [], notifications: [], guides: [], currencies: ["USD"], outdatedServices: [], workerTargets: [],
    runtime: { available: true, kind: "docker", reason: "running", nativeAvailable: false, nativeServices: null, message: "" },
  };
  const found = (ok) => ({
    lines: Array.from({ length: ok }, (_, i) => ({ line: i + 1, kind: "socks5", host: `203.0.113.${i + 1}`, port: 1080, hasUsername: true, hasPassword: true })),
    counts: { lines: ok, ok, refused: 0, duplicates: 0, added: 0 },
  });
  const proxies = (called) => ({
    candidates: [{ slug: "honeygain", name: "Honeygain", refusal: "" }], tunnelImage: "example/tunnel:1", tunnelImageError: "",
    proxies: [{ id: 1, name: called, kind: "socks5", host: "proxy.example.net", port: 1080, exitNode: "", loginServer: "", rotating: false, secrets: {}, cap: noCap,
      lastExitIp: "", lastCountry: "", lastCheckedAt: "", lastTest: null, lastExitScore: null, copies: [] }],
  });
  const mode = (server) => ({ mode: "follower", name: "desk", hubOn: false, hubDevices: [], firewallCleanup: "The rule is still there.",
    pairing: { serverUrl: server, lastHeartbeat: "", lastError: "" } });
  const settings = (ip) => ({ config: structuredClone(state.config), environment: [], collectors: [], ipChecks: { mode: ip, lists: null } });
  const custom = (called) => [{ slug: "custom-box", name: called, image: "box:1", env: [], volume: "" }];
  const activity = {
    enabled: true, days: 1, rawHours: 48, lastWindow: 1766500000, round: null, networks: { present: true }, networksEnabled: true, alerts: [],
    containers: [{ container: "cashpilot-honeygain", status: "ok" }],
  };
  const detail = (port) => ({ ports: [{ value: String(port), sightings: 3 }], raw: [], rawHours: 48 });
  const preview = (called) => ({ source: "compose", sourceName: "Compose", notImported: [], notices: [],
    rows: [{ slug: "honeygain", name: called, app: called, selected: true, offInSource: false, state: "ready", reason: "", fields: [], existing: { configured: false, deployed: false } }] });
  const answers = {
    GetAppState: () => structuredClone(state),
    GetFleetState: () => ({ workers: 0, mobiles: 0, online: 0, services: 0, devices: [], uiUrl: "", localApiUrl: "",
      reach: {}, apiKeySaved: false, apiListening: false, workerSnippet: "", mobileSnippet: "" }),
    GetProxiesState: () => proxies("first"),
    GetSettingsState: () => settings("local"),
    BackgroundHelperStatus: () => ({ installed: false, running: false }),
    UnfinishedRestores: () => [],
    GetModeState: () => mode("https://first.example.test"),
    GetActivity: () => structuredClone(activity),
    ListCustomServices: () => custom("first box"),
    GetCredentials: () => ({ values: {}, savedSecrets: {} }),
    ListPayouts: () => [],
  };
  const held = {};
  const hold = (...commands) => commands.forEach((command) => { held[command] = []; });
  window.answers = new Proxy({}, { get: (_, command) => async (...args) => {
    if (held[command]) return new Promise((works, fails) => { held[command].push({ works, fails, args }); });
    return answers[command]?.(...args) ?? null;
  } });
  window.confirm = () => true;
  window.onQuestion = () => true;

  const q = (selector) => document.querySelector(selector);
  const settle = () => new Promise((resolve) => setTimeout(resolve, 300));
  async function until(predicate, label) {
    for (let i = 0; i < 300; i++) {
      if (predicate()) return;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    throw Error(`Waiting for ${label}: ${[...document.querySelectorAll("#toast-stack")].map((el) => el.textContent)} ${q("main")?.textContent.replace(/\s+/g, " ").slice(0, 300)}`);
  }
  /** Runs what starts reads of `command`, and takes them: a page can ask more than once. */
  async function reads(command, start) {
    held[command] = [];
    start();
    await until(() => held[command].length > 0, command);
    await settle();
    const taken = held[command];
    held[command] = [];
    return { works: (value) => taken.forEach((one) => one.works(value)), fails: (error) => taken.forEach((one) => one.fails(error)), all: taken };
  }
  const click = (selector) => {
    const button = q(selector);
    if (!button) throw Error(`no ${selector}: ${q("main")?.textContent.replace(/\s+/g, " ").slice(0, 300)}`);
    if (button.disabled) throw Error(`${selector} is disabled`);
    button.click();
  };
  const open = async (view, ready) => {
    await until(() => q(`[data-view="${view}"]`), "the app");
    click(`[data-view="${view}"]`);
    await until(() => q(ready), `the page ${view}`);
    await settle();
  };
  const see = (...texts) => texts.map((text) => q("main").textContent.includes(text));
  const said = (text) => (q("#toast-stack")?.textContent ?? "").includes(text);

  // The box for a list of proxies.
  const LIST = "203.0.113.1:1080:u:p";
  const type = (text) => {
    q('[data-proxy-list-field="text"]').value = text;
    q('[data-proxy-list-field="text"]').dispatchEvent(new Event("input", { bubbles: true }));
  };
  const paste = async () => {
    await open("fleet", "[data-proxy-list-open]");
    click("[data-proxy-list-open]");
    await until(() => q('[data-proxy-list-field="text"]'), "the box for a list");
    type(LIST);
  };
  const check = () => reads("CheckProxyList", () => click("[data-proxy-list-check]"));
  const redraw = async () => {
    q('[data-view="fleet"]').click();
    await settle();
  };
  // [how many proxies Add offers, 0 without the button; there is a table; Check can be clicked]
  const box = async () => {
    await settle();
    const add = q("[data-proxy-list-add]");
    return [add && !add.disabled ? Number(add.textContent.match(/\d+/)[0]) : 0, Boolean(q("[data-proxy-list-line]")), q("[data-proxy-list-check]")?.disabled === false];
  };
  const twoChecks = async (answer) => {
    await paste();
    const older = await check();
    await redraw(); // the box is drawn again, and Check can be clicked once more
    const newer = await check();
    await answer(older, newer);
    return [...await box(), said("older"), said("newer")];
  };

  // Two draws of a page. The newer one has its answer when the older one fails.
  const olderFails = async (view, ready, command) => {
    await open(view, ready);
    const older = await reads(command, () => click(`[data-view="${view}"]`));
    const newer = await reads(command, () => click(`[data-view="${view}"]`));
    newer.works(answers[command]());
    await settle();
    older.fails("older");
    await settle();
    return [said("older"), Boolean(q(ready))];
  };
  const pickIP = (value) => {
    const input = q(`[data-ip-checks][value="${value}"]`);
    input.checked = true;
    input.dispatchEvent(new Event("change", { bubbles: true }));
  };
  const pickedIP = () => q("[data-ip-checks]:checked")?.value;
  const row = "[data-activity-expand]";
  const reopened = async (answer) => {
    await open("activity", row);
    const older = await reads("GetActivityDetail", () => click(row));
    click(row);
    await settle();
    const newer = await reads("GetActivityDetail", () => click(row));
    await answer(older, newer);
    await settle();
    return [...see("1111", "2222"), said("older")];
  };

  const cases = {
    "Check: newer works, older works": () => twoChecks(async (older, newer) => { newer.works(found(3)); await settle(); older.works(found(2)); }),
    "Check: older works, newer works": () => twoChecks(async (older, newer) => { older.works(found(2)); await settle(); newer.works(found(3)); }),
    "Check: newer fails, older works": () => twoChecks(async (older, newer) => { newer.fails("newer"); await settle(); older.works(found(2)); }),
    "Check: older works, newer fails": () => twoChecks(async (older, newer) => { older.works(found(2)); await settle(); newer.fails("newer"); }),
    "Check: older fails, newer works": () => twoChecks(async (older, newer) => { older.fails("older"); await settle(); newer.works(found(3)); }),
    "Check: newer works, older fails": () => twoChecks(async (older, newer) => { newer.works(found(3)); await settle(); older.fails("older"); }),
    async "Check: an older answer leaves the button of a newer one alone"() {
      await paste();
      const older = await check();
      await redraw();
      const newer = await check();
      older.works(found(2));
      const during = await box();
      newer.works(found(3));
      return [during, await box()];
    },
    async "Check: the box was closed and opened again"() {
      await paste();
      const older = await check();
      click("[data-proxy-list-cancel]");
      await until(() => !q("[data-proxy-list-form]"), "the box to close");
      await paste();
      older.works(found(2));
      return box();
    },
    async "Check: works, fails, works"() {
      await paste();
      const seen = [];
      (await check()).works(found(2));
      seen.push(await box());
      (await check()).fails("newer");
      seen.push(await box());
      await redraw(); // the page draws again what it still holds
      seen.push(await box());
      (await check()).works(found(3));
      seen.push(await box());
      return seen;
    },
    async "Check: the list was changed meanwhile"() {
      await paste();
      const one = await check();
      type("203.0.113.9:1080:u:p");
      one.works(found(2));
      const worked = await box();
      const two = await check();
      type(LIST);
      two.fails("older");
      return [worked, await box(), said("older")];
    },
    async "Check: the page cannot be read again"() {
      await paste();
      const one = await check();
      answers.GetFleetState = () => Promise.reject("the page");
      one.works(found(2));
      const failed = await box();
      hold("GetFleetState");
      (await check()).works(found(3));
      return [failed, await box()];
    },
    async "Check: fails while an Add runs"() {
      await paste();
      (await check()).works(found(2));
      await settle();
      const adding = await reads("AddProxyList", () => click("[data-proxy-list-add]"));
      await redraw();
      (await check()).fails("newer");
      await redraw();
      const during = await box();
      adding.fails("the add");
      return [during, await box()];
    },
    async "proxies: a page draw after the read that follows a failed copy"() {
      await open("fleet", "[data-proxy-run-deploy]");
      const page = await reads("GetProxiesState", () => click('[data-view="fleet"]'));
      answers.DeployProxiedCopy = () => Promise.reject("the copy");
      q("[data-proxy-run-service]").value = "honeygain";
      q("[data-proxy-run-proxy]").value = "1";
      const after = await reads("GetProxiesState", () => click("[data-proxy-run-deploy]"));
      after.works(proxies("newer"));
      await settle();
      const between = see("newer");
      page.works(proxies("older"));
      await settle();
      return [...between, ...see("newer", "older")];
    },
    async "proxies: the read after a failed copy fails on another page"() {
      await open("fleet", "[data-proxy-run-deploy]");
      answers.DeployProxiedCopy = () => Promise.reject("the copy");
      q("[data-proxy-run-service]").value = "honeygain";
      q("[data-proxy-run-proxy]").value = "1";
      const after = await reads("GetProxiesState", () => click("[data-proxy-run-deploy]"));
      await open("catalog", "#catalog-search");
      after.fails("older");
      await settle();
      return [said("older")];
    },
    async "mode: an older draw"() {
      await open("settings", "#mode-card");
      const older = await reads("GetModeState", () => click('[data-view="settings"]'));
      const newer = await reads("GetModeState", () => click('[data-view="settings"]'));
      newer.works(mode("https://newer.example.test"));
      await settle();
      older.works(mode("https://older.example.test"));
      await settle();
      click('[data-mode-action="confirm-lead"]'); // the card is drawn from what the page holds
      click('[data-mode-action="summary"]');
      return see("newer.example.test", "older.example.test");
    },
    async "mode: the read after an action"() {
      await open("settings", "#mode-card");
      // The page that this action draws reads the mode. No other read of it is held.
      held.GetModeState = [];
      click('[data-mode-action="firewall-cleanup"]');
      await settle();
      const older = held.GetModeState;
      held.GetModeState = null;
      answers.GetModeState = () => mode("https://newer.example.test");
      click('[data-view="settings"]');
      await settle();
      hold("GetModeState", "GetAppState");
      older.forEach((one) => one.works(mode("https://older.example.test")));
      await settle();
      click('[data-mode-action="confirm-lead"]');
      click('[data-mode-action="summary"]');
      return [older.length > 0, ...see("newer.example.test", "older.example.test")];
    },
    async "IP checks: the read after a save that failed"() {
      await open("settings", "[data-ip-checks]");
      const saves = [];
      answers.SaveSettings = ({ ipChecks }) => { saves.push(ipChecks); return saves.length === 1 ? Promise.reject("the save") : settings(ipChecks); };
      const recovery = await reads("GetSettingsState", () => pickIP("off"));
      pickIP("local");
      await settle();
      pickIP("off");
      await settle();
      recovery.works(settings("local"));
      await settle();
      return [pickedIP(), saves];
    },
    async "IP checks: two saves at once"() {
      await open("settings", "[data-ip-checks]");
      hold("SaveSettings");
      pickIP("off");
      pickIP("local");
      await settle();
      const atOnce = held.SaveSettings.length;
      held.SaveSettings[0].works(settings("off"));
      await settle();
      const between = pickedIP();
      held.SaveSettings[1].works(settings("local"));
      await settle();
      return [atOnce, between, pickedIP(), held.SaveSettings.map(({ args }) => args[0].ipChecks)];
    },
    "Activity: a row opened again, the older answer first": () => reopened(async (older, newer) => { older.works(detail(1111)); await settle(); newer.works(detail(2222)); }),
    "Activity: a row opened again, the older one fails": () => reopened(async (older, newer) => { older.fails("older"); await settle(); newer.works(detail(2222)); }),
    async "Activity: a row closed before its answer"() {
      await open("activity", row);
      const seen = [];
      for (const answer of [(read) => read.works(detail(1111)), (read) => read.fails("older")]) {
        const read = await reads("GetActivityDetail", () => click(row));
        click(row);
        await settle();
        answer(read);
        await settle();
        seen.push(q(row).getAttribute("aria-expanded"), ...see("1111"));
      }
      return [...seen, said("older")];
    },
    async "Activity: an older page"() {
      await open("activity", row);
      const older = await reads("GetActivity", () => click('[data-view="activity"]'));
      const newer = await reads("GetActivity", () => click('[data-view="activity"]'));
      newer.works({ ...activity, containers: [{ ...activity.containers[0], container: "newer-box" }] });
      await settle();
      older.fails("older");
      await settle();
      return [...see("newer-box"), said("older")];
    },
    async "Catalog: an older list"() {
      const older = await reads("ListCustomServices", () => void open("catalog", "#catalog-search"));
      const newer = await reads("ListCustomServices", () => click('[data-view="catalog"]'));
      newer.works(custom("newer box"));
      await settle();
      older.works(custom("older box"));
      await settle();
      return see("newer box", "older box");
    },
    async "Catalog: an older list that fails"() {
      const older = await reads("ListCustomServices", () => void open("catalog", "#catalog-search"));
      const newer = await reads("ListCustomServices", () => click('[data-view="catalog"]'));
      newer.works(custom("newer box"));
      await settle();
      older.fails("older");
      await settle();
      return see("newer box", "older");
    },
    "an older draw fails: Settings": () => olderFails("settings", "#mode-card", "GetSettingsState"),
    "an older draw fails: the restores": () => olderFails("settings", "#mode-card", "UnfinishedRestores"),
    "an older draw fails: the mode": () => olderFails("settings", "#mode-card", "GetModeState"),
    "an older draw fails: Fleet": () => olderFails("fleet", "[data-proxy-run-deploy]", "GetFleetState"),
    "an older draw fails: the proxies": () => olderFails("fleet", "[data-proxy-run-deploy]", "GetProxiesState"),
    async "Import: an older preview fails"() {
      await open("settings", '[data-view="import"]');
      await open("import", "#import-preview-btn");
      q("#import-paste").value = "services: {}";
      const older = await reads("PreviewImport", () => click("#import-preview-btn"));
      const newer = await reads("PreviewImport", () => click("#import-preview-btn"));
      newer.works(preview("newer app"));
      await settle();
      older.fails("older");
      await settle();
      return [...see("newer app"), said("older")];
    },
    async "Import: a preview fails after the page was left"() {
      await open("settings", '[data-view="import"]');
      await open("import", "#import-preview-btn");
      q("#import-paste").value = "services: {}";
      const older = await reads("PreviewImport", () => click("#import-preview-btn"));
      await open("fleet", "[data-proxy-run-deploy]");
      older.fails("older");
      await settle();
      return [said("older")];
    },
    async "Wizard: the saved values of a form that is gone"() {
      await open("catalog", '[data-service="honeygain"]');
      const older = await reads("GetCredentials", () => click('[data-service="honeygain"]'));
      await open("fleet", "[data-proxy-run-deploy]");
      older.fails("older");
      await settle();
      return [said("older")];
    },
  };
  until(() => q(".topbar, [data-view]"), "the app").then(cases[name]).then(
    (result) => { q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); },
  );
}

const works = (n) => [n, true, true];
const nothing = [0, false, true];
await checkPages("late answers DOM", {
  "Check: newer works, older works": [...works(3), false, false],
  "Check: older works, newer works": [...works(3), false, false],
  "Check: newer fails, older works": [...nothing, false, true],
  "Check: older works, newer fails": [...nothing, false, true],
  "Check: older fails, newer works": [...works(3), false, false],
  "Check: newer works, older fails": [...works(3), false, false],
  "Check: an older answer leaves the button of a newer one alone": [[0, false, false], works(3)],
  "Check: the box was closed and opened again": nothing,
  "Check: works, fails, works": [works(2), nothing, nothing, works(3)],
  "Check: the list was changed meanwhile": [nothing, nothing, false],
  "Check: the page cannot be read again": [works(2), works(3)],
  "Check: fails while an Add runs": [nothing, nothing],
  "proxies: a page draw after the read that follows a failed copy": [true, true, false],
  "proxies: the read after a failed copy fails on another page": [false],
  "mode: an older draw": [true, false],
  "mode: the read after an action": [true, true, false],
  "IP checks: the read after a save that failed": ["off", ["off", "local", "off"]],
  "IP checks: two saves at once": [1, "local", "local", ["off", "local"]],
  "Activity: a row opened again, the older answer first": [false, true, false],
  "Activity: a row opened again, the older one fails": [false, true, false],
  "Activity: a row closed before its answer": ["false", false, "false", false, false],
  "Activity: an older page": [true, false],
  "Catalog: an older list": [true, false],
  "Catalog: an older list that fails": [true, false],
  "an older draw fails: Settings": [false, true],
  "an older draw fails: the restores": [false, true],
  "an older draw fails: the mode": [false, true],
  "an older draw fails: Fleet": [false, true],
  "an older draw fails: the proxies": [false, true],
  "Import: an older preview fails": [true, false],
  "Import: a preview fails after the page was left": [false],
  "Wizard: the saved values of a form that is gone": [false],
}, async (name, wanted) => {
  assert.deepEqual(await openPage(scenario, name), wanted);
});
