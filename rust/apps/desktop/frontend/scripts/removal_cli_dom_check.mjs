// Run it with: node scripts/run_dom_checks.mjs removal_cli
//
// Run the real app in Chromium with a stand-in for Rust, click Remove on the
// dashboard and in Fleet, and read the texts the user sees. They must give the
// commands of the runtime the backend named (ContainerCLI), asked again after the
// removal when it did not say before: a runtime that was not answering at the
// question can answer by the time the banner is drawn.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";


function removalScenario(scenario) {
  const [where, cliAnswers] = scenario.split(":");
  const answersLeft = cliAnswers.split(",").map((a) => (a === "unknown" ? "" : a));
  const service = (slug, name) => ({
    name, slug, category: "bandwidth", status: "active", website: "", supportUrl: "", description: "", shortDescription: "",
    referral: { signupUrl: "", code: "", program: false },
    docker: { image: `example/${slug}:1.0`, imageByArch: null, platforms: ["linux/amd64"], ports: null, volumes: null, criticalVolumes: null,
      command: "", networkMode: "", capAdd: null, devices: null, healthSignals: null, advertisedAddressEnv: "", privileged: false,
      stopTimeout: 0, setup: "", notes: "", env: [] },
    requirements: { residentialIp: true, vpsIp: false, devicesPerAccount: 1, devicesPerIp: 1, containerProhibited: false, minBandwidth: "", gpu: false, minStorage: "", note: "", noteColumn: "" },
    payment: { methods: [], cryptoToken: "", minimumPayout: "", currency: "USD", frequency: "" },
    earnings: { monthlyLow: 0, monthlyHigh: 0, currency: "USD", per: "device", notes: "" },
    cashout: { method: "", dashboardUrl: "", minAmount: 0, currency: "USD", notes: "" },
    platforms: ["linux", "macos", "windows"],
    collector: { type: "none", notes: "", credentialHint: "", perNodeEarnings: false },
    payout: { model: "account", chain: "", addressEnv: "", addressSource: "", notes: "" },
    disclosure: { sells: "", thirdPartyTraffic: "", dataCollected: "", ispRisk: "", accountRules: "" },
    deviceLink: null, resurrectionChecked: "", manualOnly: false,
  });
  const runtime = { available: true, nativeAvailable: false, nativeServices: null, kind: "docker", reason: "", message: "", version: "1", context: "default", tools: {} };
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD", runtimeProvider: "docker", mode: "lead" },
    runtime, services: [service("honeygain", "Honeygain"), service("urnetwork", "URnetwork")],
    // Honeygain runs here; URnetwork only as its copy through proxy 1, so Fleet
    // removes all there is of it.
    deployments: [{ slug: "honeygain", containerId: "honeygain0123", name: "cashpilot-honeygain", image: "example/honeygain:1.0",
      status: "running", runtime: "docker", cpuPercent: 0, memoryMb: 0, customImage: "", instances: 1 }],
    earnings: [], notifications: [], guides: [], currencies: ["USD"], outdatedServices: [],
  };
  const noCap = { enabled: false, capBytes: 0, thresholdPct: 90, resetDay: 0, usedBytes: 0, periodStart: "", cappedAt: "", capReason: "" };
  const proxiesState = {
    proxies: [{ id: 1, name: "Rented SOCKS5", kind: "socks5", host: "proxy.example.net", port: 1080, exitNode: "", loginServer: "", rotating: false,
      secrets: { username: false, password: false, auth_key: false }, cap: noCap, lastExitIp: "", lastCountry: "", lastCheckedAt: "",
      lastTest: null, lastExitScore: null,
      copies: [{ slug: "urnetwork", name: "URnetwork", status: "running", tunnelStatus: "running", exitIp: "", exitCountry: "", exitScore: null, stoppedByCap: false, tripped: false, reduced: [] }] }],
    candidates: [], tunnelImage: "example/tunnel:1.0", tunnelImageError: "",
  };
  const asked = [];
  const cliCalls = [];
  window.onQuestion = (text) => { asked.push(String(text)); return asked.length === 1; };
  const answers = {
    GetAppState: () => structuredClone(state),
    GetLanguageState: () => ({ preference: "", active: "en", system: "en", languages: [{ code: "en", name: "English" }] }),
    UnfinishedRestores: () => [],
    HostCheck: () => ({ facts: {}, runtime: structuredClone(runtime), runtimeNotice: null, steps: null, setupFinished: false }),
    GetProxiesState: () => structuredClone(proxiesState),
    GetFleetState: () => ({ workers: 0, mobiles: 0, online: 0, services: 0, devices: [], uiUrl: "", localApiUrl: "", reach: { open: false, hubOff: false, thisPcOnly: true, notListening: false, listen: "127.0.0.1:8090", restartPending: false }, apiKeySaved: false, apiListening: false, workerSnippet: "", mobileSnippet: "", workerCommands: null, thisLine: null }),
    ContainerCLI: (slug) => { cliCalls.push(slug); return answersLeft.length > 1 ? answersLeft.shift() : answersLeft[0]; },
    PlanServiceRemoval: (slug) => ({ slug, name: `cashpilot-${slug}`, catalogKnown: true, routed: false, fingerprint: "fp",
      volumes: [{ target: "/data", source: `${slug}-data`, volume: true, critical: false, holds: "" }], binds: null,
      leftWhenKept: [`${slug}-data`], leftWhenDeleted: [] }),
    RemoveServiceReport: (_slug, _deleteData, _allowCritical, _confirmed, names, hasPlan) => {
      const cli = answersLeft.length > 1 ? answersLeft.shift() : answersLeft[0];
      return {
        volumesPresent: hasPlan ? names : [],
        checked: Boolean(hasPlan),
        cli,
        engine: cli === "podman" ? "unix:///run/podman/podman.sock" : "default (unix:///var/run/docker.sock)",
      };
    },
    VolumesOnComputer: (_slug, names) => names,
  };
  window.answers = new Proxy({}, { get: (_app, name) => async (...args) => (answers[name] ? answers[name](...args) : null) });

  const q = (selector) => document.querySelector(selector);
  async function until(predicate, label, tries = 300) {
    for (let i = 0; i < tries; i++) {
      const value = predicate();
      if (value) return value;
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    throw Error("Waiting for " + label);
  }

  async function exercise() {
    if (where === "dashboard") {
      const button = await until(() => q('[data-row-action="remove"][data-slug="honeygain"]'), "the Remove button");
      button.click();
      const banner = await until(() => (q("#service-output")?.textContent || "").includes("removed") && q("#service-output").textContent, "the banner");
      return { asked: asked.length, banner, cliCalls: cliCalls.length };
    }
    (await until(() => q('[data-view="fleet"]'), "the Fleet tab")).click();
    const button = await until(() => q('[data-proxy-copy-remove="1"][data-slug="urnetwork"]'), "the copy's Remove button");
    button.click();
    const toast = await until(() => [...document.querySelectorAll(".notification-item")].map((n) => n.textContent).find((text) => text.includes("removed")), "the toast");
    return { asked: asked.length, question: asked[0], banner: toast, cliCalls: cliCalls.length };
  }

  exercise().then(
    (result) => { q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error), page: (q("#app")?.textContent || "").replace(/\s+/g, " ").slice(0, 600) }); },
  );
}

const hint = "If this computer runs Podman, type podman instead of docker.";
// Each check: what the texts must contain and must not.
const expected = {
  // The runtime answered podman before the question.
  "dashboard:podman": { has: ["podman volume rm honeygain-data"], not: ["docker", hint] },
  // It did not answer before, and answered podman after the removal.
  "dashboard:unknown,podman": { has: ["podman volume rm honeygain-data"], not: ["docker", hint] },
  // It never answered: docker, and the hint.
  "dashboard:unknown": { has: ["docker volume rm honeygain-data", hint], not: ["podman volume"] },
  "fleet:podman": { has: ["podman volume ls"], not: ["docker", hint], question: { has: ["podman volume ls"], not: ["docker"] } },
  "fleet:unknown,podman": { has: ["podman volume ls"], not: ["docker", hint], question: { has: ["docker volume ls", hint], not: [] } },
  "fleet:unknown": { has: ["docker volume ls", hint], not: ["podman volume"], question: { has: ["docker volume ls", hint], not: [] } },
};

await checkPages("removal CLI DOM", expected, async (scenario, want) => {
  const got = await openPage(removalScenario, scenario);
  assert.equal(got.error, undefined, got.error);
  for (const text of want.has) assert.ok(got.banner.includes(text), `the banner lacks ${JSON.stringify(text)}: ${got.banner}`);
  for (const text of want.not) assert.ok(!got.banner.includes(text), `the banner has ${JSON.stringify(text)}: ${got.banner}`);
  if (want.question) {
    for (const text of want.question.has) assert.ok(got.question.includes(text), `the question lacks ${JSON.stringify(text)}: ${got.question}`);
    for (const text of want.question.not) assert.ok(!got.question.includes(text), `the question has ${JSON.stringify(text)}: ${got.question}`);
  }
});
