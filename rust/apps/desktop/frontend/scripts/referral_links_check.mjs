#!/usr/bin/env node
// Every surface, every referral provider, both states: the links the app draws.
//
// A provider with a referral link (referral.code and referral.signup_url) is in one
// of two states that never mix, decided once by the backend (Go servicesInUse,
// AppState.inUse):
//
//   not in use: the only link to the provider is its referral signup, exactly;
//   in use:     no referral signup, and every link to the provider is an account
//               link from its catalog entry (cashout.dashboard_url,
//               daily_reward.url, support_url, device_link.url). Those fields pass
//               scripts/referral_text_lint.py in `make catalog-check`.
//
// It renders the real functions over the real catalog (services/*/*.yml), every
// referral provider, on every surface that draws a provider link: the setup card
// (signup strip, facts, daily reward), the catalog row, the first-run sign-up list,
// the disabled-account card and the device step after a deploy. Every citation must
// carry a class from citationLink()'s class map (render/citation.ts), and none may
// be a primary button. It also walks providers through not in use, in use, removed
// (with the disabled-account card cached from while it was in use) and not in use
// again, and checks the exact links at each step. A provider without a referral
// link keeps its plain link.
//
// The mutation controls at the end break the built renderers in the ways earlier
// reviews found, and each must turn the matrix red.
//
//   node scripts/referral_links_check.mjs      # against ./.harness-build

import { cpSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const BUILD = fileURLToPath(new URL("../.harness-build", import.meta.url));
const CITATION_SRC = fileURLToPath(new URL("../src/render/citation.ts", import.meta.url));
const PRIMARY = new Set(["primary", "btn-primary", "cta"]);

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

async function load(dir) {
  const at = (name) => import(pathToFileURL(join(dir, "render", name)).href);
  const [wizard, catalog, details, providers, attention, domain] = await Promise.all(
    ["wizard.js", "catalog.js", "details.js", "providers.js", "attention.js", "domain.js"].map(at),
  );
  return { ...wizard, ...catalog, ...details, ...providers, ...attention, ...domain };
}

// --- the real catalog -------------------------------------------------------------

const servicesDir = fileURLToPath(new URL("../../../../../services", import.meta.url));

/** A YAML scalar as written on one line: quotes removed, a trailing comment dropped. */
function scalar(raw) {
  let value = raw.trim();
  if (value.startsWith('"') || value.startsWith("'")) {
    const quote = value[0];
    const end = value.indexOf(quote, 1);
    return end > 0 ? value.slice(1, end) : value.slice(1);
  }
  const comment = value.search(/\s#/);
  if (comment >= 0) value = value.slice(0, comment);
  return value.trim();
}

/**
 * The fields this check needs from one service file: top-level scalars and the
 * scalars one level under referral:, cashout:, docker:, daily_reward:, device_link:
 * and mining:. Lists, folded text and deeper keys are not read.
 */
function readService(text) {
  const top = {};
  const nested = { referral: {}, cashout: {}, docker: {}, daily_reward: {}, device_link: {}, mining: {} };
  let block = "";
  for (const line of text.split("\n")) {
    if (/^\s*(#|$)/.test(line)) continue;
    const topKey = line.match(/^([a-z_]+):(.*)$/);
    if (topKey) {
      block = topKey[1];
      top[block] = scalar(topKey[2]);
      continue;
    }
    const sub = line.match(/^ {2}([a-z_]+):(.*)$/);
    if (sub && nested[block]) nested[block][sub[1]] = scalar(sub[2]);
  }
  return { top, ...nested };
}

/**
 * The env fields of one service file (docker.env), with their real label and
 * description: quoted, plain, or folded (">", "|") over the lines under it.
 */
function readEnv(text) {
  const lines = text.split("\n");
  const out = [];
  let inDocker = false;
  let inEnv = false;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (/^[a-z_]+:/.test(line)) { inDocker = line.startsWith("docker:"); inEnv = false; continue; }
    if (!inDocker) continue;
    if (/^ {2}[a-z_]+:/.test(line)) { inEnv = /^ {2}env:\s*$/.test(line); continue; }
    if (!inEnv) continue;
    const item = line.match(/^ {4}- ([a-z_]+):(.*)$/);
    const field = item || line.match(/^ {6}([a-z_]+):(.*)$/);
    if (!field) continue;
    if (item) out.push({ key: "", label: "", required: false, secret: false, description: "" });
    const entry = out[out.length - 1];
    if (!entry) continue;
    let value = field[2].trim();
    if (value === ">" || value === "|" || value === ">-" || value === "|-") {
      const body = [];
      while (i + 1 < lines.length && (/^ {8,}\S/.test(lines[i + 1]) || lines[i + 1].trim() === "")) body.push(lines[++i].trim());
      value = body.join(value.startsWith(">") ? " " : "\n").trim();
    } else {
      value = scalar(value);
    }
    if (field[1] === "secret" || field[1] === "required") entry[field[1]] = value === "true";
    else entry[field[1]] = value;
  }
  return out.filter((entry) => entry.key);
}

function yamlFiles(dir) {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return name.startsWith("_") ? [] : yamlFiles(path);
    return name.endsWith(".yml") && !name.startsWith("_") ? [path] : [];
  });
}

/** A catalog entry in the shape ListServices() returns, from one service file. */
function toService(file, registrableDomain) {
  const text = readFileSync(file, "utf8");
  const { top, referral, cashout, docker, daily_reward: reward, device_link: device, mining } = readService(text);
  const account = referral.account === "false" ? false : null;
  return {
    name: top.name || "",
    slug: top.slug || "",
    category: top.category || "other",
    status: top.status || "active",
    website: top.website || "",
    supportUrl: top.support_url || "",
    description: "",
    shortDescription: "",
    referral: {
      signupUrl: referral.signup_url || "",
      code: referral.code || "",
      codeEntry: referral.code_entry || "",
      program: null,
      bonus: { referrer: "", referee: "" },
      account,
    },
    // The real fields, so their help text is drawn as the card draws it.
    docker: { image: docker.image || "", env: readEnv(text), ports: [], volumes: [] },
    requirements: { residentialIp: true },
    cashout: { method: "redirect", dashboardUrl: cashout.dashboard_url || "", minAmount: 0, currency: "USD", notes: "" },
    dailyReward: reward.exists === "true"
      ? { exists: true, what: reward.what || "A reward", window: reward.window || "day", claim: reward.claim || "dashboard", url: reward.url || "", site: reward.site || registrableDomain(reward.url || "") }
      : undefined,
    deviceLink: device.url ? { idEnv: device.id_env || "DEVICE_ID", url: device.url, steps: "Add it." } : undefined,
    // The miner fee card on the setup card links mining.dev_fee_source.
    mining: "mining" in top
      ? { devFeePercent: mining.dev_fee_percent ? Number(mining.dev_fee_percent) : null, devFeeSource: (mining.dev_fee_source || "").startsWith("https://") ? mining.dev_fee_source : "", poolFeeNote: "" }
      : null,
    manualOnly: !docker.image && !("native" in top),
    _file: file,
  };
}

// --- reading what a surface draws -------------------------------------------------

/** Every link in the markup, in any quoting: data-url, href, and https URLs in text. */
function links(html) {
  const out = [];
  const tags = html.match(/<[a-z][^>]*>/gi) || [];
  for (const tag of tags) {
    const attr = /\b(data-url|href)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i.exec(tag);
    if (!attr) continue;
    const classAttr = /\bclass\s*=\s*(?:"([^"]*)"|'([^']*)')/i.exec(tag);
    out.push({
      url: (attr[2] ?? attr[3] ?? attr[4] ?? "").replaceAll("&amp;", "&"),
      citation: /\sdata-citation\b/i.test(tag),
      classes: (classAttr ? classAttr[1] ?? classAttr[2] : "").split(/\s+/).filter(Boolean),
    });
  }
  // Plain-text surfaces (the device step after a deploy) name their link in words.
  if (!tags.length) for (const match of html.matchAll(/https:\/\/\S+/g)) out.push({ url: match[0], citation: false, classes: [] });
  return out;
}

/** Our own guide pages, which are not the provider's. */
const OWN_SITE = /^https:\/\/geiserx\.github\.io\/CashPilot\//;

function hasReferral(service) {
  return Boolean((service.referral?.code || "").trim() && (service.referral?.signupUrl || "").trim());
}

/** The account links of a provider: pages behind its sign-in. */
function accountUrls(service) {
  return new Set(
    [service.cashout?.dashboardUrl, service.dailyReward?.url, service.supportUrl, deviceUrl(service)]
      .map((url) => (url || "").trim())
      .filter(Boolean),
  );
}

function deviceUrl(service) {
  return (service.deviceLink?.url || "").replace(/\$\{(\w+)\}/g, "X");
}

/** The non-citation links in the markup that open the provider's own site. */
function providerLinks(m, service, html) {
  const domains = new Set(
    [service.website, service.referral?.signupUrl, ...accountUrls(service)]
      .map((url) => m.registrableDomain((url || "").trim()))
      .filter(Boolean),
  );
  return links(html).filter((link) => !link.citation && !OWN_SITE.test(link.url) && domains.has(m.registrableDomain(link.url)));
}

/** Every class set citationLink() can draw, read from its class map in citation.ts. */
function citationClasses(source) {
  const map = /const CLASSES[^=]*=\s*\{([^}]*)\}/.exec(source);
  if (!map) return new Set();
  return new Set([...map[1].matchAll(/:\s*"([^"]*)"/g)].map((match) => match[1].split(/\s+/).sort().join(" ")));
}

// --- the surfaces -----------------------------------------------------------------

const runtimeOk = { available: true, nativeAvailable: true, message: "" };

/** The AppState snapshot for one slug in one state: true, false or null (unknown). */
function snapshotOf(slug, inUse) {
  return { inUse: inUse === true ? [slug] : [], inUseUnknown: inUse === null ? [slug] : [], inUseAllUnknown: false };
}

const STATE_NAMES = new Map([[false, "not in use"], [true, "in use"], [null, "unknown"]]);

/** Every surface that can draw a link to the provider, in one state. */
function surfaces(m, service, inUse, { disabled = false, deployed = inUse === true } = {}) {
  const snap = snapshotOf(service.slug, inUse);
  // Deployed and in use differ for a node whose account is not saved yet
  // (referral.account_fields): Go's eligibility decides, the renderers follow.
  const deployment = deployed && inUse !== true ? { slug: service.slug, status: "running" } : undefined;
  const out = {
    setup: m.renderWizardServiceSetup(service, {}, "desktop", null, null, null, null, null, null, {}, deployed, null, null, undefined, null, inUse),
    catalog: m.catalogRow(service, deployment, false, inUse),
    providers: m.renderProvidersStep([service], snap),
  };
  // The disabled-account card: from a collection while the service ran, and it
  // can outlive the service.
  if (disabled) {
    const items = m.attentionItems({
      runtime: runtimeOk,
      services: [service],
      deployments: [],
      earnings: [],
      producerStates: { [service.slug]: { slug: service.slug, state: "account_disabled", reasons: ["disabled"] } },
      inUse: snap,
    });
    out.disabled = m.renderAttention(items, 0, 0);
  }
  // The device step is drawn in every state: it gates itself on the state.
  if (service.deviceLink) out.device = m.deviceLinkText(service, { [service.deviceLink.idEnv]: "X" }, "", "", inUse);
  return out;
}

/**
 * What a person reads on a surface: its text and the attributes a screen reader or
 * a tooltip shows (title, aria-label, placeholder, alt, value). A link address
 * written there is a link the user can copy, so it counts like a button.
 */
function visibleText(html) {
  const attrs = [...html.matchAll(/\s(?:title|aria-label|placeholder|alt|value)\s*=\s*(?:"([^"]*)"|'([^']*)')/gi)].map((match) => match[1] ?? match[2]);
  const text = html.replace(/<[^>]*>/g, " ");
  return [text, ...attrs].join("\n").replaceAll("&quot;", '"').replaceAll("&#39;", "'").replaceAll("&amp;", "&");
}

/** True when the text holds this address as a whole URL, not as the start of a longer one. */
function mentions(text, url) {
  if (!url) return false;
  for (let at = text.indexOf(url); at >= 0; at = text.indexOf(url, at + 1)) {
    const next = text[at + url.length];
    if (next === undefined || !/[\w\/?#%=&.-]/.test(next) || (next === "." && !/\w/.test(text[at + url.length + 1] || ""))) return true;
  }
  return false;
}

/** Every violation of the three states, and of the citation rule, on one service's surfaces. */
function violations(m, service, inUse, drawn, allowed) {
  const problems = [];
  const signup = (service.referral?.signupUrl || "").trim();
  for (const [surface, html] of Object.entries(drawn)) {
    const where = `${service.slug}|${surface}|${STATE_NAMES.get(inUse)}`;
    for (const link of links(html).filter((l) => l.citation)) {
      const set = [...link.classes].sort().join(" ");
      if (!allowed.has(set) || link.classes.some((name) => PRIMARY.has(name))) problems.push(`${where}: a citation drawn with class "${set}"`);
    }
    if (!hasReferral(service)) continue;
    const urls = providerLinks(m, service, html).map((link) => link.url);
    const text = visibleText(html);
    const accounts = accountUrls(service);
    if (inUse === true) {
      for (const url of urls) {
        if (url === signup) problems.push(`${where}: in use, but shows the referral signup ${url}`);
        else if (!accounts.has(url)) problems.push(`${where}: in use, ${url} is not one of its account links`);
      }
      if (mentions(text, signup)) problems.push(`${where}: in use, but the referral signup ${signup} is on the page`);
    } else if (inUse === false) {
      const stray = [...new Set(urls.filter((url) => url !== signup))];
      if (stray.length) problems.push(`${where}: not in use, links beside the referral signup: ${stray.join(" , ")}`);
      if (surface === "setup" && !urls.includes(signup)) problems.push(`${where}: not in use, the referral signup is missing`);
      for (const url of accounts) if (url !== signup && mentions(text, url)) problems.push(`${where}: not in use, but the account link ${url} is on the page`);
    } else {
      if (urls.length) problems.push(`${where}: unknown, but links to the provider: ${[...new Set(urls)].join(" , ")}`);
      for (const url of [signup, ...accounts]) if (mentions(text, url)) problems.push(`${where}: unknown, but ${url} is on the page`);
    }
  }
  return problems;
}

// --- the matrix -------------------------------------------------------------------

async function matrix(m, catalog, citationSource) {
  const allowed = citationClasses(citationSource);
  const problems = [];
  if (!allowed.size) problems.push("citation.ts: no class map found, so no citation can be checked");
  for (const service of catalog) {
    for (const inUse of [false, true, null]) {
      problems.push(...violations(m, service, inUse, surfaces(m, service, inUse, { disabled: true }), allowed));
    }
  }
  return problems;
}

/** The exact provider links of each surface, per step: not in use, in use, unknown, removed, not in use. */
const WALK = ["not in use", "in use", "unknown", "removed", "not in use again"];
/** JSON with sorted keys, so two walks compare by content, not key order. */
function canon(value) {
  return JSON.stringify(value, (_, v) => v && typeof v === "object" && !Array.isArray(v) ? Object.fromEntries(Object.entries(v).sort()) : v);
}

function walk(m, service) {
  const steps = [false, true, null, false, false];
  // The disabled-account card is cached from the collection while the service ran:
  // it is there from the in-use step on, also after the removal.
  return steps.map((inUse, index) => {
    const drawn = surfaces(m, service, inUse, { disabled: index >= 1 && index <= 3 });
    return Object.fromEntries(Object.entries(drawn).map(([surface, html]) => [surface, [...new Set(providerLinks(m, service, html).map((l) => l.url))].sort()]));
  });
}

/**
 * A node that runs before it is on an account (MystNodes): not deployed, deployed
 * with the account empty (not in use: Go's servicesInUse), the account saved (in
 * use), removed, not in use. The disabled card needs a collection, so a saved account.
 */
const NODE_STEPS = [
  { deployed: false, inUse: false, disabled: false },
  { deployed: true, inUse: false, disabled: false },
  { deployed: true, inUse: true, disabled: true },
  { deployed: false, inUse: false, disabled: true },
  { deployed: false, inUse: false, disabled: false },
];

function nodeWalk(m, service) {
  return NODE_STEPS.map(({ deployed, inUse, disabled }) => {
    const drawn = surfaces(m, service, inUse, { disabled, deployed });
    return Object.fromEntries(Object.entries(drawn).map(([surface, html]) => [surface, [...new Set(providerLinks(m, service, html).map((l) => l.url))].sort()]));
  });
}

function expectedNodeWalk(service) {
  const [off, on, , removed] = expectedWalk(service);
  return [off, off, on, removed, off];
}

function expectedWalk(service) {
  const signup = [service.referral.signupUrl.trim()];
  const listed = service.status === "active" || service.status === "beta";
  // The catalog row offers the signup as Sign up or Visit; the first-run list only
  // providers with an account to create.
  const off = { setup: signup, catalog: signup, providers: listed && service.referral.account !== false ? signup : [] };
  // The device step is drawn in every state and is empty unless in use.
  if (service.deviceLink) off.device = [];
  const on = {
    setup: [...new Set([service.cashout.dashboardUrl, service.dailyReward?.url].filter(Boolean))].sort(),
    catalog: [],
    providers: [],
    disabled: service.supportUrl ? [service.supportUrl] : [],
  };
  if (service.deviceLink) on.device = [deviceUrl(service)];
  // Unknown: no link to the provider anywhere, the cached disabled card included.
  const unknown = Object.fromEntries(Object.keys(on).map((surface) => [surface, []]));
  return [off, on, unknown, { ...off, disabled: [] }, off];
}

const { registrableDomain } = await import(pathToFileURL(join(BUILD, "render", "details.js")).href);
const files = yamlFiles(servicesDir);
const catalog = files.map((file) => toService(file, registrableDomain)).filter((service) => service.slug && service.name);
const withReferral = catalog.filter(hasReferral);
const citationSource = readFileSync(CITATION_SRC, "utf8");
const real = await load(BUILD);

// The reader must have read the catalog, or every check below passes on nothing.
check("the catalog was read", catalog.length >= 50 && catalog.length === files.length, `${catalog.length} services from ${files.length} files`);
const honeygain = catalog.find((service) => service.slug === "honeygain");
check(
  "the reader gets a known referral link character for character",
  honeygain?.referral.signupUrl === "https://dashboard.honeygain.com/ref/SERGIB4014" && honeygain?.referral.code === "SERGIB4014",
  JSON.stringify(honeygain?.referral),
);
check("the catalog has referral links to check", withReferral.length >= 20, `${withReferral.length} with a referral link`);
check("citation.ts has a class map", citationClasses(citationSource).size >= 2, [...citationClasses(citationSource)].join(" | "));

const found = await matrix(real, catalog, citationSource);
check("every surface of every provider keeps the two states apart", found.length === 0, found.slice(0, 40).join("\n      "));

// A positive control: in use, the HTML does hold account links, so the rule can fail.
const hgInUse = surfaces(real, honeygain, true, { disabled: true });
check("in use, Honeygain's setup card shows its dashboard", providerLinks(real, honeygain, hgInUse.setup).some((l) => l.url === honeygain.cashout.dashboardUrl), hgInUse.setup.slice(0, 300));
const iproyal = catalog.find((service) => service.slug === "iproyal");
check("IPRoyal has a referral link and a support page, for the disabled card", hasReferral(iproyal) && Boolean(iproyal.supportUrl));
const ipInUse = surfaces(real, iproyal, true, { disabled: true });
check("the disabled card draws its contact while in use", providerLinks(real, iproyal, ipInUse.disabled).some((l) => l.url === iproyal.supportUrl), ipInUse.disabled.slice(0, 300));

for (const slug of ["honeygain", "earnapp", "proxybase-xyz", "mysterium", "iproyal"]) {
  const service = catalog.find((s) => s.slug === slug);
  const seen = walk(real, service);
  const want = expectedWalk(service);
  WALK.forEach((step, i) => {
    check(`${slug} ${step}: exactly the expected links`, canon(seen[i]) === canon(want[i]), `got ${JSON.stringify(seen[i])}\n      want ${JSON.stringify(want[i])}`);
  });
}

// A deployed node with its account empty keeps the signup; the saved account swaps it.
const mysterium = catalog.find((s) => s.slug === "mysterium");
// The marker stays in Go (json:"-"): the frontend only ever sees AppState.inUse.
const nodeFields = readService(readFileSync(files.find((file) => file.endsWith("/mysterium.yml")), "utf8")).referral.account_fields;
check("MystNodes names its account fields", nodeFields === "[email, password]", nodeFields);
const nodeSeen = nodeWalk(real, mysterium);
const nodeWant = expectedNodeWalk(mysterium);
["not deployed", "deployed, account empty", "account saved", "removed", "not in use again"].forEach((step, i) => {
  check(`mysterium ${step}: exactly the expected links`, canon(nodeSeen[i]) === canon(nodeWant[i]), `got ${JSON.stringify(nodeSeen[i])}\n      want ${JSON.stringify(nodeWant[i])}`);
});

// Field help shows in every state, in use too, so a referral link in it shows its
// words and no address (render/fields.ts). The signup section draws the referral
// link instead, and it must keep the URL exactly as the catalog has it: its code
// often sits in a query ("?ref=") and a URL may hold "%", which a plain-address
// pattern refuses, so a stricter check there would drop the referral link and its
// earnings without a sound.
const escapeText = (value) => value.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;");
const queryOrPercent = withReferral.filter((service) => /[?%]/.test(service.referral.signupUrl.trim()));
check("some catalog referral URLs hold a ? or %, so the field-help check below can fail", queryOrPercent.length > 0, `${queryOrPercent.length}`);
for (const service of withReferral) {
  const signup = service.referral.signupUrl.trim();
  const withField = { ...service, docker: { ...service.docker, image: service.docker.image || "example@sha256:abc",
    env: [{ key: "REF_KEY", label: "Key", required: true, secret: false, description: `Sign up with <a href="${escapeText(signup)}">this link</a> to get the key.` }] } };
  for (const inUse of [false, true]) {
    const html = surfaces(real, withField, inUse).setup;
    const state = inUse ? "in use" : "not in use";
    check(`field help, ${state}: ${service.slug} shows no referral address`, !html.includes(escapeText(`this link (${signup})`)), signup);
    check(`field help, ${state}: ${service.slug} keeps the link's words`, html.includes("this link"), signup);
  }
  check(`signup: ${service.slug} keeps its referral link unchanged beside that field help`,
    providerLinks(real, withField, surfaces(real, withField, false).setup).some((link) => link.url === signup), signup);
}

// The other catalog prose (credential hint, disclosure facts, daily reward) shows in
// every state too, so the same holds there: its referral link keeps its words and
// shows no address. Drawn straight from details.ts, in every state.
for (const service of withReferral) {
  const signup = service.referral.signupUrl.trim();
  const prose = `Get it from <a href="${escapeText(signup)}">this link</a> first.`;
  const withProse = { ...service,
    collector: { ...(service.collector || {}), credentialHint: prose },
    disclosure: { sells: prose, thirdPartyTraffic: prose, ispRisk: prose, accountRules: prose },
    dailyReward: { exists: true, what: prose, how: prose, window: "day", claim: "dashboard", url: "", site: "" } };
  const drawn = [
    ["credential hint", real.credentialHint(withProse)],
    ["disclosure facts", JSON.stringify(real.disclosureFacts(withProse))],
    ...[false, true, null].map((inUse) => [`daily reward (${inUse})`, real.dailyRewardBlock(withProse, inUse)]),
  ];
  for (const [where, html] of drawn) {
    check(`prose, ${where}: ${service.slug} shows no referral address`, !html.includes(signup) && !html.includes(escapeText(signup)), html.slice(0, 200));
    check(`prose, ${where}: ${service.slug} keeps the link's words`, html.includes("this link"), html.slice(0, 200));
  }
}

// No read at all (a caller with no snapshot, an AppState missing inUse) is unknown,
// never "not in use": no referral signup on the catalog, the sign-up list or the card.
{
  const signupsShown = (html) => withReferral.filter((service) => html.includes(escapeText(service.referral.signupUrl.trim())));
  for (const snapshot of [undefined, null, {}, { inUse: null }, { inUseUnknown: [] }]) {
    const table = real.renderCatalogTable(withReferral, [], [], snapshot);
    check(`no read (${JSON.stringify(snapshot)}): every slug is unknown`, withReferral.every((s) => real.useStateOf(snapshot, s.slug) === null));
    check(`no read (${snapshot}): the catalog shows no referral signup`, signupsShown(table).length === 0, signupsShown(table).map((s) => s.slug).join(","));
    const list = real.signupProviders(withReferral, snapshot).filter((p) => withReferral.some((s) => s.slug === p.service.slug));
    check(`no read (${snapshot}): the sign-up list offers no referral provider`, list.length === 0, list.map((p) => p.service.slug).join(","));
  }
  const mysterium = withReferral.find((s) => s.slug === "mysterium");
  for (const snapshot of [{}, { inUse: null }]) {
    const first = real.renderProvidersStep([mysterium], snapshot);
    check(`no read (${JSON.stringify(snapshot)}): the first-run list offers no MystNodes signup`, !first.includes(escapeText(mysterium.referral.signupUrl.trim())), first.slice(0, 200));
  }
  // A catalog row drawn with no state at all: neither the signup nor the code to type.
  const rows = withReferral.map((service) => real.catalogRow(service, undefined, false)).join("");
  check("no read: a catalog row with no state shows no referral signup", signupsShown(rows).length === 0, signupsShown(rows).map((s) => s.slug).join(","));
  const coded = withReferral.filter((service) => (service.referral.codeEntry || "").trim());
  const codesShown = coded.filter((service) => real.catalogRow(service, undefined, false).includes("data-copy-text"));
  check("no read: a catalog row with no state shows no code to type", coded.length > 0 && codesShown.length === 0, `${codesShown.map((s) => s.slug).join(",")} of ${coded.length}`);
  const notInUseRows = withReferral.map((service) => real.catalogRow(service, undefined, false, false)).join("");
  check("CONTROL: not in use, every catalog row shows its referral signup", signupsShown(notInUseRows).length === withReferral.length, `${signupsShown(notInUseRows).length}/${withReferral.length}`);
  check("CONTROL: not in use, a coded row shows its code", coded.every((service) => real.catalogRow(service, undefined, false, false).includes("data-copy-text")));
  const card = withReferral.map((service) => real.renderWizardServiceSetup(service)).join("");
  check("no read: the setup card shows no referral signup", signupsShown(card).length === 0, signupsShown(card).map((s) => s.slug).join(","));
  const known = real.renderCatalogTable(withReferral, [], [], []);
  check("an empty read (nothing in use) still shows the referral signups", signupsShown(known).length === withReferral.length, `${signupsShown(known).length}/${withReferral.length}`);
  check("an empty read still offers referral providers on the sign-up list", real.signupProviders(withReferral, []).length > 0);
}

// --- providers without a referral link keep their plain link ------------------------

const base = {
  category: "bandwidth",
  status: "active",
  description: "",
  shortDescription: "",
  docker: { image: "example@sha256:abc", env: [], ports: [], volumes: [] },
  requirements: { residentialIp: true },
  manualOnly: false,
};
const plainRewarded = {
  ...base,
  name: "Plain rewarded",
  slug: "fixture-plain-rewarded",
  website: "https://www.plainrewarded.example.com",
  referral: { signupUrl: "", code: "", program: false, bonus: { referrer: "", referee: "" } },
  cashout: { method: "redirect", dashboardUrl: "", minAmount: 0, currency: "USD", notes: "" },
  dailyReward: { exists: true, what: "A daily chest", window: "day", claim: "dashboard", url: "https://www.plainrewarded.example.com/chest", site: "example.com" },
};
for (const inUse of [false, true]) {
  const setup = surfaces(real, plainRewarded, inUse).setup;
  check(`no referral, ${inUse ? "in use" : "not in use"}: the website stays`, setup.includes('data-url="https://www.plainrewarded.example.com"'));
  check(`no referral, ${inUse ? "in use" : "not in use"}: the claim page stays`, setup.includes('data-url="https://www.plainrewarded.example.com/chest"'));
}

// --- mutation controls: each break of the renderers must turn the matrix red --------

const MUTATIONS = {
  "signup kept in use": ["domain.js", 'return inUse === false ? service.referral.signupUrl.trim() : "";', "return service.referral.signupUrl.trim();"],
  "unknown shows the signup": ["domain.js", 'return inUse === false ? service.referral.signupUrl.trim() : "";', 'return inUse !== true ? service.referral.signupUrl.trim() : "";'],
  "account link before use": ["domain.js", 'return service && hasReferralLink(service) && inUse !== true ? "" : link;', "return link;"],
  "unknown shows the account links": ["domain.js", 'return service && hasReferralLink(service) && inUse !== true ? "" : link;', 'return service && hasReferralLink(service) && inUse === false ? "" : link;'],
  "cached alert keeps its link": ["attention.js", "const inUse = useStateOf(input.inUse, slug);", "const inUse = true;"],
  // The device step as it was: drawn right after a deploy, always as in use.
  "device step ignores the state": ["details.js", "if (!link || !id || inUse !== true)", "if (!link || !id)",
    "const url = accountLink(service, link.url, inUse)", "const url = accountLink(service, link.url, true)"],
  "visible signup in a title": ["wizard.js", "${signupButton(service, used)}", "${signupButton(service, used)}<span title=\"${service.referral?.signupUrl}\"></span>"],
  "visible signup in the card text": ["wizard.js", "${ratingBlock(service)}", "${ratingBlock(service)}<p>Sign up at ${service.referral?.signupUrl}</p>"],
  "website fallback": ["wizard.js", '(hasReferralLink(service) ? "" : service.website)', "service.website"],
  "single-quoted account link": ["wizard.js", "${signupButton(service, used)}", "${signupButton(service, used)}<button data-url='${service.cashout?.dashboardUrl}'>Dashboard</button>"],
  "aliased dashboard link": ["wizard.js", "const used = inUse ?? null;", "const used = inUse ?? null;\n    const url = service.cashout?.dashboardUrl;\n    const aliased = url ? `<button data-url=\"${url}\">Open</button>` : \"\";"],
  "primary citation": ["citation.js", 'fee: "btn btn-ghost btn-sm"', 'fee: "btn btn-primary btn-sm"'],
};
// The alias needs a place on the card to land.
const ALIAS_SITE = ["wizard.js", "${referralNote(service, used)}", "${referralNote(service, used)}${aliased}"];
const sample = ["honeygain", "earnapp", "proxybase-xyz", "mysterium", "kryptex-xmr", "iproyal"].map((slug) => catalog.find((s) => s.slug === slug)).filter(Boolean);
check("the controls have real providers to draw", sample.length === 6, sample.map((s) => s.slug).join(","));
for (const [name, [file, old, replacement, ...more]] of Object.entries(MUTATIONS)) {
  const dir = mkdtempSync(join(tmpdir(), "cp-matrix-"));
  try {
    cpSync(BUILD, dir, { recursive: true });
    const path = join(dir, "render", file);
    let source = readFileSync(path, "utf8");
    check(`control "${name}" still applies`, source.split(old).length === 2, `${file}: ${old}`);
    source = source.replace(old, replacement);
    for (let i = 0; i < more.length; i += 2) {
      check(`control "${name}" still applies (${i / 2 + 2})`, source.split(more[i]).length === 2, `${file}: ${more[i]}`);
      source = source.replace(more[i], more[i + 1]);
    }
    if (name === "aliased dashboard link") source = source.replace(ALIAS_SITE[1], ALIAS_SITE[2]);
    writeFileSync(path, source);
    let citation = citationSource;
    if (file === "citation.js") citation = citation.replace(old, replacement);
    const broken = await load(dir);
    const red = await matrix(broken, sample, citation);
    check(`control "${name}" turns the matrix red`, red.length > 0);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

// Negative controls for the node step: a deploy alone counting as in use must
// change what the deployed-with-no-account step draws.
const NODE_MUTATIONS = {
  "wizard: a deploy alone counts as in use": ["wizard.js", "const used = inUse ?? null;", "const used = inUse || Boolean(deployed);"],
  "catalog row: a deploy alone counts as in use": ["catalog.js", "const signupUrl = signupLink(service, inUse);", "const signupUrl = signupLink(service, inUse || deployed);"],
};
for (const [name, [file, old, replacement]] of Object.entries(NODE_MUTATIONS)) {
  const dir = mkdtempSync(join(tmpdir(), "cp-matrix-"));
  try {
    cpSync(BUILD, dir, { recursive: true });
    const path = join(dir, "render", file);
    const source = readFileSync(path, "utf8");
    check(`control "${name}" still applies`, source.split(old).length === 2, `${file}: ${old}`);
    writeFileSync(path, source.replace(old, replacement));
    const broken = await load(dir);
    const step = nodeWalk(broken, mysterium)[1];
    check(`control "${name}" turns the node step red`, canon(step) !== canon(nodeWant[1]), JSON.stringify(step));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

console.log(`${checks - failures}/${checks} referral link checks passed (${catalog.length} catalog services, ${withReferral.length} with a referral link)`);
if (failures) process.exit(1);
