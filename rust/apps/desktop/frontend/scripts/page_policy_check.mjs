#!/usr/bin/env node
// What the window's policy or a macOS window would silently drop must not be in the
// source: a style or a handler inside the markup, and the browser's own questions.
// The *_dom_check.mjs files see only the pages they open; this reads every file.
//
//   node scripts/page_policy_check.mjs
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { parseSync } from "vite";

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
  "src/app/shell.ts StartNoteShown": "ready; the note is on the screen, and it comes again at the next start",
  "src/main.ts GetEarningsSummary": "the payout is saved; the next read of the state has the total",
  "src/main.ts SetupResume": "ready; without it the setup starts at its first step",
  "src/main.ts TakeSetupResume": "ready; without it the window opens on its usual page",
  "src/screens/dashboard.ts ContainerCLI": "after the removal: the first question already needed it",
  "src/screens/fleet.ts ContainerCLI": "after the removal: the first question already needed it",
  "src/screens/fleet.ts GetFleetState": "a repeated read; the page's first one shows it",
  "src/screens/import.ts GetCredentials": "after the deploy, which already needed it",
};
const adapter = readFileSync(new URL("src/bridge/app.ts", root), "utf8");
const calls = [...adapter.matchAll(/^export const (\w+) = command</gm)].map(([, name]) => name);
/** Calls visit for every part of the parsed code under `node`. */
function walk(node, visit) {
  if (Array.isArray(node)) return node.forEach((part) => walk(part, visit));
  if (!node || typeof node.type !== "string" || visit(node) === false) return;
  for (const [key, part] of Object.entries(node)) if (part && typeof part === "object" && key !== "parent") walk(part, visit);
}
const FUNCTIONS = ["ArrowFunctionExpression", "FunctionExpression", "FunctionDeclaration"];
/** The names a parameter gives: `error`, `{ message }`, `[first]`, `error = x`. */
function given(param) {
  const names = [];
  walk(param, (node) => {
    if (node.type === "TSTypeAnnotation") return false;
    if (node.type === "Property") { walk(node.value, (part) => { if (part.type === "Identifier") names.push(part.name); }); return false; }
    if (node.type === "Identifier") names.push(node.name);
  });
  return names;
}
/** Whether the code that gets the error in `param` leaves it unused. */
function unused(param, code) {
  const names = param ? given(param) : [];
  let used = false;
  const look = (names) => function see(node) {
    // The name of a property is not the error, and neither is the same name of an inner function.
    if (node.type === "MemberExpression" && !node.computed) { walk(node.object, see); return false; }
    if (node.type === "Property" && !node.computed) { walk(node.value, see); return false; }
    if (node.type.startsWith("TS") && node.type.endsWith("Annotation")) return false;
    if (FUNCTIONS.includes(node.type)) {
      const own = node.params.flatMap(given);
      walk([...node.params, node.body], look(names.filter((name) => !own.includes(name))));
      return false;
    }
    if (node.type === "Identifier" && names.includes(node.name)) used = true;
  };
  walk(code, look(names));
  return !used;
}
/** The handler that `node` gives to the call before it, as in `call.catch(handler)`. */
function handled(node) {
  if (node.type !== "CallExpression" || node.callee.type !== "MemberExpression") return {};
  const { object, property, computed } = node.callee;
  const method = computed ? property.value : property.name;
  // Reads.read(ask, use, fail) of app/store.ts takes the call and its handler together.
  return { object, method, handler: { catch: node.arguments[0], then: node.arguments[1], read: node.arguments[2] }[method] };
}
/** Whether an error ends in `handler`: it is written here, uses the error and does not pass it on. */
function ends(handler) {
  if (!handler || !FUNCTIONS.includes(handler.type) || unused(handler.params[0], handler.body)) return false;
  let passes = false;
  walk(handler.body, (node) => { if (node.type === "ThrowStatement" || (node.type === "Identifier" && node.name === "reject")) passes = true; });
  return !passes;
}
/** The commands of the adapter that are called somewhere in `code` and can still fail there. */
function called(code) {
  const found = [];
  // A command given to another function, as in reads.ask(GetLogs), is called there.
  walk(code, function see(node) {
    if (node.type !== "CallExpression") return;
    for (const part of [node.callee, ...node.arguments]) if (part.type === "Identifier" && calls.includes(part.name)) found.push(part.name);
    const { method, handler } = handled(node);
    // An error before this handler ends in it. What the handlers call can still fail.
    if (method !== "read" && ends(handler)) { walk(node.arguments, see); return false; }
  });
  return found;
}
// Only the shape of the handler counts: `() => x`, `(_) => x` and `catch (err) { }` all
// drop the error when nothing in them uses it. A comment or a text that names it is no use.
const dropped = (name, text) => {
  const { program, errors } = parseSync(`${name}.ts`, text);
  assert.deepEqual(errors.map((error) => error.message), [], `${name} can be read`);
  const quiet = [];
  walk(program, (node) => {
    if (node.type === "TryStatement" && node.handler && unused(node.handler.param, node.handler.body)) quiet.push(...called(node.block));
    const { object, method, handler } = handled(node);
    if (!handler) return;
    const commands = called(method === "read" ? { type: "CallExpression", callee: object, arguments: [node.arguments[0]] } : object);
    if (commands.length === 0) return;
    if (FUNCTIONS.includes(handler.type)) {
      if (unused(handler.params[0], handler.body)) quiet.push(...commands);
      return;
    }
    // A function by its name, or what a call such as orWithout() returns, gets the error.
    assert.ok(["Identifier", "MemberExpression", "CallExpression"].includes(handler.type), `${name}: write this handler as a function: ${text.slice(handler.start, handler.end).slice(0, 60)}`);
  });
  return quiet.map((call) => `${name} ${call}`);
};
for (const quiet of [
  "await GetLogs(slug, 1).catch(() => null)", "GetLogs(slug, Number(limit)).catch(() => null)", 'GetLogs(slug, 1).catch((_) => "")', "GetLogs(id(slug), f(1)).catch((err) => { })", "GetLogs(slug, 1).catch(_ => 0)",
  "GetLogs(slug, 1).catch((error: unknown): number => 0)", "try { a = await GetLogs(slug, 1); } catch { }", "try { if (b) { a = await GetLogs(slug, 1); } } catch (err) { a = null; }",
  "Promise.all([GetLogs(slug, 1)]).catch(() => null)", "function f() { try { GetLogs(slug, 1); } catch (e) { return; } }",
  'await GetLogs(slug, 1)\n  .catch(err => "");', 'await GetLogs(slug, 1).catch(error => { /* ignore error */ return ""; });',
  "async function f() { try { await GetLogs(slug, 1); } catch (err) { /* ignore err */ return; } }",
  "await GetLogs(slug, 1).catch((err) => { /* don't stop */ })", "await GetLogs(slug, 1) /* a ) here */ .catch(() => null)", "GetLogs(slug, 1)?.catch(() => null)",
  'GetLogs(slug, 1).catch((err) => "err")', "GetLogs(slug, 1).catch((err) => show(other.err, { err: 1 }))", "GetLogs(slug, 1).catch(function (err) { return null; })",
  "GetLogs(slug, 1).then(show, () => null)", 'GetLogs(slug, 1)["catch"](() => null)', "GetLogs(slug, 1).catch((err) => list.map((err) => err.id))", "GetLogs(slug, 1).then(show).catch(() => null)",
  "try { a = await reads.ask(GetLogs); } catch { }", "reads.ask(() => GetLogs(slug, 1)).catch(() => null)",
  "GetLogs(slug, 1).catch(({ message, code }) => rows.map((message, code) => show(message, code)))",
  "GetLogs(slug, 1).catch(({ message, code }) => rows.map((code) => show(code)))",
  "GetLogs(slug, 1).catch((error) => { throw error; }).catch(() => null)", "GetLogs(slug, 1).catch((error) => Promise.reject(error)).catch(() => null)",
  'GetLogs(slug, 1).catch(orWithout("")).catch(() => null)', "other().catch((error) => { show(error); return GetLogs(slug, 1); }).catch(() => null)",
  "other().then(GetLogs, (error) => show(error)).catch(() => null)", "other().then(() => GetLogs(slug, 1), (error) => show(error)).catch(() => null)",
  "reads.read(GetLogs, show, () => {})", "reads.of(slug).read(() => GetLogs(slug, 1), show, (error) => draw(null))",
]) assert.deepEqual(dropped("x", quiet), ["x GetLogs"], quiet);
for (const told of [
  "GetLogs(slug, 1).catch((error) => show(error))", 'GetLogs(slug, 1).catch(orWithout(""))', "GetLogs(slug, 1).catch(show)",
  "try { GetLogs(slug, 1); } catch (error) { show(String(error)); }", "try { GetLogs(slug, 1); } catch (e) { throw e; }",
  "GetLogs(slug, 1)\n  // it doesn't matter\n  .catch((error) => show({ error }))", "GetLogs(slug, 1).catch(({ message }) => show(message))", 'text(".catch(() => null)", GetLogs(slug, 1))', "other().catch(() => null)",
  "reads.read(GetLogs, () => {}, (error) => show(error))",
  "GetLogs(slug, 1).catch(({ message, code }) => rows.map((code) => show(message)))",
  "GetLogs(slug, 1).catch((error) => show(error)).catch(() => null)", "GetLogs(slug, 1).then(draw, (error) => show(error)).catch(() => null)",
  "try { await GetLogs(slug, 1).catch((error) => show(error)); } catch { }",
]) assert.deepEqual(dropped("x", told), [], told);
assert.throws(() => dropped("x", "GetLogs(slug, 1).catch(() => "), /can be read/);
assert.throws(() => dropped("x", "GetLogs(slug, 1).catch(a ? b : c)"), /write this handler as a function/);
const quiet = files.flatMap((name) => dropped(name, readFileSync(new URL(name, root), "utf8")));
const allowed = (places) => assert.deepEqual([...places].sort(), Object.keys(DROPPED).sort());
allowed(quiet);
// The reason is for one call. A second one in the same file needs its own.
assert.throws(() => allowed([...quiet, ...dropped("src/screens/fleet.ts", 'ContainerCLI(slug).catch(() => "")')]), /ContainerCLI/);

// A name in var() that nobody gives a value falls back in silence, here to a light grey.
const css = readFileSync(new URL("src/style.css", root), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
const named = (pattern) => new Set([...css.matchAll(pattern)].map((match) => match[1]));
const used = named(/var\(\s*(--[\w-]+)/g);
assert.ok(used.size > 20, "the style sheet was read");
assert.deepEqual([...used].filter((name) => !named(/(--[\w-]+)\s*:/g).has(name)), [], "a style uses a name without a value");
console.log(`page_policy_check: ${files.length + 1} files, passed`);
