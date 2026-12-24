// Run it with: node scripts/run_dom_checks.mjs topbar
//
// THE RULE: nothing in the top bar covers anything else in it or leaves the window, in
// every language, at the default and at the smallest size of the window and where the style
// sheet changes in between. A tab that is covered cannot be clicked.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { checkPages, openPage } from "./app_page.mjs";

const folder = new URL("../src/locales/", import.meta.url);
// Rust sends the texts with the language. Only those of the bar are needed.
const texts = Object.fromEntries(readdirSync(folder).map((name) => [name.replace(".json", ""), Object.fromEntries(
  Object.entries(JSON.parse(readFileSync(new URL(name, folder), "utf8"))).filter(([key]) => /^(topbar|main\.topbar|main\.alerts)\./.test(key)))]));
assert.ok(Object.keys(texts).length >= 20, "the languages were found");
const [{ width, height, minWidth, minHeight }] = JSON.parse(readFileSync(new URL("../../tauri.conf.json", import.meta.url), "utf8")).app.windows;

async function scenario(texts) {
  const languages = Object.keys(texts);
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead" }, services: [], deployments: [], earnings: [], guides: [], currencies: ["USD"],
    // The widest that is usual: the runtime is not known, there is a total and an alert.
    runtime: { available: false, kind: "", reason: "unknown", nativeAvailable: false, nativeServices: null, message: "" },
    summary: { total: 1234.56, displayCurrency: "USD" }, notifications: [{ level: "warning", title: "x", message: "x" }], outdatedServices: [], workerTargets: [],
  };
  const language = (code) => ({ preference: code, system: "", active: code, messages: texts[code], languages: languages.map((one) => ({ code: one, name: one })) });
  window.answers = new Proxy({}, { get: (_, name) => async (first) => ({
    GetAppState: () => structuredClone(state), GetLanguageState: () => language("en"), SetLanguage: () => language(first),
    GetSettingsState: () => ({ environment: [], collectors: [] }),
  })[name]?.() ?? null });
  const wait = (ms) => new Promise((done) => setTimeout(done, ms));
  const found = async (selector) => {
    for (let i = 0; i < 200 && !document.querySelector(selector); i++) await wait(10);
    return document.querySelector(selector);
  };
  (await found('[data-view="settings"]')).click();
  const wrong = {};
  const seen = {};
  for (const code of languages) {
    const picker = await found("#language-select");
    picker.value = code;
    picker.dispatchEvent(new Event("change", { bubbles: true }));
    for (let i = 0; i < 200 && document.documentElement.lang !== code; i++) await wait(10);
    await wait(100);
    const parts = [...document.querySelectorAll(".topbar-brand, .topbar .sidebar-link, .topbar-right > *")].filter((part) => part.getClientRects().length);
    const boxes = parts.map((part) => ({ name: part.textContent.trim().replace(/\s+/g, " ").slice(0, 20), box: part.getBoundingClientRect() }));
    seen[document.documentElement.lang] = document.querySelector('.topbar .sidebar-link[data-view="settings"]').textContent.trim();
    const faults = boxes.filter(({ box }) => box.left < 0 || box.right > innerWidth + 0.5).map(({ name }) => `${name} leaves the window`);
    boxes.forEach((a, i) => boxes.slice(i + 1).forEach((b) => {
      if (a.box.left < b.box.right - 0.5 && b.box.left < a.box.right - 0.5 && a.box.top < b.box.bottom - 0.5 && b.box.top < a.box.bottom - 0.5) faults.push(`${a.name} and ${b.name}`);
    }));
    if (faults.length) wrong[code] = faults;
  }
  document.querySelector("#result").textContent = JSON.stringify({ wrong, seen });
}
await checkPages("top bar DOM", {
  "the default size": [width, height], "the smallest size": [minWidth, minHeight],
  ...Object.fromEntries([1101, 1100, 981, 980, 901].map((wide) => [`${wide} wide`, [wide, height]])),
}, async (_, size) => {
  const { wrong, seen } = await openPage(scenario, texts, { size: size.join() });
  assert.deepEqual(seen, Object.fromEntries(Object.entries(texts).map(([code, text]) => [code, text["topbar.settings"]])), "every language was drawn");
  assert.deepEqual(wrong, {});
});
