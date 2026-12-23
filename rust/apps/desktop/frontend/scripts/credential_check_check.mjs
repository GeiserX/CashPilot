#!/usr/bin/env node
// Browser-free checks on Test login (render/credential_check.ts and the setup
// card). The button shows only for a service with a safe check, every answer
// is a sentence, and nothing typed in the form can appear in it.
//
//   node scripts/credential_check_check.mjs      # against ./.harness-build

import { credentialCheckControl, credentialCheckTone, credentialEdits, renderCredentialCheck } from "../.harness-build/render/credential_check.js";
import { renderWizardServiceSetup } from "../.harness-build/render/wizard.js";

let failures = 0;
let checks = 0;
function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const checkable = ["bitping", "grass", "honeygain", "idlepay", "proxyrack", "traffmonetizer", "vast-ai"];

const control = credentialCheckControl("honeygain", "Honeygain", checkable);
check("a checkable service gets the button", control.includes('data-credential-check="honeygain"') && control.includes("Test login"), control);
check("the result line is a polite status", control.includes('role="status"') && control.includes('aria-live="polite"'), control);
for (const slug of ["earnapp", "iproyal", "storj", "my-custom"]) {
  check(`${slug} gets no button`, credentialCheckControl(slug, slug, checkable) === "");
}
check("no list means no button", credentialCheckControl("honeygain", "Honeygain", null) === "");
check("the name is escaped", !credentialCheckControl("honeygain", '<img src=x onerror=y>', checkable).includes("<img"));

const outcomes = ["ok", "rejected", "missing", "unreachable", "providerBusy", "providerDown", "unexpected", "cooldown", "unsupported", "something-new"];
const seen = new Set();
for (const outcome of outcomes) {
  const text = renderCredentialCheck({outcome, retryAfter: 12}, "Honeygain");
  check(`${outcome} reads as a sentence`, typeof text === "string" && text.length > 10 && !text.includes("wizard.credentialCheck"), text);
  seen.add(text);
}
check("every outcome has its own sentence", seen.size === outcomes.length - 1, [...seen].join(" | "));
check("ok says nothing was saved", renderCredentialCheck({outcome: "ok"}, "Honeygain") === "Honeygain accepted this login. Nothing was saved.");
check("a refusal is never shown as success", credentialCheckTone({outcome: "rejected"}) === "warn" && credentialCheckTone({outcome: "ok"}) === "ok");
check("a 2FA or captcha step is not a refusal", !/refused/.test(renderCredentialCheck({outcome: "unexpected"}, "Honeygain")));
check("the cooldown names the seconds", renderCredentialCheck({outcome: "cooldown", retryAfter: 12}, "Honeygain").includes("12"));
check("pending names the provider", renderCredentialCheck("pending", "Honeygain").includes("Honeygain"));

// An answer for values the user has since edited is never shown.
const edits = credentialEdits();
const first = edits.start("honeygain");
check("an answer with no edit since is current", first());
edits.edited("honeygain");
check("an edit during the check makes its answer stale", !first());
const second = edits.start("honeygain");
check("a new check after the edit is current", second());
edits.edited("bitping");
check("an edit in another card leaves this one current", second());
const third = edits.start("honeygain");
edits.edited("honeygain");
const fourth = edits.start("honeygain");
check("only the latest check after an edit is current", !third() && fourth());

// The setup card: the button sits with the fields and never carries a value.
const honeygain = {
  slug: "honeygain", name: "Honeygain", status: "active", website: "https://honeygain.com",
  docker: {env: [
    {key: "HONEYGAIN_EMAIL", label: "Email", required: true},
    {key: "HONEYGAIN_PASSWORD", label: "Password", required: true, secret: true},
  ]},
};
const earnapp = {...honeygain, slug: "earnapp", name: "EarnApp", docker: {env: [{key: "EARNAPP_UUID", label: "Device UUID", required: true}]}};
const card = (service) => renderWizardServiceSetup(service, {}, "host", null, null, null, null, null, null, null, false, null, null, undefined, checkable);
const hgCard = card(honeygain);
check("the Honeygain card has the button", hgCard.includes('data-credential-check="honeygain"'), hgCard.slice(0, 400));
check("the button comes after the fields", hgCard.indexOf("credential-grid") < hgCard.indexOf("data-credential-check="));
check("the EarnApp card has none", !card(earnapp).includes("data-credential-check="));
check("a card drawn without the list has none", !renderWizardServiceSetup(honeygain, {}, "host").includes("data-credential-check="));

if (failures) {
  console.error(`credential_check_check: ${failures} of ${checks} checks failed`);
  process.exit(1);
}
console.log(`credential_check_check: ${checks} checks passed`);
