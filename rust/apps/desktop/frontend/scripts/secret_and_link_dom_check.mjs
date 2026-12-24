// Run it with: node scripts/run_dom_checks.mjs secret_and_link
//
// THE RULE: a click on Copy asks Rust for a name, and the page says how long the key stays
// in the clipboard. Remove sends the name that clears a key. A link that is refused, by the
// page or by Rust, always says so. The settings rows have the names Rust gives them.
// Settings runs with every command ready and with the commands this version has: a card
// whose command is missing says so in its place, and only a real error is a message.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { bundle, checkPages, openPage } from "./app_page.mjs";

function scenario({ view, clicks = [], link, fails = {}, answer = "copied" }) {
  const row = (key, extra) => ({ key, label: key, value: "", source: "config", secret: false, readOnly: false, help: "", ...extra });
  const settings = { collectors: [], environment: [
    row("hostnamePrefix", { value: "attic" }),
    row("fleetApiKey", { secret: true, readOnly: true, saved: true }),
    row("upstreamKey", { secret: true }),
    row("earnfmSupabaseAnonKey", { secret: true, saved: true }),
    row("repocketFirebaseKey", { secret: true, saved: false }),
  ] };
  const snippet = "CASHPILOT_API_KEY=••••";
  const answers = {
    GetAppState: () => ({
      config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead", sessionConsent: {} },
      runtime: { available: true, kind: "docker", reason: "running", nativeAvailable: false, nativeServices: null, message: "" },
      services: [], deployments: [], earnings: [], notifications: [], guides: [], currencies: ["USD"], outdatedServices: [], workerTargets: [],
    }),
    GetSettingsState: () => structuredClone(settings),
    SaveSettings: () => structuredClone(settings),
    GetFleetState: () => ({ workers: 0, mobiles: 0, online: 0, services: 0, devices: [], apiKeySaved: true, apiListening: true, uiUrl: "http://192.168.1.10:8085",
      localApiUrl: "http://127.0.0.1:8085", reach: { open: true, listen: "0.0.0.0" }, workerSnippet: snippet, mobileSnippet: snippet }),
    CopySecret: () => answer,
  };
  const sent = [];
  const call = (name, args) => {
    if (["CopySecret", "SaveSettings", "OpenLink", "OpenMyServer"].includes(name)) sent.push([name, ...args]);
    if (fails[name]) throw Error(fails[name]);
  };
  window.answers = new Proxy({}, { get: (_, name) => async (...args) => { call(name, args); return answers[name]?.(...args) ?? null; } });
  window.onOpen = (url) => call("OpenLink", [url]);
  const q = (selector) => document.querySelector(selector);
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  async function find(selector) {
    for (let i = 0; i < 500 && !q(selector); i++) await wait(10);
    if (!q(selector)) throw Error(`no ${selector}: ${q("#app").textContent.replace(/\s+/g, " ").slice(0, 300)}`);
    return q(selector);
  }
  (async () => {
    (await find(`[data-view="${view}"]`)).click();
    if (link !== undefined) {
      const button = document.createElement("button");
      Object.assign(button.dataset, link);
      (await find("main")).append(button);
      button.click();
    }
    let button;
    for (const selector of clicks) (button = await find(selector)).click();
    for (let i = 0; i < 200 && !q("#toast-stack > *") && !sent.length; i++) await wait(10);
    await wait(300);
    return { sent, label: button?.textContent, toasts: [...document.querySelectorAll("#toast-stack small")].map((toast) => toast.textContent),
      unknown: q('[data-setting="upstreamKey"]')?.placeholder ?? null, saved: q("#save-settings-note")?.textContent.trim() ?? null,
      missing: Object.fromEntries(["#mode-card-slot", "#restore-card"].map((card) => [card, q(card)?.querySelector("[data-not-ready]")?.textContent ?? null])) };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); });
}

const COPIED = "The key is in the clipboard. CashPilotClub tries to empty the clipboard after 2 minutes, so paste it before then.";
const LATER = "This link is not available in this version yet, so it was not opened.";
const UNREADABLE = "Could not be read. A key may be saved.";
const guide = "https://github.com/GeiserX/CashPilot/blob/main/docs/backup.md#restore-a-backup-from-the-command-line";
const foot = (n) => `.page-foot button:nth-of-type(${n})`;
const opens = (url, label) => ({ sent: [["OpenLink", url]], label, toasts: [], unknown: UNREADABLE });
const cases = {
  "Source code": [{ view: "settings", clicks: [foot(1)] }, opens("https://github.com/GeiserX/CashPilot", "Source")],
  "Report a problem": [{ view: "settings", clicks: [foot(2)] }, opens("https://github.com/GeiserX/CashPilot/issues", "Report a problem")],
  "Sponsor": [{ view: "settings", clicks: [foot(3)] }, opens("https://github.com/sponsors/GeiserX", "Sponsor")],
  "the backup guide": [{ view: "settings", clicks: ["#restore-card [data-url]"] }, opens(guide, "Open the backup guide")],
  "copy the fleet key": [{ view: "settings", clicks: ["[data-secret-copy]"] },
    { sent: [["CopySecret", "fleet-key"]], label: "Copied", toasts: [COPIED], unknown: UNREADABLE }],
  "copy the worker lines": [{ view: "fleet", clicks: ['[data-fleet-copy="worker"]'] },
    { sent: [["CopySecret", "fleet-worker-snippet"]], label: "Copied", toasts: [COPIED], unknown: null }],
  "copy the mobile lines, without a mark": [{ view: "fleet", clicks: ['[data-fleet-copy="mobile"]'], answer: "copied-not-marked" },
    { sent: [["CopySecret", "fleet-mobile-snippet"]], label: "Copied",
      toasts: [`${COPIED} This system could not mark the key as secret: a clipboard history can keep it for longer, so delete it there too.`], unknown: null }],
  "a copy that did not happen": [{ view: "settings", clicks: ["[data-secret-copy]"], fails: { CopySecret: "The clipboard did not take the key. Try again." } },
    { sent: [["CopySecret", "fleet-key"]], label: "Copy", toasts: ["Error: The clipboard did not take the key. Try again."], unknown: UNREADABLE }],
  "remove a collector key": [{ view: "settings", clicks: ["[data-secret-clear]", "#save-settings"] },
    { sent: [["SaveSettings", { clearEarnfmSupabaseAnonKey: "true" }]], label: "Save Variables", toasts: [], unknown: UNREADABLE }],
  "a link Rust refuses": [{ view: "settings", link: { url: "https://example.com/x?ref=1" }, fails: { OpenLink: LATER } },
    { sent: [["OpenLink", "https://example.com/x?ref=1"]], toasts: [`Error: ${LATER}`], unknown: UNREADABLE }],
  "a link the page refuses": [{ view: "settings", link: { url: "http://example.com" } },
    { sent: [], toasts: ["Error: This link is not available, so it was not opened."], unknown: UNREADABLE }],
  "a server that does not open": [{ view: "settings", link: { openServer: "" }, fails: { OpenMyServer: "No server address is saved, so nothing was opened." } },
    { sent: [["OpenMyServer"]], toasts: ["Error: No server address is saved, so nothing was opened."], unknown: UNREADABLE }],
};
const NONE = { "#mode-card-slot": null, "#restore-card": null };
const run = async ([options, wanted], script, missing) => {
  const { error, saved, missing: shown, ...result } = await openPage(scenario, options, { script });
  assert.equal(error, undefined);
  assert.deepEqual(result, wanted);
  assert.deepEqual(shown, missing);
  if (options.clicks?.includes("#save-settings")) assert.equal(saved, "Saved");
};
await checkPages("secrets and links DOM", cases, (_, one) => run(one, undefined, NONE));

// The same Settings with the list of permissions/local.toml.
const permissions = readFileSync(new URL("../../permissions/local.toml", import.meta.url), "utf8");
const allowed = permissions.match(/^commands\.allow = (\[[^\]]*\])/m)[1];
const production = bundle.replace(/new Set\(\[[^\]]*"get_app_state"[^\]]*\]\)/, () => `new Set(${allowed})`);
assert.notEqual(production, bundle);
const LACKS = "Not available in this version yet. Nothing was changed.";
const settings = Object.fromEntries(Object.entries(cases).filter(([, [{ view }]]) => view === "settings"));
await checkPages("secrets and links DOM, the commands of this version", settings,
  (_, one) => run(one, production, { "#mode-card-slot": LACKS, "#restore-card": LACKS }));

// A command that is there and fails is an error, not a missing one.
const failing = { UnfinishedRestores: "the disk does not answer", GetModeState: "the settings file is broken" };
await checkPages("secrets and links DOM, a real error", { "both cards": failing }, async (_, fails) => {
  const { toasts, missing } = await openPage(scenario, { view: "settings", clicks: ["#save-settings-note"], fails });
  assert.deepEqual({ toasts, missing }, { toasts: Object.values(failing).map((text) => `Error: ${text}`), missing: NONE });
});
