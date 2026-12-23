#!/usr/bin/env node
// Browser-free checks on external links (src/render/open_links.ts).
//
//   1. ONE CLICK OPENS ONE URL. One listener on the document opens every link, so
//      a button a partial redraw draws later works too, with nothing bound to it.
//      Wiring the same root twice must still leave one listener (Visit and Sign up
//      on the Catalog once opened the browser twice).
//   2. THE LINK IS THE BUTTON'S OWN. The URL opened is the button's data-url,
//      unchanged, so a referral link stays exactly as the catalog wrote it.
//   3. A BUTTON WITH NO URL OPENS NOTHING.
//
//   node scripts/open_links_check.mjs      # against ./.harness-build

import { catalogRow } from "../.harness-build/render/catalog.js";
import { wireOpenLinks } from "../.harness-build/render/open_links.js";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

// A fake root (the document) and a fake button inside it. A click goes to the
// root's listeners with the button, or a node inside it, as the target.
function fakeRoot() {
  const listeners = [];
  return {listeners, addEventListener: (type, fn) => listeners.push([type, fn]),
    click(target) { for (const [type, fn] of listeners) if (type === "click") fn({ target }); }};
}
function fakeButton(url) {
  const button = { dataset: url === undefined ? {} : { url } };
  button.closest = (selector) => (selector === "[data-url]" ? button : null);
  return button;
}
const inside = (button) => ({ closest: button.closest });

// The Catalog row's own Visit and Sign up URLs, as render/catalog.ts writes them.
const wipter = {
  slug: "wipter", name: "Wipter", category: "depin", manualOnly: true,
  shortDescription: "Bandwidth sharing", description: "", platforms: ["windows", "macos"],
  website: "https://wipter.com", referral: { signupUrl: "https://wipter.com/register?ref=x" },
};
const honeygain = {
  slug: "honeygain", name: "Honeygain", category: "bandwidth", manualOnly: false,
  shortDescription: "Bandwidth sharing", description: "", platforms: ["linux"],
  website: "https://honeygain.com", referral: { signupUrl: "https://r.honeygain.me/x" },
};
const rowUrls = (service) => [...catalogRow(service, undefined, false).matchAll(/data-url="([^"]*)"/g)].map((m) => m[1].replace(/&amp;/g, "&"));
const visit = rowUrls(wipter);
const signup = rowUrls(honeygain);
check("the Catalog renders a Visit link for a desktop app", visit.length === 1, JSON.stringify(visit));
check("the Catalog renders a Sign up link for a Docker service", signup.length === 1, JSON.stringify(signup));
check("RULE 2: Visit is the referral link", visit[0] === wipter.referral.signupUrl, JSON.stringify(visit));
check("RULE 2: Sign up is the referral link", signup[0] === honeygain.referral.signupUrl, JSON.stringify(signup));

// RULE 1 and RULE 2: the root wired twice.
for (const [name, url] of [["Visit", visit[0]], ["Sign up", signup[0]]]) {
  const root = fakeRoot();
  const opened = [];
  wireOpenLinks(root, (u) => opened.push(u));
  wireOpenLinks(root, (u) => opened.push(u));
  root.click(fakeButton(url));
  check(`RULE 1: one click on ${name} opens one URL`, opened.length === 1, JSON.stringify(opened));
  check(`RULE 2: ${name} opens its own URL unchanged`, opened[0] === url, JSON.stringify(opened));
}

// A redraw makes new buttons after the wiring: each opens its own URL, once, from a
// click on the button or on the text inside it.
{
  const root = fakeRoot();
  const opened = [];
  wireOpenLinks(root, (u) => opened.push(u));
  root.click(fakeButton("https://example.com/a"));
  root.click(inside(fakeButton("https://example.com/b")));
  check("RULE 1: buttons drawn after the wiring open once each", JSON.stringify(opened) === JSON.stringify(["https://example.com/a", "https://example.com/b"]), JSON.stringify(opened));
}

// RULE 3, and a click on no link
{
  const root = fakeRoot();
  const opened = [];
  wireOpenLinks(root, (u) => opened.push(u));
  root.click(fakeButton(undefined));
  root.click({ closest: () => null });
  root.click(null);
  check("RULE 3: a button with no URL opens nothing", opened.length === 0, JSON.stringify(opened));
}

if (failures > 0) {
  console.error(`\n${failures} of ${checks} open link checks FAILED`);
  process.exit(1);
}
console.log(`open link checks: ${checks} passed`);
