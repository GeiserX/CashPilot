#!/usr/bin/env node
// Browser-free checks on Settings > Environment Variables.
//
// THE RULE: a setting the backend marks Secret (the fleet API key, the pairing
// key) never reaches the rendered HTML in clear text. The row shows that a value
// is saved, lets the user type a replacement, and saving the form with the field
// left untouched keeps the saved value.
//
//   node scripts/settings_render_check.mjs      # against ./.harness-build

import { holdsSetting, renderEnvSetting, renderSupportLine, SUPPORT_LINKS, settingField, settingsSaveValues } from "../.harness-build/render/settings.js";
import { setLocale } from "../.harness-build/render/i18n.js";
import { readdirSync, readFileSync } from "node:fs";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

function setting(overrides = {}) {
  return {key: "hostnamePrefix", label: "Hostname Prefix", value: "cashpilot", source: "Config", secret: false, readOnly: false, help: "", ...overrides};
}

// The settings Rust marks secret: saved says that a value is stored, value is empty.
const secrets = [
  setting({key: "upstreamKey", label: "Pairing key", value: "", saved: true, secret: true}),
  setting({key: "fleetApiKey", label: "Fleet API Key", value: "", saved: true, secret: true, readOnly: true}),
];

for (const item of secrets) {
  const html = renderEnvSetting(item);
  const wrong = renderEnvSetting({...item, value: "example-key"});
  check(`${item.key}: a value that comes all the same is not drawn`, !wrong.includes("example-key"), wrong);
  check(`${item.key}: the input is a password field`, /<input[^>]*type="password"/.test(html), html);
  check(`${item.key}: the input has no value attribute`, !/<input[^>]*\svalue="/.test(html), html);
  check(`${item.key}: the row says a value is saved`, /Saved/.test(html), html);
}

const pairing = renderEnvSetting(secrets[0]);
check("an editable secret has a show/hide toggle", /<button type="button"[^>]*data-secret-toggle[^>]*>Show<\/button>/.test(pairing), pairing);
check("an editable secret can be removed", /data-secret-clear/.test(pairing), pairing);
check("an editable secret posts under its SaveSettings key", /data-setting="upstreamKey"/.test(pairing), pairing);
check("an editable secret says how to keep it", /leave (it )?blank to keep/i.test(pairing), pairing);

const fleet = renderEnvSetting(secrets[1]);
check("a read-only secret can be copied", /data-secret-copy="fleetApiKey"/.test(fleet), fleet);
check("a read-only secret offers no replace box", !/data-setting=/.test(fleet) || /readonly/.test(fleet), fleet);

const unset = renderEnvSetting(setting({key: "upstreamKey", label: "Pairing key", value: "", saved: false, secret: true}));
check("an empty secret does not claim to be saved", !/Saved/.test(unset), unset);
check("an empty secret offers nothing to remove", !/data-secret-clear/.test(unset), unset);

// Without an answer from Rust the row says so. "Not set" would be a wrong claim.
for (const readOnly of [true, false]) {
  const unknown = renderEnvSetting(setting({key: "upstreamKey", label: "Pairing key", value: "", secret: true, readOnly}));
  check("a secret that could not be read says so", unknown.includes("Could not be read") && !unknown.includes("Not set"), unknown);
  check("a secret that could not be read offers no copy and no removal", !/data-secret-(copy|clear)/.test(unknown), unknown);
}

// A plain setting still shows its value, so the change did not hide everything.
const plain = renderEnvSetting(setting());
check("a plain setting still shows its value", plain.includes('value="cashpilot"') && !plain.includes('type="password"'), plain);

// Saving: an untouched secret is left out, so the backend keeps the saved one.
const field = (overrides) => ({name: "upstreamKey", value: "", readOnly: false, secret: true, clear: false, ...overrides});
check("an untouched secret is not sent", !("upstreamKey" in settingsSaveValues([field({})])));
check("a typed secret is sent", settingsSaveValues([field({value: "new-key"})]).upstreamKey === "new-key");
check("a removed secret is sent empty", settingsSaveValues([field({clear: true})]).upstreamKey === "");
for (const [name, clear] of [["earnfmSupabaseAnonKey", "clearEarnfmSupabaseAnonKey"], ["repocketFirebaseKey", "clearRepocketFirebaseKey"]]) {
  check(`${name}: Remove sends the name that clears it`, JSON.stringify(settingsSaveValues([field({name, clear: true})])) === JSON.stringify({[clear]: "true"}));
  check(`${name}: a box left empty is not sent`, Object.keys(settingsSaveValues([field({name})])).length === 0);
}
check("a read-only field is not sent", !("x" in settingsSaveValues([field({name: "x", value: "v", readOnly: true})])));
check("an empty plain field is still sent", settingsSaveValues([field({name: "upstreamUrl", secret: false})]).upstreamUrl === "");

// A plain field is drawn with the value it holds, and Save leaves it out while it
// still holds that value. Otherwise a form drawn before a leave in the "How this
// computer runs" card sends the old server address back, which joins the server
// again with no key and stops collection.
check("a plain setting records the value it was drawn with", plain.includes('data-initial="cashpilot"'), plain);
const plainField = (overrides) => field({name: "upstreamUrl", secret: false, ...overrides});
check("leave, then Save: the stale server address is not sent",
  !("upstreamUrl" in settingsSaveValues([plainField({value: "http://old.example:8080", initial: "http://old.example:8080"})])));
check("join, then Save before Continue: the empty address and the hub are not sent", (() => {
  const v = settingsSaveValues([plainField({value: "", initial: ""}), plainField({name: "fleetServerEnabled", value: "true", initial: "true"})]);
  return !("upstreamUrl" in v) && !("fleetServerEnabled" in v);
})());
check("an edited plain field is sent", settingsSaveValues([plainField({value: "http://new.example:8080", initial: "http://old.example:8080"})]).upstreamUrl === "http://new.example:8080");
check("a plain field cleared by hand is sent empty", settingsSaveValues([plainField({value: "", initial: "http://old.example:8080"})]).upstreamUrl === "");
check("an untouched secret is still left out next to an untouched plain field", Object.keys(settingsSaveValues([field({}), plainField({value: "a", initial: "a"})])).length === 0);

// The wiring between the two: Save reads each drawn input with settingField. The
// input below is the one renderEnvSetting draws, parsed the way a browser would
// expose it, so a read that drops data-initial sends an untouched field again.
function drawnInput(html) {
  const tag = html.match(/<input\b[^>]*>/)?.[0] || "";
  const attrs = {};
  for (const [, name, quoted] of tag.matchAll(/\s([\w-]+)(?:="([^"]*)")?/g)) {
    attrs[name] = (quoted ?? "").replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&");
  }
  const dataset = {};
  for (const [name, value] of Object.entries(attrs)) {
    if (name.startsWith("data-")) dataset[name.slice(5).replace(/-(\w)/g, (_, c) => c.toUpperCase())] = value;
  }
  return {value: attrs.value ?? "", readOnly: "readonly" in attrs, dataset, hasAttribute: (name) => name in attrs};
}
const address = setting({key: "upstreamUrl", label: "CashPilot Club server", value: 'http://old.example:8080/?a="b"&c'});
const untouched = drawnInput(renderEnvSetting(address));
check("Save: a field drawn with a value and left unchanged is not sent", !("upstreamUrl" in settingsSaveValues([settingField(untouched)])), JSON.stringify(settingField(untouched)));
const edited = drawnInput(renderEnvSetting(address));
edited.value = "http://new.example:8080";
check("Save: an edited field is sent", settingsSaveValues([settingField(edited)]).upstreamUrl === "http://new.example:8080", JSON.stringify(settingField(edited)));
const typedSecret = drawnInput(renderEnvSetting(secrets[0]));
typedSecret.value = "new-key";
check("Save: a typed secret is read as a secret and sent", (() => {
  const f = settingField(typedSecret);
  return f.secret && f.name === "upstreamKey" && settingsSaveValues([f]).upstreamKey === "new-key";
})(), JSON.stringify(settingField(typedSecret)));
check("Save: an untouched secret box is not sent", Object.keys(settingsSaveValues([settingField(drawnInput(renderEnvSetting(secrets[0])))])).length === 0);

// Save without an answer: what a later read must hold before the page says Saved.
const after = (key, more) => [setting({ key, ...more })];
const holds = (name, value, key, more) => holdsSetting(after(key, more), name, value);
check("Check again: a plain setting is saved when the read holds its value", holds("timezone", "UTC", "timezone", { value: "UTC" }) && !holds("timezone", "UTC", "timezone", { value: "CET" }));
for (const [name, typed, stored, other] of [
  ["displayCurrency", " eur ", "EUR", "USD"], ["hostnamePrefix", " attic ", "attic", "Attic"], ["isolation", "Off", "off", "auto"], ["isolation", "", "auto", "on"],
  ["fleetServerEnabled", "TRUE", "true", "false"], ["driftWarnings", "No", "false", "true"], ["updateCheck", "on", "true", "false"], ["proxiedOnly", "0", "false", "true"],
  ["earnerSecrets", "ENV", "env", "file"], ["fleetPort", "08090", "8090", "8091"], ["fleetPort", "80a", "80", "80"], ["collectIntervalMinutes", "+60", "60", "6"], ["miners", "10.0.0.5 ", "10.0.0.5", ""],
]) {
  const read = (value) => holds(name, typed, name, { value });
  check(`Check again: ${name} "${typed}" is compared as Rust stores it`, read(stored) === (typed !== "80a") && !read(other), [read(stored), read(other)]);
}
check("Check again: a typed key is never told as saved", !holds("upstreamKey", "new", "upstreamKey", { value: "", secret: true, saved: true }));
for (const [name, value, key] of [["upstreamKey", "", "upstreamKey"], ["clearEarnfmSupabaseAnonKey", "true", "earnfmSupabaseAnonKey"], ["clearRepocketFirebaseKey", "true", "repocketFirebaseKey"]]) {
  const read = (saved) => holds(name, value, key, { value: "", secret: true, saved });
  check(`Check again: ${name} is removed only when the read says so`, read(false) && !read(true) && !read(undefined), [read(false), read(true), read(undefined)]);
}

// The support line: one sentence, two buttons the shell opens in the browser,
// in the user's language, with nothing else drawn around it.
const support = renderSupportLine();
const urls = [...support.matchAll(/data-url="([^"]+)"/g)].map((m) => m[1]);
check("Support: the line links GitHub Sponsors and Buy Me a Coffee, nothing else", JSON.stringify(urls) === JSON.stringify([SUPPORT_LINKS.sponsors, SUPPORT_LINKS.coffee]), support);
check("Support: the sentence is drawn, not its key", support.includes("CashPilot Club") && !support.includes("main.settings.support") && !support.includes("{sponsors}"), support);
check("Support: the links are buttons, not raw text", (support.match(/<button class="footer-link"/g) || []).length === 2, support);
check("Support: a single paragraph, no card", support.startsWith("<p ") && !support.includes("<section"), support);
const es = JSON.parse(readFileSync(new URL("../src/locales/es.json", import.meta.url), "utf8"));
setLocale("es", es);
const supportEs = renderSupportLine();
check("Support: the line follows the chosen language", supportEs.includes("Apóyalo") && (supportEs.match(/data-url=/g) || []).length === 2, supportEs);
setLocale("en", {});

// "the data folder" as each language's help says it. A new language needs its words here.
const DATA_FOLDER = {
  ar: "المجلد data", de: "Ordner data", en: "data folder", es: "carpeta data", fil: "folder na data",
  fr: "dossier data", hi: "data फ़ोल्डर", id: "folder data", it: "cartella data", ja: "data フォルダー",
  ko: "data 폴더", nl: "map data", pl: "folderze data", "pt-BR": "pasta data", ru: "папке data",
  th: "โฟลเดอร์ data", tr: "data klasör", uk: "папці data", vi: "thư mục data", "zh-Hans": "data 文件夹",
};

// The words on their own: "metadata folder" does not name the data folder.
const names = (text, words) => new RegExp(`(?<![A-Za-z])${words}(?![A-Za-z])`).test(text);
check("the data folder check wants whole words", names("in the data folder.", "data folder") && !names("the metadata folder", "data folder") && !names("the data folders", "data folder"));

// Rust answers /metrics only to this computer and only with the fleet key
// (handle_metrics in crates/desktop-fleet/src/hub.rs), so no text may offer it to the network.
for (const file of readdirSync(new URL("../src/locales/", import.meta.url)).filter((name) => name.endsWith(".json"))) {
  const texts = JSON.parse(readFileSync(new URL(`../src/locales/${file}`, import.meta.url), "utf8"));
  const [network, metrics] = texts["go.app.settings.fleetBind.help"].split("/metrics");
  check(`${file}: the bind help names /metrics last, after the network part`, metrics !== undefined && !/LAN|локальн|局域网|المحلية/.test(metrics) && metrics.includes("API"), metrics);
  check(`${file}: the bind help still warns about the network`, network.includes("0.0.0.0"), network);
  check(`${file}: the fleet text does not offer metrics to other devices`, !/metri|métri|metryk|метрик|मेट्रिक|メトリクス|메트릭|指标|المقاييس/i.test(texts["fleet_reach.closed.howTo"]), texts["fleet_reach.closed.howTo"]);
  // The Data Directory row shows the app folder; the database is one folder deeper (data/cashpilot-desktop.db).
  const folder = DATA_FOLDER[file.replace(".json", "")];
  check(`${file}: the data directory help names the data folder`, !!folder && names(texts["go.app.settings.dataDir.help"], folder), texts["go.app.settings.dataDir.help"]);
}

if (failures > 0) {
  console.error(`\n${failures} of ${checks} settings checks FAILED`);
  process.exit(1);
}
console.log(`settings_render_check: ${checks} checks passed`);
