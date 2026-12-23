#!/usr/bin/env node
// THE RULE: secrets stay in Rust. The window learns that a value is saved, never the value.
//
//   node scripts/no_secrets_check.mjs      # against ./.harness-build
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { fleetWithoutKey, KEY_MASK, settingsWithoutSecrets } from "../.harness-build/render/no_secrets.js";

const KEY = "example-fleet-key";
const snippet = (key) => `CASHPILOT_UI_URL=http://192.168.1.10:8085\nCASHPILOT_API_KEY=${key}\nDevice type: mobile`;
const fleet = { apiKeySaved: true, workerSnippet: snippet(KEY_MASK), mobileSnippet: snippet(KEY_MASK) };
const refused = (call) => assert.throws(call, (error) => !String(error).includes(KEY));

assert.equal(fleetWithoutKey(fleet), fleet, "a fleet without a key passes unchanged");
fleetWithoutKey({ ...fleet, apiKeySaved: false, workerSnippet: snippet(""), mobileSnippet: "" });
refused(() => fleetWithoutKey({ ...fleet, apiKey: KEY }));
refused(() => fleetWithoutKey({ ...fleet, workerSnippet: snippet(KEY) }));
refused(() => fleetWithoutKey({ ...fleet, mobileSnippet: snippet(KEY) }));

const row = { key: "CASHPILOT_API_KEY", secret: true, saved: true, value: "" };
const settings = { environment: [row, { key: "TZ", secret: false, value: "Europe/Madrid" }] };
assert.equal(settingsWithoutSecrets(settings), settings, "settings without a secret value pass unchanged");
refused(() => settingsWithoutSecrets({ environment: [{ ...row, value: KEY }] }));

// The screens read these two answers only through the functions above, and never copy a
// saved key themselves.
const folder = new URL("../src/screens/", import.meta.url);
const screens = readdirSync(folder).map((name) => readFileSync(new URL(name, folder), "utf8")).join("\n");
const calls = (pattern) => (screens.match(pattern) ?? []).length;
assert.ok(calls(/GetFleetState\(\)/g) >= 2 && calls(/GetSettingsState\(\)/g) >= 2, "the screens read both answers");
assert.equal(calls(/GetFleetState\(\)/g), calls(/fleetWithoutKey\(await GetFleetState\(\)\)/g), "every fleet answer is checked");
assert.equal(calls(/GetSettingsState\(\)/g), calls(/settingsWithoutSecrets\(await GetSettingsState\(\)\)/g), "every settings answer is checked");
assert.equal(calls(/= await (SaveSettings|AddFleetDevice|RemoveFleetDevice)\(/g), 0, "no other answer with these shapes is used unchecked");
assert.equal(calls(/clipboard/g), calls(/scope: "clipboard"/g), "no screen writes to the clipboard");
console.log("no_secrets_check: passed");
