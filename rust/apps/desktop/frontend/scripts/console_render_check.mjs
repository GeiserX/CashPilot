#!/usr/bin/env node
// Browser-free checks on the console dashboard: the attention list, the bar
// chart, the services table and the catalog table.
//
// The rules they guard:
//
//   1. Everything a person must act on is listed, failures first, each with the
//      action that fixes it; an empty list says what it checked.
//   2. A balance with no reading is an em dash, never 0.00, in the table as in
//      the earning chip. A figure is in the display currency only when a live
//      rate converted it.
//   3. A platform CashPilotClub reads but does not run here keeps its row.
//   4. The catalog keeps the sign-up (referral) link on every row that has one.
//   5. A mining service is labelled Mining and gets its own catalog tab and wizard
//      card, instead of showing only under All with the raw word "mining".
//
// It drives the REAL functions and asserts on the HTML they return, never on
// source text.
//
//   node scripts/console_render_check.mjs     # against ./.harness-build

import { attentionItems, renderAttention } from "../.harness-build/render/attention.js";
import { chartWindow, niceMax, renderEarningsBars } from "../.harness-build/render/chart.js";
import { renderServicesTable, SERVICE_COLUMNS } from "../.harness-build/render/services.js";
import { catalogFilterTabs, catalogRow, renderCatalogTable, wizardCategoryChoices, wizardCategoryCopy } from "../.harness-build/render/catalog.js";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const services = [
  { slug: "honeygain", name: "Honeygain" },
  { slug: "iproyal", name: "IPRoyal Pawns" },
  { slug: "repocket", name: "Repocket" },
  { slug: "mysterium", name: "MystNodes" },
];
const dep = (slug, status) => ({ slug, containerId: slug, name: `cashpilot-${slug}`, image: `${slug}/img`, status, runtime: "docker", cpuPercent: 1, memoryMb: 10, customImage: "", instances: 1 });
const runtimeOk = { available: true, nativeAvailable: true, message: "" };

// ---------------------------------------------------------------------------
// RULE 1: the attention list
// ---------------------------------------------------------------------------
const items = attentionItems({
  runtime: runtimeOk,
  services,
  deployments: [dep("honeygain", "running"), dep("iproyal", "exited")],
  copies: { honeygain: [{ slug: "honeygain", containerId: "h2", name: "cashpilot-honeygain-2", image: "i", status: "restarting", cpuPercent: 0, memoryMb: 0, instance: 2 }] },
  earnings: [{ platform: "repocket", error: '<img src=x onerror=alert(1)>' }],
  outdated: ["honeygain"],
  health: { iproyal: { score: 20, uptimePercent: 30, samples: 9, restarts: 0, crashes: 4, stops: 0 } },
});
const tags = items.map((i) => i.tag);
check("RULE 1: a stopped container is listed as Down", tags.includes("Down"), tags.join(","));
check("RULE 1: failures sort before warnings", items[0].level === "fail" && items.slice(1).every((i) => i.level === "warn"), tags.join(","));
const downRow = items.find((i) => i.tag === "Down");
check("RULE 1: Down offers Start for that service", /data-row-action="start" data-slug="iproyal"/.test(downRow.actions), downRow.actions);
const copyRow = items.find((i) => i.where === "copy 2");
check("RULE 1: a copy that is not up is listed, and its buttons act on that copy", copyRow && copyRow.tag === "Degraded" && /data-copy="2"/.test(copyRow.actions), JSON.stringify(copyRow));
check("RULE 1: a running service is not listed", !items.some((i) => i.what === "Honeygain" && (i.tag === "Down" || i.tag === "Degraded") && !i.where));
const noReading = items.find((i) => i.tag === "No reading");
check("RULE 1: a collector error is listed with a way to fix the credentials", noReading && /data-open-service="repocket"/.test(noReading.actions), JSON.stringify(noReading));
check("RULE 1: the error text is escaped", noReading && !noReading.why.includes("<img") && noReading.why.includes("&lt;img"), noReading?.why);
check("RULE 1: an outdated image is listed", tags.includes("Outdated"));
check("RULE 1: repeated crashes are listed", tags.includes("Unstable"));
const offline = attentionItems({ runtime: { available: false, nativeAvailable: false, message: "Docker is not running." }, services, deployments: [], earnings: [] });
check("RULE 1: no runtime at all is a failure", offline.length === 1 && offline[0].level === "fail" && offline[0].why.includes("Docker is not running."), JSON.stringify(offline));
// Native alone is not an outage, but Docker is still missing: one warning row with
// the way to set it up, never a failure and never the all-clear line.
const nativeAlone = attentionItems({ runtime: { available: false, nativeAvailable: true, message: "" }, services, deployments: [], earnings: [] });
check("RULE 1: native alone is not an outage", !nativeAlone.some((i) => i.level === "fail" || i.tag === "Offline"), JSON.stringify(nativeAlone));
check("RULE 1: native alone still asks for Docker, with Set up Docker", nativeAlone.length === 1 && nativeAlone[0].level === "warn" && nativeAlone[0].actions.includes('data-view="runtime"'), JSON.stringify(nativeAlone));
const dockerDown = attentionItems({ runtime: { available: false, nativeAvailable: true, message: "Docker is not running." }, services, deployments: [{ ...dep("honeygain", "exited"), runtime: "docker" }], earnings: [] });
check("RULE 1: Docker down with container services stored is an outage, even with native up", dockerDown.some((i) => i.tag === "Offline" && i.what === "Container runtime"), JSON.stringify(dockerDown));
const nativeOnly = attentionItems({ runtime: { available: false, nativeAvailable: true, message: "" }, services, deployments: [{ ...dep("honeygain", "running"), runtime: "native" }], earnings: [] });
check("RULE 1: a native-only install with Docker absent is not an outage", !nativeOnly.some((i) => i.tag === "Offline"), JSON.stringify(nativeOnly));
const orphanCopy = attentionItems({ runtime: runtimeOk, services, deployments: [], copies: { iproyal: [{ slug: "iproyal", containerId: "c", name: "cashpilot-iproyal-2", image: "i", status: "exited", cpuPercent: 0, memoryMb: 0, instance: 2 }] }, earnings: [] });
check("RULE 1: a stopped copy is listed even when its first copy is missing", orphanCopy.some((i) => i.tag === "Down" && i.where === "copy 2"), JSON.stringify(orphanCopy));
check("RULE 1: an unreadable balance can be retried as well as fixed", noReading && /data-row-action="collect" data-slug="repocket"/.test(noReading.actions), noReading?.actions);
// A service the runtime keeps starting again is ONE row, from the loop the health
// check computed, whatever the crash count: a loop found from the runtime's restart
// count has no crash recorded at all. Its why is the check's own sentences, escaped.
const loopReport = { slug: "honeygain", state: "failing", looping: true, reasons: ["It keeps restarting, so it never runs long enough to earn.", "<b>refused</b>"] };
const loopInput = (crashes, status) => ({
  runtime: runtimeOk,
  services,
  deployments: [dep("honeygain", status)],
  earnings: [],
  health: { honeygain: { score: 90, uptimePercent: 99, samples: 9, restarts: 0, crashes, stops: 0 } },
  producerStates: { honeygain: loopReport },
});
for (const crashes of [0, 1, 2, 3, 7]) {
  for (const status of ["running", "restarting"]) {
    const html = renderAttention(attentionItems(loopInput(crashes, status)), 0, 1);
    const rows = (html.match(/class="attn-row /g) || []).length;
    check(`LOOP: ${crashes} crashes, row ${status}: one row, for the loop`, rows === 1 && html.includes("Restarting repeatedly") && html.includes("Honeygain"), html);
    check(`LOOP: ${crashes} crashes, row ${status}: no second Unstable or Degraded row`, !html.includes("Unstable") && !html.includes("Degraded"), html);
    check(`LOOP: ${crashes} crashes, row ${status}: the why is the check's sentence, escaped`, html.includes("It keeps restarting") && html.includes("&lt;b&gt;refused") && !html.includes("<b>refused"), html);
    check(`LOOP: ${crashes} crashes, row ${status}: the row offers the logs`, /data-row-action="logs" data-slug="honeygain"/.test(html), html);
  }
}
// The controls: no loop, no loop row; and the unstable row still stands on its own.
const noLoop = renderAttention(attentionItems({ ...loopInput(3, "running"), producerStates: { honeygain: { ...loopReport, looping: false } } }), 1, 1);
check("LOOP CONTROL: no loop, no loop row", !noLoop.includes("Restarting repeatedly") && noLoop.includes("Unstable"), noLoop);
const disabledLoop = renderAttention(attentionItems({ ...loopInput(0, "running"), producerStates: { honeygain: { ...loopReport, state: "account_disabled" } } }), 0, 1);
check("LOOP CONTROL: a disabled account is its one card, not a loop as well", !disabledLoop.includes("Restarting repeatedly"), disabledLoop);

const quiet = renderAttention([], 3, 3);
check("RULE 1: an empty list says what it checked", quiet.includes("Nothing needs you. 3 of 3 containers up.") && !quiet.includes("attn-row"), quiet);
const emptyDashboard = renderAttention([], 0, 0, [], { notifications: [{}] });
check("empty dashboard acknowledges the alert", emptyDashboard.includes("Alerts 1") && emptyDashboard.includes("No services deployed yet") && !emptyDashboard.includes("Nothing needs you"));
const unprotected = renderAttention([], 1, 1, [], { stateBackups: [{ state: "none" }, { state: "confirmed" }] });
check("a missing wallet backup prevents an all-clear", unprotected.includes("Back these up 1") && !unprotected.includes("Nothing needs you"));
const both = renderAttention([], 1, 1, [], { notifications: [{}, {}], stateBackups: [{ state: "changed" }] });
check("alerts and changed backups both count", both.includes("Alerts 2") && both.includes("Back these up 1"));
check("a confirmed backup stays quiet", renderAttention([], 1, 1, [], { stateBackups: [{ state: "confirmed" }] }).includes("Nothing needs you"));
const loud = renderAttention(items, 1, 3);
check("RULE 1: the list shows its count", loud.includes(`<span class="count">${items.length}</span>`), loud);
check("CONTROL: rendered rows match the items", (loud.match(/class="attn-row /g) || []).length === items.length, loud);

// ---------------------------------------------------------------------------
// The chart
// ---------------------------------------------------------------------------
const days = Array.from({ length: 30 }, (_, i) => ({ day: `D${i + 1}`, amount: 0.5 + (i % 3) / 10 }));
check("the 7-day window is the last seven days", chartWindow(days, 7).map((d) => d.day).join() === "D24,D25,D26,D27,D28,D29,D30");
check("one bar per day in the window", (renderEarningsBars(days, "USD", 7).match(/<rect /g) || []).length === 7);
check("the 30-day window draws thirty bars", (renderEarningsBars(days, "USD", 30).match(/<rect /g) || []).length === 30);
const flat = renderEarningsBars(days.map((d) => ({ ...d, amount: 0 })), "USD", 7);
check("no money in the window is one line, not a row of empty bars", flat.includes("No earnings in the last") && !flat.includes("<rect"), flat);
const bars7 = renderEarningsBars([{ day: "Oct 29", amount: 0.75 }, { day: "Oct 30", amount: 0.5 }], "USD", 7);
check("a screen reader gets each day's amount, not only the day count", /aria-label="[^"]*Oct 29 \$0\.75, Oct 30 \$0\.50/.test(bars7), bars7.match(/aria-label="[^"]*"/)?.[0]);
check("the axis top is round and covers the data", niceMax(0.73) === 1 && niceMax(1.2) === 2 && niceMax(0) === 1 && niceMax(37) === 50);

// ---------------------------------------------------------------------------
// RULES 2 and 3: the services table
// ---------------------------------------------------------------------------
const cashout = (o = {}) => ({ minAmount: 10, currency: "USD", percent: 40, eligible: false, comparable: true, method: "", dashboardUrl: "", notes: "", ...o });
const item = (platform, o = {}) => ({ platform, name: platform, balance: 4, currency: "USD", balanceDisplay: 4, convertible: true, error: "", cashout: cashout(), ...o });
const table = renderServicesTable({
  services,
  deployments: [dep("honeygain", "running"), dep("iproyal", "exited"), dep("repocket", "running"), dep("mysterium", "running")],
  earnings: [
    { platform: "honeygain", balance: 4, currency: "USD" },
    { platform: "repocket", balance: 0, currency: "USD", error: "login rejected" },
    { platform: "grass", balance: 120, currency: "GRASS" },
  ],
  breakdown: [
    item("honeygain", { cashout: cashout({ percent: 100, eligible: true }) }),
    item("iproyal", { balance: 3.88, balanceDisplay: 3.88 }),
    item("repocket", { balance: 0, balanceDisplay: 0, error: "login rejected" }),
    item("mysterium", { balance: 23.12, currency: "MYST", balanceDisplay: 0, cashout: cashout({ comparable: false }) }),
    item("grass", { name: "Grass", balance: 120, currency: "GRASS", balanceDisplay: 0, convertible: false, cashout: cashout({ comparable: false }) }),
  ],
  copies: { honeygain: [{ slug: "honeygain", containerId: "h2", name: "cashpilot-honeygain-2", image: "i", status: "running", cpuPercent: 0, memoryMb: 0, instance: 2 }] },
  displayCurrency: "EUR",
});
const rowOf = (needle) => (table.split("</tr>").find((r) => r.includes(needle)) || "");
const repocket = rowOf(">Repocket<");
check("RULE 2: an errored balance is an em dash, never 0.00", repocket.includes("&mdash;") && repocket.includes("no reading") && !/0[.,]00/.test(repocket), repocket);
check("the service balance still shows the provider error on hover", repocket.includes('title="login rejected"'), repocket);
const myst = rowOf(">MystNodes<");
check("RULE 2: an unconverted balance stays native and says so", myst.includes("23.12 MYST") && myst.includes("no rate") && !myst.includes("€"), myst);
const converted = renderServicesTable({ services, deployments: [dep("mysterium", "running")], earnings: [], breakdown: [item("mysterium", { balance: 23.12, currency: "MYST", balanceDisplay: 1.82 })], displayCurrency: "USD" });
check("RULE 2: a converted balance shows the display figure with the native one under it", converted.includes("$1.82") && converted.includes("23.12 MYST"), converted);
// unMineable pays in any coin. A pool balance in a coin with no set precision
// shows its small units, as on the web, whether the pool runs here or not.
const unMineable = { slug: "unmineable", name: "unMineable", collector: { accrual: "pool" } };
const unMineableItem = item("unmineable", { balance: 0.0042, currency: "SOL", balanceDisplay: 0, convertible: false, cashout: cashout({ comparable: false }) });
const minedHere = renderServicesTable({ services: [unMineable], deployments: [dep("unmineable", "running")], earnings: [], breakdown: [unMineableItem], displayCurrency: "USD" });
check("an unMineable balance in an unlisted coin keeps its small units", minedHere.includes("0.0042 SOL") && !minedHere.includes("0.00 SOL"), minedHere);
const minedElsewhere = renderServicesTable({ services: [unMineable], deployments: [], earnings: [], breakdown: [unMineableItem], displayCurrency: "USD" });
check("an unMineable balance read but not run here keeps its small units", minedElsewhere.includes("0.0042 SOL"), minedElsewhere);
const grass = rowOf(">Grass<");
check("RULE 3: a platform read but not run here keeps its row", grass.includes("not run by this machine") && grass.includes("120.00 GRASS"), grass);
check("RULE 3: and it offers no container actions", !/data-row-action="(stop|start|remove|logs)"/.test(grass), grass);
const honeygain = rowOf("Honeygain #1");
check("a cash-out-ready balance says so", honeygain.includes("ready") && honeygain.includes("eligible"), honeygain);
check("a minimum in another unit draws no bar", !myst.includes("payout-progress"), myst);
check("a running service offers Stop, a stopped one Start", /data-row-action="stop" data-slug="honeygain"/.test(table) && /data-row-action="start" data-slug="iproyal"/.test(table));
check("every icon button has an accessible name", (table.match(/btn-icon/g) || []).length > 0 && (table.match(/aria-label="/g) || []).length === (table.match(/btn-icon/g) || []).length, "");
const headCols = (table.match(/<th[ >]/g) || []).length;
check("the header has one column per cell", headCols === SERVICE_COLUMNS, String(headCols));
for (const row of table.split("</tr>").filter((r) => r.includes("<td") && !r.includes("colspan"))) {
  const n = (row.match(/<td[ >]/g) || []).length;
  check("every row has as many cells as the header", n === SERVICE_COLUMNS, `${n}: ${row.slice(0, 200)}`);
}
// The cells for the processor and the memory, each with all that is in it.
const DASH = '<span class="muted">&mdash;</span>';
const usageCells = (html) => [...html.matchAll(/<td[^>]*>([\s\S]*?)<\/td>/g)].slice(4, 6).map((cell) => cell[1]);
const sameCells = (html, cpu, memory) => JSON.stringify(usageCells(html)) === JSON.stringify([cpu, memory]);
for (const runtime of ["docker", "native"]) {
  const row = (figures) => renderServicesTable({ services, deployments: [{ ...dep("mysterium", "running"), runtime, ...figures }], earnings: [], displayCurrency: "USD" });
  const unknown = row({ cpuPercent: null, memoryMb: null });
  check(`${runtime}: figures that nobody knows are a dash, never zero`, sameCells(unknown, DASH, DASH), unknown);
  const known = row({ cpuPercent: 28.47, memoryMb: null });
  check(`${runtime}: a figure that is known shows, also when the other is not`, sameCells(known, "28.5%", DASH), known);
  const idle = row({ cpuPercent: 0, memoryMb: 23.77 });
  check(`${runtime}: a measured zero is a zero`, sameCells(idle, "0.0%", "24 MB"), idle);
}
const empty = renderServicesTable({ services, deployments: [], earnings: [], displayCurrency: "USD" });
check("nothing deployed and nothing read is the empty state", empty.includes("No services deployed yet") && !empty.includes("<table"), empty);

// ---------------------------------------------------------------------------
// RULE 4: the catalog
// ---------------------------------------------------------------------------
const svc = (slug, o = {}) => ({ slug, name: slug, category: "bandwidth", shortDescription: `${slug} desc`, description: "", website: `https://${slug}.example`, referral: { signupUrl: `https://${slug}.example/ref/CODE` }, platforms: ["docker"], earnings: { monthlyLow: 0, monthlyHigh: 5, currency: "USD", per: "device", notes: "" }, manualOnly: false, ...o });
const cat = renderCatalogTable([svc("alpha"), svc("beta"), svc("gamma", { manualOnly: true })], [dep("beta", "running")], []);
const alphaRow = cat.split("</tr>").find((r) => r.includes("alpha desc")) || "";
check("RULE 4: the sign-up row carries its own referral link", alphaRow.includes('data-url="https://alpha.example/ref/CODE"'), alphaRow);
check("services running here are listed first", cat.indexOf("beta desc") < cat.indexOf("alpha desc") && cat.indexOf("Deployed here") < cat.indexOf("Not running"), "");
check("a deployed service is managed, not deployed again", /data-service="beta">Manage</.test(cat), cat);
check("a manual-only service is visited, never deployed", /data-url="https:\/\/gamma.example\/ref\/CODE">Visit</.test(cat) && !cat.includes('data-service="gamma"'), cat);
check("the catalog shows no earnings estimate, which goes stale", !cat.includes("$0-5") && !cat.includes("/ device") && cat.includes('colspan="5"') && !cat.includes('colspan="6"'), cat);
const stoppedHere = renderCatalogTable([svc("delta")], [dep("delta", "exited")], []);
check("a deployed but stopped service is not marked running", !stoppedHere.includes("status-dot running") && stoppedHere.includes("status-dot stopped"), stoppedHere);
check("text from the catalog is escaped", !catalogRow(svc("<b>x</b>"), undefined, false).includes("<b>x</b>"));

// ---------------------------------------------------------------------------
// RULE 5: mining services have their own kind, tab and wizard card
// ---------------------------------------------------------------------------
const kindCell = (html) => (html.match(/<\/td>\s*<td>([^<]*)<\/td>/) || [])[1];
const pool = svc("ocean", { category: "mining" });
check("RULE 5: a mining row's kind reads Mining", kindCell(catalogRow(pool, undefined, false)) === "Mining", catalogRow(pool, undefined, false));
check("CONTROL: a bandwidth row's kind reads Bandwidth", kindCell(catalogRow(svc("alpha"), undefined, false)) === "Bandwidth");
check("RULE 5: a catalog with a mining service has a Mining tab after Compute",
  JSON.stringify(catalogFilterTabs([svc("alpha"), pool])) === JSON.stringify(["all", "bandwidth", "depin", "storage", "compute", "mining"]),
  JSON.stringify(catalogFilterTabs([svc("alpha"), pool])));
check("RULE 5: no mining service means no empty Mining tab",
  JSON.stringify(catalogFilterTabs([svc("alpha")])) === JSON.stringify(["all", "bandwidth", "depin", "storage", "compute"]),
  JSON.stringify(catalogFilterTabs([svc("alpha")])));
check("CONTROL: Custom still comes last, after Mining",
  JSON.stringify(catalogFilterTabs([pool, svc("mine", { category: "custom", custom: true })]).slice(-2)) === JSON.stringify(["mining", "custom"]),
  JSON.stringify(catalogFilterTabs([pool, svc("mine", { category: "custom", custom: true })])));
check("RULE 5: the wizard offers Mining when a mining service exists",
  JSON.stringify(wizardCategoryChoices([svc("alpha"), pool])) === JSON.stringify(["bandwidth", "mining"]),
  JSON.stringify(wizardCategoryChoices([svc("alpha"), pool])));
check("CONTROL: the wizard offers no category without a service",
  JSON.stringify(wizardCategoryChoices([svc("alpha")])) === JSON.stringify(["bandwidth"]),
  JSON.stringify(wizardCategoryChoices([svc("alpha")])));
check("RULE 5: the Mining wizard card says what mining means here",
  wizardCategoryCopy("mining") === "Mine with your own hardware, or track a pool you already mine on",
  wizardCategoryCopy("mining"));

// ---------------------------------------------------------------------------
// The provider disabled the account: one card, no Start, no Fix credentials.
// ---------------------------------------------------------------------------
const disabledInput = (supportUrl) => ({
  runtime: runtimeOk,
  services: [{ slug: "iproyal", name: "IPRoyal Pawns", supportUrl }, ...services.slice(2)],
  deployments: [dep("iproyal", "exited")],
  copies: { iproyal: [{ slug: "iproyal", containerId: "c", name: "cashpilot-iproyal-2", image: "i", status: "restarting", cpuPercent: 0, memoryMb: 0, instance: 2 }] },
  earnings: [{ platform: "iproyal", error: "429 Too Many Requests" }],
  health: { iproyal: { score: 10, uptimePercent: 5, samples: 9, restarts: 0, crashes: 9, stops: 0 } },
  producerStates: { iproyal: { slug: "iproyal", state: "account_disabled", reasons: ["IPRoyal Pawns has disabled this account."] } },
});
const disabledItems = attentionItems(disabledInput("https://pawns.app/contact-us/"));
check("a disabled account is one Account disabled card and nothing else for that service",
  disabledItems.length === 1 && disabledItems[0].tag === "Account disabled" && disabledItems[0].level === "fail",
  JSON.stringify(disabledItems.map((i) => i.tag)));
check("the card links the provider's support page and offers no Start",
  disabledItems[0].actions.includes('data-url="https://pawns.app/contact-us/"') && !/data-row-action="start"/.test(disabledItems[0].actions),
  disabledItems[0]?.actions);
const noSupport = attentionItems(disabledInput("javascript:alert(1)"));
check("the card says how to come back once the account is on again", /remove the service and deploy it again/.test(disabledItems[0].why), disabledItems[0]?.why);
check("a support link that is not https:// is not offered", noSupport.length === 1 && noSupport[0].actions === "", noSupport[0]?.actions);
const exitedCopy = { iproyal: [{ slug: "iproyal", containerId: "c", name: "cashpilot-iproyal-2", image: "i", status: "exited", cpuPercent: 0, memoryMb: 0, instance: 2 }] };
const disabledTable = renderServicesTable({ services, deployments: [dep("iproyal", "exited")], copies: exitedCopy, earnings: [], producerStates: disabledInput("").producerStates, displayCurrency: "USD" });
check("the services row offers no Start for a disabled account",
  !/data-row-action="start"[^>]*data-slug="iproyal"|data-slug="iproyal"[^>]*data-row-action="start"/.test(disabledTable) && disabledTable.includes("account disabled"), disabledTable);
const stoppedTable = renderServicesTable({ services, deployments: [dep("iproyal", "exited")], copies: exitedCopy, earnings: [], displayCurrency: "USD" });
check("control: without the verdict the row and its copy still offer Start",
  /data-row-action="start" data-slug="iproyal" title/.test(stoppedTable) && /data-row-action="start" data-slug="iproyal" data-copy="2"/.test(stoppedTable), stoppedTable);

// A confirmed loop: the health column of the service row says it keeps restarting,
// never a green "100 · 100% up" beside the warning. The health score counts no
// restart the runtime made on its own, so it stays perfect through the loop.
const perfect = { honeygain: { score: 100, uptimePercent: 100, samples: 9, restarts: 0, crashes: 0, stops: 0 } };
const loopVerdict = (looping) => ({ honeygain: { slug: "honeygain", state: "failing", looping, reasons: ["It keeps restarting, so it never runs long enough to earn.", "<b>refused</b>"] } });
const loopTable = renderServicesTable({ services, deployments: [dep("honeygain", "running")], earnings: [], health: perfect, producerStates: loopVerdict(true), displayCurrency: "USD" });
const loopRow = loopTable.split("</tr>").find((r) => r.includes(">Honeygain<")) || "";
check("LOOP ROW: the health column says it keeps restarting", loopRow.includes("Restarting repeatedly") && /badge-health tone-fail/.test(loopRow), loopRow);
check("LOOP ROW: no green health pill beside a confirmed loop", !loopRow.includes("100 · 100% up") && !/badge-health tone-ok/.test(loopRow) && !loopRow.includes("Health 100/100"), loopRow);
check("LOOP ROW: the pill's title is the check's sentences, escaped", loopRow.includes("It keeps restarting") && loopRow.includes("&lt;b&gt;refused") && !loopRow.includes("<b>refused"), loopRow);
const steadyTable = renderServicesTable({ services, deployments: [dep("honeygain", "running")], earnings: [], health: perfect, producerStates: loopVerdict(false), displayCurrency: "USD" });
const steadyRow = steadyTable.split("</tr>").find((r) => r.includes(">Honeygain<")) || "";
check("LOOP ROW CONTROL: no loop, the health pill stands", steadyRow.includes("100 · 100% up") && /badge-health tone-ok/.test(steadyRow) && !steadyRow.includes("Restarting repeatedly"), steadyRow);

// No node could be read: the login worked, so no credentials button.
const unread = attentionItems({ runtime: runtimeOk, services, deployments: [], earnings: [{ platform: "mysterium", error: "No Mysterium node on this computer could be read.", errorKind: "unread" }] });
check("an unread node says so and offers Retry, not Fix credentials",
  unread.length === 1 && unread[0].tag === "No node read" && /data-row-action="collect"/.test(unread[0].actions) && !/data-open-service/.test(unread[0].actions), JSON.stringify(unread));
const plainError = attentionItems({ runtime: runtimeOk, services, deployments: [], earnings: [{ platform: "mysterium", error: "401 Unauthorized" }] });
check("control: an error of unknown kind still offers Fix credentials", plainError.length === 1 && /data-open-service="mysterium"/.test(plainError[0].actions), JSON.stringify(plainError));
const reading = (error, errorKind) => attentionItems({ runtime: runtimeOk, services: [{ slug: "earnfm", name: "Earn.fm" }], deployments: [], earnings: [{ platform: "earnfm", error, errorKind }] })[0];
const offers = (item) => [/data-row-action="collect"/.test(item.actions), /data-open-service/.test(item.actions)];
const earlier = reading("Your earlier version could not read it.", "earlier_version");
check("a reading that an earlier version could not take offers Retry, not Fix credentials", String(offers(earlier)) === "true,false", JSON.stringify(earlier));
check("and it does not say that this version could not read it", earlier.why === "Your earlier version could not read it.", earlier.why);
check("a rejected login offers Retry and Fix credentials", String(offers(reading("401 Unauthorized", "auth"))) === "true,true");
const refused = "Connection refused (os error 61)";
for (const error of [refused, "timed out", "HTTP 429", "HTTP 503"]) {
  const failure = reading(error, "transient");
  check("a temporary failure explains the retry without exposing the system error",
    failure.why === "Could not read the Earn.fm balance. Try again shortly." && String(offers(failure)) === "true,false", JSON.stringify(failure));
}
check("the error text alone never hides Fix credentials", String(offers(reading(refused, "unknown"))) === "true,true");
const shapeError = attentionItems({ runtime: runtimeOk, services, deployments: [], earnings: [{ platform: "mysterium", error: "IdlePay blocked the automatic sign-in with a verification check.", errorKind: "shape" }] });
check("a shape error offers Retry and does not offer Fix credentials",
  shapeError.length === 1 && /data-row-action="collect"/.test(shapeError[0].actions) && !/data-open-service/.test(shapeError[0].actions), JSON.stringify(shapeError));

console.log(`${checks - failures}/${checks} console checks passed`);
if (failures > 0) process.exit(1);
