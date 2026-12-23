#!/usr/bin/env node
// THE RULE: secrets stay in Rust. The window learns that a value is saved, never the value.
//
//   node scripts/no_secrets_check.mjs      # against ./.harness-build
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { fleetWithoutKey, KEY_MASK, maskedSnippet, settingsWithoutSecrets } from "../.harness-build/render/no_secrets.js";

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

// Any way to write a key, and the lines of the real snippets.
for (const line of [`cashpilot_api_key=${KEY}`, `CASHPILOT_API_KEY: ${KEY}`, `CASHPILOT_API_KEY = ${KEY}`, `Api-Key : "${KEY}"`, `export CASHPILOT_API_KEY='${KEY}'`,
  `- CASHPILOT_API_KEY: "${KEY}"`, `{"apiKey": "${KEY}"}`, `docker run -e CASHPILOT_API_KEY=${KEY} image`, `CASHPILOT_TOKEN=${KEY}`, `client_secret=${KEY}`, `Password: ${KEY}`,
  `CASHPILOT_API_KEY=${KEY}\r\nTZ=UTC`, `CASHPILOT_API_KEY=${KEY_MASK} ${KEY}`]) refused(() => maskedSnippet(line));
for (const lines of [
  `CASHPILOT_UI_URL=http://192.168.1.10:8085\nCASHPILOT_API_KEY=${KEY_MASK}\nCASHPILOT_WORKER_NAME=attic-worker\nCASHPILOT_WORKER_URL=http://<worker-lan-ip>:8081`,
  `CASHPILOT_UI_URL=http://192.168.1.10:8085\r\nCASHPILOT_API_KEY=\r\nDevice type: mobile`,
  `CASHPILOT_API_KEY: "${KEY_MASK}"`, "CASHPILOT_UI_URL=http://token:8080\nCASHPILOT_WORKER_NAME=secret-worker",
]) assert.equal(maskedSnippet(lines), lines);

// The screens never copy a saved key themselves. bridge_check.mjs shows that every answer
// goes through the functions above.
const folder = new URL("../src/screens/", import.meta.url);
const screens = readdirSync(folder).map((name) => readFileSync(new URL(name, folder), "utf8")).join("\n");
const calls = (pattern) => (screens.match(pattern) ?? []).length;
assert.equal(calls(/clipboard/g), calls(/scope: "clipboard"/g), "no screen writes to the clipboard");
console.log("no_secrets_check: passed");
