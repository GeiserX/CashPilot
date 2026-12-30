// Run the real renderAttention and refreshAttentionOnAlertChange with requests
// that answer in a chosen order, and check that only the newest draw writes:
//
// - a bell redraw never discards a services response still in flight (it used
//   to, and the list kept showing a box that had recovered);
// - of two bell redraws, the older one answering last does not write;
// - of two services refreshes, the older one answering last does not write;
// - a bell redraw built on old services does not overwrite a newer services
//   response;
// - on the first load, a bell poll that lands while the services response
//   waits on credential health is drawn once that response commits (it was
//   lost: the first poll only recorded its alerts, and the list stayed empty);
// - a poll sent before a services read is older: its alerts do not overwrite
//   that read's list, whichever answers first;
// - a services refresh that read its alerts before a bell redraw drew newer
//   ones writes the newer alerts with its own services: the list never goes
//   back to the older alerts, not even while a corrective redraw waits;
// - a services draw that cannot read its alerts never falls back to bell
//   alerts older than the last read the list drew;
// - the bell's first read, beaten by a newer services read, reads again: the
//   services draw never fills the bell, so it stayed on "Loading" a poll long.
//
//   node scripts/attention_race_check.mjs
//
// Exits non-zero on any mismatch.
import './i18n_stub.mjs';
import {readFileSync} from 'node:fs';

const src = readFileSync('app/static/js/app.js', 'utf8');

function grab(sig) {
  const isConst = sig.startsWith('const ');
  const i = src.indexOf(`  ${sig}${isConst ? ' =' : '('}`);
  if (i < 0) {
    console.error(`FAIL: ${sig} is not defined in app/static/js/app.js; this harness is testing nothing.`);
    process.exit(1);
  }
  const rest = src.slice(i);
  if (isConst) return rest.slice(0, rest.indexOf('\n'));
  return rest.slice(0, rest.indexOf('\n  }\n') + 4);
}

const escapeHtml = s =>
  String(s).replace(/[&<>"']/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'})[c]);
// Every write to the list is kept, so a check can see a state that a later write hid.
const writes = [];
const list = {
  _html: '',
  get innerHTML() { return this._html; },
  set innerHTML(v) { this._html = v; writes.push(v); },
};
const document = {getElementById: id => (id === 'attention-list' ? list : null)};

// Every request waits until the test answers it, in the order the test picks.
const pending = [];
const api = path => new Promise((resolve, reject) => pending.push({path, resolve, reject}));
const answer = async (index, value) => {
  const [req] = pending.splice(index, 1);
  req.resolve(value);
  for (let i = 0; i < 20; i++) await Promise.resolve();
};
const fail = async index => {
  const [req] = pending.splice(index, 1);
  req.reject(new Error('down'));
  for (let i = 0; i < 20; i++) await Promise.resolve();
};
const settle = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve();
};

const run = new Function(
  'document', 'escapeHtml', 'api', 'fmtTimestamp',
  `let _attentionSeq = 0; let _attentionDrawSeq = 0; let _attentionReads = 0; let _attentionLatestAlerts = null; let _attentionLatestRead = 0; const _attentionAlertMarkup = new WeakMap(); let _attentionDrawnRead = 0;
   let _canWrite = true; let _isOwner = true;
   const _settings = {}; let _collectorAlertRead = 0;
   function settingsNote(part, value) { _settings[part] = value; }
   function renderCollectorAlerts() {}
   function renderCredentialHealth() {}
   function loadCredentialHealth() { return api('/api/credentials/health').catch(() => {}); }
   const DOCKER_LOST_DOC = 'https://example.invalid/doc';
   const _attentionCount = {problems: 0, payouts: 0, services: null, workers: null};
   function updateAttentionSummary(services, workers) {
     if (services) { _attentionCount.services = services; _attentionCount.workers = workers; }
   }
   ${grab('function instanceState')}
   ${grab('function copyState')}
   ${grab('function copyWords')}
   ${grab('function attentionAlertItems')}
   ${grab('function attentionItemHtml')}
   ${grab('function webLink')}
   ${grab('const _pollMarkup')}
   ${grab('function pollKey')}
   ${grab('function disabledAccountAnchor')}
   ${grab('function accountDisabledItem')}
   ${grab('function stoppableCopies')}
   ${grab('function pollControlKey')}
   ${grab('function renderPollRegion')}
   ${grab('async function renderAttention')}
   ${grab('function refreshAttentionOnAlertChange')}
   ${grab('async function loadCollectorAlerts')}
   return {
     renderAttention, refreshAttentionOnAlertChange, loadCollectorAlerts,
     bell: () => _settings.alerts,
     drawnRead: () => _attentionDrawnRead,
     services: (s, w) => renderAttention(s, w, ++_attentionSeq),
     snapshot: () => _attentionCount.services,
     drawn: () => _attentionAlertMarkup.get(document.getElementById('attention-list')),
     reset: () => { const region = document.getElementById('attention-list');
                    _pollMarkup.delete(region); _attentionAlertMarkup.delete(region);
                    _attentionSeq = 0; _attentionDrawSeq = 0; _attentionReads = 0; _attentionLatestAlerts = null; _attentionLatestRead = 0;
                    _attentionDrawnRead = 0; _collectorAlertRead = 0; delete _settings.alerts;
                    _attentionCount.services = null; _attentionCount.workers = null; },
   };`,
)(document, escapeHtml, api, () => ({text: ''}));

let bad = 0;
const check = (label, cond) => {
  console.log(`  ${cond ? 'ok  ' : 'FAIL'} ${label}`);
  if (!cond) bad++;
};

const workers = [{id: 7, name: 'nas', status: 'online'}];
const svc = hint => [{
  slug: 'mysterium', name: 'MystNodes',
  instance_details: [{node: 'nas', worker_id: 7, status: 'running', instance: 1, hints: hint ? [hint] : []}],
}];
const OLD = svc('OLD-STATE');
const NEW = svc(null);
const docker = [{kind: 'docker', platform: 'nas', error: 'cannot reach Docker'}];

async function start() {
  run.reset();
  list.innerHTML = '';
  pending.length = 0;
  // A first services refresh with the old state, answered, so the snapshot exists.
  const first = run.services(OLD, workers);
  await settle();
  await answer(0, {alerts: []});
  await answer(0, []);
  await first;
  // The bell has seen its first poll.
  run.refreshAttentionOnAlertChange([]);
}

// 1. A services response in flight; a bell redraw answers first; the response still commits.
await start();
const fresh = run.services(NEW, workers);
await settle();
const redraw = run.refreshAttentionOnAlertChange(docker);
await settle();
// pending: [services alerts, redraw credentials]
await answer(1, []);
await redraw;
await answer(0, {alerts: docker});
await answer(0, []);
await fresh;
check('a bell redraw does not discard the services response in flight', run.snapshot() === NEW);
check('the newer services state is drawn', !list.innerHTML.includes('OLD-STATE'));
check('the services response read the docker alert, so the list shows it', list.innerHTML.includes('Docker unreachable'));
check('and the list records the alerts it was drawn with', run.drawn().includes('cannot reach Docker'));

// A stall alone changes what the dashboard shows, even with Docker unchanged.
const stall = {kind: 'stall', platform: 'cashpilot-honeygain', error: 'Honeygain on charlie'};
const stalled = run.refreshAttentionOnAlertChange([...docker, stall]);
await settle();
if (stalled) await answer(0, []);
await stalled;
check('a newly arrived stall appears on the dashboard alongside unchanged alerts',
  list.innerHTML.includes('Docker unreachable') && list.innerHTML.includes('Honeygain on charlie'));

const disabled = [{kind: 'account_disabled', platform: 'iproyal', error: 'The provider disabled the account'}];
const forecasts = [
  {service: 'iproyal', name: 'IPRoyal', status: 'expiring_soon'},
  {service: 'another', name: 'Another service', status: 'expiring_soon'},
];
const offlineProvider = run.refreshAttentionOnAlertChange(disabled);
await settle();
if (offlineProvider) await answer(0, forecasts);
await offlineProvider;
check('a disabled account still has a dashboard anchor when its service has no live row',
  list.innerHTML.includes('id="account-disabled-iproyal"'));
check('only the enabled service offers credential renewal',
  !list.innerHTML.includes('data-action="openCredentialModal" data-a1="iproyal"')
  && list.innerHTML.includes('data-action="openCredentialModal" data-a1="another"'));

// 1b. Same, but the services response read older alerts than the redraw: it
// commits with the alerts the bell saw last, so no second draw is needed.
await start();
const fresh2 = run.services(NEW, workers);
await settle();
const redraw2 = run.refreshAttentionOnAlertChange(docker);
await settle();
await answer(1, []);
await redraw2;
await answer(0, {alerts: []});
await answer(0, []);
await fresh2;
await settle();
check('a services response that read older alerts needs no second draw', pending.length === 0);
while (pending.length) await answer(0, []);
check('it draws the alerts the bell saw last on the newer services', run.snapshot() === NEW
  && !list.innerHTML.includes('OLD-STATE') && list.innerHTML.includes('Docker unreachable'));

// 2. Two bell redraws; the older answers last and does not write.
const docker2 = [{kind: 'docker', platform: 'nas', error: 'NEWER-ALERT'}];
await start();
const older = run.refreshAttentionOnAlertChange(docker);
await settle();
const newer = run.refreshAttentionOnAlertChange(docker2);
await settle();
await answer(1, []);
await newer;
await answer(0, []);
await older;
check('the older of two bell redraws does not write', list.innerHTML.includes('NEWER-ALERT') && !list.innerHTML.includes('cannot reach Docker'));

// 2b. A redraw in flight, then a poll with the alerts the list already shows: the redraw does not write.
await start();
const outdated = run.refreshAttentionOnAlertChange(docker);
await settle();
check('a poll matching the drawn list starts no redraw', run.refreshAttentionOnAlertChange([]) === null);
await answer(0, []);
await outdated;
check('and the redraw it outdated does not write', !list.innerHTML.includes('Docker unreachable'));

// 3. Two services refreshes; the older answers last and does not write.
await start();
const s1 = run.services(OLD, workers);
await settle();
const s2 = run.services(NEW, workers);
await settle();
await answer(1, {alerts: []});
await answer(1, []);
await s2;
await answer(0, {alerts: []});
await answer(0, []);
await s1;
check('the older of two services refreshes does not write', !list.innerHTML.includes('OLD-STATE') && run.snapshot() === NEW);

// 4. A bell redraw built on the old services answers after a newer services response.
await start();
const stale = run.refreshAttentionOnAlertChange(docker);
await settle();
const s3 = run.services(NEW, workers);
await settle();
// pending: [redraw credentials, services alerts]
await answer(1, {alerts: docker});
await answer(1, []);
await s3;
await answer(0, []);
await stale;
check('a redraw built on old services does not overwrite a newer services response', !list.innerHTML.includes('OLD-STATE'));

// 5. First load: the services response reads no alerts and waits on credential
// health; the first bell poll sees the docker alert during that wait.
run.reset();
list.innerHTML = '';
pending.length = 0;
const load = run.services(NEW, workers);
await settle();
await answer(0, {alerts: []});
// pending: [services credentials]
check('the first bell poll cannot draw yet: there are no services', run.refreshAttentionOnAlertChange(docker) === null);
await answer(0, []);
await load;
await settle();
if (pending.length) await answer(0, []);
check('the alert the first poll saw is drawn once the services response commits', list.innerHTML.includes('Docker unreachable'));
// And a later identical poll leaves the list as it is.
check('an identical later poll does not redraw', run.refreshAttentionOnAlertChange(docker) === null);

// 6. The bell last saw a docker alert, which then cleared. A services refresh
// (after a start, say) reads no alerts: its fresh list is not redrawn with the
// older poll's alert.
await start();
const shown = run.refreshAttentionOnAlertChange(docker);
await settle();
await answer(0, []);
await shown;
const after = run.services(NEW, workers);
await settle();
await answer(0, {alerts: []});
await answer(0, []);
await after;
await settle();
while (pending.length) await answer(0, []);
check('a fresh services read is not overwritten by an older bell poll (a cleared alert stays gone)', !list.innerHTML.includes('Docker unreachable'));

// 7. The reverse: the services read finds a new alert the last poll did not have.
await start();
const found = run.services(NEW, workers);
await settle();
await answer(0, {alerts: docker});
await answer(0, []);
await found;
await settle();
while (pending.length) await answer(0, []);
check('a new alert the services read found is not hidden by an older bell poll', list.innerHTML.includes('Docker unreachable'));

// 8. A poll sent before the services read but answered after it commits is older: it does not redraw.
await start();
const late = run.services(NEW, workers);
await settle();
await answer(0, {alerts: []});
await answer(0, []);
await late;
await settle();
check('a poll older than the drawn list starts no redraw', run.refreshAttentionOnAlertChange(docker, 0) === null && pending.length === 0);

// 9. The services read of the alerts fails: the list falls back to what the bell saw last.
await start();
const seen = run.refreshAttentionOnAlertChange(docker);
await settle();
await answer(0, []);
await seen;
const blind = run.services(NEW, workers);
await settle();
await fail(0);
await answer(0, []);
await blind;
await settle();
while (pending.length) await answer(0, []);
check('a services draw that could not read the alerts draws the ones the bell saw last', list.innerHTML.includes('Docker unreachable'));

// 10. The services refresh starts and reads its alerts. A bell redraw with
// newer alerts finishes while the refresh waits on credential health. Then the
// refresh writes: it keeps its new services and the bell's newer alerts, and no
// write after the redraw shows the older alerts. Run for an alert that appears,
// one that changes and one that clears.
const NEWER = [{kind: 'docker', platform: 'nas', error: 'NEWER-ALERT'}];
const has = (html, alerts) => alerts.every(a => html.includes(a.error));
const lacks = (html, alerts) => alerts.every(a => !html.includes(a.error));
for (const [label, older, newer] of [
  ['an alert that appeared', [], docker],
  ['an alert that changed', docker, NEWER],
  ['an alert that cleared', docker, []],
]) {
  console.log(`  (${label})`);
  await start();
  // The list shows the older alerts to begin with.
  if (older.length) {
    const shownOlder = run.refreshAttentionOnAlertChange(older);
    await settle();
    await answer(0, []);
    await shownOlder;
  }
  const slow = run.services(NEW, workers);
  await settle();
  await answer(0, {alerts: older});
  // pending: [services credentials]
  const bellFirst = run.refreshAttentionOnAlertChange(newer);
  await settle();
  // pending: [services credentials, redraw credentials]
  await answer(1, []);
  await bellFirst;
  check('the bell redraw drew the newer alerts', has(list.innerHTML, newer) && lacks(list.innerHTML, older));
  const drawnBefore = writes.length;
  // The refresh's own credential read finds an expiring credential.
  await answer(0, [{service: 'honeygain', name: 'Honeygain', status: 'expiring_soon'}]);
  await slow;
  await settle();
  const afterRedraw = writes.slice(drawnBefore);
  check('the services refresh wrote the list', afterRedraw.length > 0);
  check('its write keeps the newer alerts (the list never shows the older ones)',
    afterRedraw.every(html => has(html, newer) && lacks(html, older)));
  check('its write keeps the services data of the refresh', run.snapshot() === NEW
    && afterRedraw.every(html => !html.includes('OLD-STATE')));
  check('and the rows it read after the alerts (credential health)',
    afterRedraw.every(html => html.includes('Expiring') && html.includes('Honeygain')));
  while (pending.length) await answer(0, []);
  check('the list ends on the newer services with the newer alerts', !list.innerHTML.includes('OLD-STATE')
    && has(list.innerHTML, newer) && lacks(list.innerHTML, older));
}

// A newer disabled-account alert takes precedence when the first draw commits.
run.reset();
const stoppedServices = [
  {
    slug: 'iproyal', name: 'Pawns.app',
    instance_details: [{node: 'nas', worker_id: 7, status: 'exited', instance: 1, can_command: true}],
  },
  {
    slug: 'another', name: 'Another',
    instance_details: [{node: 'nas', worker_id: 7, status: 'exited', instance: 1, can_command: true}],
  },
];
const withForecast = run.services(stoppedServices, workers);
await answer(0, {alerts: []});
run.refreshAttentionOnAlertChange(disabled);
await answer(0, forecasts);
await withForecast;
check('a disabled account from the latest poll also suppresses renewal',
  list.innerHTML.includes('id="account-disabled-iproyal"')
  && !list.innerHTML.includes('data-action="openCredentialModal" data-a1="iproyal"')
  && list.innerHTML.includes('data-action="openCredentialModal" data-a1="another"'));
check('a disabled account from the latest poll also suppresses Start on its instance row',
  !list.innerHTML.includes('data-action="startService" data-a1="iproyal"')
  && list.innerHTML.includes('data-action="startService" data-a1="another"'));

// The same newer alert hides every other row the service rows skip for a
// disabled account: a held copy's Redeploy, a collector's Fix credentials, a
// drifted container's Redeploy and an outdated image's Open. The second
// account keeps all four, so the rows themselves were drawn.
run.reset();
const actionRows = slug => ({
  slug, name: slug, collector_disconnected: true, image_outdated: true,
  instance_details: [
    {node: 'nas', worker_id: 7, status: 'exited', instance: 1, can_command: true, held: 'fence missing'},
    {node: 'nas', worker_id: 8, status: 'running', instance: 1, can_command: true, drift: ['old network'], drift_has_record: true},
  ],
});
const withActions = run.services([actionRows('iproyal'), actionRows('another')], workers);
await answer(0, {alerts: []});
run.refreshAttentionOnAlertChange(disabled);
await answer(0, []);
await withActions;
const KINDS = ['held', 'collector', 'drift', 'outdated'];
const rowOf = (kind, slug) => list.innerHTML.includes(`data-poll-key="[&quot;${kind}&quot;,&quot;${slug}&quot;`);
check('the second account keeps its held, collector, drift and outdated rows', KINDS.every(kind => rowOf(kind, 'another')));
check('a disabled account from the latest poll hides its held, collector, drift and outdated rows',
  list.innerHTML.includes('id="account-disabled-iproyal"') && !KINDS.some(kind => rowOf(kind, 'iproyal'))
  && !list.innerHTML.includes('data-action="redeployOnWorker" data-a1="iproyal"')
  && !list.innerHTML.includes('data-action="openCredentialModal" data-a1="iproyal"')
  && !list.innerHTML.includes('data-action="openServiceDetail" data-a1="iproyal"'));

// A bell poll saw Docker down; a newer services read found it cleared. The
// next services read fails: the list must not bring the cleared alert back.
{
  await start();
  const seen = run.refreshAttentionOnAlertChange(docker);
  await settle();
  while (pending.length) await answer(0, []);
  await seen;
  const cleared = run.services(NEW, workers);
  await settle();
  await answer(0, {alerts: []});
  await answer(0, []);
  await cleared;
  const clearedRead = run.drawnRead();
  check('the newer services read clears the alert', !list.innerHTML.includes('Docker unreachable'));
  const broken = run.services(NEW, workers);
  await settle();
  await fail(0);
  while (pending.length) await answer(0, []);
  await broken;
  check('a failed read does not bring back an alert a newer read cleared', !list.innerHTML.includes('Docker unreachable'));
  check('and it says the check failed', list.innerHTML.includes('could not check whether every recorded deployment'));
  check('the drawn read never goes back', run.drawnRead() >= clearedRead);
}

// The bell's first read loses to a newer services read: it reads again at
// once (not after its slower health read), so the bell never waits a whole
// poll on "Loading".
{
  run.reset();
  list.innerHTML = '';
  pending.length = 0;
  const answerReq = async (req, value) => {
    pending.splice(pending.indexOf(req), 1);
    req.resolve(value);
    await settle();
  };
  const firstBell = run.loadCollectorAlerts();         // read 1 and its health read
  await settle();
  const bellAlerts = pending.find(r => r.path === '/api/collector-alerts');
  const bellHealth = pending.find(r => r.path === '/api/credentials/health');
  const draw = run.services(NEW, workers);             // read 2
  await settle();
  await answerReq(pending.find(r => r !== bellAlerts && r.path === '/api/collector-alerts'), {alerts: docker});
  await answerReq(pending.find(r => r !== bellHealth && r.path === '/api/credentials/health'), []);
  await draw;
  await answerReq(bellAlerts, {collected: true, alerts: []});
  check('the services draw committed the newer alerts', list.innerHTML.includes('Docker unreachable'));
  check('the beaten bell read did not publish its older alerts', run.bell() === undefined);
  const retry = pending.find(r => r.path === '/api/collector-alerts');
  check('the beaten bell read sends a new one', !!retry);
  check('without waiting for its health read', pending.includes(bellHealth));
  check('and reuses that health read instead of a second one',
    pending.filter(r => r.path === '/api/credentials/health').length === 1);
  if (retry) await answerReq(retry, {collected: true, alerts: docker});
  check('the bell shows the new answer instead of "Loading"',
    run.bell()?.alerts?.[0]?.error === 'cannot reach Docker');
  await answerReq(bellHealth, []);
  await firstBell;
  check('no request is left waiting', pending.length === 0);
}

if (bad) {
  console.error(`${bad} check(s) failed`);
  process.exit(1);
}
console.log('Only the newest draw writes the attention list, and a bell redraw never discards a services response.');
