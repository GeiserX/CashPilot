// Run it with: node scripts/run_dom_checks.mjs catalog
//
// THE RULE: the shipped window shows every service on offer, and what it cannot do yet is
// closed with the reason. The built screens run with the commands of permissions/local.toml
// and the real service files. For each provider with a referral code the Catalog row and the
// setup card open its sign-up link letter by letter, and show the code where it must be typed.
// "Not known" never looks like "runs".
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { bundle, checkPages, openPage } from "./app_page.mjs";
import { servicesDir, toService, yamlFiles } from "./real_catalog.mjs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const PERMITTED = [...read("../../permissions/local.toml").match(/^commands\.allow = \[([^\]]*)\]/m)[1].matchAll(/"(\w+)"/g)].map(([, name]) => name);
const shipped = bundle.replace(/new Set\(\[[^\]]*"get_app_state"[^\]]*\]\)/, () => `new Set(${JSON.stringify(PERMITTED)})`);
assert.notEqual(shipped, bundle);

// The list of links and codes taken from the older app.
const REFERRALS = JSON.parse(read("../../../../../tests/desktop_referrals.json"));
const CODES = Object.entries(REFERRALS).filter(([, one]) => one.code);
const every = yamlFiles(servicesDir).map((file) => toService(file, () => ""));
const offered = every.filter((one) => ["active", "beta"].includes(one.status));
const GPU = ["conflux", "ergo", "etc", "nexa", "pearl", "quai", "quantus", "ravencoin", "tari-cuckaroo29", "xelis"].map((coin) => `kryptex-${coin}`).concat("srbminer-multi");
assert.equal(CODES.length, 48);
assert.ok(offered.length > 60, `${offered.length} services`);
// The codes that no page shows, as in the older app: these services are not on offer. A
// service that leaves the offer takes its code with it, so it needs a line here.
const NOT_SHOWN = {
  gradient: "its node rewards ended in August 2025",
  iproyal: "Pawns.app ended bandwidth sharing in 2026",
  presearch: "it shut down in July 2026",
  // Only while its own file takes it off the offer.
  ...(offered.some((one) => one.slug === "repocket") ? {} : { repocket: "it ended bandwidth sharing for private persons in December 2026" }),
};
assert.deepEqual(CODES.map(([slug]) => slug).filter((slug) => !offered.some((one) => one.slug === slug)).sort(), Object.keys(NOT_SHOWN), "a code that no page shows");

function scenario({ services, view = "catalog", inUse = [], unknown = [], allUnknown = false }) {
  const runtime = { available: false, kind: "", reason: "not_implemented", nativeAvailable: false, nativeServices: null, message: "" };
  const state = { config: { firstRunComplete: true, displayCurrency: "USD", mode: "lead" }, runtime, services, deployments: [], earnings: [], notifications: [], guides: [], currencies: ["USD"],
    outdatedServices: [], workerTargets: [], inUse, inUseUnknown: unknown, inUseAllUnknown: allUnknown, notReady: ["runtime", "collectorFields", "credentialChecks"] };
  window.answers = new Proxy({}, { get: (_, name) => async () => (name === "GetAppState" ? structuredClone(state) : null) });
  const opened = [];
  window.onOpen = (url) => { opened.push(url); };
  const q = (selector) => document.querySelector(selector);
  const text = (node) => node?.textContent.replace(/\s+/g, " ").trim() ?? null;
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const find = async (selector) => {
    for (let i = 0; i < 500 && !q(selector); i++) await wait(5);
    if (!q(selector)) throw Error(`no ${selector}`);
    return q(selector);
  };
  const seen = (place) => ({
    links: [...place.querySelectorAll("[data-url]")].map((one) => one.dataset.url),
    code: [...place.querySelectorAll("[data-copy-text]")].filter((one) => one.checkVisibility()).map((one) => one.dataset.copyText),
    here: [...place.querySelectorAll("[data-here]")].map(text),
    text: text(place),
    buttons: [...place.querySelectorAll("button")].filter((one) => !one.dataset.url && !one.dataset.copyText).map(text),
    fields: place.querySelectorAll("input, select, textarea").length,
    closed: [...place.querySelectorAll("[data-not-ready]")].map(text),
  });
  (async () => {
    (await find(`.topnav [data-view="catalog"]`)).click();
    await find("[data-catalog-open]");
    const rows = {}, cards = {};
    for (const row of document.querySelectorAll("[data-catalog-open]")) rows[row.dataset.catalogOpen] = seen(row);
    for (const slug of Object.keys(rows)) {
      q('.topnav [data-view="catalog"]').click();
      (await find(`[data-catalog-open="${slug}"] [data-catalog-open-name]`)).click();
      cards[slug] = seen(await find(`[data-form-slug="${slug}"]`));
      cards[slug].next = Boolean(q("#wizard-next")) || document.querySelectorAll(".wizard-step").length !== 3;
    }
    // A click asks Rust for exactly this address.
    const button = q("[data-form-slug] [data-url]");
    button?.click();
    await wait(50);
    return { rows, cards, asked: button ? [button.dataset.url, ...opened] : [] };
  })().then((result) => { q("#result").textContent = JSON.stringify(result); }, (error) => { q("#result").textContent = JSON.stringify({ error: `${error} ${error.stack}` }); });
}
const open = async (options) => {
  const page = await openPage(scenario, options, { script: shipped });
  assert.equal(page.error, undefined);
  return page;
};
const withBuild = (services, build) => services.map((one) => ({ ...one, thisComputer: { build, arch: "arm64", builds: one.manualOnly ? ["windows", "ios"] : ["amd64"] } }));
const LATER = "Not available in this version yet. Nothing was changed.";

await checkPages("catalog DOM, the codes", { "the services on offer": offered, "the ones that are not": every.filter((one) => !offered.includes(one)) }, async (_, services) => {
  const { rows, cards, asked } = await open({ services: withBuild(services, "yes") });
  assert.deepEqual(Object.keys(rows).sort(), services.map((one) => one.slug).sort());
  assert.equal(asked[0], asked[1]);
  const mine = CODES.filter(([slug]) => rows[slug]);
  assert.ok(mine.length > 0);
  for (const [slug, { code, signup_url: url, code_entry: typed }] of mine) {
    for (const [place, one] of [["row", rows[slug]], ["card", cards[slug]]]) {
      assert.ok(one.links.includes(url), `${slug}, ${place}: ${one.links}`);
      assert.deepEqual(one.code, typed ? [typed] : [], `${slug}, ${place}`);
      assert.ok(typed ? one.text.includes(typed) : url.includes(code), `${slug}, ${place}: the code`);
    }
  }
});

const slugs = CODES.map(([slug]) => slug);
await checkPages("catalog DOM, the use", { "in use": { inUse: slugs }, "not known": { unknown: slugs }, "nothing known": { allUnknown: true } }, async (_, use) => {
  const { rows, cards } = await open({ services: withBuild(every, "yes"), ...use });
  for (const [slug, { signup_url: url }] of CODES) {
    for (const one of [rows[slug], cards[slug]]) assert.ok(!one.links.includes(url) && one.code.length === 0, `${slug}: ${one.links}`);
  }
});

const MARK = { no: "no build for this computer", other: "does not run on this computer", unknown: "not known if it runs here", gpu: "needs a graphics card" };
await checkPages("catalog DOM, this computer", { yes: "yes", no: "no", unknown: "unknown", "no answer": undefined }, async (_, build) => {
  const { rows, cards } = await open({ services: build ? withBuild(offered, build) : offered });
  for (const { slug, manualOnly, requirements, name } of offered) {
    const own = [MARK[build === "no" && manualOnly ? "other" : build ?? "unknown"]].filter(Boolean);
    assert.deepEqual(rows[slug].here, [...own, ...(requirements.gpu ? [MARK.gpu] : [])], slug);
    assert.equal(cards[slug].here.length, rows[slug].here.length, slug);
    if (own.length === 0) continue;
    const why = build === "no" && manualOnly ? `${name} does not run on this computer. It runs on Windows, iOS.` : build === "no" ? `This machine is 64-bit ARM (arm64) and ${name} publishes no build for it, only x86-64.` : `CashPilot Club could not check whether ${name} runs on this computer.`;
    assert.ok(cards[slug].here[0].startsWith(why), cards[slug].here[0]);
  }
  for (const slug of GPU) assert.ok(rows[slug]?.here.includes(MARK.gpu), slug);
});

await checkPages("catalog DOM, the setup", { "every card": offered }, async (_, services) => {
  const { rows, cards } = await open({ services: withBuild(services, "yes") });
  for (const [slug, card] of Object.entries(cards)) {
    const { manualOnly } = services.find((one) => one.slug === slug);
    assert.deepEqual({ closed: card.closed.filter((one) => one === LATER), next: card.next }, { closed: [], next: true }, slug);
    if (manualOnly) continue;
    assert.ok(card.buttons.includes("Deploy"), slug);
    assert.equal(rows[slug].buttons.length, 2, `${slug}: its name and Add`);
  }
});
