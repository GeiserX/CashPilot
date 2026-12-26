// Run it with: node scripts/run_dom_checks.mjs offered
//
// THE RULE: what a page offers, this version can do. The built screens run with the
// commands of permissions/local.toml and with the answer of the shipped window. The check
// opens each page and uses every button, choice and form on it, and everything that comes
// up after that. No step may ask for a command that is not permitted: such a control is
// not there, or it is off and the page says why. No list of places is kept here.
//
// Opening a page may ask for a read that is not ready: the page then says so in its place
// (not_ready_dom_check.mjs).
//
// It does not see: what comes up after more than three steps, what only the keyboard opens,
// a state that is no case below, and a permitted command that Rust refuses while it runs.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { bundle, checkPages, openPage } from "./app_page.mjs";
import { READS, TABLE } from "./fake_tauri.mjs";
import { servicesDir, toService, yamlFiles } from "./real_catalog.mjs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const PERMITTED = [...read("../../permissions/local.toml").match(/^commands\.allow = \[([^\]]*)\]/m)[1].matchAll(/"(\w+)"/g)].map(([, name]) => name);
const NAMES = [...read("../../../../crates/desktop-app/src/not_ready.rs").matchAll(/^ {4}(?:partly\()?entry\("([^"]+)"/gm)].map(([, name]) => name);
const ROWS = [...read("../../../../crates/desktop-app/src/settings.rs").matchAll(/(EnvSetting::secret\(\s*|\bkey: )"(\w+)"/g)].map(([, how, key]) => ({ key, secret: how.startsWith("Env") }));
assert.ok(PERMITTED.length > 20 && NAMES.length > 3 && ROWS.length > 20, "the three lists of the Rust side");

// One service of each kind: with a login, with a code to type, a pool, a program of its own.
const SERVICES = yamlFiles(servicesDir).map((file) => toService(file, () => "")).filter(({ slug }) => ["honeygain", "mysterium", "dawn", "grass", "kryptex-etc", "2miners-etc"].includes(slug))
  .map((one) => ({ ...one, thisComputer: { build: "no", arch: "arm64", builds: [one.manualOnly ? "windows" : "amd64"] } }));
assert.equal(SERVICES.length, 6);

/** The app's script with these commands as the ready ones. It names each call it refuses. */
function withCommands(commands) {
  const list = /new Set\(\[[^\]]*"get_app_state"[^\]]*\]\)/;
  const refusal = /if \(!ready\.has\((\w+)\)\) throw/;
  assert.ok(list.test(bundle) && refusal.test(bundle), "the script has the list and the refusal");
  return bundle.replace(list, () => `new Set(${JSON.stringify(commands)})`).replace(refusal, (_, name) => `if (!ready.has(${name})) window.refused.push(${name});\n${_}`);
}

function scenario({ open, names, rows, reads, services, joined = false, finished = true, docker = false, path = [] }) {
  const runtime = { available: false, kind: "", reason: "not_implemented", nativeAvailable: false, nativeServices: null, message: "Container runtime is not available in this build." };
  if (docker) Object.assign(runtime, { available: true, kind: "docker", reason: "", message: "Ready" });
  const config = { firstRunComplete: finished, displayCurrency: "USD", mode: !finished ? "" : joined ? "follower" : "lead", sessionConsent: { grass: { textVersion: "1", acceptedAt: "2026-01-02T03:04:05Z" } } };
  const zero = { total: 0, totalKnown: false, today: 0, month: 0, todayChange: 0, monthChange: 0, breakdown: [], points: [], daily: [], ratesStale: false, ratesUpdated: "", paidOut: null, earnedAllTime: null, unpricedPayouts: 0 };
  // Stored data is real: containers, balances, consents. All the rest is empty.
  const container = (slug, status) => ({ slug, containerId: slug, name: `cashpilot-${slug}`, image: `example/${slug}:1`, status, runtime: "docker", cpuPercent: 0, memoryMb: 0, instances: 1 });
  const state = {
    config, runtime, services, inUse: ["honeygain"], inUseUnknown: ["grass"], inUseAllUnknown: false, deployments: [container("honeygain", "running"), container("mysterium", "exited")],
    earnings: [{ platform: "honeygain", balance: 12.5, currency: "USD", createdAt: "" }, { platform: "grass", balance: 3, currency: "USD", createdAt: "" }],
    notifications: [{ level: "error", title: "Grass", message: "The login is over." }], currencies: ["USD", "EUR"], hostname: "pc", outdatedServices: [], health: {}, producerStates: {},
    guides: [{ id: "docker-engine", name: "Docker Engine", description: "", url: "https://docs.docker.com/engine/", commands: ["docker info"], notes: [] }],
    serviceDetails: { mysterium: "{}" }, copies: {}, drift: docker ? { honeygain: ["missing NET_RAW"] } : {}, scaling: {}, collectorFields: {}, credentialChecks: [], addedDevices: {}, retryingDevices: {},
    summary: { ...zero, displayCurrency: "USD" }, fleet: null, pairing: null, serverCommands: null, stalls: [], stallsServer: "", stateBackups: [], workerTargets: [],
    isolation: { mode: "", setting: "", state: "n/a" }, route: { proxies: [], refusals: {}, recorded: {}, running: {}, proxiedOnly: false },
    reminders: { joined, serverUrl: joined ? "https://server.example.net" : "", unknown: false, items: [], muted: [] }, releaseNotice: { version: "9.9.9", url: "https://github.com/GeiserX/CashPilot/releases" }, notReady: names,
  };
  const settings = { collectors: [], config, ipChecks: { enabled: true, lists: [], geo: { present: false, ageSeconds: null, rows: null } },
    environment: rows.map(({ key, secret }) => ({ key, secret, label: key, value: secret ? "" : "1", saved: secret ? true : undefined, source: "config.json", readOnly: ["fleetApiKey", "fleetUiUrl", "dataDir", "runtimeProvider"].includes(key), help: "" })) };
  const checked = { facts: { supported: true }, runtime, runtimeNotice: null, steps: [{ id: "a3", state: "needs_you", title: "Install Docker Desktop", text: "", action: { kind: "elevated", op: "docker-install" } }], setupFinished: false };
  const helper = { installed: true, running: true, label: "helper", version: "2.3.0", sameVersion: false };
  const language = { preference: "", active: "en", system: "en", languages: [{ code: "en", name: "English" }, { code: "es", name: "Español" }] };
  const answers = {
    GetAppState: () => state, GetSettingsState: () => settings, SaveSettings: () => settings, HostCheck: () => checked,
    // The three writes of the first run.
    StartAsLead: () => { config.mode = "lead"; }, CompleteOnboarding: () => { config.firstRunComplete = true; },
    JoinCashPilot: ({ url }) => { config.mode = "follower"; return { ok: true, outcome: "connected", serverUrl: url, message: "" }; },
    BackgroundHelperStatus: () => helper, GetLanguageState: () => language, SetLanguage: () => language,
  };
  const mine = { slug: "custom-mine", name: "Mine", image: "example/mine:1", env: [{ key: "LOGIN", value: "", secret: true, isSet: true }], command: "", dataPath: "/data", memLimit: "", volume: "mine-data", warnings: [] };
  Object.assign(answers, { ListCustomServices: () => [mine], SaveCustomService: () => mine });
  const refused = (window.refused = []);
  let bare = 0;
  window.answers = new Proxy({}, { get: (_, name) => async (...args) => structuredClone(answers[name]?.(...args) ?? null) });
  window.onQuestion = () => true;
  const q = (selector) => document.querySelector(selector);
  // Without the mark of a chosen tile: it is the same control.
  const text = (node) => (node?.textContent ?? "").replace(/\s+/g, " ").replace("✓", "").trim();
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const quiet = async () => { await wait(60); for (let i = 0; i < 50 && q("main[inert]"); i++) await wait(20); };
  const CONTROLS = "button, select, summary, input:not([readonly]), textarea:not([readonly]), a[href]";
  // The same control after the page is drawn again: what it is, its place, and its number there.
  const id = (node) => {
    const data = Object.entries(node.dataset).filter(([key]) => !["initial", "seen"].includes(key)).map((pair) => pair.join("="));
    return [node.localName, node.id, node.name, node.type, ...data, ["select", "input"].includes(node.localName) ? "" : text(node).slice(0, 60)].filter(Boolean).join(" ");
  };
  // An answer of the app's own question is no control of the page.
  const controls = () => {
    const seen = new Map();
    return [...document.querySelectorAll(CONTROLS)].filter((node) => node.checkVisibility() && !node.closest("dialog.question, #toast-stack, [inert]")).map((node) => {
      const name = id(node);
      seen.set(name, (seen.get(name) ?? 0) + 1);
      return [seen.get(name) > 1 ? `${name} (${seen.get(name)})` : name, node];
    });
  };
  // Every open field gets a value, as a user fills in a form before its button. A search is
  // no form: it would hide the rows.
  const fill = () => {
    for (const [, node] of controls()) {
      if (node.disabled || node.value || !["input", "textarea"].includes(node.localName) || ["checkbox", "radio", "file", "search"].includes(node.type)) continue;
      node.value = node.type === "date" ? "2026-01-02" : node.type === "number" ? "1" : node.type === "url" || /url/i.test(id(node)) ? "https://example.net" : "a1";
      node.dispatchEvent(new Event("input", { bubbles: true }));
      node.dispatchEvent(new Event("change", { bubbles: true }));
    }
  };
  const use = (node, value) => {
    if (node.localName === "select") node.value = [...node.options].find((one) => one.value !== node.value)?.value ?? node.value;
    else if (node.localName !== "input" && node.localName !== "textarea" || ["checkbox", "radio"].includes(node.type)) return node.click();
    else if (node.type === "file") {
      const chosen = new DataTransfer();
      chosen.items.add(new File(["a1"], "a1.txt"));
      node.files = chosen.files;
    } else node.value = value ?? (node.type === "date" ? "2026-02-03" : `${node.value}2`);
    node.dispatchEvent(new Event("input", { bubbles: true }));
    node.dispatchEvent(new Event("change", { bubbles: true }));
  };
  // Off, with a reason of its own: as its title, or as the line that it names.
  const saysWhy = (node) => (node.title && node.title !== node.getAttribute("aria-label")) || text(document.getElementById(node.getAttribute("aria-describedby") ?? ""));
  const heading = () => text(q("main h1"));
  (async () => {
    for (let i = 0; i < 500 && !q("main h1"); i++) await wait(10);
    // No step of the first run leads back to its start: each path has a page of its own.
    if (!finished) {
      const all = [...refused];
      for (const name of path) {
        fill();
        const node = controls().find(([mine]) => mine === name)?.[1];
        if (!node || node.disabled) throw Error(`${name} cannot be used on ${heading()}`);
        use(node);
        await quiet();
      }
      all.push(...refused);
      const here = controls();
      return { page: heading(), over: Boolean(q(".topnav")), refused: all, off: here.filter(([, node]) => node.disabled && !saysWhy(node)).map(([name]) => name), next: here.filter(([, node]) => !node.disabled).map(([name]) => name) };
    }
    const openIt = async () => {
      document.querySelectorAll("dialog[open]").forEach((one) => one.close());
      q('.topnav [data-view="dashboard"]').click();
      await quiet();
      for (const step of open) {
        if (!q(step)) throw Error(`no ${step} on ${heading()}`);
        q(step).click();
        await quiet();
        // What an earlier step chose stays: the filter and the search of the Catalog, and the
        // categories of the wizard. Every row and tile is there again without it.
        if (q("#catalog-search")?.value) use(q("#catalog-search"), "");
        q('[data-filter="all"]:not(.active)')?.click();
        while (q('[data-category][aria-pressed="false"]')) q('[data-category][aria-pressed="false"]').click();
        await quiet();
      }
    };
    await openIt();
    const page = heading();
    const opening = new Set(refused.splice(0));
    const found = [], off = [], pages = new Set();
    const known = new Set(controls().map(([name]) => name));
    const todo = controls().map(([name]) => [name]);
    const used = [];
    while (todo.length > 0) {
      const path = todo.shift();
      await openIt();
      let node;
      for (const name of path) {
        if (node) { use(node); await quiet(); }
        fill();
        node = controls().find(([mine]) => mine === name)?.[1];
        if (!node) break;
      }
      if (!node) { found.push(`${path.join(" > ")}: is not there a second time`); continue; }
      if (node.disabled) {
        if (!saysWhy(node)) off.push(path.at(-1));
        continue;
      }
      refused.length = 0;
      use(node);
      await quiet();
      used.push(path.at(-1));
      const elsewhere = heading() !== page;
      if (elsewhere) pages.add(heading());
      for (const command of new Set(refused)) {
        if (!(reads.includes(command) && (elsewhere || opening.has(command)))) found.push(`${path.join(" > ")}: ${command}`);
      }
      if (elsewhere) continue;
      // A control that was on before can be off now.
      for (const [name, one] of controls()) if (one.disabled && !saysWhy(one)) off.push(`${path.join(" > ")}: ${name}`);
      // What came up after it is used as well, three steps deep at most.
      for (const [name] of controls()) if (!known.has(name) && path.length < 3) { known.add(name); todo.push([...path, name]); }
    }
    return { page, found, off, used, pages: [...pages], opened: [...opening].filter((one) => !reads.includes(one)) };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: `${error} ${error.stack}` }); });
}

const nav = (view) => [`.topnav [data-view="${view}"]`];
const pages = {
  Dashboard: [], Catalog: nav("catalog"), Fleet: nav("fleet"), Activity: nav("activity"), Security: nav("security"), Settings: nav("settings"),
  Import: [...nav("settings"), 'main [data-view="import"]'], Runtime: [".topbar-runtime"], Wizard: ['.topbar [data-view="wizard"]'],
};
// The state of a folder that an earlier version left can differ in these two ways.
const cases = {
  ...Object.fromEntries(Object.entries(pages).map(([name, open]) => [name, { open }])),
  "Dashboard, with Docker": { open: [], docker: true },
  "Dashboard, joined to a server": { open: [], joined: true }, "Settings, joined to a server": { open: nav("settings"), joined: true },
  ...Object.fromEntries(SERVICES.map(({ name, slug }) => [`Setup, ${name}`, { open: [...nav("catalog"), `[data-catalog-open="${slug}"] [data-catalog-open-name]`] }])),
};
const reads = READS.map((name) => TABLE.get(name).rust);
const reached = new Set();
const headings = new Set();
await checkPages("offered DOM", cases, async (name, options) => {
  const { error, page, found, off, used, pages: others, opened } = await openPage(scenario, { ...options, names: NAMES, rows: ROWS, reads, services: SERVICES }, { script: withCommands(PERMITTED) });
  assert.equal(error, undefined);
  headings.add(page);
  others.forEach((one) => reached.add(one));
  // found: the control and the command it asked for. off: no reason is given.
  assert.deepEqual({ found, off, opened }, { found: [], off: [], opened: [] });
  assert.ok(used.length > 5, `${name}: only ${used.length} controls were used`);
});
// The first run, from the welcome to the Dashboard: each control of each step, once.
await checkPages("offered DOM", { "the first run": [] }, async () => {
  const steps = new Set(), done = new Set(), todo = [[]];
  let ends = 0;
  while (todo.length > 0) {
    const many = await Promise.all(todo.splice(0, 2).map(async (path) => [path, await openPage(scenario, { open: [], finished: false, path, names: NAMES, rows: ROWS, reads, services: SERVICES }, { script: withCommands(PERMITTED) })]));
    for (const [path, { error, page, over, refused, off, next }] of many) {
      assert.deepEqual({ error, off, refused: over ? [] : refused }, { error: undefined, off: [], refused: [] }, `${path.join(" > ")} on ${page}`);
      if (over) { ends++; continue; }
      steps.add(page);
      for (const name of next) {
        const mine = `${page}: ${name}`;
        if (done.has(mine)) continue;
        done.add(mine);
        todo.push([...path, name]);
      }
    }
  }
  assert.ok(steps.size >= 5, `the steps: ${[...steps].join(", ")}`);
  assert.ok(ends > 0, "a new user reaches the Dashboard");
});
// A page that a control leads to is a case above.
assert.deepEqual([...reached].filter((page) => !headings.has(page)), [], "every page that can be reached is a case");
