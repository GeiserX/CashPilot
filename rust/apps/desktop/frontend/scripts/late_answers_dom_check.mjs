// Run it with: node scripts/run_dom_checks.mjs late_answers
//
// The real pages with a stand-in for Rust, and answers that come back in another order
// than they were asked for.
//
// Fleet: a pasted list is checked twice. Only the Check that was started last counts.
// When it fails there is nothing to add, whatever an older one says. A second Check of
// the same list is possible because a redraw of Fleet gives the button back.
//
// Settings: the page is drawn twice. The older read of the mode replaces nothing.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";

function scenario(name) {
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD" }, services: [], deployments: [], notifications: [],
    runtime: { available: true, nativeAvailable: false, message: "" },
  };
  const found = (ok) => ({
    lines: Array.from({ length: ok }, (_, i) => ({ line: i + 1, kind: "socks5", host: `203.0.113.${i + 1}`, port: 1080, hasUsername: true, hasPassword: true })),
    counts: { lines: ok, ok, refused: 0, duplicates: 0, added: 0 },
  });
  // Every Check and every Fleet read waits until the scenario answers it.
  const checks = [];
  const modes = [];
  let fleetReads = 0;
  window.answers = new Proxy({
    GetAppState: () => structuredClone(state),
    GetFleetState: () => {
      fleetReads += 1;
      return { workers: 0, mobiles: 0, online: 0, services: 0, devices: [], uiUrl: "", localApiUrl: "",
        reach: {}, apiKeySaved: false, apiListening: false, workerSnippet: "", mobileSnippet: "" };
    },
    GetProxiesState: () => ({ proxies: [], candidates: [], tunnelImage: "", tunnelImageError: "" }),
    GetSettingsState: () => ({ config: structuredClone(state.config), environment: [], collectors: [] }),
    BackgroundHelperStatus: () => ({ installed: false, running: false }),
    UnfinishedRestores: () => [],
    GetModeState: () => new Promise((resolve) => {
      modes.push((server) => resolve({ mode: "follower", name: "desk", hubOn: false, hubDevices: [], firewallCleanup: "",
        pairing: { serverUrl: server, lastHeartbeat: "", lastError: "" } }));
    }),
    CheckProxyList: () => new Promise((resolve, reject) => {
      checks.push({ works: (ok) => resolve(found(ok)), fails: () => reject("the list could not be read") });
    }),
  }, { get: (app, key) => async (...args) => app[key]?.(...args) ?? null });

  const q = (selector) => document.querySelector(selector);
  async function until(predicate, label) {
    for (let i = 0; i < 200; i++) {
      if (predicate()) return;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    throw Error("Waiting for " + label);
  }
  const settle = () => new Promise((resolve) => setTimeout(resolve, 300));
  const check = async () => {
    const before = checks.length;
    q("[data-proxy-list-check]").click();
    await until(() => checks.length === before + 1, "the Check to start");
  };
  const redraw = async () => {
    const before = fleetReads;
    q('[data-view="fleet"]').click();
    await until(() => fleetReads > before, "Fleet to read again");
    await settle();
  };
  const paste = async () => {
    q("[data-proxy-list-open]").click();
    await until(() => q('[data-proxy-list-field="text"]'), "the box for a list");
    q('[data-proxy-list-field="text"]').value = "203.0.113.1:1080:u:p";
    q('[data-proxy-list-field="text"]').dispatchEvent(new Event("input", { bubbles: true }));
  };
  // [how many proxies Add offers, 0 without the button; Check can be clicked]
  const shown = async () => {
    await settle();
    const add = q("[data-proxy-list-add]");
    return [add && !add.disabled ? Number(add.textContent.match(/\d+/)[0]) : 0, q("[data-proxy-list-check]").disabled === false];
  };

  const answers = {
    "newer works, then the older": async () => { checks[1].works(3); await settle(); checks[0].works(2); },
    "older works, then the newer": async () => { checks[0].works(2); await settle(); checks[1].works(3); },
    "newer fails, then the older works": async () => { checks[1].fails(); await settle(); checks[0].works(2); },
    "older works, then the newer fails": async () => { checks[0].works(2); await settle(); checks[1].fails(); },
    "older fails, then the newer works": async () => { checks[0].fails(); await settle(); checks[1].works(3); },
    "newer works, then the older fails": async () => { checks[1].works(3); await settle(); checks[0].fails(); },
  };
  async function run() {
    await until(() => q('[data-view="fleet"]'), "the app");
    if (name === "an older mode after a newer one") {
      q('[data-view="settings"]').click();
      await until(() => modes.length > 0, "a read of the mode");
      await settle();
      const older = modes.splice(0);
      q('[data-view="settings"]').click();
      await until(() => modes.length > 0, "a newer read of the mode");
      await settle();
      modes.forEach((answer) => answer("https://new.example.test"));
      await until(() => q("#mode-card"), "the mode card");
      older.forEach((answer) => answer("https://old.example.test"));
      await settle();
      // The card is drawn again from what the page holds.
      q('[data-mode-action="confirm-lead"]').click();
      q('[data-mode-action="summary"]').click();
      return [q("#mode-card").textContent.includes("new.example.test"), q("#mode-card").textContent.includes("old.example.test")];
    }
    q('[data-view="fleet"]').click();
    await until(() => q("[data-proxy-list-open]"), "the Fleet page");
    await paste();
    await check();
    if (name === "the box was closed and opened again") {
      q("[data-proxy-list-cancel]").click();
      await until(() => !q("[data-proxy-list-form]"), "the box to close");
      await paste();
      checks[0].works(2);
      return shown();
    }
    if (name === "a Check that fails after one that worked") {
      checks[0].works(2);
      const first = await shown();
      await check();
      checks[1].fails();
      const second = await shown();
      await redraw(); // the page draws again what it still holds
      const redrawn = await shown();
      await check();
      checks[2].works(3);
      return [first, second, redrawn, await shown()];
    }
    await redraw();
    await check();
    await answers[name]();
    return shown();
  }
  run().then(
    (result) => { q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); },
  );
}

await checkPages("late answers DOM", {
  "an older mode after a newer one": [true, false],
  "newer works, then the older": [3, true],
  "older works, then the newer": [3, true],
  "newer fails, then the older works": [0, true],
  "older works, then the newer fails": [0, true],
  "older fails, then the newer works": [3, true],
  "newer works, then the older fails": [3, true],
  "the box was closed and opened again": [0, true],
  "a Check that fails after one that worked": [[2, true], [0, true], [0, true], [3, true]],
}, async (name, wanted) => {
  assert.deepEqual(await openPage(scenario, name), wanted);
});
