// Run the REAL fleet.html chip renderers and check what colour they claim.
//
// CashPilot-1m8: a worker whose host is powered off still rendered a row of
// success-green container chips, coloured from the status frozen into its last
// heartbeat. The only counter-signal was a grey dot elsewhere on the card, and
// green is the louder signal — the user reads "honeygain, traffmonetizer" as
// running on a machine CashPilot has not heard from in hours.
//
// pytest cannot see this. The renderers live inside a <script> block in a Jinja
// template, and a text assertion on the template would only prove the source
// contains a variable name, not what colour a given worker produces. So the
// functions are extracted and run for real, on both an online and an offline
// worker, and the OUTPUT is inspected.
//
// No browser needed: the running-costs check supplies the small DOM it uses.
//   node scripts/fleet_staleness_check.mjs
// Exits non-zero on any mismatch.
import {readFileSync} from 'node:fs';
import './i18n_stub.mjs';

const html = readFileSync('app/templates/fleet.html', 'utf8');

function extract(name) {
  const start = html.indexOf(`function ${name}(`);
  if (start < 0) throw new Error(`fleet.html no longer defines ${name}() — this check is stale`);
  // Walk braces from the first { after the signature to find the real end.
  let i = html.indexOf('{', start), depth = 0;
  for (let j = i; j < html.length; j++) {
    if (html[j] === '{') depth++;
    else if (html[j] === '}' && --depth === 0) return html.slice(start, j + 1);
  }
  throw new Error(`unbalanced braces reading ${name}()`);
}

const esc = s => String(s).replace(/[&<>"']/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'}[c]));
const fmtBytes = b => `${b}B`;
// The REAL fmtTimestamp from app.js, not a stub. fleet.html reaches it through
// the CP namespace, and a stub here would let the formatter break while this
// harness stayed green — which is the whole failure mode these scripts exist to
// catch (CashPilot-2dh).
const appSrc = readFileSync('app/static/js/app.js', 'utf8');
const fnStart = appSrc.indexOf('function fmtTimestamp(');
if (fnStart < 0) throw new Error('fmtTimestamp is gone from app/static/js/app.js');
const fnRest = appSrc.slice(fnStart);
const fmtTimestamp = new Function(
  `${fnRest.slice(0, fnRest.indexOf('\n  }\n') + 4)}; return fmtTimestamp;`,
)();
const CP = {fmtTimestamp};

const source = [extract('staleNote'), extract('renderContainers'), extract('renderApps'), extract('countWorkerNames')].join('\n');
const build = new Function('esc', 'fmtBytes', 'CP', `${source}; return {renderContainers, renderApps, staleNote, countWorkerNames};`);
const {renderContainers, renderApps, staleNote, countWorkerNames} = build(esc, fmtBytes, CP);

const WORKER = {
  name: 'alpha',
  last_heartbeat: '2026-08-04 09:12',
  containers: [{slug: 'honeygain', status: 'running'}, {slug: 'traffmonetizer', status: 'running'}],
};
const APPS = [{slug: 'honeygain', running: true, net_tx_24h: 10, net_rx_24h: 20}];

const failures = [];
// Counted, not asserted. The summary line used to interpolate a hardcoded
// `${20}`, so it reported twenty assertions whether twenty ran or two did --
// a number that looked measured and was not, in a script whose whole job is
// catching exactly that.
let checksRun = 0;
const check = (name, ok, detail) => { checksRun++; if (!ok) failures.push(`${name}: ${detail}`); };

// 0. CashPilot-2dh. The DB stores UTC with no zone designator; rendering it raw
//    made a worker that heartbeated minutes ago look hours stale, right beside
//    "This host is not reachable" and one click from Remove.
const utc = '2026-08-05 04:00:00';
const shown = CP.fmtTimestamp(utc);
check('a UTC stamp is not shown verbatim', shown.text !== utc,
  `rendered "${shown.text}" unchanged, so the viewer reads UTC as local time`);
check('the original UTC is still recoverable', shown.title.includes('UTC'),
  `title was "${shown.title}"`);
check('it is parsed as UTC, not as local time',
  new Date(`${utc.replace(' ', 'T')}Z`).toLocaleString() === shown.text,
  `got "${shown.text}"`);
check('a missing stamp says never', CP.fmtTimestamp(null).text === 'never',
  JSON.stringify(CP.fmtTimestamp(null)));
check('an unreadable stamp is not invented', CP.fmtTimestamp('nonsense').text === 'nonsense',
  JSON.stringify(CP.fmtTimestamp('nonsense')));
check('the stale note uses the formatter', !staleNote(utc).includes(utc),
  staleNote(utc));

// 1. The defect itself. An unreachable host must not paint anything success-green.
const offline = renderContainers(WORKER, false);
check('offline containers are not green', !offline.includes('ctr-ok'),
  'a powered-off host still reports its containers as running');

// 2. The control. Without this, the check above passes if the chips never go
//    green at all — which would be a different bug, not a fix.
const online = renderContainers(WORKER, true);
check('online containers stay green', online.includes('ctr-ok'),
  'a reachable host stopped reporting running containers');

// 3. The state is still shown — it is useful, it just is not a measurement.
check('offline still lists the containers', offline.includes('honeygain'),
  'the container list vanished instead of being marked stale');
check('offline says so in words', offline.includes('Last known state'),
  'nothing on the card says the state is not current');
// The intent is unchanged -- the card must say WHEN this was last true -- but
// the representation is now the viewer's local time rather than raw UTC
// (CashPilot-2dh), so the assertion tracks the formatter instead of a literal.
check('offline names when it was last seen',
  offline.includes(CP.fmtTimestamp(WORKER.last_heartbeat).text),
  'the chip tooltip does not say when this was last true');
check('and it is no longer the raw UTC string', !offline.includes('2026-08-04 09:12'),
  'the raw stored value is still being shown to the viewer');

// 4. A stopped container on a LIVE host must still read as stopped, not stale.
const stoppedLive = renderContainers({...WORKER, containers: [{slug: 'grass', status: 'exited'}]}, true);
check('a stopped container on a live host is not green', !stoppedLive.includes('ctr-ok'),
  'an exited container rendered as running');
check('a live host carries no staleness note', !stoppedLive.includes('Last known state'),
  'a reachable host is being described as unreachable');

// 5. Android apps take the same rule — the bead named only containers, but the
//    same frozen-heartbeat colour was applied one function above.
const appsOffline = renderApps(APPS, false, '2026-08-04 09:12');
const appsOnline = renderApps(APPS, true, '2026-08-04 09:12');
check('offline apps are not green', !appsOffline.includes('ctr-ok'),
  'an unreachable phone still reports its apps as running');
check('online apps stay green', appsOnline.includes('ctr-ok'),
  'a reachable phone stopped reporting running apps');
check('app traffic tooltip survives', appsOnline.includes('24h:'),
  'the traffic tooltip was lost while adding the staleness one');
check('offline apps keep both tooltips', appsOffline.includes('Last reported') && appsOffline.includes('24h:'),
  'the staleness note replaced the traffic figures instead of joining them');

// 6. Duplicate display names, including names that collide with Object's own
//    keys. A worker name is user-controlled (CASHPILOT_WORKER_NAME), and on a
//    plain {} a name of "__proto__" or "toString" makes the count unusable —
//    so two such workers are never flagged, which is the one case the feature
//    exists for. This cannot be seen from the source; it has to be run.
const named = names => names.map(n => ({name: n}));
const ordinary = countWorkerNames(named(['charlie', 'charlie', 'alpha']));
check('an ordinary duplicate is counted', ordinary['charlie'] === 2,
  `expected 2, got ${JSON.stringify(ordinary['charlie'])}`);
check('a unique name is counted once', ordinary['alpha'] === 1,
  `expected 1, got ${JSON.stringify(ordinary['alpha'])}`);

for (const hostile of ['__proto__', 'toString', 'constructor', 'valueOf', 'hasOwnProperty']) {
  const counts = countWorkerNames(named([hostile, hostile]));
  check(`duplicate "${hostile}" is flagged`, counts[hostile] === 2,
    `count was ${JSON.stringify(counts[hostile])} — a plain {} makes this unusable`);
}
check('a single hostile name is not flagged', countWorkerNames(named(['__proto__']))['__proto__'] === 1,
  'a lone worker was reported as a duplicate');
check('no workers is not a crash', Object.keys(countWorkerNames([])).length === 0, 'empty input misbehaved');
check('undefined is not a crash', Object.keys(countWorkerNames(undefined)).length === 0, 'undefined misbehaved');

const economicsSource = html.slice(
  html.indexOf('  // Running costs: per machine,'),
  html.indexOf('  // How many workers share each display name.'),
);
const saveSource = html.slice(
  html.indexOf("  document.getElementById('fleet-economics-body').addEventListener('submit'"),
  html.indexOf("  document.getElementById('fleet-workers').addEventListener('click'"),
);
const buildEconomics = new Function(
  'document', 'CP', 'brk', '_isOwner',
  economicsSource + saveSource + '\nreturn loadFleetEconomics;',
);

function deviceFixture() {
  let stored = '10', markup = '', editor, submit, pendingNet, pendingEconomics;
  const card = {style: {}};
  const body = {
    querySelectorAll: selector => selector === '.power-device-watts' && editor ? [editor] : [],
    addEventListener: (type, handler) => { if (type === 'submit') submit = handler; },
    set innerHTML(value) {
      markup = value;
      const raw = value.match(/data-slug="ocean" value="([^"]*)"/)?.[1];
      const button = {disabled: false};
      const form = {
        querySelector: selector => selector === 'button' ? button : editor,
        matches: () => false,
        closest: () => form,
      };
      editor = {value: raw, defaultValue: raw, dataset: {slug: 'ocean'}, form};
    },
  };
  const document = {getElementById(id) {
    return {'fleet-economics-card': card, 'fleet-economics-body': body}[id];
  }};
  const api = async (path, options) => {
    if (path === '/api/config') {
      stored = options.body.data.power_device_ocean_watts;
      return {};
    }
    if (path === '/api/fleet/economics') {
      const pending = pendingEconomics;
      pendingEconomics = null;
      if (pending) return pending;
      return {
        machines: [{kind: 'device', slug: 'ocean', machine: 'OCEAN', watts: stored, gross_basis: 'accrued'}],
        lan_miners: [{watts: 2.65}],
      };
    }
    const pending = pendingNet;
    pendingNet = null;
    return pending ?? {services: []};
  };
  const refresh = buildEconomics(document, {api, formatCurrency: String, toast() {}}, String, true);
  return {
    refresh, editor: () => editor, markup: () => markup, setStored: value => { stored = value; },
    display: () => card.style.display,
    stored: () => stored,
    submit: () => submit({target: editor.form, preventDefault() {}}),
    holdNextNet(promise) { pendingNet = promise; },
    holdNextEconomics(promise) { pendingEconomics = promise; },
  };
}

for (const draft of ['25', '']) {
  const fixture = deviceFixture();
  await fixture.refresh();
  check('Fleet renders stored watts', fixture.editor().value === '10', fixture.markup());
  fixture.editor().value = draft;
  await fixture.refresh();
  check('a Fleet refresh preserves the device draft ' + JSON.stringify(draft),
    fixture.editor().value === draft, 'fresh markup replaced the draft');
  await fixture.submit();
  check('Save posts the device draft ' + JSON.stringify(draft),
    fixture.stored() === draft, 'Save posted ' + fixture.stored());
}

const racing = deviceFixture();
let finishOlder;
racing.holdNextNet(new Promise(resolve => { finishOlder = resolve; }));
const older = racing.refresh();
racing.setStored('25');
await racing.refresh();
check('a newer refresh shows the saved watts', racing.editor().value === '25', racing.markup());
finishOlder({services: []});
await older;
check('an older response cannot restore stale watts', racing.editor().value === '25', racing.markup());
check('the gross tooltip describes period accruals', racing.markup().includes('Accrued at the pool during this period'),
  'the tooltip asserts that past accruals still await payout');
check('miner watts suggest a starting point without filling the wall draw',
  racing.markup().includes('Use the miner readings above as a starting point') && racing.editor().value === '25',
  racing.markup());

const costs = deviceFixture();
await costs.refresh();
let rejectOld;
costs.holdNextEconomics(new Promise((_, reject) => { rejectOld = reject; }));
const oldCosts = costs.refresh();
await costs.refresh();
rejectOld(new Error('old costs request failed'));
await oldCosts;
check('a failed older request leaves newer running costs visible', costs.display() === '', costs.display());

let rejectEdit;
costs.holdNextEconomics(new Promise((_, reject) => { rejectEdit = reject; }));
const costsDuringEdit = costs.refresh();
costs.editor().value = '25';
rejectEdit(new Error('costs request failed during an edit'));
await costsDuringEdit;
check('a failed request leaves an active running-cost edit visible',
  costs.display() === '' && costs.editor().value === '25', costs.display());

costs.editor().value = costs.editor().defaultValue;
let rejectLatest;
costs.holdNextEconomics(new Promise((_, reject) => { rejectLatest = reject; }));
const latestCosts = costs.refresh();
rejectLatest(new Error('latest costs request failed'));
await latestCosts;
check('the latest failed request drops stale running costs but keeps the tariff controls',
  costs.display() === '' && costs.markup().includes(t('fleet.costs.load_failed'))
    && !costs.markup().includes('data-slug="ocean"'),
  costs.display() + ' ' + costs.markup());
await costs.refresh();
check('a successful retry shows running costs again', costs.display() === '', costs.display());

const renderMiners = new Function('esc', 'brk', extract('renderMiners') + '; return renderMiners;')(esc, esc);
const miner = {
  target: 'axeos://10.0.0.4', protocol: 'axeos', ok: true, read_at: new Date().toISOString(),
  hashrate_ghs: 1000, watts: 10, best_diff: 483000, model: '<img src=x>', pool_user: '<payout>',
};
const onlineBox = {status: 'online'};
const renderMiner = (device, worker = onlineBox) => renderMiners(worker, {devices: [device], errors: []});
const readings = renderMiner(miner);
check('current miner shows rates, power and difficulty', ['cell-ok', '1 TH/s', '10 J/TH', '483k'].every(text => readings.includes(text)), readings);
check('miner model and user are escaped', readings.includes('&lt;img src=x&gt;') && readings.includes('&lt;payout&gt;'), readings);
const old = renderMiner({...miner, read_at: new Date(Date.now() - 240000).toISOString()});
const offlineMiner = renderMiner(miner, {status: 'offline'});
check('stale and offline miners show the last read in grey', [old, offlineMiner].every(row => row.includes('cell-unknown') && row.includes('Last read')), old + offlineMiner);
const ahead = renderMiner({...miner, read_at: new Date(Date.now() + 1800000).toISOString()});
check('a future miner timestamp is grey with a clock hint', ahead.includes('cell-unknown') && ahead.includes('Reading time is ahead'), ahead);
const missed = renderMiner({...miner, ok: false, error: 'timed out'});
check('a failed reading has no figures', missed.includes('timed out') && !missed.includes('TH/s') && !missed.includes(' J/TH'), missed);
check('a worker with no configuration has no miner panel', renderMiners(onlineBox, undefined) === '', 'unexpected miner panel');

// Heat credit. The form must never prefill months, must refuse a source with
// none, must post the four keys under the row's own prefix, and a touched form
// must survive the Fleet refresh.
function heatFixture({owner = true, row = {}, net = {services: []}, econ = {}} = {}) {
  const posts = [], toasts = [], handlers = {};
  let markup = '', renders = 0, form = null;
  let pendingSave, pendingEconomics;
  const card = {style: {}};
  const quality = {textContent: ''};
  const build = value => {
    const block = value.match(/<form class="heat-form"[\s\S]*?<\/form>/)?.[0];
    if (!block) return null;
    const attr = re => block.match(re)?.[1];
    const months = [...block.matchAll(/class="heat-month" value="(\d+)"( checked)?/g)]
      .map(([, value, checked]) => ({value, checked: Boolean(checked)}));
    const fields = {
      '.heat-source': {value: attr(/<option value="(\w+)" selected>/) ?? 'none', classList: {contains: c => c === 'heat-source'}},
      '.heat-cop': {value: attr(/heat-cop" value="([^"]*)"/) ?? ''},
      '.heat-price': {value: attr(/heat-price" value="([^"]*)"/) ?? ''},
      '.heat-cop-field': {hidden: /class="heat-cop-field" hidden/.test(block)},
      '.heat-price-field': {hidden: /class="heat-price-field" hidden/.test(block)},
      button: {disabled: false},
    };
    const f = {
      dataset: {prefix: attr(/data-prefix="([^"]*)"/)},
      months,
      fields,
      querySelector: selector => fields[selector],
      querySelectorAll: selector => selector === '.heat-month' ? months : [],
      matches: () => false,
      closest: selector => selector === '.heat-form' ? f : null,
    };
    for (const field of Object.values(fields)) field.closest = selector => selector === '.heat-form' ? f : null;
    return f;
  };
  const body = {
    querySelectorAll: selector => selector === '.heat-form' && form ? [form] : [],
    addEventListener: (type, handler) => { handlers[type] = handler; },
    set innerHTML(value) { markup = value; renders++; form = build(value); },
  };
  const document = {getElementById: id => ({'fleet-economics-card': card, 'fleet-economics-body': body,
    'fleet-economics-quality': quality}[id])};
  const api = async (path, options) => {
    if (path === '/api/config') {
      posts.push(options.body.data);
      return pendingSave ?? {};
    }
    if (path === '/api/fleet/economics') {
      const pending = pendingEconomics;
      pendingEconomics = null;
      if (pending) return pending;
      return {...econ, tariff_currency: 'EUR', tariff_price_per_kwh: 0.25, machines: [{
        kind: 'machine', machine: 'Rig', summary: 'Rig earns.', monthly_gross: 1, monthly_cost: 2,
        monthly_net: 0.5, heat_credit: 1.5, heat: {source: 'heat_pump', months: [11, 12], cop: 3},
        heat_prefix: 'worker_rig', heat_settings: {heat: 'heat_pump', heat_cop: '3', heat_price: '', heat_months: '11,12'},
        break_even_tariff: {price_per_kwh: 0.069, currency: 'EUR'},
        break_even_tariff_heating: {price_per_kwh: 0.104, currency: 'EUR'},
        heat_covers_all_in_season: false,
        ...row,
      }]};
    }
    return net;
  };
  const toast = (message, kind) => toasts.push([message, kind]);
  const refresh = buildEconomics(document, {api, formatCurrency: v => `$${v}`, toast}, String, owner);
  return {
    refresh, posts, toasts, markup: () => markup, renders: () => renders, form: () => form, quality: () => quality.textContent,
    submit: () => handlers.submit({target: form, preventDefault() {}}),
    change: target => handlers.change({target}),
    display: () => card.style.display,
    holdSave(promise) { pendingSave = promise; },
    holdNextEconomics(promise) { pendingEconomics = promise; },
  };
}

const heat = heatFixture();
await heat.refresh();
check('the heat credit is its own line under the net',
  /<span class="net-sub econ-heat-credit"[^>]*>incl\. heat \+\$1\.5</.test(heat.markup()), heat.markup());
check('the heat credit has its own line',
  heat.markup().includes('Heat credit $1.5 a month: its heat replaces a heat pump in Nov, Dec'), heat.markup());
check('the heating-months break-even is shown',
  heat.markup().includes('in your heating months below <strong>0.104 EUR/kWh</strong>'), heat.markup());
check('the saved months come back ticked',
  heat.form().months.filter(m => m.checked).map(m => m.value).join(',') === '11,12', JSON.stringify(heat.form().months));
check('only the COP field shows for a heat pump', !heat.form().fields['.heat-cop-field'].hidden
  && heat.form().fields['.heat-price-field'].hidden, 'wrong field visibility');
heat.form().fields['.heat-source'].value = 'fuel';
heat.change(heat.form().fields['.heat-source']);
check('switching to fuel shows the fuel price field', heat.form().fields['.heat-cop-field'].hidden
  && !heat.form().fields['.heat-price-field'].hidden, 'wrong field visibility');
const rendersBefore = heat.renders();
await heat.refresh();
check('a Fleet refresh keeps a touched heat form', heat.renders() === rendersBefore, 'the draft was re-rendered away');
heat.form().fields['.heat-source'].value = 'heat_pump';
await heat.refresh();
check('an undone heat edit no longer holds the refresh', heat.renders() === rendersBefore + 1,
  'a form back at its saved state still blocked the refresh');
heat.form().fields['.heat-source'].value = 'fuel';
await heat.refresh();
heat.form().fields['.heat-source'].value = 'resistive';
heat.form().months.forEach(m => { m.checked = false; });
await heat.submit();
check('a source with no months is refused', heat.posts.length === 0
  && heat.toasts.some(([message]) => message === 'Pick the months you heat'), JSON.stringify([heat.posts, heat.toasts]));
heat.form().months.find(m => m.value === '6').checked = true;
heat.form().months.find(m => m.value === '7').checked = true;
await heat.submit();
check('Save posts the heat keys under the row prefix', JSON.stringify(heat.posts.at(-1)) === JSON.stringify({
  worker_rig_heat: 'resistive', worker_rig_heat_cop: '3', worker_rig_heat_price: '', worker_rig_heat_months: '6,7',
}), JSON.stringify(heat.posts));
check('a saved heat form re-renders', heat.renders() > rendersBefore + 1, 'the refresh after Save was held');

const savedHeat = heatFixture();
await savedHeat.refresh();
savedHeat.form().fields['.heat-cop'].value = '4';
savedHeat.holdNextEconomics(Promise.reject(new Error('refresh after heat save failed')));
await savedHeat.submit();
await savedHeat.refresh();
check('a saved heat form allows running costs to recover after a failed refresh',
  savedHeat.display() === '', 'the old baseline still blocks the refresh');

const heatDraft = heatFixture();
await heatDraft.refresh();
const cop = heatDraft.form().fields['.heat-cop'];
cop.value = '4';
let finishHeatSave;
heatDraft.holdSave(new Promise(resolve => { finishHeatSave = resolve; }));
const heatSave = heatDraft.submit();
cop.value = '5';
finishHeatSave({});
await heatSave;
check('a draft typed during a heat save stays visible',
  heatDraft.display() === '' && heatDraft.form().fields['.heat-cop'].value === '5',
  'the save refresh replaced the unsaved COP');
check('the heat baseline records the submitted COP',
  heatDraft.form().dataset.initial === 'heat_pump|4||11,12', heatDraft.form().dataset.initial);

let failHeatRefresh;
cop.value = '4';
heatDraft.holdNextEconomics(new Promise((_, reject) => { failHeatRefresh = reject; }));
const refreshingHeat = heatDraft.refresh();
cop.value = '5';
failHeatRefresh(new Error('refresh failed after a new heat draft'));
await refreshingHeat;
check('a failed refresh leaves a new heat draft visible',
  heatDraft.display() === '' && heatDraft.form().fields['.heat-cop'].value === '5',
  'the failed refresh hid the unsaved COP');

const staleHeat = heatFixture();
await staleHeat.refresh();
const staleCop = staleHeat.form().fields['.heat-cop'];
let finishStaleRefresh;
staleHeat.holdNextEconomics(new Promise(resolve => { finishStaleRefresh = resolve; }));
const staleRefresh = staleHeat.refresh();
staleCop.value = '4';
let finishStaleSave;
staleHeat.holdSave(new Promise(resolve => { finishStaleSave = resolve; }));
const staleSave = staleHeat.submit();
staleCop.value = '5';
finishStaleSave({});
await staleSave;
staleCop.value = '4';
finishStaleRefresh({machines: [{
  kind: 'machine', machine: 'Rig', heat_prefix: 'worker_rig',
  heat_settings: {heat: 'heat_pump', heat_cop: '3', heat_months: '11,12'},
}]});
await staleRefresh;
check('a refresh requested before a heat save cannot restore the old COP',
  staleHeat.form().fields['.heat-cop'].value === '4',
  'the old request reset the saved COP');

const fresh = heatFixture({row: {heat: null, heat_credit: undefined,
  heat_settings: {heat: '', heat_cop: '', heat_price: '', heat_months: ''}, break_even_tariff_heating: null}});
await fresh.refresh();
check('months are never prefilled', fresh.form().months.length === 12 && fresh.form().months.every(m => !m.checked),
  JSON.stringify(fresh.form().months));
check('no heat setting, no heat term', !fresh.markup().includes('econ-heat-credit') && !fresh.markup().includes('Heat credit'),
  fresh.markup());
const resistive = heatFixture({row: {heat: {source: 'resistive', months: [1]}, heat_covers_all_in_season: true,
  break_even_tariff_heating: null}});
await resistive.refresh();
check('resistive heat says it covers the electricity in season',
  resistive.markup().includes('in your heating months its heat covers its whole electricity cost'), resistive.markup());
const unknownCost = heatFixture({row: {monthly_cost: null, monthly_net: null, heat_credit: null}});
await unknownCost.refresh();
check('no cost, no heat credit shown', !unknownCost.markup().includes('econ-heat-credit')
  && !unknownCost.markup().includes('Heat credit'), unknownCost.markup());
const fixedPrice = heatFixture({row: {verdict: 'not_metered', monthly_cost: null, monthly_net: null, heat_credit: 0}});
await fixedPrice.refresh();
check('a fixed-price box offers no heat form', !fixedPrice.markup().includes('heat-form'), fixedPrice.markup());
const withService = heatFixture({net: {services: [{platform: 'xmrig', cost_attributable: true, cost: 2, gross: 1, net: -1}]}});
await withService.refresh();
check('per-service figures say they leave out the heat credit',
  withService.markup().includes('Per-service figures leave out the heat credit'), withService.markup());
const noHeatService = heatFixture({row: {heat: null, heat_credit: undefined},
  net: {services: [{platform: 'xmrig', cost_attributable: true, cost: 2, gross: 1, net: -1}]}});
await noHeatService.refresh();
check('no heat credit, no per-service heat note',
  !noHeatService.markup().includes('leave out the heat credit'), noHeatService.markup());
const heatViewer = heatFixture({owner: false});
await heatViewer.refresh();
check('viewers get no heat form', !heatViewer.markup().includes('heat-form'), heatViewer.markup());

// Expected earnings: an estimate next to what the pool credited, never money owed.
const poolRow = {kind: 'device', slug: 'ocean', machine: 'OCEAN', gross_basis: 'accrued', heat: null, heat_credit: undefined,
  monthly_gross: 0.85, break_even_tariff: null, break_even_tariff_heating: null};
const expected = heatFixture({row: {...poolRow, expected: {estimate: true, state: 'known', currency: 'BTC',
  hashrate_hs: 1.2e12, monthly_coin: 0.0000169, monthly_usd: 0.99, source: 'mempool<b>.space',
  credited_days: 30, credited_days_coin: 0.0000169, credited_days_usd: 0.99}}});
await expected.refresh();
check('the expected line shows the hashrate, the coin amount and its USD value',
  expected.markup().includes('Expected at the hashrate the pool last reported (1.20 TH/s): <strong>0.00001690 BTC</strong> (about $0.99) in 30 days'),
  expected.markup());
check('the expected line says it is an estimate, not money owed',
  expected.markup().includes('This is an estimate, not money owed.'), expected.markup());
check('the expected line sits next to what the pool credited',
  expected.markup().includes('The pool credited $0.85 in the last 30 days, against about $0.99 expected.'), expected.markup());
const short = heatFixture({row: {...poolRow, monthly_gross: 0.1, expected: {estimate: true, state: 'known', currency: 'BTC',
  hashrate_hs: 1.2e12, monthly_coin: 0.0000169, monthly_usd: 0.99, source: 'mempool.space',
  credited_days: 3, credited_days_coin: 0.0000017, credited_days_usd: 0.099}}});
await short.refresh();
check('a few days of credit are compared with the estimate for the same days',
  short.markup().includes('CashPilot Club has readings for 3 days: the pool credited $0.1, against about $0.099 expected for those days.')
  && !short.markup().includes('in the last 30 days'), short.markup());
const unpricedShort = heatFixture({row: {...poolRow, monthly_gross: 0.1, expected: {estimate: true, state: 'known',
  currency: 'BTC', hashrate_hs: 1.2e12, monthly_coin: 0.0000169, monthly_usd: null, source: 'mempool.space',
  credited_days: 1, credited_days_coin: 0.00000056, credited_days_usd: null}}});
await unpricedShort.refresh();
check('without a BTC price the same-days estimate stays in BTC',
  unpricedShort.markup().includes('readings for 1 day: the pool credited $0.1, against about 0.00000056 BTC expected'),
  unpricedShort.markup());
check('the estimate source is escaped', expected.markup().includes('mempool&lt;b&gt;.space')
  && !expected.markup().includes('mempool<b>'), expected.markup());
const unread = heatFixture({row: {...poolRow, monthly_gross: null, expected: {estimate: true, state: 'known',
  currency: 'BTC', hashrate_hs: 5e14, monthly_coin: 0.007, monthly_usd: null, source: 'mempool.space'}}});
await unread.refresh();
check('no credit read yet is said, never shown as zero',
  unread.markup().includes('CashPilot Club has not read what the pool credited yet.') && unread.markup().includes('(500.00 TH/s)')
  && !unread.markup().includes('(about'), unread.markup());
const failed = heatFixture({row: {...poolRow, expected: {estimate: true, state: 'unreachable', currency: 'BTC',
  hashrate_hs: 1.2e12, detail: 'ReadTimeout <x> while reading the network stats.'}}});
await failed.refresh();
check('a failed network read shows no expected amount',
  failed.markup().includes('No expected figure for 1.20 TH/s: ReadTimeout &lt;x&gt;')
  && !failed.markup().includes('Expected at the hashrate'), failed.markup());
const none = heatFixture({row: {...poolRow, expected: null}});
await none.refresh();
check('no estimate, no expected line', !none.markup().includes('econ-expected'), none.markup());

// A rent row says its sentence again with the page's own money formatting, so
// a rent typed in EUR never shows as a bare USD figure.
const rentRow = {
  machine: 'vps', summary: 'vps earns about 4.00 a month (raw USD).', monthly_gross: 4, monthly_cost: 6,
  monthly_net: -2, monthly_rent: 6, billed_per_kwh: false, heat_credit: null, heat_prefix: null,
  break_even_tariff: null, break_even_tariff_heating: null,
  summary_i18n: {key: 'machine_economics.rent_losing_money', money: ['gross', 'net', 'rent'],
    params: {name: 'vps', gross: 4, rent: 6, net: 2, power: 'none', heat: 'none', dedicated: 'yes'}},
};
const rented = heatFixture({row: rentRow});
await rented.refresh();
check('a rent sentence uses the page currency', rented.markup().includes('vps earns about $4 a month against $6 of rent')
  && !rented.markup().includes('raw USD'), rented.markup());
check('a fixed-price rent row says its cost is rent only', rented.markup().includes('title="rent per month"'), rented.markup());
check('a fixed-price rent row shows no heat credit line', !rented.markup().includes('econ-heat-line')
  && !rented.markup().includes('econ-heat-credit'), rented.markup());
const unpricedRent = heatFixture({row: {...rentRow, billed_per_kwh: true, electricity_unknown: true}});
await unpricedRent.refresh();
check('a rent row with unknown electricity says so in the cost tooltip',
  unpricedRent.markup().includes('without the electricity, which CashPilot Club cannot price yet'), unpricedRent.markup());
check('a rent row with unknown electricity says its net is before electricity',
  unpricedRent.markup().includes('econ-before-power">' + t('fleet.econ.net_before_power'))
  && !rented.markup().includes('econ-before-power'), unpricedRent.markup());
// The fleet sentence says its amounts in the viewer's currency, as a rent row does.
const fleetLine = heatFixture({row: rentRow, econ: {summary: 'Across 1 machine: about 4.00 earned (raw USD).',
  summary_i18n: {key: 'machine_economics.fleet_total_rent', money: ['cost', 'gross', 'rent'],
    params: {n: 1, gross: 4, cost: 6, rent: 6, heat: 'none'}}}});
await fleetLine.refresh();
check('the fleet sentence uses the page currency', fleetLine.quality().includes('about $4 earned against $6 of running costs, $6 of it rent')
  && !fleetLine.quality().includes('raw USD'), fleetLine.quality());
const heatedRent = heatFixture({row: {...rentRow, summary_i18n: {...rentRow.summary_i18n, heat_assumption: true}}});
await heatedRent.refresh();
check('a heated rent row keeps the heat assumption', heatedRent.markup().includes(t('machine_economics.heat_assumption')),
  heatedRent.markup());

const fleetSource = html.slice(
  html.indexOf('  // Lazily fetch the plaintext key'),
  html.indexOf('  // Running costs: per machine,'),
);
const workerSaveSource = html.slice(
  html.indexOf("  document.getElementById('fleet-workers').addEventListener('click'"),
  html.indexOf('  window.copyWorkerEnv = '),
);
const buildWorkerPower = new Function(
  'document', 'CP', 'esc', 'brk', 'CSS', '_isOwner', '_isolation', 'loadFleetEconomics', 'loadPowerSettings',
  [fleetSource, extract('countWorkerNames'), extract('renderWorkers'), extract('renderMiners'), extract('renderLayers'), workerSaveSource, 'return loadFleet;'].join('\n'),
);

function workerPowerFixture(owner = true, {rentCurrency = null, displayCurrency = 'USD'} = {}) {
  const stored = {
    id: 1, client_id: 'rig', name: 'Rig', watts: 100, unmetered: false, rent_currency: rentCurrency,
    system_info: {miners: {devices: [miner], errors: [], read_at: miner.read_at}},
  };
  const posts = [], toasts = [];
  let fields, button, click, holdWorkers, rendered = '';
  const workers = {
    addEventListener: (_, handler) => { click = handler; },
    querySelectorAll: selector => (fields ? {
      '.power-unmetered': [fields.unmetered], '.power-watts': [fields.watts], '.power-rent': [fields.rent],
    }[selector] ?? [] : []),
    set innerHTML(markup) {
      // loadFleet catches a render that throws and shows this state instead.
      // Fail here, or a missing helper surfaces later as a save that never posted.
      if (markup.includes('Failed to load fleet data')) throw new Error('worker power fixture: ' + markup.trim());
      rendered = markup;
      const billing = markup.match(/class="power-unmetered"[^>]*>/)?.[0] ?? '';
      const checked = /\bchecked\b/.test(billing);
      const rent = markup.match(/class="power-rent[^>]*value="([^"]*)"/)?.[1] ?? '';
      const rentCurrency = markup.match(/class="power-rent[^>]*data-rent-currency="([^"]*)"/)?.[1] ?? '';
      const savedCurrency = markup.match(/class="power-rent[^>]*data-saved-currency="([^"]*)"/)?.[1] ?? '';
      fields = {
        watts: {value: String(stored.watts), defaultValue: String(stored.watts), dataset: {clientId: stored.client_id}},
        rent: {value: rent, defaultValue: rent, validity: {badInput: false},
          dataset: {clientId: stored.client_id, rentCurrency, savedCurrency}},
        dedicated: {checked: false},
        unmetered: {checked, defaultChecked: checked, dataset: {clientId: stored.client_id}},
      };
      const save = markup.match(/<button[^>]*power-save-worker[^>]*>/)?.[0];
      button = save ? {disabled: /\bdisabled\b/.test(save), dataset: {clientId: stored.client_id}} : null;
    },
  };
  const document = {
    getElementById: id => id === 'fleet-workers' ? workers : {style: {}},
    querySelector: selector => fields[selector.match(/^\.power-(\w+)/)[1]],
  };
  const api = async (path, options) => {
    if (path === '/api/fleet/summary') return {};
    if (path === '/api/workers') {
      const response = [{...stored}];
      const gate = holdWorkers;
      holdWorkers = null;
      if (gate) await gate;
      return response;
    }
    if (path !== '/api/config') throw new Error('unexpected API call ' + path);
    const data = options.body.data;
    posts.push(data);
    if ('worker_rig_unmetered' in data) stored.unmetered = data.worker_rig_unmetered === 'true';
    stored.watts = Number(data.worker_rig_watts);
    if ('worker_rig_rent' in data) stored.rent = data.worker_rig_rent;
    return {};
  };
  const toast = (message, kind) => toasts.push([message, kind]);
  const display = {code: displayCurrency};
  const refresh = buildWorkerPower(document, {...CP, api, toast, displayCurrency: () => display.code}, esc, esc,
    {escape: String}, owner, {}, () => {}, () => {});
  return {
    refresh, posts, toasts, stored, fields: () => fields, button: () => button, markup: () => rendered,
    setDisplayCurrency: code => { display.code = code; },
    save: () => click({target: {closest: selector => selector === '.power-save-worker' ? button : null}}),
    holdNextRefresh() {
      let release;
      holdWorkers = new Promise(resolve => { release = resolve; });
      return release;
    },
  };
}

const workerPower = workerPowerFixture();
await workerPower.refresh();
check('a box row shows its miners next to its billing setting',
  workerPower.markup().includes('Miners this worker reads') && workerPower.markup().includes('power-unmetered'),
  workerPower.markup());
// F98: the row's status is a word as well as a colour. The square is then
// decoration, so a screen reader hears the word once.
const statusWord = markup => markup.match(/<div class="cell-sub w-state[^"]*">([^<]*)<\/div>/)?.[1];
check('a box not reporting says so in words', statusWord(workerPower.markup()) === t('fleet.row.not_reporting'),
  workerPower.markup());
check('the status square is not read on top of the word',
  /<span class="cell cell-fail" aria-hidden="true"><\/span>/.test(workerPower.markup()), workerPower.markup());

workerPower.fields().unmetered.checked = true;
await workerPower.refresh();
check('refresh preserves an unsaved billing edit', workerPower.fields().unmetered.checked, 'the checked draft was lost');
workerPower.fields().unmetered.checked = true;
const finishStaleWorkers = workerPower.holdNextRefresh();
const staleWorkers = workerPower.refresh();
await workerPower.save();
check('Save posts a checked billing setting', workerPower.stored.unmetered, JSON.stringify(workerPower.posts));
finishStaleWorkers();
await staleWorkers;
check('a refresh started before Save cannot revert the checkbox', workerPower.fields().unmetered.checked,
  'the old unchecked response replaced the saved setting');
workerPower.fields().watts.value = '125';
await workerPower.save();
check('a wattage-only save leaves billing alone', workerPower.stored.unmetered && workerPower.stored.watts === 125
  && !('worker_rig_unmetered' in workerPower.posts.at(-1)), JSON.stringify(workerPower.posts));
await workerPower.refresh();
workerPower.fields().unmetered.checked = false;
await workerPower.save();
check('clearing and saving the checkbox posts false', !workerPower.stored.unmetered
  && workerPower.posts.at(-1).worker_rig_unmetered === 'false', JSON.stringify(workerPower.posts));

// Rent: a refresh keeps what the user types, a watts-only save from a stale
// tab leaves a rent that another tab saved, and clearing the field posts "".
await workerPower.refresh();
workerPower.fields().rent.value = '30';
workerPower.fields().watts.value = '140';
await workerPower.refresh();
check('refresh preserves an unsaved rent and wattage', workerPower.fields().rent.value === '30'
  && workerPower.fields().watts.value === '140', JSON.stringify(workerPower.fields()));
workerPower.fields().rent.value = '';
workerPower.fields().watts.value = String(workerPower.stored.watts);
await workerPower.refresh();
workerPower.stored.rent = '50';
workerPower.fields().watts.value = '130';
await workerPower.save();
check('a watts-only save from a stale tab leaves the stored rent', workerPower.stored.rent === '50'
  && !('worker_rig_rent' in workerPower.posts.at(-1)), JSON.stringify(workerPower.posts.at(-1)));
await workerPower.refresh();
check('the stored rent loads into the row', workerPower.fields().rent.defaultValue === '50', JSON.stringify(workerPower.fields().rent));
workerPower.fields().rent.value = '';
await workerPower.save();
check('clearing the rent and saving posts an empty rent', workerPower.posts.at(-1).worker_rig_rent === ''
  && workerPower.stored.rent === '', JSON.stringify(workerPower.posts.at(-1)));

// A VPS owner with no tariff: the field shows the display currency, and the
// first rent saved stores it, so the rent is never read as EUR by default.
const vpsOwner = workerPowerFixture(true, {displayCurrency: 'GBP'});
await vpsOwner.refresh();
check('with no tariff currency the rent shows the display currency', vpsOwner.markup().includes('GBP a month'),
  vpsOwner.markup());
vpsOwner.fields().rent.value = '7';
await vpsOwner.save();
check('a rent saves with the currency it was shown in', vpsOwner.posts.at(-1).worker_rig_rent === '7'
  && vpsOwner.posts.at(-1).worker_rig_rent_currency === 'GBP' && !('power_currency' in vpsOwner.posts.at(-1)),
  JSON.stringify(vpsOwner.posts.at(-1)));
// A draft keeps the currency it was typed under when a rebuild would show another.
const drafting = workerPowerFixture(true, {displayCurrency: 'GBP'});
await drafting.refresh();
drafting.fields().rent.value = '9';
drafting.setDisplayCurrency('USD');
await drafting.refresh();
check('a rent draft keeps its currency across a rebuild', drafting.fields().rent.value === '9'
  && drafting.fields().rent.dataset.rentCurrency === 'GBP', JSON.stringify(drafting.fields().rent));
await drafting.save();
check('a rent draft saves in the currency it was typed in', drafting.posts.at(-1).worker_rig_rent_currency === 'GBP',
  JSON.stringify(drafting.posts.at(-1)));
// The same amount saved by another tab in another currency: the draft's currency still saves.
const sameAmount = workerPowerFixture(true, {displayCurrency: 'GBP'});
await sameAmount.refresh();
sameAmount.fields().rent.value = '9';
sameAmount.stored.rent = '9';
sameAmount.stored.rent_currency = 'EUR';
for (let refresh = 0; refresh < 2; refresh++) await sameAmount.refresh();
check('a currency-only rent draft survives repeated refreshes', sameAmount.fields().rent.dataset.rentCurrency === 'GBP',
  JSON.stringify(sameAmount.fields().rent));
await sameAmount.save();
check('a draft that differs only in currency still saves it', sameAmount.posts.at(-1).worker_rig_rent === '9'
  && sameAmount.posts.at(-1).worker_rig_rent_currency === 'GBP', JSON.stringify(sameAmount.posts.at(-1)));
const tariffOwner = workerPowerFixture(true, {rentCurrency: 'EUR', displayCurrency: 'GBP'});
await tariffOwner.refresh();
check('a set tariff currency labels the rent', tariffOwner.markup().includes('EUR a month')
  && !tariffOwner.markup().includes('GBP a month'), tariffOwner.markup());
tariffOwner.fields().rent.value = '7';
await tariffOwner.save();
check('a rent save sends the currency its label showed and never the tariff currency',
  !('power_currency' in tariffOwner.posts.at(-1)) && tariffOwner.posts.at(-1).worker_rig_rent_currency === 'EUR',
  JSON.stringify(tariffOwner.posts.at(-1)));
// A number field reads "12,5" as "", which would post an empty rent and wipe the stored one.
await tariffOwner.refresh();
tariffOwner.stored.rent = '50';
await tariffOwner.refresh();
const postsBefore = tariffOwner.posts.length;
tariffOwner.fields().rent.value = '';
tariffOwner.fields().rent.validity.badInput = true;
await tariffOwner.save();
check('a comma decimal in the rent is refused, not posted as empty', tariffOwner.posts.length === postsBefore
  && tariffOwner.toasts.some(([message]) => message === t('fleet.row.bad_rent')),
  JSON.stringify({posts: tariffOwner.posts.slice(postsBefore), toasts: tariffOwner.toasts}));
// A refresh while the field holds "12,5" must not keep that as an empty draft.
await tariffOwner.refresh();
check('a malformed rent is not kept as an empty draft', tariffOwner.fields().rent.value === '50',
  JSON.stringify(tariffOwner.fields().rent));
await tariffOwner.save();
check('a save after that refresh leaves the stored rent', !('worker_rig_rent' in tariffOwner.posts.at(-1))
  && tariffOwner.stored.rent === '50', JSON.stringify(tariffOwner.posts.at(-1)));

// Exercise the real tariff handlers and their shared Fleet reload path.
const powerSettingsSource = html.slice(
  html.indexOf('  // The tariff the running-costs card needs'),
  html.indexOf("  document.getElementById('power-save').addEventListener"),
);
function powerSettingsFixture(config = {}, {savedResponse = false} = {}) {
  const posts = [], toasts = [];
  const counts = {economics: 0, boxes: 0, config: 0};
  const fields = {
    'power-price': {value: '', dataset: {}, validity: {badInput: false}},
    'power-currency': {value: '', dataset: {}},
  };
  const currentPrice = () => config.power_price_per_kwh || config.electricity_price_per_kwh || '';
  let pendingRequest;
  const CPstub = {
    api: async (path, options) => {
      if (path !== '/api/config') return {};
      if (pendingRequest) {
        const pause = pendingRequest;
        pendingRequest = null;
        pause.started();
        await pause.resume;
      }
      if (!options) {
        counts.config++;
        return {...config};
      }
      const {data, expected_tariff: expected} = options.body;
      posts.push(data);
      const price = currentPrice();
      const currency = config.power_currency || '';
      if (!savedResponse && expected && (expected.price !== price || expected.currency !== currency)) {
        return {status: 'conflict', saved: false, power_price_per_kwh: price, power_currency: currency};
      }
      Object.assign(config, data);
      const cleared = price && data.power_price_per_kwh === '' && data.electricity_price_per_kwh === '';
      return {status: !savedResponse && cleared ? 'cleared' : 'saved'};
    },
    toast: (message, kind) => toasts.push([message, kind]),
  };
  const {loadPowerSettings: load, savePowerSettings: save} = new Function(
    'document', 'CP', 'renderWorkers', 'loadFleetEconomics',
    [fleetSource, powerSettingsSource, 'return {loadPowerSettings, savePowerSettings};'].join('\n'),
  )({getElementById: id => fields[id] ?? {style: {}}}, CPstub,
    () => { counts.boxes++; }, () => { counts.economics++; });
  const price = fields['power-price'];
  const currency = fields['power-currency'];
  const edit = (amount, code) => {
    price.value = amount;
    currency.value = code;
  };
  const holdNextRequest = () => {
    let started, release;
    const ready = new Promise(resolve => { started = resolve; });
    const resume = new Promise(resolve => { release = resolve; });
    pendingRequest = {started, resume};
    return {ready, release};
  };
  const flush = () => new Promise(resolve => setImmediate(resolve));
  const details = () => JSON.stringify({config, posts, fields, toasts, counts});
  return {load, save, edit, price, currency, config, posts, toasts, currentPrice, counts, holdNextRequest, flush, details};
}

const currencyOnly = powerSettingsFixture();
await currencyOnly.load();
currencyOnly.edit('', 'gbp');
await currencyOnly.save();
await currencyOnly.flush();
check('a currency saves without a kWh price', currencyOnly.config.power_currency === 'GBP'
  && currencyOnly.currentPrice() === '' && currencyOnly.toasts[0]?.[0] === t('fleet.costs.currency_saved'),
  currencyOnly.details());

// N02: the euro sign is saved as EUR, the code the exchange rates know.
const euroSign = powerSettingsFixture();
await euroSign.load();
euroSign.edit('0.32', '€');
await euroSign.save();
await euroSign.flush();
check('a euro sign is saved as EUR', euroSign.config.power_currency === 'EUR' && euroSign.currentPrice() === '0.32',
  euroSign.details());

const nothing = powerSettingsFixture();
await nothing.load();
await nothing.save();
check('an empty price and currency still asks for a price',
  nothing.toasts[0]?.[0] === t('fleet.costs.enter_price') && !nothing.config.power_currency, nothing.details());

const legacy = powerSettingsFixture({power_price_per_kwh: '', electricity_price_per_kwh: '0.25', power_currency: 'GBP'});
await legacy.load();
check('a blank canonical tariff shows the active legacy price',
  legacy.price.value === '0.25' && legacy.currency.value === 'GBP', legacy.details());

const staleTariff = powerSettingsFixture({power_currency: 'GBP'});
await staleTariff.load();
staleTariff.config.power_price_per_kwh = '0.25';
await staleTariff.save();
await staleTariff.flush();
check('a stale tab with unchanged currency leaves the price saved by another tab',
  staleTariff.currentPrice() === '0.25' && staleTariff.price.value === '0.25' && staleTariff.currency.value === 'GBP'
  && staleTariff.toasts[0]?.[0] === t('fleet.costs.already_saved'), staleTariff.details());

const staleBlank = powerSettingsFixture();
await staleBlank.load();
Object.assign(staleBlank.config, {power_price_per_kwh: '0.25', power_currency: 'EUR'});
await staleBlank.save();
await staleBlank.flush();
check('a blank stale tab shows the other tab’s price and currency',
  staleBlank.price.value === '0.25' && staleBlank.currency.value === 'EUR'
  && staleBlank.toasts[0]?.[0] === t('fleet.costs.already_saved'), staleBlank.details());
check('a tariff conflict reloads Boxes and economics once and uses the POST response for the tariff',
  staleBlank.counts.boxes === 1 && staleBlank.counts.economics === 1 && staleBlank.counts.config === 1,
  staleBlank.details());

const slowConflict = powerSettingsFixture();
await slowConflict.load();
Object.assign(slowConflict.config, {power_price_per_kwh: '0.25', power_currency: 'EUR'});
const conflictRequest = slowConflict.holdNextRequest();
const conflictSave = slowConflict.save();
await conflictRequest.ready;
slowConflict.edit('0.31', 'USD');
conflictRequest.release();
await conflictSave;
await slowConflict.flush();
check('a slow conflict leaves both fields of a newer draft in place',
  slowConflict.price.value === '0.31' && slowConflict.currency.value === 'USD'
  && slowConflict.toasts[0]?.[0] === t('fleet.costs.tariff_changed_draft'), slowConflict.details());
await slowConflict.load();
check('the normal config refresh also leaves the draft in place',
  slowConflict.price.value === '0.31' && slowConflict.currency.value === 'USD', slowConflict.details());
slowConflict.edit('', '');
await slowConflict.save();
check('a conflict response hidden by a draft does not count as a tariff the tab saw',
  slowConflict.currentPrice() === '0.25' && slowConflict.price.value === '0.25', slowConflict.details());

const slowLoad = powerSettingsFixture({power_price_per_kwh: '0.25', power_currency: 'GBP'});
await slowLoad.load();
Object.assign(slowLoad.config, {power_price_per_kwh: '0.73', power_currency: 'EUR'});
const configRequest = slowLoad.holdNextRequest();
const tariffLoad = slowLoad.load();
await configRequest.ready;
slowLoad.edit('0.31', 'USD');
configRequest.release();
await tariffLoad;
check('a config GET started before typing leaves the tariff draft and its baseline in place',
  slowLoad.price.value === '0.31' && slowLoad.currency.value === 'USD'
  && slowLoad.price.dataset.stored === '0.25' && slowLoad.currency.dataset.stored === 'GBP', slowLoad.details());

const priceOnly = powerSettingsFixture();
await priceOnly.load();
priceOnly.edit('0.2', '');
await priceOnly.save();
await priceOnly.flush();
check('a price with no currency is still read as EUR', priceOnly.config.power_currency === 'EUR'
  && priceOnly.currentPrice() === '0.2', priceOnly.details());
check('a price save reloads Boxes and economics once', priceOnly.counts.boxes === 1 && priceOnly.counts.economics === 1,
  priceOnly.details());

const emptied = powerSettingsFixture({electricity_price_per_kwh: '0.25', power_currency: 'GBP'});
await emptied.load();
emptied.edit('', 'GBP');
await emptied.save();
check('emptying a stored price clears both keys and reports an actual clear',
  emptied.config.power_price_per_kwh === '' && emptied.config.electricity_price_per_kwh === ''
  && emptied.toasts[0]?.[0] === t('fleet.costs.price_cleared'), emptied.details());

const switchedCurrency = powerSettingsFixture({power_price_per_kwh: '0.25', power_currency: 'EUR'});
await switchedCurrency.load();
switchedCurrency.edit('0.25', 'gbp');
await switchedCurrency.save();
// N01: a currency-only change keeps the saved price. It used to post both
// price keys empty and delete the price, with only a toast afterwards.
check('changing only the tariff currency keeps the price and saves the new currency',
  switchedCurrency.currentPrice() === '0.25' && switchedCurrency.config.power_currency === 'GBP'
  && switchedCurrency.price.value === '0.25' && !('electricity_price_per_kwh' in switchedCurrency.posts[0])
  && switchedCurrency.toasts[0]?.[0] === t('fleet.costs.saved'), switchedCurrency.details());

// N01-r2: tab A loaded 0.32 EUR, tab B then saved 0.49 EUR. A currency-only
// edit in tab A posted 0.32 with no expected tariff and replaced B's price.
const staleCurrency = powerSettingsFixture({power_price_per_kwh: '0.32', power_currency: 'EUR'});
await staleCurrency.load();
Object.assign(staleCurrency.config, {power_price_per_kwh: '0.49', power_currency: 'EUR'});
staleCurrency.edit('0.32', 'GBP');
await staleCurrency.save();
await staleCurrency.flush();
check('a currency-only edit in a stale tab keeps the price another tab saved',
  staleCurrency.currentPrice() === '0.49' && staleCurrency.config.power_currency === 'EUR'
  && staleCurrency.price.value === '0.49' && staleCurrency.currency.value === 'EUR'
  && staleCurrency.toasts[0]?.[0] === t('fleet.costs.already_saved'), staleCurrency.details());

const stalePrice = powerSettingsFixture({power_price_per_kwh: '0.32', power_currency: 'EUR'});
await stalePrice.load();
Object.assign(stalePrice.config, {power_price_per_kwh: '0.49', power_currency: 'EUR'});
stalePrice.edit('0.40', 'EUR');
await stalePrice.save();
await stalePrice.flush();
check('a price saved from a stale tab is checked against the tariff it loaded',
  stalePrice.currentPrice() === '0.49' && stalePrice.toasts[0]?.[0] === t('fleet.costs.already_saved'),
  stalePrice.details());

const alreadyCleared = powerSettingsFixture({power_price_per_kwh: '0.25', power_currency: 'GBP'}, {savedResponse: true});
await alreadyCleared.load();
alreadyCleared.config.power_price_per_kwh = '';
alreadyCleared.edit('', 'GBP');
await alreadyCleared.save();
check('a saved response cannot report a clear even if the tab previously saw a price',
  alreadyCleared.toasts[0]?.[0] === t('fleet.costs.currency_saved'), alreadyCleared.details());

const editedTariff = powerSettingsFixture({power_price_per_kwh: '0.25', power_currency: 'EUR'});
await editedTariff.load();
editedTariff.edit('0.30', 'gbp');
const saveRequest = editedTariff.holdNextRequest();
const tariffSave = editedTariff.save();
await saveRequest.ready;
editedTariff.edit('0.31', 'USD');
saveRequest.release();
await tariffSave;
await editedTariff.flush();
check('changing both tariff fields saves the new price and currency',
  editedTariff.currentPrice() === '0.3' && editedTariff.config.power_currency === 'GBP'
  && editedTariff.toasts[0]?.[0] === t('fleet.costs.saved'), editedTariff.details());
check('a slow successful save leaves both fields of a newer draft in place',
  editedTariff.price.value === '0.31' && editedTariff.currency.value === 'USD', editedTariff.details());

const malformed = powerSettingsFixture({power_price_per_kwh: '0.25', power_currency: 'GBP'});
await malformed.load();
malformed.edit('', 'GBP');
malformed.price.validity.badInput = true;
await malformed.save();
check('a malformed price is refused', malformed.posts.length === 0
  && malformed.toasts[0]?.[0] === t('fleet.costs.bad_price'), malformed.details());

const viewerPower = workerPowerFixture(false);
await viewerPower.refresh();
check('viewers cannot save power settings', !viewerPower.button() || viewerPower.button().disabled, 'Save is enabled');
await viewerPower.save();
check('viewer clicks cannot post settings', viewerPower.posts.length === 0, JSON.stringify(viewerPower.posts));

// The Security layers row: an offline worker's last report is stale, so its
// chips must not say "on" in green, and a choice whose redeploy failed must
// stay one click away.
const buildLayers = new Function(
  'esc', 'CP', '_layers', '_isOwner',
  ['const _layerBusy = {}; const _gvisorCheck = {}; const _layersOpen = new Set();',
    extract('layerChip'), extract('runtimeLabel'), extract('renderCheck'), extract('commandBox'), extract('renderLayers'),
    'return renderLayers;'].join('\n'),
);
const layersView = {workers: {'7': {
  gvisor: {state: 'installed', why: ''}, kvm: true, default: null, default_locks: {runc: null, gvisor: null}, can_check: false, check: null,
  earners: [{slug: 'honeygain', service: 'Honeygain', fence: true, runtime: 'runc', choice: 'gvisor', status: 'running', locked: null}],
}}, commands: {install: 'i', undo: 'u', status: 's'}};
const renderLayers = buildLayers(esc, CP, layersView, true);
const layerInfo = {docker_access: 'proxy', isolation: {mode: 'on', fence: {state: 'applied'}}};
const onlineLayers = renderLayers({id: 7}, layerInfo, true);
const offlineLayers = renderLayers({id: 7}, layerInfo, false);
check('an online worker shows the proxy and the fence on', onlineLayers.includes('flag-ok">Socket proxy: on')
  && onlineLayers.includes('flag-ok">LAN fence: on'), onlineLayers);
check('an offline worker shows its stale proxy, fence and gVisor as unknown, never ok',
  !offlineLayers.includes('flag-ok') && offlineLayers.includes('Socket proxy: unknown')
  && offlineLayers.includes('LAN fence: unknown') && offlineLayers.includes('gVisor: unknown')
  && onlineLayers.includes('gVisor: installed'), offlineLayers);
const earlyInfo = {docker_available: false, isolation: {mode: 'on', fence: {state: 'n/a'}}};
const startingLayers = renderLayers({id: 7}, {...earlyInfo, starting: true}, true);
check('a worker that is still starting says so for the fence', startingLayers.includes('LAN fence: still starting'), startingLayers);
check('a started worker with no fence answer is still unknown', renderLayers({id: 7}, earlyInfo, true).includes('LAN fence: unknown')
  && renderLayers({id: 7}, {...earlyInfo, starting: true}, false).includes('LAN fence: unknown'), '');
check('an offline worker shows each earner\'s fence as unknown, not its last report',
  onlineLayers.includes('Honeygain</strong>: fenced') && !offlineLayers.includes('Honeygain</strong>: fenced')
  && offlineLayers.includes('Honeygain</strong>: fence unknown'), offlineLayers);
check('an offline worker shows each earner\'s runtime as unknown, not its last report',
  onlineLayers.includes('fenced · Standard (runc)') && offlineLayers.includes('fence unknown · unknown')
  && !offlineLayers.includes('· Standard (runc)'), offlineLayers);
check('the default select disables a choice the worker refuses, with the reason',
  buildLayers(esc, CP, {workers: {'7': {...layersView.workers['7'], default: 'gvisor',
    default_locks: {runc: 'Pinned by CASHPILOT_CONTAINER_RUNTIME', gvisor: null}}}, commands: layersView.commands},
  true)({id: 7}, layerInfo, true).includes('value="runc" disabled title="Pinned by CASHPILOT_CONTAINER_RUNTIME"'),
  'runc option not disabled');
const vmView = {workers: {'7': {...layersView.workers['7'], secure_vm: {host: 'big-box', state: 'ok', reason: ''},
  earners: [{...layersView.workers['7'].earners[0], vm: true}]}}, commands: layersView.commands};
const vmOffline = buildLayers(esc, CP, vmView, true)({id: 7}, layerInfo, false);
check('an offline worker inside a Secure VM shows its fence as unknown, never ok',
  !vmOffline.includes('flag-ok') && !vmOffline.includes('· in the Secure VM')
  && vmOffline.includes('· Secure VM fence unknown') && vmOffline.includes('Secure VM: unknown'), vmOffline);
const vmOnline = buildLayers(esc, CP, vmView, true)({id: 7}, layerInfo, true);
check('an online worker inside a Secure VM shows a fresh fence as ok', vmOnline.includes('· in the Secure VM'), vmOnline);
const stoppedView = {workers: {'7': {...layersView.workers['7'],
  earners: [{...layersView.workers['7'].earners[0], status: 'exited'}]}}, commands: layersView.commands};
const stoppedLayers = buildLayers(esc, CP, stoppedView, true)({id: 7}, layerInfo, true);
check('a stopped earner keeps its choice for its next deploy, with no retry that would do nothing',
  stoppedLayers.includes('gVisor on its next deploy') && !stoppedLayers.includes('Run under gVisor again'), stoppedLayers);
check('a saved choice still on the old runtime offers it again',
  onlineLayers.includes('data-choice="gvisor"') && onlineLayers.includes('Run under gVisor again')
  && onlineLayers.includes('data-choice="runc"'), onlineLayers);

// A failed GET /api/layers says so, with a retry, instead of dropping the row
// the way a worker with no layer report does.
const failedLayers = buildLayers(esc, CP, {failed: true}, true)({id: 7}, layerInfo, true);
check('a failed layers request shows the load error with a retry, not an empty row',
  failedLayers.includes('The security layers could not be loaded.') && failedLayers.includes('btn-layers-reload')
  && buildLayers(esc, CP, {workers: {}}, true)({id: 7}, layerInfo, true) === '', failedLayers);

// Two default changes in a row: the second waits for the first, so the older
// value cannot be the one saved last.
const defaultPosts = [];
const releaseDefault = [];
const defaultCP = {api: (url, opts) => { defaultPosts.push(opts.body.choice); return new Promise(r => { releaseDefault.push(r); }); }};
const setLayerDefault = new Function('CP', 't', 'loadFleet', '_layerBusy',
  ['async ' + extract('setLayerDefault'), 'return setLayerDefault;'].join('\n'))(defaultCP, k => k, () => {}, {});
const saves = [setLayerDefault(7, 'gvisor'), setLayerDefault(7, 'runc')];
releaseDefault.forEach(r => r({}));
await Promise.all(saves);
check('a second default change while one saves sends nothing', defaultPosts.join() === 'gvisor', JSON.stringify(defaultPosts));
if (failures.length) {
  console.error('fleet staleness check FAILED:');
  for (const f of failures) console.error(`  - ${f}`);
  process.exit(1);
}
console.log(`fleet staleness check passed (${checksRun} assertions)`);
