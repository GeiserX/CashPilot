#!/usr/bin/env node
// The adapter between the screens and Rust (src/bridge). It carries calls, answers and
// events and changes nothing in them, and a command that is not ready never looks like
// an empty answer.
//
//   node scripts/bridge_check.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { build } from "vite";
import { READS, TABLE } from "./fake_tauri.mjs";

async function load(file, ready) {
  const { output: [entry] } = await build({
    logLevel: "error",
    define: ready ? { __READY_COMMANDS__: JSON.stringify(ready) } : {},
    build: { ssr: file, write: false },
  });
  return import(`data:text/javascript;base64,${Buffer.from(entry.code).toString("base64")}`);
}
const app = await load("src/bridge/app.ts", ["deploy_service", "run_setup_step", "get_app_state"]);
const runtime = await load("src/bridge/runtime.ts");
const NOT_READY = "Not available in this version yet. Nothing was changed.";
const LINK_REFUSED = "This link is not available, so it was not opened.";

let sent = [];
let answer = async () => null;
const callbacks = [];
globalThis.window = { __TAURI_INTERNALS__: {
  invoke: (command, args) => { sent.push([command, args]); return answer(); },
  transformCallback: (callback) => callbacks.push(callback) - 1,
} };
const rejection = (promise) => promise.then(() => assert.fail("the call went through"), (error) => error);

// Names and arguments.
await app.RunSetupStep("install-wsl", true);
assert.deepEqual(sent, [["run_setup_step", { op: "install-wsl", webDownload: true }]], "values go by name");
sent = [];
await app.DeployService("honeygain", { A: "1" }, null, undefined);
assert.deepEqual(sent, [["deploy_service", { slug: "honeygain", values: { A: "1" }, image: null, instances: null }]], "a missing value goes as null, not away");
sent = [];
assert.match((await rejection(app.RunSetupStep("install-wsl"))).message, /takes 2 values, not 1/);
assert.deepEqual(sent, [], "a call with a missing value is not sent");

// The answer is the same object: no field, number or date changes.
const state = { total: 0.1 + 0.2, at: "2026-12-23T10:00:00Z", list: null, unknownField: { a: [1, null] } };
answer = async () => state;
assert.equal(await app.GetAppState(), state);
assert.deepEqual(state, { total: 0.1 + 0.2, at: "2026-12-23T10:00:00Z", list: null, unknownField: { a: [1, null] } });

// Rust's error text arrives exactly, as an Error. One call is sent once.
sent = [];
answer = () => Promise.reject("app is still starting");
const error = await rejection(app.GetAppState());
assert.ok(error instanceof Error && error.message === "app is still starting");
assert.equal(sent.length, 1, "a failed call is not repeated");

// Rust says that this system has nothing for the call: the screens hear the same as below.
answer = () => Promise.reject("not_ready");
const elsewhere = await rejection(app.GetAppState());
assert.ok(elsewhere instanceof app.NotReady && elsewhere.message === NOT_READY);

// Not ready: refused before anything is sent, with a text that says so.
sent = [];
answer = async () => [];
for (const name of TABLE.keys()) {
  if (["DeployService", "RunSetupStep", "GetAppState"].includes(name)) continue;
  const refused = await rejection(app[name](...TABLE.get(name).args.map(() => "")));
  assert.equal(refused.message, NOT_READY, name);
  assert.ok(refused instanceof app.NotReady, name);
  assert.throws(() => app.orWithout("")(refused), app.NotReady, "a screen that can do without the answer still hears that it is not ready");
}
assert.deepEqual(sent, [], "a command that is not ready is never sent");

// Links: https alone, and the three dashboards on this computer letter by letter.
const links = await load("src/bridge/app.ts", ["open_link"]);
sent = [];
answer = async () => null;
const catalog = JSON.parse(readFileSync(new URL("../../../../../tests/desktop_referrals.json", import.meta.url), "utf8"));
const opened = [...new Set(JSON.stringify(catalog).match(/https?:\/\/[^"]+/g)), "http://localhost:9980", "http://localhost:14002", "http://localhost:1633"];
assert.ok(opened.length > 60, "the sign-up links were read");
for (const url of opened) await links.OpenLink(url);
assert.deepEqual(sent, opened.map((url) => ["open_link", { url }]), "an address goes as it is written");
sent = [];
// Rust reads the same table (secrets_and_links.rs). Rust opens fewer: it refuses
// an address that is right but not one it knows.
const table = JSON.parse(readFileSync(new URL("../../../../../tests/desktop_links.json", import.meta.url), "utf8"));
for (const url of [...table.opens, ...table.unknown]) await links.OpenLink(url);
assert.deepEqual(sent, [...table.opens, ...table.unknown].map((url) => ["open_link", { url }]));
sent = [];
for (const url of [...table.refused, null, undefined, { toString: () => "https://example.com" }]) {
  assert.equal((await rejection(links.OpenLink(url))).message, LINK_REFUSED, String(url));
}
assert.deepEqual(sent, [], "a refused address is never sent");
assert.equal((await rejection(app.OpenMyServer())).message, NOT_READY);
assert.deepEqual(TABLE.get("OpenMyServer").args, [], "the server's address is not an argument");

// Every answer with settings or with the fleet is refused when a key is in it.
const MARKER = "example-marker-value";
const source = readFileSync(new URL("../src/bridge/app.ts", import.meta.url), "utf8");
const checked = [...source.matchAll(/^export const (\w+) = command<.*Promise<T\.(SettingsState|FleetState)>>/gm)];
assert.deepEqual(checked.map(([, name]) => name).sort(), ["AddFleetDevice", "GetFleetState", "GetSettingsState", "RemoveFleetDevice", "SaveSettings"]);
const guarded = await load("src/bridge/app.ts", checked.map(([, name]) => TABLE.get(name).rust));
for (const [, name, shape] of checked) {
  const args = TABLE.get(name).args.map(() => ({}));
  const good = shape === "FleetState" ? { workerSnippet: "", mobileSnippet: "" } : { environment: [{ secret: true, value: "" }] };
  answer = async () => good;
  assert.equal(await guarded[name](...args), good, name);
  answer = async () => (shape === "FleetState" ? { ...good, apiKey: MARKER } : { environment: [{ secret: true, value: MARKER }] });
  const refused = await rejection(guarded[name](...args));
  assert.ok(refused.message.includes("saved key") && !refused.message.includes(MARKER), name);
}
sent = [];
answer = async () => null;

// Something can be locked while a read runs, so every read ends after 45 s. A write can
// take minutes and never does. A new read without the limit fails here.
const NO_LIMIT = ["ChooseRestoreFile", // waits for the user
  "GetDesktopInfo", "GetLanguageState", "TakeSetupResume", "TakeoverStatus"]; // the start has its own limit
const all = await load("src/bridge/app.ts", [...TABLE.values()].map(({ rust }) => rust));
const later = globalThis.setTimeout;
const ended = [];
answer = () => new Promise(() => {});
globalThis.setTimeout = (run, ms) => { assert.equal(ms, 45_000); return later(run, 0); };
for (const [name, { args }] of TABLE) {
  if (name === "OpenLink") continue;
  void all[name](...args.map(() => "")).catch((late) => {
    assert.ok(late instanceof all.NoAnswer && String(late) === "Unknown. Check again.", name);
    assert.throws(() => all.orWithout("")(late), all.NoAnswer, "a screen that can do without the answer still hears that none came");
    ended.push(name);
  });
}
void all.patiently(all.GetAppState).then(() => assert.fail(), () => assert.fail("the start waits as long as it wants"));
await new Promise((resolve) => later(resolve, 50));
globalThis.setTimeout = later;
assert.deepEqual(ended.sort(), READS.filter((name) => !NO_LIMIT.includes(name)).sort(), "every read has the limit, and nothing else");
answer = async () => null;
sent = [];

assert.equal(app.orWithout("")(new Error("another error")), "");

// Built as the app is built, the finished commands are the ones the window may call.
const real = await load("src/bridge/app.ts");
answer = async () => ({ environment: [] });
await real.GetAppState();
await real.GetSettingsState();
await real.SaveSettings({ displayCurrency: "EUR" });
await real.CopySecret("fleet-key");
await real.OpenMyServer();
await real.OpenLink("https://github.com/sponsors/GeiserX");
assert.equal(sent.length, 6, "these commands are in permissions/local.toml");
assert.equal((await rejection(real.SecureVMOpenScreen("honeygain"))).message, NOT_READY);
assert.equal(sent.length, 6, "a refused command is not sent");
assert.deepEqual([real.lacks(real.SecureVMOpenScreen), real.lacks(real.GetAppState)], [NOT_READY, ""], "a form can ask before it is drawn");
assert.equal(TABLE.size, Object.keys(real).filter((name) => typeof real[name] === "function" && !["NotReady", "NoAnswer", "orWithout", "patiently", "lacks"].includes(name)).length, "the table was read whole");

// Events: the payload alone, and listening() waits for every listener.
let open;
answer = () => new Promise((resolve) => { open = resolve; });
sent = [];
const got = [];
runtime.EventsOn("app:error", (payload) => got.push(payload));
assert.deepEqual(sent, [["plugin:event|listen", { event: "app:error", target: { kind: "Any" }, handler: 0 }]]);
let ready = false;
const waiting = runtime.listening().then(() => { ready = true; });
await new Promise(setImmediate);
assert.equal(ready, false, "a listener that is not in place yet is waited for");
open(1);
await waiting;
const payload = { scope: "fleet", error: "x" };
callbacks[0]({ event: "app:error", id: 1, payload });
assert.equal(got[0], payload);
answer = () => Promise.reject("event.listen not allowed");
runtime.EventsOn("app:notice", () => {});
assert.equal(await rejection(runtime.listening()), "event.listen not allowed", "a refused listener is an error");
// Asked again, only the refused one starts, once.
sent = [];
answer = async () => 1;
await runtime.listening();
await runtime.listening();
assert.deepEqual(sent.map(([, args]) => args.event), ["app:notice"], "the listeners in place stay as they are");
console.log(`bridge_check: ${TABLE.size} calls, passed`);
