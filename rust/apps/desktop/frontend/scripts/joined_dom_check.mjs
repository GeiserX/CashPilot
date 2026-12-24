// Run it with: node scripts/run_dom_checks.mjs joined
//
// Run the real app in Chromium with a stand-in for Rust, as a Desktop that joins
// a CashPilot server. A joined Desktop collects nothing itself: the backend refuses
// every manual Collect and sends an empty list of balances it reads.
//
// pool-save: a joined Desktop opens SupportXMR. Check pool balance (which saved the
// address, then collected) is hidden, so Save takes its place: it saves the address
// and never asks for a collect.
//
// startup-reader-change: the first background read after start says the Desktop
// is joined (it joined from another window). The open SupportXMR card swaps Check
// pool balance for Save.
//
// leave-session-install: a joined Desktop leaves its server while Teneo's card is
// open, consent given. The server read Teneo; this Desktop cannot, so the install
// line no longer promises tracking.
//
// join-then-dashboard: the owner joins in Settings and goes straight to the
// Dashboard without pressing Continue. The app state is read again as soon as the
// join succeeds, so no Collect and no Retry are offered from the old local state.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";


function joinedScenario(scenario) {
  const server = "http://192.168.1.10:8080";
  // The server's reading of the link: its last heartbeat came in just now.
  const beat = new Date().toISOString();
  const pairing = { serverUrl: server, lastHeartbeat: beat, lastAttempt: beat, lastError: "", errorCode: "" };
  const honeygain = { slug: "honeygain", name: "Honeygain", category: "bandwidth", status: "active", website: "https://example.test",
    docker: { image: "honeygain/honeygain:1", env: [] } };
  const supportxmr = { slug: "supportxmr", name: "SupportXMR", category: "mining", status: "active", website: "https://example.test",
    manualOnly: true, collector: { accrual: "pool" }, docker: { image: "", env: [] } };
  // A referral provider that disabled the account: Needs attention links its support
  // page only while the app surely knows the account is in use (accountLink).
  const earnapp = { slug: "earnapp", name: "EarnApp", category: "bandwidth", status: "active", website: "https://example.test",
    supportUrl: "https://support.example.test/", referral: { code: "ref1", signupUrl: "https://earnapp.example.test/r/ref1", program: true },
    docker: { image: "earnapp/earnapp:1", env: [] } };
  // A native app run in the user's own session: consent first (needsSessionConsent).
  const teneo = { slug: "teneo", name: "Teneo", category: "bandwidth", status: "active", website: "https://example.test",
    manualOnly: true, platforms: ["windows", "macos", "linux"], docker: { image: "", env: [] } };
  const leaving = scenario === "leave-session-install";
  let joined = scenario === "pool-save" || leaving;
  const local = {
    config: { firstRunComplete: true, displayCurrency: "USD",
      sessionConsent: leaving ? { teneo: { textVersion: "2026-12-10", acceptedAt: "2026-12-12T10:00:00Z" } } : undefined }, notifications: [],
    runtime: { available: true, nativeAvailable: false, message: "" },
    collectorFields: { supportxmr: [{ key: "SUPPORTXMR_ADDRESS", label: "Monero payout address", required: true }] },
  };
  const appState = () => scenario === "pool-save"
    // An old reading error gives Needs attention a "Fix credentials" button, which
    // opens the card without the Catalog (headless Chrome's timers stop there).
    ? { ...local, services: [supportxmr], deployments: [], earnings: [{ platform: "supportxmr", balance: 0, currency: "XMR", error: "SupportXMR did not answer" }], pairing, balanceReaders: [] }
    : leaving
    // Teneo's old reading error gives Needs attention a way into its card.
    ? { ...local, services: [teneo], deployments: [], earnings: [{ platform: "teneo", balance: 0, currency: "USD", error: "Teneo did not answer" }],
      pairing: joined ? pairing : null, balanceReaders: joined ? [] : ["honeygain"] }
    : {
      ...local, services: [honeygain, supportxmr, earnapp],
      producerStates: { earnapp: { slug: "earnapp", state: "account_disabled", reasons: [] } },
      inUse: ["honeygain", "earnapp"], inUseUnknown: [], inUseAllUnknown: false,
      deployments: [{ slug: "honeygain", name: "Honeygain", image: "honeygain/honeygain:1", status: "running", cpuPercent: 0, memoryMb: 0, runtime: "docker" }],
      earnings: [{ platform: "honeygain", balance: 0, currency: "USD", error: "Honeygain login failed" },
        { platform: "supportxmr", balance: 0, currency: "XMR", error: "SupportXMR did not answer" }],
      pairing: joined ? pairing : null,
      balanceReaders: joined ? [] : ["honeygain", "supportxmr"],
      // Before the join a local reminder can be marked done; joined, the server owns them.
      reminders: joined ? { joined: true, serverUrl: server, unknown: false, items: [], muted: [] }
        : { joined: false, serverUrl: "", unknown: false, muted: [], items: [{ slug: "honeygain", name: "Honeygain", rule: "claim-daily", kind: "rule",
          action: "claim", title: "Claim the daily reward", loss: "", occurrence: "", stage: "d1", due: "2026-12-30", daysLeft: 14, censored: false, closes: "", how: "", url: "", source: "" }] },
    };
  const calls = { saves: 0, collects: 0 };
  // A Monero payout address of the right shape (the field checks it).
  const address = "44AFFq5kSiGBoZ4NMDwYtN18obc8AemS33DBLWs3H7otXft3XjrpDtQGv7SqSsaBYBb98uNbr2VBBEt7f2wfn3RVGQBEP3A";
  // The backend's events, so a check can fire one (a background collection's).
  const events = {};
  window.onListen = (name, send) => { events[name] = send; };
  let releaseOld = null;
  let reminderShown = false;
  let contactShown = false;
  window.answers = new Proxy({
    GetAppState() {
      // The full read after the join is slow (held) or fails (refused): the joined
      // Desktop must not offer Collect in the meantime, nor after the failure.
      if (joined && (scenario === "join-held-read" || scenario === "join-older-read" || scenario === "join-navigate")) return new Promise(() => {});
      // A read that went out before the join answers with the state of that
      // moment, after the join went through.
      if (scenario === "join-older-read" && !joined && !releaseOld && window.holdOld) {
        const old = structuredClone(appState());
        return new Promise((resolve) => { releaseOld = () => resolve(old); });
      }
      if (joined && scenario === "join-refused-read") return Promise.reject("the read failed");
      return structuredClone(appState());
    },
    GetSettingsState() {
      const env = (key) => ({ key, label: key, description: "", value: "", defaultValue: "" });
      return { environment: [env("CASHPILOT_RUNTIME_PROVIDER"), env("CASHPILOT_ISOLATION")], collectors: [] };
    },
    GetModeState: () => ({ mode: joined ? "follower" : "lead", name: "desk", pairing: joined ? pairing : null, hubOn: false, hubDevices: [] }),
    GetCredentials: () => ({ values: {}, savedSecrets: {} }),
    SaveCredentials() {
      // A Check pool balance whose save is still working when the join goes through.
      if (scenario === "pool-collect-during-join") return new Promise((resolve) => { window.finishSave = () => { calls.saves += 1; resolve(null); }; });
      calls.saves += 1;
      return null;
    },
    CollectService() { calls.collects += 1; return Promise.reject("CashPilotClub is joined: the server reads the balances"); },
    JoinCashPilot() {
      const ok = { ok: true, code: "", message: "", serverUrl: server, hubWasOn: false, hubDevices: [] };
      // The owner leaves Settings while Connect is still working.
      if (scenario.startsWith("join-navigate")) return new Promise((resolve) => { window.finishJoin = () => { joined = true; resolve(ok); }; });
      joined = true;
      return ok;
    },
  }, { get: (app, name) => async (...args) => app[name]?.(...args) ?? null });

  const q = (selector) => document.querySelector(selector);
  async function until(predicate, label, tries = 300) {
    for (let i = 0; i < tries; i++) {
      if (predicate()) return;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    throw Error("Waiting for " + label);
  }
  const settle = () => new Promise((resolve) => setTimeout(resolve, 300));

  // [Save is offered, no Check pool balance, one save, no collect, the save was said]
  async function poolSave() {
    await until(() => q('[data-open-service="supportxmr"]'), "Needs attention's Fix credentials");
    q('[data-open-service="supportxmr"]').click();
    await until(() => q('[data-wizard-env="SUPPORTXMR_ADDRESS"]'), "the SupportXMR card");
    const card = q('[data-form-slug="supportxmr"]');
    const save = card.querySelector('[data-wizard-action="save"]');
    const check = card.querySelector('[data-wizard-action="collect"]');
    q('[data-wizard-env="SUPPORTXMR_ADDRESS"]').value = address;
    save?.click();
    await until(() => calls.saves > 0, "the save", 100).catch(() => {});
    await settle();
    const output = q('[data-output-slug="supportxmr"]')?.textContent || "";
    return [!!save, !check, calls.saves, calls.collects, output.length > 0 && !output.includes("joined")];
  }

  // [the join went through, the Dashboard shows the service, no Collect or Retry
  //  anywhere, the reading's problem is still listed]
  async function joinThenDashboard() {
    await until(() => q('[data-view="settings"]'), "the dashboard");
    await until(() => q(".services-table"), "the Dashboard's services").catch(() => {});
    reminderShown = !!q('[data-reminder-action]');
    contactShown = !!q('[data-url="https://support.example.test/"]');
    q('[data-view="settings"]').click();
    await until(() => q('[data-mode-action="confirm-join"]'), "the mode card");
    q('[data-mode-action="confirm-join"]').click();
    await until(() => q('[data-mode-action="join"]'), "the join confirmation");
    q('[data-mode-action="join"]').click();
    await until(() => q("#join-form"), "the join form");
    q('#join-form [name="url"]').value = server;
    q('#join-form [name="key"]').value = "cp_test_key";
    if (scenario === "join-older-read") {
      window.holdOld = true;
      events["earnings:changed"]?.();
      await until(() => releaseOld, "the read that went out before the join");
    }
    // The local reminder is on the Dashboard before the join (so its absence later means something).
    const reminderBefore = reminderShown;
    q("#join-form").requestSubmit();
    if (scenario === "join-navigate") return navigateDuringJoin(reminderBefore);
    if (scenario === "join-navigate-pool") return poolDuringJoin();
    await until(() => q("#join-continue"), "the join outcome");
    await settle();
    if (releaseOld) releaseOld();
    await settle();
    q('[data-view="dashboard"]').click();
    await until(() => q(".services-table"), "the Dashboard's services");
    await settle();
    // Rows and Needs attention's Retry are both data-row-action="collect".
    const page = q("#app")?.textContent || "";
    // The joined card says the link works: the join's heartbeat was accepted.
    return [joined, !!q(".services-table"), !q('[data-row-action="collect"]'), page.includes("Honeygain login failed"),
      !!q(".joined-banner") && !page.includes("No heartbeat has reached it"), reminderBefore && !q("[data-reminder-action]"),
      // A read that failed after the join leaves no service known in use, so no
      // referral provider's account link shows (only checked when it fails).
      scenario !== "join-refused-read" || (contactShown && !q('[data-url="https://support.example.test/"]'))];
  }

  // The owner opens the Dashboard while Connect works; the join then goes through and
  // its read hangs. The Dashboard already drawn follows the join.
  // [joined, no Collect or Retry, the joined card, no local reminder to mark done]
  async function navigateDuringJoin(reminderBefore) {
    await until(() => window.finishJoin, "the pending join");
    q('[data-view="dashboard"]').click();
    await until(() => q(".services-table") && q('[data-row-action="collect"]'), "the Dashboard before the join");
    window.finishJoin();
    await settle();
    await settle();
    return [joined, !q('[data-row-action="collect"]'), !!q(".joined-banner"), reminderBefore && !q("[data-reminder-action]")];
  }

  // The owner opens SupportXMR's card while Connect works; the join goes through and
  // the read after it lands. The open card offers Save, not Check pool balance.
  // The new Save works (one save, no collect), and Deploy is the same button the
  // card's checks hold, so it keeps their state.
  // [joined, Save offered, no Check pool balance, Save saves once, no collect, same Deploy]
  async function poolDuringJoin() {
    await until(() => window.finishJoin, "the pending join");
    const card = await openPoolCard();
    const deploy = card.querySelector('[data-wizard-action="deploy"]');
    window.finishJoin();
    await settle();
    await settle();
    const save = card.querySelector('[data-wizard-action="save"]');
    const offered = [joined, !!save, !card.querySelector('[data-wizard-action="collect"]')];
    q('[data-wizard-env="SUPPORTXMR_ADDRESS"]').value = address;
    save?.click();
    await until(() => calls.saves > 0, "the save", 100).catch(() => {});
    await settle();
    return [...offered, calls.saves === 1, calls.collects === 0, card.querySelector('[data-wizard-action="deploy"]') === deploy];
  }

  // Check pool balance is clicked, and the join goes through while its save is still
  // working. The server reads the balances now, so only the save is done.
  // [joined, one save, no collect]
  async function poolCollectDuringJoin() {
    await until(() => q('[data-view="settings"]'), "the dashboard");
    const card = await openPoolCard();
    q('[data-wizard-env="SUPPORTXMR_ADDRESS"]').value = address;
    card.querySelector('[data-wizard-action="collect"]').click();
    await until(() => window.finishSave, "the save that is working");
    await joinFromSettings();
    await until(() => q("#join-continue"), "the join outcome");
    window.finishSave();
    await settle();
    await settle();
    return [joined, calls.saves === 1, calls.collects === 0];
  }

  // The first background read after start says joined; the card drawn before it follows.
  // [Save offered, no Check pool balance]
  // The card opens straight from the first Dashboard: a click on the Dashboard tab
  // would read the runtime first and draw the start state on its own.
  async function startupReaderChange() {
    await until(() => q('[data-open-service="supportxmr"]'), "Needs attention's Fix credentials");
    q('[data-open-service="supportxmr"]').click();
    await until(() => q('[data-form-slug="supportxmr"] [data-wizard-action="collect"]'), "the SupportXMR card before the join");
    const card = q('[data-form-slug="supportxmr"]');
    joined = true;
    events["earnings:changed"]?.();
    await settle();
    await settle();
    return [!!card.querySelector('[data-wizard-action="save"]'), !card.querySelector('[data-wizard-action="collect"]')];
  }

  // [the joined card promises tracking, after the leave it does not]
  async function leaveSessionInstall() {
    await until(() => q('[data-open-service="teneo"]'), "Needs attention's Fix credentials");
    q('[data-open-service="teneo"]').click();
    await until(() => q('[data-session-install="teneo"]'), "Teneo's install line");
    const before = q('[data-session-install="teneo"]').textContent.includes("track");
    joined = false;
    events["earnings:changed"]?.();
    await settle();
    await settle();
    // The line stays, and says only to install the app (wizard.manualTipNoReader).
    return [before, q('[data-session-install="teneo"]')?.textContent.trim() === "Install this provider's native app."];
  }

  // SupportXMR's card from Needs attention's Fix credentials (no Catalog: headless
  // Chrome's timers stop there), as drawn before the join: it offers Check pool balance.
  async function openPoolCard() {
    q('[data-view="dashboard"]').click();
    await until(() => q('[data-open-service="supportxmr"]'), "Needs attention's Fix credentials");
    q('[data-open-service="supportxmr"]').click();
    await until(() => q('[data-form-slug="supportxmr"] [data-wizard-action="collect"]'), "the SupportXMR card before the join");
    return q('[data-form-slug="supportxmr"]');
  }

  async function joinFromSettings() {
    q('[data-view="settings"]').click();
    await until(() => q('[data-mode-action="confirm-join"]'), "the mode card");
    q('[data-mode-action="confirm-join"]').click();
    await until(() => q('[data-mode-action="join"]'), "the join confirmation");
    q('[data-mode-action="join"]').click();
    await until(() => q("#join-form"), "the join form");
    q('#join-form [name="url"]').value = server;
    q('#join-form [name="key"]').value = "cp_test_key";
    q("#join-form").requestSubmit();
  }

  document.addEventListener("DOMContentLoaded", async () => {
    try {
      const run = scenario === "pool-save" ? poolSave : scenario === "pool-collect-during-join" ? poolCollectDuringJoin
        : scenario === "startup-reader-change" ? startupReaderChange
        : scenario === "leave-session-install" ? leaveSessionInstall : joinThenDashboard;
      q("#result").textContent = JSON.stringify(await run());
    } catch (error) {
      q("#result").textContent = JSON.stringify({ error: String(error) });
    }
  });
}

const expected = {
  "pool-save": [true, true, 1, 0, true],
  "join-then-dashboard": [true, true, true, true, true, true, true],
  "join-held-read": [true, true, true, true, true, true, true],
  "join-refused-read": [true, true, true, true, true, true, true],
  "join-older-read": [true, true, true, true, true, true, true],
  "join-navigate": [true, true, true, true],
  "join-navigate-pool": [true, true, true, true, true, true],
  "pool-collect-during-join": [true, true, true],
  "startup-reader-change": [true, true],
  "leave-session-install": [true, true],
};
await checkPages("joined DOM", expected, async (scenario, wanted) => {
  assert.deepEqual(await openPage(joinedScenario, scenario), wanted);
});
