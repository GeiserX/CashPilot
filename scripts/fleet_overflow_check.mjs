// Measure, in a real browser, whether the Fleet page (and the other pages a
// phone opens most, including Settings with its forms open) fits its window.
//
// Box names come from the device and can be any length ("motorola motorola one
// fusion+ (1414f972)"), a worker URL is a full tailnet hostname, and a box can
// run thirty containers. Every cell of the fleet table used to be nowrap, so
// the table was 1771 px wide on a 2560 px screen and the containers column sat
// in a sideways scroll at every width. Whether something overflows is a
// property of the rendered page, so only a browser can tell.
//
// The page is the real one: the demo UI from scripts/ui_demo_seed.py, logged
// in, with the real fleet.html and style.css. Its /api/workers and
// /api/fleet/economics answers get extra boxes with the worst names we know
// of appended, and /api/proxies answers with two invented proxies, so the check
// covers long data the demo seed does not have.
//
// It fails when, at any of the widths below, the document scrolls sideways,
// any element shows its own horizontal scrollbar, anything sticks out past the
// right edge of the window, an element that hides its overflow
// (overflow-x: hidden or clip) has content wider than itself, a table cell's
// text runs out of the cell, or any element's own text runs out of its box.
// The last four catch a page that "fits" only because a wrapper cuts the
// overflow off or one box writes over its neighbour.
//
// The dashboard (/) also gets two services whose provider disabled the
// account, one with a long provider name, so its "Account disabled" card is
// measured at every width. v1.58.0 shipped that card with a tag wider than its
// column (it wrote over the provider name at 1440 px) and a "Contact ..."
// button that pushed the page to 352 px at 320 px.
//
//   ./scripts/fleet_overflow_check.sh            (boots Chrome and the demo UI)
//   SHOTS=/tmp/shots ./scripts/fleet_overflow_check.sh   (also saves screenshots)
//   THEME=warm ./scripts/fleet_overflow_check.sh         (in another theme, an id from app/themes.json)
//
// Exits 1 on overflow, 2 when the browser or the UI cannot be reached:
// "could not run" must never read as "passed".

import fs from "node:fs";

const CDP = `http://127.0.0.1:${process.env.CHROME_DEBUG_PORT || 9224}`;
const BASE = process.env.UI_URL || "http://127.0.0.1:8110";
const USER = process.env.UI_USER || "demo";
const PASS = process.env.UI_PASS || "demo-password-1";
const SHOTS = process.env.SHOTS || "";
const THEME = process.env.THEME || "dark";
// 1100 and 1101 sit either side of the fleet table's stacked layout.
const FLEET_WIDTHS = [320, 340, 360, 375, 768, 769, 1024, 1100, 1101, 1440, 2560];
// The whole dashboard at every width, services table included: it used to be
// wider than a 1024 px window (1220 px in a 968 px wrapper) and scrolled in
// its own box, and its image names were cut with an ellipsis.
// 768/769 and 1100/1101 sit either side of the phone and the stacked-services
// layouts; /catalog scrolled at 769 px.
const ALL_WIDTHS = [320, 340, 360, 375, 768, 769, 1024, 1100, 1101, 1440, 2560];
const PAGES = [
  ["/fleet", FLEET_WIDTHS],
  ["/", ALL_WIDTHS],
  ["/catalog", ALL_WIDTHS],
  ["/setup", ALL_WIDTHS],
  ["/payouts", ALL_WIDTHS],
  ["/settings", ALL_WIDTHS],
];

// --- Long data the demo seed does not have ---------------------------------
const LONG_SLUGS = [
  "proxybase-markets", "traffmonetizer", "honeygain", "packetstream", "bytebenefit",
  "mysterium", "earnapp", "repocket", "bitping", "earnfm", "proxyrack", "storj",
  "urnetwork", "anyone-protocol", "grass", "titan", "wipter", "nodle", "bytelixir",
  "a-container-slug-that-someone-named-without-any-restraint-at-all",
];
const now = new Date().toISOString().replace("T", " ").slice(0, 19);
const sys = (extra) => ({ os: "Linux", os_version: "6.18.38-Unraid-with-a-very-long-kernel-suffix", arch: "x86_64", version: "1.56.5", features: ["isolation_check"], ...extra });
const FIXTURE_WORKERS = [
  {
    id: 9001, client_id: "1414f972", name: "motorola motorola one fusion+ (1414f972)", status: "online",
    last_heartbeat: now, url: null, enrollment: "complete", version_skew: true, reference_version: "0.4.0",
    system_info: { os: "Android", os_version: "Android 10 (API 29)", arch: "arm64-v8a", version: "0.3.0", device_type: "android" },
    apps: LONG_SLUGS.slice(0, 8).map((slug, i) => ({ slug, running: i % 3 !== 0, net_tx_24h: 1000 * i, net_rx_24h: 2000 * i })),
    containers: [],
  },
  {
    id: 9002, client_id: "a9f3c0d1e2b4a9f3c0d1e2b4a9f3c0d1e2b4a9f3c0d1e2b4", name: "averyveryverylongservernamewithoutanyseparatorswhatsoever", status: "online",
    last_heartbeat: now, url: "http://averyveryverylongservernamewithoutanyseparatorswhatsoever.example.ts.net:8081",
    enrollment: "incomplete", version_skew: true, ui_version: "1.57.0", system_info: sys(),
    containers: LONG_SLUGS.map((slug, i) => ({ slug, name: `cashpilot-${slug}`, status: i === 3 ? "exited" : "running", exit_code: i === 3 ? 137 : null })),
  },
  {
    id: 9003, client_id: "b7e1", name: "averyveryverylongservernamewithoutanyseparatorswhatsoever", status: "offline",
    last_heartbeat: "2026-10-29 08:00:00", url: "http://192.0.2.10:8081", enrollment: "pending", system_info: sys({ version: undefined }),
    containers: LONG_SLUGS.slice(0, 6).map((slug) => ({ slug, status: "running" })),
  },
  {
    // A name of ordinary words, long enough that it only fits a 2560 px window
    // if it wraps at its spaces.
    id: 9004, client_id: "c4d2e0f1", name: "living room media server behind the tv cabinet next to the router, the one with the loud fan that someone unplugs every sunday to vacuum (rev 2)", status: "online",
    last_heartbeat: now, url: "http://192.0.2.11:8081", enrollment: "complete", system_info: sys(),
    containers: LONG_SLUGS.slice(0, 4).map((slug) => ({ slug, status: "running" })),
  },
];
// An isolation report for the second box, so the stacked layout's report row
// (tr.worker-detail) is on the page. Long addresses, a long earner name and a
// long probe container name, every line the report can show.
const ISOLATION_WORKER = 9002;
const ISOLATION_REPORT = {
  status: "exposed", reason: "the earner container cashpilot-a-container-slug-that-someone-named-without-any-restraint-at-all has no shell",
  tested_from: { earner: "cashpilot-a-container-slug-that-someone-named-without-any-restraint-at-all", network: ["cashpilot_default_network_with_a_long_name", "bridge"] },
  groups: [
    { group: "lan", label: "Your LAN", targets: [
      { address: "192.0.2.1", label: "Router", reachable: true, expected: false },
      { address: "192.0.2.10", label: "This host", reachable: true, expected: false },
      { address: "2001:db8:85a3:1234:5678:8a2e:370:7334", label: "IPv6 LAN", reachable: false },
    ] },
    { group: "overlay", label: "Overlay network", targets: [
      { address: "100.100.100.100", label: "Tailscale DNS", reachable: true, expected: true, note: "expected" },
      { address: "averyveryverylongservernamewithoutanyseparatorswhatsoever.example.ts.net", label: "Peer", reachable: false },
    ] },
    { group: "metadata", label: "Cloud metadata", targets: [{ address: "169.254.169.254", label: "Metadata", reachable: false }] },
  ],
  internet: { address: "1.1.1.1", reachable: true },
  findings: [{ exposure: true, detail: "An earner reached 192.0.2.1 and 192.0.2.10 on your LAN through the default bridge cashpilot_default_network_with_a_long_name.", docs: "https://example.com/docs/isolation-check/#2-fix-it-by-platform" }],
  node_firewall: { service: "Mysterium", container: "cashpilot-mysterium-node-with-a-long-container-name", readable: true, blackholed: ["192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24"] },
  addresses_left_out: ["172.17.0.1", "172.18.0.1"],
  leftover_probes: ["cashpilot-isolation-probe-a9f3c0d1e2b4a9f3c0d1e2b4", "cashpilot-isolation-probe-b7e1b7e1b7e1b7e1b7e1"],
  not_answering_from_host: ["198.51.100.7"],
};
const FIXTURE_MACHINES = FIXTURE_WORKERS.map((w) => ({
  machine: w.name, verdict: "losing_money", monthly_gross: 17.76, monthly_cost: 120.5, monthly_net: -102.74,
  summary: `${w.name} earned 17.76 last month and its electricity cost more than that.`,
}));
const EARNER_WORKER = {
  worker_id: 9002, worker: "Earner counts fixture", status: "online", kind: "docker",
  mode: "env", in_file: 2, in_config: 12,
};

// The Proxies block has no proxies in the demo seed, so /api/proxies answers
// with two invented ones: a long name and host, a cap near its stop, copies on
// the long-name boxes, and an exit shared with a box's own line and a service
// leaving from it twice. Addresses are documentation ranges (RFC 5737).
const LONG_BOX = FIXTURE_WORKERS[3].name;
const FIXTURE_PROXIES = {
  proxies: [
    {
      id: 901, name: "residential gateway with an exceptionally long name for the upstairs office line", kind: "socks5",
      host: "gateway.an-exceptionally-long-provider-hostname.example", port: 1080, exit_node: "", rotating: false,
      secrets: { username: true, password: true }, last_exit_ip: "198.51.100.23", last_country: "ES", last_test: null,
      cap: { enabled: true, cap_bytes: 50e9, used_bytes: 47e9, threshold_pct: 95, reset_day: 1, capped_at: null, cap_reason: "" },
      same_as_lines: [{ worker_id: FIXTURE_WORKERS[3].id, worker_name: LONG_BOX }],
      copies: [
        { worker_id: FIXTURE_WORKERS[3].id, slug: "long-provider-fixture", stopped_by_cap: false, removing: false, acknowledged: ["net_admin", "tun_device"] },
        { worker_id: FIXTURE_WORKERS[0].id, slug: "honeygain", stopped_by_cap: true, removing: false, acknowledged: ["account_risk"] },
      ],
    },
    {
      id: 902, name: "tailnet exit", kind: "tailscale", host: "", port: 0, exit_node: "exit-node-in-the-other-house-with-a-long-name", rotating: false,
      secrets: { authkey: true }, last_exit_ip: null, last_country: null,
      last_test: { ok: false, worker: LONG_BOX, at: "2026-01-01T10:00:00", error: "the tunnel did not come up within 30 seconds on the box that ran the test" },
      cap: { enabled: false, cap_bytes: 0, used_bytes: 0, threshold_pct: 95, reset_day: null, capped_at: null, cap_reason: "" },
      same_as_lines: [], copies: [],
    },
  ],
  exits: [{
    exit_ip: "198.51.100.23", known: true, rotating: false,
    members: [{ worker_id: FIXTURE_WORKERS[3].id, worker_name: LONG_BOX, slug: "long-provider-fixture", proxy_id: 901 }],
    lines: [{ worker_id: FIXTURE_WORKERS[3].id, worker_name: LONG_BOX }],
    clashes: [{ slug: "long-provider-fixture", sources: [
      { worker_id: FIXTURE_WORKERS[3].id, worker_name: LONG_BOX, proxy_id: null },
      { worker_id: FIXTURE_WORKERS[3].id, worker_name: LONG_BOX, proxy_id: 901 },
    ] }],
  }],
  box_ips: {},
};

// Services whose provider disabled the account. The demo's iproyal gets the
// flag (it has a box to stop, so both buttons show), and a copy of it gets the
// longest provider name we could think of.
const LONG_PROVIDER = "Exceptionally Long Provider Name Bandwidth Sharing Network International";
// A digest-pinned image reference, the longest kind the Service cell shows.
const LONG_IMAGE = "ghcr.io/an-exceptionally-long-organisation-name/proxybase-markets-earner-image@sha256:3f1d0c9a7b6e5d4c3b2a19f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4";
const BELL_ALERTS = [
  { kind: "collector", category: "auth", platform: "honeygain", error: "HTTP 401" },
  { kind: "collector", platform: "collection", error: "Collection run failed" },
  { kind: "collector", platform: "unknown-collector", error: "Collection failed" },
  { kind: "account_disabled", platform: "iproyal", name: "IPRoyal Pawns", support_url: "https://pawns.app/contact-us/", error: "IPRoyal disabled the account" },
  { kind: "account_disabled", platform: "long-provider-fixture", error: "The provider disabled the account" },
];
let withoutDisabledDeployment = false;
let delayEnvInfo = false;
function withDisabledAccounts(services) {
  const base = services.find((s) => s.slug === "iproyal") || services[0];
  if (!base) return services;
  const disabled = (extra) => ({
    ...base, account_disabled: true, collector_disconnected: false, collector_needs_setup: false,
    balance: 7.62, balance_known: true, currency: "USD",
    support_url: "https://example.com/support/contact-us", ...extra,
  });
  const out = services.map((s) => (s === base ? disabled({}) : s));
  out.push(disabled({ slug: "long-provider-fixture", name: LONG_PROVIDER, balance: 1234.56, image: LONG_IMAGE }));
  return out;
}

// The [path, widths, scope] entries above: scope limits the element checks to
// one part of the page; the document itself must still never scroll sideways.

// --- Minimal CDP client -----------------------------------------------------
let ws, seq = 0;
const pending = new Map();
const listeners = [];
function send(method, params = {}) {
  const id = ++seq;
  ws.send(JSON.stringify({ id, method, params }));
  return new Promise((resolve, reject) => pending.set(id, { resolve, reject, method }));
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function evaluate(expression) {
  const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error(`page threw: ${JSON.stringify(r.exceptionDetails).slice(0, 300)}`);
  return r.result.value;
}
async function waitFor(expression, ms = 20000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    try { if (await evaluate(expression)) return; } catch { /* page navigating */ }
    await sleep(200);
  }
  throw new Error(`timed out waiting for: ${expression}`);
}

async function main() {
  let target;
  try {
    target = await (await fetch(`${CDP}/json/new?about:blank`, { method: "PUT" })).json();
  } catch (e) {
    console.error(`FAIL  no browser at ${CDP}: ${e.message}`);
    process.exit(2);
  }
  ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.id && pending.has(msg.id)) {
      const p = pending.get(msg.id); pending.delete(msg.id);
      if (msg.error) p.reject(new Error(`${p.method}: ${msg.error.message}`)); else p.resolve(msg.result);
    } else if (msg.method) listeners.forEach((fn) => fn(msg));
  };

  // Append the fixture boxes to the real answers.
  let injected = 0;
  listeners.push(async (msg) => {
    if (msg.method !== "Fetch.requestPaused") return;
    const { requestId, request, responseStatusCode } = msg.params;
    if (request.url.endsWith("/api/env-info")) {
      if (delayEnvInfo) await sleep(3500);
      await send("Fetch.continueRequest", { requestId }).catch(() => {});
      return;
    }
    if (request.url.includes("/isolation-check")) {
      injected++;
      await send("Fetch.fulfillRequest", {
        requestId, responseCode: 200,
        responseHeaders: [{ name: "Content-Type", value: "application/json" }],
        body: Buffer.from(JSON.stringify(ISOLATION_REPORT)).toString("base64"),
      }).catch((e) => console.error(`could not answer the isolation check: ${e.message}`));
      return;
    }
    try {
      const { body, base64Encoded } = await send("Fetch.getResponseBody", { requestId });
      const data = JSON.parse(base64Encoded ? Buffer.from(body, "base64").toString("utf8") : body);
      if (request.url.endsWith("/api/proxies")) Object.assign(data, FIXTURE_PROXIES);
      else if (request.url.includes("/api/workers")) data.push(...FIXTURE_WORKERS);
      else if (request.url.includes("/api/services/deployed")) {
        const enriched = withDisabledAccounts(data);
        data.splice(0, data.length, ...(withoutDisabledDeployment ? enriched.filter((s) => s.slug !== "iproyal") : enriched));
      } else if (request.url.includes("/api/settings/earner-secrets")) data.push(EARNER_WORKER);
      else if (data && Array.isArray(data.machines)) data.machines.push(...FIXTURE_MACHINES);
      else if (request.url.endsWith("/api/collector-alerts")) {
        Object.assign(data, { alerts: BELL_ALERTS, collected: true, collection_stale: false });
      }
      injected++;
      await send("Fetch.fulfillRequest", {
        requestId, responseCode: responseStatusCode || 200,
        responseHeaders: [{ name: "Content-Type", value: "application/json" }],
        body: Buffer.from(JSON.stringify(data)).toString("base64"),
      });
    } catch (e) {
      console.error(`could not inject the fixture into ${request.url}: ${e.message}`);
      await send("Fetch.continueRequest", { requestId }).catch(() => {});
    }
  });

  await send("Page.enable");
  await send("Runtime.enable");
  await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
  await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

  // Log in with the demo owner.
  await send("Page.navigate", { url: `${BASE}/login` });
  await waitFor("!!document.querySelector('#username')").catch(() => {
    console.error(`FAIL  no login form at ${BASE}/login -- is the demo UI running?`);
    process.exit(2);
  });
  await evaluate(`(() => {
    document.querySelector('#username').value = ${JSON.stringify(USER)};
    document.querySelector('#password').value = ${JSON.stringify(PASS)};
    document.querySelector('form').submit();
  })()`);
  await waitFor("location.pathname !== '/login' && document.readyState === 'complete'");
  // Save the theme to the demo account: signed-in pages paint the saved theme.
  const saved = await evaluate(`fetch('/api/preferences', {method: 'POST', headers: {'Content-Type': 'application/json'},
    body: JSON.stringify({theme: ${JSON.stringify(THEME)}})}).then(r => r.status)`);
  if (saved !== 200) {
    console.error(`FAIL  could not save theme ${THEME} to the demo account (HTTP ${saved})`);
    process.exit(2);
  }

  await send("Fetch.enable", {
    patterns: [
      { urlPattern: "*/api/workers", requestStage: "Response" },
      { urlPattern: "*/api/fleet/economics", requestStage: "Response" },
      { urlPattern: "*/api/proxies", requestStage: "Response" },
      { urlPattern: "*/api/services/deployed", requestStage: "Response" },
      { urlPattern: "*/api/settings/earner-secrets", requestStage: "Response" },
      { urlPattern: `*/api/workers/${ISOLATION_WORKER}/isolation-check`, requestStage: "Request" },
    ],
  });
  await send("Page.navigate", { url: `${BASE}/fleet` });
  await waitFor(`!!document.querySelector('.fleet-table') && document.body.textContent.includes('motorola motorola one fusion+')`);
  await waitFor(`!!document.querySelector('.mach-table')`);
  await waitFor(`document.querySelectorAll('#proxy-list .px-card').length === 2 && !!document.querySelector('#proxy-exits .exits-table')`)
    .catch(() => { console.error("FAIL  the proxies fixture did not reach the Proxies block"); process.exit(2); });
  // Open the isolation report of the second box.
  await evaluate(`document.querySelector('.btn-isolation-check[data-worker-id="${ISOLATION_WORKER}"]').click()`);
  await waitFor(`!!document.querySelector('.fleet-table tr.worker-detail .iso-report')`);
  await sleep(500);
  if (injected < 3) {
    console.error(`FAIL  the fixture reached ${injected} of 3 endpoints, so the long names were not on the page`);
    process.exit(2);
  }
  const rows = await evaluate("document.querySelectorAll('.fleet-table .worker-row').length");

  const MEASURE = (scope) => `(() => {
    const root = document.querySelector(${JSON.stringify(scope || "body")});
    const de = document.documentElement;
    const desc = (el) => el.tagName.toLowerCase() + (el.id ? '#' + el.id : '') + '.' + String(el.className).trim().replace(/\\s+/g, '.');
    // Hidden from sight on purpose, for screen readers only: the .sr-only
    // class, or the same rule (an absolute box clipped to nothing) that a
    // stylesheet applies at some widths only, like the stacked tables' headers.
    const srOnly = (el) => {
      for (let a = el; a && a !== document.body; a = a.parentElement) {
        if (a.classList.contains('sr-only')) return true;
        const cs = getComputedStyle(a);
        if (cs.position === 'absolute' && cs.clip === 'rect(0px, 0px, 0px, 0px)') return true;
      }
      return false;
    };
    const visible = (el) => el.getClientRects().length && !srOnly(el);
    const scrollers = [], hidden = [], spill = [], text = [];
    // Text that runs out of its own box, over whatever sits next to it: the
    // right edge of each of the element's own text lines against the box's
    // right edge. Inline boxes grow with their text, so only blocks, grid and
    // flex items count.
    for (const el of root.querySelectorAll('*')) {
      if (!visible(el) || getComputedStyle(el).display.startsWith('inline') || el.matches('input, textarea, select')) continue;
      const box = el.getBoundingClientRect();
      if (!box.width) continue;
      for (const n of el.childNodes) {
        if (n.nodeType !== 3 || !n.textContent.trim()) continue;
        const r = document.createRange(); r.selectNodeContents(n);
        const right = Math.max(...[...r.getClientRects()].map((q) => q.right));
        if (right > box.right + 1) { text.push(desc(el) + ' box right=' + Math.round(box.right) + ' text right=' + Math.round(right) + ' "' + n.textContent.trim().slice(0, 40) + '"'); break; }
      }
    }
    for (const el of root.querySelectorAll('*')) {
      if (!visible(el) || el.scrollWidth <= el.clientWidth + 1) continue;
      const ox = getComputedStyle(el).overflowX;
      if (ox === 'auto' || ox === 'scroll') scrollers.push(desc(el) + ' ' + el.scrollWidth + '>' + el.clientWidth);
      // A form field scrolls its own value; that is not the page overflowing.
      else if ((ox === 'hidden' || ox === 'clip') && !el.matches('input, textarea, select')) hidden.push(desc(el) + ' ' + el.scrollWidth + '>' + el.clientWidth);
      // A table cell whose text runs out of it, over the next cell, even if
      // the window edge is still far away.
      else if (el.matches('td, th')) spill.push(desc(el) + ' ' + el.scrollWidth + '>' + el.clientWidth + ' "' + (el.textContent || '').trim().slice(0, 40) + '"');
    }
    // The innermost elements that run past the window, to say what overflows.
    const vw = de.clientWidth, wide = [];
    for (const el of root.querySelectorAll('*')) {
      if (!visible(el)) continue;
      const b = el.getBoundingClientRect();
      if (b.width && b.right > vw + 1) wide.push(el);
    }
    const past = wide.filter((e) => !wide.some((o) => o !== e && e.contains(o))).slice(0, 8)
      .map((e) => desc(e) + ' right=' + Math.round(e.getBoundingClientRect().right) + ' "' + (e.textContent || '').trim().slice(0, 40) + '"');
    return { scrollWidth: de.scrollWidth, clientWidth: de.clientWidth, scrollers, hidden, spill, text, past };
  })()`;

  let failures = 0, checked = 0;
  const fleetControls = await evaluate(`(() => {
    const meter = getComputedStyle(document.querySelector('#proxy-list [role="meter"]'));
    const checkbox = getComputedStyle(document.querySelector('label[for="proxy-rotating"]'));
    return { meterHeight: meter.height, meterOverflow: meter.overflowY, checkboxAlignment: checkbox.alignItems };
  })()`);
  const fleetControlsOk = fleetControls.meterHeight === "6px" &&
    fleetControls.meterOverflow === "visible" && fleetControls.checkboxAlignment === "center";
  let controlFailures = fleetControlsOk ? 0 : 1;
  console.log(`${fleetControlsOk ? "ok  " : "FAIL"}  Fleet cap meter and checkbox styles: ${JSON.stringify(fleetControls)}`);
  for (const [page, widths, scope] of PAGES) {
    if (page !== "/fleet") {
      await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await send("Page.navigate", { url: `${BASE}${page}` });
      await waitFor(`location.pathname === ${JSON.stringify(page)} && document.readyState === 'complete'`);
      // Most pages fill themselves from the API after load.
      await sleep(2500);
      if (page === "/") {
        await waitFor(`document.querySelectorAll('.attn-row').length && [...document.querySelectorAll('.attn-tag')].filter((t) => t.textContent === 'Account disabled').length === 2`)
          .catch(() => { console.error("FAIL  the two account-disabled fixtures did not reach the dashboard"); process.exit(2); });
      }
      if (page === "/settings") {
        await waitFor(`!!document.querySelector('#collector-honeygain [data-action="clearServiceCredentials"]') &&
          !!document.querySelector('#collector-unmineable [data-action="saveCollectorCredentials"]') &&
          document.querySelector('#earner-secrets-container').textContent.includes(${JSON.stringify(EARNER_WORKER.worker)})`);
        await evaluate(`document.querySelectorAll('.s-card details').forEach(details => { details.open = true; })`);
        const meterWidth = await evaluate("document.querySelector('#earner-secrets-container [role=img]')?.getBoundingClientRect().width");
        const meterOk = meterWidth > 160;
        if (!meterOk) controlFailures++;
        console.log(`${meterOk ? "ok  " : "FAIL"}  Settings earner meter width at 1440 px: ${meterWidth}`);
      }
    }
    const theme = await evaluate("document.documentElement.getAttribute('data-theme')");
    if (theme !== THEME) {
      console.error(`FAIL  ${page} painted theme ${theme}, not ${THEME}, so this run measures the wrong theme`);
      process.exit(2);
    }
    for (const w of widths) {
      await send("Emulation.setDeviceMetricsOverride", { width: w, height: 900, deviceScaleFactor: 1, mobile: false });
      await sleep(300);
      const r = await evaluate(MEASURE(scope));
      const ok = r.scrollWidth <= r.clientWidth && !r.scrollers.length && !r.hidden.length && !r.spill.length && !r.text.length && !r.past.length;
      checked++;
      if (!ok) failures++;
      console.log(`${ok ? "ok  " : "FAIL"}  ${(page + (scope ? " " + scope : "")).padEnd(19)} ${String(w).padStart(4)} px  scrollWidth ${r.scrollWidth}  clientWidth ${r.clientWidth}  scrollbars inside ${r.scrollers.length}  hidden overflow ${r.hidden.length}  spilling cells ${r.spill.length}  text out of its box ${r.text.length}  past the edge ${r.past.length}`);
      if (!ok) {
        for (const s of r.scrollers) console.log(`        scrolls sideways: ${s}`);
        for (const h of r.hidden) console.log(`        cut off:          ${h}`);
        for (const c of r.spill) console.log(`        spills its cell:  ${c}`);
        for (const t of r.text) console.log(`        text out of box:  ${t}`);
        for (const p of r.past) console.log(`        past the edge:    ${p}`);
      }
      if (page === "/" && [340, 360, 375].includes(w)) {
        const unpaired = await evaluate(`(() => {
          const swatches = [...document.querySelectorAll('.placement .legend .cell')];
          if (swatches.length !== 4) return ['expected four placement swatches'];
          return swatches.flatMap(swatch => {
            const label = swatch.nextSibling;
            const range = document.createRange();
            range.selectNodeContents(label);
            const rects = [...range.getClientRects()].filter(rect => rect.width > 0);
            const box = swatch.getBoundingClientRect();
            const center = (box.top + box.bottom) / 2;
            return rects.length && rects.every(rect => rect.top <= center && center <= rect.bottom)
              ? [] : [label.textContent.trim()];
          });
        })()`);
        if (unpaired.length) controlFailures++;
        console.log(`${unpaired.length ? "FAIL" : "ok  "}  dashboard legend at ${w} px${unpaired.length ? `: separated labels ${unpaired.join(", ")}` : ""}`);
      }
      if (SHOTS) {
        await evaluate("window.scrollTo(0, 0)");
        fs.mkdirSync(SHOTS, { recursive: true });
        const { contentSize } = await send("Page.getLayoutMetrics");
        const shot = await send("Page.captureScreenshot", {
          format: "png", captureBeyondViewport: true,
          clip: { x: 0, y: 0, width: w, height: Math.ceil(contentSize.height), scale: 1 },
        });
        const name = page === "/" ? "dashboard" : page.slice(1);
        fs.writeFileSync(`${SHOTS}/${name}-${w}.png`, Buffer.from(shot.data, "base64"));
      }
    }
  }
  // The avatar menu's theme picker, open on a phone: one row per theme in
  // app/themes.json, all inside the window and nothing wider than its row.
  const THEME_IDS = JSON.parse(fs.readFileSync(new URL("../app/themes.json", import.meta.url), "utf8")).themes.map((t) => t.id);
  await send("Page.navigate", { url: `${BASE}/` });
  await waitFor(`document.readyState === 'complete' && !!document.querySelector('.avatar-dropdown')`);
  for (const w of [320, 375]) {
    await send("Emulation.setDeviceMetricsOverride", { width: w, height: 900, deviceScaleFactor: 1, mobile: false });
    await sleep(300);
    await evaluate("document.querySelector('.avatar-dropdown').classList.add('open')");
    await sleep(200);
    const r = await evaluate(MEASURE(".avatar-dropdown"));
    const menu = await evaluate(`(() => {
      const b = document.querySelector('.avatar-dropdown').getBoundingClientRect();
      const ids = [...document.querySelectorAll('.avatar-dropdown [data-theme-choice]')].map((e) => e.dataset.themeChoice);
      const pressed = [...document.querySelectorAll('.avatar-dropdown [data-theme-choice][aria-pressed="true"]')].map((e) => e.dataset.themeChoice);
      return { left: b.left, right: b.right, vw: document.documentElement.clientWidth, ids, pressed };
    })()`);
    const ok = r.scrollWidth <= r.clientWidth && !r.hidden.length && !r.text.length && !r.past.length
      && menu.left >= 0 && menu.right <= menu.vw + 1
      && menu.ids.join() === THEME_IDS.join() && menu.pressed.join() === THEME;
    checked++;
    if (!ok) failures++;
    console.log(`${ok ? "ok  " : "FAIL"}  theme picker open    ${String(w).padStart(4)} px  menu ${Math.round(menu.left)}..${Math.round(menu.right)} of ${menu.vw}  rows ${menu.ids.join(",")}  pressed ${menu.pressed.join(",")}  cut off ${r.hidden.length}  text out of its box ${r.text.length}  past the edge ${r.past.length}`);
    if (!ok) for (const x of [...r.hidden, ...r.text, ...r.past]) console.log(`        ${x}`);
    if (SHOTS) {
      const shot = await send("Page.captureScreenshot", { format: "png", clip: { x: 0, y: 0, width: w, height: 520, scale: 1 } });
      fs.writeFileSync(`${SHOTS}/picker-${w}.png`, Buffer.from(shot.data, "base64"));
    }
    await evaluate("document.querySelector('.avatar-dropdown').classList.remove('open')");
  }

  // The alerts panel, open on a phone. It hung 360 px wide from the bell, so
  // at 320 px it started 84 px left of the window: off screen, not scrolling,
  // which the page checks above cannot see.
  await send("Page.navigate", { url: `${BASE}/` });
  await waitFor(`document.readyState === 'complete' && !!document.querySelector('#notify-list .notify-item')`);
  for (const w of [320, 340, 360, 375, 480, 481, 768]) {
    await send("Emulation.setDeviceMetricsOverride", { width: w, height: 900, deviceScaleFactor: 1, mobile: false });
    await sleep(300);
    await evaluate("document.querySelector('#notify-dropdown').classList.contains('open') || document.getElementById('notify-toggle').click()");
    await waitFor("document.querySelector('#notify-dropdown').classList.contains('open')");
    await sleep(200);
    const r = await evaluate(MEASURE("#notify-dropdown"));
    const panel = await evaluate(`(() => {
      const b = document.querySelector('#notify-dropdown').getBoundingClientRect();
      return { left: b.left, right: b.right, width: b.width, vw: document.documentElement.clientWidth };
    })()`);
    // A long alert line ends in an ellipsis on purpose (style.css,
    // .notify-item-msg), so cut-off text is not counted here. The panel
    // itself must sit inside the window and keep a readable width.
    const ok = r.scrollWidth <= r.clientWidth && !r.past.length
      && panel.left >= 0 && panel.right <= panel.vw + 1 && panel.width >= Math.min(300, panel.vw - 16);
    checked++;
    if (!ok) failures++;
    console.log(`${ok ? "ok  " : "FAIL"}  alerts panel open    ${String(w).padStart(4)} px  panel ${Math.round(panel.left)}..${Math.round(panel.right)} of ${panel.vw}  past the edge ${r.past.length}`);
    if (!ok) for (const x of r.past) console.log(`        ${x}`);
    if (SHOTS) {
      const shot = await send("Page.captureScreenshot", { format: "png", clip: { x: 0, y: 0, width: w, height: 520, scale: 1 } });
      fs.writeFileSync(`${SHOTS}/alerts-${w}.png`, Buffer.from(shot.data, "base64"));
    }
    await evaluate("document.getElementById('notify-toggle').click()");
  }

  console.log(`theme ${THEME}: ${checked} page widths checked, ${rows} boxes on /fleet (${FIXTURE_WORKERS.length} long-name fixtures, one isolation report), ${failures} overflowing`);
  failures += controlFailures;
  if (THEME === "dark") {
    failures += await checkAlertActions();
    failures += await checkSortKeyboard();
  }
  await fetch(`${CDP}/json/close/${target.id}`).catch(() => {});
  process.exit(failures ? 1 : 0);
}

async function checkAlertActions() {
  await send("Fetch.disable");
  await send("Fetch.enable", { patterns: [
    { urlPattern: "*/api/collector-alerts", requestStage: "Response" },
    { urlPattern: "*/api/services/deployed", requestStage: "Response" },
    { urlPattern: "*/api/env-info", requestStage: "Response" },
  ] });

  const bellCredential = '#notify-list [data-platform="honeygain"] :is(a, button)';
  const bellCollection = '#notify-list [data-platform="collection"] button';
  const bellUnknown = '#notify-list [data-platform="unknown-collector"] button';
  const bellDisabled = '#notify-list [data-kind="account_disabled"][data-platform="long-provider-fixture"] a';
  const bellDisabledWithoutDeployment = '#notify-list [data-kind="account_disabled"][data-platform="iproyal"] a';
  const overviewDisabled = '#settings-attn-list .attn-row';
  const disabledRow = '#account-disabled-long-provider-fixture';
  const staysOn = page => `new Promise(resolve => setTimeout(() => resolve(location.pathname === ${JSON.stringify(page)} && !location.hash), 500))`;
  const startsInViewport = `el => {
    const rect = el.getBoundingClientRect();
    return rect.top >= document.querySelector('.topbar').getBoundingClientRect().bottom && rect.top < innerHeight;
  }`;
  const collectionLoaded = `location.pathname === '/settings' && location.hash === '#set-collection' &&
    !!document.querySelector('#collector-honeygain') && !document.querySelector('#settings-attn-fine .loading-line')`;
  // Under 1100 px Settings has a second sticky bar, the Sections bar, below the
  // top bar: a heading must start below both, not behind the Sections bar.
  const startsBelowBothBars = `el => {
    const rect = el.getBoundingClientRect();
    const bars = [...document.querySelectorAll('.topbar, .idx-bar')]
      .filter(bar => getComputedStyle(bar).display !== 'none')
      .map(bar => bar.getBoundingClientRect().bottom);
    return rect.top >= Math.max(0, ...bars) && rect.top < innerHeight;
  }`;
  const collectionInView = `(${startsBelowBothBars})(document.querySelector('#set-collection'))`;
  const openCredential = `document.querySelector('#collector-honeygain')?.open &&
    !document.querySelector('#notify-dropdown.open')`;
  const disabledContext = `(() => {
    const row = document.querySelector('${disabledRow}');
    return location.pathname === '/' && location.hash === '${disabledRow}' && row &&
      row.textContent.includes(${JSON.stringify(LONG_PROVIDER)}) && row.querySelector('a[href*="/support/"]') &&
      row.querySelector('[data-action="stopEverywhere"][data-a1="long-provider-fixture"]') && (${startsInViewport})(row);
  })()`;
  const disabledWithoutDeploymentContext = `(() => {
    const row = document.querySelector('#account-disabled-iproyal');
    return location.pathname === '/' && location.hash === '#account-disabled-iproyal' && row &&
      row.textContent.includes('IPRoyal Pawns') && row.querySelector('a[href="https://pawns.app/contact-us/"]') &&
      !row.querySelector('[data-action="stopEverywhere"]') && (${startsInViewport})(row);
  })()`;
  let failures = 0;
  for (const [page, selector, result, label, options] of [
    ["/", bellCredential, "!!document.querySelector('#cred-modal.open .cred-modal-input')", "dashboard bell opens the credential modal"],
    ...["/", "/fleet"].flatMap(page => [320, 900].map(width =>
      [page, bellCollection, `${collectionLoaded} && ${collectionInView}`, `${page === "/" ? "dashboard" : "Fleet"} collection card is visible at ${width}×420`, { width }])),
    ["/", bellCollection, `${collectionLoaded} && new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve(scrollY === 0))))`,
      "collection link respects a scroll to the top while Settings loads", { scrollAway: true }],
    ["/settings", bellCredential, "document.querySelector('#collector-honeygain')?.open", "Settings bell opens the collector form"],
    ["/settings", bellCredential, openCredential, "Settings bell opens the collector form after slow loading and closes the bell", { slowForms: true }],
    ["/settings", bellCredential, staysOn("/settings"), "Settings bell avoids a missing collector form", { hideCollectors: true }],
    ["/fleet", bellCredential, "location.pathname === '/settings' && location.hash === '#collector-honeygain' && document.querySelector('#collector-honeygain')?.open", "Fleet bell opens the collector form"],
    ["/fleet", bellUnknown, staysOn("/fleet"), "Fleet bell stays on Fleet for a collector without a Settings form"],
    ["/", bellDisabled, disabledContext, "dashboard bell scrolls to the disabled provider's Contact and Stop row"],
    ["/fleet", bellDisabled, disabledContext, "Fleet bell lands on the disabled provider's Contact and Stop row"],
    ["/settings", overviewDisabled, disabledContext, "Settings lands on the disabled provider's Contact and Stop row"],
    ["/fleet", bellDisabledWithoutDeployment, disabledWithoutDeploymentContext, "disabled alert without a deployment keeps the catalog Contact link", { noDeployment: true }],
  ]) {
    const { noDeployment = false, hideCollectors = false, slowForms = false, scrollAway = false, width = 900 } = options || {};
    try {
      withoutDisabledDeployment = noDeployment;
      delayEnvInfo = slowForms || scrollAway;
      await send("Emulation.setDeviceMetricsOverride", { width, height: 420, deviceScaleFactor: 1, mobile: false });
      await send("Page.navigate", { url: `${BASE}${page}` });
      await waitFor(`location.pathname === ${JSON.stringify(page)} && document.readyState === 'complete'`);
      if (hideCollectors) {
        await waitFor("!!document.getElementById('collector-honeygain')");
        await evaluate("document.getElementById('collectors-container').replaceChildren()");
      }
      if (selector === overviewDisabled) {
        const find = `[...document.querySelectorAll(${JSON.stringify(selector)})].find(row =>
          row.textContent.includes('long-provider-fixture'))?.querySelector('a')`;
        await waitFor(`!!(${find})`);
        await evaluate(`(${find}).click()`);
      } else {
        await waitFor(`!!document.querySelector(${JSON.stringify(selector)})`);
        const stillLoading = await evaluate(`(() => {
          const loading = !!document.querySelector('#collectors-container .loading-line');
          document.getElementById('notify-toggle').click();
          document.querySelector(${JSON.stringify(selector)}).click();
          return loading;
        })()`);
        if (slowForms && !stillLoading) throw new Error("collector forms had already loaded before the click");
      }
      if (scrollAway) {
        await waitFor("location.hash === '#set-collection' && scrollY > 0 && !!document.querySelector('#collectors-container .loading-line')");
        await send("Input.dispatchMouseEvent", { type: "mouseWheel", x: 300, y: 300, deltaX: 0, deltaY: -2000 });
        await waitFor("scrollY === 0 && !!document.querySelector('#collectors-container .loading-line')");
      }
      await waitFor(result, delayEnvInfo ? 6000 : 4000);
      console.log(`ok    ${label}`);
    } catch (error) {
      failures++;
      const state = await evaluate(`(() => {
        const row = document.querySelector('${disabledRow}');
        return {
          url: location.pathname + location.hash,
          collectionTop: document.querySelector('#set-collection')?.getBoundingClientRect().top,
          barBottoms: [...document.querySelectorAll('.topbar, .idx-bar')]
            .filter(bar => getComputedStyle(bar).display !== 'none').map(bar => bar.getBoundingClientRect().bottom),
          scrollY,
          credentialOpen: document.querySelector('#collector-honeygain')?.open,
          bellOpen: !!document.querySelector('#notify-dropdown.open'),
          row: row?.getBoundingClientRect().toJSON(),
          actions: [...(row?.querySelectorAll('.attn-actions :is(a, button)') || [])].map(action => action.textContent),
        };
      })()`).catch(() => null);
      console.error(`FAIL  ${label}: ${error.message} (${JSON.stringify(state)})`);
    }
  }
  return failures;
}

// The services table sorts from the keyboard: Tab reaches a column's sort
// control, Enter and Space sort by it, and the focus stays on that control
// when the table is drawn again. The headers were bare <th> elements with a
// click handler, so a keyboard could not sort at all. And Tab never stops in
// a closed dialog: they were only transparent, so Tab walked through the
// buttons and fields of every dialog on the page.
async function checkSortKeyboard() {
  await send("Fetch.disable");
  await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  await send("Page.navigate", { url: `${BASE}/` });
  await waitFor("document.readyState === 'complete' && !!document.querySelector('#services-table-container .breakdown-table')");
  const key = async (name) => {
    const keys = { Tab: ["Tab", 9, "", 0], ShiftTab: ["Tab", 9, "", 8], Enter: ["Enter", 13, "\r", 0], Space: [" ", 32, " ", 0] };
    const [k, code, text, modifiers] = keys[name];
    const physical = name === "ShiftTab" ? "Tab" : name;
    await send("Input.dispatchKeyEvent", { type: "keyDown", key: k, code: physical, windowsVirtualKeyCode: code, text, modifiers });
    await send("Input.dispatchKeyEvent", { type: "keyUp", key: k, code: physical, windowsVirtualKeyCode: code, modifiers });
  };
  const focused = `(() => {
    const th = document.activeElement && document.activeElement.closest && document.activeElement.closest('#services-table-container th.sortable');
    return th ? th.dataset.sort : null;
  })()`;
  const order = (col) => `document.querySelector('#services-table-container th.sortable[data-sort="' + ${JSON.stringify(col)} + '"]')?.getAttribute('aria-sort') || 'none'`;
  const firstRow = "document.querySelector('#services-table-container .breakdown-row')?.dataset.slug";
  let failures = 0;
  const step = async (label, fn) => {
    try { await fn(); console.log(`ok    ${label}`); } catch (error) { failures++; console.error(`FAIL  ${label}: ${error.message}`); }
  };
  let col = null;
  await step("Tab reaches a sort control of the services table", async () => {
    await evaluate("document.activeElement && document.activeElement.blur(), window.scrollTo(0, 0)");
    for (let i = 0; i < 200 && !col; i++) { await key("Tab"); col = await evaluate(focused); }
    if (!col) throw new Error("200 presses of Tab never reached a sort control");
  });
  if (!col) return failures;
  await step(`Enter sorts by "${col}" and keeps the focus there`, async () => {
    const before = await evaluate(order(col));
    const rowBefore = await evaluate(firstRow);
    await key("Enter");
    await waitFor(`(${order(col)}) !== ${JSON.stringify(before)} && (${order(col)}) !== 'none'`, 5000)
      .catch(() => { throw new Error(`aria-sort stayed "${before}"`); });
    await waitFor(`${focused} === ${JSON.stringify(col)}`, 3000)
      .catch(async () => { throw new Error(`focus went to ${await evaluate("document.activeElement?.outerHTML.slice(0, 80)")}`); });
    if (before !== "none") {
      // Reversing a sort must also reverse the rows.
      await waitFor(`${firstRow} !== ${JSON.stringify(rowBefore)}`, 3000)
        .catch(() => { throw new Error(`the first row stayed ${rowBefore}`); });
    }
  });
  await step(`Space sorts by "${col}" again`, async () => {
    const before = await evaluate(order(col));
    await key("Space");
    await waitFor(`(${order(col)}) !== ${JSON.stringify(before)} && (${order(col)}) !== 'none'`, 5000)
      .catch(() => { throw new Error(`aria-sort stayed "${before}"`); });
  });
  await step("Tab to the next column and Enter sorts by it alone", async () => {
    await key("Tab");
    const next = await evaluate(focused);
    if (!next || next === col) throw new Error(`Tab went to ${next} instead of the next column`);
    await key("Enter");
    await waitFor(`(${order(next)}) !== 'none' && (${order(col)}) === 'none'`, 5000)
      .catch(async () => { throw new Error(`${next} is ${await evaluate(order(next))}, ${col} is ${await evaluate(order(col))}`); });
  });
  await step("Tab never stops inside a closed dialog", async () => {
    await send("Page.navigate", { url: `${BASE}/` });
    await waitFor("document.readyState === 'complete' && !!document.querySelector('#services-table-container .breakdown-table')");
    const closed = `(() => {
      const a = document.activeElement;
      const dialog = a && a.closest && a.closest('.modal-overlay:not(.open)');
      return dialog ? (dialog.id || 'a dialog') + ' ' + a.tagName.toLowerCase() + (a.id ? '#' + a.id : '') : null;
    })()`;
    const hits = new Set();
    for (let i = 0; i < 150; i++) {
      await key("Tab");
      const hit = await evaluate(closed);
      if (hit) hits.add(hit);
    }
    if (hits.size) throw new Error(`focus went into ${[...hits].slice(0, 5).join(", ")}`);
  });
  await step("Tab and Shift+Tab stay inside an open dialog", async () => {
    await evaluate("document.activeElement && document.activeElement.blur(), CP.openModal('password-modal')");
    await waitFor("document.getElementById('password-modal').classList.contains('open')");
    const inside = "document.getElementById('password-modal').contains(document.activeElement)";
    const left = [];
    for (let i = 0; i < 12; i++) {
      await key(i < 8 ? "Tab" : "ShiftTab");
      if (!(await evaluate(inside))) left.push(await evaluate("document.activeElement?.outerHTML.slice(0, 60) || 'body'"));
    }
    await evaluate("CP.closeModal('password-modal')");
    if (left.length) throw new Error(`focus left the open dialog: ${left.slice(0, 3).join(" | ")}`);
  });
  return failures;
}

main().catch((e) => { console.error(`FAIL  ${e.message}`); process.exit(2); });
