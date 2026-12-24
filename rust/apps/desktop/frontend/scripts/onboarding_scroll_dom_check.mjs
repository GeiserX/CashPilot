// Run it with: node scripts/run_dom_checks.mjs onboarding_scroll
//
// The real app in Chromium, with a stand-in for Rust, walks first run to
// the sign-up step, scrolls down the provider list, and leaves with Continue or
// Skip. The runtime step must open at the top of the page, not where the
// provider list was scrolled to. Then it scrolls the runtime step and opens the
// dashboard, which must also open at the top.
//
// On the way it measures the layout at each width: the page never scrolls
// sideways, the open Alerts popover fits the window and leaves every tab it can
// see tappable, and the setup card's runtime pill stays on one line.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";


function checkOnboardingScroll(leaveBy) {
  const service = (n) => ({
    slug: "svc" + n, name: "Service " + n, category: "bandwidth", status: "active",
    signupUrl: "https://example.com/signup/" + n, website: "https://example.com/" + n,
    requiresAccount: true, docker: { image: "fixture/svc" + n + ":1", env: [] },
    shortDescription: "Share the spare bandwidth of this computer with Service " + n + " and earn a little for it.",
  });
  const state = {
    config: { mode: "", firstRunComplete: false },
    runtime: { kind: "existing-docker", available: true, reason: "running", message: "Docker's engine answered.", nativeAvailable: false, nativeServices: [] },
    notifications: Array(40).fill({ title: "No services deployed", message: "Use the setup wizard or register a mobile device to start tracking earnings." }),
    guides: [],
    services: Array.from({ length: 40 }, (_, i) => service(i + 1)),
    deployments: [],
    workerTargets: [],
  };
  // Headless --dump-dom never paints, so animation frames never run. The app
  // resets the scroll in the next frame; run frames as timers here.
  window.requestAnimationFrame = (fn) => setTimeout(() => fn(performance.now()), 0);
  window.answers = new Proxy({
    async ListCustomServices() { return []; },
    async GetAppState() { return structuredClone(state); },
    async StartAsLead() { state.config.mode = "lead"; },
    async CompleteOnboarding() { state.config.firstRunComplete = true; },
    async HostCheck() { return { facts: { supported: false }, runtime: state.runtime, runtimeNotice: null, steps: [] }; },
  }, { get: (app, name) => async (...args) => app[name]?.(...args) ?? null });

  const q = (selector) => document.querySelector(selector);
  const pause = () => new Promise((resolve) => setTimeout(resolve, 10));
  async function until(predicate, description) {
    for (let i = 0; i < 200; i++) {
      if (predicate()) return;
      await pause();
    }
    throw Error("Waiting for " + description);
  }

  async function run() {
    await until(() => q("#get-started"), "welcome");
    const overflow = {};
    function measure(view) {
      // Compare against clientWidth (not iframe width) so classic 15px vertical
      // scrollbars on Linux/Windows do not look like a width mismatch.
      overflow[view] = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth);
    }
    measure("welcome");
    q("#get-started").click();
    await until(() => q('[data-mode-choice="lead"]'), "mode step");
    q('[data-mode-choice="lead"]').click();
    await until(() => q("#providers-continue"), "providers step");
    measure("providers");
    // Room below the list, so the page can scroll however long the step is.
    document.body.style.paddingBottom = "4000px";
    window.scrollTo(0, 1500);
    await pause();
    const scrolled = window.scrollY > 0;
    q(leaveBy === "skip" ? "#providers-skip" : "#providers-continue").click();
    await until(() => q("#runtime-card-slot"), "runtime step");
    for (let i = 0; i < 10; i++) await pause();
    const runtimeStep = !!q("#runtime-card-slot");
    const atTop = window.scrollY === 0;
    await until(() => q("#continue-btn:not([disabled])"), "open dashboard button");
    window.scrollTo(0, 1500);
    await pause();
    const runtimeScrolled = window.scrollY > 0;
    q("#continue-btn").click();
    await until(() => !q("#runtime-card-slot"), "dashboard");
    for (let i = 0; i < 10; i++) await pause();
    const dashboardAtTop = window.scrollY === 0;
    measure("dashboard");
    const barHeight = q(".topbar").offsetHeight;
    const nav = q(".topnav");
    const lastTab = nav.lastElementChild;
    nav.scrollLeft = nav.scrollWidth;
    lastTab.focus({ preventScroll: true });
    const focus = getComputedStyle(lastTab);
    const ring = parseFloat(focus.outlineWidth) + parseFloat(focus.outlineOffset);
    const focusFits = (getComputedStyle(nav).overflowX === "visible" ||
      (lastTab.matches(":focus-visible") && parseFloat(focus.outlineWidth) > 0 && ring <= 0));
    const last = lastTab.getBoundingClientRect();
    const tabsFit = last.right <= innerWidth && last.left >= 0 &&
      last.right <= nav.getBoundingClientRect().right + 1;
    q(".notification-menu").open = true;
    const popover = q(".notification-popover").getBoundingClientRect();
    const alertsFit = popover.left >= 0 && popover.right <= innerWidth && popover.bottom <= innerHeight;
    // A tap on any tab in view lands on that tab, not on the open popover.
    const navBox = nav.getBoundingClientRect();
    const tabsInView = [...nav.children].filter((tab) => {
      const box = tab.getBoundingClientRect();
      const x = (box.left + box.right) / 2;
      return x > Math.max(navBox.left, 0) && x < Math.min(navBox.right, innerWidth);
    });
    const tabsUsable = tabsInView.length > 0 && tabsInView.every((tab) => {
      const box = tab.getBoundingClientRect();
      return document.elementFromPoint((box.left + box.right) / 2, (box.top + box.bottom) / 2)?.closest(".sidebar-link") === tab;
    });
    q(".notification-menu").open = false;
    q(".topbar-add").click();
    await until(() => q(".wizard-progress"), "wizard");
    measure("wizard");
    q("#wizard-next").click();
    q("[data-wizard-service]").click();
    q("#wizard-next").click();
    if (!q(".wizard-setup-card")) throw Error("Missing service setup");
    await pause();
    measure("setup");
    // The pill's text on one line: a pill has a fixed height.
    const pillText = document.createRange();
    pillText.selectNodeContents(q(".wizard-setup-card .pill"));
    const pillOneLine = new Set([...pillText.getClientRects()].map((line) => Math.round(line.top))).size === 1;
    q('[data-view="catalog"]').click();
    measure("catalog");
    // Headless Chrome can suspend timers while Catalog is the active screen.
    q('[data-view="dashboard"]').click();
    return { scrolled, runtimeStep, atTop, runtimeScrolled, dashboardAtTop, overflow, barHeight, focusFits, alertsFit, tabsFit, tabsUsable, pillOneLine };
  }

  document.addEventListener("DOMContentLoaded", async () => {
    try {
      document.querySelector("#result").textContent = JSON.stringify(await run());
    } catch (error) {
      document.querySelector("#result").textContent = JSON.stringify({ error: String(error) });
    }
    parent.postMessage(document.querySelector("#result").textContent, "*");
  });
}

const expected = { scrolled: true, runtimeStep: true, atTop: true, runtimeScrolled: true, dashboardAtTop: true };

// A frame gives the page its width: a browser window has a smallest width.
await checkPages("onboarding scroll DOM", { 320: "continue", 390: "skip", 899: "continue", 900: "skip", 1366: "continue" }, async (width, leaveBy) => {
  assert.deepEqual(await openPage(checkOnboardingScroll, leaveBy, { frame: width }), {
    ...expected, barHeight: width < 900 ? 81 : 48, focusFits: true, alertsFit: true, tabsFit: true, tabsUsable: true, pillOneLine: true,
    overflow: { welcome: 0, providers: 0, dashboard: 0, wizard: 0, setup: 0, catalog: 0 },
  });
});
