// Drive the dashboard, Fleet and catalog in a real browser through the states
// that only show when something goes wrong or changes under the page: an API
// that fails, a Retry, a currency switch, rates that come late, a currency
// with no rate, and browser storage that throws. Each check below is a bug
// that shipped:
//
//   * Refresh said "Services refreshed" before the request was even answered,
//     and said it when the request then failed.
//   * The earnings chart's Retry replaced the canvas with its error, so Retry
//     found nothing to draw on and did nothing.
//   * A catalog that failed to load showed "No services match your filters",
//     as if the catalog were empty.
//   * A chosen currency the rate table does not price left the top bar picker
//     blank and Fleet labelled new rent in it, while every amount was in USD.
//   * After a currency switch, or rates that came after Fleet drew its costs,
//     the top bar total and Fleet's costs stayed in the old currency.
//   * With storage blocked (localStorage throws), the dashboard stopped at the
//     first read and drew nothing.
//
// The page is the real one: the demo UI from scripts/ui_demo_seed.py, signed
// in as its owner. Failures and delays are made by answering or holding the
// page's own API requests in the browser, so the server is never changed.
//
//   ./scripts/ui_states_check.sh            (boots Chrome and the demo UI)
//
// Exits 1 when a check fails, 2 when the browser or the UI cannot be reached:
// "could not run" must never read as "passed".

const CDP = `http://127.0.0.1:${process.env.CHROME_DEBUG_PORT || 9225}`;
const BASE = process.env.UI_URL || "http://127.0.0.1:8120";
const USER = process.env.UI_USER || "demo";
const PASS = process.env.UI_PASS || "demo-password-1";

// --- Minimal CDP client (as in fleet_overflow_check.mjs) --------------------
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
async function waitFor(expression, ms = 15000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    try { if (await evaluate(expression)) return; } catch { /* page navigating */ }
    await sleep(150);
  }
  throw new Error(`timed out waiting for: ${expression}`);
}
async function open(path, ready) {
  await send("Page.navigate", { url: `${BASE}${path}` });
  await waitFor(`location.pathname === ${JSON.stringify(path)} && document.readyState === 'complete'`);
  if (ready) await waitFor(ready);
}

// --- What the browser does with the page's API requests ---------------------
// Each entry: a path the request URL ends with (before any query), and what to
// do with it: fail with HTTP 500, or hold it for some milliseconds first.
const rules = new Map();
const pathOf = (url) => new URL(url).pathname;
function onPaused(msg) {
  if (msg.method !== "Fetch.requestPaused") return;
  const { requestId, request } = msg.params;
  const rule = rules.get(pathOf(request.url));
  (async () => {
    if (rule && rule.delay) await sleep(rule.delay);
    if (rule && rule.fail) {
      await send("Fetch.fulfillRequest", {
        requestId, responseCode: 500,
        responseHeaders: [{ name: "Content-Type", value: "application/json" }],
        body: Buffer.from(JSON.stringify({ detail: "made to fail by ui_states_check" })).toString("base64"),
      });
    } else {
      await send("Fetch.continueRequest", { requestId });
    }
  })().catch(() => {});
}

const exceptions = [];
function onException(msg) {
  if (msg.method !== "Runtime.exceptionThrown") return;
  const d = msg.params.exceptionDetails;
  exceptions.push((d.exception && d.exception.description) || d.text);
}

const toasts = "[...document.querySelectorAll('.toast-container .toast')].map(t => t.className + ': ' + t.textContent.trim())";
const econText = "(document.getElementById('fleet-economics-body')?.textContent || '')";
const pick = (code) => `(() => {
  const s = document.getElementById('topbar-currency');
  s.value = ${JSON.stringify(code)};
  s.dispatchEvent(new Event('change', { bubbles: true }));
})()`;
const resetCurrency = "(() => { try { localStorage.setItem('cp-display-currency', 'USD'); } catch {} })()";

const CHECKS = [
  ["Refresh with the services request failing says it failed, never refreshed", async () => {
    await open("/", "!!document.querySelector('#services-table-container .breakdown-table')");
    await evaluate("document.querySelectorAll('.toast').forEach(t => t.remove())");
    rules.set("/api/services/deployed", { fail: true });
    await evaluate("document.querySelector('[data-action=\"refreshServices\"]').click()");
    await waitFor(`${toasts}.length > 0`);
    await sleep(300);
    const shown = await evaluate(toasts);
    if (shown.some((t) => /refreshed/i.test(t))) throw new Error(`said refreshed: ${JSON.stringify(shown)}`);
    if (!shown.some((t) => t.includes("error") && /load services/i.test(t))) throw new Error(`no error toast: ${JSON.stringify(shown)}`);
    if (!(await evaluate("!!document.querySelector('#services-table-container .breakdown-table')"))) throw new Error("the table it had is gone");
  }],
  ["Refresh says refreshed only once the list is answered", async () => {
    await open("/", "!!document.querySelector('#services-table-container .breakdown-table')");
    await evaluate("document.querySelectorAll('.toast').forEach(t => t.remove())");
    rules.set("/api/services/deployed", { delay: 1500 });
    await evaluate("document.querySelector('[data-action=\"refreshServices\"]').click()");
    await sleep(600);
    const early = await evaluate(toasts);
    if (early.length) throw new Error(`toast before the answer: ${JSON.stringify(early)}`);
    await waitFor(`${toasts}.some(t => /refreshed/i.test(t))`, 6000);
  }],
  ["The chart's Retry draws the chart after a failed load", async () => {
    rules.set("/api/earnings/daily", { fail: true });
    await open("/", "!!document.querySelector('[data-action=\"loadEarningsChart\"].btn-ghost, .empty-state [data-action=\"loadEarningsChart\"]')");
    rules.delete("/api/earnings/daily");
    await evaluate("document.querySelector('.empty-state [data-action=\"loadEarningsChart\"]').click()");
    await waitFor(`(() => {
      const c = document.getElementById('earnings-chart');
      return c && c.offsetHeight > 0 && typeof Chart !== 'undefined' && !!Chart.getChart(c)
        && !document.querySelector('.empty-state [data-action="loadEarningsChart"]');
    })()`, 8000).catch(async () => {
      throw new Error(`no chart: ${JSON.stringify(await evaluate(`({ canvas: !!document.getElementById('earnings-chart'), error: !!document.querySelector('.empty-state [data-action="loadEarningsChart"]') })`))}`);
    });
  }],
  ["A catalog that fails to load says so and offers Retry, not an empty catalog", async () => {
    rules.set("/api/services/available", { fail: true });
    await open("/catalog", "!document.querySelector('#catalog-grid .loading-line')");
    await sleep(300);
    const text = await evaluate("document.getElementById('catalog-grid').textContent.trim()");
    if (/match your filters/i.test(text)) throw new Error(`shown as empty: "${text.slice(0, 80)}"`);
    if (!(await evaluate("!!document.querySelector('#catalog-grid [data-action=\"loadCatalog\"]')"))) throw new Error(`no Retry: "${text.slice(0, 80)}"`);
    rules.delete("/api/services/available");
    await evaluate("document.querySelector('#catalog-grid [data-action=\"loadCatalog\"]').click()");
    await waitFor("!!document.querySelector('#catalog-grid .catalog-table')", 8000);
  }],
  ["A chosen currency with no rate shows as USD in the picker and on Fleet", async () => {
    // The demo's rate table prices USD, EUR and GBP only.
    await evaluate("localStorage.setItem('cp-display-currency', 'JPY')");
    await open("/fleet", "document.getElementById('topbar-currency').options.length > 1 && !!document.querySelector('#fleet-economics-body table')");
    const got = await evaluate(`({
      picker: document.getElementById('topbar-currency').value,
      shown: CP.displayCurrency(),
      total: document.getElementById('topbar-total').textContent,
      rent: [...document.querySelectorAll('[data-rent-currency]')].map(e => e.dataset.rentCurrency),
    })`);
    await evaluate(resetCurrency);
    if (got.picker !== "USD" || got.shown !== "USD" || got.rent.some((c) => c !== "USD") || !got.total.includes("$")) {
      throw new Error(JSON.stringify(got));
    }
  }],
  ["A currency switch redraws Fleet's costs and the top bar total", async () => {
    await evaluate(resetCurrency);
    await open("/fleet", `${econText}.includes('$') && document.getElementById('topbar-currency').options.length > 1 && document.getElementById('topbar-total').textContent.includes('$')`);
    await evaluate(pick("EUR"));
    await waitFor(`${econText}.includes('€') && !${econText}.includes('$') && document.getElementById('topbar-total').textContent.includes('€')`, 8000)
      .catch(async () => { throw new Error(`still ${JSON.stringify(await evaluate(`({ total: document.getElementById('topbar-total').textContent, costs: ${econText}.replace(/\\s+/g, ' ').slice(0, 120) })`))}`); });
    await evaluate(resetCurrency);
  }],
  ["Rates that come after Fleet drew its costs redraw them in the chosen currency", async () => {
    await evaluate("localStorage.setItem('cp-display-currency', 'EUR')");
    rules.set("/api/exchange-rates", { delay: 2500 });
    await open("/fleet", `${econText}.length > 0`);
    await waitFor(`${econText}.includes('€') && !${econText}.includes('$')`, 9000)
      .catch(async () => { throw new Error(`costs stayed: ${await evaluate(`${econText}.replace(/\\s+/g, ' ').slice(0, 120)`)}`); });
    rules.delete("/api/exchange-rates");
    await evaluate(resetCurrency);
  }],
  ["The dashboard works with browser storage blocked", async () => {
    const { identifier } = await send("Page.addScriptToEvaluateOnNewDocument", { source: `
      for (const name of ['localStorage', 'sessionStorage']) {
        Object.defineProperty(window, name, { configurable: true, get() { throw new DOMException('The operation is insecure.', 'SecurityError'); } });
      }` });
    try {
      exceptions.length = 0;
      await open("/", "!!document.querySelector('#services-table-container .breakdown-table') && document.getElementById('topbar-total').textContent !== '—' && document.getElementById('topbar-currency').options.length > 1");
      await evaluate(pick("EUR"));
      await waitFor("document.getElementById('topbar-total').textContent.includes('€')", 6000);
      await sleep(500);
      if (exceptions.length) throw new Error(`uncaught: ${exceptions.join(" | ").slice(0, 300)}`);
    } finally {
      await send("Page.removeScriptToEvaluateOnNewDocument", { identifier });
    }
  }],
];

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
  listeners.push(onPaused, onException);

  await send("Page.enable");
  await send("Runtime.enable");
  await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
  await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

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
  await send("Fetch.enable", { patterns: [{ urlPattern: "*/api/*", requestStage: "Request" }] });

  let failures = 0;
  for (const [label, run] of CHECKS) {
    rules.clear();
    try {
      await run();
      console.log(`ok    ${label}`);
    } catch (error) {
      failures++;
      console.error(`FAIL  ${label}: ${error.message}`);
    }
  }
  rules.clear();
  await evaluate(resetCurrency).catch(() => {});
  console.log(`${CHECKS.length - failures} of ${CHECKS.length} passed`);
  await fetch(`${CDP}/json/close/${target.id}`).catch(() => {});
  process.exit(failures ? 1 : 0);
}

main().catch((e) => { console.error(`FAIL  ${e.message}`); process.exit(2); });
