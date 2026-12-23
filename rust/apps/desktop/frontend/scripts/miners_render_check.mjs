#!/usr/bin/env node
// Browser-free checks on Fleet > a device's LAN miners (render/miners.ts).
//
// THE RULE: a figure the miner did not report is left out, never drawn as 0, and
// a reading that is old, from the future, or from a device that went offline is
// drawn as stale. Every address and figure below is invented.
//
//   node scripts/miners_render_check.mjs      # against ./.harness-build

import { readFileSync } from "node:fs";
import { minerErrorText, minerListErrorText, minerRows, minersToDraw, minerTick, renderMiners, tickGate, watchesMiners } from "../.harness-build/render/miners.js";
import { setLocale } from "../.harness-build/render/i18n.js";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const NOW = Date.parse("2026-11-25T12:01:00Z");
const READ = "2026-11-25T12:00:30+00:00"; // 30 s before NOW

function device(fields = {}) {
  return {
    target: "axeos://10.0.0.4", protocol: "axeos", ok: true, error: null, read_at: READ,
    hashrate_ghs: null, hashrate_avg_ghs: null, watts: null, temp_c: null, vr_temp_c: null,
    best_diff: null, best_session_diff: null, uptime_s: null, model: null, firmware: null,
    pool_url: null, pool_user: null, ...fields,
  };
}
const snap = (devices, fields = {}) => ({ read_at: READ, errors: [], devices, ...fields });
const text = (html) => html.replace(/<[^>]+>/g, " ").replace(/\s+/g, " ").trim();

check("no snapshot draws nothing", renderMiners(null, true, NOW) === "" && renderMiners(undefined, true, NOW) === "");

// A miner that reported only its hash rate shows only that.
{
  const html = renderMiners(snap([device({ hashrate_ghs: 1000 })]), true, NOW);
  const t = text(html);
  check("hash rate in TH/s", t.includes("1 TH/s"), t);
  check("unknown watts, temperature and pool are left out", !/ W\b|°C|J\/TH|Pool|User|Up /.test(t), t);
  check("no zero stands in for an unknown figure", !/\b0(\.0+)? (W|°C|J\/TH)/.test(t), t);
  check("a fresh good reading is drawn ok", html.includes('class="runtime-dot ok"') && t.includes("Read 30 s ago"), html);
  check("no running cost or currency", !/\$|USD|EUR|cost|month/i.test(t), t);
}

// A reported zero is a reading, and is drawn.
{
  const t = text(renderMiners(snap([device({ hashrate_ghs: 0, watts: 0 })]), true, NOW));
  check("a reported 0 W is drawn", t.includes("0 W"), t);
  check("no efficiency from a zero hash rate", !t.includes("J/TH"), t);
}

// Every figure, as a busy AxeOS reports them.
{
  const html = renderMiners(
    snap([device({
      hashrate_ghs: 1000, hashrate_avg_ghs: 900, watts: 17.5, temp_c: 59.875, vr_temp_c: 71.5, best_diff: 483000,
      uptime_s: 3725, model: "BM1368", firmware: "v2.12", pool_url: "stratum+tcp://pool.example:3333", pool_user: "fixture.rig",
    })]),
    true, NOW,
  );
  const t = text(html);
  for (const want of ["axeos://10.0.0.4 · BM1368 · v2.12", "0.9 TH/s avg", "17.5 W", "17.5 J/TH", "59.875 °C", "71.5 °C regulator", "Best 483k", "Pool pool.example:3333", "User fixture.rig", "Up 1 h 2 m"]) {
    check(`shows ${want}`, t.includes(want), t);
  }
  check("an AxeOS figure says it is DC at the board", html.includes("DC at the board"), html);
}

// Stale: old, from the future, or the device is offline.
{
  const old = renderMiners(snap([device({ hashrate_ghs: 1, read_at: "2026-11-25T11:50:00+00:00" })]), true, NOW);
  check("a reading older than 180 s is stale", old.includes('class="muted"') && text(old).includes("Last read 660 s ago") && old.includes('aria-label="Stale"'), old);
  const ahead = renderMiners(snap([device({ hashrate_ghs: 1, read_at: "2026-11-25T12:05:00+00:00" })]), true, NOW);
  check("a reading from the future is stale", ahead.includes('class="muted"') && text(ahead).includes("ahead of this computer"), ahead);
  const offline = renderMiners(snap([device({ hashrate_ghs: 1 })]), false, NOW);
  const unreadable = renderMiners(snap([device({ hashrate_ghs: 1, read_at: "+010000-01-01T00:00:00Z?" })]), true, NOW);
  check("a time the window cannot read is stale and has no age", unreadable.includes('aria-label="Stale"') && !/NaN|Infinity/.test(unreadable), unreadable);
  check("an offline device's reading is stale", offline.includes('class="muted"') && !offline.includes("runtime-dot ok"), offline);
}

// A failed read shows why, and no figure.
{
  const html = renderMiners(snap([device({ ok: false, error: "timed out" })]), true, NOW);
  check("a failed read is drawn as failed", html.includes('class="runtime-dot warn"') && html.includes('aria-label="Read failed"'), html);
  check("the reason is shown", text(html).includes("timed out"), html);
  check("HTTP errors keep their code", minerErrorText("HTTP 503") === "HTTP error 503");
  check("an unknown error shows as it came", minerErrorText("odd") === "odd");
}

// Waiting for the first read, and a list with errors.
{
  const waiting = renderMiners({ read_at: null, errors: [], devices: [] }, true, NOW);
  check("before the first read it says so", text(waiting).includes("Waiting for the first reading"), waiting);
  check("after a read with no device it says nothing more", !text(renderMiners(snap([]), true, NOW)).includes("Waiting"));
  const errs = renderMiners(snap([], { errors: ["Miner entry 2: expected axeos://host[:port] or cgminer://host[:port]", "axeos://203.0.113.9: address not allowed", "CASHPILOT_MINERS accepts up to 64 entries"] }), true, NOW);
  const t = text(errs);
  check("list errors are shown", t.includes("Miner entry 2") && t.includes("axeos://203.0.113.9: address not allowed") && t.includes("up to 64 entries"), t);
}

// Text from a worker is escaped.
{
  const html = renderMiners(snap([device({ hashrate_ghs: 1, model: "<img src=x onerror=alert(1)>", pool_user: '"><b>x' })], { errors: ["<script>alert(1)</script>"] }), true, NOW);
  check("no markup from a worker gets through", !html.includes("<img") && !html.includes("<script>") && !html.includes('"><b>'), html);
}

// Another language: the words change, the figures stay.
{
  const es = JSON.parse(readFileSync(new URL("../src/locales/es.json", import.meta.url), "utf8"));
  setLocale("es", es);
  const t = text(renderMiners(snap([device({ ok: false, error: "refused (401)" })], { errors: ["Miner entry 3: expected axeos://host[:port] or cgminer://host[:port]"] }), true, NOW));
  check("es: the title is translated", t.includes(es["fleet.miner.title"]), t);
  check("es: the error is translated", t.includes(es["fleet.miner.error.refused"]), t);
  check("es: the list error is translated", minerListErrorText("Miner entry 3: expected axeos://host[:port] or cgminer://host[:port]").startsWith("Entrada de minero 3"), t);
  setLocale("en");
}

// The refresh: it runs while Fleet shows a device, a failed read keeps aging the
// last reading, a removed worker's rows go, and an old answer never covers a newer draw.
{
  check("a device with no miner report yet is watched", watchesMiners({ devices: [{ id: 1, status: "online" }], miners: {} }));
  check("a fleet with no device is not watched", !watchesMiners({ devices: [], miners: {} }));
  const last = { devices: [{ id: 0, status: "online" }, { id: 7, status: "online" }], miners: { 0: snap([device({})]), 7: snap([device({ target: "axeos://10.0.0.7" })]) } };
  check("a failed read draws the last fleet again", minerTick(last, null) === last);
  check("nothing drawn and nothing read stays nothing", minerTick(null, null) === null);
  const next = { devices: [{ id: 0, status: "online" }], miners: {} };
  check("a read that answers is drawn", minerTick(last, next) === next);
  const blind = minerTick(last, { devices: last.devices, miners: null });
  check("unreadable reports keep the last miners", blind.miners === last.miners);
  check("unreadable reports with no last reading draw none", minerTick(null, { devices: [], miners: null }).miners === null);
  check("a full redraw with unreadable reports keeps the last miners", minersToDraw(last, { devices: last.devices, miners: null }) === last.miners);
  check("a full redraw draws the miners read now", minersToDraw(last, next) === next.miners);
  check("a first full redraw with unreadable reports draws none", minersToDraw(null, { devices: [], miners: null }) === null);
  const rows = minerRows(next, ["0", "7"], NOW);
  check("a worker the fleet no longer has loses its rows", rows["7"] === "");
  check("a device the fleet still has keeps its rows drawn", typeof rows["0"] === "string");
  const kept = minerRows(last, ["7"], NOW)["7"];
  check("the rows of a listed worker are drawn", kept.includes("10.0.0.7"), kept);
  const fresh = minerRows(last, ["7"], NOW)["7"];
  const later = minerRows(minerTick(last, null), ["7"], NOW + 200_000)["7"];
  check("the last reading turns stale while reads fail", !fresh.includes('aria-label="Stale"') && later.includes('aria-label="Stale"'), later);
  const gate = tickGate();
  const first = gate.start();
  check("a refresh starts", first !== null);
  check("a second refresh waits for the first", gate.start() === null);
  gate.drew();
  check("a refresh that started before a full draw is dropped", gate.finish(first) === false);
  const second = gate.start();
  check("the next refresh after it runs and is drawn", second !== null && gate.finish(second) === true);
}

console.log(`${checks - failures}/${checks} miner render checks passed`);
if (failures) process.exit(1);
