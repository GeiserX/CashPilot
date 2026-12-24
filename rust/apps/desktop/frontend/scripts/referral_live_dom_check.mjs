// The provider links of an open setup card follow every change of the backend's
// in-use read, live, in the real app in headless Chrome:
//
//   deploy:       a local deploy (EarnApp) swaps the signup for the account links
//                 and shows the device step with its account link;
//   removal:      the service goes; the deploy note and its device step go with
//                 it, and the signup comes back;
//   save:         saving an account (MystNodes) swaps the links; the typed values stay;
//   worker-only:  a deploy to a worker (Honeygain) swaps them too;
//   unknown:      a read that could not decide shows no provider link at all;
//   balance:      a read that finds a balance puts the service in use;
//   first change: the first change after start redraws the open Catalog;
//   stale read:   a read that answers after a newer one is dropped;
//   failed read:  a read that fails after a save leaves every link unknown;
//   fleet:        removing a worker's copy, or the worker, from Fleet takes the
//                 service out of use;
//   reminders:    Money waiting opens a referral provider's page only while in use.
// Every button a redraw draws opens its link (or copies its code) when clicked.
//
// The catalog URLs come from services/*.yml, character for character. Then each
// mutation breaks one part of the redraw in the built bundle, and each must turn
// its transition red.
//
//   node scripts/run_dom_checks.mjs referral_live
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { bundle, checkPages, openPage } from "./app_page.mjs";

const SERVICES = new URL("../../../../../services/bandwidth/", import.meta.url);

/** One top-level block's scalar, as written in the service file. */
function field(text, block, key) {
  const body = text.split(/\n(?=[a-z_]+:)/).find((part) => part.startsWith(`${block}:`)) || "";
  const line = body.split("\n").find((row) => row.startsWith(`  ${key}:`));
  return line ? line.slice(line.indexOf(":") + 1).trim().replace(/^"(.*)"$/, "$1") : "";
}

function provider(slug, env) {
  const text = readFileSync(new URL(`${slug}.yml`, SERVICES), "utf8");
  const reward = field(text, "daily_reward", "url");
  const device = field(text, "device_link", "url");
  return {
    slug, name: slug, category: "bandwidth", status: "active", website: field(text, "", "website") || `https://${slug}.example`,
    description: "", shortDescription: "",
    referral: { signupUrl: field(text, "referral", "signup_url"), code: field(text, "referral", "code"), codeEntry: "", program: null, bonus: { referrer: "", referee: "" }, account: null },
    cashout: { method: "redirect", dashboardUrl: field(text, "cashout", "dashboard_url"), minAmount: 0, currency: "USD", notes: "" },
    dailyReward: reward ? { exists: true, what: "A daily prize", window: "day", claim: "dashboard", url: reward, site: new URL(reward).hostname.split(".").slice(-2).join(".") } : undefined,
    deviceLink: device ? { idEnv: field(text, "device_link", "id_env"), url: device, steps: "Open the link." } : undefined,
    docker: { image: `fixture/${slug}:1`, env, ports: [], volumes: [] },
    requirements: { residentialIp: true },
    manualOnly: false,
  };
}

const services = [
  provider("earnapp", [{ key: "EARNAPP_UUID", label: "Device id", required: true }]),
  provider("mysterium", [{ key: "MYST_EMAIL", label: "Account email", required: true }]),
  provider("honeygain", [{ key: "HONEYGAIN_EMAIL", label: "Email", required: true }]),
];
// EarnApp's code also sits beside its signup with a Copy button (referral.code_entry).
services[0].referral.codeEntry = services[0].referral.code;
for (const service of services) assert.ok(service.referral.signupUrl && service.referral.code && service.cashout.dashboardUrl, `${service.slug}: catalog values read`);
assert.ok(services[0].deviceLink, "earnapp: device link read");

function livePage(services) {
  const state = {
    config: { firstRunComplete: true },
    services,
    deployments: [],
    runtime: { available: true },
    currencies: ["USD"],
    scaling: {},
    workerTargets: [{ id: 23, name: "garage", online: true, services: [] }],
    inUse: [], inUseUnknown: [], inUseAllUnknown: false,
  };
  const events = {};
  const typed = {};
  // hold: the next GetAppState reads the state at once but answers only when
  // released; failNext: the next one fails; adminStep: optional handler for DeployAdminStep.
  const control = { hold: null, failNext: false, adminStep: null, savedCreds: {} };
  const opened = [];
  const copied = [];
  window.onQuestion = () => true;
  window.onListen = (name, send) => { events[name] = send; };
  window.onOpen = (url) => { opened.push(url); };
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { async writeText(text) { copied.push(text); } } });
  window.answers = new Proxy({
    async GetAppState() {
      if (control.failNext) {
        control.failNext = false;
        throw new Error("read failed");
      }
      const snapshot = structuredClone(state);
      const hold = control.hold;
      control.hold = null;
      if (hold) await hold;
      return snapshot;
    },
    async RemoveFleetDevice(id) {
      if (id === 23) {
        state.fleetGone = true;
        state.workerTargets[0].services = [];
        state.inUse = state.inUse.filter((item) => item !== "honeygain");
      }
      return window.answers.GetFleetState();
    },
    async GetFleetState() {
      const services = state.fleetGone ? [] : state.workerTargets[0].services;
      return {
        workers: 1, mobiles: 0, online: 1, services: services.length, uiUrl: "", localApiUrl: "", apiKeySaved: false, apiListening: true, workerSnippet: "", mobileSnippet: "",
        reach: { open: true, hubOff: false, thisPcOnly: false, notListening: false, listen: "" },
        devices: state.fleetGone ? [] : [{ id: 23, name: "garage", kind: "worker", endpoint: "", os: "linux", arch: "amd64", status: "online", services, lastSeen: "", createdAt: "" }],
        workerCommands: { "23": { reason: "", copies: services.map((slug) => ({ slug, status: "running", instance: 1, managed: true })) } },
      };
    },
    async CommandWorkerCopy(workerId, slug, command) {
      if (command === "remove") {
        state.workerTargets[0].services = state.workerTargets[0].services.filter((item) => item !== slug);
        state.inUse = state.inUse.filter((item) => item !== slug);
      }
      return "done";
    },
    async GetCredentials(slug) { return { values: control.savedCreds[slug] || {}, savedSecrets: {} }; },
    async DeployAdminStep(slug) { return control.adminStep ? await control.adminStep(slug) : { needed: false }; },
    async SaveCredentials(slug, values) {
      typed[slug] = values;
      if (slug === "mysterium" && values.MYST_EMAIL) state.inUse = [...state.inUse, slug];
    },
    async DeployService(slug, values) {
      typed[slug] = values;
      state.deployments = [...state.deployments, { slug, image: `fixture/${slug}:1`, status: "running", instances: 1 }];
      state.inUse = [...state.inUse, slug];
      return state.deployments.at(-1);
    },
    async DeployServiceWithAdminApproval(slug, values) {
      typed[slug] = values;
      state.deployments = [...state.deployments, { slug, image: `fixture/${slug}:1`, status: "running", instances: 1 }];
      state.inUse = [...state.inUse, slug];
      return state.deployments.at(-1);
    },
    async GetSettingsState() {
      return { currency: "USD", retentionDays: 90, environment: [], collectors: [], launchAtLogin: false, minimizeToTray: false, locale: "en", updateChannel: "stable" };
    },
    async PreviewImport() {
      return {
        source: "docker-compose",
        sourceName: "Docker Compose",
        rows: [{ slug: "earnapp", name: "earnapp", state: "ready", selected: true, fields: [] }],
        notImported: [],
        notices: [],
      };
    },
    async ApplyImport() {
      return { saved: ["earnapp"], kept: {} };
    },
    async DeployToWorker(slug) {
      state.workerTargets[0].services = [slug];
      state.inUse = [...state.inUse, slug];
      return { worker: "garage", containerId: "fixture" };
    },
  }, { get: (app, name) => async (...args) => app[name]?.(...args) ?? null });

  const q = (selector, from = document) => from.querySelector(selector);
  const pause = () => new Promise((resolve) => setTimeout(resolve, 10));
  async function until(predicate, description) {
    for (let i = 0; i < 150; i++) {
      if (predicate()) return true;
      await pause();
    }
    throw Error("Waiting for " + description);
  }
  const card = (slug) => q(`[data-form-slug="${slug}"]`);
  const service = (slug) => services.find((item) => item.slug === slug);
  /** Every address a person can open or read on the card: link targets, text and tooltips. */
  const seen = (slug) => {
    const node = card(slug);
    if (!node) return "";
    const attrs = [...node.querySelectorAll("*")].flatMap((el) => ["data-url", "href", "title", "aria-label", "value"].map((name) => el.getAttribute(name) || ""));
    return [node.textContent, ...attrs, ...[...node.querySelectorAll("input")].map((input) => input.value)].join("\n");
  };
  const has = (slug, url) => seen(slug).includes(url);
  const signup = (slug) => has(slug, service(slug).referral.signupUrl);
  const dashboard = (slug) => [...card(slug).querySelectorAll("[data-url]")].some((el) => el.dataset.url === service(slug).cashout.dashboardUrl);
  const reward = (slug) => [...card(slug).querySelectorAll("[data-daily-reward] [data-url]")].length > 0;
  const status = (slug) => q(`[data-deploy-panel="${slug}"] [data-deploy-notice]`)?.dataset.deployNotice;
  /** Click the card's (or the node's) button for url: it must open that url, once. */
  const opens = (url, from) => {
    const button = [...from.querySelectorAll("[data-url]")].find((el) => el.dataset.url === url);
    if (!button) return false;
    const before = opened.length;
    button.click();
    return opened.length === before + 1 && opened.at(-1) === url;
  };

  async function open(slug) {
    q('[data-view="catalog"]').click();
    await until(() => q(`[data-service="${slug}"]`), `catalog row ${slug}`);
    q(`[data-service="${slug}"]`).click();
    await until(() => card(slug) && q('[data-wizard-action="deploy"]', card(slug)), `setup card ${slug}`);
    await pause();
  }
  const backendChanged = async () => { events["deployment:changed"]?.(); await pause(); await pause(); };

  async function exercise() {
    await until(() => q('[data-view="catalog"]'), "dashboard");
    const out = {};

    // Money waiting on the Dashboard: a referral provider's page shows only while
    // the read says it is in use, and a failed read takes it away.
    const reminderUrl = service("earnapp").cashout.dashboardUrl;
    const reminderOpen = () => [...document.querySelectorAll(".money-waiting [data-url]")].some((el) => el.dataset.url === reminderUrl);
    state.inUse = ["earnapp"];
    state.reminders = { joined: false, serverUrl: "", unknown: false, muted: [], items: [{
      slug: "earnapp", name: "earnapp", rule: "cash-out", kind: "cash-out", action: "withdraw", title: "Cash out", loss: "Money can be lost.",
      occurrence: "2026-12-01", stage: "ready", due: "", daysLeft: null, censored: false, how: "", url: reminderUrl, source: "", checked: "", canDone: true, canSnooze: true }] };
    await backendChanged();
    out.reminderOpensInUse = reminderOpen();
    // A read that lists the reminder but cannot decide the service's use.
    state.inUse = [];
    state.inUseUnknown = ["earnapp"];
    await backendChanged();
    out.reminderGoneWhenUnknown = !reminderOpen();
    state.inUse = ["earnapp"];
    state.inUseUnknown = [];
    await backendChanged();
    out.reminderBackInUse = reminderOpen();
    control.failNext = true;
    await backendChanged();
    out.reminderGoneOnFailedRead = !reminderOpen();
    // The list came from the failed read too: "Could not check", no stale rows.
    out.reminderUnknownOnFailedRead = Boolean(q(".money-waiting")) && !q("[data-reminder]");
    state.inUse = [];
    state.reminders = null;
    await backendChanged();

    // Deploy on this computer: the signup goes, the account links and the device step come.
    const uuid = "sdk-node-" + "a".repeat(32);
    await open("earnapp");
    out.beforeDeploySignup = signup("earnapp") && !dashboard("earnapp");
    // The first in-use change after start redraws the open card too.
    state.inUse = ["earnapp"];
    await backendChanged();
    out.firstChangeRedraws = !signup("earnapp") && dashboard("earnapp");
    state.inUse = [];
    await backendChanged();
    out.firstChangeBack = signup("earnapp") && !dashboard("earnapp");
    q('[data-wizard-env="EARNAPP_UUID"]', card("earnapp")).value = uuid;
    q('[data-wizard-action="deploy"]', card("earnapp")).click();
    const deviceUrl = service("earnapp").deviceLink.url.replace("${EARNAPP_UUID}", uuid);
    await until(() => status("earnapp") === "ok" && q('[data-deploy-panel="earnapp"]').textContent.includes(deviceUrl), "deploy note with the device step").catch(() => {});
    out.deployDeviceStep = q('[data-deploy-panel="earnapp"]')?.textContent.includes(deviceUrl) || false;
    out.deployNoSignup = !signup("earnapp");
    out.deployDashboard = dashboard("earnapp");
    out.deployKeepsInput = q('[data-wizard-env="EARNAPP_UUID"]', card("earnapp")).value === uuid;
    // The buttons the redraw drew work.
    out.deployDashboardOpens = opens(service("earnapp").cashout.dashboardUrl, card("earnapp"));

    // The next read cannot decide: the note stays, its device step and every link go.
    state.inUseUnknown = ["earnapp"];
    state.inUse = state.inUse.filter((slug) => slug !== "earnapp");
    await backendChanged();
    out.unknownDropsDeviceStep = status("earnapp") === "ok" && !has("earnapp", "https://earnapp.com/r/") && !signup("earnapp") && !dashboard("earnapp");
    // In use again: the device step is back, from the current state.
    state.inUseUnknown = [];
    state.inUse = [...state.inUse, "earnapp"];
    await backendChanged();
    out.inUseAgainDeviceStep = q('[data-deploy-panel="earnapp"]')?.textContent.includes(deviceUrl) || false;

    // Removed while the card is open: the note, its device step and the account links go.
    state.deployments = state.deployments.filter((item) => item.slug !== "earnapp");
    state.inUse = state.inUse.filter((slug) => slug !== "earnapp");
    await backendChanged();
    out.removalDropsDeviceStep = !has("earnapp", deviceUrl) && !has("earnapp", "https://earnapp.com/r/");
    out.removalDropsNote = status("earnapp") !== "ok";
    out.removalSignupBack = signup("earnapp") && !dashboard("earnapp");
    out.removalKeepsInput = q('[data-wizard-env="EARNAPP_UUID"]', card("earnapp")).value === uuid;
    out.removalSignupOpens = opens(service("earnapp").referral.signupUrl, card("earnapp"));
    const code = service("earnapp").referral.codeEntry;
    const copy = q(`[data-copy-text="${code}"]`, card("earnapp"));
    copy?.click();
    await pause();
    out.removalCopyCode = copied.at(-1) === code && copied.length === 1;

    // A read with a balance puts it in use (the backend's decision) while the card is open.
    state.inUse = [...state.inUse, "earnapp"];
    state.summary = { breakdown: [{ platform: "earnapp", balance: 1.5, currency: "USD" }] };
    await backendChanged();
    out.balanceSwapsLinks = !signup("earnapp") && dashboard("earnapp");
    out.balanceNoStaleDeviceStep = !has("earnapp", deviceUrl);

    // Save an account: the links swap and the typed value stays.
    await open("mysterium");
    out.beforeSaveSignup = signup("mysterium") && !dashboard("mysterium");
    q('[data-wizard-env="MYST_EMAIL"]', card("mysterium")).value = "me@example.com";
    q('[data-wizard-env="MYST_EMAIL"]', card("mysterium")).dataset.edited = "true";
    // A backend event's read starts before the save and answers after the save's
    // own read: it must not bring the signup back.
    let release;
    control.hold = new Promise((resolve) => { release = resolve; });
    events["deployment:changed"]?.();
    await pause();
    q('[data-wizard-action="save"]', card("mysterium")).click();
    await until(() => q('[data-output-slug="mysterium"]')?.textContent.startsWith("Credentials saved."), "save note");
    await until(() => !signup("mysterium"), "links after save").catch(() => {});
    out.saveNoSignup = !signup("mysterium");
    out.saveDashboard = dashboard("mysterium");
    out.saveDashboardOpens = opens(service("mysterium").cashout.dashboardUrl, card("mysterium"));
    out.saveKeepsInput = q('[data-wizard-env="MYST_EMAIL"]', card("mysterium")).value === "me@example.com";
    release();
    await pause();
    await pause();
    out.staleReadDropped = !signup("mysterium") && dashboard("mysterium");

    // A deploy to a worker only.
    await open("honeygain");
    out.beforeWorkerSignup = signup("honeygain") && !dashboard("honeygain") && !reward("honeygain");
    q('[data-wizard-env="HONEYGAIN_EMAIL"]', card("honeygain")).value = "me@example.com";
    const where = q("[data-wizard-where]", card("honeygain"));
    where.value = "23";
    where.dispatchEvent(new Event("change", { bubbles: true }));
    q('[data-wizard-action="deploy"]', card("honeygain")).click();
    await until(() => status("honeygain") === "ok", "worker deploy note");
    await until(() => !signup("honeygain"), "links after the worker deploy").catch(() => {});
    out.workerNoSignup = !signup("honeygain");
    out.workerDashboard = dashboard("honeygain") && reward("honeygain");
    out.workerRewardOpens = opens(service("honeygain").dailyReward.url, card("honeygain"));

    // The read after a save fails: in use is unknown now, so no provider link at all.
    control.failNext = true;
    q('[data-wizard-action="save"]', card("honeygain")).click();
    await until(() => (q('[data-output-slug="honeygain"]')?.textContent || "").length > "Credentials saved.".length, "save note with the failed read").catch(() => {});
    out.failedReadUnknown = !signup("honeygain") && !dashboard("honeygain") && !reward("honeygain");
    await backendChanged();
    out.failedReadRecovers = !signup("honeygain") && dashboard("honeygain");

    // The next read cannot decide: no provider link at all.
    state.inUse = state.inUse.filter((slug) => slug !== "honeygain");
    state.inUseUnknown = ["honeygain"];
    await backendChanged();
    const hg = service("honeygain");
    out.unknownNoLinks = ![hg.referral.signupUrl, hg.cashout.dashboardUrl, hg.dailyReward.url].some((url) => [...card("honeygain").querySelectorAll("[data-url]")].some((el) => el.dataset.url === url) || has("honeygain", url));

    // Removing the worker's last copy from the Fleet page takes it out of use.
    state.inUseUnknown = [];
    state.inUse = [...state.inUse, "honeygain"];
    await backendChanged();
    out.fleetBeforeNoSignup = !signup("honeygain") && dashboard("honeygain");
    q('[data-view="fleet"]').click();
    const remove = '[data-worker-copy="remove"][data-slug="honeygain"]';
    await until(() => q(remove), "the worker copy on Fleet");
    q(remove).click();
    await until(() => !q(remove), "the copy gone").catch(() => {});
    await pause();
    // Headless Chrome's timers stall on the Catalog, so open() only passes through it.
    await open("honeygain");
    out.remoteRemovalSignupBack = signup("honeygain") && !dashboard("honeygain");

    // Removing the whole worker from Fleet takes its copies, and the service, out of use.
    state.workerTargets[0].services = ["honeygain"];
    state.inUse = [...state.inUse, "honeygain"];
    await backendChanged();
    out.deviceBeforeNoSignup = !signup("honeygain") && dashboard("honeygain");
    q('[data-view="fleet"]').click();
    await until(() => q('[data-remove-device="23"]'), "the worker on Fleet");
    q('[data-remove-device="23"]').click();
    await until(() => !q('[data-remove-device="23"]'), "the worker gone").catch(() => {});
    await pause();
    await open("honeygain");
    out.deviceRemovalSignupBack = signup("honeygain") && !dashboard("honeygain");

    // Finding 5: if the post-deploy refresh fails, a later successful refresh sets
    // seenInUse so a subsequent removal drops the deploy note and its device step.
    state.deployments = [];
    state.inUse = [];
    state.inUseUnknown = [];
    state.summary = null;
    await open("earnapp");
    control.failNext = true;
    q('[data-wizard-env="EARNAPP_UUID"]', card("earnapp")).value = uuid;
    q('[data-wizard-action="deploy"]', card("earnapp")).click();
    await until(() => status("earnapp") === "ok", "deploy note after failed post-deploy refresh").catch(() => {});
    out.failedPostDeployKeepsNote = status("earnapp") === "ok" && !has("earnapp", deviceUrl);
    await backendChanged();
    out.laterRefreshRestoresDeviceStep = q('[data-deploy-panel="earnapp"]')?.textContent.includes(deviceUrl) || false;
    state.deployments = [];
    state.inUse = [];
    await backendChanged();
    out.laterRefreshRemovalDropsNote = status("earnapp") !== "ok" && !has("earnapp", deviceUrl);

    // Finding 6 (wizard): a heartbeat changing another service's eligibility while
    // DeployAdminStep is in flight OR while the consent panel is open must keep the
    // consent panel connected and let Continue complete the deploy.
    let releaseAdminStep;
    const adminStepStarted = new Promise((resolve) => {
      control.adminStep = async () => {
        resolve();
        await new Promise((done) => { releaseAdminStep = done; });
        return { needed: true, kind: "firewall-rule", ruleName: "CashPilot EarnApp", program: "C:\\Program Files\\EarnApp\\earnapp.exe", networks: ["private"] };
      };
    });
    q('[data-wizard-env="EARNAPP_UUID"]', card("earnapp")).value = uuid;
    q('[data-wizard-action="deploy"]', card("earnapp")).click();
    await adminStepStarted;
    // Redraw while DeployAdminStep is awaiting (replaces old panel before askDeployConsent runs).
    state.inUse = ["mysterium"];
    await backendChanged();
    releaseAdminStep();
    await until(() => q('[data-deploy-panel="earnapp"] [data-deploy-consent="go"]'), "wizard consent panel").catch(() => {});
    // Redraw while the consent panel is open.
    state.inUse = [];
    await backendChanged();
    const wizardGo = q('[data-deploy-panel="earnapp"] [data-deploy-consent="go"]');
    out.wizardConsentSurvivesRedraw = Boolean(wizardGo?.isConnected);
    if (wizardGo) {
      wizardGo.click();
      await until(() => status("earnapp") === "ok", "wizard deploy after consent").catch(() => {});
    }
    out.wizardConsentDeploys = status("earnapp") === "ok";
    control.adminStep = null;

    // Finding 6 (import): a full Import redraw from a heartbeat while the consent
    // panel is open must keep the consent panel connected and let Continue deploy.
    state.deployments = [];
    state.inUse = [];
    control.savedCreds.earnapp = { EARNAPP_UUID: uuid };
    control.adminStep = async () => ({ needed: true, kind: "firewall-rule", ruleName: "CashPilot EarnApp", program: "C:\\Program Files\\EarnApp\\earnapp.exe", networks: ["private"] });
    q('[data-view="settings"]').click();
    await until(() => q('[data-view="import"]'), "import button on settings");
    q('[data-view="import"]').click();
    await until(() => q("#import-paste"), "import page");
    // Review 6335081975 (outside diff): eligibility refresh before first preview
    // must preserve selected files in #import-files.
    const dt = new DataTransfer();
    dt.items.add(new File(["services:\n  earnapp:\n    image: fixture/earnapp:1"], "docker-compose.yml", { type: "text/yaml" }));
    q("#import-files").files = dt.files;
    state.inUse = ["mysterium"];
    await backendChanged();
    const keptFiles = q("#import-files")?.files;
    out.importFilesSurviveRedraw = keptFiles?.length === 1 && keptFiles[0].name === "docker-compose.yml";
    q("#import-files").files = new DataTransfer().files;
    state.inUse = [];
    await backendChanged();
    q("#import-paste").value = "services:\n  earnapp:\n    image: fixture/earnapp:1";
    q("#import-preview-btn").click();
    await until(() => q("#import-apply-btn"), "import preview");
    q("#import-apply-btn").click();
    await until(() => q('[data-import-deploy="earnapp"]'), "import deploy button");
    q('[data-import-deploy="earnapp"]').click();
    await until(() => q('[data-import-deploy-panel="earnapp"] [data-deploy-consent="go"]'), "import consent panel").catch(() => {});
    state.inUse = ["mysterium"];
    await backendChanged();
    const importGo = q('[data-import-deploy-panel="earnapp"] [data-deploy-consent="go"]');
    out.importConsentSurvivesRedraw = Boolean(importGo?.isConnected);
    if (importGo) {
      importGo.click();
      await until(() => q('[data-import-deploy-panel="earnapp"] [data-deploy-notice]')?.dataset.deployNotice === "ok", "import deploy after consent").catch(() => {});
    }
    out.importConsentDeploys = q('[data-import-deploy-panel="earnapp"] [data-deploy-notice]')?.dataset.deployNotice === "ok";

    // Review 6338513390 (4919333427): clicking Save again while an Import consent
    // panel is open replaces importDeploys, so the old consent panel must be
    // cancelled (not reconnected) and a fresh Deploy + Continue must succeed.
    state.deployments = [];
    state.inUse = [];
    q("#import-apply-btn").click();
    await until(() => q('[data-import-deploy="earnapp"]') && !q('[data-import-deploy-panel="earnapp"] [data-deploy-notice]'), "fresh import apply");
    q('[data-import-deploy="earnapp"]').click();
    await until(() => q('[data-import-deploy-panel="earnapp"] [data-deploy-consent="go"]'), "import consent before re-apply").catch(() => {});
    const oldImportGo = q('[data-import-deploy-panel="earnapp"] [data-deploy-consent="go"]');
    q("#import-apply-btn").click();
    await pause();
    await pause();
    out.importReapplyDropsOldConsent = Boolean(oldImportGo) && !oldImportGo.isConnected && !q('[data-import-deploy-panel="earnapp"] [data-deploy-consent="go"]');
    q('[data-import-deploy="earnapp"]')?.click();
    await until(() => q('[data-import-deploy-panel="earnapp"] [data-deploy-consent="go"]'), "fresh import consent after re-apply").catch(() => {});
    const freshImportGo = q('[data-import-deploy-panel="earnapp"] [data-deploy-consent="go"]');
    if (freshImportGo) {
      freshImportGo.click();
      await until(() => q('[data-import-deploy-panel="earnapp"] [data-deploy-notice]')?.dataset.deployNotice === "ok", "fresh import deploy after re-apply").catch(() => {});
    }
    out.importReapplyFreshConsentDeploys = q('[data-import-deploy-panel="earnapp"] [data-deploy-notice]')?.dataset.deployNotice === "ok";
    control.adminStep = null;

    return out;
  }
  window.addEventListener("load", async () => {
    try {
      document.querySelector("#result").textContent = JSON.stringify(await exercise());
    } catch (error) {
      document.querySelector("#result").textContent = JSON.stringify({ error: String(error) });
    }
  });
}

const good = await openPage(livePage, services);
const keys = Object.keys(good);
assert.ok(!good.error, `the live page ran: ${good.error}`);
const red = keys.filter((key) => good[key] !== true);
assert.deepEqual(red, [], `every transition holds on the real app: ${JSON.stringify(good)}`);
console.log(`referral live DOM: ${keys.length} transitions passed`);

// Each break must turn the transition it breaks red.
const MUTATIONS = {
  "no redraw after a save or deploy": ["function redrawWizardLinks(slug) {", "function redrawWizardLinks(slug) {\n  return;", ["saveNoSignup", "workerNoSignup"]],
  "no read after a save": [/(credentialsSaved"\)\);\s*try \{\s*)await loadAppState(?:\$\d+)?\(\);/, "$1await Promise.resolve();", ["saveNoSignup", "saveDashboard"]],
  "the note outlives a removal": ["if (link?.seenInUse && inUse === false) {", "if (false) {", ["removalDropsNote"]],
  // As it was: drawn right after a deploy, always as in use.
  "the device step ignores the state": [/if \(!link \|\| !id \|\| inUse !== true\) return "";([\s\S]*?accountLink\(service, link\.url, )inUse\)/, 'if (!link || !id) return "";$1true)', ["unknownDropsDeviceStep"]],
  "no redraw on a backend change": ["if (linksChanged) {", "if (false) {", ["removalSignupBack", "balanceSwapsLinks", "unknownNoLinks"]],
  "a stale read lands": ["if (scope === \"all\" && request < lastFullRead) return;", "", ["staleReadDropped"]],
  "a failed read keeps the old use": [/(if \(scope === "all" && state && request > lastFullRead\) \{)/, "$1 if (true) throw error;", ["failedReadUnknown"]],
  "no read after a worker removal": [/(RemoveFleetDevice(?:\$\d+)?\(id\), async \(\) => \{)\s*await loadAppState(?:\$\d+)?\(\)\.catch\(\(\) => \{\s*\}\);/, "$1", ["deviceRemovalSignupBack"]],
  "reminder links ignore the read": ["const open = item.url ? accountLink(service, item.url, inUse) : \"\";", "const open = item.url;", ["reminderGoneWhenUnknown"]],
  "a failed read keeps the reminders": [/const reminders(\d*) = state\.reminders && !state\.reminders\.joined \? \{[^}]*\} : state\.reminders;/, "const reminders$1 = state.reminders;", ["reminderUnknownOnFailedRead"]],
  "no read after a fleet removal": [/if \(command === "remove"\) await loadAppState(?:\$\d+)?\(\)\.catch\(\(\) => \{\s*\}\);/, "", ["remoteRemovalSignupBack"]],
  "unknown reads as not in use": ["if (snap.inUseAllUnknown || (snap.inUseUnknown || []).includes(slug)) return null;", "", ["unknownNoLinks"]],
  "re-apply keeps old import consent": ['closeForm("[data-import-deploy-panel], [data-third-party-ack]");', "", ["importReapplyDropsOldConsent", "importReapplyFreshConsentDeploys"]],
};
await checkPages("referral live DOM, control", MUTATIONS, async (name, [old, replacement, expect]) => {
  const count = typeof old === "string" ? bundle.split(old).length - 1 : (bundle.match(new RegExp(old.source, "g")) || []).length;
  assert.equal(count, 1, "the control no longer applies");
  const broken = await openPage(livePage, services, { script: bundle.replace(old, replacement) });
  assert.ok(expect.some((key) => broken[key] === false), `nothing in ${expect.join(" or ")} turned red\n${JSON.stringify(broken)}`);
});
