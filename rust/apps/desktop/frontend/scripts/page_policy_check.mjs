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

// A name in var() that nobody gives a value falls back in silence, here to a light grey.
const css = readFileSync(new URL("src/style.css", root), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
const named = (pattern) => new Set([...css.matchAll(pattern)].map((match) => match[1]));
const used = named(/var\(\s*(--[\w-]+)/g);
assert.ok(used.size > 20, "the style sheet was read");
assert.deepEqual([...used].filter((name) => !named(/(--[\w-]+)\s*:/g).has(name)), [], "a style uses a name without a value");
console.log(`page_policy_check: ${files.length + 1} files, passed`);
