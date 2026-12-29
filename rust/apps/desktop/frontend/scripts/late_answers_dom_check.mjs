// Run it with: node scripts/run_dom_checks.mjs late_answers
//
// THE RULES
// 1. A read counts while it is the last one of its kind and its page was not left. An
//    answer or an error that does not count changes nothing: no data, no button, no message.
// 2. No answer replaces what the user typed.
//
// The real pages with a stand-in for Rust. A case holds the answers of a command and
// gives them in the order it wants. Each one returns what the user then sees.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { checkPages, openPage } from "./app_page.mjs";
import { READS, TABLE } from "./fake_tauri.mjs";

function scenario(name) {
  const noCap = { enabled: false, capBytes: 0, thresholdPct: 90, resetDay: 0, usedBytes: 0, periodStart: "", cappedAt: "", capReason: "" };
  const service = {
    slug: "honeygain", name: "Honeygain", category: "bandwidth", status: "active", website: "", description: "", shortDescription: "", manualOnly: false, requirements: {},
    docker: { image: "example/honeygain:1", env: [{ key: "EMAIL", label: "Email", required: true }], volumes: [], ports: [] },
  };
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead", sessionConsent: {} }, services: [service],
    deployments: [1, 2].map((n) => ({ slug: "honeygain", containerId: `honeygain012${n}`, name: `cashpilot-honeygain-${n}`, image: "example/honeygain:1", status: "running", runtime: "docker", cpuPercent: 0, memoryMb: 0, instances: 1 })).slice(0, 1),
    copies: { honeygain: [{ slug: "honeygain", instance: 2, containerId: "honeygain0122", name: "cashpilot-honeygain-2", image: "example/honeygain:1", status: "running", runtime: "docker", cpuPercent: 0, memoryMb: 0 }] },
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
  const summary = { displayCurrency: "USD", today: 0, month: 0, points: [], todayChange: 0, monthChange: 0, total: 0 };
  const linux = { platform: "linux", available: true, installed: true, network: "connected", fence: "held", blocked: 0, fraction: -1, apps: [],
    cost: { memoryGb: 6, cores: 2, diskGb: 100, downloadGb: 8 } };
  const answers = {
    SecureVMStatus: () => ({ ...linux }),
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
  const asked = new Set();
  const events = {};
  window.onListen = (event, send) => { events[event] = send; };
  window.answers = new Proxy({}, { get: (_, command) => async (...args) => {
    asked.add(command);
    if (held[command]) return new Promise((works, fails) => { held[command].push({ works, fails, args }); });
    return answers[command]?.(...args) ?? null;
  } });
  window.onQuestion = () => true;
  // The start has a note. The page says that it showed the note, and what was on the screen then.
  const noted = [];
  if (name.startsWith("Note: ")) {
    window.start = () => ({ state: "done", reason: "ok", detail: name.endsWith("no note") ? "" : "news of the update" });
    answers.StartNoteShown = () => { noted.push(document.querySelector(".start-note")?.textContent ?? "no note"); };
    state.config.firstRunComplete = !name.endsWith("first run");
  }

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
    if (button.disabled || button.closest("[inert]")) throw Error(`${selector} is disabled`);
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
  const redraw = async (view = "fleet") => {
    q(`[data-view="${view}"]`).click();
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
    type(`${LIST} `); // a change ends the Check, and the button is free again
    type(LIST);
    const newer = await check();
    await answer(older, newer);
    return [...await box(), said("older"), said("newer")];
  };

  // A page that cannot be read, twice, and then can.
  const pageError = async (view, command, ready) => {
    await until(() => q(`[data-view="${view}"]`), "the app");
    const error = () => {
      const text = q('main:not([inert]) [role="alert"]');
      return [text?.textContent, document.activeElement === text, q('.topnav [aria-current="page"]')?.dataset.view, said("the page")];
    };
    (await reads(command, () => q(`[data-view="${view}"]`).click())).fails("the page");
    await settle();
    const first = error();
    (await reads(command, () => click("[data-page-retry]"))).fails("still not");
    await settle();
    const second = error();
    held[command] = null;
    click("[data-page-retry]");
    await until(() => q(ready), "the page");
    return [...first, ...second, Boolean(q("[data-page-error]"))];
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
  // [the choice that is marked, whether it can be changed, "Saving…", "Unknown", Try again]
  const card = async () => {
    await settle();
    const choices = [...document.querySelectorAll("[data-ip-checks]")];
    const note = q("#ip-checks-slot + [role=status]")?.textContent;
    return [choices.find((one) => one.checked)?.value ?? "", choices.every((one) => !one.disabled && !one.closest("[inert]")), note === "Saving\u2026", q("[data-ip-checks-status]").textContent === "Unknown", Boolean(q("[data-ip-checks-read]"))];
  };
  const pickIP = (value) => {
    const input = q(`[data-ip-checks][value="${value}"]`);
    if (input.disabled || input.closest("[inert]")) return;
    input.checked = true;
    input.dispatchEvent(new Event("change", { bubbles: true }));
  };
  const saveIP = (value) => reads("SaveSettings", () => pickIP(value));

  const set = (selector, value) => {
    q(selector).value = value;
    q(selector).dispatchEvent(new Event("input", { bubbles: true }));
  };
  const typeName = (name) => set('[data-custom-field="name"]', name);
  const editorName = () => q('[data-custom-field="name"]')?.value ?? "closed";
  const editCustom = async () => {
    await open("catalog", "[data-custom-new]");
    click('[data-custom-edit="custom-box"]');
    typeName("mine");
  };
  const proxyName = () => q('[data-proxy-field="name"]')?.value ?? "closed";
  const importText = async (text) => {
    await open("settings", '[data-view="import"]');
    await open("import", "#import-preview-btn");
    set("#import-paste", text);
  };
  const payouts = async () => {
    await open("catalog", '[data-service="honeygain"]');
    click('[data-service="honeygain"]');
    await until(() => q("[data-record-payout]"), "the cash-outs");
    q(".payout-record").open = true;
    set('[data-payout-field="amount"]', "5");
  };
  const paid = (id, amount, method = "") => ({ id, platform: "honeygain", amount, currency: "USD", method, paidOn: "2026-01-01", fxRateUsd: 1, createdAt: "" });
  const today = () => q(".stats-grid, main").textContent.match(/(?:111|222|333)/g)?.[0] ?? "";
  const total = (n) => ({ ...summary, total: 1, totalKnown: true, today: n });
  const log = (n) => q(`[data-row-action="logs"]${n > 1 ? `[data-copy="${n}"]` : ":not([data-copy])"}`);
  const output = () => q("#service-output").textContent;
  const vm = '[data-securevm-action="undo-ask"]';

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

  const threePages = async () => {
    const before = [...noted];
    await open("catalog", "#catalog-search");
    await open("settings", "#save-settings");
    return [before, noted];
  };
  const cases = {
    "Note: shown once, however often it is drawn": threePages,
    "Note: no note": threePages,
    // It has no place for it, so the note comes again when the app is open.
    async "Note: first run"() {
      await settle();
      return [Boolean(q(".start-note")), noted];
    },
    "Check: newer works, older works": () => twoChecks(async (older, newer) => { newer.works(found(3)); await settle(); older.works(found(2)); }),
    "Check: older works, newer works": () => twoChecks(async (older, newer) => { older.works(found(2)); await settle(); newer.works(found(3)); }),
    "Check: newer fails, older works": () => twoChecks(async (older, newer) => { newer.fails("newer"); await settle(); older.works(found(2)); }),
    "Check: older works, newer fails": () => twoChecks(async (older, newer) => { older.works(found(2)); await settle(); newer.fails("newer"); }),
    "Check: older fails, newer works": () => twoChecks(async (older, newer) => { older.fails("older"); await settle(); newer.works(found(3)); }),
    "Check: newer works, older fails": () => twoChecks(async (older, newer) => { newer.works(found(3)); await settle(); older.fails("older"); }),
    async "Check: an older answer leaves the button of a newer one alone"() {
      await paste();
      const older = await check();
      type(`${LIST}2`);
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
      const again = await check();
      const adding = await reads("AddProxyList", () => click("[data-proxy-list-add]"));
      again.fails("newer");
      await redraw();
      const during = Boolean(q("[data-proxy-list]").inert);
      adding.fails("the add");
      return [during, said("newer"), ...await box()];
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
    async "Activity: the page is read after a change, but it was left"() {
      await open("activity", "#activity-toggle");
      const change = await reads("SetActivityEnabled", () => {
        q("#activity-toggle").checked = false;
        q("#activity-toggle").dispatchEvent(new Event("change"));
      });
      await open("catalog", "#catalog-search");
      set("#catalog-search", "honey");
      answers.GetActivity = () => Promise.reject("older");
      change.works(activity);
      await settle();
      return [q("#catalog-search")?.value ?? "gone", said("older")];
    },
    "page error: Fleet": () => pageError("fleet", "GetFleetState", "#fleet-name"),
    "page error: Activity": () => pageError("activity", "GetActivity", "#activity-toggle"),
    "page error: Settings": () => pageError("settings", "GetSettingsState", "#mode-card"),
    async "page error: a page that was left before its error"() {
      const read = await reads("GetFleetState", () => q('[data-view="fleet"]').click());
      await open("catalog", "#catalog-search");
      set("#catalog-search", "honey");
      read.fails("older");
      await settle();
      return [q("#catalog-search")?.value ?? "gone", said("older")];
    },
    async "typed: a page on screen that cannot be read again"() {
      await open("fleet", "#fleet-name");
      set("#fleet-name", "one");
      (await reads("GetFleetState", () => click('[data-view="fleet"]'))).fails("the page");
      await settle();
      return [q("#fleet-name")?.value ?? "gone", Boolean(q("main").inert), said("the page")];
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
    async "IP checks: a save that runs"() {
      await open("settings", "[data-ip-checks]");
      const one = await saveIP("off");
      pickIP("local");
      const during = await card();
      await redraw("settings");
      const again = await card(); // the page reads "local", the save knows better
      answers.GetSettingsState = () => settings("off");
      one.works(settings("off"));
      return [during, again, await card(), one.all.map(({ args }) => args[0].ipChecks), held.SaveSettings.length];
    },
    async "IP checks: a page read that is older than the save"() {
      await open("settings", "[data-ip-checks]");
      const page = await reads("GetSettingsState", () => click('[data-view="settings"]'));
      answers.GetSettingsState = answers.SaveSettings = () => settings("off");
      held.SaveSettings = held.GetSettingsState = null;
      pickIP("off");
      await settle();
      page.works(settings("local"));
      return card();
    },
    async "IP checks: Check again reads the older state while the save ends"() {
      await open("settings", "[data-ip-checks]");
      const one = await saveIP("off");
      await new Promise((resolve) => setTimeout(resolve, 46_000));
      const older = await reads("GetSettingsState", () => click("[data-check-again]"));
      answers.GetSettingsState = () => settings("off");
      held.GetSettingsState = null;
      // The page is read again, and between two of its reads the older answer comes.
      const helper = await reads("BackgroundHelperStatus", () => one.works(settings("off")));
      held.BackgroundHelperStatus = null;
      older.works(settings("local"));
      await settle();
      helper.works({ installed: false, running: false });
      return card();
    },
    async "IP checks: a save that fails"() {
      await open("settings", "[data-ip-checks]");
      const one = await saveIP("off");
      const again = await reads("GetSettingsState", () => one.fails("the save"));
      const waiting = await card();
      again.works(settings("local"));
      return [waiting, await card(), said("the save")];
    },
    async "IP checks: a save and the read after it fail"() {
      await open("settings", "[data-ip-checks]");
      const one = await saveIP("off");
      (await reads("GetSettingsState", () => one.fails("the save"))).fails("the read");
      const unknown = await card();
      const again = await reads("GetSettingsState", () => click("[data-ip-checks-read]"));
      again.works(settings("off"));
      return [unknown, await card()];
    },
    async "IP checks: a newer page after the save that failed"() {
      await open("settings", "[data-ip-checks]");
      const one = await saveIP("off");
      const older = await reads("GetSettingsState", () => one.fails("the save"));
      const newer = await reads("GetSettingsState", () => click('[data-view="settings"]'));
      newer.works(settings("off"));
      await settle();
      older.works(settings("local"));
      return card();
    },
    async "IP checks: a save that fails on another page"() {
      await open("settings", "[data-ip-checks]");
      const one = await saveIP("off");
      await open("catalog", "#catalog-search");
      one.fails("the save");
      await settle();
      const told = said("the save");
      await open("settings", "[data-ip-checks]");
      return [told, await card()];
    },
    async "typed: Settings is drawn again while a restore form is open"() {
      answers.ChooseRestoreFile = () => ({ token: "t", file: "box.enc", slug: "honeygain", service: "Honeygain", known: true, ok: true, creates: [], runsOn: [], container: "box" });
      await open("settings", "#restore-choose");
      click("#restore-choose");
      await until(() => q("[name=passphrase]"), "the restore form");
      set("[name=passphrase]", "a phrase");
      await redraw("settings");
      return [q("[name=passphrase]")?.value ?? "gone"];
    },
    async "Settings: a page that cannot be read gives the button back"() {
      await open("settings", '[data-mode-action="firewall-cleanup"]');
      answers.GetSettingsState = () => Promise.reject("the page");
      click('[data-mode-action="firewall-cleanup"]');
      await settle();
      return [q('[data-mode-action="firewall-cleanup"]').disabled, said("the page")];
    },
    async "Settings: the file picker fails on another page"() {
      await open("settings", "#restore-choose");
      const pick = await reads("ChooseRestoreFile", () => click("#restore-choose"));
      await open("catalog", "#catalog-search");
      pick.fails("older");
      await settle();
      return [said("older")];
    },
    async "proxies: an overtaken read leaves a running Check alone"() {
      await paste();
      answers.DeployProxiedCopy = () => Promise.reject("the copy");
      const seen = [];
      for (const answer of [(read) => read.works(proxies("older")), (read) => read.fails("older")]) {
        q("[data-proxy-run-service]").value = "honeygain";
        q("[data-proxy-run-proxy]").value = "1";
        const after = await reads("GetProxiesState", () => click("[data-proxy-run-deploy]"));
        const newer = await reads("GetProxiesState", () => click('[data-view="fleet"]'));
        newer.works(proxies("newer"));
        await settle();
        const running = await check();
        const panel = q(".proxies-panel");
        answer(after);
        await settle();
        seen.push(panel === q(".proxies-panel"), q("[data-proxy-list-check]").disabled, ...see("newer", "older"), said("older"));
        running.works(found(1));
        await settle();
        seen.push(...await box());
      }
      return seen;
    },
    async "Check: the page is drawn again while it runs"() {
      await paste();
      const one = await check();
      await redraw();
      const during = await box();
      one.works(found(2));
      return [...during, ...await box()];
    },
    async "Check: Cancel while the page cannot be read"() {
      await paste();
      const one = await check();
      hold("GetFleetState");
      click("[data-proxy-list-cancel]");
      const closed = !q("[data-proxy-list-form]");
      one.works(found(2));
      await settle();
      click("[data-proxy-list-open]");
      return [closed, ...await box()];
    },
    async "Check: the page was left and opened again"() {
      await paste();
      const one = await check();
      await open("catalog", "#catalog-search");
      await open("fleet", "[data-proxy-list-open]");
      click("[data-proxy-list-open]");
      type(LIST);
      one.works(found(2));
      return [...await box(), q('[data-proxy-list-field="text"]').value];
    },
    "Activity: closed and opened in the moment of the answer": async () => {
      const seen = new Set();
      await open("activity", row);
      for (let wait = 0; wait < 9; wait++) {
        const older = await reads("GetActivityDetail", () => click(row));
        held.GetActivityDetail = [];
        older.works(detail(1111));
        for (let i = 0; i < wait; i++) await null;
        click(row);
        click(row);
        await settle();
        seen.add(see("1111")[0]);
        click(row);
      }
      return [...seen];
    },
    async "Activity: the days change while a row is read"() {
      await open("activity", row);
      const read = await reads("GetActivityDetail", () => click(row));
      set("#activity-days", "7");
      q("#activity-days").dispatchEvent(new Event("change", { bubbles: true }));
      await settle();
      read.works(detail(1111));
      await settle();
      return [q(row).getAttribute("aria-expanded"), ...see("1111")];
    },
    async "Activity: other days that cannot be read"() {
      await open("activity", row);
      await reads("GetActivityDetail", () => click(row));
      set("#activity-days", "7");
      const read = await reads("GetActivity", () => q("#activity-days").dispatchEvent(new Event("change", { bubbles: true })));
      read.fails("not now");
      await settle();
      const shown = [said("not now"), q("#activity-days").value, q(row).getAttribute("aria-expanded")];
      // The next read asks for the days that the page shows.
      const asked = [];
      answers.GetActivity = (days) => { asked.push(days); return activity; };
      held.GetActivity = null;
      await redraw("activity");
      return [...shown, ...asked];
    },
    async "Activity: Docker changes before the page is read again"() {
      await open("activity", row);
      await open("catalog", "#catalog-search");
      const read = await reads("GetActivity", () => click('[data-view="activity"]'));
      state.runtime = { ...state.runtime, available: false, reason: "stopped" };
      events["earnings:changed"](null);
      await settle();
      const earlier = Boolean(q(row));
      read.fails("not now");
      await settle();
      return [earlier, Boolean(q("[data-page-error]"))];
    },
    async "Activity: a row that was open when the page was left"() {
      await open("activity", row);
      const read = await reads("GetActivityDetail", () => click(row));
      await open("catalog", "#catalog-search");
      read.works(detail(1111));
      await open("activity", row);
      return [q(row).getAttribute("aria-expanded"), ...see("1111")];
    },
    async "typed: Catalog, a new service while an older list comes"() {
      await editCustom();
      const save = '[data-custom-save]';
      answers.SaveCustomService = () => custom("mine")[0];
      const older = await reads("ListCustomServices", () => click(save));
      click('[data-custom-edit="custom-box"]');
      const newer = await reads("ListCustomServices", () => click(save));
      newer.works(custom("mine"));
      await settle();
      click("[data-custom-new]");
      typeName("the next one");
      older.works(custom("older box"));
      await settle();
      return [editorName(), ...see("older box")];
    },
    async "typed: the Catalog search while a list comes"() {
      const list = await reads("ListCustomServices", () => void open("catalog", "#catalog-search"));
      q("#catalog-search").focus();
      set("#catalog-search", "honey");
      q("#catalog-search").setSelectionRange(2, 2);
      // The page has no list yet, so it asked again as it was drawn for the search.
      held.ListCustomServices.at(-1).works(custom("newer box"));
      list.works(custom("older box"));
      await settle();
      return [q("#catalog-search").value, document.activeElement === q("#catalog-search"), q("#catalog-search").selectionStart, ...see("newer box")];
    },
    async "Catalog: a list that fails is read again"() {
      (await reads("ListCustomServices", () => void open("catalog", "#catalog-search"))).fails("the list");
      await settle();
      const failed = see("the list", "first box");
      held.ListCustomServices = null;
      await open("fleet", "#fleet-name");
      await open("catalog", "#catalog-search");
      return [...failed, ...see("the list", "first box")];
    },
    async "typed: Import after the page was left"() {
      await importText("older: {}");
      const older = await reads("PreviewImport", () => click("#import-preview-btn"));
      await open("catalog", "#catalog-search");
      await importText("newer: {}");
      older.works(preview("older app"));
      await settle();
      return [q("#import-paste").value, ...see("older app")];
    },
    async "typed: Import while a preview runs"() {
      await importText("older: {}");
      const seen = [];
      for (const [answer, change] of [
        [(read) => read.works(preview("older app")), () => set("#import-paste", "newer: {}")],
        [(read) => read.fails("older"), () => q("#import-source").dispatchEvent(new Event("change", { bubbles: true }))],
        [(read) => read.works(preview("older app")), () => q("#import-files").dispatchEvent(new Event("change", { bubbles: true }))],
      ]) {
        const read = await reads("PreviewImport", () => click("#import-preview-btn"));
        change();
        answer(read);
        await settle();
        seen.push(q("#import-paste").value, ...see("older app"), said("older"));
      }
      return seen;
    },
    async "Import: an older file cannot be read"() {
      await importText("");
      const files = new DataTransfer();
      files.items.add(new File(["x"], "older.yml"));
      q("#import-files").files = files.files;
      let fail;
      File.prototype.arrayBuffer = () => new Promise((_, no) => { fail = no; });
      click("#import-preview-btn");
      await settle();
      q("#import-files").value = "";
      set("#import-paste", "newer: {}");
      answers.PreviewImport = () => preview("newer app");
      click("#import-preview-btn");
      await settle();
      fail("older");
      await settle();
      return [...see("newer app"), said("older.yml")];
    },
    async "Import: a text that changed while its file is read is not sent"() {
      await importText("");
      const files = new DataTransfer();
      files.items.add(new File(["x"], "older.yml"));
      q("#import-files").files = files.files;
      let ready;
      File.prototype.arrayBuffer = () => new Promise((yes) => { ready = yes; });
      hold("PreviewImport");
      click("#import-preview-btn");
      await settle();
      set("#import-paste", "newer: {}");
      ready(new TextEncoder().encode("x").buffer);
      await settle();
      return [held.PreviewImport.length, q("#import-paste").value];
    },
    async "cash-outs: an older list"() {
      await payouts();
      answers.RecordPayout = () => paid(1, 5);
      const older = await reads("ListPayouts", () => click("[data-record-payout]"));
      const closed = q('[data-payout-field="amount"]').value; // a form of its own for the next one
      q(".payout-record").open = true;
      set('[data-payout-field="amount"]', "6");
      const newer = await reads("ListPayouts", () => click("[data-record-payout]"));
      newer.works([paid(1, 5, "newer")]);
      await settle();
      older.works([paid(1, 5, "older")]);
      await settle();
      return [closed, ...see("newer", "older")];
    },
    async "Dashboard: a summary that comes after the page"() {
      await payouts();
      answers.RecordPayout = () => paid(1, 5);
      const late = await reads("GetEarningsSummary", () => click("[data-record-payout]"));
      hold("GetAppState");
      await open("dashboard", "#refresh");
      late.works(total(222));
      await settle();
      return [today()];
    },
    async "cash-outs: the keyboard closes the form"() {
      answers.ListPayouts = () => [paid(1, 5), paid(2, 6)];
      await payouts();
      set('[data-payout-field="amount"]', "");
      answers.ListPayouts = () => [paid(2, 6)];
      click('[data-remove-payout="1"]');
      await settle();
      const form = q(".payout-record");
      const kept = form.open;
      q(".payout-record summary").click(); // Enter: no pointer event, and the focus stays
      await settle();
      return [kept, q(".payout-record").open, q(".payout-record") === form];
    },
    async "Dashboard: an older summary"() {
      await payouts();
      answers.RecordPayout = () => paid(1, 5);
      const older = await reads("GetEarningsSummary", () => click("[data-record-payout]"));
      state.summary = total(222);
      await open("dashboard", "#refresh");
      const full = today();
      older.works(total(111));
      await settle();
      hold("GetAppState");
      await open("catalog", "#catalog-search");
      await open("dashboard", "#refresh");
      return [full, today()];
    },
    async "Dashboard: an older full state"() {
      await payouts();
      answers.RecordPayout = () => paid(1, 5);
      const summaryRead = await reads("GetEarningsSummary", () => click("[data-record-payout]"));
      summaryRead.works(total(222));
      await settle();
      const older = await reads("GetAppState", () => void open("dashboard", "#refresh"));
      await open("catalog", '[data-service="honeygain"]');
      answers.GetEarningsSummary = () => total(333);
      held.GetEarningsSummary = null;
      await payouts();
      click("[data-record-payout]");
      await settle();
      older.works({ ...structuredClone(state), summary: total(111) });
      await settle();
      hold("GetAppState");
      await open("dashboard", "#refresh");
      return [today()];
    },
    async "Dashboard: two logs"() {
      await open("dashboard", "#refresh");
      const older = await reads("GetLogs", () => log(1).click());
      const newer = await reads("GetCopyLogs", () => log(2).click());
      newer.works("newer line");
      await settle();
      older.works("older line");
      await settle();
      const works = output();
      const failing = await reads("GetCopyLogs", () => log(2).click());
      (await reads("GetLogs", () => log(1).click())).works("newest line");
      await settle();
      failing.fails("older");
      await settle();
      return [works.includes("newer line"), works.includes("older"), output().includes("newest line"), output().includes("older")];
    },
    async "Dashboard: a log after the page was left"() {
      await open("dashboard", "#refresh");
      const older = await reads("GetLogs", () => log(1).click());
      await open("catalog", "#catalog-search");
      await open("dashboard", "#refresh");
      older.works("older line");
      await settle();
      return [output()];
    },
    async "Security: a status that fails on another page"() {
      await open("security", vm);
      const older = await reads("SecureVMStatus", () => click('[data-view="security"]'));
      await open("catalog", "#catalog-search");
      older.fails("older");
      await settle();
      return [said("older")];
    },
    async "Security: the Undo question is closed before its plan"() {
      await open("security", vm);
      const seen = [];
      for (const close of [() => click('[data-securevm-action="undo-cancel"]'), async () => {
        await open("catalog", "#catalog-search");
        await open("security", vm);
      }]) {
        const plan = await reads("SecureVMUndoPlan", () => click(vm));
        await settle();
        await close();
        await settle();
        plan.fails("older");
        await settle();
        seen.push(Boolean(q(vm)), said("older"));
      }
      return seen;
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
    async "Fleet: an added list is the one on show"() {
      await paste();
      (await check()).works(found(2));
      await settle();
      click("[data-proxy-new]");
      set('[data-proxy-field="name"]', "mine");
      const proxiesRead = answers.GetProxiesState;
      answers.GetProxiesState = () => Promise.reject("the list");
      await redraw();
      answers.GetProxiesState = proxiesRead;
      await redraw();
      return [proxyName(), q('[data-proxy-list-field="text"]').value === LIST, ...await box()];
    },
    async "Fleet: Edit after a draw that was given up"() {
      await open("fleet", "[data-proxy-edit]");
      const older = await reads("GetProxiesState", () => click('[data-view="fleet"]'));
      answers.GetFleetState = () => Promise.reject("the page");
      await redraw();
      older.works(proxies("older"));
      await settle();
      click("[data-proxy-edit]");
      return [proxyName(), ...see("first", "older")];
    },
    async "typed: an editor that is opened again after its save"() {
      await editCustom();
      typeName("renamed");
      answers.SaveCustomService = () => custom("renamed")[0];
      const list = await reads("ListCustomServices", () => click("[data-custom-save]"));
      click('[data-custom-edit="custom-box"]');
      const seen = [editorName()];
      list.works(custom("renamed"));
      await settle();
      seen.push(editorName());
      await open("fleet", "[data-proxy-edit]");
      click("[data-proxy-edit]");
      set('[data-proxy-field="name"]', "renamed");
      answers.SaveProxy = () => proxies("renamed").proxies[0];
      const page = await reads("GetProxiesState", () => click("[data-proxy-save]"));
      click("[data-proxy-edit]");
      seen.push(proxyName());
      page.works(proxies("renamed"));
      await settle();
      return [...seen, proxyName()];
    },
    async "typed: Import, a row while another preview runs"() {
      await importText("services: {}");
      const rows = () => {
        const found = preview("the app");
        found.rows[0].fields = [{ key: "EMAIL", label: "Email", secret: false, required: false, state: "missing", pattern: "" }];
        return found;
      };
      (await reads("PreviewImport", () => click("#import-preview-btn"))).works(rows());
      await settle();
      const again = await reads("PreviewImport", () => click("#import-preview-btn"));
      set(".import-extra", "mine");
      click(".import-pick");
      again.works(rows());
      await settle();
      return [q(".import-extra").value, q(".import-pick").checked];
    },
    async "typed: Settings, a variable while the IP checks fail"() {
      const key = { key: "upstreamKey", label: "Key", value: "", source: "", secret: true, saved: false, readOnly: false, help: "" };
      answers.GetSettingsState = () => ({ ...settings("local"), environment: [key] });
      await open("settings", "[data-ip-checks]");
      set("[data-setting]", "mine");
      const saving = await saveIP("off");
      saving.fails("the save");
      await settle();
      return [q("[data-setting]").value, await card()];
    },
    async "typed: a restore while another file is chosen"() {
      answers.ChooseRestoreFile = () => ({ token: "t", file: "box.enc", slug: "honeygain", service: "Honeygain", known: true, ok: true, creates: [], runsOn: [], container: "box" });
      await open("settings", "#restore-choose");
      click("#restore-choose");
      await until(() => q("[name=passphrase]"), "the restore form");
      set("[name=passphrase]", "a phrase");
      const seen = [];
      for (const answer of [(one) => one.works(null), (one) => one.fails("the file")]) {
        answer(await reads("ChooseRestoreFile", () => click("#restore-choose")));
        await settle();
        seen.push(q("[name=passphrase]")?.value ?? "gone");
      }
      return [...seen, said("the file"), q("#restore-choose").disabled];
    },
    async "Activity: a switch that fails, and the read after it"() {
      await open("activity", "#activity-toggle");
      answers.SetActivityEnabled = () => Promise.reject("the switch");
      answers.GetActivity = () => Promise.reject("the read");
      click("#activity-toggle");
      await settle();
      const failed = [Boolean(q("#activity-toggle")), ...see("Unknown"), said("the switch")];
      answers.GetActivity = () => activity;
      click("[data-activity-read]");
      await settle();
      return [...failed, q("#activity-toggle")?.checked, ...see("Unknown")];
    },
    async "Activity: rows open while the read after a removal hangs"() {
      await open("activity", row);
      await reads("GetActivity", () => click("#activity-delete"));
      held.GetActivity = null;
      await open("catalog", "#catalog-search");
      await open("activity", row);
      (await reads("GetActivityDetail", () => click(row))).works(detail(1111));
      await settle();
      return see("1111");
    },
    async "no answer: Check again, and the answer that comes later"() {
      await open("settings", "[data-ip-checks]");
      const one = await saveIP("off");
      await open("catalog", "#catalog-search");
      await open("settings", "[data-ip-checks]");
      const seen = [await card()];
      await new Promise((resolve) => setTimeout(resolve, 40_000));
      seen.push(Boolean(q("[data-check-again]"))); // Rust itself answers after 30 s at the latest
      await new Promise((resolve) => setTimeout(resolve, 6_000));
      const page = answers.GetSettingsState;
      answers.GetSettingsState = () => Promise.reject("the read");
      click("[data-check-again]");
      seen.push([(await card())[1], said("the read")]); // only a read that works unlocks
      answers.GetSettingsState = page;
      click("[data-check-again]");
      seen.push(await card(), Boolean(q("[data-check-again]")));
      answers.GetSettingsState = () => settings("off");
      one.works(settings("off"));
      return [...seen, await card()];
    },
    async "focus: after a save"() {
      const seen = [];
      for (const elsewhere of [false, true]) {
        await editCustom();
        q("[data-custom-save]").focus();
        const saving = await reads("SaveCustomService", () => click("[data-custom-save]"));
        document.activeElement.blur(); // what a locked button does in a window that is painted
        if (elsewhere) q("#catalog-search").focus();
        saving.fails("the save");
        await settle();
        seen.push(document.activeElement === q(elsewhere ? "#catalog-search" : "[data-custom-save]"));
        click("[data-custom-cancel]");
      }
      return seen;
    },
    async "typed: a click that leaves a form comes first"() {
      await open("fleet", "#fleet-name");
      q("#fleet-name").focus();
      const button = q("[data-proxy-new]");
      await redraw(); // held: the cursor is in the form
      const kept = q("#fleet-name") === document.activeElement;
      const down = q("[data-proxy-new]");
      down.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
      q("#fleet-name").blur();
      await settle();
      const during = down.isConnected;
      down.dispatchEvent(new PointerEvent("pointerup", { bubbles: true }));
      await settle();
      return [button !== down, kept, during, down.isConnected];
    },
    async "typed: a secret that is to be removed"() {
      const key = { key: "upstreamKey", label: "Key", value: "", source: "saved", secret: true, saved: true, readOnly: false, help: "" };
      answers.GetSettingsState = () => ({ ...settings("local"), environment: [key] });
      await open("settings", "[data-secret-clear]");
      click("[data-secret-clear]");
      await redraw("settings");
      return [q("[data-setting]").dataset.clear ?? "gone"];
    },
    async "Fleet: another write of a card that is locked"() {
      await open("fleet", "[data-proxy-delete]");
      const removing = await reads("DeleteProxy", () => click("[data-proxy-delete]"));
      hold("TestProxy");
      raw("[data-proxy-test]");
      await settle();
      const during = held.TestProxy.length;
      removing.fails("the proxy");
      await settle();
      raw("[data-proxy-test]");
      await settle();
      return [during, held.TestProxy.length];
    },
    async "proxies: a copy that fails on another page"() {
      await open("fleet", "[data-proxy-run-deploy]");
      const copy = await reads("DeployProxiedCopy", () => click("[data-proxy-run-deploy]"));
      await open("catalog", "#catalog-search");
      const after = await reads("GetProxiesState", () => copy.fails("the copy"));
      after.fails("older");
      await settle();
      return [said("older")];
    },
    async "Fleet: the proxies cannot be read again"() {
      await open("fleet", "[data-proxy-test]");
      answers.GetProxiesState = () => Promise.reject("the proxies");
      await redraw();
      return [...see("first"), said("the proxies")];
    },
    async "consent: a tick counts for one proxy"() {
      rich();
      await fresh();
      await open("fleet", "[data-proxy-ack-for]");
      const seen = [];
      const tick = (selector) => {
        pick(selector, true);
        seen.push(q(selector).checked);
      };
      tick("[data-proxy-ack-for]");
      pick("[data-proxy-run-proxy]", "2");
      seen.push(q("[data-proxy-ack-for]").checked);
      // The chosen proxy leads elsewhere now.
      tick("[data-proxy-ack-for]");
      const read = answers.GetProxiesState;
      answers.GetProxiesState = () => {
        const view = read();
        view.proxies[1].host = "elsewhere.example.net";
        return view;
      };
      await redraw();
      seen.push(q("[data-proxy-ack-for]").checked);
      await setupCard("honeygain")();
      pick("[data-wizard-route]", "1");
      tick("[data-wizard-route-ack]");
      pick("[data-wizard-route]", "");
      return [...seen, q("[data-wizard-route-ack]").checked];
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
  // Forms in use, and what they belong to.
  Object.assign(cases, {
    async "Wizard: the cash-out form of the second service"() {
      rich();
      await fresh();
      await setupTwo('[data-payouts-slug="helper"] .payout-record summary')();
      await drawAgain();
      const cards = [...document.querySelectorAll("[data-form-slug]")].map((card) => [card.dataset.formSlug, card.querySelector("h3").textContent.trim(),
        card.querySelector('[data-wizard-action="save"]').dataset.slug, card.querySelector("[data-payouts-slug]").dataset.payoutsSlug, card.querySelector(".payout-record")?.open]);
      set('[data-form-slug="honeygain"] [data-wizard-env="TOKEN"]', "mine");
      let sent;
      answers.SaveCredentials = (slug, values) => { sent = [slug, values.TOKEN]; };
      click('[data-form-slug="honeygain"] [data-wizard-action="save"]');
      await settle();
      return [cards, ...sent];
    },
    async "Wizard: a cash-out form while the list cannot be read"() {
      rich();
      answers.ListPayouts = () => Promise.reject("the list");
      await fresh();
      await setupCard("honeygain", ".payout-record summary")();
      await drawAgain();
      return [q(".payout-record")?.open ?? "gone"];
    },
    async "Dashboard: a service is removed while its forms are open"() {
      rich();
      await fresh();
      await dashboardPage('[data-wallet-reveal-start="node"]', backupForm)();
      set(".backup-form [name=secret]", "a long phrase");
      set("[data-wallet-reveal-name]", "no");
      const shown = () => [row1("remove", "node"), "[data-wallet-reveal-name]", ".backup-form", row1("remove", "node-one")].map((one) => Boolean(q(one)));
      const before = shown();
      const removing = await reads("RemoveServiceReport", () => click(row1("remove", "node")));
      state.deployments = state.deployments.filter(({ slug }) => slug !== "node");
      state.stateBackups = state.stateBackups.filter(({ slug }) => slug !== "node");
      removing.works({ checked: true, volumesPresent: [], engine: "", cli: "docker" });
      await settle();
      return [before, shown()];
    },
    async "Dashboard: the last backup is confirmed while two forms are open"() {
      rich();
      state.stateBackups.push({ ...state.stateBackups[1], slug: "node-one", name: "node-one" });
      await fresh();
      await dashboardPage('[data-backup-action="export"][data-slug="node-one"]', backupForm)();
      const secret = (slug) => q(`.backup-form[data-slug="${slug}"] [name=secret]`);
      const forms = [...document.querySelectorAll(".backup-form")];
      const fields = ["node-one", "node"].map(secret);
      fields[0].value = "the first phrase";
      fields[1].value = "a long phrase";
      const cursor = secret("node-one"); // the second one on the page
      cursor.focus();
      cursor.setSelectionRange(2, 4, "backward");
      hold("ConfirmStateBackup");
      raw('[data-backup-action="confirm"][data-slug="honeygain"]');
      await settle();
      state.stateBackups[0].state = "confirmed";
      held.ConfirmStateBackup[0].works(null);
      await settle();
      const after = [...document.querySelectorAll(".backup-form")];
      return [Boolean(q('[data-backup-action="undo"][data-slug="honeygain"]')), Boolean(q('[data-backup-action="confirm"]')), after.length === 2 && forms.every((form) => after.includes(form) && form.getClientRects().length > 0),
        ["node-one", "node"].map((slug) => secret(slug).value), document.activeElement === cursor, cursor.selectionStart, cursor.selectionEnd, cursor.selectionDirection,
        forms.map((form) => form.previousElementSibling.dataset.backupRow)];
    },
    async "Catalog and Fleet: an editor whose service or proxy is gone"() {
      rich();
      await fresh();
      await page("catalog", "[data-custom-edit]", '[data-custom-edit="custom-box"]')();
      typeName("mine");
      const read = answers.ListCustomServices;
      answers.ListCustomServices = () => read().filter(({ slug }) => slug !== "custom-box");
      click('[data-custom-delete="other-1"]');
      await settle();
      const seen = [Boolean(q("[data-custom-editor]")), Boolean(q('[data-custom-edit="custom-box"]')), Boolean(q('[data-custom-edit="other-2"]'))];
      await fleetPage('[data-proxy-edit="2"]')();
      set('[data-proxy-field="name"]', "mine");
      const proxiesNow = answers.GetProxiesState;
      answers.GetProxiesState = () => ({ ...proxiesNow(), proxies: proxiesNow().proxies.slice(0, 1) });
      await redraw();
      return [...seen, Boolean(q("[data-proxy-editor]")), Boolean(q('[data-proxy-edit="2"]')), Boolean(q('[data-proxy-edit="1"]'))];
    },
    async "Catalog: Check again after a removal, and the answer that comes later"() {
      rich();
      await fresh();
      await page("catalog", "[data-custom-delete]")();
      const removing = await reads("DeleteCustomService", () => click('[data-custom-delete="custom-box"]'));
      await new Promise((resolve) => setTimeout(resolve, 46_000));
      const row = () => Boolean(q('[data-custom-delete="custom-box"]'));
      const before = row();
      const read = answers.ListCustomServices;
      answers.ListCustomServices = () => read().filter(({ slug }) => slug !== "custom-box");
      click("[data-check-again]");
      await settle();
      const checked = row();
      removing.works(null);
      await settle();
      return [before, checked, row()];
    },
    async "Fleet: a device is added, and Fleet cannot be read"() {
      await open("fleet", "[data-device-form]");
      const form = q("[data-device-form]");
      set("#fleet-name", "worker-1");
      pick("#fleet-kind", "mobile");
      const adding = await reads("AddFleetDevice", () => click("#add-fleet-device"));
      const fleet = answers.GetFleetState();
      answers.GetFleetState = () => Promise.reject("the page");
      adding.works(fleet);
      await settle();
      return [q("[data-device-form]") === form, q("#fleet-name").value, q("#fleet-kind").value, said("the page"), Boolean(form.closest("[inert]"))];
    },
    async "page: left and opened again before the other page came"() {
      await open("fleet", "#fleet-name");
      set("#fleet-name", "mine");
      q("#fleet-name").focus();
      hold("GetSettingsState");
      click('[data-view="settings"]');
      await settle();
      const left = Boolean(q("main[inert] #fleet-name"));
      click('[data-view="fleet"]');
      await settle();
      return [left, q("#fleet-name").value, Boolean(q("#fleet-name").closest("[inert]"))];
    },
    async "Dashboard: a reminder locks all of its service"() {
      rich();
      state.reminders.items.push({ ...state.reminders.items[0], rule: "other" });
      await fresh();
      await dashboardPage()();
      const all = [...document.querySelectorAll('[data-reminder-action][data-slug="honeygain"]')];
      const locked = () => all.filter((button) => button.closest("[inert]")).length === all.length;
      const seen = [new Set(all.map((button) => button.dataset.rule)).size];
      for (const rule of ["claim", "*"]) {
        const doing = await reads("ReminderAction", () => raw(`[data-reminder-action="mute"][data-rule="${rule}"]`));
        seen.push(locked());
        doing.fails("no");
        await settle();
        seen.push(locked());
      }
      return seen;
    },
    async "Fleet: a write around one that runs"() {
      rich();
      await fresh();
      await fleetPage()();
      const testing = await reads("TestProxy", () => click('[data-proxy-test="1"]'));
      hold("DeleteProxy");
      let questions = 0;
      window.onQuestion = () => Boolean(++questions);
      click('[data-proxy-delete="1"]');
      await settle();
      const during = [held.DeleteProxy.length, questions, said("Another change is still running")];
      testing.works({ exitIp: "198.51.100.9", ms: 5 });
      await settle();
      click('[data-proxy-delete="1"]');
      await settle();
      return [...during, held.DeleteProxy.length, questions];
    },
    async "proxies: an editor whose proxy is gone after a copy that fails"() {
      rich();
      await fresh();
      answers.DeployProxiedCopy = () => Promise.reject("the copy");
      const seen = [];
      for (const left of [proxies("first").proxies, null]) {
        await fleetPage('[data-proxy-edit="2"]')();
        set('[data-proxy-field="name"]', "mine");
        pick("[data-proxy-run-service]", "helper");
        const after = await reads("GetProxiesState", () => click("[data-proxy-run-deploy]"));
        held.GetProxiesState = null;
        seen.push(Boolean(q("[data-proxy-editor]")));
        after.works({ ...answers.GetProxiesState(), proxies: left });
        await settle();
        seen.push(Boolean(q("[data-proxy-editor]")));
      }
      return seen;
    },
    async "Activity: off and on while the networks are downloaded"() {
      const seen = [];
      for (const enabled of [true, false]) {
        const shown = (on) => () => ({ ...structuredClone(activity), enabled: on, networks: { present: false } });
        answers.GetActivity = shown(enabled);
        await page("activity", "#activity-networks")();
        const loading = await reads("RefreshActivityNetworks", () => click("#activity-networks"));
        const runs = Boolean(q("#activity-networks[inert]"));
        const change = await reads("SetActivityEnabled", () => pick("#activity-toggle", !enabled));
        answers.GetActivity = shown(!enabled);
        change.works(null);
        await settle();
        seen.push(runs, change.all.map(({ args }) => args[0]), q("#activity-toggle").checked);
        loading.works(null);
        await settle();
      }
      return [...seen, said("Another change is still running")];
    },
    async "Wizard: a Save while a Collect runs"() {
      rich();
      await fresh();
      await setupCard("honeygain")();
      const collect = '[data-wizard-action="collect"]';
      const token = '[data-wizard-env="TOKEN"]';
      const text = () => q('[data-output-slug="honeygain"]').textContent;
      const seen = [];
      for (const answer of [(older) => older.fails("the older login"), (older) => older.works({ balance: 7, currency: "USD" })]) {
        const older = await reads("CollectService", () => click(collect));
        set(token, "newer");
        const saving = await reads("SaveCredentials", () => click('[data-wizard-action="save"]'));
        const sent = saving.all.length;
        saving.works(null);
        await settle();
        held.SaveCredentials = null;
        const [saved, waits, free] = [text(), Boolean(q(collect).closest("[inert]")), !q(token).closest("[inert]")];
        answer(older);
        await settle();
        seen.push([sent, saved, waits, free, text() === saved, Boolean(q(collect).closest("[inert]"))]);
      }
      // The next Collect is that of the new login.
      (await reads("CollectService", () => click(collect))).fails("the newer login");
      await settle();
      return [...seen, text()];
    },
    async "Wizard: a Deploy while a Collect runs"() {
      rich();
      await fresh();
      await setupCard("honeygain")();
      await until(() => q('[data-wizard-action="deploy"]')?.disabled === false, "Deploy");
      await reads("CollectService", () => click('[data-wizard-action="collect"]'));
      return [(await reads("DeployService", () => click('[data-wizard-action="deploy"]'))).all.length];
    },
    async "Wizard: a Collect that ends after a Deploy"() {
      rich();
      state.deployments = [{ slug: "honeygain", name: "Honeygain", containerId: "h1", image: "", status: "running", runtime: "docker", cpuPercent: 0, memoryMb: 0, instances: 1 }];
      await fresh();
      await setupCard("honeygain")();
      await until(() => q('[data-wizard-action="deploy"]')?.disabled === false, "Deploy");
      answers.DeployService = () => ({ slug: "honeygain", image: "", status: "running", instances: 1 });
      const text = () => q('[data-output-slug="honeygain"]').textContent;
      const seen = [];
      // The answer to the question of the Deploy. After Cancel the login is still the older one.
      for (const [yes, answer] of [[true, (one) => one.fails("the older login")], [true, (one) => one.works({ balance: 7, currency: "USD" })], [false, (one) => one.fails("the same login")]]) {
        const collect = await reads("CollectService", () => click('[data-wizard-action="collect"]'));
        const before = text();
        let questions = 0;
        window.onQuestion = () => { questions++; return yes; };
        asked.clear();
        click('[data-wizard-action="deploy"]');
        await settle();
        await settle();
        const deployed = asked.has("DeployService");
        answer(collect);
        await settle();
        seen.push([questions, deployed, text() === before]);
      }
      return [...seen, text()];
    },
    async "send: a page that fails while it is wired keeps the lock"() {
      rich();
      await fresh();
      await dashboardPage()();
      await reads("StopService", () => click(row1("stop")));
      let errors = 0;
      const count = (event) => {
        errors++;
        event.preventDefault();
      };
      window.addEventListener("error", count);
      window.addEventListener("unhandledrejection", count);
      const find = Element.prototype.querySelector;
      Element.prototype.querySelector = function (selector) {
        if (selector === "#refresh") throw Error("not wired");
        return find.call(this, selector);
      };
      await redraw("dashboard");
      Element.prototype.querySelector = find;
      return [errors > 0, Boolean(q(row1("stop")).closest("[inert]"))];
    },
    async "Wizard: the stored values come after a Save"() {
      rich();
      await fresh();
      const seen = [];
      const email = '[data-form-slug="honeygain"] [data-wizard-env="EMAIL"]';
      for (const action of ["save", "collect"]) {
        await page("fleet", "h1")();
        await page("catalog", '[data-catalog-open="honeygain"]')();
        const older = await reads("GetCredentials", () => raw('[data-catalog-open="honeygain"]'));
        held.GetCredentials = null;
        set(email, "new");
        answers.SaveCredentials = (_, values) => {
          seen.push(values.EMAIL);
          answers.GetCredentials = () => ({ values: { EMAIL: values.EMAIL }, savedSecrets: { TOKEN: true } });
        };
        answers.CollectService = () => ({ balance: 1, currency: "USD" });
        click(`[data-wizard-action="${action}"]`);
        await settle();
        older.works({ values: { EMAIL: "old" }, savedSecrets: {} });
        await settle();
        seen.push(q(email).value, q('[data-wizard-env="TOKEN"]').dataset.savedSecret);
        click('[data-wizard-action="save"]');
        await settle();
      }
      return seen;
    },
    async "Import: one app is saved and the next one fails"() {
      rich();
      await fresh();
      await importRows();
      const rows = answers.PreviewImport;
      answers.ApplyImport = () => Promise.reject("the second app");
      answers.PreviewImport = () => {
        const found = rows();
        found.rows[1].existing = { configured: true, deployed: false };
        return found;
      };
      asked.clear();
      const says = () => q("#import-preview").textContent.includes("already set up here");
      const before = says();
      raw("#import-apply-btn");
      await settle();
      await settle();
      const seen = [before, says(), asked.has("GetAppState"), q("#toast-stack").textContent.includes("the second app")];
      // What was typed for the app that failed is there for the next try.
      set(".import-extra", "mine");
      raw("#import-apply-btn");
      await settle();
      await settle();
      return [...seen, q(".import-extra").value];
    },
    async "Wizard: the stored values come after a Save that fails"() {
      rich();
      await fresh();
      await page("catalog", '[data-catalog-open="honeygain"]')();
      const older = await reads("GetCredentials", () => raw('[data-catalog-open="honeygain"]'));
      held.GetCredentials = null;
      set('[data-wizard-env="TOKEN"]', "mine");
      answers.SaveCredentials = () => Promise.reject("the save");
      click('[data-wizard-action="save"]');
      await settle();
      older.works({ values: { EMAIL: "older" }, savedSecrets: {} });
      await settle();
      return [q('[data-wizard-env="EMAIL"]').value, q('[data-wizard-env="TOKEN"]').value];
    },
    async "Wizard: the stored values come while an empty field is saved"() {
      rich();
      await fresh();
      await page("catalog", '[data-catalog-open="honeygain"]')();
      const older = await reads("GetCredentials", () => raw('[data-catalog-open="honeygain"]'));
      held.GetCredentials = null;
      answers.GetCredentials = () => ({ values: {}, savedSecrets: {} });
      const saving = await reads("SaveCredentials", () => click('[data-wizard-action="save"]'));
      older.works({ values: { EMAIL: "old" }, savedSecrets: {} });
      await settle();
      saving.works(null);
      await settle();
      return [q('[data-wizard-env="EMAIL"]').value];
    },
    async "consent: an answer while another choice is sent"() {
      rich();
      const both = { session: consented.session, helper: consented.session };
      state.config.sessionConsent = both;
      answers.GetSettingsState = () => settings("local");
      await fresh();
      await settingsPage()();
      const button = (slug) => q(`[data-session-revoke="${slug}"]`);
      const one = await reads("RevokeSessionRisk", () => button("session").click());
      button("helper").click();
      await settle();
      one.works({ helper: both.helper });
      await settle();
      return [Boolean(button("session")), Boolean(button("helper").closest("[inert]"))];
    },
    async "page: a form that was in use is let go with its page"() {
      const sets = new Set();
      const add = Set.prototype.add;
      Set.prototype.add = function (value) {
        if (value instanceof Element) add.call(sets, this);
        return add.call(this, value);
      };
      await open("fleet", "#fleet-name");
      set("#fleet-name", "mine");
      await redraw();
      const kept = () => [...sets].flatMap((one) => [...one]).filter((one) => one.matches("[data-device-form]")).length;
      const during = kept();
      await open("catalog", "#catalog-search");
      return [during, kept()];
    },
    async "page: a form that was in use is let go when it is closed"() {
      const sets = new Set();
      const add = Set.prototype.add;
      Set.prototype.add = function (value) {
        if (value instanceof Element) add.call(sets, this);
        return add.call(this, value);
      };
      await open("fleet", "[data-proxy-new]");
      click("[data-proxy-new]");
      await settle();
      set('[data-proxy-editor] [data-proxy-field="name"]', "mine");
      await redraw();
      const kept = () => [...sets].flatMap((one) => [...one]).filter((one) => one.matches("[data-proxy-editor]")).length;
      const during = kept();
      click("[data-proxy-cancel]");
      await settle();
      return [during, kept()];
    },
    async "Wizard: a draw while an empty field is saved"() {
      rich();
      answers.GetCredentials = () => ({ values: {}, savedSecrets: {} });
      await fresh();
      await page("catalog", '[data-catalog-open="honeygain"]', '[data-catalog-open="honeygain"]')();
      const saving = await reads("SaveCredentials", () => click('[data-wizard-action="save"]'));
      answers.GetCredentials = () => ({ values: { EMAIL: "old" }, savedSecrets: {} });
      await page("fleet", "h1")();
      await page("catalog", '[data-catalog-open="honeygain"]', '[data-catalog-open="honeygain"]')();
      const locked = Boolean(q('[data-wizard-env="EMAIL"]').closest("[inert]"));
      answers.GetCredentials = () => ({ values: {}, savedSecrets: {} });
      saving.works(null);
      await settle();
      return [locked, q('[data-wizard-env="EMAIL"]').value];
    },
    async "Wizard: a card that is opened while its deploy runs"() {
      rich();
      state.deployments = [];
      answers.GetCredentials = () => ({ values: { EMAIL: "stored" }, savedSecrets: { TOKEN: true } });
      await fresh();
      await page("catalog", '[data-catalog-open="honeygain"]', '[data-catalog-open="honeygain"]')();
      await reads("DeployService", () => click('[data-wizard-action="deploy"]'));
      await page("fleet", "h1")();
      await page("catalog", '[data-catalog-open="honeygain"]', '[data-catalog-open="honeygain"]')();
      const email = q('[data-wizard-env="EMAIL"]');
      return [Boolean(email.closest("[inert]")), email.value];
    },
    async "Settings: a page that was read before Save Variables"() {
      const line = (value) => ({ key: "upstreamUrl", label: "URL", value, source: "", secret: false, readOnly: false, help: "" });
      const holds = (value) => () => ({ ...settings("local"), environment: [line(value)] });
      answers.GetSettingsState = holds("http://old.example.test");
      await open("settings", "[data-setting]");
      const older = await reads("GetSettingsState", () => raw('[data-view="settings"]'));
      held.GetSettingsState = null;
      set("[data-setting]", "http://new.example.test");
      answers.SaveSettings = () => settings("local");
      const app = await reads("GetAppState", () => click("#save-settings"));
      held.GetAppState = null;
      older.works(holds("http://old.example.test")());
      await settle();
      const during = q("[data-setting]").value;
      answers.GetSettingsState = holds("http://new.example.test");
      app.works(structuredClone(state));
      await settle();
      return [during, q("[data-setting]").value];
    },
    async "toast: a live region that is there before the first one"() {
      const stack = q("#toast-stack");
      const seen = [stack?.getAttribute("aria-live"), stack?.children.length];
      events["app:error"]({ scope: "", error: "the first" });
      return [...seen, stack === q("#toast-stack"), said("the first")];
    },
    async "Dashboard: the export form after the page was left"() {
      await open("dashboard", "#income-export-form");
      const draft = () => [q("#income-export-form [name=start]").value, q("#income-export-status").textContent];
      set("#income-export-form [name=start]", "2026-02-03");
      answers.ExportIncomeCSV = () => Promise.reject("the export");
      submit("#income-export-form");
      await settle();
      await redraw("dashboard");
      const seen = [draft()];
      const later = await reads("ExportIncomeCSV", () => submit("#income-export-form"));
      await open("catalog", "#catalog-search");
      later.works("/tmp/x.csv");
      await settle();
      seen.push(said("/tmp/x.csv"));
      await open("dashboard", "#income-export-form");
      return [...seen, draft()];
    },
    async "Fleet: a refresh of the miners that is newer than the page"() {
      const fleet = (rate, status = "online") => ({ ...base, devices: [{ id: 4, name: `shed ${rate}`, kind: "worker", status, services: [], endpoint: "", lastSeen: "" }],
        miners: { 4: { read_at: new Date().toISOString(), errors: [], devices: [{ target: "x", protocol: "axeos", ok: true, error: null, read_at: new Date().toISOString(), hashrate_ghs: rate }] } } });
      const base = answers.GetFleetState();
      answers.GetFleetState = () => fleet(1000);
      await open("fleet", "#fleet-name");
      const drawn = see("1 TH/s");
      const older = await reads("GetFleetState", () => click('[data-view="fleet"]'));
      await until(() => held.GetFleetState.length > 0, "the refresh").catch(() => {});
      await new Promise((resolve) => setTimeout(resolve, 15_000));
      const polls = held.GetFleetState.length;
      held.GetFleetState.shift().works(fleet(3000));
      await settle();
      const refreshed = see("3 TH/s");
      older.works(fleet(2000));
      await settle();
      const page = see("3 TH/s", "2 TH/s");
      // One that fails knows nothing newer.
      const next = await reads("GetFleetState", () => click('[data-view="fleet"]'));
      await new Promise((resolve) => setTimeout(resolve, 15_000));
      held.GetFleetState.shift().fails("the refresh");
      await settle();
      next.works(fleet(4000));
      await settle();
      return [...drawn, polls, ...refreshed, ...page, ...see("4 TH/s")];
    },
    async "Fleet: Check again shows the proxies while the fleet cannot be read"() {
      rich();
      await fresh();
      await fleetPage()();
      await reads("ResetProxyUsage", () => click('[data-proxy-reset="1"]'));
      await new Promise((resolve) => setTimeout(resolve, 46_000));
      const view = answers.GetProxiesState();
      view.proxies[0].name = "renamed";
      answers.GetProxiesState = () => view;
      answers.GetFleetState = () => Promise.reject("the page");
      click("[data-check-again]");
      await settle();
      return [...see("renamed"), Boolean(q('[data-proxy="1"]').closest("[inert]")), said("the page")];
    },
    async "Settings: the two notes on the rows as Rust sends them"() {
      const line = (key, readOnly) => ({ key, label: key, value: "auto", source: "Config", secret: false, readOnly, help: "" });
      answers.GetSettingsState = () => ({ ...settings("local"), environment: [line("isolation", false), line("runtimeProvider", true)] });
      state.isolation = { mode: "on", setting: "on", state: "applied", backend: "x", error: "", outside: [], inside: [], outsideStopped: [], waiting: [] };
      await fresh();
      await open("settings", "#settings-variables");
      return ["[data-fence-status]", "[data-runtime-provider-state]"].map((one) => Boolean(q(`#settings-variables ${one}`)));
    },
    async "cash-outs: Check again and a newer list"() {
      rich();
      await fresh();
      await payouts();
      await reads("RecordPayout", () => click("[data-record-payout]"));
      await new Promise((resolve) => setTimeout(resolve, 46_000));
      const again = await reads("ListPayouts", () => click("[data-check-again]"));
      const newer = await reads("ListPayouts", () => pick("#currency-select", "EUR"));
      newer.works([paid(1, 5, "newer")]);
      await settle();
      again.works([paid(1, 5, "older")]);
      await settle();
      return see("newer", "older");
    },
    async "Wizard: a Collect of another address fails"() {
      service.collector = { accrual: "pool" };
      rich();
      await fresh();
      await setupCard("honeygain")();
      const text = () => q('[data-output-slug="honeygain"]').textContent;
      const seen = [];
      for (const change of [false, true]) {
        const one = await reads("CollectService", () => click('[data-wizard-action="collect"]'));
        if (change) set('[data-wizard-env="EMAIL"]', "another");
        one.fails("the collect");
        await settle();
        seen.push(text().includes("the collect"));
      }
      return seen;
    },
    async "first run: StartAsLead"() {
      raw("#get-started");
      await until(() => q('[data-mode-choice="lead"]'), "the choice");
      hold("GetAppState");
      raw('[data-mode-choice="lead"]');
      await settle();
      const locked = Boolean(q('[data-mode-choice="follower"]').closest("[inert]"));
      if (!locked) raw('[data-mode-choice="follower"]');
      const join = Boolean(q("#join-form"));
      state.config.mode = "lead";
      held.GetAppState[0].works(structuredClone(state));
      await settle();
      return [locked, join, Boolean(q("#providers-continue"))];
    },
    async "joined: the page after Continue cannot be read"() {
      rich();
      await fresh();
      await settingsPage(...join)();
      set("#join-form [name=url]", "https://server.example.net");
      set("#join-form [name=key]", "k");
      answers.JoinCashPilot = () => ({ ok: true, code: "ok", message: "", serverUrl: "https://server.example.net", serverHost: "server.example.net", name: "pc", hubWasOn: false, hubDevices: [], serverCommandsOn: false });
      submit("#join-form");
      await until(() => q("#join-continue"), "the outcome");
      await settle();
      answers.GetAppState = () => { throw "the next page"; };
      const quiet = said("the next page");
      raw("#join-continue");
      await settle();
      return [quiet, said("the next page")];
    },
    "join: refused, on a server already": () => joinAgain(null),
    "join: it went through to another server": () => joinAgain({ serverUrl: "https://second.example.test", revision: "2" }),
    "join: it went through to the same server": () => joinAgain({ serverUrl: "https://first.example.test", revision: "2" }),
    async "Import: the rows after they were saved"() {
      rich();
      await fresh();
      await importRows();
      set(".import-extra", "mine");
      const before = q("#import-preview");
      raw("#import-apply-btn");
      await until(() => q("#import-saved"), "the saved apps");
      await settle();
      return [q("#import-preview") === before, q(".import-extra").value, q("#import-preview").textContent.includes("already set up here")];
    },
  });

  // THE TWO RULES ON THE LISTS. A world in which every form and every button is on a page.
  // `round` changes what the reads answer, so that a newer answer differs from the page.
  let round = 0;
  const rich = () => {
    const env = (key, more) => ({ key, label: key, required: false, secret: false, description: "", default: "", ...more });
    service.docker.env.push(env("TOKEN", { secret: true }));
    const more = (slug, docker, rest) => ({ ...service, slug, name: slug, docker: { ...service.docker, ...docker }, ...rest });
    state.services.push(
      more("helper", { official: false, env: [env("TOKEN", { secret: true })] }),
      more("helper-two", { official: false, env: [env("TOKEN", { secret: true })] }),
      ...["node-one", "node"].map((slug) => more(slug, { env: [env("SEED", { seedFile: { path: "/seed", key: "SEED", words: 12, generate: ["x"], phrasePattern: "", addressPattern: "" } })] })),
      more("session", { image: "" }, { manualOnly: true, platforms: ["windows"] }),
    );
    state.deployments.push(...["node-one", "node"].map((slug) => ({ ...state.deployments[0], slug, containerId: `${slug}01`, name: `cashpilot-${slug}`, walletAddress: "abc" })));
    const reminder = { slug: "honeygain", name: "Honeygain", rule: "claim", kind: "claim", action: "claim", title: "Claim", loss: "", occurrence: "one", stage: "due", due: "2027-01-01",
      daysLeft: 3, censored: false, how: "", url: "", source: "", checked: "", canDone: true, canSnooze: true };
    const backup = (slug, now) => ({ slug, name: slug, volumes: [], state: now, confirmedAt: "2026-01-01", method: "manual", tracksChanges: true });
    Object.assign(state, {
      currencies: ["USD", "EUR"], balanceReaders: ["honeygain", "helper"], credentialChecks: ["honeygain"], drift: { honeygain: ["it changed"] },
      scaling: { honeygain: { max: 3, reason: "" } }, workerTargets: [{ id: 4, name: "shed", online: true, reason: "", services: [] }],
      isolation: { mode: "on", setting: "on", state: "applied", backend: "x", error: "", outside: ["honeygain"], inside: [], outsideStopped: [], waiting: [] },
      reminders: { joined: false, serverUrl: "", unknown: false, items: [reminder], muted: [] }, stateBackups: [backup("honeygain", "none"), backup("node", "confirmed")],
      serverCommands: { server: "home", on: true, listening: true, url: "", problem: "", firewallNeeded: true, firewallRule: false, opens: "port 1", last: null },
      route: { proxies: [{ id: 1, name: "first", exitIp: "", country: "" }], refusals: {}, needs: { honeygain: ["honeygain_account_risk"] }, recorded: {}, running: {}, proxiedOnly: false },
    });
    state.summary = summary;
    const copy = (slug, now) => ({ slug, name: slug, status: now, tunnelStatus: now, exitIp: "", exitCountry: "", stoppedByCap: false });
    const setting = (key, secret) => ({ key, label: key, value: secret ? "" : `http://${round}.example.test`, source: "saved", secret, saved: true, readOnly: false, help: "" });
    Object.assign(answers, {
      GetAppState: () => ({ ...structuredClone(state), summary: { ...summary, today: round } }),
      GetFleetState: () => ({ workers: 1, mobiles: 0, online: 1, services: round, uiUrl: "", localApiUrl: "", reach: {}, apiKeySaved: false, apiListening: false, workerSnippet: "", mobileSnippet: "",
        devices: [{ id: 4, name: `shed ${round}`, kind: "worker", status: "online", services: [], endpoint: "", lastSeen: "" }],
        workerCommands: { 4: { reason: "", copies: [{ slug: "honeygain", status: "running", instance: 1, managed: true }] } } }),
      GetProxiesState: () => {
        const view = proxies(`proxy ${round}`);
        Object.assign(view.proxies[0], { cap: { ...noCap, enabled: true, capBytes: 9e9, usedBytes: round }, copies: [copy("honeygain", "running"), copy("helper", "exited")] });
        view.proxies.push({ ...view.proxies[0], id: 2, name: "second", copies: [] });
        view.candidates[0].needs = ["honeygain_account_risk"];
        view.candidates.push({ slug: "helper", name: "helper", refusal: "" });
        return view;
      },
      GetSettingsState: () => ({ ...settings("local"), environment: [setting("upstreamUrl", false), setting("upstreamKey", true)] }),
      GetImageUpdates: () => ({ settings: { mode: "off", hour: 4, services: {}, offer: false, lastRun: String(round) }, settleSeconds: 9, apps: [{ slug: "honeygain", name: "Honeygain" }], history: [], running: false }),
      UnfinishedRestores: () => [{ slug: "node", service: "node", volumes: [], startedAt: `2026-01-0${round + 1}` }],
      GetModeState: () => ({ ...mode("https://home.example.test"), mode: "lead" }),
      GetActivity: () => ({ ...structuredClone(activity), round }),
      ListCustomServices: () => [...custom(`box ${round}`), ...[1, 2, 3, 4, 5, 6, 7, 8].map((n) => ({ ...custom(`another ${n}`)[0], slug: `other-${n}` }))],
      ListPayouts: () => [{ id: 1, platform: "honeygain", amount: round + 1, currency: "USD", method: "", paidOn: "2026-01-01", fxRateUsd: 1, createdAt: "" }],
      GetUsage: () => ({ days: 30, points: [], containers: [] }),
      GetCredentials: () => ({ values: { EMAIL: "stored" }, savedSecrets: {} }),
      PreflightService: () => null,
      SaveSettings: () => settings("local"),
      DeployAdminStep: () => ({ needed: false }),
      ContainerCLI: () => "docker",
      PlanServiceRemoval: () => ({ slug: "honeygain", name: "Honeygain", volumes: [], binds: [], catalogKnown: true, fingerprint: "f" }),
      ChooseRestoreFile: () => ({ token: "t", file: "box.enc", slug: "honeygain", service: "Honeygain", known: true, ok: true, creates: [], runsOn: [], container: "box" }),
      PreviewImport: () => {
        const found = preview("old app");
        found.rows[0].fields = [{ key: "EMAIL", label: "Email", secret: false, required: false, state: "missing", pattern: "" }];
        found.rows.push(...["helper", "helper-two"].map((slug) => ({ ...found.rows[0], slug, name: slug, fields: [] })));
        return found;
      },
      ApplyImport: () => ({ saved: ["helper", "helper-two", "honeygain"], kept: {}, skipped: [] }),
      TestServiceCredentials: () => ({ status: "ok" }),
    });
  };
  // The app read its state before all this was there.
  const fresh = async () => {
    events["earnings:changed"](null);
    await settle();
  };
  const raw = (selector) => q(selector)?.click();
  const page = (view, ready, ...clicks) => async () => {
    // Import is opened from Settings.
    if (view === "import") await page("settings", '[data-view="import"]')();
    asked.clear();
    raw(`[data-view="${view}"]`);
    await until(() => q(`main:not([inert]) ${ready}`), `the page ${view}`);
    await settle();
    // One with a question mark is there only when the card was left open.
    for (const selector of clicks.map((one) => one.replace("?", ""))) {
      if (!clicks.includes(`?${selector}`)) await until(() => q(selector), selector);
      raw(selector);
      await settle();
    }
  };
  const setupCard = (slug, ...clicks) => async () => {
    await page("catalog", `[data-catalog-open="${slug}"]`)();
    asked.clear();
    for (const selector of [`[data-catalog-open="${slug}"]`, ...clicks]) {
      raw(selector);
      await settle();
    }
  };
  const setupTwo = (...clicks) => page("wizard", "#wizard-next", "#wizard-next", '[data-wizard-service="honeygain"]', '[data-wizard-service="helper"]', "#wizard-next", ...clicks);
  const importRows = async () => {
    await page("import", "#import-preview-btn")();
    if (q("#import-preview, #import-saved")) return;
    set("#import-paste", "services: {}");
    raw("#import-preview-btn");
    await until(() => q("#import-preview"), "the rows");
    await settle();
  };
  const importSaved = async () => {
    await importRows();
    if (!q("#import-saved")) raw("#import-apply-btn");
    await until(() => q("#import-saved"), "the saved apps");
    await settle();
  };
  const submit = (selector) => q(selector)?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
  const pick = (selector, value) => {
    const field = q(selector);
    if (field.type === "checkbox" || field.type === "radio") field.checked = value;
    else field.value = value;
    for (const type of ["input", "change"]) field.dispatchEvent(new Event(type, { bubbles: true }));
  };
  // The page is drawn again and reads all that it shows. While a save of settings is held
  // this is a click on its own tab.
  const drawAgain = async () => {
    if (held.SaveSettings || q("[data-activity-expand]")) raw(`.topnav [aria-current="page"]`);
    else pick("#currency-select", q("#currency-select").value === "USD" ? "EUR" : "USD");
    if (q("[data-custom-delete]") && !held.DeleteCustomService && !held.SaveCustomService) [...document.querySelectorAll('[data-custom-delete^="other-"]')].at(-1)?.click();
    for (const type of ["earnings:changed", "imageupdates:changed"]) events[type]?.(null);
    await settle();
    await settle();
  };

  // Rule 2. How each form of the list (app/shell.ts, FORMS) is opened.
  const settingsPage = (...clicks) => page("settings", "#mode-card", ...clicks);
  const fleetPage = (...clicks) => page("fleet", "[data-proxy-run-deploy]", ...clicks);
  const dashboardPage = (...clicks) => page("dashboard", "#refresh", ...clicks);
  const join = ['[data-mode-action="confirm-join"]', '[data-mode-action="join"]'];
  const backupForm = '[data-backup-action="export"][data-slug="node"]';
  const consent = async () => {
    answers.DeployAdminStep = () => ({ needed: true, kind: "firewall", ruleName: "rule", program: "p", networks: [] });
    await importSaved();
    raw('[data-import-deploy="honeygain"]');
    await until(() => q("[data-deploy-consent]"), "the question");
    asked.clear(); // what the deploy asked is no part of the page
  };
  const forms = {
    "#join-form": settingsPage(...join),
    "[data-device-form]": fleetPage(),
    "[data-proxy-editor]": fleetPage('[data-proxy-edit="1"]'),
    "[data-proxy-list]": fleetPage("[data-proxy-list-open]"),
    "[data-proxy-copy-form]": fleetPage(),
    "[data-custom-editor]": page("catalog", "[data-custom-edit]", '[data-custom-edit="custom-box"]'),
    "#import-input": page("import", "#import-preview-btn"),
    "#import-preview": importRows,
    "#settings-variables": settingsPage(),
    "#image-updates-slot": settingsPage(),
    "#restore-preview": settingsPage("#restore-choose"),
    "[data-form-slug]": setupTwo(),
    "[data-compose-arch]": setupTwo(),
    "[data-third-party-ack]": importSaved,
    "[data-import-deploy-panel]": consent,
    "[data-payouts-slug] .payout-record": setupTwo('[data-payouts-slug="helper"] .payout-record summary'),
    ".backup-form[data-slug]": dashboardPage('[data-backup-action="export"][data-slug="honeygain"]', backupForm),
    "#income-export-form": dashboardPage(),
    "[data-wallet-reveal-slot]": dashboardPage('[data-wallet-reveal-start="node"]'),
  };
  // Fields that are no part of a form: a switch or a choice that is sent or used at once.
  const alone = "#currency-select, #language-select, [data-ip-checks], #bg-helper-toggle, #activity-toggle, #activity-days, #usage-container, [data-server-commands-switch], #catalog-search, .activity-search";

  // The entries of the list that a page can have more than once. Each is tried with two.
  const several = ["[data-form-slug]", "[data-compose-arch]", "[data-third-party-ack]", "[data-import-deploy-panel]", "[data-payouts-slug] .payout-record", ".backup-form[data-slug]", "[data-wallet-reveal-slot]"];
  const nameOf = (form, at) => {
    const attribute = /\[([\w-]+)\]/.exec(at)?.[1] ?? "id";
    return form.closest(`[${attribute}]`)?.getAttribute(attribute);
  };
  const twice = () => Object.keys(forms).flatMap((at) => {
    const names = [...document.querySelectorAll(at)].map((form) => nameOf(form, at));
    return names.filter((one, i) => names.indexOf(one) !== i).map((one) => `two forms ${at} have the name ${one}`);
  });

  async function inForm(at) {
    rich();
    await fresh();
    await forms[at]();
    const reading = [...asked].filter((command) => /^(Get|List|Unfinished|Background|Preflight)/.test(command) && !/^Get(DesktopInfo|LanguageState)$/.test(command));
    const all = [...document.querySelectorAll(at)];
    const form = all.find((one) => one.querySelector("[data-consent-active]")) ?? all.at(-1);
    const mine = () => [...document.querySelectorAll(at)].find((one) => nameOf(one, at) === nameOf(form, at));
    // What names each part of the page around the forms, in order.
    const around = () => [...document.querySelectorAll("main :is([data-form-slug], [data-slug], [data-service], [data-backup-row], [data-proxy], [data-device], [data-import-deploy], h2, h3)")]
      .filter((one) => !one.closest("main > .page-head") && !(mine()?.contains(one) && one !== mine())).map((one) => `${one.tagName} ${one.dataset.formSlug ?? one.dataset.slug ?? one.dataset.service ?? one.dataset.backupRow ?? one.dataset.proxy ?? one.dataset.importDeploy ?? one.textContent.replace(/\d+/g, "")}`).join("\n");
    const parts = around();
    const untouched = [];
    // One that the user opened stays, also before anything is typed in it.
    if (![...released, "#image-updates-slot"].includes(at)) {
      document.activeElement.blur();
      await drawAgain();
      if (mine() !== form) untouched.push("untouched: it was drawn anew");
      if (at !== "[data-custom-editor]" && around() !== parts) untouched.push(`untouched: another order: ${around()} was ${parts}`);
    }
    const FIELD = "input, select, textarea";
    const strays = [...document.querySelectorAll(`main :is(${FIELD})`)].filter((field) => !field.closest(Object.keys(forms).join(", ")) && !field.matches(alone)).map((field) => field.outerHTML);
    const fields = [form, ...form.querySelectorAll(FIELD)].filter((field) => field.matches(FIELD) && !field.disabled && field.type !== "file" && !field.closest("[hidden]"));
    const order = (field) => (field.matches("select, [type=radio]") ? 0 : 1);
    const drawn = fields.map((field) => [field, field.value, field.checked]);
    for (const field of fields.sort((a, b) => order(a) - order(b))) {
      if (field.matches("select")) {
        const other = [...field.options].find((option) => !option.disabled && !option.selected);
        if (other) field.value = other.value;
      } else if (/checkbox|radio/.test(field.type)) field.checked = true;
      else field.value = { number: "3", date: "2026-02-03" }[field.type] ?? "typed here";
      for (const type of ["input", "change"]) field.dispatchEvent(new Event(type, { bubbles: true }));
    }
    const cursor = fields.find((field) => /^(text|password|textarea)$/.test(field.type) && field.value) ?? fields[0] ?? form.querySelector("button");
    cursor.focus();
    if (cursor.setSelectionRange && cursor.value && /^(text|password|textarea)$/.test(cursor.type)) cursor.setSelectionRange(2, 4);
    const now = () => JSON.stringify([mine() === form, document.activeElement === cursor, cursor.selectionStart ?? 0, cursor.selectionEnd ?? 0, fields.map((field) => [field.isConnected, field.value, field.checked])]);
    const before = now();
    const wrong = [...untouched, ...strays.map((field) => `no form has ${field}`), ...twice()];
    if (several.includes(at) !== all.length > 1) wrong.push(`${all.length} of them are on the page`);
    const good = { ...answers };
    // Every read works, every read fails, one read fails, and they work again.
    for (const kind of ["newer", "failed", ...reading, "newest"]) {
      round++;
      for (const command of reading) answers[command] = ["failed", command].includes(kind) ? () => Promise.reject("the read") : good[command];
      asked.clear();
      q(".page-head").dataset.old = "yes";
      await drawAgain();
      if (now() !== before) wrong.push(`${kind}: ${now()} was ${before}`);
      if (!kind.startsWith("newe")) continue;
      wrong.push(...twice().map((one) => `${kind}: ${one}`));
      if (q(".page-head").dataset.old) wrong.push(`${kind}: the page around it was not drawn`);
      if (at !== "[data-custom-editor]" && around() !== parts) wrong.push(`${kind}: another order: ${around()} was ${parts}`);
      for (const command of reading) if (!asked.has(command)) wrong.push(`${kind}: ${command} was not read again`);
    }
    // Put back as it was, a form that the user did not open shows the newest page.
    if (released.includes(at)) {
      for (const [field, value, checked] of drawn) {
        Object.assign(field, { value, checked });
        field.dispatchEvent(new Event("change", { bubbles: true }));
      }
      document.activeElement.blur();
      await settle();
      if (mine() === form) wrong.push("the newest page is not drawn when the form is released");
    }
    return wrong;
  }
  const released = ["[data-device-form]", "[data-proxy-copy-form]", "#import-input", "#import-preview", "#settings-variables", "[data-form-slug]", "[data-compose-arch]", "[data-third-party-ack]", "#income-export-form"];

  // Rule 1. How each write is started. `lock` is an element that it locks, `typed` a field
  // whose text a refusal must leave, `gives` its answer.
  const click1 = (open, lock, more) => ({ open, lock, start: () => raw(lock), ...more });
  const changes = (open, lock, value, more) => ({ open, lock, start: () => pick(lock, value), ...more });
  const deploy = '[data-wizard-action="deploy"]';
  const wizard = (slug, prepare, command, more) => ({
    lock: deploy, start: async () => {
      raw(deploy);
      await settle();
      raw('[data-deploy-consent="go"]');
    }, open: async () => {
      await setupCard(slug)();
      await until(() => q(deploy)?.disabled === false, "Deploy");
      prepare?.();
    }, gives: { slug, containerId: "c", name: slug, image: "i", status: "running" }, ...more,
  });
  const admin = () => { answers.DeployAdminStep = () => ({ needed: true, kind: "firewall", ruleName: "rule", program: "p", networks: [] }); };
  const fill1 = (open, selector, value) => async () => {
    await open();
    set(selector, value);
  };
  const reveal = "[data-wallet-reveal-slot]";
  const deviceForm = "[data-device-form]";
  const copyOf = (what, slug) => `[data-proxy-copy-${what}][data-slug="${slug}"]`;
  const row1 = (action, slug = "honeygain", copy = "") => `[data-row-action="${action}"][data-slug="${slug}"]${copy ? `[data-copy="${copy}"]` : ":not([data-copy])"}`;
  const firstRun = (command) => name.endsWith(`: ${command}`);
  if (firstRun("StartAsLead") || firstRun("CompleteOnboarding")) state.config.firstRunComplete = false;
  if (firstRun("CompleteOnboarding")) state.config.mode = "lead";
  else if (firstRun("StartAsLead")) state.config.mode = "";
  const consented = { session: { textVersion: "2026-12-10", acceptedAt: "2026-12-11T00:00:00Z" } };
  const writes = {
    AcceptSessionRisk: { ...click1(setupCard("session"), "[data-session-accept]", { gives: consented }), start: () => {
      if (q("[data-session-tick]")) pick("[data-session-tick]", true);
      raw("[data-session-accept]");
    } },
    AddFleetDevice: click1(fill1(fleetPage(), "#fleet-name", "mine"), "#add-fleet-device", { typed: "#fleet-name", gives: { devices: [], workerSnippet: "", mobileSnippet: "" } }),
    AddProxyList: click1(async () => {
      await fleetPage("[data-proxy-list-open]")();
      set('[data-proxy-list-field="text"]', LIST);
      answers.CheckProxyList = () => found(1);
      raw("[data-proxy-list-check]");
      await settle();
    }, "[data-proxy-list-add]", { typed: '[data-proxy-list-field="text"]', gives: { ...found(1), counts: { ok: 1, added: 1 } } }),
    AllowServerCommandsThroughFirewall: click1(dashboardPage(), "[data-server-commands-firewall]"),
    ApplyImport: click1(async () => {
      await importRows();
      set(".import-extra", "mine");
    }, "#import-apply-btn", { typed: ".import-extra", gives: { saved: ["honeygain"], kept: {}, skipped: [] } }),
    CollectService: click1(dashboardPage(), row1("collect"), { gives: { balance: 1, currency: "USD" } }),
    "CollectService wizard": { ...click1(setupCard("honeygain"), '[data-wizard-action="collect"]', { gives: { balance: 1, currency: "USD" } }), start: async () => {
      raw('[data-wizard-action="collect"]');
      await settle();
    } },
    CommandWorkerCopy: click1(fleetPage(), '[data-worker-copy="stop"]', { gives: "done" }),
    CompleteOnboarding: click1(async () => {
      state.runtime.available = true;
      await until(() => q("#continue-btn:not([disabled])"), "the last step");
    }, "#continue-btn"),
    ConfirmStateBackup: click1(dashboardPage(), '[data-backup-action="confirm"]'),
    DeleteActivityData: click1(page("activity", "#activity-delete"), "#activity-delete"),
    DeleteCustomService: click1(page("catalog", "[data-custom-delete]"), '[data-custom-delete="custom-box"]'),
    DeleteProxy: click1(fleetPage(), '[data-proxy-delete="1"]'),
    DeployProxiedCopy: click1(async () => {
      await fleetPage()();
      pick("[data-proxy-run-service]", "helper");
    }, "[data-proxy-run-deploy]", { gives: { exitIp: "198.51.100.9" } }),
    "DeployService drift": click1(dashboardPage(), '[data-drift-action="redeploy"]'),
    "DeployService import": click1(importSaved, '[data-import-deploy="honeygain"]'),
    "DeployService wizard": wizard("honeygain"),
    DeployServiceLeavingRoute: wizard("honeygain", () => pick("[data-wizard-route]", "")),
    DeployServiceRouted: wizard("honeygain", () => {
      pick("[data-wizard-route]", "1");
      pick("[data-wizard-route-ack]", true);
    }, "", { gives: { exitIp: "198.51.100.9" } }),
    DeployServiceWallet: wizard("node", null, "", { gives: { deployment: { slug: "node", containerId: "c", name: "node", image: "i", status: "running" }, wallet: { address: "abc", newWallet: "no" }, error: "" } }),
    "DeployServiceWithAdminApproval import": { ...click1(importSaved, '[data-import-deploy="honeygain"]'), start: async () => {
      raw('[data-import-deploy="honeygain"]');
      await settle();
      raw('[data-deploy-consent="go"]');
    } },
    "DeployServiceWithAdminApproval wizard": wizard("honeygain"),
    DeployToWorker: wizard("honeygain", () => pick("[data-wizard-where]", "4"), "", { gives: { ask: "", message: "", warnings: [] } }),
    DiscardPartialRestore: click1(settingsPage(), '[data-restore-discard="node"]'),
    EnableIsolation: click1(dashboardPage(), "[data-isolation-action]", { gives: { failed: {}, moved: [], status: null } }),
    ExportIncomeCSV: { ...click1(dashboardPage(), "#income-export-form", { gives: "/tmp/x.csv" }), start: () => submit("#income-export-form") },
    ExportStateBackup: { open: async () => {
      if (!q(".backup-form")) await dashboardPage(backupForm)();
      for (const field of ["secret", "secret_repeat"]) if (!q(".backup-form").matches("[inert]")) set(`.backup-form [name=${field}]`, "a long phrase");
    }, lock: ".backup-form", start: () => submit(".backup-form"), typed: ".backup-form [name=secret]", gives: "/tmp/x.enc" },
    IgnoreDrift: click1(dashboardPage(), '[data-drift-action="ignore"]'),
    InstallBackgroundHelper: changes(settingsPage(), "#bg-helper-toggle", true),
    JoinCashPilot: { open: fill1(async () => {
      await settingsPage()();
      if (!q("#join-form")) await settingsPage(...join)();
    }, "[name=block]", "mine"), lock: "#join-form", start: () => submit("#join-form"), typed: "[name=block]",
      gives: { ok: true, code: "", message: "", serverUrl: "https://home.example.test", serverHost: "home", name: "desk", workerId: 1, hubWasOn: false, hubDevices: [], serverCommandsOn: false } },
    RecordPayout: click1(async () => {
      await setupCard("honeygain")();
      q(".payout-record").open = true;
      set('[data-payout-field="amount"]', "5");
    }, "[data-record-payout]", { typed: '[data-payout-field="amount"]', gives: { id: 2, platform: "honeygain", amount: 5, currency: "USD", method: "", paidOn: "2026-02-02", fxRateUsd: 1, createdAt: "" } }),
    RefreshActivityNetworks: click1(async () => {
      answers.GetActivity = () => ({ ...activity, networks: { present: false }, networksEnabled: true });
      await page("activity", "#activity-toggle")();
    }, "#activity-networks"),
    ReminderAction: click1(dashboardPage(), '[data-reminder-action="done"]'),
    RemoveBackgroundHelper: changes(async () => {
      answers.BackgroundHelperStatus = () => ({ installed: true, running: true });
      await settingsPage()();
    }, "#bg-helper-toggle", false),
    RemoveFleetDevice: click1(fleetPage(), '[data-remove-device="4"]', { gives: { devices: [], workerSnippet: "", mobileSnippet: "" } }),
    RemovePayout: click1(setupCard("honeygain"), '[data-remove-payout="1"]'),
    RemoveProxiedCopy: click1(fleetPage(), copyOf("remove", "honeygain")),
    RemoveServiceReport: click1(dashboardPage(), row1("remove"), { gives: { checked: true, volumesPresent: [], engine: "", cli: "docker" } }),
    ResetProxyUsage: click1(fleetPage(), '[data-proxy-reset="1"]', { gives: [] }),
    RestoreStateBackup: { open: async () => {
      if (!q(".restore-form")) await settingsPage("#restore-choose")();
      if (q("[name=passphrase]")) q("[name=passphrase]").value = "a long phrase";
    }, lock: "#restore-choose", start: () => submit(".restore-form"), gives: {} },
    RetryServerCommandsFirewallRemoval: click1(settingsPage(), '[data-mode-action="firewall-cleanup"]'),
    "RevealWalletSeed dashboard": { open: async () => {
      await dashboardPage("[data-wallet-reveal-start]")();
      if (q("[data-wallet-reveal-name]")) set("[data-wallet-reveal-name]", "node");
    }, lock: reveal, start: () => raw("[data-wallet-reveal-show]"), typed: "[data-wallet-reveal-name]", gives: "one two" },
    "RevealWalletSeed wizard": { open: async () => {
      answers.DeployServiceWallet = () => ({ deployment: null, wallet: { created: true, migrated: false, address: "abc", newWallet: "made" }, error: "" });
      const made = wizard("node");
      await made.open();
      if (!q("[data-wallet-read]")) await made.start();
      await until(() => q("[data-wallet-read]"), "the step of a new wallet");
    }, lock: '[data-wallet-panel="node"]', start: () => raw("[data-wallet-read]"), gives: "one two" },
    RevokeSessionRisk: click1(async () => {
      state.config.sessionConsent = consented;
      answers.GetSettingsState = () => settings("local");
      await fresh();
      await settingsPage()();
    }, '[data-session-revoke="session"]', { gives: {} }),
    RunImageUpdates: click1(settingsPage(), '[data-image-updates-action="run"]'),
    SaveCredentials: click1(fill1(setupCard("honeygain"), '[data-wizard-env="TOKEN"]', "mine"), '[data-wizard-action="save"]', { typed: '[data-wizard-env="TOKEN"]' }),
    SaveCustomService: click1(fill1(page("catalog", "[data-custom-edit]", '[data-custom-edit="custom-box"]'), '[data-custom-field="name"]', "mine"), "[data-custom-save]",
      { typed: '[data-custom-field="name"]', gives: custom("mine")[0] }),
    SaveImageUpdates: click1(async () => {
      await settingsPage()();
      pick("#image-updates-hour", "7");
    }, '[data-image-updates-action="save"]', { typed: "#image-updates-hour" }),
    SaveProxy: click1(fill1(fleetPage('[data-proxy-edit="1"]'), '[data-proxy-field="name"]', "mine"), "[data-proxy-save]", { typed: '[data-proxy-field="name"]', gives: proxies("mine").proxies[0] }),
    "SaveSettings currency": changes(settingsPage(), "#currency-select", "EUR", { gives: settings("local") }),
    "SaveSettings IP checks": changes(settingsPage(), '[data-ip-checks][value="off"]', true, { gives: settings("off") }),
    "SaveSettings variables": click1(fill1(settingsPage(), "[data-setting]:not([data-secret])", "http://mine.example.test"), "#save-settings", { typed: "[data-setting]:not([data-secret])", gives: settings("local") }),
    "SetActivityEnabled off": changes(page("activity", "#activity-delete"), "#activity-toggle", false),
    "SetActivityEnabled on": changes(async () => {
      answers.GetActivity = () => ({ ...activity, enabled: false });
      await page("activity", "#activity-delete, #activity-toggle")();
    }, "#activity-toggle", true),
    SetServerCommands: changes(dashboardPage(), "[data-server-commands-switch]", false),
    StartAsLead: click1(async () => {
      raw("#get-started");
      await until(() => q('[data-mode-choice="lead"]'), "the choice");
    }, '[data-mode-choice="lead"]'),
    StartProxiedCopy: click1(fleetPage(), copyOf("start", "helper")),
    StartService: click1(async () => {
      state.deployments[0].status = "exited";
      await dashboardPage()();
    }, row1("start")),
    StartServiceCopy: click1(async () => {
      state.copies.honeygain[0].status = "exited";
      await dashboardPage()();
    }, row1("start", "honeygain", 2)),
    StopProxiedCopy: click1(fleetPage(), copyOf("stop", "honeygain")),
    StopService: click1(dashboardPage(), row1("stop")),
    StopServiceCopy: click1(dashboardPage(), row1("stop", "honeygain", 2)),
    SwitchToLead: click1(async () => {
      answers.GetModeState = () => mode("https://home.example.test");
      await settingsPage("?[data-mode-action=summary]", '[data-mode-action="confirm-lead"]')();
    }, '[data-mode-action="leave"]', { gives: { name: "desk", serverUrl: "x", firewallError: "" } }),
    TestProxy: click1(fleetPage(), '[data-proxy-test="1"]', { gives: { exitIp: "198.51.100.9", ms: 5 } }),
    UndoStateBackup: click1(dashboardPage(), '[data-backup-action="undo"]'),
  };

  async function oneWrite(which) {
    const { open, start, lock, typed, gives = null } = writes[which];
    const [command] = which.split(" ");
    const gate = !state.config.firstRunComplete;
    rich();
    if (which.startsWith("DeployServiceWithAdminApproval")) admin();
    if (which === "DeployServiceLeavingRoute") state.route.recorded = { honeygain: 1 };
    if (!gate) await fresh();
    const calls = () => held[command].length;
    const locked = () => Boolean(q(lock)?.closest("[inert]"));
    const free = () => !q("main[inert], main [inert], .topbar [inert], .gate-actions [inert], .mode-choice[inert]");
    const wrong = [];
    const must = (what, ok) => { if (!ok) wrong.push(what); };
    held[command] = [];
    // Refused: it is free again, says why and keeps what was typed.
    await open();
    const text = typed && q(typed).value;
    await start();
    await until(() => calls() === 1, command);
    must("it is not locked", locked());
    held[command][0].fails("no such luck");
    await settle();
    must("it stays locked after a refusal", free());
    must("the refusal is not shown", said("no such luck") || q("main").textContent.includes("no such luck"));
    if (typed) must(`a refusal takes the text away: ${q(typed)?.value}`, q(typed)?.value === text);
    if (which !== "ExportStateBackup" && !gate) await page("catalog", "#catalog-search")();
    // Sent: until the answer it is not sent twice, however the page is drawn meanwhile.
    held[command] = [];
    await open();
    await start();
    await until(() => calls() === 1, `${command} again`);
    const same = async (when) => {
      must(`${when}: it is not locked`, locked());
      await start();
      await settle();
      must(`${when}: it was sent twice`, calls() === 1);
    };
    await same("at once");
    if (!gate) {
      await drawAgain();
      await same("drawn again");
      await page(command === "SaveCustomService" ? "fleet" : "catalog", "h1")();
      await open();
      await same("left and opened again");
    }
    await new Promise((resolve) => setTimeout(resolve, 46_000));
    must("after 45 s: it is not locked", locked());
    const again = q("[data-check-again]");
    if (again) must("the note stands in what is locked", !again.closest("[inert]") && again.closest("[role=status]")?.textContent.startsWith("Unknown"));
    // The answer frees it, although nothing that is read after it answers.
    hold(...Object.keys(answers).filter((one) => /^(Get|List|Unfinished|Background|Preflight|Refresh|Container)/.test(one)));
    held[command][0].works(gives);
    await settle();
    if (command === "StartAsLead") {
      // Rust has stored the choice: the other one stays locked until the state is read.
      must("it is free before the state is read", locked());
      held.GetAppState.forEach((one) => one.works(structuredClone(state)));
      await settle();
    }
    must("the answer does not free it", free());
    return [again ? "45 s" : "no limit", ...wrong];
  }

  // What another read of a page shows after each write that can have no answer. `now` changes
  // what is stored, and is called again before the answer that comes later.
  const stored = (now, shows) => ({ now, shows });
  const list = (what) => stored(() => {}, () => q("main").textContent.includes(`${what} ${round}`));
  const isGone = (now, at) => stored(now, () => !q(at));
  const read = (command, change) => {
    const before = answers[command];
    answers[command] = () => change(before());
  };
  const activityIs = (more) => () => { answers.GetActivity = () => ({ ...structuredClone(activity), ...more }); };
  const helperIs = (on) => () => { answers.BackgroundHelperStatus = () => ({ installed: on, running: on }); };
  const paidOut = stored(() => read("ListPayouts", (rows) => [{ ...rows[0], id: 7, method: `way ${round}` }]), () => q("[data-payouts-slug]").textContent.includes(`way ${round}`));
  const afterwards = {
    AcceptSessionRisk: isGone(() => { state.config.sessionConsent = consented; }, "[data-session-accept]"),
    AddFleetDevice: list("shed"), RemoveFleetDevice: list("shed"),
    AddProxyList: list("proxy"), ResetProxyUsage: list("proxy"), SaveProxy: list("proxy"),
    ApplyImport: stored(() => read("PreviewImport", (found) => {
      for (const one of found.rows) one.existing = { configured: true, deployed: false };
      return found;
    }), () => q("#import-preview").textContent.includes("already set up here")),
    CompleteOnboarding: stored(() => { state.config.firstRunComplete = true; }, () => Boolean(q("#refresh"))),
    ConfirmStateBackup: isGone(() => { state.stateBackups[0].state = "confirmed"; }, '[data-backup-action="confirm"]'),
    DeleteActivityData: isGone(activityIs({ containers: [] }), "[data-activity-expand]"),
    DeleteCustomService: list("box"), SaveCustomService: list("box"),
    DiscardPartialRestore: isGone(() => { answers.UnfinishedRestores = () => []; }, "[data-restore-discard]"),
    IgnoreDrift: isGone(() => { state.drift = {}; }, "[data-drift-action]"),
    InstallBackgroundHelper: stored(helperIs(true), () => Boolean(q("#bg-helper-toggle:checked") && q("#background-card .is-on"))),
    JoinCashPilot: isGone(() => {
      state.pairing = { serverUrl: "https://home.example.test", revision: `join ${round}`, lastHeartbeat: "", lastAttempt: "", lastError: "", errorCode: "" };
      answers.GetModeState = () => mode("https://home.example.test");
    }, "#join-form"),
    RecordPayout: paidOut, RemovePayout: paidOut,
    ReminderAction: isGone(() => { state.reminders.items = []; }, '[data-reminder-action="done"]'),
    RemoveBackgroundHelper: stored(helperIs(false), () => !q("#bg-helper-toggle").checked),
    RevokeSessionRisk: isGone(() => { state.config.sessionConsent = {}; }, '[data-session-revoke="session"]'),
    RunImageUpdates: stored(() => {}, () => q("#image-updates-slot").textContent.includes(` ${round}`)),
    SaveCredentials: stored(() => { answers.GetCredentials = () => ({ values: { EMAIL: "stored" }, savedSecrets: { TOKEN: true } }); }, () => q('[data-wizard-env="TOKEN"]').dataset.savedSecret === "true"),
    SaveImageUpdates: stored(() => read("GetImageUpdates", (view) => ({ ...view, settings: { ...view.settings, hour: 7 } })), () => q("#image-updates-slot").textContent.includes(` ${round}`) && q("#image-updates-hour").value === "7"),
    "SaveSettings currency": stored(() => { state.config.displayCurrency = round % 2 ? "USD" : "EUR"; }, () => q("#currency-select").value === state.config.displayCurrency),
    "SaveSettings IP checks": stored(() => { answers.GetSettingsState = () => settings("off"); }, () => q('[data-ip-checks][value="off"]').checked && Boolean(q("[data-ip-checks]:not(:checked):not([disabled])"))),
    "SaveSettings variables": stored(() => read("GetSettingsState", (view) => {
      view.environment[0].value = "http://mine.example.test";
      return view;
    }), () => q("[data-setting]:not([data-secret])").defaultValue === "http://mine.example.test" && q("#save-settings-note").textContent.includes("Saved")),
    "SetActivityEnabled off": stored(activityIs({ enabled: false }), () => !q("#activity-toggle").checked),
    "SetActivityEnabled on": stored(activityIs({ enabled: true }), () => q("#activity-toggle").checked),
    SetServerCommands: stored(() => { state.serverCommands.on = false; }, () => !q("[data-server-commands-switch]").checked),
    StartAsLead: stored(() => { state.config.mode = "lead"; }, () => Boolean(q("#providers-continue"))),
    UndoStateBackup: isGone(() => { for (const row of state.stateBackups) row.state = "none"; }, '[data-backup-action="undo"]'),
  };

  // A join from a computer that has a pairing already, and its answer never comes: whether the
  // form is still there after Check again, before and after what Rust stored.
  async function joinAgain(stored) {
    const none = { lastHeartbeat: "", lastAttempt: "", lastError: "", errorCode: "" };
    rich();
    state.pairing = { serverUrl: "https://first.example.test", revision: "1", ...none };
    await fresh();
    await settingsPage(...join)();
    set("#join-form [name=block]", "mine");
    await reads("JoinCashPilot", () => submit("#join-form"));
    const open = Boolean(q("#join-form"));
    await new Promise((resolve) => setTimeout(resolve, 46_000));
    if (stored) {
      state.pairing = { ...none, ...stored };
      answers.GetModeState = () => mode(stored.serverUrl);
    }
    click("[data-check-again]");
    await settle();
    await settle();
    return [open, Boolean(q("#join-form")), !q("main [inert], .topbar [inert]")];
  }

  // What the page shows after Check again, and after an answer that comes later still.
  async function readAgain(which) {
    const { open, start, gives = null } = writes[which];
    const [command] = which.split(" ");
    const { now, shows } = afterwards[which];
    const gate = !state.config.firstRunComplete;
    rich();
    if (!gate) await fresh();
    await open();
    held[command] = [];
    await start();
    await until(() => held[command].length === 1, command);
    await new Promise((resolve) => setTimeout(resolve, 46_000));
    round++;
    now();
    click("[data-check-again]");
    await settle();
    await settle();
    const seen = [shows(), !q("main [inert], .topbar [inert]")];
    round++;
    now();
    held[command][0].works(gives);
    await settle();
    await settle();
    return [...seen, shows()];
  }

  // The choices of a form that are no text: the new ones, after Check again.
  const choices = { ApplyImport: { '.import-pick[data-import-slug="helper"]': false }, SaveImageUpdates: { "#image-updates-hour": "12", "#image-updates-mode": "auto" } };

  // Check again finds the old state, the user types something new, and then the answer comes:
  // what is typed stays, and nothing says that it is saved.
  async function lateAnswer(which) {
    const { open, start, gives = null } = writes[which];
    const [command] = which.split(" ");
    const gate = !state.config.firstRunComplete;
    rich();
    if (!gate) await fresh();
    await open();
    held[command] = [];
    await start();
    await until(() => held[command].length === 1, command);
    await new Promise((resolve) => setTimeout(resolve, 46_000));
    click("[data-check-again]");
    await settle();
    await settle();
    const free = !q("main [inert], .topbar [inert]");
    // The forms of Dashboard and Settings that the user opens.
    for (const button of [backupForm, ...join]) {
      raw(button);
      await settle();
    }
    const typed = [...document.querySelectorAll(`main :is(${Object.keys(forms).join(", ")}) :is(input, textarea)`)]
      .filter((field) => /^(text|password|textarea|number)$/.test(field.type) && !field.disabled && !field.readOnly);
    for (const field of typed) {
      field.value = field.type === "number" ? "9" : "newer";
      field.dispatchEvent(new Event("input", { bubbles: true }));
    }
    const chosen = Object.entries(choices[which] ?? {});
    for (const [selector, value] of chosen) pick(selector, value);
    typed.push(...chosen.map(([selector]) => q(selector)));
    await settle();
    const now = (field) => [field.isConnected, field.value, field.checked];
    const before = typed.map(now);
    const toasts = () => [...(q("#toast-stack")?.children ?? [])];
    const shown = toasts();
    round++;
    afterwards[which].now();
    held[command][0].works(gives);
    await settle();
    await settle();
    const lost = typed.filter((field, i) => String(now(field)) !== String(before[i])).map((field) => field.outerHTML.slice(0, 120));
    return [free, typed.length > 0, lost, [...toasts().filter((one) => !shown.includes(one)), q("#save-settings-note")].map((one) => one?.textContent.trim()).filter(Boolean)];
  }

  const run = async () => {
    await until(() => q(".topbar, .gate-bar"), "the app");
    if (name === "") return [Object.keys(cases), Object.keys(forms), Object.keys(writes), Object.keys(afterwards)];
    const [kind, which] = name.split(": ");
    if (kind === "form") return inForm(which);
    if (kind === "again") return readAgain(which);
    if (kind === "late") return lateAnswer(which);
    return kind === "write" ? oneWrite(which) : cases[name]();
  };
  run().then(
    (result) => { q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); },
  );
}

const works = (n) => [n, true, true];
const nothing = [0, false, true];
const wanted = {
  "Note: shown once, however often it is drawn": [["news of the update"], ["news of the update"]],
  "Note: no note": [[], []],
  "Note: first run": [false, []],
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
  "Check: fails while an Add runs": [true, false, ...works(2)],
  "proxies: a page draw after the read that follows a failed copy": [true, true, false],
  "proxies: the read after a failed copy fails on another page": [false],
  "mode: an older draw": [true, false],
  "mode: the read after an action": [true, true, false],
  "IP checks: a save that runs": [["off", false, true, false, false], ["off", false, true, false, false], ["off", true, false, false, false], ["off"], 0],
  "IP checks: a page read that is older than the save": ["off", true, false, false, false],
  "IP checks: Check again reads the older state while the save ends": ["off", true, false, false, false],
  "IP checks: a save that fails": [["", false, false, true, true], ["local", true, false, false, false], true],
  "IP checks: a save and the read after it fail": [["", false, false, true, true], ["off", true, false, false, false]],
  "IP checks: a newer page after the save that failed": ["off", true, false, false, false],
  "IP checks: a save that fails on another page": [true, ["local", true, false, false, false]],
  "typed: Settings is drawn again while a restore form is open": ["a phrase"],
  "Settings: a page that cannot be read gives the button back": [false, true],
  "Settings: the file picker fails on another page": [false],
  "proxies: an overtaken read leaves a running Check alone": [true, true, true, false, false, ...works(1), true, true, true, false, false, ...works(1)],
  "Check: Cancel while the page cannot be read": [true, ...nothing],
  "Check: the page was left and opened again": [...nothing, "203.0.113.1:1080:u:p"],
  "Activity: closed and opened in the moment of the answer": [false],
  "Activity: the days change while a row is read": ["false", false],
  "Activity: other days that cannot be read": [true, "1", "false", 1],
  "Activity: Docker changes before the page is read again": [false, true],
  "Dashboard: a summary that comes after the page": ["222"],
  "joined: the page after Continue cannot be read": [false, true],
  "cash-outs: the keyboard closes the form": [true, false, false],
  "Activity: a row that was open when the page was left": ["false", false],
  "typed: Catalog, a new service while an older list comes": ["the next one", false],
  "typed: the Catalog search while a list comes": ["honey", true, 2, true],
  "Catalog: a list that fails is read again": [true, false, false, true],
  "typed: Import after the page was left": ["newer: {}", false],
  "typed: Import while a preview runs": ["newer: {}", false, false, "newer: {}", false, false, "newer: {}", false, false],
  "Import: an older file cannot be read": [true, false],
  "Import: a text that changed while its file is read is not sent": [0, "newer: {}"],
  "cash-outs: an older list": ["", true, false],
  "Dashboard: an older summary": ["222", "222"],
  "Dashboard: an older full state": ["333"],
  "Dashboard: two logs": [true, false, true, false],
  "Dashboard: a log after the page was left": [""],
  "Security: a status that fails on another page": [false],
  "Security: the Undo question is closed before its plan": [true, false, true, false],
  "Activity: a row opened again, the older answer first": [false, true, false],
  "Activity: a row opened again, the older one fails": [false, true, false],
  "Activity: a row closed before its answer": ["false", false, "false", false, false],
  "Check: the page is drawn again while it runs": [0, false, false, 2, true, true],
  "Activity: an older page": [true, false],
  "Activity: the page is read after a change, but it was left": ["honey", false],
  "page error: Fleet": ["Error: the page", true, "fleet", false, "Error: still not", true, "fleet", false, false],
  "page error: Activity": ["Error: the page", true, "activity", false, "Error: still not", true, "activity", false, false],
  "page error: Settings": ["Error: the page", true, "settings", false, "Error: still not", true, "settings", false, false],
  "page error: a page that was left before its error": ["honey", false],
  "typed: a page on screen that cannot be read again": ["one", false, true],
  "Catalog: an older list": [true, false],
  "Catalog: an older list that fails": [true, false],
  "an older draw fails: Settings": [false, true],
  "an older draw fails: the restores": [false, true],
  "an older draw fails: the mode": [false, true],
  "an older draw fails: Fleet": [false, true],
  "an older draw fails: the proxies": [false, true],
  "Import: an older preview fails": [true, false],
  "Import: a preview fails after the page was left": [false],
  "Fleet: an added list is the one on show": ["mine", true, ...works(2)],
  "Fleet: Edit after a draw that was given up": ["first", true, false],
  "typed: an editor that is opened again after its save": ["renamed", "renamed", "renamed", "renamed"],
  "typed: Import, a row while another preview runs": ["mine", false],
  "typed: Settings, a variable while the IP checks fail": ["mine", ["local", true, false, false, false]],
  "typed: a restore while another file is chosen": ["a phrase", "a phrase", true, false],
  "Activity: a switch that fails, and the read after it": [false, true, true, true, false],
  "Activity: rows open while the read after a removal hangs": [true],
  "no answer: Check again, and the answer that comes later": [["off", false, true, false, false], false, [false, true], ["local", true, false, false, false], false, ["off", true, false, false, false]],
  "focus: after a save": [true, true],
  "typed: a click that leaves a form comes first": [true, true, true, false],
  "typed: a secret that is to be removed": ["true"],
  "Fleet: another write of a card that is locked": [0, 1],
  "proxies: a copy that fails on another page": [false],
  "Fleet: the proxies cannot be read again": [true, true],
  "consent: a tick counts for one proxy": [true, false, true, false, true, false],
  "Wizard: the saved values of a form that is gone": [false],
  "Wizard: the cash-out form of the second service": [[["honeygain", "Honeygain", "honeygain", "honeygain", false], ["helper", "helper", "helper", "helper", true]], "honeygain", "mine"],
  "Wizard: a cash-out form while the list cannot be read": [true],
  "Dashboard: a service is removed while its forms are open": [[true, true, true, true], [false, false, false, true]],
  "Dashboard: the last backup is confirmed while two forms are open": [true, false, true, ["the first phrase", "a long phrase"], true, 2, 4, "backward", ["node", "node-one"]],
  "Catalog and Fleet: an editor whose service or proxy is gone": [false, false, true, false, false, true],
  "Catalog: Check again after a removal, and the answer that comes later": [true, false, false],
  "Fleet: a device is added, and Fleet cannot be read": [true, "", "worker", true, false],
  "page: left and opened again before the other page came": [true, "", false],
  "Dashboard: a reminder locks all of its service": [3, true, false, true, false],
  "Fleet: a write around one that runs": [0, 0, true, 1, 1],
  "proxies: an editor whose proxy is gone after a copy that fails": [true, false, true, false],
  "Activity: off and on while the networks are downloaded": [true, [false], false, true, [true], true, false],
  "Wizard: a Save while a Collect runs": [[1, "Credentials saved.", true, true, true, false], [1, "Credentials saved.", true, true, true, false], "Error: the newer login"],
  "Wizard: a Deploy while a Collect runs": [1],
  "Wizard: a Collect that ends after a Deploy": [[1, true, true], [1, true, true], [1, false, false], "Error: the same login"],
  "send: a page that fails while it is wired keeps the lock": [true, true],
  "Wizard: the stored values come after a Save": ["new", "new", "true", "new", "new", "new", "true", "new"],
  "Import: one app is saved and the next one fails": [false, true, true, true, "mine"],
  "Wizard: the stored values come after a Save that fails": ["stored", "mine"],
  "Wizard: the stored values come while an empty field is saved": [""],
  "consent: an answer while another choice is sent": [false, true],
  "page: a form that was in use is let go with its page": [1, 0],
  "page: a form that was in use is let go when it is closed": [1, 0],
  "Wizard: a draw while an empty field is saved": [true, ""],
  "Wizard: a card that is opened while its deploy runs": [true, "stored"],
  "Settings: a page that was read before Save Variables": ["http://new.example.test", "http://new.example.test"],
  "toast: a live region that is there before the first one": ["polite", 0, true, true],
  "Dashboard: the export form after the page was left": [["2026-02-03", "Error: the export"], true, ["", ""]],
  "Fleet: a refresh of the miners that is newer than the page": [true, 1, true, true, false, true],
  "Fleet: Check again shows the proxies while the fleet cannot be read": [true, false, true],
  "Settings: the two notes on the rows as Rust sends them": [true, true],
  "cash-outs: Check again and a newer list": [true, false],
  "Wizard: a Collect of another address fails": [true, false],
  "first run: StartAsLead": [true, false, true],
  "join: refused, on a server already": [true, true, true],
  "join: it went through to another server": [true, false, true],
  "join: it went through to the same server": [true, false, true],
  "Import: the rows after they were saved": [false, "", true],
};

// THE LISTS. Every form of app/shell.ts is a case below. So is every place in the screens
// that calls a command that writes, with the time it has: without an answer after 45 s the
// area says so, or it has no limit because the write can take minutes.
const LIMIT = `AcceptSessionRisk AddFleetDevice AddProxyList ApplyImport CompleteOnboarding ConfirmStateBackup
  DeleteActivityData DeleteCustomService DiscardPartialRestore IgnoreDrift InstallBackgroundHelper JoinCashPilot
  RecordPayout ReminderAction RemoveBackgroundHelper RemoveFleetDevice RemovePayout ResetProxyUsage RevokeSessionRisk
  RunImageUpdates SaveCredentials SaveCustomService SaveImageUpdates SaveProxy SaveSettings:currency
  SaveSettings:IP-checks SaveSettings:variables SetActivityEnabled:off SetActivityEnabled:on SetServerCommands
  StartAsLead UndoStateBackup`;
const NO_LIMIT = `AllowServerCommandsThroughFirewall CollectService CollectService:wizard CommandWorkerCopy DeleteProxy
  DeployProxiedCopy DeployService:drift DeployService:import DeployService:wizard DeployServiceLeavingRoute
  DeployServiceRouted DeployServiceWallet DeployServiceWithAdminApproval:import DeployServiceWithAdminApproval:wizard
  DeployToWorker EnableIsolation ExportIncomeCSV ExportStateBackup RefreshActivityNetworks RemoveProxiedCopy
  RemoveServiceReport RestoreStateBackup RetryServerCommandsFirewallRemoval RevealWalletSeed:dashboard RevealWalletSeed:wizard StartProxiedCopy
  StartService StartServiceCopy StopProxiedCopy StopService StopServiceCopy SwitchToLead TestProxy`;
// The page of these has no form with text.
const NO_FORM = `CompleteOnboarding DeleteActivityData DeleteCustomService SetActivityEnabled:off SetActivityEnabled:on StartAsLead`;
// These lock nothing. A copy, a file and a link change nothing that is stored.
const NO_LOCK = `CopySecret DismissReleaseNotice ExportCompose OpenLink OpenMyServer SetLanguage StartNoteShown WalletWordsWritten
  CancelSetup OpenWindowsUpdate RestartNow RestartToFirmware RunSetupStep SignOutNow StartDockerDesktop
  SecureVMInstall SecureVMOpenScreen SecureVMPickISO SecureVMPlace SecureVMRemoveHostCopies SecureVMSetMedia SecureVMStart
  SecureVMStop SecureVMUndo SecureVMVerify`; // the setup guide and the Secure VM page have a state of their own
const words = (text) => text.trim().split(/\s+/).map((word) => word.replace(":", " ").replace("-", " "));

const source = new URL("../src/", import.meta.url);
const files = readdirSync(source, { recursive: true }).filter((file) => file.endsWith(".ts") && !file.startsWith("bridge"));
const shell = readFileSync(new URL("app/shell.ts", source), "utf8");
const FORMS = [...shell.match(/export const FORMS[^=]*= \[(.*?)\n\];/s)[1].matchAll(/^ {2}\["([^"]+)"/gm)].map(([, at]) => at);
const called = {};
for (const file of files) {
  const text = readFileSync(new URL(file, source), "utf8");
  const names = text.match(/import \{([^}]*)\} from "[^"]*bridge\/app"/)?.[1].split(",").map((name) => name.trim()).filter((name) => TABLE.has(name)) ?? [];
  const code = text.replace(/^import [^;]*;/gm, "").replace(/\/\*.*?\*\/|(?<![:"])\/\/[^\n]*/gs, "")
    .replace(/\blacks\(\w+\)/g, ""); // asks whether the command is there, and sends nothing
  for (const name of names) called[name] = (called[name] ?? 0) + (code.match(new RegExp(`\\b${name}\\b`, "g")) ?? []).length;
}
const writes = Object.keys(called).filter((name) => ![...READS, ...words(NO_LOCK)].includes(name)).flatMap((name) => Array(called[name]).fill(name));
const listed = [...words(LIMIT), ...words(NO_LIMIT)];
assert.deepEqual(listed.map((name) => name.split(" ")[0]).sort(), writes.sort(), "every call of a command that writes is a case");

const [cases, forms, sends, again] = await openPage(scenario, "");
assert.deepEqual(cases.sort(), Object.keys(wanted).sort(), "every case has its answer in the table");
assert.deepEqual(forms.sort(), FORMS.sort(), "every form is a case");
assert.deepEqual(sends.sort(), listed.sort(), "every write is a case");
assert.deepEqual(again.sort(), words(LIMIT).sort(), "every write with a time limit says what is read again");
for (const at of FORMS) wanted[`form: ${at}`] = [];
for (const name of words(LIMIT)) Object.assign(wanted, { [`write: ${name}`]: ["45 s"], [`again: ${name}`]: [true, true, true], [`late: ${name}`]: [true, !words(NO_FORM).includes(name), [], []] });
for (const name of words(NO_LIMIT)) wanted[`write: ${name}`] = ["no limit"];
await checkPages("late answers DOM", wanted, async (name, result) => {
  assert.deepEqual(await openPage(scenario, name), result);
});
