// Run it with: node scripts/run_dom_checks.mjs question
//
// THE RULE: only a click on OK is a yes. The real app in Chromium with a stand-in for
// Rust: each kind of question is asked twice. After Cancel no command that changes
// anything was sent. After OK the command was sent, so the button was the right one.
// A question that is closed without an answer is a no as well. A question that comes too
// late, after the user left the page, is not asked, and two clicks ask once.
// The page can change while a question is open: a yes for a setup that closed sends
// nothing, and the focus never ends on nothing.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";

// steps: a selector is clicked, a [selector, value] is filled in.
function scenario({ steps = [], trigger, answers: replies, change = {}, broken = false, hold, holdFrom = 1, silent, leave, says, during, panel }) {
  const service = (slug, name) => ({
    slug, name, category: "bandwidth", status: "active", website: `https://${slug}.example`, description: "", shortDescription: "",
    docker: { image: `example/${slug}:1`, env: [], volumes: [], ports: [] }, requirements: {}, manualOnly: false,
  });
  const noCap = { enabled: false, capBytes: 0, thresholdPct: 90, resetDay: 0, usedBytes: 0, periodStart: "", cappedAt: "", capReason: "" };
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead", sessionConsent: { honeygain: { textVersion: "1", acceptedAt: "2026-12-01T10:00:00Z" } } },
    runtime: { available: true, kind: "docker", reason: "running", nativeAvailable: false, nativeServices: null, message: "" },
    services: [service("honeygain", "Honeygain"), service("earnapp", "EarnApp"),
      { ...service("sia-hostd", "Sia"), docker: { image: "example/sia:1", env: [{ key: "SEED", required: true, seedFile: { path: "/wallet/seed" } }], volumes: [], ports: [] } }],
    deployments: [{ slug: "honeygain", containerId: "honeygain0123", name: "cashpilot-honeygain", image: "example/honeygain:1", status: "running", runtime: "docker", cpuPercent: 0, memoryMb: 0, instances: 1 }],
    earnings: [], notifications: [], guides: [], currencies: ["USD"], outdatedServices: [], workerTargets: [], ...change.state,
  };
  const answers = {
    GetAppState: () => structuredClone(state),
    HostCheck: () => ({ facts: {}, runtime: state.runtime, runtimeNotice: null, steps: null, setupFinished: false }),
    ContainerCLI: () => change.cli ?? "docker",
    PlanServiceRemoval: (slug) => {
      if (change.noPlan) throw Error("the runtime does not answer");
      return { slug, name: `cashpilot-${slug}`, catalogKnown: true, routed: false, fingerprint: "fp", binds: null, leftWhenKept: ["honeygain-data"], leftWhenDeleted: [],
        volumes: [{ target: "/data", source: "honeygain-data", volume: true, critical: true, holds: "the node identity" }] };
    },
    RemoveFleetDevice: () => answers.GetFleetState(),
    RemoveServiceReport: () => ({ volumesPresent: [], checked: true, cli: "docker", engine: "" }),
    EnableIsolation: () => ({ moved: [], failed: {}, status: { mode: "on", state: "applied" } }),
    GetSettingsState: () => ({ environment: [], collectors: [] }),
    UnfinishedRestores: () => [{ slug: "storj", service: "Storj", volumes: [], startedAt: "2026-12-01T10:00:00Z" }],
    ChooseRestoreFile: () => ({ token: "t", file: "a.backup", slug: "storj", service: "Storj", bytes: 1, sha256: "", known: true, madeOn: "", container: "storj", creates: [], ok: true, why: "", runsOn: [], needsName: false }),
    RestoreStateBackup: () => ({}),
    GetActivity: () => ({ enabled: true, days: 1, rawHours: 48, lastWindow: 0, round: null, networks: { present: true }, networksEnabled: true, containers: [], alerts: [] }),
    ListCustomServices: () => [{ slug: "custom-box", name: "Box", image: "box:1", env: [], volume: "box-data" }],
    GetCredentials: () => ({ values: {}, savedSecrets: {} }),
    DeployAdminStep: () => ({ needed: false }),
    DeployService: (slug) => ({ slug, image: "example/honeygain:1", status: "running", instances: 1 }),
    DeployServiceLeavingRoute: (slug) => ({ slug, image: "example/honeygain:1", status: "running", instances: 1 }),
    DeployServiceWallet: (_slug, _values, _image, _instances, { mode }) => {
      const made = (mode === "import" && change.second) || (change.wallet ?? { newWallet: "made", error: "" });
      return { deployment: null, wallet: { created: made.created ?? true, migrated: false, address: "example-address", newWallet: made.newWallet }, error: made.error };
    },
    RevealWalletSeed: () => {
      if (change.wallet?.unread) throw "The words cannot be read.";
      return "one two three four";
    },
    // The worker asks once, until the deploy carries the yes to its question.
    DeployToWorker: (_, sentWith) => {
      const answered = { step_up_required: sentWith.confirmed, identity_in_use: sentWith.allowSharedIdentity, replace_existing: sentWith.replaceExisting, worker_changed: sentWith.workerIdentity === "box-b" }[change.workerAsks];
      return answered ? { ask: "", message: "", notes: [] } : { ask: change.workerAsks, message: "The worker asks.", expectedContainer: "", workerIdentity: "box-b" };
    },
    ListPayouts: () => [{ id: 7, platform: "honeygain", amount: 20, currency: "USD", fxRateUsd: 1, method: "PayPal", paidOn: "2026-12-01", createdAt: "" }],
    PreviewImport: () => ({ source: "compose", sourceName: "Compose", notImported: [], notices: [],
      rows: [{ slug: "earnapp", name: "EarnApp", app: "EarnApp", selected: true, offInSource: false, state: "ready", reason: "", fields: [], existing: { configured: false, deployed: false } }] }),
    ApplyImport: () => ({ saved: ["earnapp"], kept: {} }),
    GetFleetState: () => ({
      workers: 1, mobiles: 0, online: 1, services: 1, uiUrl: "", localApiUrl: "", apiKeySaved: false, apiListening: true, workerSnippet: "", mobileSnippet: "",
      reach: { open: false, thisPcOnly: true, listen: "127.0.0.1:8090" }, thisLine: null,
      devices: [{ id: 23, name: "garage", kind: "worker", endpoint: "", os: "linux", arch: "amd64", status: "online", services: ["honeygain"], lastSeen: "", createdAt: "" }],
      workerCommands: { 23: { reason: "", copies: [{ slug: "honeygain", status: "running", instance: 1, managed: true }] } },
    }),
    GetProxiesState: () => ({
      candidates: [], tunnelImage: "example/tunnel:1", tunnelImageError: "",
      proxies: [{ id: 1, name: "Rented", kind: "socks5", host: "proxy.example.net", port: 1080, exitNode: "", loginServer: "", rotating: false, secrets: {}, cap: noCap,
        lastExitIp: "", lastCountry: "", lastCheckedAt: "", lastTest: null, lastExitScore: null, copies: change.proxyCopies ?? [] }],
    }),
  };
  const sent = [];
  const asked = [];
  const held = [];
  const read = [];
  // What stands beside a locked part.
  const note = () => [...document.querySelectorAll('main p.compact-copy[role="status"]')].map((one) => one.textContent).filter(Boolean);
  const asking = [];
  let calls = 0;
  window.answers = new Proxy({}, { get: (_, name) => async (...args) => {
    // What only reads, or only chooses a file, changes nothing.
    if (!/^(Get|List|Plan|Preflight|Preview|Choose|HostCheck|ContainerCLI|SetupResume|UnfinishedRestores|BackgroundHelperStatus|SecureVMStatus|DeployAdminStep|VolumesOnComputer)/.test(name)) sent.push([name, ...args]);
    if (/^(ContainerCLI|PlanServiceRemoval)$/.test(name)) read.push(name);
    if ((name === hold && ++calls >= holdFrom) || name === says) await new Promise((done) => { held.push(done); });
    return answers[name]?.(...args) ?? null;
  } });
  window.events = {};
  window.onListen = (name, send) => { window.events[name] = send; };
  window.onQuestion = (text) => {
    asked.push(text);
    asking.push(...note());
    return { yes: true, no: false, close: null }[replies.shift()];
  };
  const q = (selector) => document.querySelector(selector);
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  // The page's clock runs ahead of the browser: a second of waiting can pass before the
  // browser has drawn once, and only then it tells of a closed dialog. A request to the
  // page's server takes real time, and the clock stands still for it. So this waits for
  // the state itself. It gives up after many requests, and the check fails.
  const moment = (i) => new Promise((done) => {
    const image = new Image();
    image.onload = image.onerror = done;
    image.src = `/moment-${i}`;
  });
  async function until(state) {
    for (let i = 0; i < 3000; i++) {
      if (state()) return;
      await moment(i);
    }
    throw Error(`still not so: ${state}`);
  }
  async function find(selector) {
    for (let i = 0; i < 100 && (!q(selector) || q(selector).disabled); i++) await wait(10);
    if (!q(selector)) throw Error(`no ${selector}: ${q("#toast-stack")?.textContent ?? ""} ${q("#app").textContent.replace(/\s+/g, " ").slice(-500)}`);
    return q(selector);
  }
  (async () => {
    for (const step of steps) {
      if (typeof step === "string") (await find(step)).click();
      else {
        const field = await find(step[0]);
        field.value = step[1];
        field.dispatchEvent(new Event("change", { bubbles: true }));
      }
    }
    // The steps before it can end in a command of their own.
    await find(trigger);
    sent.length = 0;
    let unshown;
    if (during) {
      // The question stays open while an event of Rust draws the page again.
      window.onQuestion = undefined;
      const opener = q(trigger);
      opener.focus();
      opener.click();
      await until(() => q("dialog[open]"));
      Object.assign(state, during.state);
      window.setupAsked = () => during.event === "setup:resume";
      if (during.event) window.events[during.event]();
      await wait(500);
      const gone = !opener.isConnected;
      const open = Boolean(q("dialog[open]"));
      q(`dialog [data-answer="${replies[0]}"]`).click();
      await until(() => !q("dialog"));
      const focus = document.activeElement === opener ? "the button" : document.activeElement.tagName;
      await wait(500);
      return { gone, open, focus, sent: sent.map(([name]) => name) };
    }
    if (panel) {
      const slot = () => q("[data-wallet-panel]");
      const drawn = () => slot()?.querySelector("[data-wallet-panel-view]")?.dataset.walletPanelView ?? null;
      q(trigger).click();
      await wait(500);
      const words = () => document.querySelectorAll(".seed-word").length;
      const seen = { panel: drawn(), text: slot()?.textContent ?? "", note: q("[data-deploy-notice]")?.textContent ?? "" };
      if (panel === "ask") return seen;
      // The minute that the words stay is two seconds here. Any other time is not.
      const later = window.setTimeout;
      window.setTimeout = (run, ms, ...rest) => later.call(window, run, ms === 60_000 ? 2000 : ms, ...rest);
      const see = (hidden) => {
        Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
        document.dispatchEvent(new Event("visibilitychange"));
      };
      const hide = () => see(true);
      (await find("[data-wallet-read]")).click();
      if (panel === "late") {
        // The window is hidden while the words are on their way, and back before they come.
        await until(() => held.length);
        hide();
        see(false);
        held.shift()();
        await wait(500);
        const after = [drawn(), words()];
        (await find("[data-wallet-read]")).click();
        await until(() => held.length);
        held.shift()();
        await until(words);
        return { after, again: words() };
      }
      await until(words);
      const before = words();
      if (panel === "next") {
        // Another deploy, with a wallet that the user has.
        (await find('[data-wallet-mode][value="import"]')).click();
        (await find("[data-wallet-phrase]")).value = "four words of mine";
        q(trigger).click();
        await until(() => sent.filter(([name]) => name === "DeployServiceWallet").length === 2);
        await wait(500);
        return { before, panel: drawn(), words: words(), note: q("[data-deploy-notice]")?.textContent ?? "" };
      }
      if (panel !== "left") {
        if (panel === "hidden") hide();
        else await wait(1000);
        const during = words();
        if (panel !== "hidden") await wait(1500);
        const after = [drawn(), words()];
        if (panel === "hidden") see(false);
        (await find("[data-wallet-read]")).click();
        await until(words);
        const again = words();
        (await find("[data-wallet-written]")).click();
        if (panel === "hidden") hide();
        else await wait(2500);
        return { first: before, during, after, again, checking: drawn(), looks: sent.filter(([name]) => name === "RevealWalletSeed").map(([, , typed]) => typed) };
      }
      (await find('[data-view="fleet"]')).click();
      await until(() => !slot());
      const away = words();
      for (const step of steps) (await find(step)).click();
      await until(slot);
      await wait(200);
      if (hold) {
        // The minute of the first look ends while the second one is under way.
        (await find("[data-wallet-read]")).click();
        await until(() => held.length);
        await wait(2500);
        held.shift()();
        await wait(500);
      }
      return { before, away, panel: drawn(), words: words() };
    }
    if (says) {
      // While it reads, while it asks and while it removes.
      const before = note();
      q(trigger).click();
      await until(() => held.length);
      await wait(100);
      const during = note();
      const commands = [...read].sort();
      for (const answer of held.splice(0)) answer();
      await until(() => held.length);
      await wait(100);
      const removing = note();
      for (const answer of held.splice(0)) answer();
      await wait(500);
      return { before, during, commands, asking, removing, read: read.length, sent: sent[0]?.[0] };
    }
    if (silent) {
      // Rust never answers in time. locked: before the 45 s are over, and after them.
      const state = () => [Boolean(q(trigger).closest("[inert]")), asked.length];
      const said = () => `${q("#app").textContent} ${q("#toast-stack")?.textContent ?? ""}`.includes("Unknown. Check again.");
      (await find(trigger)).click();
      await wait(43_000);
      const before = [...state(), said()];
      await wait(4_000);
      const after = [...state(), said()];
      const live = (q('#toast-stack[aria-live="polite"]')?.textContent ?? "").includes("Unknown. Check again.");
      if (trigger.includes("data-row-action") && !live) throw Error("the error is not in the live region");
      const page = q("#app").innerHTML;
      for (const answer of held.splice(0)) answer();
      await wait(500);
      const late = [asked.length, q("#app").innerHTML === page];
      const sentLate = sent.length;
      if (holdFrom > 1) return { before, after, late, sent: sentLate };
      // The next click asks, with an answer in time.
      q(trigger).click();
      await until(() => held.length);
      for (const answer of held) answer();
      await wait(500);
      return { before, after, late, sent: sentLate, again: asked.length };
    }
    if (hold) {
      // A redraw brings the button back ready while the first click still waits.
      const click = async () => {
        const button = q(trigger) ?? await find(trigger);
        button.disabled = false;
        button.click();
        await wait(50);
      };
      await click();
      for (const view of leave ?? []) (await find(`[data-view="${view}"]`)).click();
      if (!leave) await click();
      if (leave?.length === 2) await click();
      // Every answer comes, the oldest first.
      const answerAll = async () => {
        for (const answer of held.splice(0)) answer();
        await wait(500);
      };
      await answerAll();
      if (leave?.length !== 2) return { asked: asked.length, sent };
      // Back on the page: the row was locked until the old answer came. Now it is free.
      const locked = asked.length;
      await click();
      await answerAll();
      return { locked, asked: asked.length, sent };
    }
    if (broken) {
      const real = HTMLDialogElement.prototype.showModal;
      HTMLDialogElement.prototype.showModal = () => { throw Error("no dialog"); };
      (await find(trigger)).click();
      await wait(500);
      unshown = { sent: sent.length, left: document.querySelectorAll("dialog").length };
      HTMLDialogElement.prototype.showModal = real;
    }
    (await find(trigger)).click();
    await until(() => replies.length === 0);
    await until(() => !q("dialog"));
    await wait(500);
    return { asked, sent, left: document.querySelectorAll("dialog").length, still: Boolean(q(trigger)), unshown };
  })().then(
    (result) => { q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); },
  );
}

const wizard = ['[data-view="catalog"]', '[data-service="honeygain"]'];
const deploy = '[data-wizard-action="deploy"]';
const route = { proxies: [{ id: 1, name: "Rented" }], refusals: null, recorded: { honeygain: 1 }, running: null, proxiedOnly: false };
const cases = {
  "remove a service": { trigger: '[data-row-action="remove"][data-slug="honeygain"]', then: ["no"], sends: "RemoveServiceReport" },
  "remove a service nobody can describe": { change: { noPlan: true }, trigger: '[data-row-action="remove"][data-slug="honeygain"]', sends: "RemoveServiceReport" },
  "redeploy a changed service": { change: { state: { drift: { honeygain: ["NET_RAW"] } } }, trigger: '[data-drift-action="redeploy"]', sends: "DeployService" },
  "turn on isolation": { change: { state: { isolation: { mode: "on", state: "applied", outside: ["honeygain"] } } }, trigger: "[data-isolation-action]", sends: "EnableIsolation" },
  "delete the activity data": { steps: ['[data-view=\"activity\"]'], trigger: "#activity-delete", sends: "DeleteActivityData" },
  "withdraw a consent": { steps: ['[data-view=\"settings\"]'], trigger: '[data-session-consent-card] [data-session-revoke="honeygain"]', sends: "RevokeSessionRisk" },
  "discard a restore": { steps: ['[data-view=\"settings\"]'], trigger: "[data-restore-discard]", sends: "DiscardPartialRestore" },
  "restore a backup": { steps: ['[data-view="settings"]', "#restore-choose", ['.restore-form [name="passphrase"]', "example words"]], trigger: '.restore-form [type="submit"]', sends: "RestoreStateBackup" },
  "delete a proxy": { steps: ['[data-view=\"fleet\"]'], trigger: '[data-proxy-delete="1"]', sends: "DeleteProxy" },
  "remove a copy behind a proxy": { steps: ['[data-view=\"fleet\"]'], trigger: '[data-proxy-copy-remove="1"]', sends: "RemoveProxiedCopy",
    change: { proxyCopies: [{ slug: "earnapp", name: "EarnApp", status: "running", tunnelStatus: "running", exitIp: "", exitCountry: "", exitScore: null, stoppedByCap: false, tripped: false, reduced: [] }] } },
  "remove a copy on a worker": { steps: ['[data-view=\"fleet\"]'], trigger: '[data-worker-copy="remove"]', sends: "CommandWorkerCopy" },
  "remove a worker": { steps: ['[data-view=\"fleet\"]'], trigger: '[data-remove-device="23"]', sends: "RemoveFleetDevice" },
  "delete a custom service": { steps: ['[data-view=\"catalog\"]'], trigger: '[data-custom-delete="custom-box"]', sends: "DeleteCustomService" },
  "remove a payout": { steps: wizard, trigger: '[data-remove-payout="7"]', sends: "RemovePayout" },
  "replace the copy on this computer": { steps: wizard, trigger: deploy, sends: "DeployService" },
  "leave a proxy": { steps: [...wizard, ["[data-wizard-route]", ""]], change: { state: { route, deployments: [] } }, trigger: deploy, sends: "DeployServiceLeavingRoute" },
  "deploy an imported service": { steps: ['[data-view="settings"]', '[data-view="import"]', ["#import-paste", "A=1"], "#import-preview-btn", "#import-apply-btn"], trigger: '[data-import-deploy="earnapp"]', sends: "DeployService" },
};
await checkPages("question DOM", cases, async (name, { then = [], sends, ...page }) => {
  const no = await openPage(scenario, { ...page, answers: ["no"] });
  const yes = await openPage(scenario, { ...page, answers: ["yes", ...then] });
  assert.deepEqual({ asked: no.asked?.length, sent: no.sent, left: no.left, error: no.error }, { asked: 1, sent: [], left: 0, error: undefined }, `Cancel: ${JSON.stringify(no)}`);
  assert.equal(yes.asked?.length, 1 + then.length, `OK: ${JSON.stringify(yes)}`);
  assert.equal(yes.sent[0]?.[0], sends, `OK: ${JSON.stringify(yes)}`);
  // Nobody could list the containers, so the question must be true for one and for several.
  if (page.change?.noPlan) assert.match(yes.asked[0], /deletes every container it has on this computer and keeps any data/);
});

// A service that keeps an identity has a second question: may its data go too?
const removal = { trigger: cases["remove a service"].trigger };
await checkPages("question DOM, the saved data", { no: false, yes: true }, async (second, deletes) => {
  const { sent } = await openPage(scenario, { ...removal, answers: ["yes", second] });
  assert.deepEqual(sent[0], ["RemoveServiceReport", "honeygain", deletes, deletes, "fp", ["honeygain-data"], true]);
});

await checkPages("question DOM, without an answer", { closed: [] }, async (_, wanted) => {
  const { asked, sent, left } = await openPage(scenario, { ...removal, answers: ["close"] });
  assert.deepEqual({ asked: asked.length, sent, left }, { asked: 1, sent: wanted, left: 0 });
});

// A question that the browser cannot show is a no. It leaves nothing behind, and the
// next question is asked.
await checkPages("question DOM, a dialog that does not open", { "the next one works": ["yes", "no"] }, async (_, answers) => {
  const { asked, sent, left, unshown, error } = await openPage(scenario, { ...removal, broken: true, answers });
  assert.deepEqual({ unshown, asked: asked?.length, sent: sent?.[0]?.[0], left, error }, { unshown: { sent: 0, left: 0 }, asked: 2, sent: "RemoveServiceReport", left: 0, error: undefined });
});

// A worker asks after the first deploy: only a yes sends the deploy again, with that yes.
const workerAsks = {
  step_up_required: { confirmed: true }, identity_in_use: { allowSharedIdentity: true },
  replace_existing: { replaceExisting: true }, worker_changed: { workerIdentity: "box-b", confirmed: false },
};
await checkPages("question DOM, deploy to a worker", workerAsks, async (ask, carries) => {
  const page = { steps: [...wizard, ["[data-wizard-where]", "23"]], trigger: deploy,
    change: { workerAsks: ask, state: { deployments: [], workerTargets: [{ id: 23, name: "garage", online: true, reason: "", services: [] }] } } };
  for (const answer of ["no", "yes"]) {
    const { asked, sent, left, error } = await openPage(scenario, { ...page, answers: [answer] });
    const calls = sent?.filter(([name]) => name === "DeployToWorker");
    assert.deepEqual({ asked: asked?.length, calls: calls?.length, others: sent?.length - calls?.length, left, error },
      { asked: 1, calls: answer === "yes" ? 2 : 1, others: 0, left: 0, error: undefined }, `${answer}: ${JSON.stringify(sent)}`);
    if (answer === "yes") assert.deepEqual({ ...calls[1][2], ...carries }, calls[1][2]);
  }
});

// The words of a new wallet are read when the user asks for them: only a yes takes them off the screen.
await checkPages("question DOM, the words of a new wallet", { no: true, yes: false }, async (answer, still) => {
  const result = await openPage(scenario, { steps: ['[data-view="catalog"]', '[data-service="sia-hostd"]', deploy, "[data-wallet-read]", "[data-wallet-written]", "[data-wallet-back]"], trigger: "[data-wallet-dismiss]", answers: [answer] });
  assert.deepEqual({ ...result, asked: result.asked?.length }, { asked: 1, sent: answer === "yes" ? [["WalletWordsWritten", "sia-hostd"]] : [], left: 0, still });
});

// They go from the screen by themselves, and no name is asked to show them again. While three of
// them are asked back the check stays.
await checkPages("question DOM, the words of a new wallet", { "that are left on the screen": 0, "in a window that is hidden": 1 }, async (_, hidden) => {
  const page = { steps: ['[data-view="catalog"]', '[data-service="sia-hostd"]'], trigger: deploy, panel: hidden ? "hidden" : "timer" };
  const { first, during, after, again, checking, looks, error } = await openPage(scenario, page);
  assert.deepEqual({ first, during, after, again, checking, looks, error },
    { first: 4, during: hidden ? 0 : 4, after: ["ask", 0], again: 4, checking: "check", looks: ["", ""], error: undefined });
});

// The answer to a look comes after the window was hidden: nothing is drawn, also when the window is
// back by then. The next look works. The minute of an earlier look ends no later one.
await checkPages("question DOM, the words of a new wallet", { "that come after the window was hidden": 0 }, async () => {
  const page = { steps: ['[data-view="catalog"]', '[data-service="sia-hostd"]'], trigger: deploy, hold: "RevealWalletSeed" };
  assert.deepEqual(await openPage(scenario, { ...page, panel: "late" }), { after: ["ask", 0], again: 4 });
  assert.deepEqual(await openPage(scenario, { ...page, holdFrom: 2, panel: "left" }), { before: 4, away: 0, panel: "show", words: 4 });
});

// After a deploy with another wallet, whose words the user has, nothing asks for those of the one
// before. A deploy that kept the wallet leaves the step as it is.
const nextWallets = {
  "another one": [{ newWallet: "no", error: "" }, null],
  "another one, and the deploy failed": [{ newWallet: "no", error: "The record failed." }, null],
  "the same one": [{ created: false, newWallet: "no", error: "" }, "show"],
};
await checkPages("question DOM, the step of a new wallet, then", nextWallets, async (_, [second, still]) => {
  const page = { steps: ['[data-view="catalog"]', '[data-service="sia-hostd"]'], trigger: deploy, change: { second } };
  const { before, panel, words, note, error } = await openPage(scenario, { ...page, panel: "next" });
  assert.deepEqual({ before, panel, words, failed: note?.includes(second.error || "?"), error },
    { before: 4, panel: still, words: still ? 4 : 0, failed: Boolean(second.error), error: undefined });
});

// A deploy that made a wallet asks to write its words down, also when it failed, and it asks
// again after the user left the page. One that kept a wallet never asks.
const newWallets = {
  made: [{ newWallet: "made", error: "" }, true],
  "made, and the deploy failed": [{ newWallet: "made", error: "The second copy failed." }, true],
  "perhaps made": [{ newWallet: "unknown", error: "Docker went away." }, true],
  kept: [{ newWallet: "no", error: "" }, false],
};
await checkPages("question DOM, the step of a new wallet", newWallets, async (_, [wallet, asks]) => {
  const page = { steps: ['[data-view="catalog"]', '[data-service="sia-hostd"]'], trigger: deploy, change: { wallet } };
  const { panel, note, error } = await openPage(scenario, { ...page, panel: "ask" });
  assert.deepEqual({ panel, failed: note?.includes(wallet.error || "?"), error }, { panel: asks ? "ask" : null, failed: Boolean(wallet.error), error: undefined });
  if (!asks) return;
  const left = await openPage(scenario, { ...page, panel: "left" });
  assert.deepEqual({ before: left.before, away: left.away, panel: left.panel, words: left.words }, { before: 4, away: 0, panel: "ask", words: 0 });
});
await checkPages("question DOM, the words of a new wallet", { "that cannot be read": 0 }, async () => {
  const page = { steps: ['[data-view="catalog"]', '[data-service="sia-hostd"]', deploy], trigger: "[data-wallet-read]", change: { wallet: { newWallet: "made", error: "", unread: true } } };
  const { panel, text } = await openPage(scenario, { ...page, panel: "ask" });
  assert.equal(panel, "ask");
  assert.ok(text.includes("The words cannot be read."), text);
});

// The answers a question about a removal waits for come late.
const waits = {
  "a service": [{ ...removal, hold: "PlanServiceRemoval" }, "fleet", "dashboard"],
  "a service nobody can describe": [{ ...removal, hold: "PlanServiceRemoval", change: { noPlan: true } }, "fleet", "dashboard"],
  "a copy behind a proxy": [{ ...cases["remove a copy behind a proxy"], hold: "ContainerCLI" }, "dashboard", "fleet"],
};
await checkPages("question DOM, a late answer", waits, async (_, [page, away, back]) => {
  const run = (options) => openPage(scenario, { ...page, answers: ["no", "no"], ...options });
  assert.deepEqual(await run({}), { asked: 1, sent: [] }, "two clicks");
  assert.deepEqual(await run({ leave: [away] }), { asked: 0, sent: [] }, "after the user left");
  assert.deepEqual(await run({ leave: [away, back] }), { locked: 0, asked: 1, sent: [] }, "after the user came back, only a click after the old answer asks");
});

// The row is locked while its read runs, so the read ends after 45 s: no question, a line
// that says so, and a free row. The answer that comes later changes nothing.
const tool = { hold: "ContainerCLI" };
const copy = waits["a copy behind a proxy"][0];
await checkPages("question DOM, no answer in time", {
  "a service": waits["a service"][0],
  "a service, its container tool": { ...waits["a service"][0], ...tool },
  "a copy behind a proxy": copy,
  "a deploy from Import, its login": { ...cases["deploy an imported service"], hold: "GetCredentials" },
  "a deploy from Import, its check": { ...cases["deploy an imported service"], hold: "PreflightService" },
}, async (_, page) => {
  assert.deepEqual(await openPage(scenario, { ...page, answers: ["no"], silent: true }),
    { before: [true, 0, false], after: [false, 0, true], late: [0, true], sent: 0, again: 1 });
});
// Meanwhile the page says that it reads. What a removal needs is asked at once, so the row
// is locked for the slower answer, and nothing is asked after it.
await checkPages("question DOM, while it reads", {
  "a service": [waits["a service"][0], 2, "RemoveServiceReport"],
  "a service, its container tool": [{ ...waits["a service"][0], ...tool }, 2, "RemoveServiceReport"],
  "a copy behind a proxy": [copy, 1, "RemoveProxiedCopy"],
}, async (_, [page, reads, says]) => {
  assert.deepEqual(await openPage(scenario, { ...page, answers: ["yes", "no"], says }),
    { before: [], during: ["Checking…"], commands: ["ContainerCLI", "PlanServiceRemoval"].slice(0, reads), asking: [], removing: ["Removing…"], read: reads, sent: says });
});
// After the removal only the words of the message wait for the container tool.
await checkPages("question DOM, no answer in time", { "after a copy is removed": copy }, async (_, page) => {
  assert.deepEqual(await openPage(scenario, { ...page, change: { ...page.change, cli: "" }, holdFrom: 2, answers: ["yes"], silent: true }),
    { before: [true, 1, false], after: [false, 1, false], late: [1, true], sent: 1 });
});

// The button that asked can be gone when the question closes: then the page's heading has
// the focus. A button that is still there gets it back from the browser.
const drift = cases["redeploy a changed service"];
await checkPages("question DOM, the focus after it", {
  "the page stays": [{}, { gone: false, focus: "the button" }],
  "the page is drawn again": [{ event: "deployment:changed", state: { deployments: [], drift: {} } }, { gone: true, focus: "H1" }],
}, async (_, [during, wanted]) => {
  assert.deepEqual(await openPage(scenario, { ...drift, answers: ["no"], during }), { ...wanted, open: true, sent: [] });
});

// The setup closes while a deploy asks, and with it go the secrets that were typed: the yes
// deploys nothing. While the setup stays open the same yes deploys.
const setups = {
  "leave a proxy": [cases["leave a proxy"], ["DeployServiceLeavingRoute"]],
  "replace the copy on this computer": [cases["replace the copy on this computer"], ["DeployService"]],
  "deploy to a worker": [{ steps: [...wizard, ["[data-wizard-where]", "23"]], trigger: deploy,
    change: { workerAsks: "step_up_required", state: { deployments: [], workerTargets: [{ id: 23, name: "garage", online: true, reason: "", services: [] }] } } }, ["DeployToWorker", "DeployToWorker"]],
};
await checkPages("question DOM, a setup that closes meanwhile", setups, async (name, [page, sends]) => {
  const run = (during) => openPage(scenario, { ...page, answers: ["yes"], during });
  const { gone, sent } = await run({ event: "setup:resume" });
  // The worker was called once already: that call brought the question.
  assert.deepEqual({ gone, sent }, { gone: true, sent: name === "deploy to a worker" ? ["DeployToWorker"] : [] });
  assert.deepEqual((await run({})).sent, sends);
});
