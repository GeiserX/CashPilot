#!/usr/bin/env node
// Browser-free checks on the wizard's credential form.
//
// THE RULE: the form asks for every credential the service needs, and the two
// halves of "needs" are not the same list.
//
//   docker.env       what the CONTAINER authenticates with
//   collectorFields  what the EARNINGS COLLECTOR authenticates with
//
// Repocket is the case that proves they differ: the container takes only an API
// key from the dashboard, while the collector signs in to Firebase with the
// account password. When the web catalog renamed the container's keys, the frontend
// kept its own collector table, nobody added an entry, and the form silently stopped
// asking for the account password — so "Collect Earnings" could only ever answer
// "Repocket email and password are required".
//
//   node scripts/fields_check.mjs      # against ./.harness-build

import { fieldMark, serviceFormFields, stripHtml } from "../.harness-build/render/fields.js";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

// Whether text names host or one of its subdomains as a word, wherever it sits: in
// an address, a query or plain prose. Stricter than an href's hostname, which is
// the point: field help must not name the provider's address at all.
const namesHost = (text, host) => String(text).toLowerCase().split(/[^a-z0-9.-]+/)
  .some((word) => word === host || word.endsWith("." + host));
check("namesHost sees a host hidden in another address's query", namesHost("https://evil.example/?link.repocket.com", "link.repocket.com"));
check("namesHost sees a subdomain", namesHost("see https://link.repocket.com/b1zM", "repocket.com"));
check("namesHost does not see a longer host", !namesHost("https://notrepocket.com", "repocket.com"));


function service(slug, env) {
  return { slug, docker: { env } };
}

function envVar(key, extra = {}) {
  return { key, label: key, required: true, secret: false, description: key, default: "", ...extra };
}

const [storage] = serviceFormFields(service("storj", [
  envVar("STORAGE", { label: "Storage allocation", default: "1TB" }),
]));
check("Storj's default storage allocation has no asterisk", fieldMark(storage) === "", JSON.stringify(fieldMark(storage)));

const repocket = service("repocket", [
  envVar("RP_API_KEY", { label: "API Key", secret: true }),
]);

const backendFields = {
  repocket: [
    { key: "REPOCKET_EMAIL", label: "Repocket account email", description: "Account email", required: true },
    { key: "REPOCKET_PASSWORD", label: "Repocket account password", description: "Account password", required: true, secret: true },
  ],
};

// ---------------------------------------------------------------------------
// THE RULE.
// ---------------------------------------------------------------------------
const [apiKey, accountEmail] = serviceFormFields(repocket, backendFields);
check("a field the container needs has the asterisk", fieldMark(apiKey) === " *", JSON.stringify(fieldMark(apiKey)));
check("a login only the earnings collector needs has no asterisk", accountEmail.earnings === true && !fieldMark(accountEmail).includes("*") && fieldMark(accountEmail).trim() !== "", JSON.stringify(fieldMark(accountEmail)));

const repocketKeys = serviceFormFields(repocket, backendFields).map((f) => f.key);

check(
  "THE RULE: the collector's own credentials get a field even when docker.env names none of them",
  repocketKeys.includes("REPOCKET_EMAIL") && repocketKeys.includes("REPOCKET_PASSWORD"),
  `rendered keys: ${JSON.stringify(repocketKeys)}`,
);

check(
  "the container's own contract is still asked for",
  repocketKeys.includes("RP_API_KEY"),
  `rendered keys: ${JSON.stringify(repocketKeys)}`,
);

check(
  "docker.env comes first, so the deploy fields lead the card",
  repocketKeys.join(",") === "RP_API_KEY,REPOCKET_EMAIL,REPOCKET_PASSWORD",
  `rendered keys: ${JSON.stringify(repocketKeys)}`,
);

check(
  "the account password renders masked",
  serviceFormFields(repocket, backendFields).find((f) => f.key === "REPOCKET_PASSWORD")?.secret === true,
);

// ---------------------------------------------------------------------------
// One key, one input. A collector field that docker.env already declares must not
// produce a second box for the same key: two inputs write the same credential slot,
// and whichever renders last wins, so the user cannot tell which one was saved.
// ---------------------------------------------------------------------------
const grass = service("grass", [envVar("GRASS_ACCESS_TOKEN", { secret: true })]);
const grassKeys = serviceFormFields(grass, {
  grass: [{ key: "GRASS_ACCESS_TOKEN", label: "Grass access token", description: "token", required: true, secret: true }],
}).map((f) => f.key);

check(
  "a key declared by BOTH halves renders exactly one input",
  grassKeys.length === 1 && grassKeys[0] === "GRASS_ACCESS_TOKEN",
  `rendered keys: ${JSON.stringify(grassKeys)}`,
);

check(
  "the surviving duplicate keeps docker.env's deploy metadata (it carries the default)",
  serviceFormFields(
    service("x", [envVar("TOKEN", { default: "cashpilot-{hostname}" })]),
    { x: [{ key: "TOKEN", label: "other", description: "other" }] },
  )[0].default === "cashpilot-{hostname}",
);

// ---------------------------------------------------------------------------
// Degrading safely: no backend map at all (an old state object, a failed refresh)
// must still render the deploy form rather than throwing on the way in.
// ---------------------------------------------------------------------------
check(
  "a missing collectorFields map still renders the docker.env fields",
  serviceFormFields(repocket, null).map((f) => f.key).join(",") === "RP_API_KEY",
);

check(
  "a service with no fields at all renders none",
  serviceFormFields(service("manual", []), {}).length === 0,
);

// ---------------------------------------------------------------------------
// Placeholders come from the catalog, which writes HTML links into descriptions.
// ---------------------------------------------------------------------------
check(
  "a catalog description's markup is stripped before it becomes a placeholder",
  serviceFormFields(service("s", [envVar("K", { description: 'Copy it from <a href="https://x">x</a> now' })]), {})[0]
    .description === "Copy it from x now",
);

check("stripHtml leaves plain text alone", stripHtml("no markup here") === "no markup here");

// A catalog pattern must survive into the field, or the wizard cannot render it.
check(
  "a docker.env pattern reaches the rendered field",
  serviceFormFields(service("s", [envVar("K", { pattern: "[a-f0-9-]+" })]), {})[0].pattern === "[a-f0-9-]+",
);
check(
  "a field without a pattern carries none",
  serviceFormFields(service("s", [envVar("K")]), {})[0].pattern === undefined,
);

// Field help shows in every state, before and after the service is in use. A
// referral provider's signup address in it would show beside its account links
// once in use, so its field help shows the words of a link and no address. A
// provider without a referral link keeps an address on its own host.
{
  const signup = "https://link.repocket.com/b1zM";
  const text = `Your API key. Need an account? Sign up with <a href="${signup}">Repocket</a>`;
  const referral = { ...service("repocket", [envVar("RP_API_KEY", { description: text })]),
    referral: { code: "b1zM", signupUrl: signup }, website: "https://repocket.com" };
  const [help] = serviceFormFields(referral, {});
  check("a referral provider's field help shows no signup address", !namesHost(help.description, "link.repocket.com"), help.description);
  check("its field help keeps the words", help.description.includes("Repocket"), help.description);
  const plain = { ...service("plain", [envVar("K", { description: 'Copy it from <a href="https://plain.example/keys">plain.example/keys</a>' })]),
    website: "https://plain.example" };
  const [own] = serviceFormFields(plain, {});
  check("a provider without a referral link keeps its own address", own.description.includes("plain.example/keys"), own.description);
}

console.log(`${checks - failures}/${checks} checks passed`);
if (failures > 0) process.exit(1);
