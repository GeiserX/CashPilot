#!/usr/bin/env node
// What the window's policy or a macOS window would silently drop must not be in the
// source: a style or a handler inside the markup, and the browser's own questions.
// The *_dom_check.mjs files see only the pages they open; this reads every file.
//
//   node scripts/page_policy_check.mjs
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";

const RULES = {
  "a style in the markup": /[\s"'`]style\s*=\s*["'`$]/,
  "a style set as text": /cssText|setAttribute\(\s*["'`]style/,
  "a handler in the markup": /[\s"'`]on[a-z]+\s*=\s*["'`$]/,
  "the browser's own question (use app/ask.ts)": /\b(?:confirm|alert|prompt)\(/,
  "code made from text": /\beval\(|new Function\(/,
};
const broken = (text) => Object.entries(RULES).filter(([, rule]) => rule.test(text)).map(([name]) => name);

// The rules see what they are for.
for (const line of ['<p style="color:red">', "el.style.cssText = x;", '<form onsubmit="return false">', "if (!confirm(text)) return;", "window.confirm(text)", "eval(text)"]) {
  assert.equal(broken(line).length, 1, line);
}
const root = new URL("../", import.meta.url);
const files = readdirSync(new URL("src/", root), { recursive: true }).filter((name) => name.endsWith(".ts")).map((name) => `src/${name}`);
assert.ok(files.length > 90, "the source was read");
const found = [...files, "index.html"].flatMap((name) => readFileSync(new URL(name, root), "utf8").split("\n")
  .flatMap((line, i) => (/^\s*(\/\/|\*)/.test(line) ? [] : broken(line).map((what) => `${name}:${i + 1}: ${what}`))));
assert.deepEqual(found, []);

<<<<<<< HEAD
// A dropped error hides a call that is not ready. Each place here has a reason; a new one
// needs orWithout() or the error's text on the page (not_ready_dom_check.mjs).
const DROPPED = {
  "src/app/language.ts GetLanguageState": "English is in the window; the picker shows the error",
  "src/main.ts SetupResume": "ready; without it the setup starts at its first step",
  "src/main.ts TakeSetupResume": "ready; without it the window opens on its usual page",
  "src/screens/dashboard.ts ContainerCLI": "after the removal: the first question already needed it",
  "src/screens/fleet.ts ContainerCLI": "after the removal: the first question already needed it",
  "src/screens/fleet.ts GetFleetState": "a repeated read; the page's first one shows it",
  "src/screens/import.ts GetCredentials": "after the deploy, which already needed it",
  "src/screens/settings.ts GetSettingsState": "after a save whose error is on the page",
  "src/screens/wizard.ts GetEarningsSummary": "the payout is saved; the next read of the state has the total",
};
const adapter = readFileSync(new URL("src/bridge/app.ts", root), "utf8");
const calls = [...adapter.matchAll(/^export const (\w+) = command</gm)].map(([, name]) => name);
const dropped = (name, text) => {
  const quiet = [...text.matchAll(/\b(\w+)\([^()\n]*\)\.catch\(\(\) =>/g)].map(([, call]) => call);
  for (const [end] of text.matchAll(/\} catch \{/g).map((m) => [m.index])) {
    const body = text.slice(text.lastIndexOf("try {", end), end);
    quiet.push(...[...body.matchAll(/\b(\w+)\(/g)].map(([, call]) => call));
  }
  return quiet.filter((call) => calls.includes(call)).map((call) => `${name} ${call}`);
};
assert.deepEqual(dropped("x", "await GetLogs(slug, 1).catch(() => null); try { a = await GetUsage(1); } catch { }"), ["x GetLogs", "x GetUsage"]);
const quiet = new Set(files.flatMap((name) => dropped(name, readFileSync(new URL(name, root), "utf8"))));
assert.deepEqual([...quiet].sort(), Object.keys(DROPPED).sort());

=======
// A name in var() that nobody gives a value falls back in silence, here to a light grey.
const css = readFileSync(new URL("src/style.css", root), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
const named = (pattern) => new Set([...css.matchAll(pattern)].map((match) => match[1]));
const used = named(/var\(\s*(--[\w-]+)/g);
assert.ok(used.size > 20, "the style sheet was read");
assert.deepEqual([...used].filter((name) => !named(/(--[\w-]+)\s*:/g).has(name)), [], "a style uses a name without a value");
>>>>>>> rust/desktop-screens-7
console.log(`page_policy_check: ${files.length + 1} files, passed`);
