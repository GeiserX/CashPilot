// Run it with: node scripts/run_dom_checks.mjs release_notice
//
// Run the real app in Chromium with a stand-in for Rust. Hold a state
// read across a release event, a dismissal or a runtime update. In the
// wizard, race Test login with a redraw, a late load and an edit.
//
// Also check the ordinary Settings flows:
//
//   1. dismiss: closing the release note removes only the note. The form on the
//      page stays the same element, with what the user typed, and the backend
//      hears the dismissal once.
//   2. arrives: a release check that finishes while Settings is open shows the
//      note without redrawing the form. A second event for the same release
//      leaves it alone, and its × still dismisses it once.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";


function refreshScenario(scenario) {
  const notice = { version: "2.4.0", url: "https://github.com/GeiserX/CashPilot-Desktop/releases/tag/v2.4.0" };
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD" }, services: [], deployments: [], notifications: [],
    runtime: { available: true, nativeAvailable: false, message: "" },
    releaseNotice: ["dismiss", "stale"].includes(scenario) ? { ...notice } : null,
  };
  let holdRead = false;
  let finishRead, finishHydration, finishLogin;
  const wizard = scenario.startsWith("login");
  if (wizard) {
    state.services = [{ slug: "fixture", name: "Fixture", category: "storage", status: "active",
      docker: { image: "fixture/node:1", env: [
        { key: "EMAIL", label: "Email", required: true },
        { key: "TOKEN", label: "Token", required: true, secret: true },
      ] } }];
    state.credentialChecks = ["fixture"];
  }
  const dismissed = [];
  const listeners = {};
  window.onListen = (name, send) => { (listeners[name] ||= []).push(send); };
  window.answers = new Proxy({
    GetAppState() {
      const snapshot = structuredClone(state);
      if (!holdRead) return snapshot;
      holdRead = false;
      return new Promise(resolve => { finishRead = () => resolve(snapshot); });
    },
    GetCredentials() {
      const saved = { values: { EMAIL: "saved@example.org" }, savedSecrets: {} };
      if (!scenario.startsWith("login hydration")) return saved;
      return new Promise(resolve => { finishHydration = () => resolve(saved); });
    },
    TestServiceCredentials() {
      return new Promise(resolve => { finishLogin = () => resolve({ outcome: "ok" }); });
    },
    SaveSettings: () => window.answers.GetSettingsState(),
    GetSettingsState: () => ({
      environment: [{ key: "CASHPILOT_TIMEZONE", label: "Timezone", value: "UTC", source: "config", help: "" }],
      collectors: [],
    }),
    DismissReleaseNotice: (version) => { dismissed.push(version); state.releaseNotice = null; },
  }, { get: (app, name) => async (...args) => app[name]?.(...args) ?? null });

  const q = (selector) => document.querySelector(selector);
  const field = () => q('[data-setting="timezone"], [data-setting]');
  const ticks = () => new Promise((resolve) => setTimeout(resolve, 400));
  const fire = async (name) => {
    for (const callback of listeners[name] || []) callback();
    await ticks();
  };
  async function until(predicate, label, tries = 100) {
    for (let i = 0; i < tries; i++) {
      if (predicate()) return;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    throw Error("Waiting for " + label);
  }

  async function exercise() {
    await until(() => q('[data-view="settings"]'), "Settings navigation");
    if (wizard) {
      q('[data-view="catalog"]').click();
      q("[data-service]").click();
      const email = () => q('[data-wizard-env="EMAIL"]');
      const button = () => q("[data-credential-check]");
      const line = () => q("[data-credential-check-result]");
      const edit = (value) => {
        email().value = value;
        email().dispatchEvent(new Event("input", { bubbles: true }));
      };
      const redraw = async () => {
        // The card is a form in use, so it stays. What is around it is drawn anew.
        const old = q("#currency-select");
        old.dispatchEvent(new Event("change"));
        await until(() => q("#currency-select") !== old, "wizard redraw");
        await ticks();
      };
      await ticks();
      if (scenario !== "login hydration changed") edit("typed@example.org");
      button().click();
      if (scenario.startsWith("login hydration")) {
        finishHydration();
        await ticks();
        finishLogin();
        await ticks();
        return [email().value, line().classList.contains("text-success")];
      }
      await redraw();
      const pending = button().disabled && !!line().textContent;
      finishLogin();
      await ticks();
      const completed = !button().disabled && line().classList.contains("text-success");
      await redraw();
      const kept = line().classList.contains("text-success") && email().value === "typed@example.org";
      button().click();
      edit("changed@example.org");
      finishLogin();
      await ticks();
      return [pending, completed, kept, email().value, line().textContent, button().disabled];
    }
    q('[data-view="settings"]').click();
    await until(field, "a settings field");
    const typed = field();
    typed.value = "Europe/Madrid";
    typed.dispatchEvent(new Event("input", { bubbles: true }));
    if (["queued", "stale", "runtime"].includes(scenario)) {
      if (scenario === "runtime") state.releaseNotice = { ...notice };
      holdRead = true;
      await fire("earnings:changed");
      if (scenario === "runtime") {
        await fire("runtime:host-checked");
      } else if (scenario === "queued") {
        state.releaseNotice = { ...notice };
        await fire("release:changed");
      } else {
        q("[data-release-dismiss]").click();
        await ticks();
      }
      finishRead();
      await ticks();
      return [!!q(".release-notice"), field() === typed, dismissed];
    }
    if (scenario === "dismiss") {
      await until(() => q("[data-release-dismiss]"), "the release note");
      q("[data-release-dismiss]").click();
      await ticks();
      return [!q(".release-notice"), field() === typed, field()?.value, dismissed];
    }
    // arrives
    state.releaseNotice = { ...notice };
    await fire("release:changed");
    const shown = !!q(".release-notice [data-release-dismiss]");
    const first = q(".release-notice");
    await fire("release:changed");
    const kept = !!first && q(".release-notice") === first && document.querySelectorAll(".release-notice").length === 1;
    q("[data-release-dismiss]")?.click();
    await ticks();
    return [shown, kept, field() === typed, field()?.value, !q(".release-notice"), dismissed];
  }

  exercise().then(
    (result) => { q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); },
  );
}

const expected = {
  queued: [true, true, []],
  runtime: [true, true, []],
  "login hydration changed": ["saved@example.org", false],
  stale: [false, true, ["2.4.0"]],
  "login hydration": ["typed@example.org", true],
  "login redraw": [true, true, true, "changed@example.org", "", false],
  dismiss: [true, true, "Europe/Madrid", ["2.4.0"]],
  arrives: [true, true, true, "Europe/Madrid", true, ["2.4.0"]],
};
await checkPages("refresh DOM", expected, async (scenario, wanted) => {
  assert.deepEqual(await openPage(refreshScenario, scenario), wanted);
});
