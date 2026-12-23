// Run it with: node scripts/run_dom_checks.mjs question
//
// THE RULE: only a click on OK is a yes. The real app in Chromium with a stand-in for
// Rust: each kind of question is asked twice. After Cancel no command that changes
// anything was sent. After OK the command was sent, so the button was the right one.
// A question that is closed without an answer is a no as well.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";

// steps: a selector is clicked, a [selector, value] is filled in.
function scenario({ steps = [], trigger, answers: replies, change = {} }) {
  const service = (slug, name) => ({
    slug, name, category: "bandwidth", status: "active", website: `https://${slug}.example`, description: "", shortDescription: "",
    docker: { image: `example/${slug}:1`, env: [], volumes: [], ports: [] }, requirements: {}, manualOnly: false,
  });
  const noCap = { enabled: false, capBytes: 0, thresholdPct: 90, resetDay: 0, usedBytes: 0, periodStart: "", cappedAt: "", capReason: "" };
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead", sessionConsent: { honeygain: { textVersion: "1", acceptedAt: "2026-12-01T10:00:00Z" } } },
    runtime: { available: true, kind: "docker", reason: "running", nativeAvailable: false, nativeServices: null, message: "" },
    services: [service("honeygain", "Honeygain"), service("earnapp", "EarnApp")],
    deployments: [{ slug: "honeygain", containerId: "honeygain0123", name: "cashpilot-honeygain", image: "example/honeygain:1", status: "running", runtime: "docker", cpuPercent: 0, memoryMb: 0, instances: 1 }],
    earnings: [], notifications: [], guides: [], currencies: ["USD"], outdatedServices: [], workerTargets: [], ...change.state,
  };
  const answers = {
    GetAppState: () => structuredClone(state),
    HostCheck: () => ({ facts: {}, runtime: state.runtime, runtimeNotice: null, steps: null, setupFinished: false }),
    ContainerCLI: () => "docker",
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
  window.answers = new Proxy({}, { get: (_, name) => async (...args) => {
    // What only reads, or only chooses a file, changes nothing.
    if (!/^(Get|List|Plan|Preflight|Preview|Choose|HostCheck|ContainerCLI|SetupResume|UnfinishedRestores|BackgroundHelperStatus|SecureVMStatus|DeployAdminStep|VolumesOnComputer)/.test(name)) sent.push([name, ...args]);
    return answers[name]?.(...args) ?? null;
  } });
  window.onQuestion = (text) => {
    asked.push(text);
    return { yes: true, no: false, close: null }[replies.shift()];
  };
  const q = (selector) => document.querySelector(selector);
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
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
    sent.length = 0;
    (await find(trigger)).click();
    for (let i = 0; i < 100 && replies.length; i++) await wait(10);
    await wait(500);
    return { asked, sent, left: document.querySelectorAll("dialog").length };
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
