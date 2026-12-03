// Run the real theme code against a stub DOM.
//
// The themes are the list in app/themes.json. What has to hold, and only
// running the code shows it:
//   1. every page's pre-paint script reads the localStorage key the theme code
//      writes, so a saved theme paints first; an unknown or old value, or none,
//      paints the default;
//   2. on a signed-in page the theme the server wrote into <html data-theme>
//      wins over whatever the browser kept, and is mirrored into that key;
//   3. the avatar menu's buttons, one per theme, switch the page, mark the
//      chosen one, and save it to the account;
//   4. nothing reads the theme back after the page loads, so a late reply can
//      never undo a click made while it was in flight.
//
//   node scripts/theme_check.mjs
//
// Exits non-zero on any mismatch.
import './i18n_stub.mjs';
import {readFileSync} from 'node:fs';
import {runInNewContext} from 'node:vm';

const SPEC = JSON.parse(readFileSync('app/themes.json', 'utf8'));
const IDS = SPEC.themes.map(t => t.id);
const DEFAULT = SPEC.default;
// What the server renders into the pre-paint script (app.themes.CONFIG).
const CONFIG = {default: DEFAULT, ids: IDS};

const src = readFileSync('app/static/js/app.js', 'utf8');

let bad = 0;
const check = (label, cond, detail) => {
  console.log(`  ${cond ? 'ok  ' : 'FAIL'} ${label}${cond ? '' : `  <- ${detail}`}`);
  if (!cond) bad++;
};

// blocked: storage throws on every call, as it does when the browser blocks it.
function makeEnv(stored, {blocked = false} = {}) {
  const store = new Map(stored == null ? [] : [['cp-theme', stored]]);
  const deny = () => { throw new Error('SecurityError: storage is blocked'); };
  const localStorage = blocked ? {getItem: deny, setItem: deny}
    : {getItem: k => (store.has(k) ? store.get(k) : null), setItem: (k, v) => store.set(k, String(v))};
  const attrs = {};
  const buttons = IDS.map(choice => {
    const b = {dataset: {themeChoice: choice}, attrs: {}, listeners: {}};
    b.setAttribute = (k, v) => { b.attrs[k] = v; };
    b.addEventListener = (ev, fn) => { b.listeners[ev] = fn; };
    return b;
  });
  const posts = [];
  const gets = [];
  const document = {
    documentElement: {getAttribute: k => attrs[k] ?? null, setAttribute: (k, v) => { attrs[k] = v; }},
    getElementById: () => null,
    querySelector: () => null,
    querySelectorAll: sel => (sel === '[data-theme-choice]' ? buttons : []),
  };
  const api = (path, opts) => {
    if (opts && opts.method === 'POST') posts.push(opts.body);
    else { gets.push(path); return Promise.resolve({theme: 'dark'}); } // the value from before the click
    return Promise.resolve({status: 'saved'});
  };
  const window = {};
  return {store, attrs, buttons, posts, gets, localStorage, document, api, window};
}

const fns = src.slice(src.indexOf('  function themeConfig('), src.indexOf('  function initAvatarDropdown('));
// window.CP_THEMES is what the pre-paint script leaves behind on every page.
const load = (env, fromPrePaint = false) => {
  if (!fromPrePaint) env.window.CP_THEMES = CONFIG;
  return new Function('document', 'localStorage', 'api', 'toast', 'window',
    `${fns}; return {initThemePicker, applyTheme};`,
  )(env.document, env.localStorage, env.api, () => {}, env.window);
};

// The one pre-paint script, with the server's config filled in where Jinja
// would put it. Every page template must include it inside a nonce'd script.
const PARTIAL = readFileSync('app/templates/_theme_prepaint.html', 'utf8').replace(/\{#[\s\S]*?#\}/g, '');
const slot = /\{\{\s*theme_config\s*\|\s*tojson\s*\}\}/;
check('the pre-paint script takes the theme list from the server', slot.test(PARTIAL), PARTIAL);
const PREPAINT = PARTIAL.replace(slot, JSON.stringify(CONFIG)).trim();
// What the server puts on <html> before any script runs. A sign-in page has no
// account, so it renders the default, marked as only a fallback; a signed-in
// page renders the account's theme (section 2), never the marker.
const SIGNED_OUT = ['auth.html', 'onboarding.html'];
const htmlTag = tpl => (readFileSync(`app/templates/${tpl}`, 'utf8').match(/<html[^>]*>/) || [''])[0];
for (const tpl of SIGNED_OUT) {
  const tag = htmlTag(tpl);
  check(`${tpl}: renders the default theme with JS off`, /\sdata-theme="\{\{ theme_default \}\}"/.test(tag), tag);
  check(`${tpl}: marks it as only a fallback`, /\sdata-theme-fallback[\s>]/.test(tag), tag);
}
check('base.html: never marks the account theme as a fallback', !/data-theme-fallback/.test(htmlTag('base.html')), htmlTag('base.html'));
const serverRender = (tpl, env) => {
  if (!SIGNED_OUT.includes(tpl)) return;
  env.attrs['data-theme'] = DEFAULT;
  env.attrs['data-theme-fallback'] = '';
};
const prePaint = tpl => {
  const html = readFileSync(`app/templates/${tpl}`, 'utf8');
  const ok = /<script nonce="\{\{ csp_nonce\(request\) \}\}">\s*\{% include "_theme_prepaint.html" %\}/.test(html);
  check(`${tpl}: includes the pre-paint script first thing in a nonce'd script`, ok, 'not found');
  return ok && (env => {
    serverRender(tpl, env);
    new Function('document', 'localStorage', 'window', PREPAINT)(env.document, env.localStorage, env.window);
  });
};

// --- 1. the pre-paint script, from every template that has one --------------
for (const tpl of ['base.html', 'auth.html', 'onboarding.html']) {
  const run = prePaint(tpl);
  if (!run) continue;
  for (const saved of IDS) {
    const env = makeEnv(saved);
    run(env);
    check(`${tpl}: a saved ${saved} paints ${saved}`, env.attrs['data-theme'] === saved, env.attrs['data-theme']);
  }
  for (const saved of [null, 'sepia', 'Dark', '']) {
    const env = makeEnv(saved);
    run(env);
    check(`${tpl}: ${JSON.stringify(saved)} saved paints the default, ${DEFAULT}`, env.attrs['data-theme'] === DEFAULT, env.attrs['data-theme']);
  }
  const env = makeEnv(null);
  run(env);
  check(`${tpl}: leaves the theme list for app.js`, JSON.stringify(env.window.CP_THEMES) === JSON.stringify(CONFIG), env.window.CP_THEMES);
  // Storage blocked: the script must still leave the list and paint a theme.
  const blocked = makeEnv(null, {blocked: true});
  let threw = null;
  try { run(blocked); } catch (e) { threw = e.message; }
  check(`${tpl}: blocked storage does not stop the script`, threw === null, threw);
  check(`${tpl}: blocked storage still leaves the theme list`, JSON.stringify(blocked.window.CP_THEMES) === JSON.stringify(CONFIG), blocked.window.CP_THEMES);
  check(`${tpl}: blocked storage paints the default`, blocked.attrs['data-theme'] === DEFAULT, blocked.attrs['data-theme']);
}
{
  // Blocked storage on a signed-in page: the server theme stays, the script
  // finishes, and the picker still switches and saves.
  const run = prePaint('base.html');
  const env = makeEnv(null, {blocked: true});
  env.attrs['data-theme'] = 'light';
  let threw = null;
  try {
    run(env);
    load(env, true).initThemePicker();
    env.buttons.find(b => b.dataset.themeChoice === 'warm').listeners.click();
  } catch (e) { threw = e.message; }
  await Promise.resolve();
  const pressed = env.buttons.filter(b => b.attrs['aria-pressed'] === 'true').map(b => b.dataset.themeChoice);
  check('blocked storage: the picker still switches and saves',
    threw === null && env.attrs['data-theme'] === 'warm' && pressed.join() === 'warm' && env.posts.length === 1 && env.posts[0].theme === 'warm',
    JSON.stringify({threw, theme: env.attrs['data-theme'], pressed, posts: env.posts}));
}
{
  // A page that reaches the picker with no theme on <html> marks the default.
  const env = makeEnv(null);
  load(env).initThemePicker();
  const pressed = env.buttons.filter(b => b.attrs['aria-pressed'] === 'true').map(b => b.dataset.themeChoice);
  check(`no theme on <html>: the picker marks the default, ${DEFAULT}`, pressed.join() === DEFAULT && env.attrs['data-theme'] === DEFAULT, pressed);
}
{
  // An unknown value never reaches the page through the picker either.
  const env = makeEnv('dark');
  env.attrs['data-theme'] = 'dark';
  load(env).applyTheme('sepia');
  check('applyTheme ignores a value that is not a theme', env.attrs['data-theme'] === 'dark' && env.store.get('cp-theme') === 'dark', env.attrs['data-theme']);
}
{
  const env = makeEnv(null);
  load(env).applyTheme('classic');
  check('choosing a theme writes the key the pre-paint reads', env.store.get('cp-theme') === 'classic', [...env.store]);
}

// --- 2. the server's theme wins on a signed-in page -------------------------
{
  // Another user left Classic in this browser; this user's account says dark.
  const run = prePaint('base.html');
  const env = makeEnv('classic');
  env.attrs['data-theme'] = 'dark'; // what the server rendered
  run(env);
  check('the server theme beats the browser leftover', env.attrs['data-theme'] === 'dark', env.attrs['data-theme']);
  check('and is mirrored for the sign-in pages', env.store.get('cp-theme') === 'dark', [...env.store]);
}
{
  const run = prePaint('base.html');
  for (const t of IDS) {
    const env = makeEnv(null);
    env.attrs['data-theme'] = t;
    run(env);
    check(`a server ${t} paints ${t} on an empty browser`, env.attrs['data-theme'] === t && env.store.get('cp-theme') === t, [...env.store]);
  }
}

// --- 3. the avatar menu picker ----------------------------------------------
// Every theme to every other one.
for (const [from, to] of IDS.flatMap(a => IDS.filter(b => b !== a).map(b => [a, b]))) {
  const env = makeEnv(from);
  env.attrs['data-theme'] = from;
  load(env).initThemePicker();
  const pressed = () => env.buttons.filter(b => b.attrs['aria-pressed'] === 'true').map(b => b.dataset.themeChoice);
  check(`${from}: its button starts pressed`, pressed().join() === from, pressed());
  env.buttons.find(b => b.dataset.themeChoice === to).listeners.click();
  await Promise.resolve();
  check(`${from} -> ${to}: page, key, pressed button and saved value follow`,
    env.attrs['data-theme'] === to && env.store.get('cp-theme') === to && pressed().join() === to
      && env.posts.length === 1 && env.posts[0].theme === to,
    JSON.stringify({theme: env.attrs['data-theme'], pressed: pressed(), posts: env.posts}));
}

// --- 4. no late read can undo a click ---------------------------------------
{
  const env = makeEnv('dark');
  env.attrs['data-theme'] = 'dark';
  load(env).initThemePicker();
  env.buttons.find(b => b.dataset.themeChoice === 'classic').listeners.click();
  await new Promise(r => setTimeout(r, 0));
  check('the picker never reads the theme back from the server', env.gets.length === 0, JSON.stringify(env.gets));
  check('so a click during page load stays', env.attrs['data-theme'] === 'classic', env.attrs['data-theme']);
}

{
  const env = makeEnv('dark');
  const requests = [];
  let saved;
  env.api = (_path, {body}) => new Promise((resolve, reject) => {
    requests.push({
      theme: body.theme,
      finish: () => { saved = body.theme; resolve(); },
      reject,
    });
  });
  load(env).initThemePicker();
  env.buttons.find(b => b.dataset.themeChoice === 'light').listeners.click();
  await Promise.resolve();
  env.buttons.find(b => b.dataset.themeChoice === 'classic').listeners.click();
  await Promise.resolve();
  check('a second theme paints while the first save is pending', env.attrs['data-theme'] === 'classic', env.attrs);
  check('the second save waits for the first save', requests.map(r => r.theme).join() === 'light', requests.map(r => r.theme));
  // Settle the second POST first if the picker let it start early.
  const prematureSave = requests[1];
  prematureSave?.finish();
  requests[0].finish();
  await new Promise(resolve => setImmediate(resolve));
  if (!prematureSave) requests[1]?.finish();
  check('the last choice is the last one saved', saved === 'classic', saved);

  env.buttons.find(b => b.dataset.themeChoice === 'light').listeners.click();
  await new Promise(resolve => setImmediate(resolve));
  env.buttons.find(b => b.dataset.themeChoice === 'dark').listeners.click();
  requests[2].reject(new Error('save failed'));
  await new Promise(resolve => setImmediate(resolve));
  requests[3]?.finish();
  check('a failed save does not stop the next selection from saving', saved === 'dark', saved);
}

{
  let theme = 'classic';
  let chart;
  let reads = 0;
  const observers = [];
  const canvas = {};
  const document = {
    documentElement: {},
    getElementById: id => id === 'earnings-chart' ? canvas : null,
    querySelectorAll: () => [],
    addEventListener() {},
  };
  class Chart {
    constructor(canvas, {data, options}) { Object.assign(this, {canvas, data, options}); chart = this; }
    destroy() {}
    update() {}
  }
  const cp = runInNewContext(`${src}\nCP;`, {
    document, window: {}, Chart, t,
    MutationObserver: class {
      constructor(callback) { observers.push(callback); }
      observe() {}
    },
    getComputedStyle: () => ({getPropertyValue: key => `${theme}${key}`}),
    fetch: async () => {
      reads++;
      return {ok: true, json: async () => [{date: '2026-12-01', amount: 12}]};
    },
  });
  await cp.loadEarningsChart('7');
  check('chart uses the original theme colors', chart.data.datasets[0].backgroundColor === 'classic--chart-bar', chart.data);
  theme = 'light';
  observers.forEach(callback => callback());
  check('changing themes recolors the chart bars, hover, axes and tooltip',
    chart.data.datasets[0].backgroundColor === 'light--chart-bar'
      && chart.data.datasets[0].hoverBackgroundColor === 'light--text-primary'
      && chart.options.scales.y.grid.color === 'light--border-color'
      && chart.options.plugins.tooltip.backgroundColor === 'light--bg-secondary',
    {bars: chart.data.datasets[0].backgroundColor, tooltip: chart.options.plugins.tooltip.backgroundColor});
  check('the theme change keeps the plotted earnings without another fetch',
    chart.data.labels.join() === '2026-12-01' && chart.data.datasets[0].data.join() === '12' && reads === 1,
    {data: chart.data, reads});
}

if (bad) {
  console.error(`\n${bad} check(s) failed`);
  process.exit(1);
}
console.log('\ntheme behaviour ok');
