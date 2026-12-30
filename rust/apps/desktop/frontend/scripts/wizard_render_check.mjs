#!/usr/bin/env node
// Browser-free checks on the HTML the wizard's credential form actually renders.
//
// scripts/fields_check.mjs already proves the right LIST of credentials is chosen.
// This file proves the list survives the trip into markup, which is where the
// damage a user can see actually happens:
//
//   1. EVERY FIELD GETS AN INPUT, AND EVERY INPUT CARRIES data-wizard-env.
//      readWizardForm() and hydrateWizardForm() both select on that attribute, so an
//      input without it is typed into, reads as saved, and is silently discarded.
//   2. A SECRET IS MASKED. type="text" on a password puts it on screen in plain
//      sight, in a window people screen-share while setting a provider up.
//   3. A {hostname} DEFAULT IS EXPANDED. Shipping the literal token names the
//      device "cashpilot-{hostname}" in the provider's dashboard forever.
//   4. REQUIRED IS MARKED. The asterisk is the only thing telling someone which
//      boxes they cannot leave empty before Deploy.
//   5. NO CREDENTIAL VALUE IS EVER WRITTEN INTO THE MARKUP. This function is not
//      given the saved credentials and must not grow a path to them: saved values
//      arrive later, through the DOM, in hydrateWizardForm().
//
// The services below are the real catalog entries (services/bandwidth/*.yml) plus the
// backend's collector fields (internal/collectors/fields.go), because the interesting
// cases are real: Honeygain has the {hostname} default and an optional field, and
// Repocket's collector needs an account password the container never sees.
//
//   node scripts/wizard_render_check.mjs      # against ./.harness-build

import { categoryTile, renderWizardServiceSetup, serviceTile, wizardServiceMeta } from "../.harness-build/render/wizard.js";
import * as wizardModule from "../.harness-build/render/wizard.js";
import { SESSION_DISCLOSURE_VERSION } from "../.harness-build/render/session.js";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

for (const selected of [true, false]) {
  for (const [kind, tile] of [
    ["category", categoryTile("Bandwidth", "Share bandwidth", "bandwidth", selected)],
    ["service", serviceTile({ name: "Bytelixir", slug: "bytelixir", category: "bandwidth" }, selected)],
  ]) {
    check(kind + " exposes pressed=" + selected, tile.includes(`aria-pressed="${selected}"`) && tile.includes("✓") === selected);
    if (kind === "service") check("no initial masquerades as a grade", tile && !tile.includes(">B<"));
  }
}

// Whether text names host or one of its subdomains as a word, wherever it sits: in
// an address, a query or plain prose. Stricter than an href's hostname, which is
// the point: field help must not name the provider's address at all.
const namesHost = (text, host) => String(text).toLowerCase().split(/[^a-z0-9.-]+/)
  .some((word) => word === host || word.endsWith("." + host));
check("namesHost sees a host hidden in another address's query", namesHost("https://evil.example/?link.repocket.com", "link.repocket.com"));
check("namesHost sees a subdomain", namesHost("see https://link.repocket.com/b1zM", "repocket.com"));
check("namesHost does not see a longer host", !namesHost("https://notrepocket.com", "repocket.com"));


/**
 * Every credential <input> in the card, with the attributes the app depends on. The
 * Advanced section's Image box is not a credential and is checked on its own in
 * scripts/image_check.mjs, including that it never carries data-wizard-env. Nor is
 * the risk disclosure's tickbox, checked in scripts/session_disclosure_render_check.mjs.
 */
function inputs(html) {
  return [...html.matchAll(/<input\b[^>]*>/g)].filter((match) => !/\bdata-wizard-image=|\bdata-session-tick=/.test(match[0])).map((match) => {
    const tag = match[0];
    const attr = (name) => (tag.match(new RegExp(`\\b${name}="([^"]*)"`)) || [])[1];
    return {
      tag,
      env: attr("data-wizard-env"),
      type: attr("type"),
      value: attr("value"),
      placeholder: attr("placeholder"),
      pattern: attr("pattern"),
      autocomplete: attr("autocomplete"),
    };
  });
}

/** The <span> label text of the field with this key, asterisk and all. */
function labelOf(html, key) {
  const label = html.split(`data-wizard-env="${key}"`)[0];
  const spans = [...label.matchAll(/<span>([^<]*)<\/span>/g)];
  return spans.length ? spans[spans.length - 1][1] : "";
}

function envVar(key, extra = {}) {
  return { key, label: key, required: true, secret: false, description: key, default: "", ...extra };
}

/** A catalog entry in the shape ListServices() returns. */
function service(overrides = {}) {
  return {
    name: "Service",
    slug: "service",
    category: "bandwidth",
    status: "active",
    website: "https://example.com",
    description: "A service.",
    shortDescription: "A service.",
    referral: { signupUrl: "", code: "", program: null, bonus: { referrer: "", referee: "" } },
    docker: { image: "example@sha256:abc", env: [], ports: [], volumes: [] },
    requirements: { residentialIp: true },
    cashout: { method: "redirect", dashboardUrl: "", minAmount: 0, currency: "USD", notes: "" },
    manualOnly: false,
    ...overrides,
  };
}

// services/bandwidth/honeygain.yml: a secret, a non-secret, and an OPTIONAL field
// whose catalog default carries {hostname}.
const honeygain = service({
  name: "Honeygain",
  slug: "honeygain",
  shortDescription: "Bandwidth sharing",
  website: "https://honeygain.com",
  referral: { signupUrl: "https://r.honeygain.me/CASHPILOT", code: "CASHPILOT", program: true, bonus: {} },
  cashout: { dashboardUrl: "https://dashboard.honeygain.com" },
  docker: {
    image: "honeygain/honeygain@sha256:abc",
    env: [
      envVar("HONEYGAIN_EMAIL", { label: "Email", description: "Your Honeygain account email" }),
      envVar("HONEYGAIN_PASSWORD", { label: "Password", secret: true, description: "Your Honeygain account password" }),
      envVar("HONEYGAIN_DEVICE_NAME", {
        label: "Device name",
        required: false,
        description: "Name shown in your Honeygain dashboard",
        default: "cashpilot-{hostname}",
      }),
    ],
  },
});

// services/bandwidth/repocket.yml: the container takes an API key, and the catalog
// description for it is a sentence with an <a href> link in it.
const repocket = service({
  name: "Repocket",
  slug: "repocket",
  shortDescription: "Bandwidth sharing - max 5 devices, API key auth",
  website: "https://repocket.com",
  docker: {
    image: "repocket/repocket@sha256:abc",
    env: [
      envVar("RP_EMAIL", { label: "Email", description: "Your Repocket account email" }),
      envVar("RP_API_KEY", {
        label: "API Key",
        secret: true,
        description: 'Your Repocket API key — log in at <a href="https://app.repocket.com/b">app.repocket.com</a> and copy it',
        pattern: "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
      }),
    ],
  },
});

// internal/collectors/fields.go: what the EARNINGS COLLECTOR signs in with, which for
// Repocket is an account password the container never sees.
const collectorFields = {
  repocket: [
    {
      key: "REPOCKET_EMAIL",
      label: "Repocket account email",
      description: "Email used for app.repocket.com",
      required: true,
    },
    {
      key: "REPOCKET_PASSWORD",
      label: "Repocket account password",
      description: "Account password for app.repocket.com — NOT the API key",
      secret: true,
      required: true,
    },
  ],
};

// ---------------------------------------------------------------------------
// CONTROL: the card renders at all. Without this every "is absent" check below
// would pass just as happily against an empty string.
// ---------------------------------------------------------------------------
const hg = renderWizardServiceSetup(honeygain, collectorFields, "devbox");
check("CONTROL: the card renders", hg.includes('<article class="wizard-setup-card"'), hg);
check("CONTROL: it is the card for this service", hg.includes('data-form-slug="honeygain"'), hg);
check("CONTROL: it renders inputs", inputs(hg).length > 0, hg);

// The miner fee sits in the card itself, above the pre-deploy panel and the
// Deploy button, so it shows before any deploy, to this PC or a fleet worker.
const minerCard = renderWizardServiceSetup(
  { ...honeygain, slug: "xmrig", category: "mining", mining: { devFeePercent: 1, devFeeSource: "https://github.com/xmrig/xmrig/blob/v6.27.0/src/donate.h", poolFeeNote: "" } },
  collectorFields,
  "devbox",
);
const feeAt = minerCard.indexOf("Miner fee: 1% of hashing time");
check("a miner's card shows its fee", feeAt >= 0, minerCard);
check("above the pre-deploy panel", feeAt >= 0 && feeAt < minerCard.indexOf('data-preflight-slug="xmrig"'), minerCard);
check("and above the Deploy button", feeAt >= 0 && feeAt < minerCard.indexOf('data-wizard-action="deploy"'), minerCard);
check("a card that is not a miner shows no fee", !hg.includes("data-miner-fee"), hg);

// ---------------------------------------------------------------------------
// RULE 1: every field gets an input, and every input carries data-wizard-env.
// ---------------------------------------------------------------------------
const hgKeys = inputs(hg).map((input) => input.env);
check(
  "RULE 1: every docker.env variable gets its own input",
  hgKeys.join(",") === "HONEYGAIN_EMAIL,HONEYGAIN_PASSWORD,HONEYGAIN_DEVICE_NAME",
  `rendered inputs: ${JSON.stringify(hgKeys)}`,
);
check(
  "RULE 1: every input carries data-wizard-env, or save and hydrate cannot see it",
  inputs(hg).every((input) => typeof input.env === "string" && input.env.length > 0),
  inputs(hg)
    .map((input) => input.tag)
    .join("\n      "),
);

const rp = renderWizardServiceSetup(repocket, collectorFields, "devbox");
const rpKeys = inputs(rp).map((input) => input.env);
check(
  "RULE 1: the collector's own credentials get inputs too, after the container's",
  rpKeys.join(",") === "RP_EMAIL,RP_API_KEY,REPOCKET_EMAIL,REPOCKET_PASSWORD",
  `rendered inputs: ${JSON.stringify(rpKeys)}`,
);
check(
  "RULE 1: a service whose collector needs nothing renders only docker.env",
  inputs(renderWizardServiceSetup(repocket, {}, "devbox"))
    .map((input) => input.env)
    .join(",") === "RP_EMAIL,RP_API_KEY",
);
check(
  "RULE 1: no backend map at all still renders the deploy form",
  inputs(renderWizardServiceSetup(repocket, null, "devbox")).length === 2,
);

// ---------------------------------------------------------------------------
// RULE 2: a secret is masked, and only a secret.
// ---------------------------------------------------------------------------
const typeOf = (html, key) => inputs(html).find((input) => input.env === key)?.type;
check("RULE 2: a secret docker.env field renders masked", typeOf(hg, "HONEYGAIN_PASSWORD") === "password", hg);
check("RULE 2: a secret collector field renders masked", typeOf(rp, "REPOCKET_PASSWORD") === "password", rp);
check("RULE 2: the container's API key renders masked", typeOf(rp, "RP_API_KEY") === "password", rp);
check("RULE 2: a non-secret field is readable text", typeOf(hg, "HONEYGAIN_EMAIL") === "text", hg);
check("RULE 2: a non-secret collector field is readable text too", typeOf(rp, "REPOCKET_EMAIL") === "text", rp);
check(
  "RULE 2: an optional non-secret field is not masked either",
  typeOf(hg, "HONEYGAIN_DEVICE_NAME") === "text",
  hg,
);
check(
  "RULE 2: every input is one of the two types, never a bare input with no type",
  inputs(hg).concat(inputs(rp)).every((input) => input.type === "password" || input.type === "text"),
);

// ---------------------------------------------------------------------------
// RULE 3: a {hostname} default is expanded.
// ---------------------------------------------------------------------------
const deviceName = inputs(hg).find((input) => input.env === "HONEYGAIN_DEVICE_NAME");
check("RULE 3: the hostname default is expanded to this machine", deviceName?.value === "cashpilot-devbox", hg);
check("RULE 3: the literal token never reaches the markup", !hg.includes("{hostname}"), hg);
const noHost = renderWizardServiceSetup(honeygain, collectorFields, "");
check(
  "RULE 3: an unknown hostname falls back to 'desktop', not to the raw token",
  inputs(noHost).find((input) => input.env === "HONEYGAIN_DEVICE_NAME")?.value === "cashpilot-desktop",
  noHost,
);
check("RULE 3: and a null hostname does the same", !renderWizardServiceSetup(honeygain, collectorFields, null).includes("{hostname}"));

// ---------------------------------------------------------------------------
// RULE 4: required is marked, optional is not.
// ---------------------------------------------------------------------------
check("RULE 4: a required field is marked with an asterisk", labelOf(hg, "HONEYGAIN_EMAIL") === "Email *", hg);
check("RULE 4: so is a required secret", labelOf(hg, "HONEYGAIN_PASSWORD") === "Password *", hg);
check(
  "RULE 4: a required collector-only field says it is for earnings, not *: the deploy does not wait for it",
  labelOf(rp, "REPOCKET_PASSWORD") === "Repocket account password (for earnings)",
  rp,
);
check(
  "RULE 4: an OPTIONAL field is not marked, or the asterisk means nothing",
  labelOf(hg, "HONEYGAIN_DEVICE_NAME") === "Device name",
  hg,
);

// ---------------------------------------------------------------------------
// RULE 5: no credential value is ever written into the markup.
// ---------------------------------------------------------------------------
check(
  "RULE 5: a field with no catalog default renders an EMPTY value attribute",
  inputs(rp).every((input) => input.value === ""),
  inputs(rp)
    .map((input) => `${input.env}=${JSON.stringify(input.value)}`)
    .join(", "),
);
// Only ordinary settings are used to fill inputs during hydration. Even a
// secret with a catalog default must start with an empty input.
const carrier = renderWizardServiceSetup(repocket, {
  repocket: [{ key: "REPOCKET_PASSWORD", label: "Password", description: "pw", secret: true, value: "hunter2-SECRET" }],
}, "devbox");
check("RULE 5: a value riding on a field object never reaches the markup", !carrier.includes("hunter2-SECRET"), carrier);
const secretDefault = renderWizardServiceSetup(service({
  docker: { env: [envVar("API_KEY", { secret: true, default: "secret-default" })] },
}), null, "devbox");
check("RULE 5: a secret input starts blank even with a catalog default",
  inputs(secretDefault).find((input) => input.env === "API_KEY")?.value === "", secretDefault);
check(
  "a default that would break out of its value attribute is escaped",
  !renderWizardServiceSetup(
    service({ docker: { env: [envVar("NAME", { default: 'x" onfocus="alert(1)' })] } }),
    null,
    "devbox",
  ).includes('onfocus="alert'),
);
check(
  "RULE 5: the render takes no credential store, so the same card twice is identical",
  renderWizardServiceSetup(repocket, collectorFields, "devbox") === rp,
);

// ---------------------------------------------------------------------------
// The placeholder comes from a catalog description that ships HTML links. An
// unstripped one breaks out of the attribute it is interpolated into.
// ---------------------------------------------------------------------------
const apiKey = inputs(rp).find((input) => input.env === "RP_API_KEY");
check("a catalog link's markup never reaches the placeholder", !/[<>]/.test(apiKey?.placeholder ?? "<"), rp);

// ---------------------------------------------------------------------------
// Guidance stays on screen. A placeholder disappears at the first keystroke, so
// a description that tells the user where to find the value is text under the
// input, not its placeholder. Only a short hint stays a placeholder.
// ---------------------------------------------------------------------------
/** The text of the field-help line under the input with this key, "" when none. */
function helpOf(html, key) {
  const after = html.split(`data-wizard-env="${key}"`)[1] || "";
  const label = after.split("</label>")[0];
  return (label.match(/<small class="field-help">([^<]*)<\/small>/) || [])[1] || "";
}
const guided = renderWizardServiceSetup(service({
  slug: "repocket",
  website: "https://repocket.com",
  referral: { signupUrl: "https://link.repocket.com/b1zM", code: "b1zM" },
  cashout: { dashboardUrl: "https://app.repocket.com/dashboard/wallet" },
  docker: { env: [envVar("RP_API_KEY", {
    label: "API Key", secret: true,
    description: 'Sign in to Repocket, open Bandwidth sharing and copy the key. No account? Sign up with <a href="https://link.repocket.com/b1zM">this link</a>',
  })] },
}), null, "devbox");
const guidedKey = inputs(guided).find((input) => input.env === "RP_API_KEY");
check("long guidance is shown as text under the input", helpOf(guided, "RP_API_KEY").includes("open Bandwidth sharing"), guided);
// Field help shows in every state, in use too: a referral provider's shows the
// link's words and no signup address. The signup section draws the referral link,
// and only while the service is not in use.
check("the guidance shows no referral address: field help shows in every state",
  !namesHost(helpOf(guided, "RP_API_KEY"), "link.repocket.com"), guided);
check("the guidance keeps the link's words", helpOf(guided, "RP_API_KEY").includes("this link"), guided);
check("long guidance is not the placeholder, which typing would hide", guidedKey?.placeholder === "", guidedKey?.tag);
check("the guidance sits outside the input, so typing leaves it in place",
  !(guidedKey?.tag || "").includes("Bandwidth sharing"), guidedKey?.tag);
check("the secret hint still shows beside the guidance", guided.split('data-wizard-env="RP_API_KEY"')[1].split("</label>")[0].includes('class="muted"'), guided);
const email = inputs(rp).find((input) => input.env === "RP_EMAIL");
check("a short hint stays a placeholder", email?.placeholder === "Your Repocket account email", email?.tag);
check("and draws no help line", helpOf(rp, "RP_EMAIL") === "", rp);
check("the collector's long password note is guidance too",
  helpOf(rp, "REPOCKET_PASSWORD") === "Account password for app.repocket.com — NOT the API key", rp);
const bare = renderWizardServiceSetup(service({ docker: { env: [envVar("TOKEN")] } }), null, "devbox");
check("a description that only repeats the key adds nothing", !bare.includes("field-help") && inputs(bare)[0]?.placeholder === "", bare);

// Hostile guidance: whatever the catalog writes, the help line is escaped text.
const hostileHelp = renderWizardServiceSetup(service({
  website: "https://ok.example",
  docker: { env: [envVar("K", {
    label: "Key",
    description: 'Go to <a href="javascript:alert(1)" onclick="alert(2)">the <b>dashboard</b></a>, then <a href="data:text/html,<script>alert(3)</script>">here</a> and <a href="https://ok.example/page" onclick="alert(4)">"quoted" <i>page</i> <img src=x onerror=alert(6)></a> <script>alert(5)</script>',
  })] },
}), null, "devbox");
const hostileLine = hostileHelp.split('data-wizard-env="K"')[1].split("</label>")[0];
check("hostile guidance renders as one help line", /<small class="field-help">[^<]*<\/small>/.test(hostileLine), hostileLine);
check("no tag from the guidance reaches the card",
  !/<(a|b|i|img|script)\b/i.test(hostileHelp) && !/\bon(click|error)=/i.test(hostileHelp), hostileHelp);
check("no unsafe scheme is shown", !/javascript:|data:text/i.test(hostileHelp), hostileHelp);
check("the safe https address is shown after the link text", helpOf(hostileHelp, "K").includes("&quot;quoted&quot; page (https://ok.example/page)"), hostileLine);
check("and no anchor tag survives into the card", !rp.includes("<a "), rp);
check("nor a stray href attribute", !rp.includes("href="), rp);

// A catalog is author-edited text landing in an innerHTML sink.
const hostile = renderWizardServiceSetup(
  service({
    name: '<img src=x onerror=alert(1)>',
    slug: 'a" onmouseover="alert(1)',
    shortDescription: "<script>alert(1)</script>",
    docker: { env: [envVar('K" onfocus="alert(1)', { label: "<b>K</b>" })] },
  }),
  null,
  "devbox",
);
check("a hostile key cannot break out of its data-wizard-env attribute", !hostile.includes('onfocus="alert'), hostile);
check("a hostile service name is escaped, never executed", !hostile.includes("<img"), hostile);
check("a hostile description is escaped too", !hostile.includes("<script"), hostile);
check("a hostile label is escaped", !hostile.includes("<b>"), hostile);
check("and a hostile slug cannot break out of its attribute", !hostile.includes('onmouseover="alert'), hostile);

// ---------------------------------------------------------------------------
// The card's own furniture: the buttons the wizard's click handler selects on.
// ---------------------------------------------------------------------------
check("the card offers Save, Deploy and Collect", ["save", "deploy", "collect"].every((action) => hg.includes(`data-wizard-action="${action}"`)), hg);
check("the preflight slot is there for the backend's answer", hg.includes('data-preflight-slug="honeygain"'), hg);
check("and the output pane the action writes into", hg.includes('data-output-slug="honeygain"'), hg);

// A manual-only service cannot be deployed, but its collector credentials are still
// the whole reason the card exists.
const manual = renderWizardServiceSetup(
  service({ slug: "pawns", name: "Pawns", manualOnly: true, docker: { env: [] } }),
  { pawns: [{ key: "PAWNS_EMAIL", label: "Pawns email", description: "Account email", required: true }] },
  "devbox",
);
check("a manual-only service still renders its collector input", inputs(manual)[0]?.env === "PAWNS_EMAIL", manual);
check("its Deploy button is disabled", manual.includes('data-wizard-action="deploy" data-slug="pawns" disabled'), manual);

// ---------------------------------------------------------------------------
// RULE 7: a manual-only DESKTOP app asks for the risk disclosure first. Its install
// tip and setup guide stay hidden until the user accepts the current text for that
// app; its collector inputs and signup link do not wait (render/session.ts).
// ---------------------------------------------------------------------------
const wipterSvc = service({
  name: "Wipter",
  slug: "wipter",
  manualOnly: true,
  platforms: ["windows", "macos", "linux", "android"],
  referral: { signupUrl: "https://wipter.com/register?via=FB1373FBDA", code: "FB1373FBDA", program: true, bonus: {} },
  docker: { env: [] },
});
const wipterFields = { wipter: [{ key: "WIPTER_EMAIL", label: "Wipter email", description: "Account email", required: true }] };
const guideUrl = 'data-url="https://geiserx.github.io/CashPilot/guides/wipter/"';
// Not in use (false, the last argument): its signup shows. No read at all shows none.
const unasked = renderWizardServiceSetup(wipterSvc, wipterFields, "devbox", null, null, null, null, null, undefined, undefined, false, null, null, undefined, null, false);
check("RULE 7: the card shows the disclosure inside its session slot", unasked.includes('data-session-slot="wipter"') && unasked.includes('data-session-disclosure="wipter"'), unasked);
check("RULE 7: with no consent the install tip is hidden", !unasked.includes("Install this provider's native app"), unasked);
check("RULE 7: with no consent the setup guide is hidden", !unasked.includes(guideUrl), unasked);
check("RULE 7: the collector input still renders before the consent", inputs(unasked)[0]?.env === "WIPTER_EMAIL", unasked);
check("RULE 7: the signup link with the referral code still renders", unasked.includes("FB1373FBDA"), unasked);
check("RULE 7: Deploy stays disabled", unasked.includes('data-wizard-action="deploy" data-slug="wipter" disabled'), unasked);

const accepted = renderWizardServiceSetup(wipterSvc, wipterFields, "devbox", null, null, null, null, null, undefined, {
  wipter: { textVersion: SESSION_DISCLOSURE_VERSION, acceptedAt: "2026-11-24T18:30:00Z" },
});
check("RULE 7: after the consent the install tip shows", accepted.includes("Install this provider's native app"), accepted);
check("RULE 7: after the consent the setup guide shows, once", accepted.split(guideUrl).length === 2, accepted);
check("RULE 7: after the consent the disclosure is gone", !accepted.includes("data-session-disclosure"), accepted);
check("RULE 7: after the consent it can be withdrawn", accepted.includes('data-session-revoke="wipter"'), accepted);

const otherApp = renderWizardServiceSetup(wipterSvc, wipterFields, "devbox", null, null, null, null, null, undefined, {
  passiveapp: { textVersion: SESSION_DISCLOSURE_VERSION, acceptedAt: "2026-11-24T18:30:00Z" },
});
check("RULE 7: a consent for another app does not open this one", otherApp.includes('data-session-disclosure="wipter"') && !otherApp.includes("Install this provider's native app"), otherApp);
const oldText = renderWizardServiceSetup(wipterSvc, wipterFields, "devbox", null, null, null, null, null, undefined, {
  wipter: { textVersion: "2000-01-01", acceptedAt: "2026-11-24T18:30:00Z" },
});
check("RULE 7: a consent to an older text asks again", oldText.includes('data-session-disclosure="wipter"') && !oldText.includes("Install this provider's native app"), oldText);

const ocean = renderWizardServiceSetup(service({
  slug: "ocean",
  name: "OCEAN",
  category: "mining",
  manualOnly: true,
  platforms: [],
  docker: { env: [] },
  collector: { accrual: "pool" },
  referral: { signupUrl: "https://ocean.xyz/getstarted", account: false },
}), { ocean: [{ key: "OCEAN_ADDRESS", label: "BTC payout address", required: true }] }, "devbox");
check("a pool tracker asks for the public payout address", inputs(ocean).some((input) => input.env === "OCEAN_ADDRESS" && input.type === "text"), ocean);
check("the pool tracker has no local app to install", !ocean.includes("data-session-") && !ocean.includes("Install this provider's native app"), ocean);
check("OCEAN links to the provider without offering an account", ocean.includes("https://ocean.xyz/getstarted") && ocean.includes("Visit site") && !ocean.includes("Create account"), ocean);
check("OCEAN's setup checks its unpaid balance and cannot deploy", ocean.includes("holds for this address") && ocean.includes("Check pool balance") && ocean.includes('data-wizard-action="deploy" data-slug="ocean" disabled'), ocean);
check("pool setup identifies the linked instructions as the Web setup guide", ocean.includes('data-url="https://geiserx.github.io/CashPilot/guides/ocean/">Web setup guide</button>'), ocean);
check("pool setup saves the address through the balance check", !ocean.includes('data-wizard-action="save"') && ocean.includes('data-wizard-action="collect"'), ocean);

const externalMiner = renderWizardServiceSetup(service({
  slug: "kryptex-conflux",
  name: "Kryptex Pool (Conflux)",
  category: "mining",
  manualOnly: true,
  collector: { type: "manual" },
  docker: { env: [] },
}), {}, "devbox");
check("external miner: the guide is available immediately", externalMiner.includes('/guides/kryptex-conflux/'));
check("external miner: no bandwidth-sharing consent", !externalMiner.includes("data-session-disclosure"));
check("external miner: no automatic collection or credential saving", !/data-wizard-action="(?:save|collect)"/.test(externalMiner));

// A GPU marketplace runs on its own Linux host, not in this session (Vast.ai's entry).
const LOCAL_APP = /data-session-|Install this provider's native app|data-wizard-action="deploy"/;
const gpuHost = (slug, name, over = {}) => renderWizardServiceSetup(service({
  slug, name, category: "compute", manualOnly: true, platforms: ["linux"], requirements: { gpu: true }, docker: { env: [] }, ...over,
}), {}, "devbox");
const vast = gpuHost("vast-ai", "Vast.ai");
check("RULE 7: a GPU marketplace shows its guide at once (Vast.ai)", vast.includes('data-url="https://geiserx.github.io/CashPilot/guides/vast-ai/"'), vast);
check("RULE 7: and no session question, local install tip or Run button", !LOCAL_APP.test(vast), vast);
const vastKey = renderWizardServiceSetup(service({
  slug: "vast-ai", name: "Vast.ai", category: "compute", manualOnly: true, platforms: ["linux"], requirements: { gpu: true }, docker: { env: [] },
}), { "vast-ai": [{ key: "VAST_API_KEY", label: "API Key", secret: true, required: true }] }, "devbox");
check("RULE 7: and it can still save its API key", vastKey.includes('data-wizard-action="save"') && !LOCAL_APP.test(vastKey), vastKey);
for (const [name, over] of [
  ["a Windows GPU app (Salad)", { platforms: ["windows"] }],
  ["a GPU app for Windows and Linux", { platforms: ["windows", "linux"] }],
  ["a compute app with no platform list", { platforms: [] }],
  ["a compute app that needs no GPU (Golem)", { requirements: { gpu: false } }],
  ["a GPU app of another category", { category: "depin" }],
]) {
  const asked = gpuHost("salad", "Salad", over);
  check(`RULE 7: ${name} asks first`, asked.includes('data-session-disclosure="salad"') && !asked.includes("/guides/salad/") && asked.includes('data-wizard-action="deploy" data-slug="salad" disabled'), asked);
}

const phoneApp = renderWizardServiceSetup(service({ slug: "nodle", name: "Nodle", manualOnly: true, platforms: ["ios", "android"], docker: { env: [] } }), {}, "devbox");
check("RULE 7: a phone-only manual app keeps the plain install tip", phoneApp.includes("Install this provider's native app") && !phoneApp.includes("data-session-"), phoneApp);
check("RULE 7: and its setup guide", phoneApp.includes('data-url="https://geiserx.github.io/CashPilot/guides/nodle/"'), phoneApp);
// Teneo ships a Windows app, but its catalog entry lists only a browser extension.
// The gate fails closed, so its card asks too.
const teneo = renderWizardServiceSetup(service({ slug: "teneo", name: "Teneo", manualOnly: true, platforms: ["browser-extension"], docker: { env: [] } }), {}, "devbox");
check("RULE 7: a manual app listed as a browser extension asks first (Teneo)", teneo.includes('data-session-disclosure="teneo"') && !teneo.includes("Install this provider's native app") && !teneo.includes("/guides/teneo/"), teneo);
const noList = renderWizardServiceSetup(service({ slug: "mystery", name: "Mystery", manualOnly: true, platforms: null, docker: { env: [] } }), {}, "devbox");
check("RULE 7: a manual app with no platform list asks first", noList.includes('data-session-disclosure="mystery"') && !noList.includes("Install this provider's native app"), noList);
check("RULE 7: a container service shows no disclosure", !hg.includes("data-session-") && hg.includes('data-url="https://geiserx.github.io/CashPilot/guides/honeygain/"'), hg);

// ---------------------------------------------------------------------------
// RULE 6: a catalog pattern reaches the input, so the browser can point at a
// value of the wrong shape (a password pasted where a UUID API key belongs)
// before anything is saved. The backend check stays the gate.
// ---------------------------------------------------------------------------
const field = (html, key) => inputs(html).find((input) => input.env === key);
check(
  "RULE 6: a docker.env field with a pattern renders it on the input",
  field(rp, "RP_API_KEY")?.pattern === "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
  field(rp, "RP_API_KEY")?.tag,
);
check("RULE 6: a field without a pattern renders none", field(rp, "RP_EMAIL")?.pattern === undefined, field(rp, "RP_EMAIL")?.tag);
check("RULE 6: nor does a collector field", field(rp, "REPOCKET_PASSWORD")?.pattern === undefined, field(rp, "REPOCKET_PASSWORD")?.tag);
check(
  "RULE 6: a secret asks the browser for a new value, never a saved password",
  field(rp, "RP_API_KEY")?.autocomplete === "new-password" && field(hg, "HONEYGAIN_PASSWORD")?.autocomplete === "new-password",
  rp,
);
check("RULE 6: a non-secret field carries no autocomplete hint", field(rp, "RP_EMAIL")?.autocomplete === undefined, field(rp, "RP_EMAIL")?.tag);

// Nothing to ask for must say so rather than render an empty grid.
const none = renderWizardServiceSetup(service({ slug: "quiet", docker: { env: [] } }), {}, "devbox");
check("a service with no credentials renders none", inputs(none).length === 0, none);
check("and says so in words", none.includes("No credentials are required by the catalog"), none);

for (const setup of [service({ slug: "quiet" }), service({ slug: "quiet", custom: true })]) {
  for (const status of [{ kind: "busy", text: "Deploying quiet..." }, { kind: "ok", text: "Deployed quiet." },
    { kind: "failed", text: "Worker refused." }, { kind: "missing", missing: [{ key: "TOKEN", label: "Token" }] }]) {
    const redrawn = renderWizardServiceSetup(setup, {}, "devbox", null, null, null, null, null, undefined, null, false, null, null, status);
    const text = status.text || "Fill in every field marked *";
    check(`a redrawn ${setup.custom ? "custom" : "catalog"} Deploy card still shows ${status.kind} beside its button`,
      redrawn.indexOf('data-wizard-action="deploy"') < redrawn.indexOf(`data-deploy-notice="${status.kind}"`)
        && redrawn.includes(text), redrawn);
  }
}

// Wizard service card metadata: a service that accepts both a home IP and a VPS
// (IdlePay, Earn.fm) shows "Residential IP preferred", not "Residential IP".
check(
  "wizard service card says Residential IP preferred when residentialIp and vpsIp are both true",
  wizardServiceMeta(service({ slug: "idlepay", requirements: { residentialIp: true, vpsIp: true } })) ===
    "Docker managed / Residential IP preferred",
  wizardServiceMeta(service({ slug: "idlepay", requirements: { residentialIp: true, vpsIp: true } })),
);
check(
  "wizard service card still says Residential IP when residentialIp is true and vpsIp is false",
  wizardServiceMeta(service({ slug: "honeygain", requirements: { residentialIp: true, vpsIp: false } })) ===
    "Docker managed / Residential IP",
  wizardServiceMeta(service({ slug: "honeygain", requirements: { residentialIp: true, vpsIp: false } })),
);
check(
  "wizard service card omits residential label when residentialIp is false",
  wizardServiceMeta(service({ slug: "vpsonly", requirements: { residentialIp: false, vpsIp: true } })) ===
    "Docker managed",
  wizardServiceMeta(service({ slug: "vpsonly", requirements: { residentialIp: false, vpsIp: true } })),
);
check(
  "wizard service card combines External app / tracking with Residential IP preferred for manual services",
  wizardServiceMeta(service({ slug: "manual-pref", manualOnly: true, requirements: { residentialIp: true, vpsIp: true } })) ===
    "External app / tracking / Residential IP preferred",
  wizardServiceMeta(service({ slug: "manual-pref", manualOnly: true, requirements: { residentialIp: true, vpsIp: true } })),
);

// ---------------------------------------------------------------------------
// DI-31: a service this computer already runs looked like every other tile in
// "Select services", which invites a second deploy by accident. Its tile says
// so in words (not colour only); a service that is not deployed gets no mark.
// ---------------------------------------------------------------------------
{
  const rawMark = wizardModule.wizardServiceDeployedMark ?? (() => "(wizardServiceDeployedMark missing)");
  // A mark that throws on a state it cannot read is a failed check, not a crash.
  const mark = (slug, here) => {
    try {
      return rawMark(slug, here);
    } catch (error) {
      return `(threw: ${error.message})`;
    }
  };
  const deployments = [
    { slug: "proxybase-markets", status: "running" },
    { slug: "honeygain", status: "exited" },
  ];
  const running = mark("proxybase-markets", { deployments });
  check("DI-31: a deployed service's tile says it is already deployed here, in words",
    running.includes("Already deployed here"), running);
  const stopped = mark("honeygain", { deployments });
  check("DI-31: a deployed but stopped service is marked too (a second deploy would still be a duplicate)",
    stopped.includes("Already deployed here"), stopped);
  check("DI-31: a service not deployed here has no mark", mark("repocket", { deployments }) === "", mark("repocket", { deployments }));
  check("DI-31: no state yet means no mark", mark("proxybase-markets", undefined) === "", mark("proxybase-markets", undefined));

  // Copies 2..N can outlive the primary, which then has no deployment row.
  const copyOnly = mark("traffmonetizer", { deployments: [], copies: { traffmonetizer: [{ slug: "traffmonetizer", instance: 2, status: "running" }] } });
  check("DI-31: a numbered copy that outlived its primary marks the service", copyOnly.includes("Already deployed here"), copyOnly);
  const noCopies = mark("traffmonetizer", { deployments: [], copies: { traffmonetizer: [] } });
  check("DI-31: an empty copies list marks nothing", noCopies === "", noCopies);

  // A routed service runs as its proxied copy, with no deployment row by design:
  // the runtime's read of the proxied copies marks it.
  const routed = mark("repocket", { deployments: [], route: { running: { repocket: 3 }, recorded: { repocket: 3 }, proxied: { repocket: true } } });
  check("DI-31: a routed service running as its proxied copy is marked", routed.includes("Already deployed here"), routed);

  // A failed routed replacement keeps the route and its copy record, so
  // route.running still names it, but no container is left: not deployed.
  const failedReplacement = mark("earnapp", { deployments: [], copies: {}, route: { running: { earnapp: 1 }, recorded: { earnapp: 1 }, proxied: {} } });
  check("DI-31: a copy record with no container (failed replacement) is not marked", failedReplacement === "", failedReplacement);

  // A proxied copy whose primary row was dropped still runs here.
  const proxied = mark("earnapp", { deployments: [], route: { running: {}, recorded: {}, proxied: { earnapp: true } } });
  check("DI-31: a proxied copy record marks the service", proxied.includes("Already deployed here"), proxied);

  // A remembered route outlives removal on purpose (the own-IP confirmation),
  // but with no copy nothing is deployed.
  const remembered = mark("repocket", { deployments: [], copies: {}, route: { running: {}, recorded: { repocket: 3 }, proxied: {} } });
  check("DI-31: a remembered route with no copy is not marked", remembered === "", remembered);

  // Other machines' services are not deployed here.
  const remote = {
    deployments: [],
    copies: {},
    route: { running: {}, recorded: {}, proxied: {} },
    fleet: { platforms: [{ slug: "packetstream", usd: 1, shared: true }], withoutReadings: ["packetstream"] },
    workerTargets: [{ id: 1, name: "nas", online: true, reason: "", services: ["packetstream"] }],
  };
  const remoteMark = mark("packetstream", remote);
  check("DI-31: a service that runs only on other machines is not marked", remoteMark === "", remoteMark);
}

if (failures > 0) {
  console.error(`\n${failures} of ${checks} wizard render checks FAILED`);
  process.exit(1);
}
console.log(`wizard render checks: ${checks} passed`);
