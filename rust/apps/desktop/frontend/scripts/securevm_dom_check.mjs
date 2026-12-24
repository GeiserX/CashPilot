// Run it with: node scripts/run_dom_checks.mjs securevm
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";

function secureVMScenario(scenario) {
  const state = { config: { firstRunComplete: true }, services: [], deployments: [], runtime: { available: true } };
  const status = scenario === "copy-focus" ? {
    // Linux before the first install: the command to run, with Copy.
    platform: "linux", available: true, installed: false, noScreen: true, adminCommand: "sudo sh -c 'echo fixture'",
    network: "absent", fence: "unproven", fraction: -1, cost: { memoryGb: 6, cores: 2, diskGb: 100, downloadGb: 8 },
  } : scenario === "undo-plan-order" ? {
    // An installed Linux VM: Remove the Secure VM reads its plan.
    platform: "linux", available: true, installed: true, noScreen: true, adminCommand: "",
    network: "connected", fence: "held", fraction: -1, cost: { memoryGb: 6, cores: 2, diskGb: 100, downloadGb: 8 }, apps: [],
  } : scenario === "undo-plan-after-place" ? {
    // An installed Linux VM with one earner on this computer, which can go
    // into the VM.
    platform: "linux", available: true, installed: true, noScreen: true, adminCommand: "",
    network: "connected", fence: "held", fraction: -1, cost: { memoryGb: 6, cores: 2, diskGb: 100, downloadGb: 8 },
    apps: [{ slug: "fixture", name: "Fixture earner", placement: "host", canVm: true, installed: "unknown", running: "unknown", signedIn: "unknown", layers: [] }],
  } : {
    platform: "windows", available: true, installed: false, needsMedia: true, mediaEditable: true,
    network: "absent", fence: "unproven", fraction: -1, cost: { memoryGb: 6, cores: 2, diskGb: 100, downloadGb: 8 },
  };
  const media = [];
  // The plans the page asked for, each settled by hand, and whether the
  // placement had settled when the page asked.
  const plans = [];
  // The placements the page sent, each settled by hand.
  const places = [];
  let placeSettled = false;
  let installs = 0;
  let selectedISO = "C:\\first.iso";
  window.answers = new Proxy({
    GetAppState: () => state,
    SecureVMStatus: () => ({ ...status }),
    SecureVMPickISO: () => selectedISO,
    SecureVMUndoPlan: () => new Promise((resolve, reject) => plans.push({ resolve, reject, afterPlace: placeSettled })),
    SecureVMPlace: () => new Promise((resolve) => places.push(() => { placeSettled = true; resolve(); })),
    SecureVMUndo: () => ({ removed: [], kept: [], left: [] }),
    SecureVMSetMedia: (...args) => { media.push(args); status.needsMedia = false; },
    SecureVMInstall: () => {
      if (++installs === 1) {
        status.lastError = "Windows approval was cancelled";
        throw Error(status.lastError);
      }
      status.installed = true;
      status.mediaEditable = false;
      status.lastError = "";
    },
  }, { get: (app, name) => async (...args) => app[name]?.(...args) ?? null });

  const q = (selector) => document.querySelector(selector);
  const action = (name) => q(`[data-securevm-action="${name}"]`);
  const key = () => q("[data-securevm-key]");
  const typeKey = (value) => {
    key().value = value;
    key().dispatchEvent(new Event("input", { bubbles: true }));
  };
  async function until(predicate, label, tries = 100) {
    for (let i = 0; i < tries; i++) {
      if (predicate()) return;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    throw Error("Waiting for " + label);
  }

  async function exercise() {
    await until(() => q('[data-view="security"]'), "Security navigation");
    q('[data-view="security"]').click();
    if (scenario === "undo-plan-order") {
      // Ask (A), Keep it, ask again (B). B's plan shows; A's, which ends
      // later, must not replace it.
      const earners = () => Array.from(document.querySelectorAll("[data-securevm-undo-earners] li")).map((li) => li.textContent);
      const ticks = () => new Promise((resolve) => setTimeout(resolve, 400));
      await until(() => action("undo-ask"), "Remove the Secure VM");
      action("undo-ask").click();
      await until(() => plans.length === 1 && action("undo-cancel"), "the first question");
      action("undo-cancel").click();
      await until(() => !action("undo-cancel") && action("undo-ask"), "the question closed");
      action("undo-ask").click();
      await until(() => plans.length === 2 && action("undo-cancel"), "the second question");
      plans[1].resolve({ earners: ["New earner"], kept: [] });
      await until(() => earners().includes("New earner"), "the second plan");
      plans[0].resolve({ earners: ["Old earner"], kept: [] });
      await ticks();
      const shown = earners();
      // Ask (C), Keep it, then C fails: nothing draws, no toast. (Yes
      // stays off until a plan is read, so it cannot be confirmed first.)
      action("undo-cancel").click();
      await until(() => action("undo-ask") && !action("undo-cancel"), "the question closed again");
      const toasts = () => document.querySelectorAll("#toast-stack > *").length;
      const before = toasts();
      action("undo-ask").click();
      await until(() => plans.length === 3 && action("undo-cancel"), "the third question");
      action("undo-cancel").click();
      await until(() => !action("undo-cancel"), "the third question closed");
      plans[2].reject(new Error("stale plan"));
      await ticks();
      return [shown, !!action("undo-cancel"), toasts() - before];
    }
    if (scenario === "undo-plan-after-place") {
      // Into the VM, then Remove the Secure VM at once, while the placement
      // runs. A plan read before the placement settled lists no earner; the
      // question must read it again once it settles, and keep Yes off until
      // then.
      const earners = () => Array.from(document.querySelectorAll("[data-securevm-undo-earners] li")).map((li) => li.textContent);
      const ticks = () => new Promise((resolve) => setTimeout(resolve, 400));
      const place = () => q('[data-securevm-place="vm"][data-slug="fixture"]');
      await until(() => place() && !place().disabled && action("undo-ask"), "Into the VM");
      place().click();
      action("undo-ask").click();
      await ticks();
      const yesOffWhilePlacing = !!action("undo")?.disabled;
      places[0]();
      await ticks();
      for (const p of plans) p.resolve({ earners: p.afterPlace ? ["Fixture earner"] : [], kept: [] });
      await ticks();
      return [yesOffWhilePlacing, plans.map((p) => p.afterPlace), earners(), !!action("undo")?.disabled];
    }
    if (scenario === "copy-focus") {
      // Focus the command's Copy, then let the page's own poll redraw the
      // slot: the new button must have the focus.
      const copy = () => q("[data-securevm-admin-command] button");
      await until(copy, "the administrator command's Copy");
      const previous = copy();
      previous.focus();
      await until(() => copy() && copy() !== previous, "a redraw of the slot", 800);
      return document.activeElement === copy();
    }
    await until(key, "Windows media controls");
    action("pick-iso").click();
    await until(() => q("[data-securevm-iso]")?.textContent === selectedISO, "first ISO");
    typeKey("first-fixture-key");

    if (scenario === "selection") {
      const previous = key();
      previous.focus();
      previous.setSelectionRange(2, 7, "backward");
      selectedISO = "C:\\refresh.iso";
      action("pick-iso").click();
      await until(() => key() !== previous && q("[data-securevm-iso]")?.textContent === selectedISO, "redrawn key");
      return [document.activeElement === key(), key().selectionStart, key().selectionEnd, key().selectionDirection];
    }

    action("install").click();
    await until(() => q("[data-securevm-last-error]"), "cancelled setup result");
    if (!key() || !action("pick-iso")) throw Error("Cancelled install hid the media controls");
    selectedISO = "C:\\replacement.iso";
    action("pick-iso").click();
    await until(() => q("[data-securevm-iso]")?.textContent === selectedISO, "replacement ISO");
    const edition = q("[data-securevm-edition]");
    edition.value = "home";
    edition.dispatchEvent(new Event("change", { bubbles: true }));
    typeKey("second-fixture-key");
    action("install").click();
    await until(() => q('[data-securevm="installed"]'), "successful retry");
    return media;
  }

  exercise().then(
    (result) => { q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); },
  );
}

const expected = {
  selection: [true, 2, 7, "backward"],
  "cancelled-install": [["C:\\first.iso", "pro", "first-fixture-key"], ["C:\\replacement.iso", "home", "second-fixture-key"]],
  "copy-focus": true,
  "undo-plan-order": [["New earner"], false, 0],
  "undo-plan-after-place": [true, [true], ["Fixture earner"], false],
};
await checkPages("secure VM DOM", expected, async (scenario, wanted) => {
  assert.deepEqual(await openPage(secureVMScenario, scenario), wanted);
});
