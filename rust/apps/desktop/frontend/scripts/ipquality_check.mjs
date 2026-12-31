#!/usr/bin/env node
// Browser-free checks on the IP checks badge, the Fleet page's "This computer's
// line" row and the Settings card (render/ipquality.ts), and the badge on the
// proxy cards (render/proxies.ts). Every check reads rendered HTML.
//
//   1. OFF AND NOT_PUBLIC DRAW NOTHING: no badge, no line, no score.
//   2. EACH VERDICT HAS ITS OWN CLASS and its number; unknown has no number.
//   3. TOR WINS THE WORD, then VPN, then the network type.
//   4. THE TITLE LISTS THE REASONS AND SAYS IT CAME FROM THE LOCAL LISTS ONLY, and
//      that IP checks sent the address to no lookup service.
//   5. EVERYTHING THE BACKEND SENT IS ESCAPED: the address and the network name.
//   6. "THIS COMPUTER'S LINE" shows the address and its badge, and nothing when the
//      address is unknown, checks are off, or the lists have nothing on it.
//   7. A PROXY EXIT AND A COPY'S EXIT CARRY THE BADGE; AN UNKNOWN EXIT IS STILL AN EM
//      DASH WITH NO BADGE.
//   8. THE SETTINGS CARD offers off and local with one help line each, checks the
//      saved mode, and counts the lists on this computer.
//   9. ANOTHER LANGUAGE draws its own words.
//
//   node scripts/ipquality_check.mjs      # against ./.harness-build

import { setLocale } from "../.harness-build/render/i18n.js";
import { badgeTitle, drawsScore, ipBadge, ipChecksSaves, renderIPChecksCard, renderThisLine, thisLineHolder } from "../.harness-build/render/ipquality.js";
import { renderProxyCard } from "../.harness-build/render/proxies.js";

let failures = 0;
let checks = 0;
function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const flags = (extra = {}) => ({ hosting: false, vpn: false, proxy: null, tor: false, abuse: false, ...extra });
const score = (extra = {}) => ({
  ip: "203.0.113.7", verdict: "fair", score: 63, ipType: "residential", flags: flags(),
  asn: { number: 64500, name: "EXAMPLE-BROADBAND", country: "DE" }, reasons: ["residential_asn"],
  mode: "local", state: "local_only", ...extra,
});

// RULE 1
{
  const off = score({ mode: "off", state: "off", verdict: "unknown", score: null, reasons: [] });
  check("RULE 1: off draws no badge", ipBadge(off) === "", ipBadge(off));
  check("RULE 1: off draws no line", renderThisLine(off) === "", renderThisLine(off));
  const notPublic = score({ ip: "", state: "not_public", verdict: "unknown", score: null, reasons: [] });
  check("RULE 1: not_public draws no badge", ipBadge(notPublic) === "", ipBadge(notPublic));
  check("RULE 1: not_public draws no line", renderThisLine(notPublic) === "");
  check("RULE 1: a missing score draws nothing", ipBadge(null) === "" && ipBadge(undefined) === "" && renderThisLine(null) === "");
  check("RULE 1: drawsScore agrees", !drawsScore(off) && !drawsScore(notPublic) && drawsScore(score()));
}

// RULE 2
{
  const good = ipBadge(score({ verdict: "good", score: 100, reasons: ["worker_says_residential"] }));
  const fair = ipBadge(score());
  const poor = ipBadge(score({ verdict: "poor", score: 27, ipType: "hosting", flags: flags({ hosting: true }), reasons: ["hosting_list"] }));
  const unknown = ipBadge(score({ verdict: "unknown", score: null, ipType: "unknown", asn: null, flags: flags({ hosting: null, vpn: null, tor: null, abuse: null }), reasons: ["no_data"] }));
  check("RULE 2: good has its class", /class="badge ipq ipq-good tone-ok" data-ipq="good"/.test(good), good);
  check("RULE 2: fair has its class", /class="badge ipq ipq-fair" data-ipq="fair"/.test(fair), fair);
  check("RULE 2: poor has the warning class", /class="badge ipq ipq-poor tone-warn" data-ipq="poor"/.test(poor), poor);
  check("RULE 2: unknown is muted", /class="badge ipq ipq-unknown tone-muted" data-ipq="unknown"/.test(unknown), unknown);
  check("RULE 2: the number sits beside the verdict", />Home line · good 100</.test(good) && />Home line · fair 63</.test(fair) && />Datacentre · poor 27</.test(poor), `${good}\n${fair}\n${poor}`);
  check("RULE 2: unknown has no number and says so", />Not rated yet</.test(unknown) && !/\d+</.test(unknown.replace(/title="[^"]*"/, "")), unknown);
  const odd = ipBadge(score({ verdict: "excellent", score: 99 }));
  check("RULE 2: a verdict this build does not know reads as unknown", /data-ipq="unknown"/.test(odd) && !odd.includes("99<"), odd);
  const typeless = ipBadge(score({ verdict: "poor", score: 31, ipType: "unknown", asn: null, reasons: ["ipsum_listed"], flags: flags({ abuse: true }) }));
  check("RULE 2: a poor address with no type shows only the verdict", />poor 31</.test(typeless), typeless);
}

// RULE 3
{
  const tor = ipBadge(score({ verdict: "poor", score: 12, ipType: "hosting", flags: flags({ tor: true, hosting: true, vpn: true }), reasons: ["tor_exit", "vpn", "hosting_list"] }));
  check("RULE 3: Tor wins the word over VPN and datacentre", />Tor exit · poor 12</.test(tor), tor);
  const vpn = ipBadge(score({ verdict: "poor", score: 22, ipType: "hosting", flags: flags({ vpn: true }), reasons: ["vpn", "hosting_guess"] }));
  check("RULE 3: VPN wins over the type", />VPN · poor 22</.test(vpn), vpn);
  const torNoType = ipBadge(score({ verdict: "poor", score: 23, ipType: "hosting", flags: flags({ tor: true }), asn: null, reasons: ["tor_exit"] }));
  check("RULE 3: a Tor exit with a hosting type still reads Tor", />Tor exit · poor 23</.test(torNoType), torNoType);
}

// RULE 4
{
  const s = score({ verdict: "poor", score: 23, reasons: ["residential_asn", "drop_listed"], flags: flags({ abuse: true }) });
  const title = badgeTitle(s);
  check("RULE 4: the reasons are in the title, in order", title.startsWith("on no datacentre or VPN list downloaded here, so likely a home line, but not confirmed; on the Spamhaus DROP list of hijacked networks."), title);
  check("RULE 4: the title says local lists only, sent to no lookup service", title.includes("From the local lists only; IP checks sent this address to no lookup service."), title);
  check("RULE 4: the title names the network", title.endsWith("\nAS64500 EXAMPLE-BROADBAND (DE)"), title);
  const badge = ipBadge(s);
  check("RULE 4: the badge carries that title", badge.includes('title="on no datacentre or VPN list downloaded here, so likely a home line, but not confirmed; on the Spamhaus DROP list of hijacked networks. From the local lists only; IP checks sent this address to no lookup service.\nAS64500 EXAMPLE-BROADBAND (DE)"'), badge);
  const unknownCode = badgeTitle(score({ reasons: ["something_new", "tor_exit"] }));
  check("RULE 4: an unknown reason code is left out, not shown raw", !unknownCode.includes("something_new") && unknownCode.startsWith("a Tor exit."), unknownCode);
  for (const [code, words] of [["vpn", "on a VPN list"], ["hosting_list", "on a datacentre list"], ["hosting_guess", "sounds like a hosting company"], ["ipsum_listed", "3 or more threat feeds"], ["no_data", "nothing on this address yet"], ["worker_says_hosting", "reports a hosting connection"], ["worker_says_residential", "reports a home connection"]]) {
    check(`RULE 4: ${code} in words`, badgeTitle(score({ reasons: [code] })).includes(words), badgeTitle(score({ reasons: [code] })));
  }
}

// RULE 5
{
  const evil = score({ ip: '203.0.113.7"><img src=x onerror=alert(1)>', asn: { number: 64500, name: '<script>alert("x")</script>', country: "D&E" } });
  const badge = ipBadge(evil);
  check("RULE 5: the network name is escaped in the title", !badge.includes("<script>") && badge.includes("&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;") && badge.includes("D&amp;E"), badge);
  const line = renderThisLine(evil);
  check("RULE 5: the address is escaped on the line", !line.includes("<img") && line.includes("&lt;img src=x onerror=alert(1)&gt;"), line);
}

// RULE 6
{
  const line = renderThisLine(score());
  check("RULE 6: the line shows the address and its badge", /data-this-line>This computer's line: <span class="mono">203\.0\.113\.7<\/span> <span class="badge ipq ipq-fair"/.test(line), line);
  check("RULE 6: nothing for an unknown verdict", renderThisLine(score({ verdict: "unknown", score: null, reasons: ["no_data"] })) === "");
  check("RULE 6: nothing without an address", renderThisLine(score({ ip: "" })) === "");
  // The holder is drawn even with no line yet, so the Fleet poll can fill it in.
  check("RULE 6: an empty holder while there is no line", thisLineHolder(null) === "<div data-this-line-holder></div>", thisLineHolder(null));
  const held = thisLineHolder(score());
  check("RULE 6: the holder wraps the line", held === `<div data-this-line-holder>${renderThisLine(score())}</div>` && held.includes("data-this-line>"), held);
}

// RULE 7
{
  const proxy = {
    id: 3, name: "Gate", kind: "socks5", host: "gate.example.net", port: 7000, exitNode: "", loginServer: "", rotating: false,
    secrets: { username: false, password: false, auth_key: false },
    cap: { enabled: false, capBytes: 0, thresholdPct: 90, resetDay: 0, usedBytes: 0, periodStart: "", cappedAt: "", capReason: "" },
    lastExitIp: "198.51.100.4", lastCountry: "NL", lastCheckedAt: "", lastTest: null,
    lastExitScore: score({ ip: "198.51.100.4", verdict: "poor", score: 27, ipType: "hosting", flags: flags({ hosting: true }), reasons: ["hosting_list"] }),
    copies: [
      { slug: "bitping", name: "Bitping", status: "running", tunnelStatus: "running", exitIp: "198.51.100.4", exitCountry: "NL", stoppedByCap: false,
        exitScore: score({ ip: "198.51.100.4", verdict: "poor", score: 27, ipType: "hosting", flags: flags({ hosting: true }), reasons: ["hosting_list"] }) },
      { slug: "honeygain", name: "Honeygain", status: "exited", tunnelStatus: "exited", exitIp: "", exitCountry: "", stoppedByCap: false, exitScore: null },
    ],
  };
  const card = renderProxyCard(proxy);
  check("RULE 7: the proxy's exit carries its badge", /Exit 198\.51\.100\.4 \(NL\) <span class="badge ipq ipq-poor tone-warn"[^>]*>Datacentre · poor 27<\/span>/.test(card), card);
  check("RULE 7: the copy's exit carries its badge", /exit 198\.51\.100\.4 \(NL\) <span class="badge ipq ipq-poor/.test(card), card);
  check("RULE 7: an unknown copy exit is an em dash with no badge", /<strong>Honeygain<\/strong> &middot; exited &middot; exit &mdash;(?! <span class="badge ipq)/.test(card), card);
  check("RULE 7: two badges, one per known exit", (card.match(/class="badge ipq /g) || []).length === 2, card);
  const offCard = renderProxyCard({ ...proxy, lastExitScore: score({ mode: "off", state: "off" }), copies: [] });
  check("RULE 7: with checks off, no badge on the card", !offCard.includes("badge ipq"), offCard);
  const olderBackend = renderProxyCard({ ...proxy, lastExitScore: undefined, copies: [] });
  check("RULE 7: an older backend (no score field) draws no badge", !olderBackend.includes("badge ipq") && olderBackend.includes("Exit 198.51.100.4 (NL)"), olderBackend);
  const unseen = renderProxyCard({ ...proxy, lastExitIp: "", lastExitScore: score(), copies: [] });
  check("RULE 7: an exit nobody has seen gets no badge, even with a score", unseen.includes("Exit &mdash;") && !unseen.includes("badge ipq"), unseen);
}

// RULE 8
{
  const lists = (n) => Array.from({ length: 8 }, (_, i) => ({ id: `l${i}`, source: "dc_list", present: i < n, rows: i < n ? 10 : null, ageSeconds: i < n ? 60 : null }));
  const local = renderIPChecksCard({ mode: "local", lists: lists(3), networks: { present: true, ageSeconds: 60, rows: 1000 } });
  check("RULE 8: the card has a title", local.includes('<span class="card-title">IP checks</span>'), local);
  check("RULE 8: local is offered and checked", /value="local" checked \/>\s*<span><strong>Local lists \(default\)<\/strong><small class="muted">CashPilot Club downloads public datacentre, VPN, Tor and abuse lists and rates each exit on this computer\. IP checks send no address to a lookup service\.<\/small>/.test(local), local);
  check("RULE 8: off is offered with its help line, not checked", /value="off" \/>\s*<span><strong>Off<\/strong><small class="muted">No ratings, and no IP-check list downloads\. While Activity is on, it still downloads its network table\.<\/small>/.test(local), local);
  check("RULE 8: the count includes the network table", local.includes("Lists on this computer: 4 of 9."), local);
  const off = renderIPChecksCard({ mode: "off", lists: lists(0), networks: { present: false, ageSeconds: null, rows: null } });
  check("RULE 8: off is checked when saved", /value="off" checked/.test(off) && !/value="local" checked/.test(off), off);
  check("RULE 8: nothing downloaded counts zero", off.includes("Lists on this computer: 0 of 9."), off);
  check("RULE 8: exactly two choices", (local.match(/type="radio"/g) || []).length === 2, local);
}

// RULE 8b: a Settings draw that read the mode before a save of it ended draws
// the saved mode, not what it read; a draw that began after the save draws what
// it read.
{
  const saves = ipChecksSaves();
  const localView = { mode: "local", lists: [], networks: { present: false, ageSeconds: null, rows: null } };
  const offView = { ...localView, mode: "off" };
  const before = saves.began();
  check("RULE 8b: no save, the read is drawn", saves.toDraw(before, localView) === localView);
  saves.saved(offView);
  check("RULE 8b: a save during the draw wins", saves.toDraw(before, localView) === offView);
  const after = saves.began();
  check("RULE 8b: a draw after the save draws what it read", saves.toDraw(after, offView) === offView && saves.toDraw(after, localView) === localView);
}

// RULE 9
{
  setLocale("es", { "ipq.word.residential": "Línea doméstica", "ipq.verdict.fair": "regular", "ipq.thisLine": "Línea de este ordenador: {ip}" });
  const line = renderThisLine(score());
  check("RULE 9: Spanish words", line.includes("Línea de este ordenador: <span") && line.includes(">Línea doméstica · regular 63<"), line);
  setLocale("en");
}

if (failures) {
  console.error(`\n${failures} of ${checks} IP checks checks failed`);
  process.exit(1);
}
console.log(`ipquality: ${checks} checks passed`);
