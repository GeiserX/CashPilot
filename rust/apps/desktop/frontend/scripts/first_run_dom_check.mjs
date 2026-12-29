// Run it with: node scripts/run_dom_checks.mjs first_run
//
// The first run where no Docker answers. The window opens with the state, and the check of this
// computer comes after it and takes its place. Then the dashboard can be opened when something
// runs without Docker, and else the step still says what is missing. On macOS the step also
// recommends Docker when something runs without it.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { checkPages, openPage } from "./app_page.mjs";

function checkFirstRun(check) {
  const state = {
    config: { mode: "lead", firstRunComplete: false },
    runtime: check.runtime,
    notifications: check.runtimeNotice ? [check.runtimeNotice] : [],
    guides: [], services: [], deployments: [], workerTargets: [],
  };
  let checks = 0;
  window.answers = new Proxy({
    async GetAppState() { return structuredClone(state); },
    async CompleteOnboarding() { state.config.firstRunComplete = true; },
    async HostCheck() { checks++; return structuredClone(check); },
  }, { get: (app, name) => async (...args) => app[name]?.(...args) ?? null });
  const q = (selector) => document.querySelector(selector);
  async function until(predicate, description) {
    for (let i = 0; i < 200; i++) {
      if (predicate()) return;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    throw Error("Waiting for " + description + ": " + document.body.textContent.slice(0, 300));
  }
  async function run() {
    await until(() => q("#get-started, #providers-skip, #runtime-card-slot"), "the first run");
    q("#get-started")?.click();
    await until(() => q("[data-mode-choice], #providers-skip, #runtime-card-slot"), "the next step");
    q('[data-mode-choice="lead"]')?.click();
    await until(() => q("#providers-skip, #runtime-card-slot"), "the services");
    q("#providers-skip")?.click();
    await until(() => checks > 0 && q("#refresh-runtime:not([disabled])"), "the check of this computer");
    const card = q("#runtime-card-slot").textContent;
    const canOpen = !q("#continue-btn").disabled;
    if (canOpen) {
      q("#continue-btn").click();
      await until(() => !q("#runtime-card-slot"), "the dashboard");
    }
    return { canOpen, saysWhy: card.includes(check.runtime.message), namesPrograms: check.runtime.nativeServices.every((name) => card.includes(name)), recommendsDocker: card.includes("On macOS we recommend running the node with Docker.") };
  }
  addEventListener("load", async () => {
    try {
      q("#result").textContent = JSON.stringify(await run());
    } catch (error) {
      q("#result").textContent = JSON.stringify({ error: String(error) });
    }
  });
}

// What Rust answers: src/gui/first_run_test.rs compares with it.
const answers = JSON.parse(readFileSync(new URL("first_run_host_checks.json", import.meta.url), "utf8"));
const on = (os, check) => ({ ...check, facts: { ...check.facts, os } });
answers.macWithPrograms = on("darwin", answers.withPrograms);
answers.macWithoutPrograms = on("darwin", answers.withoutPrograms);
answers.linuxWithPrograms = on("linux", answers.withPrograms);
answers.windowsWithPrograms = on("windows", answers.withPrograms);
await checkPages("first run DOM", {
  withPrograms: { canOpen: true, saysWhy: true, namesPrograms: true, recommendsDocker: false },
  withoutPrograms: { canOpen: false, saysWhy: true, namesPrograms: true, recommendsDocker: false },
  macWithPrograms: { canOpen: true, saysWhy: true, namesPrograms: true, recommendsDocker: true },
  macWithoutPrograms: { canOpen: false, saysWhy: true, namesPrograms: true, recommendsDocker: false },
  linuxWithPrograms: { canOpen: true, saysWhy: true, namesPrograms: true, recommendsDocker: false },
  windowsWithPrograms: { canOpen: true, saysWhy: true, namesPrograms: true, recommendsDocker: false },
}, async (name, wanted) => {
  assert.deepEqual(await openPage(checkFirstRun, answers[name]), wanted);
});
