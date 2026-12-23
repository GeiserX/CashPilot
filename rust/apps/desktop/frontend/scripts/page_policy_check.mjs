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
/** Where the bracket that opens at `from` ends (or begins, with step -1). Texts are skipped. */
function partner(text, from, step = 1) {
  let depth = 0;
  for (let i = from; i >= 0 && i < text.length; i += step) {
    if (step > 0 && /["'`]/.test(text[i])) {
      const end = text[i];
      for (i++; text[i] !== end; i++) if (text[i] === "\\") i++;
      continue;
    }
    if ("([{".includes(text[i])) depth += step;
    if (")]}".includes(text[i])) depth -= step;
    if (depth === 0) return i;
  }
  throw Error(`no partner for ${text.slice(from, from + 40)}`);
}
const names = (text) => [...text.matchAll(/\b(\w+)\(/g)].map(([, call]) => call);
/** Whether the code that gets the error, under the name `error`, leaves it unused. */
const unused = (error, code) => !error || !new RegExp(`\\b${error}\\b`).test(code);
// Only the shape of the handler counts: `() => x`, `(_) => x` and `catch (err) { }` all
// drop the error when nothing in them names it.
const dropped = (name, text) => {
  const quiet = [];
  for (const { index } of text.matchAll(/\.catch\(/g)) {
    const open = index + ".catch".length;
    const handler = text.slice(open + 1, partner(text, open)).trim();
    const arrow = handler.match(/^(?:async\s*)?(?:\(\s*([\w$]*)[^)]*\)|([\w$]+))(?:\s*:\s*[^=]+)?\s*=>([^]*)$/);
    if (arrow ? !unused(arrow[1] || arrow[2], arrow[3]) : /^[\w$.]+(\([^]*\))?$/.test(handler)) continue;
    assert.ok(arrow, `${name}: write this handler as an arrow function: ${handler.slice(0, 60)}`);
    if (text[index - 1] !== ")") continue;
    const from = partner(text, index - 1, -1);
    quiet.push(text.slice(0, from).match(/(\w+)$/)?.[1], ...names(text.slice(from, index)));
  }
  for (const match of text.matchAll(/\}\s*catch\s*(?:\(\s*([\w$]*)[^)]*\)\s*)?\{/g)) {
    const open = match.index + match[0].length - 1;
    if (!unused(match[1], text.slice(open, partner(text, open)))) continue;
    quiet.push(...names(text.slice(partner(text, match.index, -1), match.index)));
  }
  return quiet.filter((call) => calls.includes(call)).map((call) => `${name} ${call}`);
};
for (const quiet of [
  "await GetLogs(slug, 1).catch(() => null)", 'GetLogs(slug, 1).catch((_) => "")', "GetLogs(id(slug), f(1)).catch((err) => { })", "GetLogs(slug, 1).catch(_ => 0)",
  "GetLogs(slug, 1).catch((error: unknown): number => 0)", "try { a = await GetLogs(slug, 1); } catch { }", "try { if (b) { a = await GetLogs(slug, 1); } } catch (err) { a = null; }",
  "Promise.all([GetLogs(slug, 1)]).catch(() => null)", "try { GetLogs(slug, 1); } catch (e) { return; }",
]) assert.deepEqual(dropped("x", quiet), ["x GetLogs"], quiet);
for (const told of [
  "GetLogs(slug, 1).catch((error) => show(error))", 'GetLogs(slug, 1).catch(orWithout(""))', "GetLogs(slug, 1).catch(show)",
  "try { GetLogs(slug, 1); } catch (error) { show(String(error)); }", "try { GetLogs(slug, 1); } catch (e) { throw e; }",
]) assert.deepEqual(dropped("x", told), [], told);
const quiet = new Set(files.flatMap((name) => dropped(name, readFileSync(new URL(name, root), "utf8"))));
assert.deepEqual([...quiet].sort(), Object.keys(DROPPED).sort());

// A name in var() that nobody gives a value falls back in silence, here to a light grey.
const css = readFileSync(new URL("src/style.css", root), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
const named = (pattern) => new Set([...css.matchAll(pattern)].map((match) => match[1]));
const used = named(/var\(\s*(--[\w-]+)/g);
assert.ok(used.size > 20, "the style sheet was read");
assert.deepEqual([...used].filter((name) => !named(/(--[\w-]+)\s*:/g).has(name)), [], "a style uses a name without a value");
console.log(`page_policy_check: ${files.length + 1} files, passed`);
