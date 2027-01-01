// A static, read-only copy of the dashboard for the web demo (cashpilot.club/demo/).
//
//   node scripts/ui_demo_export.mjs <baseUrl> <outDir> [<url prefix>]
//
// <baseUrl> is a seeded instance (scripts/ui_demo_seed.py --serve PORT). The
// export signs in as the seed's read-only viewer account, so the app itself
// hides every button that changes something. It saves each page's HTML, the
// assets it loads and every API answer it read into <outDir>, ready to be
// served under <url prefix> (default /demo/) by any static host. demo.js,
// written next to them, answers the app's API calls from that bundle,
// refuses every write, keeps the clock at the time of the export so the data
// does not age, and shows a "Demo, sample data" bar on every page.
//
// Every number and name in it comes from the seed, which is invented.
// Needs the `playwright` npm package and Google Chrome (channel "chrome");
// set PW_CHANNEL="" to use Playwright's own Chromium instead.
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { pathToFileURL } from 'node:url';

const VIEWER = process.env.CP_DEMO_VIEWER || 'guest';
const PASS = process.env.CP_DEMO_PASSWORD || 'demo-password-1';

// The pages a viewer has, and what each one clicks so the answers a visitor
// can open later (a row's instances, the 30-day charts, another server) are
// in the bundle too.
const PAGES = [
  { path: '/', out: 'index.html', explore: async (page) => {
    await clickAll(page, '.breakdown-row.expandable td:nth-child(2)');
    await clickAll(page, '.chart-period-btn');
    // Every server, container and period the resource charts offer.
    const options = (sel) => page.locator(sel + ' option').evaluateAll((os) => os.map((o) => o.value));
    for (const server of await options('#usage-server')) {
      await page.selectOption('#usage-server', server);
      await page.waitForTimeout(400);
      for (const container of await options('#usage-container')) {
        await page.selectOption('#usage-container', container);
        await page.waitForTimeout(300);
        for (const days of ['30', '7']) {
          await page.click(`.usage-period-btn[data-days="${days}"]`);
          await page.waitForTimeout(300);
        }
      }
    }
  } },
  { path: '/fleet', out: 'fleet/index.html' },
  { path: '/catalog', out: 'catalog/index.html', explore: async (page) => {
    // Every catalog card opens a detail view; open each once.
    const cards = await page.locator('[data-action="openServiceDetail"]').all();
    for (const card of cards) {
      if (!(await card.isVisible().catch(() => false))) continue;
      await card.click().catch(() => {});
      await page.waitForTimeout(250);
      await page.keyboard.press('Escape');
      await page.waitForTimeout(100);
    }
  } },
];

async function clickAll(page, selector) {
  for (const el of await page.locator(selector).all()) {
    if (!(await el.isVisible().catch(() => false))) continue;
    await el.click().catch(() => {});
    await page.waitForTimeout(400);
  }
}

function pagePath(prefix, path) {
  return prefix + (path === '/' ? '' : path.replace(/^\//, '') + '/');
}

// Point the page's own absolute links and assets at the copy under <prefix>.
function rewriteHtml(html, prefix, now) {
  // Setup cannot run in the demo; its tab leads to the install page instead.
  const routes = { ...Object.fromEntries(PAGES.map((p) => [p.path, pagePath(prefix, p.path)])), '/setup': '/download/' };
  html = html.replace(/\b(href|src)="\/(static|i18n)\/([^"?]*)(\?[^"]*)?"/g, (_m, attr, dir, rest) => `${attr}="${prefix}${dir}/${rest}"`);
  html = html.replace(/\bhref="(\/[a-z]*)"/g, (m, path) => (routes[path] ? `href="${routes[path]}"` : m));
  const head = [
    `<script src="${prefix}demo.js" data-prefix="${prefix}" data-now="${now}"></script>`,
    `<link rel="stylesheet" href="${prefix}demo.css">`,
    // The site's own analytics: no cookies, no personal data.
    '<script defer src="https://umami.geiser.cloud/script.js" data-website-id="5038894d-03c2-4006-8e8f-ea63b96e7109" data-domains="cashpilot.club" data-exclude-search="true" data-exclude-hash="true"></script>',
  ].join('\n  ');
  html = html.replace(/<head>/, `<head>\n  ${head}`);
  html = html.replace(/<title>([^<]*)<\/title>/, (_m, t) => `<title>Demo: ${t}</title>`);
  return html;
}

export function apiAnswer(res, body) {
  // Plain JSON replays as 200. Keep every other status, including other successes.
  const status = res.status();
  return status === 200 ? body : { __status: status, body };
}

// One API answer from the page. A server error is reported before the body is
// read: a plain-text 500 has no JSON to keep, but the export must still fail
// on it rather than ship a demo whose chart cannot load.
export async function captureApi(res, key, api, problems, where) {
  if (res.status() >= 500) problems.push(`${where}: ${key} answered ${res.status()}`);
  // A refusal is kept as one too: the app asks some endpoints a viewer
  // may not read (403) and copes with the answer, as it does live.
  let body;
  try { body = await res.json(); } catch { return; /* not JSON: leave it out */ }
  api[key] = apiAnswer(res, body);
}

async function main() {
  // Loaded here, not at the top, so the tests can import the helpers below
  // without Playwright installed.
  const { chromium } = await import('playwright');
  const { DESKTOP, settle } = await import('./ui_screenshots.mjs');
  const [, , baseArg, outDir, prefixArg = '/demo/'] = process.argv;
  if (!baseArg || !outDir) {
    console.error('usage: node ui_demo_export.mjs <baseUrl> <outDir> [<url prefix>]');
    process.exit(2);
  }
  const base = baseArg.replace(/\/$/, '');
  const prefix = prefixArg.endsWith('/') ? prefixArg : prefixArg + '/';
  const channel = process.env.PW_CHANNEL ?? 'chrome';
  const browser = await chromium.launch({ channel: channel || undefined, headless: true });
  const ctx = await browser.newContext({ viewport: DESKTOP, colorScheme: 'dark' });
  const problems = [];

  const login = await ctx.newPage();
  await login.goto(base + '/login');
  await login.fill('#username', VIEWER);
  await login.fill('#password', PASS);
  await Promise.all([login.waitForURL(base + '/'), login.click('button[type="submit"]')]);
  await login.close();

  const api = {};
  const assets = new Map();
  const now = Date.now();
  for (const p of PAGES) {
    const page = await ctx.newPage();
    page.on('pageerror', (e) => problems.push(`${p.path}: ${e.message}`));
    page.on('response', async (res) => {
      const req = res.request();
      const url = new URL(res.url());
      if (url.origin !== base || req.method() !== 'GET') return;
      if (url.pathname.startsWith('/api/')) {
        await captureApi(res, url.pathname + url.search, api, problems, p.path);
      } else if (/^\/(static|i18n)\//.test(url.pathname)) {
        try { assets.set(url.pathname, await res.body()); } catch { /* redirected or empty */ }
      }
    });
    const res = await page.goto(base + p.path, { waitUntil: 'domcontentloaded' });
    if (!res || res.status() >= 400 || new URL(page.url()).pathname !== p.path) {
      problems.push(`${p.path}: HTTP ${res && res.status()}, landed on ${page.url()}`);
    }
    await settle(page);
    if (p.explore) await p.explore(page);
    await settle(page);
    // The HTML as the server sent it, not the DOM the scripts built: the demo
    // runs the same scripts on it.
    const html = await (await ctx.request.get(base + p.path)).text();
    const file = join(outDir, p.out);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, rewriteHtml(html, prefix, now));
    await page.close();
  }
  await browser.close();

  for (const [path, body] of assets) {
    const file = join(outDir, path);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, body);
  }
  const keys = Object.keys(api).sort();
  const bundle = Object.fromEntries(keys.map((k) => [k, api[k]]));
  writeFileSync(join(outDir, 'api.json'), JSON.stringify(dropLoopbackDashboards(bundle)));
  writeFileSync(join(outDir, 'demo.js'), DEMO_JS);
  writeFileSync(join(outDir, 'demo.css'), DEMO_CSS);
  console.log(`${PAGES.length} pages, ${assets.size} assets, ${keys.length} API answers in ${outDir}`);
  if (problems.length) {
    console.error('problems:\n  ' + problems.join('\n  '));
    process.exit(1);
  }
}

// A catalog dashboard on the user's own machine (Storj on localhost:14002 and
// the like) is right in the app, but on a public site the link would open a
// port on the visitor's machine. The demo shows those services without one.
const LOOPBACK = new Set(['localhost', '127.0.0.1', '[::1]']);
export function dropLoopbackDashboards(value) {
  if (Array.isArray(value)) value.forEach(dropLoopbackDashboards);
  else if (value && typeof value === 'object') {
    const url = value.cashout && value.cashout.dashboard_url;
    if (typeof url === 'string') {
      let host = null;
      try { host = new URL(url).hostname; } catch { /* not a URL: leave it */ }
      if (LOOPBACK.has(host)) value.cashout.dashboard_url = null;
    }
    Object.values(value).forEach(dropLoopbackDashboards);
  }
  return value;
}

// Loaded first in every exported page, before the app's own scripts.
export const DEMO_JS = `// Demo of the CashPilotClub dashboard, with invented sample data.
// Made by scripts/ui_demo_export.mjs in GeiserX/CashPilot. It answers the
// app's API calls from api.json, refuses every write, and keeps the clock at
// the time of the export so the sample data does not age.
(() => {
  'use strict';
  const me = document.currentScript;
  const prefix = me.dataset.prefix;
  const frozen = Number(me.dataset.now);
  const pages = { '/': '', '/fleet': 'fleet/', '/catalog': 'catalog/' };
  const READ_ONLY = 'This is a read-only demo with sample data. Changes to the sample data are not saved.';

  // The clock: the time of the export, moving on from there.
  const RealDate = Date;
  const offset = frozen - RealDate.now();
  class DemoDate extends RealDate {
    constructor(...args) { if (args.length) super(...args); else super(RealDate.now() + offset); }
    static now() { return RealDate.now() + offset; }
  }
  window.Date = DemoDate;

  // One shared read of the bundle; a failed one is forgotten so the next call retries.
  let bundle = null;
  const answers = () => bundle || (bundle = fetch(prefix + 'api.json')
    .then((r) => { if (!r.ok) throw new Error('api.json: HTTP ' + r.status); return r.json(); })
    .catch((e) => { bundle = null; throw e; }));
  const json = (status, body) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
  const realFetch = window.fetch.bind(window);
  window.fetch = async (input, init = {}) => {
    const url = new URL(typeof input === 'string' ? input : input.url, location.href);
    const method = (init.method || (typeof input === 'object' && input.method) || 'GET').toUpperCase();
    if (url.origin !== location.origin || !url.pathname.startsWith('/api/')) return realFetch(input, init);
    if (method !== 'GET') { notice(READ_ONLY); return json(403, { detail: READ_ONLY }); }
    let all;
    try { all = await answers(); } catch { return json(503, { detail: 'The demo data did not load. Try again.' }); }
    let key = url.pathname + url.search;
    // A usage view asked for before a box is picked shows the box the 7-day view starts on.
    if (!(key in all) && url.pathname === '/api/usage' && !url.searchParams.has('worker_id')) {
      const start = all['/api/usage?days=7'];
      if (start && start.worker_id != null) { url.searchParams.set('worker_id', start.worker_id); key = url.pathname + url.search; }
    }
    if (!(key in all)) return json(404, { detail: 'Not part of the demo.' });
    const answer = all[key];
    return answer && answer.__status ? json(answer.__status, answer.body) : json(200, answer);
  };

  // The app's own pages: the three the demo has go to their copy, the rest
  // stay closed. Any other link (the site's own pages) works as usual.
  const closed = ['/setup', '/payouts', '/activity', '/settings', '/import', '/login', '/logout', '/onboarding', '/register'];
  document.addEventListener('click', (e) => {
    const a = e.target.closest && e.target.closest('a[href^="/"]');
    if (!a || a.getAttribute('href').startsWith(prefix)) return;
    const url = new URL(a.href);
    if (url.pathname in pages) { e.preventDefault(); location.href = prefix + pages[url.pathname] + url.hash; }
    else if (closed.some((p) => url.pathname === p || url.pathname.startsWith(p + '/'))) {
      e.preventDefault();
      notice('That page is not part of the demo. Install CashPilot Club to use it.');
    }
  }, true);
  document.addEventListener('submit', (e) => { e.preventDefault(); notice(READ_ONLY); }, true);

  let timer;
  function notice(text) {
    let el = document.getElementById('demo-notice');
    if (!el) {
      el = document.createElement('div');
      el.id = 'demo-notice';
      el.setAttribute('role', 'status');
      document.body.appendChild(el);
    }
    el.textContent = text;
    el.classList.add('show');
    clearTimeout(timer);
    timer = setTimeout(() => el.classList.remove('show'), 4000);
  }

  document.addEventListener('DOMContentLoaded', () => {
    const bar = document.createElement('div');
    bar.id = 'demo-bar';
    bar.innerHTML = '<strong>Demo, sample data.</strong> <span>Every box, balance and payout here is invented. Changes to the sample data are not saved.</span> <a href="/download/">Get CashPilotClub</a>';
    document.body.prepend(bar);
  });
})();
`;

export const DEMO_CSS = `/* Controls that save to an account, which the demo has not got: the theme
   and language pickers, the password form, the power tariff editor and
   adding a box. The pages show the default theme in English. There is no
   session either, so Sign out and the menu's dividers go too. */
.avatar-theme, .lang-picker, #change-password-btn, #power-settings, #add-worker,
.avatar-dropdown-divider, form[action="/logout"] { display: none !important; }
#demo-bar {
  position: relative; z-index: 1000;
  display: flex; flex-wrap: wrap; gap: 0.25rem 0.75rem; align-items: center; justify-content: center;
  padding: 0.5rem 1rem; background: #fb7185; color: #07070c; font: 500 14px/1.4 system-ui, sans-serif; text-align: center;
}
#demo-bar a { color: #07070c; font-weight: 700; text-decoration: underline; }
#demo-notice {
  position: fixed; left: 50%; bottom: 1.5rem; z-index: 1001; transform: translate(-50%, 1rem);
  max-width: min(90vw, 36rem); padding: 0.75rem 1rem; border-radius: 8px;
  background: #1c1b29; color: #ededf4; border: 1px solid #fb7185; font: 14px/1.4 system-ui, sans-serif;
  opacity: 0; pointer-events: none; transition: opacity 0.2s, transform 0.2s;
}
#demo-notice.show { opacity: 1; transform: translate(-50%, 0); }
`;

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) await main();
