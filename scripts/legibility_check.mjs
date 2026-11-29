// Measure, in a real browser, whether the UI can actually be READ.
// CashPilot-5ekm.
//
// The repo has thousands of tests and none of them would have caught this:
// the claim modal's "Go to Dashboard" button rendered as cyan #22d3ee text on
// its own green #22c55e background, underlined, because `.modal-body a`
// (specificity 0,1,1) outranked `.btn-success` (0,1,0). Every existing test
// reads values; none of them looks at the result.
//
// The obvious test -- asserting style.css contains ":not(.btn)" -- is worthless
// and this repo has already been bitten twice by tests matching their own
// prose. A string proves a rule was typed, not that a button is legible, and it
// would keep passing if a later rule re-broke the cascade.
//
// So this computes, from the browser's own getComputedStyle:
//   * the WCAG contrast ratio between each button's text and the background it
//     is actually painted on (walking ancestors through transparency), and
//   * whether a button is underlined, which for a filled control means the
//     link styling has leaked into it.
//
// The fixture is generated from the STYLESHEET'S OWN `.btn-*` classes, so a
// variant added next year is covered the day it is added rather than the day
// someone remembers to add it here.
//
//   ./scripts/legibility_check.sh
//
// Exits non-zero on an unreadable control, and exits non-zero if no browser is
// available -- "skipped" must never read as "passed".

import fs from "node:fs";
import path from "node:path";

const ROOT = path.resolve(import.meta.dirname, "..");
const CSS = path.join(ROOT, "app", "static", "css", "style.css");
const APP_JS = path.join(ROOT, "app", "static", "js", "app.js");
const PORT = process.env.CHROME_DEBUG_PORT || 9222;

// WCAG 2.1 minimum for normal text. Buttons carry the action, so if the label
// cannot be read the control cannot be used.
const MIN_CONTRAST = 4.5;

const css = fs.readFileSync(CSS, "utf8");
// Every built-in theme, from the one list the app reads.
const THEMES = JSON.parse(fs.readFileSync(path.join(ROOT, "app", "themes.json"), "utf8")).themes.map((t) => t.id);

// Include the whole app so the fixture exercises the loaders and poll together.
const appSource = fs.readFileSync(APP_JS, "utf8").replace(
  "  return {\n    api,",
  "  return {\n    loadCollectorAlerts, renderAttention, api,",
);
const i18nSource = fs.readFileSync(path.join(ROOT, "app/static/js/i18n.js"), "utf8");
const messages = fs.readFileSync(path.join(ROOT, "app/i18n/en.json"), "utf8");

// Colour variants only. btn-sm / btn-lg are sizes and change no colour, so
// asserting on them would just duplicate the base .btn result.
const SIZES = new Set(["btn-sm", "btn-lg"]);
const variants = [...new Set([...css.matchAll(/^\.(btn-[a-z-]+)/gm)].map((m) => m[1]))]
  .filter((v) => !SIZES.has(v))
  .sort();

if (variants.length === 0) {
  console.error("FAIL  found no .btn-* variants in style.css -- the fixture would be empty");
  process.exit(1);
}

// Each variant is rendered twice: bare, and inside .modal-body. The modal case
// is the one that regressed, and it is exactly the context a crawl of the live
// pages would miss, because modal markup is injected by JS on demand.
const buttons = variants
  .map(
    (v) => `
      <div class="card" style="padding:16px;margin:8px">
        <button class="btn ${v}" data-probe="${v}|card">${v}</button>
      </div>
      <div class="modal-body" style="padding:16px;margin:8px">
        <button class="btn ${v}" data-probe="${v}|modal-body">${v}</button>
        <a href="#" class="btn ${v}" data-probe="${v}|modal-body-anchor">${v} as anchor</a>
      </div>`,
  )
  .join("");

const fixtureFor = (theme) => `<!DOCTYPE html><html${theme === "dark" ? "" : ` data-theme="${theme}"`}><head><meta charset="utf-8">
<link rel="stylesheet" href="file://${CSS}"></head>
<body>
  <div class="card" style="padding:16px;margin:8px">
    <button class="btn" data-probe="btn-base|card">base</button>
  </div>
  ${buttons}
  <div class="modal-body" style="padding:16px;margin:8px">
    <p data-probe-text="modal-prose">Prose with <a href="#" data-probe-link="modal-link">a real link</a> in it.</p>
  </div>

  <!-- Real components, populated as the app populates them. Buttons were only
       where the FIRST bug happened; the update banner then turned out to be
       pale blue on pale lavender in the light theme, because its colours were
       hardcoded for the dark one and had no counterpart. A check that only ever
       looked at .btn would have missed it entirely. -->
  <div class="update-banner">
    <span data-probe-fg="update-banner-text">CashPilot 1.23.2 is available - you are running 1.14.1.</span>
    <a href="#" data-probe-fg="update-banner-link">Release notes</a>
    <button type="button" data-probe-fg="update-banner-dismiss">&times;</button>
  </div>
</body></html>`;

// One file PER THEME, each with data-theme baked into <html> so the theme is
// in force before a single style is resolved.
//
// Toggling the attribute on a live page and re-measuring does not work in
// headless Chrome: the first getComputedStyle resolves and the later attribute
// change is not re-resolved, so the second theme silently reports the FIRST
// theme's values. That is what made this check pass locally and fail in CI --
// and, worse, what made a passing run meaningless. A fresh document per theme
// has no such state to go stale.
const fixturePaths = {};
for (const theme of THEMES) {
  const fp = path.join(process.env.TMPDIR || "/tmp", `cashpilot-legibility-${theme}.html`);
  fs.writeFileSync(fp, fixtureFor(theme));
  fixturePaths[theme] = fp;
}

// ---------------------------------------------------------------------------
// This runs INSIDE the page. It reports measurements; it makes no judgements,
// so the thresholds stay here in one place rather than being scattered.
// ---------------------------------------------------------------------------
const AUDIT = (theme) => `((theme) => {
  const parse = (c) => {
    const m = c.match(/rgba?\\(([^)]+)\\)/);
    if (!m) return null;
    const p = m[1].split(",").map((x) => parseFloat(x));
    return { r: p[0], g: p[1], b: p[2], a: p.length > 3 ? p[3] : 1 };
  };
  // The background a control is REALLY painted on: its own, or the nearest
  // ancestor that actually paints one. A transparent button (btn-danger,
  // btn-ghost) is legible only relative to whatever shows through it.
  //
  // A gradient (Sunrise's buttons) has no single colour: its background-color
  // is transparent, and reading only that measured the label against the card
  // behind it. So a gradient yields one candidate per colour stop, and the
  // label is judged against the worst one.
  const blend = (c, b) => ({
    r: c.r * c.a + b.r * (1 - c.a),
    g: c.g * c.a + b.g * (1 - c.a),
    b: c.b * c.a + b.b * (1 - c.a),
  });
  const effectiveBgs = (el) => {
    // Collect every painted layer up the tree, then composite them.
    //
    // The first version returned the first layer with alpha > 0 and treated it
    // as opaque. That is wrong for exactly the tokens this codebase uses:
    // --accent-secondary-soft is rgba(34,211,238,0.10), and reading it as solid
    // #22d3ee reported the update banner at 1:1 against its own link colour --
    // a fabricated failure that nearly sent me redesigning a component that was
    // fine. Alpha has to be blended, not ignored.
    const layers = [];
    let n = el;
    while (n) {
      const cs = getComputedStyle(n);
      const stops = cs.backgroundImage.includes("gradient")
        ? [...cs.backgroundImage.matchAll(/rgba?\\([^)]+\\)/g)].map((m) => parse(m[0])).filter((c) => c && c.a > 0)
        : [];
      // A gradient paints over its own element's background-color.
      if (stops.length) layers.push({ stops });
      const c = parse(cs.backgroundColor);
      if (stops.length && stops.every((s) => s.a >= 1)) break;
      if (c && c.a > 0) {
        layers.push({ stops: [c] });
        if (c.a >= 1) break; // opaque: nothing below it shows through
      }
      n = n.parentElement;
    }
    let bases = [{ r: 255, g: 255, b: 255 }];
    for (const layer of layers.reverse()) {
      bases = layer.stops.flatMap((c) => bases.map((b) => blend(c, b)));
    }
    return bases;
  };
  const lum = ({ r, g, b }) => {
    const f = (v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); };
    return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
  };
  // Text alpha counts too. A negative control caught this: setting the banner
  // text to rgba(232,230,240,0.25) -- nearly invisible -- still measured as a
  // clean 14:1, because only the background was being composited and the
  // foreground's own alpha was thrown away. Blend the text over its background
  // before measuring, exactly as the screen does.
  const ratio = (fgRaw, bg) => {
    const fg = fgRaw.a !== undefined && fgRaw.a < 1
      ? { r: fgRaw.r * fgRaw.a + bg.r * (1 - fgRaw.a),
          g: fgRaw.g * fgRaw.a + bg.g * (1 - fgRaw.a),
          b: fgRaw.b * fgRaw.a + bg.b * (1 - fgRaw.a) }
      : fgRaw;
    const a = lum(fg), b = lum(bg);
    return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
  };

  const worst = (fg, bgs) => bgs
    .map((bg) => ({ bg, contrast: ratio(fg, bg) }))
    .reduce((a, b) => (b.contrast < a.contrast ? b : a));

  const out = { theme: document.documentElement.getAttribute("data-theme") || "dark", buttons: [], link: null };
  for (const el of document.querySelectorAll("[data-probe]")) {
    const cs = getComputedStyle(el);
    const { bg, contrast } = worst(parse(cs.color), effectiveBgs(el));
    out.buttons.push({
      probe: el.getAttribute("data-probe"),
      color: cs.color,
      bg: "rgb(" + Math.round(bg.r) + "," + Math.round(bg.g) + "," + Math.round(bg.b) + ")",
      contrast: Math.round(contrast * 100) / 100,
      underlined: cs.textDecorationLine.includes("underline"),
    });
  }
  for (const el of document.querySelectorAll("[data-probe-fg]")) {
    const cs = getComputedStyle(el);
    const { bg, contrast } = worst(parse(cs.color), effectiveBgs(el));
    out.buttons.push({
      probe: el.getAttribute("data-probe-fg"),
      color: cs.color,
      bg: "rgb(" + Math.round(bg.r) + "," + Math.round(bg.g) + "," + Math.round(bg.b) + ")",
      contrast: Math.round(contrast * 100) / 100,
      underlined: false, // an underline is only a defect on a FILLED control
    });
  }
  const link = document.querySelector("[data-probe-link]");
  if (link) {
    const lcs = getComputedStyle(link);
    const pcs = getComputedStyle(document.querySelector("[data-probe-text]"));
    out.link = {
      underlined: lcs.textDecorationLine.includes("underline"),
      distinctFromProse: lcs.color !== pcs.color,
      contrast: Math.round(worst(parse(lcs.color), effectiveBgs(link)).contrast * 100) / 100,
    };
  }
  // Prove the switch actually took effect. A partially-applied theme produced
  // the CI failure this guards against, and silently measuring it is worse than
  // failing: the numbers look authoritative and describe nothing real.
  out.themeApplied = (document.documentElement.getAttribute("data-theme") || "dark") === theme;
  return JSON.stringify(out);
})(${JSON.stringify(theme)})`;

// ---------------------------------------------------------------------------
const version = await fetch(`http://127.0.0.1:${PORT}/json/version`).catch(() => null);
if (!version || !version.ok) {
  console.error("FAIL  no headless Chrome on port " + PORT + ".");
  console.error("      This check needs a real browser: contrast is a property of");
  console.error("      the RENDERED page, and no static parse can compute it.");
  console.error("      Run it through ./scripts/legibility_check.sh");
  process.exit(2); // never 0 -- a skipped legibility check must not read as a pass
}

const target = await (
  await fetch(`http://127.0.0.1:${PORT}/json/new?about:blank`, { method: "PUT" })
).json();
const ws = new WebSocket(target.webSocketDebuggerUrl);
let id = 0;
const pending = new Map();
const send = (method, params = {}) =>
  new Promise((r) => { pending.set(++id, r); ws.send(JSON.stringify({ id, method, params })); });
await new Promise((r) => ws.addEventListener("open", r));
ws.addEventListener("message", (ev) => {
  const m = JSON.parse(ev.data);
  if (m.id && pending.has(m.id)) { pending.get(m.id)(m.result); pending.delete(m.id); }
});
await send("Page.enable");
await send("Runtime.enable");

let failures = 0;
let checks = 0;
const fail = (msg) => { failures++; console.error("FAIL  " + msg); };

// Every theme. A palette that works in the dark one can be unreadable in the
// others, and each one redefines colour tokens.
for (const theme of THEMES) {
  await send("Page.navigate", { url: "file://" + fixturePaths[theme] });
  // Wait until the stylesheet is applied, not a fixed time. A fixed 400 ms
  // passed for months, then failed when Classic became the first theme in the
  // list: the first fixture on a cold browser measured before style.css
  // applied, so every modal anchor read as an underlined link.
  let styled = false;
  for (let i = 0; i < 100 && !styled; i++) {
    const r = await send("Runtime.evaluate", {
      expression: `document.readyState === "complete" && [...document.styleSheets].some((s) => s.href && s.href.endsWith("style.css") && s.cssRules.length > 0) && getComputedStyle(document.documentElement).getPropertyValue("--bg-primary").trim() !== ""`,
      returnByValue: true,
    });
    styled = r.result.value === true;
    if (!styled) await new Promise((r) => setTimeout(r, 100));
  }
  if (!styled) { fail(`[${theme}] style.css never applied to the fixture, so nothing here was measured`); continue; }
  const res = await send("Runtime.evaluate", { expression: AUDIT(theme), returnByValue: true });
  const data = JSON.parse(res.result.value);
  checks += 1;
  if (!data.themeApplied) {
    fail(`[${theme}] the theme did not apply, so every measurement below is meaningless`);
    continue;
  }

  for (const b of data.buttons) {
    checks += 2;
    if (b.contrast < MIN_CONTRAST) {
      fail(`[${theme}] ${b.probe} contrast ${b.contrast}:1 (need ${MIN_CONTRAST}:1) — ${b.color} on ${b.bg}`);
    }
    // A filled control that is underlined means link styling leaked into it.
    // .btn-link is the exception: it has no fill, and its underline is the
    // only thing that marks it as clickable.
    if (b.underlined && !b.probe.startsWith("btn-link|")) {
      fail(`[${theme}] ${b.probe} is underlined — link styling has leaked into a button`);
    }
  }

  // THE CONTROL. Without this the whole check could be satisfied by deleting
  // the modal link styling altogether: buttons would stop being underlined and
  // every assertion above would pass, while real links silently became
  // indistinguishable from prose. Fixing one by breaking the other is not a fix.
  checks += 3;
  if (!data.link) fail(`[${theme}] control link missing from the fixture`);
  else {
    if (!data.link.underlined)
      fail(`[${theme}] a real prose link is NOT underlined — link styling was removed rather than scoped`);
    if (!data.link.distinctFromProse)
      fail(`[${theme}] a real prose link is the same colour as surrounding prose`);
    if (data.link.contrast < MIN_CONTRAST)
      fail(`[${theme}] prose link contrast ${data.link.contrast}:1 (need ${MIN_CONTRAST}:1)`);
  }
  console.log(`${theme.padEnd(7)}: ${data.buttons.length} controls measured, link ok=${!!data.link && data.link.underlined}`);
}

// Chrome normalizes &#39; when serializing HTML. Polls with identical generated
// markup must leave the original nodes in place, even when that happens.
const pollAudit = `(async () => {
  document.body.innerHTML = '<div id="credential-health-card"><div id="credential-health-body"></div></div>' +
    '<a id="credential-health-link"></a><div id="settings-attn-list"></div>' +
    '<span id="notify-badge"></span><div id="notify-list"></div><div id="attention-list"></div>' +
    '<div id="collectors-container"></div><div id="cred-modal"></div>';
  window._userRole = 'owner';
  window.CP_I18N = {lang: 'en', dir: 'ltr', messages: ${messages}};
  ${i18nSource}
  let rows = [];
  let alerts = [];
  const meta = ['alpha', 'beta', 'bytelixir'].map(slug => ({slug, name: slug, fields: [{key: slug + '_login', required: true}]}));
  const fetch = async url => ({
    ok: true,
    json: async () => structuredClone({
      '/api/credentials/health': rows,
      '/api/collector-alerts': {collected: true, alerts},
      '/api/collectors/meta': meta,
      '/api/config': {alpha_login: 'alpha', beta_login: 'beta', bytelixir_login: 'bytelixir'},
    }[url]),
  });
  ${appSource}

  const body = document.getElementById('credential-health-body');
  const attention = document.getElementById('settings-attn-list');
  const bell = document.getElementById('notify-list');
  const dashboard = document.getElementById('attention-list');
  const control = (region, slug) => region.querySelector('[data-a1="' + slug + '"]');
  const unchanged = async (button, poll) => {
    button.focus();
    await poll();
    return button.isConnected && document.activeElement === button;
  };

  await CP.loadCollectors();
  rows = [
    {service: 'alpha', field: 'session_cookie', status: 'expiring_soon', age_hours: 1, why: "Bytelixir's session is ageing"},
    {service: 'alpha', field: 'api_token', status: 'expiring_soon', age_hours: 2},
  ];
  await CP.loadCredentialHealth();
  const originalTable = body.querySelector('table');
  const originalButton = body.querySelectorAll('button')[1];
  const serializedApostrophe = body.innerHTML.includes("Bytelixir's") && !body.innerHTML.includes('Bytelixir&#39;s');
  const healthUnchanged = await unchanged(originalButton, CP.loadCredentialHealth);
  originalButton.focus();
  rows[1] = {...rows[1], status: 'likely_expired'};
  await CP.loadCredentialHealth();
  const movedButton = body.querySelectorAll('button')[0];
  const healthReordered = body.querySelector('table') !== originalTable && document.activeElement === movedButton &&
    movedButton !== originalButton && movedButton.closest('tr').textContent.includes('api token');

  rows = [
    {service: 'alpha', field: 'session_cookie', status: 'expiring_soon', age_hours: 1},
    {service: 'bytelixir', field: 'session_cookie', status: 'expiring_soon', age_hours: 1},
  ];
  await CP.loadCollectorAlerts();
  const attentionUnchanged = await unchanged(control(attention, 'bytelixir'), CP.loadCredentialHealth);
  const attentionBellUnchanged = await unchanged(control(attention, 'bytelixir'), CP.loadCollectorAlerts);
  const bellUnchanged = await unchanged(control(bell, 'bytelixir'), CP.loadCollectorAlerts);
  const originalLink = control(attention, 'bytelixir');
  const attentionStartedSecond = attention.querySelectorAll('a')[1] === originalLink;
  originalLink.focus();
  rows.push({service: 'bytelixir', field: 'remember_cookie', status: 'likely_expired', age_hours: 366 * 24});
  await CP.loadCollectorAlerts();
  const newLink = control(attention, 'bytelixir');
  const attentionReordered = attentionStartedSecond && attention.querySelector('a') === newLink &&
    newLink !== originalLink && document.activeElement === newLink;
  const expiredOnly = attention.querySelectorAll('[data-a1="bytelixir"]').length === 1 &&
    newLink.closest('.attn-row').classList.contains('attn-fail') &&
    bell.querySelectorAll('[data-platform="bytelixir"]').length === 1 &&
    bell.querySelector('[data-platform="bytelixir"]').textContent.includes('remember cookie');

  rows = rows.map(row => ({...row, status: row.service === 'alpha' ? 'likely_expired' : row.status}));
  const originalBellButton = control(bell, 'alpha');
  const bellStartedSecond = bell.querySelectorAll('button')[1] === originalBellButton;
  originalBellButton.focus();
  await CP.loadCollectorAlerts();
  const newBellButton = control(bell, 'alpha');
  const bellReordered = bellStartedSecond && bell.querySelector('button') === newBellButton &&
    newBellButton !== originalBellButton && document.activeElement === newBellButton;

  rows = [
    {service: 'bytelixir', field: 'session_cookie', status: 'expiring_soon', age_hours: 1},
    {service: 'bytelixir', field: 'unknown', status: 'constructor', age_hours: 1},
    {service: 'bytelixir', field: 'remember_cookie', status: 'likely_expired', age_hours: 366 * 24},
  ];
  await CP.loadCollectorAlerts();
  const unknownStatus = bell.textContent.includes('remember cookie') && !bell.textContent.includes('session cookie') &&
    body.querySelector('tbody tr').textContent.includes('remember cookie') &&
    [...body.querySelectorAll('tbody tr')].at(-1).querySelector('.s-chip').textContent === t('app.credh.no_known_expiry');

  rows = [
    {service: 'alpha', field: 'session_cookie', status: 'expiring_soon', age_hours: 1, expires_at: '2030-02-05T12:00:00Z'},
    {service: 'alpha', field: 'api_token', status: 'expiring_soon', age_hours: 1, expires_at: '2030-02-01T12:00:00Z'},
  ];
  await CP.loadCollectorAlerts();
  const date = row => new Date(row.expires_at).toLocaleDateString(undefined, {year: 'numeric', month: 'short', day: 'numeric'});
  const tiedForecasts = [attention, bell].every(region =>
    region.textContent.includes('session cookie and api token') &&
    region.textContent.includes(date(rows[1])) && !region.textContent.includes(date(rows[0])));
  bell.style.width = '300px';
  const forecastMessage = bell.querySelector('.notify-item-msg');
  const forecastFitsBell = forecastMessage.scrollWidth <= forecastMessage.clientWidth;
  bell.style.width = '';

  rows = [];
  alerts = [
    {kind: 'docker', platform: 'box', focus_id: 'box-a', error: "First box's Docker is down"},
    {kind: 'docker', platform: 'box', focus_id: 'box-b', error: 'Second box has lost Docker'},
  ];
  await CP.loadCollectorAlerts();
  await CP.renderAttention([], []);
  const dashboardLink = dashboard.querySelectorAll('.attn-row')[1].querySelector('a');
  const dashboardUnchanged = await unchanged(dashboardLink, () => CP.renderAttention([], []));
  const oldDashboardLink = dashboard.querySelectorAll('.attn-row')[1].querySelector('a');
  oldDashboardLink.focus();
  alerts.reverse();
  await CP.loadCollectorAlerts();
  // The dashboard redraw fetches health independently of the bell's checks.
  for (let i = 0; i < 20 && oldDashboardLink.isConnected; i++) await Promise.resolve();
  const newDashboardLink = dashboard.querySelector('.attn-row a');
  const dashboardReordered = newDashboardLink !== oldDashboardLink && document.activeElement === newDashboardLink &&
    newDashboardLink.closest('.attn-row').querySelector('.attn-why').textContent === 'Second box has lost Docker';

  alerts.push({kind: 'stall', platform: 'cashpilot-honeygain', error: 'Honeygain on charlie is almost idle'});
  await CP.loadCollectorAlerts();
  for (let i = 0; i < 20 && newDashboardLink.isConnected; i++) await Promise.resolve();
  const dashboardStallArrived = dashboard.textContent.includes('Honeygain on charlie is almost idle') &&
    dashboard.textContent.includes('Second box has lost Docker');

  alerts = [
    {kind: 'image_update', platform: 'same-app', focus_id: 'box-a', error: 'Build for first box'},
    {kind: 'image_update', platform: 'same-app', focus_id: 'box-b', error: 'Build for second box'},
  ];
  await CP.loadCollectorAlerts();
  const imageLink = bell.querySelectorAll('a')[1];
  imageLink.focus();
  alerts = [alerts[1], alerts[0]].map(alert => ({...alert, error: alert.error + ' changed'}));
  await CP.loadCollectorAlerts();
  const bellLinksReordered = document.activeElement === bell.querySelector('a') &&
    document.activeElement.closest('.notify-item').textContent.includes('Build for second box changed');

  // An empty render must replace the helper's cached markup too.
  const sameAlerts = alerts;
  alerts = [];
  await CP.loadCollectorAlerts();
  const bellWasEmpty = !!bell.querySelector('.notify-empty') && !bell.querySelector('.notify-item');
  alerts = sameAlerts;
  await CP.loadCollectorAlerts();
  const bellRefilled = bellWasEmpty && !bell.querySelector('.notify-empty') && bell.querySelectorAll('.notify-item').length === 2;

  const missing = worker_id => ({kind: 'missing', platform: 'alpha', name: 'Alpha', error: 'Gone from box',
    everywhere: false, boxes: [{worker_id, name: 'Same box'}]});
  alerts = [missing(111)];
  await CP.renderAttention([], []);
  const forget = '[data-action="forgetDeployment"]';
  const oldForget = dashboard.querySelector(forget);
  alerts = [missing(222)];
  await CP.loadCollectorAlerts();
  for (let i = 0; i < 20 && oldForget.isConnected; i++) await Promise.resolve();
  const dashboardForgetTarget = oldForget.dataset.a2 === '111' && dashboard.querySelector(forget)?.dataset.a2 === '222';

  // Render the current payload first so replacing the region is the only change.
  await CP.renderAttention([], []);
  const replacement = dashboard.cloneNode(false);
  dashboard.replaceWith(replacement);
  await CP.loadCollectorAlerts();
  for (let i = 0; i < 20 && !replacement.firstElementChild; i++) await Promise.resolve();
  const dashboardRefilled = replacement.querySelector(forget)?.dataset.a2 === '222';

  await CP.loadCollectors();
  const auth = platform => ({kind: 'collector', category: 'auth', platform, error: 'HTTP 401'});
  rows = [{service: 'alpha', field: 'token', status: 'likely_expired', age_hours: 24}];
  alerts = [{kind: 'account_disabled', platform: 'alpha', error: 'Provider turned off account'}];
  await CP.loadCollectorAlerts();
  const disabledWins = attention.textContent.includes('No login here fixes it') && !control(attention, 'alpha') &&
    !!attention.querySelector('a[href="/#account-disabled-alpha"]') && bell.querySelectorAll('[data-platform="alpha"]').length === 1 &&
    !!bell.querySelector('[data-kind="account_disabled"] a[href="/#account-disabled-alpha"]') && !control(bell, 'alpha');
  const disabledHealthAction = !body.querySelector('button') && !!body.querySelector('a[href="/#account-disabled-alpha"]');

  alerts = [{kind: 'collector', category: 'transient', platform: 'alpha', error: 'provider unreachable'}, auth('alpha'), auth('beta')];
  await CP.loadCollectorAlerts();
  const authTargets = attention.querySelectorAll('.attn-row').length === 2 && bell.querySelectorAll('.notify-item').length === 2 &&
    ['alpha', 'beta'].every(slug =>
    control(attention, slug)?.getAttribute('href') === '#collector-' + slug &&
    control(attention, slug)?.closest('.attn-row').textContent.includes(slug) &&
    control(bell, slug)?.dataset.action === 'openCredentialModal' &&
    control(bell, slug)?.closest('.notify-item').dataset.category === 'auth');

  alerts.push({kind: 'image_update', platform: 'alpha', error: 'Build waiting', category: 'notice'});
  await CP.loadCollectorAlerts();
  const imageUpdateAndFailure = bell.querySelectorAll('[data-platform="alpha"]').length === 2 &&
    !!bell.querySelector('[data-kind="image_update"] a[href="/fleet#fleet-updates"]') &&
    !!attention.querySelector('a[href="/fleet#fleet-updates"]') && !!control(attention, 'alpha');

  return {serializedApostrophe, healthUnchanged, healthReordered, attentionUnchanged, attentionBellUnchanged,
    bellUnchanged, attentionReordered, expiredOnly, bellReordered, unknownStatus, dashboardUnchanged, dashboardReordered,
    bellLinksReordered, bellRefilled, dashboardForgetTarget, dashboardRefilled, disabledWins, authTargets,
    tiedForecasts, forecastFitsBell, dashboardStallArrived, disabledHealthAction, imageUpdateAndFailure};
})()`;
const pollResult = await send("Runtime.evaluate", { expression: pollAudit, awaitPromise: true, returnByValue: true });
if (pollResult.exceptionDetails || !pollResult.result?.value) {
  fail(`polling browser audit did not return a result: ${JSON.stringify(pollResult)}`);
} else {
  const pollChecks = {
    serializedApostrophe: "Chrome did not normalize the escaped apostrophe in the fixture",
    healthUnchanged: "an unchanged health poll replaced or unfocused the Credential health button",
    healthReordered: "focus did not follow the same credential field when its row moved",
    attentionUnchanged: "an unchanged health poll replaced or unfocused the attention link",
    attentionBellUnchanged: "an unchanged bell poll replaced or unfocused the attention link",
    bellUnchanged: "an unchanged bell poll replaced or unfocused the bell button",
    attentionReordered: "focus did not follow the same Settings attention link when its row moved",
    expiredOnly: "Settings and the bell did not show one worst forecast for Bytelixir",
    bellReordered: "focus did not follow the same bell button when its row moved",
    unknownStatus: "an inherited status name interfered with credential rendering or forecast order",
    dashboardUnchanged: "an unchanged dashboard redraw replaced or unfocused its attention link",
    dashboardReordered: "focus did not follow the same dashboard link after a bell poll moved its row",
    bellLinksReordered: "focus did not follow the same box when two bell links pointed to Fleet",
    bellRefilled: "the bell did not render the same alerts again after an empty poll",
    dashboardForgetTarget: "the dashboard kept a stale Forget target after the worker id changed",
    dashboardRefilled: "the dashboard did not fill a replacement list after an identical poll",
    disabledWins: "a disabled provider account still showed an expiry forecast or a credentials action",
    authTargets: "Settings and the bell did not offer an action for each failed collector",
    tiedForecasts: "tied forecasts did not name both fields and show the earliest expiry in Settings and the bell",
    forecastFitsBell: "the bell clipped the credential forecast message",
    dashboardStallArrived: "a new traffic stall did not reach the dashboard when the other alerts stayed the same",
    disabledHealthAction: "credential health did not link to the disabled provider instead of offering a login update",
    imageUpdateAndFailure: "a collector failure hid an image update or Settings did not link to it on Fleet",
  };
  for (const [name, message] of Object.entries(pollChecks)) {
    checks++;
    if (!pollResult.result.value[name]) fail(message);
  }
}

ws.close();
console.log(`${checks - failures}/${checks} browser checks passed`);
if (failures) process.exit(1);
