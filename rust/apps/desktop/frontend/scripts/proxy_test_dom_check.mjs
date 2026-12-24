// Run it with: node scripts/run_dom_checks.mjs proxy_test
//
// Run the real app in Chromium with a stand-in for Rust, open Fleet and press
// Test on a proxy. The backend records each test's result on the proxy, pass or
// fail, and keeps the result of the test that started last (services.TestProxy).
// Fleet draws a proxy's card from that record only, as a reload does, and redraws
// through its one Fleet draw after every test. A failed test used to leave the card
// as it was until a reload.
//
// The Fleet draw drops a redraw that a newer one overtook, so an older snapshot
// never hides a newer result. Every Fleet redraw keeps what the owner typed or picked
// in Fleet's forms and where the focus was: a test that ends, pass or fail, wipes no
// unsaved Add Worker entry and no Run a copy choice. A late result once the owner left Fleet draws nothing.
// A failed Run a copy shows its error next to the form with the button usable, and
// keeps the worker name being typed, the focus and both choices.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";


function proxyScenario(scenario) {
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD" }, services: [], deployments: [], notifications: [],
    runtime: { available: true, nativeAvailable: false, message: "" },
  };
  const proxy = {
    id: 7, name: "203.0.113.20:1080", kind: "socks5", host: "203.0.113.20", port: 1080, exitNode: "", loginServer: "",
    rotating: false, secrets: { username: true, password: true },
    cap: { enabled: false, cappedAt: "", capReason: "" },
    lastExitIp: "", lastCountry: "", lastCheckedAt: "", lastTest: null, copies: [],
  };
  const failure = "The tunnel did not reach the internet through the proxy within 45 s, so nothing was started behind it.";
  // A test's time as the card prints it: this computer's clock (localStamp), the day
  // too when it is not today.
  const pad2 = (n) => String(n).padStart(2, "0");
  const day = (d) => `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
  const shown = (iso) => {
    const d = new Date(iso);
    const clock = `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
    return day(d) === day(new Date()) ? clock : `${day(d)} ${clock}`;
  };
  const deployFailure = "The proxy 198.51.100.4:1080 refused the tunnel's login.";
  const other = { ...structuredClone(proxy), id: 8, name: "198.51.100.4:1080", host: "198.51.100.4" };
  // The backend's rule: a test's result is recorded unless a test that started
  // later already recorded its own.
  let started = 0;
  let recordedStart = 0;
  const record = (start, result) => {
    if (start < recordedStart) return;
    recordedStart = start;
    proxy.lastTest = result;
  };
  // Each test waits until the exercise finishes it: window.finish[n](ok).
  window.finish = {};
  const failed = (at) => ({ ok: false, at, error: failure });
  window.answers = new Proxy({
    GetAppState: () => structuredClone(state),
    GetFleetState: () => ({ workers: 0, mobiles: 0, online: 0, services: 0, devices: [], uiUrl: "", localApiUrl: "",
      reach: {}, apiKeySaved: false, apiListening: false, workerSnippet: "", mobileSnippet: "" }),
    GetProxiesState() {
      // What the backend holds when the read is answered: a held read answers with
      // the state of the moment it was asked, as a slow read does.
      const read = { proxies: [structuredClone(proxy), ...(window.otherGone ? [] : [structuredClone(other)])], tunnelImage: "", tunnelImageError: "",
        candidates: [{ slug: "honeygain", name: "Honeygain", refusal: "" }, { slug: "earnapp", name: "EarnApp", refusal: "", needs: ["account_risk"] }] };
      if (!window.holdNextRead) return read;
      window.holdNextRead = false;
      return new Promise((resolve) => { window.releaseRead = () => resolve(read); });
    },
    AddFleetDevice: () => window.answers.GetFleetState(),
    DeployProxiedCopy(...args) {
      window.deployCalls = [...(window.deployCalls || []), args];
      if (scenario === "deployed") return { exitIp: "203.0.113.30", warning: "" };
      return new Promise((_, reject) => { window.failDeploy = () => reject(deployFailure); });
    },
    TestProxy() {
      const start = ++started;
      const at = `2026-12-15T19:0${start}:00Z`;
      if (scenario === "passed") {
        record(start, { ok: true, at, error: "" });
        return { exitIp: "203.0.113.20", country: "", ms: 120 };
      }
      if (scenario === "failed") {
        record(start, failed(at));
        return Promise.reject(failure);
      }
      return new Promise((resolve, reject) => {
        window.finish[start] = (ok) => {
          if (ok) {
            record(start, { ok: true, at, error: "" });
            resolve({ exitIp: "203.0.113.20", country: "", ms: 90 });
          } else {
            record(start, failed(at));
            reject(failure);
          }
        };
      });
    },
  }, { get: (app, name) => async (...args) => app[name]?.(...args) ?? null });

  const q = (selector) => document.querySelector(selector);
  async function until(predicate, label, tries = 200) {
    for (let i = 0; i < tries; i++) {
      if (predicate()) return;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    throw Error("Waiting for " + label);
  }
  const settle = () => new Promise((resolve) => setTimeout(resolve, 300));
  const cardText = () => q('[data-proxy="7"]')?.textContent || "";
  const testButton = () => q('[data-proxy-test="7"]');
  const free = (button) => !!button && !button.disabled && !button.closest("[inert]");
  const usable = () => free(testButton());

  async function openFleet() {
    await until(() => q('[data-view="fleet"]'), "Fleet navigation");
    q('[data-view="fleet"]').click();
    await until(() => testButton() && q("#fleet-name") && q("[data-proxy-run-proxy]"), "the Fleet page");
  }

  // [the card showed no result before Test, the card shows this test's result, Test is usable again]
  async function once() {
    await openFleet();
    const before = cardText().includes("Last test");
    testButton().click();
    await until(() => usable() && cardText().includes("Last test"), "the card to show the test's result", 300).catch(() => {});
    return [before, cardText().includes(scenario === "failed" ? `Last test failed ${shown("2026-12-15T19:01:00Z")}: ${failure}` : `Last test passed ${shown("2026-12-15T19:01:00Z")}.`), usable()];
  }

  // [the owner is on another page, it was not redrawn, no proxy card appeared on it]
  async function lateAway() {
    await openFleet();
    testButton().click();
    q('[data-view="dashboard"]').click();
    await until(() => !q("[data-proxy-test]") && q("main"), "the dashboard");
    await settle();
    q("main").dataset.untouched = "1";
    window.finish[1](false);
    await settle();
    return [!q("#fleet-name"), q("main")?.dataset.untouched === "1", !q('[data-proxy="7"]')];
  }

  // A pass after a fail shows the pass. [the pass is shown, the failure is not, Test is usable]
  async function passAfterFail() {
    await openFleet();
    testButton().click();
    window.finish[1](false);
    await until(() => usable() && cardText().includes("Last test failed"), "the failure", 300);
    testButton().click();
    await until(() => window.finish[2], "the second test");
    window.finish[2](true);
    await until(() => usable() && cardText().includes("Last test passed"), "the second test's result", 300).catch(() => {});
    await settle();
    return [cardText().includes(`Last test passed ${shown("2026-12-15T19:02:00Z")}.`), !cardText().includes("Last test failed"), usable()];
  }

  // A redraw while a test runs draws Test anew, and it still waits: two tests of one proxy
  // never overlap. [Test waits after the redraw, a click starts no second test, the result
  // is shown, Test is usable]
  async function overlapping() {
    await openFleet();
    testButton().click();
    q("[data-proxy-new]").click(); // another action's redraw draws a fresh Test button
    await until(() => q("[data-proxy-editor]"), "the redraw while the test runs");
    await settle();
    const waits = !usable();
    testButton().click();
    await settle();
    const one = !window.finish[2];
    window.finish[1](true);
    await until(() => cardText().includes("Last test"), "the result", 300).catch(() => {});
    await settle();
    return [waits, one, cardText().includes(`Last test passed ${shown("2026-12-15T19:01:00Z")}.`), usable()];
  }

  // A Fleet redraw that read the proxies before the test ended answers after the
  // redraw that shows the result. [the failure stays on the card, Test is usable]
  async function reverseSnapshot() {
    await openFleet();
    testButton().click();
    window.holdNextRead = true;
    q('[data-view="fleet"]').click(); // a redraw whose read is slow, asked before the result
    await until(() => window.releaseRead, "the slow redraw's read");
    window.finish[1](false);
    await until(() => cardText().includes("Last test failed"), "the failure", 300).catch(() => {});
    window.releaseRead();
    await settle();
    return [cardText().includes(`Last test failed ${shown("2026-12-15T19:01:00Z")}: ${failure}`), usable()];
  }

  // [the error is next to the form, the typed name is kept, the focus is still in it,
  //  both choices are kept, the page was not redrawn, Run a copy is usable again]
  async function deployFailed(redrawMeanwhile) {
    await openFleet();
    const name = q("#fleet-name");
    name.focus();
    name.value = "box-3";
    name.dispatchEvent(new Event("input", { bubbles: true }));
    q("[data-proxy-run-service]").value = "earnapp";
    q("[data-proxy-run-proxy]").value = "8";
    q(".stats-grid").dataset.untouched = "1";
    q("[data-proxy-run-deploy]").click();
    await until(() => window.failDeploy, "the deploy");
    if (redrawMeanwhile) {
      // Another action's Fleet redraw while the deploy runs draws Run a copy disabled.
      q("[data-proxy-new]").click();
      await until(() => q("[data-proxy-editor]"), "the redraw while the deploy runs");
      await until(() => q("[data-proxy-run-deploy]") && !free(q("[data-proxy-run-deploy]")), "Run a copy drawn busy");
      window.failDeploy();
      await until(() => (q("[data-proxy-deploy-status]")?.textContent || "").includes(deployFailure), "the deploy's error", 300).catch(() => {});
      await settle();
      return [(q("[data-proxy-deploy-status]")?.textContent || "").includes(deployFailure), free(q("[data-proxy-run-deploy]"))];
    }
    window.failDeploy();
    await until(() => (q("[data-proxy-deploy-status]")?.textContent || "").includes(deployFailure), "the deploy's error", 300).catch(() => {});
    await settle();
    return [
      (q("[data-proxy-deploy-status]")?.textContent || "").includes(deployFailure),
      q("#fleet-name")?.value === "box-3",
      document.activeElement === q("#fleet-name"),
      q("[data-proxy-run-service]")?.value === "earnapp" && q("[data-proxy-run-proxy]")?.value === "8",
      q(".stats-grid")?.dataset.untouched === "1" && free(q("[data-proxy-run-deploy]")),
    ];
  }

  // The owner fills the Add Worker form and the Run a copy choices while a test runs,
  // and is still typing when it ends. [the card shows the result, every value and
  // choice (the consent tick among them) is kept, the focus is still in the field]
  async function keepsForms(ok) {
    await openFleet();
    testButton().click();
    const set = (selector, value) => {
      const field = q(selector);
      field.value = value;
      field.dispatchEvent(new Event(field.tagName === "SELECT" ? "change" : "input", { bubbles: true }));
    };
    set("#fleet-name", "box-3");
    set("#fleet-kind", "mobile");
    set("#fleet-endpoint", "http://192.168.1.30:8081");
    set("#fleet-services", "honeygain, earnapp");
    set("[data-proxy-run-service]", "earnapp");
    set("[data-proxy-run-proxy]", "8");
    q('[data-proxy-ack-for="earnapp"]').checked = true;
    q("#fleet-services").focus();
    window.finish[1](ok);
    await until(() => usable() && cardText().includes(ok ? "Last test passed" : "Last test failed"), "the test's result", 300).catch(() => {});
    await settle();
    return [
      cardText().includes(ok ? `Last test passed ${shown("2026-12-15T19:01:00Z")}.` : `Last test failed ${shown("2026-12-15T19:01:00Z")}: ${failure}`),
      q("#fleet-name")?.value === "box-3" && q("#fleet-kind")?.value === "mobile",
      q("#fleet-endpoint")?.value === "http://192.168.1.30:8081" && q("#fleet-services")?.value === "honeygain, earnapp",
      q("[data-proxy-run-service]")?.value === "earnapp" && q("[data-proxy-run-proxy]")?.value === "8"
        && q('[data-proxy-ack-for="earnapp"]')?.checked === true,
      document.activeElement === q("#fleet-services"),
    ];
  }

  // The owner picks proxy 8 and ticks the consent, and proxy 8 goes away (deleted,
  // or capped) while a test runs. The tick was consent for proxy 8: after the
  // redraw it is cleared, and Run a copy never sends it through another proxy.
  // [proxy 8 is no longer the choice, the tick is cleared, no copy went out with the tick]
  async function consentProxyLost(ok, how) {
    await openFleet();
    testButton().click();
    q("[data-proxy-run-service]").value = "earnapp";
    q("[data-proxy-run-proxy]").value = "8";
    q('[data-proxy-ack-for="earnapp"]').checked = true;
    if (how === "gone") window.otherGone = true;
    else other.cap.cappedAt = "2026-12-15T19:00:30Z";
    window.finish[1](ok);
    await until(() => usable() && cardText().includes(ok ? "Last test passed" : "Last test failed"), "the test's result", 300).catch(() => {});
    await settle();
    const result = [q("[data-proxy-run-proxy]")?.value !== "8", q('[data-proxy-ack-for="earnapp"]')?.checked === false];
    q("[data-proxy-run-service]").value = "earnapp";
    q("[data-proxy-run-deploy]")?.click();
    await settle();
    result.push(!(window.deployCalls || []).some((args) => JSON.stringify(args).includes("account_risk")));
    return result;
  }

  // A worker that was added leaves an empty form: kept drafts never refill it.
  // [the form is empty, the kind is back to Worker]
  async function addedWorker() {
    await openFleet();
    q("#fleet-name").value = "box-3";
    q("#fleet-kind").value = "mobile";
    q("#fleet-endpoint").value = "http://192.168.1.30:8081";
    q(".stats-grid").dataset.before = "1";
    q("#add-fleet-device").click();
    await until(() => q(".stats-grid") && !q(".stats-grid").dataset.before, "the redraw after the add", 300).catch(() => {});
    await settle();
    return [q("#fleet-name")?.value === "" && q("#fleet-endpoint")?.value === "", q("#fleet-kind")?.value === "worker"];
  }

  // A copy that runs used its consent ticks: the redraw after it never ticks them
  // again for the next copy. The form is done. [the copy runs, the tick is cleared,
  // the service stays and the proxy is the first one again]
  async function deployed() {
    await openFleet();
    q("[data-proxy-run-service]").value = "earnapp";
    q("[data-proxy-run-proxy]").value = "8";
    q('[data-proxy-ack-for="earnapp"]').checked = true;
    q(".stats-grid").dataset.before = "1";
    q("[data-proxy-run-deploy]").click();
    await until(() => q(".stats-grid") && !q(".stats-grid").dataset.before, "the redraw after the copy", 300).catch(() => {});
    await settle();
    return [
      (q("[data-proxy-deploy-status]")?.textContent || "").includes("203.0.113.30"),
      q('[data-proxy-ack-for="earnapp"]')?.checked === false,
      q("[data-proxy-run-service]")?.value === "earnapp" && q("[data-proxy-run-proxy]")?.selectedIndex === 0,
    ];
  }

  const exercises = {
    "added-worker": addedWorker,
    "keeps-forms-fail": () => keepsForms(false), "keeps-forms-pass": () => keepsForms(true), deployed,
    "consent-gone-fail": () => consentProxyLost(false, "gone"), "consent-capped-pass": () => consentProxyLost(true, "capped"),
    passed: once, failed: once, "late-away": lateAway, "pass-after-fail": passAfterFail, overlapping,
    "reverse-snapshot": reverseSnapshot, "deploy-failed": () => deployFailed(false), "deploy-failed-after-redraw": () => deployFailed(true),
  };
  exercises[scenario]().then(
    (result) => { q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); },
  );
}

const expected = {
  passed: [false, true, true],
  failed: [false, true, true],
  "late-away": [true, true, true],
  "pass-after-fail": [true, true, true],
  overlapping: [true, true, true, true],
  "reverse-snapshot": [true, true],
  "deploy-failed": [true, true, true, true, true],
  "deploy-failed-after-redraw": [true, true],
  "keeps-forms-fail": [true, true, true, true, true],
  "keeps-forms-pass": [true, true, true, true, true],
  deployed: [true, true, true],
  "consent-gone-fail": [true, true, true],
  "consent-capped-pass": [true, true, true],
  "added-worker": [true, true],
};
await checkPages("proxy test DOM", expected, async (scenario, wanted) => {
  assert.deepEqual(await openPage(proxyScenario, scenario), wanted);
});
