// Run it with: node scripts/run_dom_checks.mjs start
//
// The real start of the window with a stand-in for Rust that holds its answers.
//
// THE RULE: until the start is done, only the start draws. An event, a focus or an old
// answer neither opens a page nor switches the language nor takes Try again away. What
// came meanwhile runs after the first screen.
//
// Then navigation: while the next page still reads, the old one is on screen, and none
// of its buttons can be used.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { checkPages, openPage } from "./app_page.mjs";

function scenario({ name, locales, code }) {
  // What Rust says for a language, with the texts of the app.
  const words = (active) => ({ preference: "", active, system: active, languages: [], messages: locales[active] });
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead", sessionConsent: {} },
    runtime: { available: true, kind: "docker", reason: "running", nativeAvailable: false, nativeServices: null, message: "" },
    services: [{ slug: "honeygain", name: "Honeygain", category: "bandwidth", status: "active", website: "", description: "", shortDescription: "",
      docker: { image: "example/honeygain:1", env: [], volumes: [], ports: [] }, requirements: {}, manualOnly: false }],
    deployments: [{ slug: "honeygain", containerId: "honeygain0123", name: "cashpilot-honeygain", image: "example/honeygain:1", status: "running", runtime: "docker", cpuPercent: 0, memoryMb: 0, instances: 1 }],
    earnings: [], notifications: [], guides: [], currencies: ["USD"], outdatedServices: [], workerTargets: [],
  };
  const says = (active) => ({ preference: "", active, system: active, languages: [{ code: active, name: active }], messages: { "boot.starting.title": `starting in ${active}`, "boot.failed.title": `failed in ${active}` } });
  const resume = (active) => ({ active });
  const answers = {
    TakeoverStatus: () => ({ state: "done", reason: "", detail: "" }),
    GetLanguageState: () => says("es"),
    GetAppState: () => structuredClone(state),
    ListCustomServices: () => [],
    TakeSetupResume: () => false,
    SetupResume: () => resume(false),
    HostCheck: () => ({ facts: {}, runtime: state.runtime, runtimeNotice: null, steps: null, setupFinished: false }),
    GetSettingsState: () => ({ config: state.config, environment: [], collectors: [] }),
  };
  // hold.X: the next answers of X wait in held.X until the scenario gives them.
  const hold = {};
  const held = {};
  const count = {};
  window.answers = new Proxy({}, { get: (_, command) => async (...args) => {
    count[command] = (count[command] ?? 0) + 1;
    if (hold[command]) return new Promise((resolve, reject) => { (held[command] ??= []).push({ resolve, reject }); });
    return answers[command]?.(...args) ?? null;
  } });
  window.setupAsked = () => window.answers.TakeSetupResume(); // the harness has its own answer for it
  const events = {};
  let hangs = name === "a listener that never answers";
  let refuses = name === "a listener that is refused and then hangs" && !sessionStorage.getItem("reloaded");
  window.onListen = (event, send) => {
    count.listen = (count.listen ?? 0) + 1;
    events[event] = send;
    if (refuses && event === "earnings:changed") throw Error("not now");
    if (hangs && event === "earnings:changed" && !sessionStorage.getItem("reloaded")) return new Promise(() => {});
  };
  const q = (selector) => document.querySelector(selector);
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  async function until(predicate, label) {
    for (let i = 0; i < 700; i++) {
      if (predicate()) return;
      await wait(100);
    }
    throw Error(`Waiting for ${label}: ${q("#app").textContent.replace(/\s+/g, " ").slice(0, 200)} ${q("#toast-stack")?.textContent}`);
  }
  const page = () => q("[data-boot]")?.dataset.boot ?? q("h1")?.textContent.trim() ?? "";
  const failed = () => page() === "failed" && Boolean(q("[data-boot-retry]"));
  const shown = () => [page(), document.documentElement.lang];
  // A click as a user gives it: nothing happens on a part that is inert.
  const press = (button) => {
    button.scrollIntoView({ block: "center" });
    const box = button.getBoundingClientRect();
    const target = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
    if (button === target || button.contains(target)) button.click();
  };
  // What the page says from now on, each step of it: a later try could repair a wrong one.
  const watch = () => {
    const seen = [];
    const note = () => seen.push(`${document.documentElement.lang} ${q("#app").textContent}`);
    new MutationObserver(note).observe(document.documentElement, { attributeFilter: ["lang"] });
    new MutationObserver(note).observe(q("#app"), { childList: true });
    return seen;
  };
  const cases = {
    async "an event and a focus during a hung last step"() {
      hold.SetupResume = true;
      await until(failed, "the failed page");
      events["release:changed"](null);
      window.dispatchEvent(new Event("focus"));
      await wait(500);
      const during = [failed(), count.GetAppState];
      held.SetupResume.shift().resolve(resume(false));
      await until(() => !q("[data-boot]"), "the first screen");
      await wait(500);
      return [...during, page(), count.GetAppState];
    },
    async "Try again while both last steps hang"() {
      hold.SetupResume = true;
      await until(failed, "the failed page");
      q("[data-boot-retry]").click();
      await until(() => held.SetupResume.length === 2, "the second try");
      events["release:changed"](null);
      await wait(300);
      const during = page();
      held.SetupResume[1].resolve(resume(false));
      await until(() => !q("[data-boot]"), "the first screen");
      q('[data-view="catalog"]').click();
      await wait(300);
      const opened = page();
      held.SetupResume[0].resolve(resume(false));
      await wait(500);
      return [during, opened === page() && !q("[data-boot]")];
    },
    async "an old language that comes late"() {
      hold.GetLanguageState = true;
      await until(failed, "the failed page");
      hold.GetLanguageState = false;
      q("[data-boot-retry]").click();
      await until(() => !q("[data-boot]"), "the first screen");
      const before = shown();
      const calls = JSON.stringify(count);
      held.GetLanguageState[0].resolve(says("ar"));
      await wait(500);
      return [...before, ...shown(), document.documentElement.dir, calls === JSON.stringify(count)];
    },
    async "a language that comes while the failed page is shown"() {
      hold.GetLanguageState = hold.GetAppState = true;
      await until(failed, "the failed page");
      const before = [document.documentElement.lang, q("h1").textContent];
      held.GetLanguageState[0].resolve(says("es"));
      await until(() => held.GetAppState, "the next read");
      return [before.join() === [document.documentElement.lang, q("h1").textContent].join(), before[0]];
    },
    async "an old language that fails late"() {
      hold.GetLanguageState = true;
      await until(failed, "the failed page");
      hold.GetLanguageState = false;
      q("[data-boot-retry]").click();
      await until(() => !q("[data-boot]"), "the first screen");
      held.GetLanguageState[0].reject("too late");
      await wait(500);
      return shown();
    },
    async "the language of the page that failed"() {
      hold.GetAppState = true;
      await until(failed, "the failed page");
      const slow = [document.documentElement.lang, q("h1").textContent];
      held.GetAppState[0].reject("the store is locked");
      await wait(300);
      return [...slow, document.documentElement.lang, q("h1").textContent, q("[data-boot] pre").textContent];
    },
    async "a request for the setup that comes late"() {
      hold.TakeSetupResume = true;
      await until(failed, "the failed page");
      hold.TakeSetupResume = false;
      q("[data-boot-retry]").click();
      await until(() => !q("[data-boot]"), "the first screen");
      const before = q('[data-view="runtime"]') ? page() : page();
      held.TakeSetupResume[0].resolve(true);
      await wait(1000);
      return [before !== page(), page()];
    },
    async "a request that comes late while the next read hangs"() {
      hold.TakeSetupResume = true;
      await until(failed, "the failed page");
      hold.TakeSetupResume = false;
      q("[data-boot-retry]").click();
      await until(() => !q("[data-boot]"), "the first screen");
      hold.SetupResume = true;
      const before = count.SetupResume;
      held.TakeSetupResume[0].resolve(true);
      await until(() => page() === "Runtime", "the page Runtime");
      await wait(500);
      return [page(), count.SetupResume - before]; // the old try asks for nothing more
    },
    async "a request that comes late while a second question for it hangs"() {
      hold.TakeSetupResume = true;
      await until(failed, "the failed page");
      hold.TakeSetupResume = false;
      q("[data-boot-retry]").click();
      await until(() => !q("[data-boot]"), "the first screen");
      hold.TakeSetupResume = true; // from here on, no question for a request is answered
      const before = [page(), count.TakeSetupResume];
      held.TakeSetupResume[0].resolve(true);
      await wait(1000);
      return [before[0], page(), count.TakeSetupResume - before[1]];
    },
    async "two requests after the first screen"() {
      await until(() => q('[data-view="catalog"]'), "the dashboard");
      const before = count.TakeSetupResume;
      const seen = [];
      // Two requests, then an event without one.
      for (const asked of [true, true, false]) {
        q('[data-view="catalog"]').click();
        await until(() => q("#catalog-search"), "Catalog");
        await wait(300);
        answers.TakeSetupResume = () => { answers.TakeSetupResume = () => false; return asked; };
        events["setup:resume"](null);
        await wait(700);
        seen.push(page(), count.TakeSetupResume - before);
      }
      return seen;
    },
    async "a request during the start runs once"() {
      hold.GetAppState = true;
      await until(() => held.GetAppState, "the read of the state");
      answers.TakeSetupResume = () => { answers.TakeSetupResume = () => false; return true; };
      answers.SetupResume = () => resume(true);
      events["setup:resume"](null);
      hold.GetAppState = false;
      held.GetAppState[0].resolve(structuredClone(state));
      await until(() => page() === "Runtime", "the page Runtime");
      await wait(1000);
      return [count.TakeSetupResume, count.HostCheck];
    },
    async "an event without a request leaves the page alone"() {
      await until(() => q('[data-view="catalog"]'), "the dashboard");
      q('[data-view="catalog"]').click();
      await until(() => q("#catalog-search"), "Catalog");
      await wait(300);
      q("#catalog-search").value = "honey";
      answers.SetupResume = () => resume(true);
      events["setup:resume"](null);
      await wait(500);
      return [page(), q("#catalog-search")?.value];
    },
    async "a reading of this computer during the start"() {
      hold.GetAppState = true;
      await until(() => held.GetAppState, "the read of the state");
      events["runtime:host-checked"](null);
      hold.GetAppState = false;
      held.GetAppState[0].resolve(structuredClone(state));
      await until(() => !q("[data-boot]") && page(), "the first screen");
      await wait(500);
      return [count.GetAppState];
    },
    async "the language of the page that waits"() {
      answers.GetLanguageState = () => ({ ...says("es"), messages: { "boot.starting.title": "starting in es" } });
      answers.GetAppState = () => { throw Error("app is still starting"); };
      await until(() => page() === "starting", "the starting page");
      return [document.documentElement.lang, q("h1").textContent];
    },
    async "a page that waits has its language from the first draw"(code) {
      const pages = [];
      new MutationObserver(() => {
        const text = [document.documentElement.lang, document.documentElement.dir, page(), q("h1")?.textContent, q("[role=status]")?.textContent].join("|");
        if (q("[data-boot]") && pages.at(-1) !== text) pages.push(text);
      }).observe(q("#app"), { childList: true, subtree: true });
      let start = { state: "pending", reason: "in_progress", detail: "" };
      window.start = () => start;
      answers.GetLanguageState = () => words(code);
      await until(() => count.GetLanguageState > 3, "some tries");
      const title = q("h1").getBoundingClientRect();
      const text = document.createRange();
      text.selectNodeContents(q("[role=status]"));
      const box = q("[role=status]").getBoundingClientRect();
      const line = text.getBoundingClientRect();
      const starts = Math.abs(box.left - line.left) < 2 ? "left" : Math.abs(box.right - line.right) < 2 ? "right" : "neither";
      start = { state: "refused", reason: "busy", detail: "in use" };
      await until(() => page() === "failed", "the failed page");
      return [pages, getComputedStyle(q("h1")).direction, title.width > 0, starts];
    },
    async "the settings can be read a moment later"() {
      window.start = () => ({ state: "pending", reason: "in_progress", detail: "" });
      answers.GetLanguageState = () => words("de");
      await until(() => page() === "starting", "the page that waits");
      const first = [document.documentElement.lang, q("h1").textContent];
      answers.GetLanguageState = () => words("ar");
      await until(() => document.documentElement.lang === "ar", "the other language");
      const then = [q("h1").textContent, document.documentElement.dir];
      await until(failed, "the page of a slow start");
      const slow = q("h1").textContent;
      const button = q("[data-boot-retry]");
      answers.GetLanguageState = () => words("es");
      const before = count.GetLanguageState;
      await until(() => count.GetLanguageState > before + 2, "more tries");
      return [...first, ...then, slow, q("h1").textContent === slow && button.isConnected, document.documentElement.lang];
    },
    async "an old try that ends late during the start"() {
      // The first try has a page of its own, then hangs and goes on late, so only the check
      // for a newer try keeps its page and its language away.
      let asked = 0;
      let goOn;
      const old = { state: "pending", reason: "waits", detail: "the old question" };
      let start = { state: "pending", reason: "in_progress", detail: "" };
      window.start = () => ++asked === 1 ? old : asked === 2 ? new Promise((resolve) => { goOn = resolve; }) : start;
      hold.GetLanguageState = true;
      await until(failed, "the failed page");
      hold.GetLanguageState = false;
      answers.GetLanguageState = () => words("es");
      q("[data-boot-retry]").click();
      await until(() => page() === "starting", "the page that waits");
      const before = [document.documentElement.lang, q("h1").textContent];
      const seen = watch();
      held.GetLanguageState[0].resolve(words("ar"));
      goOn(old);
      await wait(500);
      start = { state: "done", reason: "ok", detail: "" };
      await until(() => !q("[data-boot]"), "the first screen");
      return [...before, seen.some((text) => text.startsWith("ar") || text.includes("old question")), ...shown(), document.documentElement.dir];
    },
    async "a known page does not wait for a language that hangs"(reason) {
      window.start = () => reason === "refused" ? { state: "refused", reason: "busy", detail: "in use" } : { state: "pending", reason, detail: "allow it" };
      hold.GetLanguageState = true;
      await until(() => held.GetLanguageState, "the question for the language");
      const from = performance.now();
      await until(() => q("[data-boot]"), "the page");
      const soon = performance.now() - from < 5000;
      const says = () => [page(), document.documentElement.lang, q("[data-boot]").textContent.includes(reason === "refused" ? "in use" : "allow it")];
      const first = says();
      await wait(5000); // more tries, and none asks again
      const questions = count.GetLanguageState;
      held.GetLanguageState[0].resolve(words("ar"));
      await until(() => document.documentElement.lang === "ar", "the late language");
      return [soon, ...first, questions, ...says(), document.documentElement.dir, q("h1").textContent];
    },
    async "a late language leaves Try again as it is"() {
      window.start = () => ({ state: "pending", reason: "in_progress", detail: "" });
      hold.GetLanguageState = true;
      await until(failed, "the page of a slow start");
      const button = q("[data-boot-retry]");
      button.focus();
      const text = q("#app").textContent;
      const seen = watch();
      held.GetLanguageState[0].resolve(words("ar"));
      await until(() => count.GetLanguageState > 1, "the next try");
      await wait(500);
      const same = [q("[data-boot-retry]") === button, document.activeElement === button, q("#app").textContent === text, seen.length];
      // No question is answered from here on: the next try has only what came late.
      button.click();
      await until(() => page() === "starting", "the page that waits");
      return [...same, ...shown(), document.documentElement.dir, q("h1").textContent];
    },
    async "the last language stays while the next answer hangs"() {
      let start = { state: "pending", reason: "in_progress", detail: "" };
      window.start = () => start;
      answers.GetLanguageState = () => words("de");
      await until(() => page() === "starting", "the page that waits");
      hold.GetLanguageState = true;
      await until(() => held.GetLanguageState, "a question that hangs");
      start = { state: "pending", reason: "waits", detail: "allow it" };
      await until(() => q("[role=status]")?.textContent === "allow it", "the question to the user");
      const asked = [document.documentElement.lang, q("h1").textContent];
      hold.GetLanguageState = false;
      answers.GetLanguageState = () => words("es");
      start = { state: "done", reason: "ok", detail: "" };
      await until(() => !q("[data-boot]"), "the first screen");
      const seen = watch();
      held.GetLanguageState[0].resolve(words("ar"));
      await wait(500);
      return [...asked, ...shown(), seen.length];
    },
    async "a listener that is refused and then hangs"() {
      if (!sessionStorage.getItem("reloaded")) {
        await until(failed, "the failed page");
        refuses = false;
        hangs = true;
        q("[data-boot-retry]").click();
        await until(() => failed() && q("[data-boot] pre").textContent.includes("60"), "the second failed page");
        sessionStorage.setItem("reloaded", "1");
        q("[data-boot-retry]").click();
        return null;
      }
      await until(() => !q("[data-boot]") && page(), "the first screen");
      return [page()];
    },
    async "a request for the setup before the first state"() {
      hold.GetAppState = true;
      answers.SetupResume = () => { throw Error("not now"); };
      await until(() => held.GetAppState, "the read of the state");
      answers.TakeSetupResume = () => { answers.TakeSetupResume = () => false; return true; };
      events["setup:resume"](null);
      await wait(300);
      held.GetAppState[0].resolve(structuredClone(state));
      hold.GetAppState = false;
      await until(() => !q("[data-boot]") && page(), "the first screen");
      await wait(1000);
      return [page()];
    },
    async "a listener that never answers"() {
      if (!sessionStorage.getItem("reloaded")) {
        await until(failed, "the failed page");
        sessionStorage.setItem("reloaded", "1");
        q("[data-boot-retry]").click();
        return null;
      }
      hangs = false;
      await until(() => !q("[data-boot]") && page(), "the first screen");
      return [page(), count.listen];
    },
    async "Remove on the page that is left"() {
      await until(() => q('[data-row-action="remove"]'), "the dashboard");
      hold.GetFleetState = true;
      q('[data-view="fleet"]').click();
      await wait(300);
      const buttons = [...document.querySelectorAll("main button, main input, main select")];
      const open = buttons.filter((button) => { button.focus(); return document.activeElement === button; });
      press(q('[data-row-action="remove"]'));
      await wait(300);
      const back = q('[data-view="dashboard"]');
      back.focus();
      const usable = document.activeElement === back;
      back.click();
      await wait(300);
      press(q('[data-row-action="remove"]'));
      await wait(300);
      return [buttons.length > 3, open.length, usable, count.PlanServiceRemoval ?? 0];
    },
    async "Settings that is left for a slow page"() {
      await until(() => q('[data-view="settings"]'), "the dashboard");
      q('[data-view="settings"]').click();
      await until(() => q("#save-settings"), "Settings");
      hold.GetFleetState = true;
      q('[data-view="fleet"]').click();
      await wait(300);
      press(q("#save-settings"));
      await wait(300);
      return [count.SaveSettings ?? 0];
    },
  };
  cases[name](code).then(
    (result) => { if (result) q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); },
  );
}

const boot = (code) => Object.fromEntries(Object.entries(JSON.parse(readFileSync(new URL(`../src/locales/${code}.json`, import.meta.url), "utf8"))).filter(([key]) => key.startsWith("boot.")));
const locales = Object.fromEntries(["es", "de", "ar"].map((code) => [code, boot(code)]));
const title = (code, page = "starting") => locales[code][`boot.${page}.title`];
const waitsIn = (code, dir, side) => [[
  [code, dir, "starting", title(code), locales[code]["boot.starting.body"]].join("|"),
  [code, dir, "failed", title(code, "failed"), ""].join("|"),
], dir, true, side];

await checkPages("start DOM", {
  "a page that waits has its language from the first draw: es": waitsIn("es", "ltr", "left"),
  "a page that waits has its language from the first draw: ar": waitsIn("ar", "rtl", "right"),
  "the settings can be read a moment later": ["de", title("de"), title("ar"), "rtl", title("ar"), true, "ar"],
  "an old try that ends late during the start": ["es", title("es"), false, "Dashboard", "es", "ltr"],
  "a known page does not wait for a language that hangs: refused": [true, "failed", "en", true, 1, "failed", "ar", true, "rtl", title("ar", "failed")],
  "a known page does not wait for a language that hangs: waits": [true, "starting", "en", true, 1, "starting", "ar", true, "rtl", title("ar")],
  "a late language leaves Try again as it is": [true, true, true, 0, "starting", "ar", "rtl", title("ar")],
  "the last language stays while the next answer hangs": ["de", title("de"), "Dashboard", "es", 0],
  "an event and a focus during a hung last step": [true, 1, "Dashboard", 2],
  "Try again while both last steps hang": ["failed", true],
  "an old language that comes late": ["Dashboard", "es", "Dashboard", "es", "ltr", true],
  "a language that comes while the failed page is shown": [true, "en"],
  "an old language that fails late": ["Dashboard", "es"],
  "the language of the page that failed": ["es", "starting in es", "es", "failed in es", "the store is locked"],
  "a request for the setup that comes late": [true, "Runtime"],
  "a request that comes late while the next read hangs": ["Runtime", 0],
  "a request that comes late while a second question for it hangs": ["Dashboard", "Runtime", 0],
  "two requests after the first screen": ["Runtime", 1, "Runtime", 2, "Catalog", 3],
  "a request during the start runs once": [1, 1],
  "an event without a request leaves the page alone": ["Catalog", "honey"],
  "a reading of this computer during the start": [2],
  "the language of the page that waits": ["es", "starting in es"],
  "a listener that is refused and then hangs": ["Dashboard"],
  "a request for the setup before the first state": ["Runtime"],
  "a listener that never answers": ["Dashboard", 8],
  "Remove on the page that is left": [true, 0, true, 1],
  "Settings that is left for a slow page": [0],
}, async (title, wanted) => {
  const [name, code] = title.split(": ");
  assert.deepEqual(await openPage(scenario, { name, locales, code }, { size: "1280,900" }), wanted);
});
