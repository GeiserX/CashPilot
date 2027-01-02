#!/usr/bin/env node
// Browser-free checks on first run's sign-up step (render/providers.ts), the
// Desktop port of the web app's onboarding step 3 (GeiserX/CashPilot
// app/routers/auth.py onboarding_signup_providers).
//
// THE RULE: a Sign up button opens the catalog's signup_url character for
// character, so the referral code survives to the click (the same rule as
// details_check.mjs). A provider with a referral link gets that link and no
// other: never a second link to its website beside it. A provider without one
// gets its website, once. The line under the list says links may carry a code.
//
// The order is the catalog's own order, the one the catalog page lists.
//
//   node scripts/providers_check.mjs      # against ./.harness-build

import { renderProvidersStep, signupProviders } from "../.harness-build/render/providers.js";
import { firstRunScreen } from "../.harness-build/render/firstrun.js";
import { setLocale, t } from "../.harness-build/render/i18n.js";
import { readdirSync, readFileSync } from "node:fs";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const rating = (grade, score, unknownCount = 0) => ({ rated: true, grade, score, unknownCount });

function svc(slug, extra = {}) {
  return {
    slug,
    name: extra.name || slug[0].toUpperCase() + slug.slice(1),
    category: "bandwidth",
    status: "active",
    website: `https://www.${slug}.example`,
    referral: { signupUrl: `https://${slug}.example/ref/CODE1`, code: "CODE1", ...(extra.referral || {}) },
    requirements: { containerProhibited: false, ...(extra.requirements || {}) },
    ratingResult: extra.ratingResult ?? rating("B", 50),
    ...Object.fromEntries(Object.entries(extra).filter(([k]) => !["referral", "requirements", "ratingResult", "name"].includes(k))),
  };
}

const dataUrls = (html) => [...html.matchAll(/data-url="([^"]*)"/g)].map((m) => m[1].replaceAll("&amp;", "&"));
const row = (html, slug) => {
  const start = html.indexOf(`data-slug="${slug}"`);
  if (start < 0) return "";
  const next = html.indexOf('class="onboarding-provider-row"', start);
  return html.slice(start, next < 0 ? undefined : next);
};

// ---------------------------------------------------------------------------
// THE RULE: the Sign up button carries signup_url verbatim.
// ---------------------------------------------------------------------------
{
  const odd = "https://dashboard.honeygain.com/ref/SERGIB4014?utm=x&b=%20y";
  const honeygain = svc("honeygain", { name: "Honeygain", website: "https://www.honeygain.com", referral: { signupUrl: odd, code: "SERGIB4014" } });
  const html = renderProvidersStep([honeygain], []);
  const urls = dataUrls(row(html, "honeygain"));
  check("THE RULE: the first link of a referral row is signup_url, character for character", urls[0] === odd, urls.join(" | "));
  check("the Sign up button never opens the bare website", !row(html, "honeygain").match(/btn-secondary[^>]*data-url="https:\/\/www\.honeygain\.com"/), row(html, "honeygain"));
  check("a provider with a referral link gets exactly one link, the referral one", urls.length === 1 && urls[0] === odd, urls.join(" | "));
  check("no link to the provider's website beside the referral link", urls.every((url) => url !== "https://www.honeygain.com"), urls.join(" | "));
  check("the disclosure is under a list with a referral link", html.includes("referral code that supports CashPilot Club at no cost to you"), html);
  check("the disclosure promises no second link", html.includes("at no cost to you.</p>"), html);
}

// THE RULE across a mixed list: every row has exactly one link; a referral row's
// link is its signup_url, a row without a code opens its website.
{
  const list = [
    svc("ref1"),
    svc("ref2", { website: "https://ref2.example/home" }),
    svc("nocode", { referral: { signupUrl: "", code: "" } }),
    svc("codeonly", { referral: { signupUrl: "", code: "X" } }),
  ];
  const html = renderProvidersStep(list, []);
  for (const s of list) {
    const urls = dataUrls(row(html, s.slug));
    const want = s.referral.code && s.referral.signupUrl ? s.referral.signupUrl : s.website;
    check(`${s.slug}: exactly one link, ${want}`, urls.length === 1 && urls[0] === want, urls.join(" | "));
  }
  check("no row offers a link without the code", !/without a referral code/i.test(html), html);
}

// A provider with no referral code: one link, its website, and no bonus.
{
  const plain = svc("plain", { referral: { signupUrl: "", code: "", bonus: { referee: "$5" } } });
  const html = renderProvidersStep([plain], []);
  const urls = dataUrls(html);
  check("no referral: Sign up opens the website", urls.length === 1 && urls[0] === "https://www.plain.example", urls.join(" | "));
  check("no referral: exactly one link, no second button", dataUrls(row(html, "plain")).length === 1, html);
  check("no referral: no bonus line", !html.includes("$5"), html);
  check("no referral anywhere: no disclosure line", !html.includes("supports CashPilot Club"), html);
}

// Code without signup_url is not a referral link either (the web's has_referral).
{
  const p = signupProviders([svc("half", { referral: { signupUrl: "", code: "X" } })], [])[0];
  check("a code without a signup_url is not a referral", p && !p.hasReferral && p.signupUrl === "https://www.half.example", JSON.stringify(p));
}

// Bonus and typed code only with a referral link.
{
  const dawn = svc("dawn", { name: "Dawn", referral: { signupUrl: "https://dawn.example/ref", code: "2QLQV97F", codeEntry: "2QLQV97F", bonus: { referee: "5,000 points", referrer: "10%" } } });
  const html = renderProvidersStep([dawn], []);
  check("the referee bonus shows with a referral", html.includes("New-user bonus with this link:") && html.includes("5,000 points"), html);
  check("the referrer's bonus never shows", !html.includes("10%"), html);
  check("a code typed by hand shows, with a Copy button", html.includes("<code>2QLQV97F</code>") && html.includes('data-copy-text="2QLQV97F"'), html);
}

// ---------------------------------------------------------------------------
// The order: the catalog's own order, as the catalog page lists it. The Go
// catalog sorts it once (catalogLess: priority first, then kind, then name);
// the step keeps it and never sorts again, by grade or anything else.
// ---------------------------------------------------------------------------
{
  const list = [
    svc("dgrade", { priority: 1, ratingResult: rating("D", 90) }),
    svc("unrated", { priority: 2, ratingResult: { rated: false, grade: "", score: 99, unknownCount: 0 } }),
    svc("retired", { status: "retired", ratingResult: rating("A", 99) }),
    svc("bhigh", { ratingResult: rating("B", 80) }),
    svc("agrade", { ratingResult: rating("A", 10) }),
    svc("blow", { ratingResult: rating("B", 40) }),
    svc("bunk", { ratingResult: rating("B", 80, 3) }),
    svc("bzz", { name: "zz", ratingResult: rating("B", 80) }),
    svc("baa", { name: "Aa", ratingResult: rating("B", 80) }),
  ];
  const active = (services) => services.filter((s) => s.status === "active").map((s) => s.slug).join(",");
  const listed = active(list);
  const order = signupProviders(list, []).map((p) => p.service.slug).join(",");
  check("the order is the catalog order, never re-sorted by grade or name", order === listed, `${order}\n      want ${listed}`);
  const reversed = [...list].reverse();
  const back = signupProviders(reversed, []).map((p) => p.service.slug).join(",");
  check("a different catalog order gives that order", back === active(reversed), back);
  const rows = [...renderProvidersStep(list, []).matchAll(/data-slug="([^"]+)"/g)].map((m) => m[1]).join(",");
  check("the rows on screen follow the catalog order", rows === listed, rows);
}

// ---------------------------------------------------------------------------
// Who is listed.
// ---------------------------------------------------------------------------
{
  const list = [
    svc("ok"),
    svc("beta", { status: "beta" }),
    svc("retired", { status: "retired" }),
    svc("broken", { status: "broken" }),
    svc("prohibited", { requirements: { containerProhibited: true } }),
    svc("walletonly", { referral: { account: false } }),
    svc("nolink", { website: "", referral: { signupUrl: "", code: "" } }),
    svc("mine", { custom: true }),
  ];
  const slugs = signupProviders(list, []).map((p) => p.service.slug).sort().join(",");
  check("active and beta only; no container ban, no wallet-only, no link-less, no custom", slugs === "beta,ok", slugs);
  check("an empty catalog draws no list and no disclosure", !renderProvidersStep([]).includes("onboarding-providers") && !renderProvidersStep(null).includes("supports CashPilot Club"));
}

// ---------------------------------------------------------------------------
// The screen: steps bar, Continue and Skip, never a modal.
// ---------------------------------------------------------------------------
{
  const html = firstRunScreen("providers", { bar: "<header></header>", path: "lead", platform: "mac", services: [svc("ok")] });
  check("the bar marks Providers as step 3 of 4", html.includes('aria-label="Step 3 of 4"') && html.includes('class="gate-step active" data-step="providers"'), html);
  check("Continue and Skip both exist", html.includes('id="providers-continue"') && html.includes('id="providers-skip"'), html);
  check("no dialog, no modal", !/<dialog|modal/i.test(html), html);
  check("the name is escaped", renderProvidersStep([svc("x", { name: "<b>X</b>" })], []).includes("&lt;b&gt;X&lt;/b&gt;"));
}

function stripTags(html) {
  let out = "";
  let inTag = false;
  for (const ch of html) {
    if (ch === "<") { inTag = true; continue; }
    if (ch === ">") { inTag = false; continue; }
    if (!inTag) out += ch;
  }
  return out;
}

const explained = renderProvidersStep([svc("risk", { ratingResult: {
  ...rating("D", 8, 5), max: 20, thinEvidence: true, summary: "D, 8 of 20, thin evidence: 5 of 10 criteria unchecked",
  topCons: [{ text: "Avoid <hosting>.", checkedOn: "2026-07-01" }],
} })], []);
const visible = stripTags(explained);
check("the grade reason and check date are readable without hover", visible.includes("Avoid &lt;hosting&gt;.") && visible.includes("checked 2026-07-01"));
check("the score and localized thin evidence appear once outside the tooltip", visible.includes("8 of 20 points") &&
  visible.includes("Thin evidence: 5 criteria unchecked.") && visible.match(/thin evidence/gi)?.length === 1);
const full = stripTags(renderProvidersStep([svc("full", { ratingResult: { ...rating("A", 19), max: 20, summary: "A, 19 of 20" } })], []));
check("full evidence without a con has no warning or date", full.includes("19 of 20 points") && !/thin evidence|checked/i.test(full));

// One form for every score in the list, whatever the evidence: a thin-evidence
// row beside a full one never reads as a second scale ("4/20" beside "C, 13 of 20").
const mixed = renderProvidersStep([
  svc("thin", { ratingResult: { ...rating("D", 4, 6), max: 20, thinEvidence: true, summary: "D, 4 of 20, thin evidence: 6 of 10 criteria unchecked" } }),
  svc("solid", { ratingResult: { ...rating("C", 13), max: 20, summary: "C, 13 of 20" } }),
], []);
const mixedText = stripTags(mixed);
check("every score in the list has the same form", mixedText.includes("4 of 20 points") && mixedText.includes("13 of 20 points") &&
  !/\d+\/\d+/.test(mixedText) && !mixedText.includes("C, 13 of 20"), mixedText);

// One visible line says what a grade is, once, above the list; none when nothing is rated.
const legend = t("rating.legend", { max: 20 });
check("the list says what a grade is, once", mixed.split(legend).length === 2 && legend.includes("A (best) to F") && legend.includes("20-point"), legend);
check("a list with no rated provider has no grade line",
  !renderProvidersStep([svc("unrated", { ratingResult: { rated: false, grade: "", score: 0, unknownCount: 0 } })], []).includes("grade-legend"));
const localeDir = new URL("../src/locales/", import.meta.url);
for (const file of readdirSync(localeDir).filter((name) => name.endsWith(".json") && name !== "en.json")) {
  setLocale(file.replace(/\.json$/, ""), JSON.parse(readFileSync(new URL(file, localeDir), "utf8")));
  const html = renderProvidersStep([svc("solid", { ratingResult: { ...rating("C", 13), max: 20, summary: "C, 13 of 20" } })], []);
  check(`in ${file} the grade line and the score are translated`, !html.includes(legend) && html.includes(t("rating.legend", { max: 20 })) &&
    html.includes(t("rating.score", { score: 13, max: 20 })) && !html.includes("13 of 20"), stripTags(html).replace(/\s+/g, " "));
}
setLocale("en");

console.log(`providers_check: ${checks - failures}/${checks} passed`);
if (failures) process.exit(1);
