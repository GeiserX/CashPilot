#!/usr/bin/env node
// Browser-free checks on a service that its provider ended ("discontinued").
//
// THE RULE: one red card and one red badge say it, and nothing else about that service
// asks for an action. The last good balance has its date. A service that lives keeps
// every one of its rows, its error too.
//
//   node scripts/discontinued_check.mjs      # against ./.harness-build
import assert from "node:assert/strict";
import { attentionItems, renderAttention } from "../.harness-build/render/attention.js";
import { discontinuedSlugs, offeredFence, serviceName } from "../.harness-build/render/not_offered.js";
import { renderFenceStatusLine } from "../.harness-build/render/fence_status.js";
import { renderServicesTable } from "../.harness-build/render/services.js";

const ready = { available: true, reason: "running", kind: "docker" };
const standIn = { available: false, reason: "not_implemented", kind: "" };
const stopped = { available: false, reason: "not-running", kind: "" };
const live = { slug: "honeygain", name: "Honeygain", status: "active" };
const dead = (slug, name) => ({ slug, name, status: "dead", discontinued: true });
const deployment = (slug, status = "running", runtime = "docker") => ({ slug, name: `cashpilot-${slug}`, image: `${slug}:1`, status, runtime, cpuPercent: 0, memoryMb: 0 });
const good = (platform, balance = 4.5) => ({ platform, balance, currency: "USD", createdAt: "2026-11-24T10:00:00Z" });
const failed = (platform) => ({ platform, balance: 0, currency: "USD", error: "HTTP 403", createdAt: "2026-12-20T10:00:00Z" });
const text = (html) => html.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ").trim();

// Everything that can be wrong with a service, for the dead one and for the one that lives.
const slugs = ["peer2profit", "honeygain"];
const each = (value) => Object.fromEntries(slugs.map((slug) => [slug, value(slug)]));
const full = {
  runtime: ready, services: [live], notOffered: [dead("peer2profit", "Peer2Profit")],
  deployments: slugs.map((slug) => deployment(slug, "exited")),
  copies: each((slug) => [{ ...deployment(slug, "exited"), instance: 2 }]),
  earnings: [good("peer2profit"), failed("honeygain")],
  outdated: slugs, drift: each(() => ["image"]), health: each(() => ({ crashes: 9 })), noRemove: "",
};
const about = (items, name) => items.filter((item) => item.what === name);
const items = attentionItems(full);
const [card, ...others] = about(items, "Peer2Profit");
assert.equal(others.length, 0, "one card, and no other row about the service");
assert.equal(items[0], card, "it stands first");
assert.equal(card.level, "fail");
assert.equal(card.tag, "Discontinued");
assert.match(card.why, /Your last recorded balance \(\$4\.50, 24 Nov 2026\)/);
assert.match(card.actions, /data-row-action="remove" data-slug="peer2profit"/);
assert.equal((card.actions.match(/<button/g) || []).length, 1, "Remove is the only button");
assert.equal(about(items, "Honeygain").length, 6, "the service that lives keeps every row");
assert.ok(about(items, "Honeygain").some((item) => item.why.includes("HTTP 403")), "its error stays visible");

// A provider that also reports the account as disabled, and a loop: still one card.
for (const report of [{ state: "account_disabled" }, { state: "failing", looping: true, reasons: ["loop"] }]) {
  const both = attentionItems({ ...full, producerStates: each((slug) => ({ slug, ...report })) });
  assert.equal(about(both, "Peer2Profit").length, 1);
  assert.ok(about(both, "Honeygain").length >= 1);
}

// The LAN fence: its card names only the services that live, and with none of them there is
// no card.
const fenced = (change, over = {}) => attentionItems({ ...full, isolation: { mode: "legacy", state: "applied", setting: "", waiting: [], outside: [], outsideStopped: [], ...change }, ...over });
const exposed = (change) => fenced(change).filter((item) => item.tag === "Exposed");
assert.deepEqual(exposed({ outside: ["peer2profit"], outsideStopped: ["peer2profit"] }), [], "nobody else is outside");
const [lan, ...moreLan] = exposed({ outside: slugs, outsideStopped: slugs });
assert.equal(moreLan.length, 0);
assert.equal(lan.what, "Honeygain", "one service, by its name");
assert.ok(text(lan.why).includes("Honeygain") && !text(lan.why).includes("Peer2Profit"), lan.why);
assert.equal((lan.why.match(/Honeygain/g) || []).length, 2, "the running and the stopped list");
const gate = (waiting) => fenced({ mode: "on", state: "failed", waiting }).find((item) => item.tag === "Fence down").why;
assert.equal(gate(["peer2profit"]), gate([]), "nothing is said about the one that ended");
assert.equal(gate(slugs), gate(["honeygain"]));
assert.ok(gate(slugs).includes("Honeygain"));

// The line under the numbers and the question before "Turn on isolation" count them neither.
const line = (outside, state) => text(renderFenceStatusLine(offeredFence({ mode: "on", state: "applied", setting: "auto", inside: ["honeygain"], outside }, state), ready));
assert.equal(line(slugs, full), line(["honeygain"], full));
assert.notEqual(line(slugs, full), line(slugs, { notOffered: [] }), "one that lives is counted");
assert.deepEqual(offeredFence({ mode: "legacy", outside: slugs }, full).outside, ["honeygain"]);
assert.equal(offeredFence(null, full), null);

// No good reading: that is said, and no zero stands there.
for (const earnings of [[], [failed("peer2profit")]]) {
  const [none, ...more] = about(attentionItems({ ...full, earnings }), "Peer2Profit");
  assert.equal(more.length, 0, "no row about the failed read");
  assert.match(none.why, /No balance is known\.$/);
  assert.doesNotMatch(text(none.why), /0\.00|403/);
}

// Remove is there only when it can happen.
const button = (change) => about(attentionItems({ ...full, ...change }), "Peer2Profit")[0];
assert.equal(button({ runtime: standIn }).actions, "", "Docker is a stand-in");
assert.equal(button({ noRemove: "Not available" }).actions, "", "the command is missing");
assert.match(button({ runtime: stopped }).actions, / disabled /, "Docker is stopped");
assert.ok(button({ runtime: stopped }).blocked, "and the way to start it");
assert.doesNotMatch(button({ runtime: stopped, deployments: [deployment("peer2profit", "exited", "native")] }).actions, / disabled/, "a native app needs no Docker");

// Another reason for not being on offer gives the name, and no card and no badge.
const broken = { ...full, notOffered: [{ ...dead("peer2profit", "Peer2Profit"), status: "broken", discontinued: false }] };
assert.ok(!attentionItems(broken).some((item) => item.tag === "Discontinued"));
assert.equal(serviceName(broken, "peer2profit"), "Peer2Profit");
assert.equal(serviceName(broken, "never-heard"), "never-heard");
assert.equal(discontinuedSlugs(null).size, 0);

// A name is text, never markup.
const hostile = { ...full, notOffered: [dead("peer2profit", "<img src=x>")] };
assert.ok(!renderAttention(attentionItems(hostile), 0, 1).includes("<img"));

// The table.
const table = (change = {}) => renderServicesTable({ ...full, displayCurrency: "USD", ...change });
const rowOf = (html, name) => html.split('<tr class="breakdown-row">').find((row) => row.includes(name));
const over = rowOf(table(), "Peer2Profit");
const alive = rowOf(table(), "Honeygain");
assert.match(over, /class="badge tone-fail" data-discontinued title="[^"]+">Discontinued</);
assert.match(text(over), /\$4\.50 last known, 24 Nov 2026/);
for (const action of ["collect", "start"]) {
  assert.ok(!over.includes(`data-row-action="${action}"`), `no ${action}`);
  assert.ok(alive.includes(`data-row-action="${action}"`), `${action} of the service that lives`);
}
for (const action of ["logs", "remove"]) assert.ok(over.includes(`data-row-action="${action}"`), action);
// The icon follows the same rule as the button of the notice, for every service.
const removeIcon = (html) => html.match(/<button[^>]*data-row-action="remove"[^>]*>/)[0];
for (const name of ["Peer2Profit", "Honeygain"]) {
  assert.doesNotMatch(removeIcon(rowOf(table(), name)), / disabled/, name);
  const off = removeIcon(rowOf(table({ noRemove: "Not available" }), name));
  assert.match(off, / disabled title="[^"]*Not available/, name);
}
assert.ok(!over.includes("needs fixing") && alive.includes("needs fixing"));
assert.ok(!alive.includes("data-discontinued") && !alive.includes("last known"));
assert.match(alive, /title="HTTP 403"/, "the error of a service that lives stays in its row");
const never = text(rowOf(table({ earnings: [failed("peer2profit")] }), "Peer2Profit"));
assert.match(never, /No balance is known\./);
assert.doesNotMatch(never, /0\.00/);

// It does not run here and has a balance: the badge and the date, and no Collect.
const elsewhere = rowOf(table({ deployments: [deployment("honeygain")] }), "Peer2Profit");
assert.ok(elsewhere.includes("data-discontinued") && elsewhere.includes("last known, 24 Nov 2026"));
assert.ok(!elsewhere.includes("data-row-action"));

// No address in anything that is drawn for it.
assert.ok(!/https?:/.test(over + elsewhere + JSON.stringify(card)));
console.log("discontinued: all checks passed");
