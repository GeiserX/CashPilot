// Run the real dashboard-row code: the Payout cell, the Payout sort, and the
// click that expands a multi-instance row.
//
// Two bugs this guards, both invisible to a string test:
//
//   * The Payout column showed "--" on every row. The row read the deployed
//     list's cashout block, which is the catalog's raw one and has no
//     min_amount_comparable; only /api/earnings/breakdown carries it. The
//     Payout sort read the same block, so sorting by it did nothing.
//
//   * Clicking an expandable row threw. The row's data-a2="event" reached
//     toggleInstances as the STRING "event" through the delegated click
//     handler, and "event".target.closest(...) is a TypeError.
//
//   node scripts/dashboard_row_check.mjs
//
// Exits non-zero on any mismatch.
import './i18n_stub.mjs';
import {readFileSync} from 'node:fs';

const src = readFileSync('app/static/js/app.js', 'utf8');
// The UI's English strings, as the page's t() reads them (app/static/js/i18n.js).
const strings = JSON.parse(readFileSync('app/i18n/en.json', 'utf8'));
const en = (key, params = {}) => (strings[key] ?? key).replace(/\{(\w+)\}/g, (_, k) => params[k] ?? `{${k}}`);

function grab(name) {
  const i = src.search(new RegExp(`  (?:async )?function ${name}\\(`));
  if (i < 0) {
    console.error(`FAIL: ${name} is not defined in app/static/js/app.js; this harness is testing nothing.`);
    process.exit(1);
  }
  const rest = src.slice(i);
  const end = rest.indexOf('\n  }\n');
  return rest.slice(0, end + 4);
}

let bad = 0;
let checksRun = 0;
const check = (label, cond, detail) => {
  checksRun++;
  console.log(`  ${cond ? 'ok  ' : 'FAIL'} ${label}${cond ? '' : `  <- ${detail}`}`);
  if (!cond) bad++;
};

const escapeHtml = s =>
  String(s).replace(/[&<>"']/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'})[c]);
const formatCurrency = (v, cur) => `${cur} ${Number(v).toFixed(2)}`;

// ---------------------------------------------------------------- payout
// renderServiceRow labels a stale balance with readingAge, which sits beside it.
const build = new Function(
  'escapeHtml', 'formatCurrency', 'formatNative', 'diskCell', 'gpuCell', 'sortableGpu', 'sortableFreeBytes',
  'SORT_UNKNOWN', '_isOwner', '_canWrite', 'ICON_RESTART', 'ICON_STOP', 'ICON_LOGS',
  `let _sortCol = 'payout'; let _sortAsc = false;
   ${src.includes('  function cashoutFor(') ? grab('cashoutFor') : ''}
   const cashOutGuideLink = () => '';
   const capFirst = (s) => (s ? s.charAt(0).toUpperCase() + s.slice(1) : '');
   ${grab('statusLabelOf')}
   ${src.slice(src.indexOf('  const STALE_READING_DAYS'), src.indexOf('  function readingAge('))}${grab('readingAge')}
   ${grab('hasReferral')}${grab('webLink')}${grab('accountLink')}${grab('dashboardLink')}
   ${grab('renderServiceRow')}
   ${grab('sortServices')}
   return {renderServiceRow, sortServices, setSort: (c, a) => { _sortCol = c; _sortAsc = a; }};`,
);
const rows = build(escapeHtml, formatCurrency, () => '', () => '', () => '', () => 0, () => 0, Symbol('u'), true, true, '', '', '');

// What /api/services/deployed sends: the catalog's cashout block, raw.
const deployed = (slug, min) => ({
  slug, name: slug, container_status: 'running', instances: 1, instance_details: [], in_use: true,
  cashout: {min_amount: min, method: 'redirect', dashboard_url: `https://example.test/${slug}`},
});
// What /api/earnings/breakdown sends for the same service.
const breakdown = (slug, balance, min) => ({
  platform: slug, balance, balance_adjusted: balance, signup_bonus: 0, currency: 'USD', delta: 0,
  cashout: {
    eligible: balance >= min, min_amount: min, min_amount_comparable: min, min_amount_currency: 'USD',
    method: 'redirect', dashboard_url: `https://example.test/${slug}`, notes: '',
  },
});

const half = rows.renderServiceRow(deployed('honeygain', 20), breakdown('honeygain', 10, 20));
check('a row with a known minimum shows its progress', /payout-label">50%/.test(half), half.match(/<td[^>]*>[^<]*(<span[^>]*>--<\/span>)/)?.[1] || 'no 50% label');

const none = rows.renderServiceRow(deployed('mystery', 5), undefined);
check('a row with no breakdown still says it cannot tell', !/payout-label/.test(none) && /<span class="muted">&mdash;<\/span>/.test(none), 'rendered a bar without a comparable minimum');

const services = [deployed('far', 100), deployed('close', 10), deployed('mid', 20)];
const bmap = {far: breakdown('far', 10, 100), close: breakdown('close', 9, 10), mid: breakdown('mid', 10, 20)};
rows.setSort('payout', false);
rows.sortServices(services, bmap);
const order = services.map(s => s.slug).join(',');
check('sorting by Payout puts the closest to its minimum first', order === 'close,mid,far', order);

// Two $6 accounts do not meet a $10 minimum. The actual holding is $12.
const pooled = breakdown('pooled', 12, 10);
Object.assign(pooled.cashout, {eligible: false, projection_balance: 6});
const pooledHtml = rows.renderServiceRow(deployed('pooled', 10), pooled);
check('a payout bar uses one account', /payout-label">60%/.test(pooledHtml) && pooledHtml.includes('USD 6.00 / USD 10.00'), 'expected 6 of 10');
const ranked = [deployed('pooled', 10), deployed('close', 10)];
rows.sortServices(ranked, {...bmap, pooled});
check('a pooled balance cannot win the payout sort', ranked[0].slug === 'close', ranked[0].slug);
// An account in use opens its dashboard, never the website or signup_url:
// for a referral provider those are the referral link, for new users only.
const referral = 'https://proxybase.example/?ref=CODE';
const noDash = {...deployed('nodash', 5), website: referral, referral: {signup_url: referral, code: 'CODE'}, cashout: {method: 'manual'}};
const noDashHtml = rows.renderServiceRow(noDash, undefined);
check('a row with no dashboard URL links no page', !noDashHtml.includes(referral) && !/<a [^>]*class="svc-name"/.test(noDashHtml), noDashHtml.match(/<a [^>]*svc-name[^>]*>/)?.[0]);
const withDash = rows.renderServiceRow({...noDash, cashout: {method: 'manual', dashboard_url: 'https://proxybase.example/seller'}}, undefined);
check('a row with a dashboard URL links it', /<a href="https:\/\/proxybase.example\/seller"[^>]*class="svc-name"/.test(withDash) && !withDash.includes(referral), withDash.match(/<a [^>]*svc-name[^>]*>/)?.[0]);
// The Payout button opens on cashout notes alone; only no notes and no URL disable it.
const claimButton = html => html.match(/<button[^>]*data-action="openClaimModal"[^>]*>/)[0];
const notesOnly = rows.renderServiceRow(noDash, {...breakdown('nodash', 3, 5), cashout: {...breakdown('nodash', 3, 5).cashout, dashboard_url: '', notes: 'Run the CLI.'}});
check('cashout notes without a dashboard URL keep Payout open', !/\sdisabled/.test(claimButton(notesOnly)), claimButton(notesOnly));
const nothing = rows.renderServiceRow(noDash, {...breakdown('nodash', 3, 5), cashout: {...breakdown('nodash', 3, 5).cashout, dashboard_url: '', notes: ''}});
check('no notes and no dashboard URL disable Payout', /\sdisabled/.test(claimButton(nothing)), claimButton(nothing));
const blank = rows.renderServiceRow(noDash, {...breakdown('nodash', 3, 5), cashout: {...breakdown('nodash', 3, 5).cashout, dashboard_url: '', notes: '  \n '}});
check('blank cashout notes count as no notes', /\sdisabled/.test(claimButton(blank)), claimButton(blank));

const modal = {};
const claim = new Function('api','document','openModal','readingAge','formatCurrency','escapeHtml','t',
  `${grab('webLink')}; ${grab('openClaimModal')}; return openClaimModal;`,
)(async () => [pooled], {getElementById: () => modal}, () => {}, () => null, formatCurrency, escapeHtml, en);
await claim('pooled');
check('claim shows 60% and $4 remaining', /width:60%/.test(modal.innerHTML) && modal.innerHTML.includes('USD 4.00'), modal.innerHTML);
const notesModal = {};
const notesBk = {...breakdown('nodash', 6, 5), cashout: {...breakdown('nodash', 6, 5).cashout, method: 'manual', dashboard_url: '', notes: 'Run the CLI.'}};
await new Function('api','document','openModal','readingAge','formatCurrency','escapeHtml','t',
  `${grab('webLink')}; ${grab('openClaimModal')}; return openClaimModal;`,
)(async () => [notesBk], {getElementById: () => notesModal}, () => {}, () => null, formatCurrency, escapeHtml, en)('nodash');
check('the payout modal shows the steps and no dashboard button without a URL',
  notesModal.innerHTML.includes('Run the CLI.') && !/<a [^>]*href=/.test(notesModal.innerHTML), notesModal.innerHTML);
const stats = {};
const summary = new Function('api','document','setTextContent','formatCurrency',
  `${grab('loadDashboardStats')}; return loadDashboardStats;`,
)(async () => ({total: 1, total_bonus: 0.20, total_adjusted: 0.80}), {getElementById: () => null},
  (k, v) => { stats[k] = v; }, value => value);
await summary();
check('priced part of a bonus reaches both totals', stats['total-earnings'] === 0.80 && stats['topbar-total'] === 0.80, JSON.stringify(stats));

// A shared header refresh can finish on either side of the dashboard read.
async function checkEmptyEarnings() {
  const notes = {'month-no-readings-note': {style: {}}, 'today-no-readings-note': {style: {}}};
  const data = {total: 0, month: 0, has_readings: false};
  const {topbar, dashboard} = new Function('api', 'document', 'setTextContent', 'formatCurrency',
    `let topbarEarningsRevision = 0, _ratesLoaded = true;
     ${grab('loadTopbarEarnings')}
     ${grab('loadDashboardStats')}
     return {topbar: loadTopbarEarnings, dashboard: loadDashboardStats};`,
  )(async () => data, {getElementById: id => notes[id]}, (k, v) => { stats[k] = v; }, n => n.toFixed(2));
  for (const read of [topbar, dashboard, topbar]) {
    await read();
    check('no reading is not a measured zero in the header', stats['topbar-total'] === '—', stats['topbar-total']);
  }
  const html = readFileSync('app/templates/dashboard.html', 'utf8');
  for (const [id, note] of Object.entries(notes)) {
    check(id + ' explains the dash', html.includes(`id="${id}"`) && note.style.display === '', note.style.display);
  }
  data.has_readings = true;
  await dashboard();
  await topbar();
  check('a measured zero replaces the empty state', stats['topbar-total'] === '0.00' && stats['month-earnings'] === '0.00'
    && Object.values(notes).every(note => note.style.display === 'none'), JSON.stringify(stats));
}
await checkEmptyEarnings();

// ---------------------------------------------------------------- route
// A service routed through a proxy from its deploy shows where it leaves
// from, as the service page does: on the row itself for one copy, and on the
// copy's own row once there are several. docs/proxies.md promises it.
const routedRows = new Function(
  'escapeHtml', 'formatCurrency', 'formatNative', 'diskCell', 'gpuCell', 'diskCellForHosts', 'gpuCellForHosts',
  'hostForWorker', 'fmtNetBytes', '_isOwner', '_canWrite', 'ICON_RESTART', 'ICON_STOP', 'ICON_LOGS', 't',
  `${grab('instanceState')}
   ${grab('routeBadge')}
   ${grab('layersBadge')}
   ${src.includes('  function cashoutFor(') ? grab('cashoutFor') : ''}
   const cashOutGuideLink = () => '';
   const capFirst = (s) => (s ? s.charAt(0).toUpperCase() + s.slice(1) : '');
   ${grab('statusLabelOf')}
   ${src.slice(src.indexOf('  const STALE_READING_DAYS'), src.indexOf('  function readingAge('))}${grab('readingAge')}
   ${grab('hasReferral')}${grab('webLink')}${grab('accountLink')}${grab('dashboardLink')}
   ${grab('renderServiceRow')}
   return renderServiceRow;`,
)(escapeHtml, formatCurrency, () => '', () => '', () => '', () => '', () => '', () => [], () => '', true, true, '', '', '', en);
const copy = (node, workerId, route) => ({
  node, worker_id: workerId, status: 'running', cpu: '1.00', memory: '10.0 MB', container_name: '',
  has_docker: true, can_command: true, is_android: false, instance: 1, ...(route ? {route} : {}),
});
const routedSvc = details => ({
  slug: 'honeygain', name: 'Honeygain', container_status: 'running', instances: details.length,
  cpu: '1.00', memory: '10.0 MB', instance_details: details, cashout: {},
});
const exit = {proxy_id: 3, exit_ip: '203.0.113.9', exit_country: 'DE'};

const single = routedRows(routedSvc([copy('box', 1, exit)]), undefined);
check('a routed service with one copy shows its exit on the row', /badge-routed[^>]*>via proxy 203\.0\.113\.9 \(DE\)</.test(single), 'no "via proxy 203.0.113.9 (DE)" badge');

const multi = routedRows(routedSvc([copy('box', 1, exit), copy('other', 2)]), undefined);
const subRowsHtml = multi.split('class="instance-row"').slice(1);
check('the routed copy row shows its exit', subRowsHtml.length === 2 && /via proxy 203\.0\.113\.9 \(DE\)/.test(subRowsHtml[0]), subRowsHtml[0] || 'no instance rows');
check('the direct copy row shows none', subRowsHtml.length === 2 && !/badge-routed/.test(subRowsHtml[1]), subRowsHtml[1] || 'no instance rows');

const direct = routedRows(routedSvc([copy('box', 1)]), undefined);
check('a direct service shows no route', !/badge-routed/.test(direct), 'rendered a route badge without a route');

const hostile = routedRows(routedSvc([copy('box', 1, {proxy_id: 3, exit_ip: '<img src=x onerror=alert(1)>', exit_country: '"><b>'})]), undefined);
check('the exit is escaped', !/<img|<b>/.test(hostile) && /&lt;img/.test(hostile), 'an exit IP reached the row as HTML');

// ---------------------------------------------------------------- layers
// Each copy shows the layers it really got (app/layers_ui.py), from the
// heartbeat. A worker that reports neither shows nothing, never "not fenced".
const layered = (layers) => ({...copy('box', 1), layers});
const gv = routedRows(routedSvc([layered({fence: true, runtime: 'gvisor'})]), undefined);
check('a fenced copy under gVisor says so on the row', /badge-layers-plain[^>]*>fenced · gVisor</.test(gv), gv.match(/<span class="badge badge-layers[^<]*<\/span>/)?.[0] || 'no layers badge');
const open = routedRows(routedSvc([layered({fence: false, runtime: 'runc'})]), undefined);
check('an unfenced copy is marked as a warning', /badge-layers-warn[^>]*>not fenced · Standard \(runc\)</.test(open), open.match(/<span class="badge badge-layers[^<]*<\/span>/)?.[0] || 'no layers badge');
const blind = routedRows(routedSvc([layered({fence: null, runtime: null})]), undefined);
check('a copy with no layer report shows no badge', !/badge-layers/.test(blind), 'rendered a layers badge with nothing reported');
const multiLayers = routedRows(routedSvc([layered({fence: true, runtime: 'gvisor'}), {...copy('other', 2), layers: {fence: false, runtime: 'runc'}}]), undefined).split('class="instance-row"').slice(1);
check('each copy row shows its own layers', /fenced · gVisor/.test(multiLayers[0] || '') && /not fenced/.test(multiLayers[1] || ''), multiLayers.join('|') || 'no instance rows');

// ---------------------------------------------------------------- joined Desktop
// A joined Desktop never reports docker_available, so has_docker is false on its
// copies. One that reports a command URL takes start, stop, restart and logs all the
// same (can_command); one without a URL only reports, and its row says so.
const desktopCopy = (canCommand) => ({
  ...copy('my-pc', 5), has_docker: false, can_command: canCommand, desktop_report_only: !canCommand,
});
const stopBtn = html => (html.match(/<button[^>]*data-action="stopService"[^>]*>/) || [''])[0];
// A browser keeps the FIRST of two title attributes, so the reason must come first.
const shownTitle = tag => (tag.match(/title="([^"]*)"/) || [])[1];
const commanded = routedRows(routedSvc([desktopCopy(true)]), undefined);
check('a Desktop that takes commands has a live Stop button', stopBtn(commanded) && !/disabled/.test(stopBtn(commanded)), stopBtn(commanded) || 'no Stop button');
const reporting = routedRows(routedSvc([desktopCopy(false)]), undefined);
check('a Desktop that only reports has Stop off, and says why', /disabled/.test(stopBtn(reporting)) && /^This Desktop only reports/.test(shownTitle(stopBtn(reporting)) || ''), stopBtn(reporting) || 'no Stop button');
// The switch is not the only reason a Desktop sends no URL: on Windows it waits for
// the firewall rule, and it needs a private network or Tailscale address.
check('the reason names the switch, the firewall and the address', ['switch', 'Windows Firewall', 'Tailscale address'].every(w => (shownTitle(stopBtn(reporting)) || '').includes(w)), shownTitle(stopBtn(reporting)) || 'no title');
const noDocker = routedRows(routedSvc([{...copy('nas', 1), has_docker: false, can_command: false}]), undefined);
check('a Docker box without Docker still shows its own reason', shownTitle(stopBtn(noDocker)) === 'No Docker access', stopBtn(noDocker) || 'no Stop button');
const mixed = routedRows(routedSvc([desktopCopy(true), {...copy('nas', 1)}]), undefined).split('class="instance-row"').slice(1);
check('a Desktop copy row in a multi-copy service has a live Stop button', mixed.length === 2 && stopBtn(mixed[0]) && !/disabled/.test(stopBtn(mixed[0])), mixed[0] || 'no instance rows');
const stoppable = new Function(`${grab('stoppableCopies')}; return stoppableCopies;`)();
check('Stop on all servers includes a Desktop that takes commands', stoppable({instance_details: [desktopCopy(true), desktopCopy(false)]}).length === 1, 'wrong count');

// ---------------------------------------------------------------- expand
// Load the real delegate.js against a document that records its listener.
const listeners = {};
const fakeDocument = {
  addEventListener: (type, fn) => { listeners[type] = fn; },
  querySelectorAll: sel => (sel.includes('instance-row') ? subRows : []),
  querySelector: () => mainRow,
};
const subRows = [{style: {display: 'none'}}, {style: {display: 'none'}}];
const mainRow = {classList: {toggle: () => {}}};
const toggleInstances = new Function('document', `${grab('toggleInstances')}; return toggleInstances;`)(fakeDocument);
new Function('document', 'CP', 'window', readFileSync('app/static/js/delegate.js', 'utf8'))(
  fakeDocument, {toggleInstances}, {},
);

// The row element as the delegate sees it.
const row = {
  dataset: {action: 'toggleInstances', a1: 'honeygain', a2: 'event'},
  hasAttribute: () => false,
  // It is not on the browsers page, which runs its own actions.
  closest: () => null,
};
const click = target => ({target, stopPropagation() {}, preventDefault() {}});
// A click on a plain cell: the only element at or above it with data-action is the row.
const cell = {closest: sel => (sel === '[data-action]' ? row : null)};
let threw = null;
try {
  listeners.click(click(cell));
} catch (err) {
  threw = err;
}
check('clicking an expandable row does not throw', threw === null, threw && threw.message);
check('and it opens the instance rows', subRows.every(r => r.style.display === ''), JSON.stringify(subRows));

// The service name is a plain link inside the row: following it must not also
// fold the row, which is what the guard inside toggleInstances is for.
subRows.forEach(r => { r.style.display = 'none'; });
const link = {closest: sel => (sel === '[data-action]' ? row : {tagName: 'A'})};
try {
  listeners.click(click(link));
} catch (err) {
  threw = err;
}
check('clicking the name link inside the row leaves it alone', threw === null && subRows.every(r => r.style.display === 'none'), threw ? threw.message : JSON.stringify(subRows));

// F109: "Click a row with several instances to see each one." showed above an
// empty Services list. It may show only while such a row is on screen.
{
  const page = readFileSync('app/templates/dashboard.html', 'utf8');
  const tag = page.match(/<[^>]*>\s*\{\{ t\('dashboard\.services\.hint'\) \}\}/);
  check('the services hint starts hidden', Boolean(tag) && /\bid="services-hint"/.test(tag[0]) && /\bhidden\b/.test(tag[0]), tag && tag[0]);
  const hint = {hidden: true};
  const sync = new Function('document', `${grab('syncServicesHint')}; return syncServicesHint;`)({getElementById: id => (id === 'services-hint' ? hint : null)});
  sync([]);
  check('no services: no hint about rows', hint.hidden === true, JSON.stringify(hint));
  sync([{slug: 'a', instance_details: [{}]}]);
  check('single-instance rows only: no hint', hint.hidden === true, JSON.stringify(hint));
  sync([{slug: 'a', instance_details: [{}]}, {slug: 'b', instance_details: [{}, {}]}]);
  check('a row with several instances: the hint shows', hint.hidden === false, JSON.stringify(hint));
  sync(null);
  check('the list empties again: the hint goes', hint.hidden === true, JSON.stringify(hint));
}

console.log(`\n${bad ? `${bad} FAILED` : 'all passed'} (${checksRun} assertions)`);
process.exit(bad ? 1 : 0);
