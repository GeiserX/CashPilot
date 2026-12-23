// Run it with: node scripts/run_dom_checks.mjs secret_and_link
//
// THE RULE: a click on Copy asks Rust for a name, and the page says how long the key stays
// in the clipboard. Remove sends the name that clears a key. A link that is refused, by the
// page or by Rust, always says so. The settings rows have the names Rust gives them.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";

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
      unknown: q('[data-setting="upstreamKey"]')?.placeholder ?? null };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); });
}

const COPIED = "The key is in the clipboard. CashPilotClub empties the clipboard after 2 minutes, so paste it before then.";
const LATER = "This link is not available in this version yet, so it was not opened.";
const UNREADABLE = "Could not be read. A key may be saved.";
const cases = {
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
    { sent: [], toasts: ["Error: This link was not opened: only https addresses open in the browser."], unknown: UNREADABLE }],
  "a server that does not open": [{ view: "settings", link: { openServer: "" }, fails: { OpenMyServer: "No server address is saved, so nothing was opened." } },
    { sent: [["OpenMyServer"]], toasts: ["Error: No server address is saved, so nothing was opened."], unknown: UNREADABLE }],
};
await checkPages("secrets and links DOM", cases, async (_, [options, wanted]) => {
  const result = await openPage(scenario, options);
  assert.equal(result.error, undefined);
  assert.deepEqual(result, wanted);
});
