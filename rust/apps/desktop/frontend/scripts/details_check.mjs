#!/usr/bin/env node
// Browser-free checks on what a service card says about a provider.
//
// THE RULE that pays the bills: the signup button opens the catalog's signup_url,
// character for character. That URL carries the referral code. A link that gets
// trimmed, canonicalised, or replaced by the provider's bare front page still opens
// a working signup page, still lets the user create an account, and earns nothing —
// silently, forever. This check proves that the button does not lose the URL on the
// last hop.
//
// The other rule is about not stating things we do not know. An undocumented
// minimum renders as an em dash, never 0 ("cash out today"), and a balance is never
// counted down against a minimum in a different unit — Storj reports USD while its
// catalog minimum is in STORJ, and subtracting one from the other used to produce a
// confident "0.50 to go" out of dollars and tokens.
//
//   node scripts/details_check.mjs      # against ./.harness-build

import {
  UNKNOWN,
  composeExportControl,
  dailyRewardBlock,
  dailyRewardUrl,
  dailyRewardWindow,
  registrableDomain,
  composeSelectionExport,
  credentialHint,
  deviceLinkText,
  disclosureFacts,
  minimumIn,
  payoutFacts,
  payoutLedger,
  serviceFacts,
  referralNote,
  signupButton,
} from "../.harness-build/render/details.js";
import { catalogRow } from "../.harness-build/render/catalog.js";
import { setLocale } from "../.harness-build/render/i18n.js";
import { readFileSync } from "node:fs";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

function valueOf(facts, label) {
  return facts.find((fact) => fact.label === label)?.value;
}

const honeygain = {
  slug: "honeygain",
  name: "Honeygain",
  website: "https://www.honeygain.com",
  referral: {signupUrl: "https://dashboard.honeygain.com/ref/SERGIB4014", code: "SERGIB4014"},
  collector: {credentialHint: "Use your account email and password (same as <a href='https://dashboard.honeygain.com'>dashboard.honeygain.com</a>)."},
  payment: {methods: ["paypal", "crypto"], frequency: "On request", currency: "USD"},
  cashout: {minAmount: 20, currency: "USD"},
  disclosure: {sells: "Residential bandwidth", thirdPartyTraffic: "Yes. Other people browse through your connection."},
  manualOnly: false,
};

// ---------------------------------------------------------------------------
// THE RULE: the signup button uses signup_url verbatim.
// ---------------------------------------------------------------------------
const button = signupButton(honeygain, false);

check(
  "THE RULE: the signup button carries the catalog's signup URL character for character",
  button.includes(`data-url="${honeygain.referral.signupUrl}"`),
  button,
);

check(
  "the button does not fall back to the bare website while a referral link exists",
  !button.includes(honeygain.website),
  button,
);

check(
  "the referral code survives into the button",
  button.includes(honeygain.referral.code),
  button,
);

// Codes sit in two different places across the catalog — a path segment
// (/ref/CODE) and a query value (?aff=CODE) — and a URL that is "tidied up" loses
// only the second kind. Both shapes are checked, or a stripped query string looks
// fine against a path-segment fixture.
const traffmonetizer = {
  ...honeygain,
  slug: "traffmonetizer",
  name: "Traffmonetizer",
  website: "https://traffmonetizer.io",
  referral: {signupUrl: "https://traffmonetizer.io/?aff=2111758", code: "2111758"},
};

check(
  "THE RULE, for a code that lives in the query string: the URL reaches the button whole",
  signupButton(traffmonetizer, false).includes(`data-url="${traffmonetizer.referral.signupUrl}"`),
  signupButton(traffmonetizer, false),
);

check(
  "a code in the query string is not lost to a canonicalised link",
  signupButton(traffmonetizer, false).includes("aff=2111758"),
  signupButton(traffmonetizer, false),
);

check(
  "a service with no referral link falls back to the provider's own site",
  signupButton({...honeygain, referral: {signupUrl: "", code: ""}}, false).includes(`data-url="${honeygain.website}"`),
);

check(
  "a service with neither renders no button at all, rather than a dead one",
  signupButton({...honeygain, referral: {signupUrl: "", code: ""}, website: ""}, false) === "",
);

// ---------------------------------------------------------------------------
// A provider with no account to sign up for never offers "Create account".
// Anyone Protocol's card said "No account is needed at all" next to a Create
// account button. The catalog now says referral.account: false, read here from
// the vendored entry itself, and the button reads "Visit site" on the same URL.
// ---------------------------------------------------------------------------
const anyoneYaml = readFileSync(new URL("../../../../../services/depin/anyone-protocol.yml", import.meta.url), "utf8");
const anyoneReferral = anyoneYaml.split(/^referral:\n/m)[1].split(/^\S/m)[0];
const anyone = {
  ...honeygain,
  slug: "anyone-protocol",
  name: "Anyone Protocol",
  website: "https://anyone.io",
  referral: {
    signupUrl: anyoneReferral.match(/signup_url: "([^"]+)"/)[1],
    code: "",
    account: /^\s+account: false$/m.test(anyoneReferral) ? false : null,
  },
};
check("the vendored Anyone Protocol entry says it has no account", anyone.referral.account === false, anyoneReferral);
check(
  "no account: the button says Visit site, not Create account",
  signupButton(anyone, false).includes(">Visit site<") && !/create account|sign up/i.test(signupButton(anyone, false)),
  signupButton(anyone, false),
);
check(
  "no account: the button still opens the catalog's link",
  signupButton(anyone, false).includes(`data-url="${anyone.referral.signupUrl}"`),
  signupButton(anyone, false),
);
check(
  "CONTROL: a provider with an account keeps Create account",
  signupButton({...honeygain, referral: {...honeygain.referral, account: null}}, false).includes(">Create account<") && button.includes(">Create account<"),
  button,
);

// ---------------------------------------------------------------------------
// The credential hint: where this provider hides the token.
// ---------------------------------------------------------------------------
const hint = credentialHint(honeygain);

check(
  "the hint's words reach the card",
  hint.includes("Use your account email and password"),
  hint,
);
check(
  // Its text is the catalog's own words and shows as written; the catalog lint keeps addresses out of it.
  "beside a referral link, a plain link to the provider adds no address",
  !hint.includes("https://") && !hint.includes("(dashboard.honeygain.com"),
  hint,
);

check(
  "the catalog's markup is not injected into the app",
  !hint.includes("<a ") && !hint.includes("href="),
  hint,
);

check("a service with no hint renders nothing", credentialHint({...honeygain, collector: {credentialHint: ""}}) === "");

// Every dotted word of the text, lower-cased and without a trailing dot: a bare
// "link.repocket.com", a full https URL, an escaped or quoted one all count.
const hostsIn = (text) => text.toLowerCase().split(/[^a-z0-9.-]+/).map((word) => word.replace(/\.+$/, "")).filter(Boolean);

// A hint whose link text is not its address: the address is what the user needs,
// so it shows as escaped text, and only when it is https.
const repocketLike = {...honeygain, slug: "repocket", website: "https://repocket.com",
  referral: {...honeygain.referral, signupUrl: "https://link.repocket.com/b1zM", code: "b1zM"},
  cashout: {...honeygain.cashout, dashboardUrl: "https://app.repocket.com/dashboard/wallet"}};
const dashboardHint = credentialHint({...repocketLike, collector: {credentialHint:
  'Sign up with <a href="https://link.repocket.com/b1zM" onclick="alert(1)">this link</a> or <a href="javascript:alert(2)">"here"</a>.'}});
// The hint shows in every state, in use too, so a referral provider's names no
// address: its signup is drawn by the signup section, only while not in use.
check(
  "a hint keeps a referral link's words and shows no address",
  dashboardHint.includes("Sign up with this link or") && !hostsIn(dashboardHint).some((host) => host === "repocket.com" || host.endsWith(".repocket.com")),
  dashboardHint,
);
const bitpingHint = credentialHint({...honeygain, slug: "bitping", website: "https://bitping.com",
  referral: {signupUrl: "https://app.bitping.com", code: ""}, cashout: {dashboardUrl: "https://nodes.bitping.com/dashboard"},
  collector: {credentialHint: 'Copy it from <a href="https://nodes.bitping.com/dashboard/keys">the dashboard</a>.'}});
check(
  "without a referral link, a hint shows an address on a declared host",
  bitpingHint.includes("the dashboard (https://nodes.bitping.com/dashboard/keys)"),
  bitpingHint,
);
check(
  "a hint shows no address off the provider's own domain",
  !credentialHint({...honeygain, collector: {credentialHint: 'See <a href="https://app.repocket.com/dashboard">here</a>.'}}).includes("https://"),
);
check(
  "a hint never carries the link's markup, handler or unsafe scheme",
  !/<a\b|href=|onclick|javascript:/i.test(dashboardHint) && dashboardHint.includes("this link or &quot;here&quot;."),
  dashboardHint,
);

// ---------------------------------------------------------------------------
// Getting paid.
// ---------------------------------------------------------------------------
const bitping = { ...honeygain, cashout: { minAmount: 0.05, currency: "USD", minExclusive: true } };
const atBitpingMinimum = payoutFacts(bitping, { amount: 0.05, currency: "USD" });
check("shows Bitping's strict minimum", valueOf(atBitpingMinimum, "Minimum to cash out") === "> 0.05 USD");
check("does not claim Bitping can cash out at the boundary", valueOf(atBitpingMinimum, "Still to go") === undefined);

const repocket = {
  ...honeygain,
  payment: { ...honeygain.payment, minimumPayout: "$4 ($2 after the first payout)" },
  cashout: { minAmount: 4, minAfterFirst: 2, currency: "USD" },
};
const repocketFacts = payoutFacts(repocket, { amount: 3, currency: "USD" });
check("shows both Repocket minimums", valueOf(repocketFacts, "Minimum to cash out") === repocket.payment.minimumPayout);
check("omits the Repocket countdown without payout history", valueOf(repocketFacts, "Still to go") === undefined);

const paid = payoutFacts(honeygain);

check("the minimum is shown with the unit it is counted in", valueOf(paid, "Minimum to cash out") === "20 USD", JSON.stringify(paid));
check("the payment methods are shown", valueOf(paid, "Paid by") === "paypal, crypto");
check("the payout frequency is shown", valueOf(paid, "Paid out") === "On request");

const ocean = {
  ...honeygain,
  slug: "ocean",
  collector: { accrual: "pool" },
  cashout: { method: "auto", minAmount: 0.01048576, currency: "BTC" },
};
const oceanPayout = payoutFacts(ocean, { amount: 0.00000001, currency: "BTC" });
check("payout facts show a satoshi as unpaid", valueOf(oceanPayout, "Unpaid pool balance") === "0.00000001 BTC", oceanPayout);
check("payout facts show the exact pool threshold", valueOf(oceanPayout, "Payout terms") === "0.01048576 BTC", oceanPayout);

const supportxmr = {
  ...ocean,
  slug: "supportxmr",
  payment: { currency: "XMR", minimumPayout: "0.1 XMR (automatic), 0.01 XMR on request" },
  cashout: { method: "auto", currency: "XMR", minAmount: 0.01, notes: "The automatic threshold defaults to 0.1 XMR. An instant payout costs 0.001 XMR." },
};
const supportPayout = payoutFacts(supportxmr, { amount: 0.000000000001, currency: "XMR" });
check("SupportXMR shows both payout thresholds", valueOf(supportPayout, "Payout terms") === "0.1 XMR (automatic), 0.01 XMR on request", supportPayout);
check("SupportXMR explains the default threshold and the request fee", valueOf(supportPayout, "Payout notes") === supportxmr.cashout.notes, supportPayout);
check("SupportXMR shows one piconero as unpaid", valueOf(supportPayout, "Unpaid pool balance") === "0.000000000001 XMR", supportPayout);
check("SupportXMR counts down to the request minimum", valueOf(supportPayout, "Still to minimum payout") === "0.009999999999 XMR", supportPayout);
const supportReady = payoutFacts(supportxmr, { amount: 0.01, currency: "XMR" });
check("reaching SupportXMR's request minimum directs the user to the payout terms", valueOf(supportReady, "Still to minimum payout") === "Minimum reached. Check the pool's payout terms.", supportReady);

const herominers = {
  ...ocean,
  slug: "herominers-kas",
  payment: { currency: "KAS", minimumPayout: "1 KAS (adjustable)" },
  cashout: { method: "auto", currency: "KAS", minAmount: 1, notes: "HeroMiners pays your address automatically once you reach your chosen threshold. The lowest threshold is 1 KAS." },
};
const heroPayout = payoutFacts(herominers, { amount: 0.00000001, currency: "KAS" });
check("HeroMiners shows its adjustable payout threshold", valueOf(heroPayout, "Payout terms") === "1 KAS (adjustable)", heroPayout);
check("HeroMiners shows one sompi as unpaid", valueOf(heroPayout, "Unpaid pool balance") === "0.00000001 KAS", heroPayout);
check("HeroMiners counts down to its lowest threshold in sompi", valueOf(heroPayout, "Still to minimum payout") === "0.99999999 KAS", heroPayout);

const quantus = {
  ...ocean,
  slug: "herominers-quantus",
  payment: { currency: "QTC", minimumPayout: "0.11 QTC (adjustable)" },
  cashout: { method: "auto", currency: "QTC", minAmount: 0.11, notes: "HeroMiners pays your address automatically once you reach your chosen threshold. The lowest threshold is 0.11 QTC." },
};
const quantusPayout = payoutFacts(quantus, { amount: 0.000000000001, currency: "QTC" });
check("HeroMiners Quantus shows one pool unit as unpaid", valueOf(quantusPayout, "Unpaid pool balance") === "0.000000000001 QTC", quantusPayout);
check("HeroMiners Quantus counts down to its lowest threshold in pool units", valueOf(quantusPayout, "Still to minimum payout") === "0.109999999999 QTC", quantusPayout);

const twominers = {
  ...ocean,
  slug: "2miners-etc",
  payment: { currency: "ETC", minimumPayout: "0.1 ETC (adjustable)" },
  cashout: { method: "auto", currency: "ETC", minAmount: 0.1, notes: "2Miners pays your address automatically once you reach your chosen threshold. The lowest threshold for ETC payouts is 0.1 ETC." },
};
const twoMinersPayout = payoutFacts(twominers, { amount: 0.000000001, currency: "ETC" });
check("2Miners shows its adjustable payout threshold", valueOf(twoMinersPayout, "Payout terms") === "0.1 ETC (adjustable)", twoMinersPayout);
check("2Miners shows one pool unit as unpaid", valueOf(twoMinersPayout, "Unpaid pool balance") === "0.000000001 ETC", twoMinersPayout);
check("2Miners counts down to its lowest threshold in pool units", valueOf(twoMinersPayout, "Still to minimum payout") === "0.099999999 ETC", twoMinersPayout);

// unMineable pays in the coin the miner picks, so the catalog states no fixed minimum.
const unmineable = {
  ...ocean,
  slug: "unmineable",
  payment: { methods: ["crypto"], minimumPayout: "Set per coin by unMineable (0.03 XMR on 2026-11-26)" },
  cashout: { method: "auto", notes: "unMineable pays your address once your balance reaches the coin's payment threshold." },
};
const unMineablePayout = payoutFacts(unmineable, { amount: 0.00000001, currency: "LTC" });
check("unMineable shows its per-coin payout terms", valueOf(unMineablePayout, "Payout terms") === unmineable.payment.minimumPayout, unMineablePayout);
check("unMineable shows one unit of the chosen coin as unpaid", valueOf(unMineablePayout, "Unpaid pool balance") === "0.00000001 LTC", unMineablePayout);
const unlistedCoin = payoutFacts(unmineable, { amount: 0.00001, currency: "ADA" });
check("unMineable shows a small balance in an unlisted coin", valueOf(unlistedCoin, "Unpaid pool balance") === "0.00001 ADA", unlistedCoin);
check("unMineable has no countdown to a minimum it does not state", valueOf(unMineablePayout, "Still to minimum payout") === undefined, unMineablePayout);

const undocumented = payoutFacts({
  ...honeygain,
  payment: {methods: [], frequency: "", currency: ""},
  cashout: {minAmount: 0, currency: ""},
});

check(
  "an undocumented minimum renders as an em dash, never 0",
  valueOf(undocumented, "Minimum to cash out") === UNKNOWN,
  JSON.stringify(undocumented),
);
check("undocumented payment methods render as an em dash", valueOf(undocumented, "Paid by") === UNKNOWN);
check("an undocumented frequency renders as an em dash", valueOf(undocumented, "Paid out") === UNKNOWN);

// ---------------------------------------------------------------------------
// The unit rule: a balance is only counted down against a minimum in its own unit.
// ---------------------------------------------------------------------------
const storj = {
  ...honeygain,
  slug: "storj",
  cashout: {minAmount: 4, currency: "STORJ"},
  payment: {methods: ["crypto"], frequency: "Monthly", currency: "STORJ"},
};

check(
  "THE RULE: a USD balance is never counted down against a token minimum",
  minimumIn(storj, "USD") === null,
  `minimumIn = ${minimumIn(storj, "USD")}`,
);

check(
  "and the card says nothing about how far away the payout is, rather than something wrong",
  valueOf(payoutFacts(storj, {amount: 3.5, currency: "USD"}), "Still to go") === undefined,
  JSON.stringify(payoutFacts(storj, {amount: 3.5, currency: "USD"})),
);

check(
  "the minimum still shows in its own unit",
  valueOf(payoutFacts(storj, {amount: 3.5, currency: "USD"}), "Minimum to cash out") === "4 STORJ",
);

check(
  "matching units do count down",
  valueOf(payoutFacts(honeygain, {amount: 12.5, currency: "USD"}), "Still to go") === "7.5 USD",
  JSON.stringify(payoutFacts(honeygain, {amount: 12.5, currency: "USD"})),
);

check(
  "an entry with no declared unit is taken at face value, which is what the catalog means by omitting it",
  minimumIn({...honeygain, cashout: {minAmount: 20, currency: ""}}, "USD") === 20,
);

check(
  "a balance past the minimum says it can be cashed out now",
  valueOf(payoutFacts(honeygain, {amount: 25, currency: "USD"}), "Still to go") === "Nothing — this can be cashed out now",
);

check("an undocumented minimum is never compared against anything", minimumIn(undocumentedService(), "USD") === null);

function undocumentedService() {
  return {...honeygain, cashout: {minAmount: 0, currency: ""}};
}

// ---------------------------------------------------------------------------
// What it does with your machine.
// ---------------------------------------------------------------------------
const disclosure = disclosureFacts(honeygain);

check("the disclosure the catalog documents is shown", valueOf(disclosure, "What it sells") === "Residential bandwidth");
check(
  "an undocumented disclosure renders as an em dash, not a reassuring blank",
  valueOf(disclosure, "What it collects") === UNKNOWN && valueOf(disclosure, "Account rules") === UNKNOWN,
  JSON.stringify(disclosure),
);

// ---------------------------------------------------------------------------
// The compose export control.
// ---------------------------------------------------------------------------
const control = composeExportControl(honeygain);

check("the export button names the service it exports", control.includes(`data-compose-export="honeygain"`), control);
check(
  "every architecture a catalog image can be built for is offered, plus 'this machine'",
  ['value=""', 'value="amd64"', 'value="arm64"', 'value="arm"'].every((option) => control.includes(option)),
  control,
);
check(
  "a manually tracked service offers no compose export, because there is no container to export",
  composeExportControl({...honeygain, manualOnly: true}) === "",
);

check(
  "a custom service offers no compose export, because the backend refuses to export one",
  composeExportControl({...honeygain, slug: "custom-tau-box", custom: true}) === "",
);

const selection = composeSelectionExport([
  honeygain,
  traffmonetizer,
  {...honeygain, slug: "manual-one", manualOnly: true},
  {...honeygain, slug: "custom-tau-box", custom: true},
]);

check(
  "exporting a selection names every container service in it",
  selection.includes("honeygain") && selection.includes("traffmonetizer"),
  selection,
);

check(
  "a manually tracked service is left out of the selection, because there is no container to export",
  !selection.includes("manual-one"),
  selection,
);

check(
  "a custom service is left out of the selection, because the backend refuses the whole file with it in",
  !selection.includes("custom-tau-box"),
  selection,
);

check("the button says how many services the file will hold", selection.includes("Export all 2"), selection);

check(
  "a page with nothing exportable shows no export control",
  composeSelectionExport([{...honeygain, manualOnly: true}]) === "",
);

check(
  "a page holding only a custom service shows no export control",
  composeSelectionExport([{...honeygain, slug: "custom-tau-box", custom: true}]) === "",
);

// ---------------------------------------------------------------------------
// The referral note: next to the signup button, only for a real referral link.

const note = referralNote(honeygain, false);
check("a referral link gets the note", note.includes("Referral link:"), note);
check("the note offers no other link", !note.includes("data-url") && !note.includes("href"), note);
check(
  "a bare signup URL with no code gets no note",
  referralNote({...honeygain, referral: {signupUrl: "https://example.com/signup", code: ""}}, false) === "",
);
check("a service with no referral block gets no note", referralNote({...honeygain, referral: undefined}, false) === "");
const withBonus = referralNote({
  ...honeygain,
  referral: {...honeygain.referral, bonus: {referrer: "10%", referee: "$3 <b>on joining</b>"}},
}, false);
check("the note leads with the new user's bonus", withBonus.includes("New-user bonus with this link:") && withBonus.includes("$3"), withBonus);
check("the bonus text is escaped", !withBonus.includes("<b>") && withBonus.includes("&lt;b&gt;"), withBonus);
check("no bonus recorded, no bonus line", !note.includes("New-user bonus"), note);

// A code typed by hand (referral.code_entry): Dawn's extension and Gradient's form
// never read it from the link, so the note names it and offers a Copy button.
const dawn = {
  ...honeygain,
  slug: "dawn",
  name: "Dawn Internet",
  referral: {signupUrl: "https://dawninternet.com/?code=2QLQV97F", code: "2QLQV97F", codeEntry: "2QLQV97F"},
};
const typed = referralNote(dawn, false);
check(
  "a typed code is named next to the signup button",
  typed.includes("When Dawn Internet asks for a referral code, type <code>2QLQV97F</code>."),
  typed,
);
check("a typed code has a Copy button that copies it", /data-copy-text="2QLQV97F"[^>]*>Copy<\/button>/.test(typed), typed);
check("the typed code comes before the commission note", typed.indexOf("2QLQV97F") < typed.indexOf("Referral link:"), typed);
check("a link that carries its code asks nobody to type it", !note.includes("data-copy-text") && !note.includes("referral-code"), note);
check(
  "a catalog synced before code_entry existed renders as before",
  referralNote({...dawn, referral: {signupUrl: dawn.referral.signupUrl, code: "2QLQV97F"}}, false) ===
    referralNote({...dawn, referral: {signupUrl: dawn.referral.signupUrl, code: "2QLQV97F", codeEntry: ""}}, false) &&
    !referralNote({...dawn, referral: {signupUrl: dawn.referral.signupUrl, code: "2QLQV97F"}}, false).includes("data-copy-text"),
);
check(
  "a typed code is escaped",
  !referralNote({...dawn, referral: {...dawn.referral, codeEntry: '"><b>x'}}, false).includes("<b>x"),
);
check(
  "the Copy button is a small typed button that says what it copies",
  typed.includes('<button type="button" class="secondary compact-btn" data-copy-text="2QLQV97F" aria-label="Copy Dawn Internet&#039;s referral code 2QLQV97F"'),
  typed,
);

// The catalog row: Dawn is manual-only, so its row has only Visit, which opens the
// signup page. The code must sit beside it, or a signup from the row credits nobody.
const dawnRow = catalogRow({...dawn, manualOnly: true}, undefined, false, false);
check("a manual-only row with a typed code keeps its referral Visit", dawnRow.includes('data-url="https://dawninternet.com/?code=2QLQV97F">Visit</button>'), dawnRow);
check(
  "a manual-only row with a typed code shows the code beside Visit",
  dawnRow.indexOf(">Visit</button>") < dawnRow.indexOf('data-copy-text="2QLQV97F"') && dawnRow.includes(">Code 2QLQV97F</button>"),
  dawnRow,
);
const dockerDawnRow = catalogRow({...dawn, manualOnly: false}, undefined, false, false);
check("a Sign up row with a typed code shows the code beside Sign up", dockerDawnRow.includes(">Code 2QLQV97F</button>"), dockerDawnRow);
check("a row whose link carries its code asks nobody to type it", !catalogRow(honeygain, undefined, false, false).includes("data-copy-text"));

// ---------------------------------------------------------------------------
// The device link: after a deploy, a provider that pays a device only once its id
// is on the user's account says so, with the id and the link filled in.

const earnapp = {
  slug: "earnapp",
  deviceLink: {idEnv: "EARNAPP_UUID", url: "https://earnapp.com/r/${EARNAPP_UUID}", steps: "Open this link while signed in."},
};
const uuid = "sdk-node-" + "a".repeat(32);
const linkText = deviceLinkText(earnapp, {EARNAPP_UUID: ` ${uuid} `}, "", "", true);
check("a deploy that needs linking says so", linkText.startsWith("Link this device to your account"), linkText);
check("it carries the id", linkText.split("\n").includes(uuid), linkText);
check("and the link with the id in it", linkText.includes(`https://earnapp.com/r/${uuid}`), linkText);
check(
  "the id is URL-encoded into the link",
  deviceLinkText({deviceLink: {...earnapp.deviceLink, url: "https://x.test/${EARNAPP_UUID}"}}, {EARNAPP_UUID: "a/b"}, "", "", true).includes("https://x.test/a%2Fb"),
);
check("no id typed, nothing to link", deviceLinkText(earnapp, {EARNAPP_UUID: ""}, "", "", true) === "");
const added = deviceLinkText(earnapp, {EARNAPP_UUID: uuid}, uuid, "", true);
check("a device the deploy added asks for nothing", added.startsWith("Added to your account") && !added.includes("https://"), added);
check(
  "an added id that is not this one keeps the manual step",
  deviceLinkText(earnapp, {EARNAPP_UUID: uuid}, "other", "", true).startsWith("Link this device"),
);
const retrying = deviceLinkText(earnapp, {EARNAPP_UUID: uuid}, "", uuid, true);
check(
  "a device the app is still trying to add says so instead of the manual step, and keeps the link",
  retrying.includes("keeps trying to add it") && !retrying.includes("Open this link") && retrying.includes(`https://earnapp.com/r/${uuid}`),
  retrying,
);
check(
  "a retrying id that is not this one keeps the manual step",
  deviceLinkText(earnapp, {EARNAPP_UUID: uuid}, "", "other", true).includes("Open this link while signed in."),
);
check("a service with no device link gets nothing", deviceLinkText(honeygain, {EARNAPP_UUID: uuid}, "", "", true) === "");
check("not in use, no device step", deviceLinkText(earnapp, {EARNAPP_UUID: uuid}, "", "", false) === "");
check("in use unknown, no device step", deviceLinkText(earnapp, {EARNAPP_UUID: uuid}, "", "", null) === "");

// ---------------------------------------------------------------------------
// The payout ledger: cash-outs recorded by hand, under the service's facts.
// Port of GeiserX/CashPilot#487.

const facts = serviceFacts(honeygain, null);
check("the service facts hold a ledger slot for this service", facts.includes('data-payouts-slug="honeygain"'), facts);
check("the first render adds no input to the setup card (its inputs are the credentials)", !facts.includes("<input"), facts);
check("the slot says it is loading until the list arrives", payoutLedger(honeygain, undefined).includes("Loading cash-outs"));
const unreadableLedger = payoutLedger(honeygain, null);
check(
  "a ledger that could not be read says so, and does not say none were recorded",
  unreadableLedger.includes("could not be loaded") && !unreadableLedger.includes("None recorded"),
  unreadableLedger,
);
check("the record form is there even when the list could not be read", unreadableLedger.includes('data-record-payout="honeygain"'));
const emptyLedger = payoutLedger(honeygain, []);
check("an empty ledger says none recorded and offers the form", emptyLedger.includes("None recorded") && emptyLedger.includes("Record a cash-out"), emptyLedger);
for (const name of ["amount", "currency", "date", "method"]) {
  check(`the form asks for the ${name}`, emptyLedger.includes(`data-payout-field="${name}"`));
}
check("the currency box suggests the service's unit", emptyLedger.includes('placeholder="USD"'), emptyLedger);
const rows = payoutLedger(honeygain, [
  {id: 7, platform: "honeygain", amount: 37.54, currency: "USD", fxRateUsd: 1, method: "PayPal", paidOn: "2026-01-15", createdAt: ""},
  {id: 8, platform: "honeygain", amount: 500, currency: "MYST", fxRateUsd: null, method: "<b>x</b>", paidOn: "2025-12-01", createdAt: ""},
]);
check("each cash-out shows its day, amount, unit and method", rows.includes("2026-01-15") && rows.includes("37.54 USD · PayPal"), rows);
check("each cash-out can be removed", rows.includes('data-remove-payout="7"') && rows.includes('data-remove-payout="8"'), rows);
check("one with no rate says it is left out of the total", rows.includes("no rate for that day"), rows);
check("a priced one does not", !rows.split("data-remove-payout=\"7\"")[0].split("2026-01-15")[1].includes("no rate"), rows);
check("the method is escaped", !rows.includes("<b>x</b>") && rows.includes("&lt;b&gt;x&lt;/b&gt;"), rows);

// THE daily reward (services/_schema.yml daily_reward:). Desktop shows it and
// never claims it: the block says so, and the claim button opens only an https page
// on the provider's own domain, because fake claim sites exist.
const lucky = {
  ...honeygain,
  cashout: {...honeygain.cashout, dashboardUrl: "https://dashboard.honeygain.com/payout/request"},
  dailyReward: {
    exists: true,
    what: "Lucky Pot: a random credit prize once a day, on a day you shared at least 1 MB.",
    how: "Open the Honeygain dashboard and press Open Lucky Pot.",
    window: "day",
    claim: "dashboard",
    url: "https://dashboard.honeygain.com/",
    site: "honeygain.com",
    checked: "2026-12-09",
  },
};
const luckyBlock = dailyRewardBlock(lucky);
check("a daily reward shows its title and what it is", luckyBlock.includes("Daily reward") && luckyBlock.includes("Lucky Pot: a random credit prize"), luckyBlock);
check("a day window says once a day", luckyBlock.includes("Once a day, from 00:00 UTC"), luckyBlock);
check("it says where and how to claim", luckyBlock.includes("<dt>Where</dt><dd>On the provider&#039;s website</dd>"), luckyBlock);
check("it shows the how text", luckyBlock.includes("Open the Honeygain dashboard and press Open Lucky Pot."), luckyBlock);
// Beside a referral link the card offers no other link to the provider
// (scripts/referral_links_check.mjs), so the claim button shows only without one.
check("beside a referral link there is no claim button", !luckyBlock.includes("data-url=") && !luckyBlock.includes("Open claim page"), luckyBlock);
const luckyPlain = dailyRewardBlock({...lucky, referral: {signupUrl: "", code: ""}});
check("without a referral link the claim button opens the claim page externally", luckyPlain.includes('data-url="https://dashboard.honeygain.com/"') && luckyPlain.includes("Open claim page"), luckyPlain);
check("it says CashPilot Club never claims it", luckyBlock.includes("CashPilot Club never claims it for you"), luckyBlock);
check("the service card carries the block", serviceFacts(lucky).includes('data-daily-reward="honeygain"'), serviceFacts(lucky));
check("the terms verdict is not shown", !luckyBlock.toLowerCase().includes("auto"), luckyBlock);

const month = dailyRewardWindow({...lucky, dailyReward: {...lucky.dailyReward, window: "month"}});
check("a month window says once a month", month === "Once a month, from the 1st at 00:00 UTC", month);
const every8 = dailyRewardWindow({...lucky, dailyReward: {...lucky.dailyReward, window: "rolling", hours: 8}});
check("a rolling window counts its hours", every8 === "Every 8 hours after your last claim", every8);
const every1 = dailyRewardWindow({...lucky, dailyReward: {...lucky.dailyReward, window: "rolling", hours: 1}});
check("one hour reads as every hour", every1 === "Every hour after your last claim", every1);
check("a rolling window with no hours says nothing", dailyRewardWindow({...lucky, dailyReward: {...lucky.dailyReward, window: "rolling"}}) === "");
check("an unknown window says nothing", dailyRewardWindow({...lucky, dailyReward: {...lucky.dailyReward, window: "weekly"}}) === "");

const app = dailyRewardBlock({...lucky, dailyReward: {...lucky.dailyReward, claim: "app", url: undefined, how: undefined}});
check("an app reward says in the app and has no claim button", app.includes("<dt>Where</dt><dd>In the provider&#039;s app</dd>"), app);
check("no url, no button", !app.includes("data-url="), app);
check("no how, no how row", !app.includes("How to claim"), app);
const ext = dailyRewardBlock({...lucky, dailyReward: {...lucky.dailyReward, claim: "extension"}});
check("an extension reward says in the browser extension", ext.includes("<dt>Where</dt><dd>In the provider&#039;s browser extension</dd>"), ext);

for (const [why, url] of [
  ["another domain", "https://honeygain-claim.com/"],
  ["plain http", "http://dashboard.honeygain.com/"],
  ["a co.uk lookalike", "https://honeygain.co.uk/"],
  ["a javascript link", "javascript:alert(1)"],
]) {
  const block = dailyRewardBlock({...lucky, dailyReward: {...lucky.dailyReward, url}});
  check(`a claim link on ${why} is never offered`, dailyRewardUrl({...lucky, dailyReward: {...lucky.dailyReward, url}}) === "" && !block.includes("data-url="), block);
  check(`the reward still shows without the link on ${why}`, block.includes("Lucky Pot"), block);
}
check("registrableDomain keeps two labels", registrableDomain("https://Dashboard.Honeygain.com./x") === "honeygain.com");
check("registrableDomain refuses a registry suffix", registrableDomain("https://acme.co.uk/") === "");
check("registrableDomain refuses an IP address", registrableDomain("https://1.2.3.4/") === "" && registrableDomain("https://[2001:db8::1]/") === "" && registrableDomain("https://0x7f.1/") === "");
// Two IP addresses that share their last numbers are not one provider.
const byIp = {...lucky, website: "https://1.2.3.4/", cashout: {}, referral: {}, dailyReward: {...lucky.dailyReward, url: "https://5.6.3.4/", site: "3.4"}};
check("a claim link on another IP address is never offered", dailyRewardUrl(byIp) === "");
// The backend names the provider's own tenant of a shared host (public-suffix list);
// another tenant of the same host is not the provider.
const tenant = {...lucky, website: "https://tenant.github.io/", cashout: {}, referral: {}, dailyReward: {...lucky.dailyReward, url: "https://tenant.github.io/claim", site: "tenant.github.io"}};
check("a claim link on the provider's own tenant is offered", dailyRewardUrl(tenant) === "https://tenant.github.io/claim");
check("a claim link on another tenant is never offered", dailyRewardUrl({...tenant, dailyReward: {...tenant.dailyReward, url: "https://other.github.io/claim"}}) === "");
check("a site the provider's links are not under offers nothing", dailyRewardUrl({...tenant, website: "https://other.github.io/"}) === "");
check("no site from the backend, no button", dailyRewardUrl({...lucky, dailyReward: {...lucky.dailyReward, site: undefined}}) === "");

check("exists false shows nothing", dailyRewardBlock({...lucky, dailyReward: {exists: false, checked: "2026-12-09"}}) === "");
check("no block shows nothing", dailyRewardBlock({...lucky, dailyReward: null}) === "" && !serviceFacts(honeygain).includes("data-daily-reward"));
const markup = dailyRewardBlock({...lucky, dailyReward: {...lucky.dailyReward, what: "Pot <img src=x onerror=alert(1)>", how: "<script>x</script>Press it"}});
check("catalog text can never inject markup", !markup.includes("<img") && !markup.includes("<script"), markup);

setLocale("es", {"details.dailyReward": "Recompensa diaria", "details.dailyRewardRolling": "{hours, plural, one {Cada hora desde tu último cobro} other {Cada # horas desde tu último cobro}}"});
check("the block is translated", dailyRewardBlock(lucky).includes("Recompensa diaria"));
check("the rolling window is translated with its count", dailyRewardWindow({...lucky, dailyReward: {...lucky.dailyReward, window: "rolling", hours: 8}}) === "Cada 8 horas desde tu último cobro");
setLocale("en");

console.log(`${checks - failures}/${checks} checks passed`);
if (failures > 0) process.exit(1);
