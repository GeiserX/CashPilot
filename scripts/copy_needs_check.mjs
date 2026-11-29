// Run the REAL fillNeeds() of fleet.html's copy form against a small DOM.
//
// The form lists one checkbox per risk the owner must acknowledge, and the
// server refuses the copy without every one. Two ways it went wrong:
//   - the page refreshes every 60 s and rebuilt the boxes unticked, so an
//     owner who ticked them and waited lost them, and the copy was refused;
//   - a failed lookup left an empty panel with Run enabled, so the copy went
//     out with no ticks and was refused with no word why.
//
//   node scripts/copy_needs_check.mjs
// Exits non-zero on any mismatch.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import './i18n_stub.mjs';

const html = readFileSync('app/templates/fleet.html', 'utf8');

// The proxies script's helpers and renderers, from its state to load(): only
// definitions live there, so it runs as is against the stubs below.
const from = html.indexOf('  const gb = (b)');
const to = html.indexOf('  async function load()');
if (from < 0 || to <= from) throw new Error('fleet.html no longer has the proxies block this check reads: it is stale');
const block = html.slice(from, to);

const esc = s => String(s).replace(/[&<>"']/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'}[c]));

// The panel's checkboxes, read back from the HTML fillNeeds wrote.
const box = {
  innerHTML: '',
  querySelectorAll(sel) {
    const all = sel === 'input[data-ack]';
    assert.ok(all || sel === 'input[data-ack]:checked', sel);
    const re = all ? /<input type="checkbox" data-ack="([a-z_]+)"( checked)?>/g : /<input type="checkbox" data-ack="([a-z_]+)" checked>/g;
    return [...this.innerHTML.matchAll(re)].map(m => ({dataset: {ack: m[1]}}));
  },
};
const tick = key => { box.innerHTML = box.innerHTML.replace(`data-ack="${key}">`, `data-ack="${key}" checked>`); };
const untick = key => { box.innerHTML = box.innerHTML.replace(`data-ack="${key}" checked>`, `data-ack="${key}">`); };
const run = {disabled: false, textContent: ''};
const check = {className: ''};
const count = {textContent: '', className: ''};
const slug = {value: 'mysterium'};
const proxy = {value: '3'};
const worker = {value: '7'};
const listBox = {innerHTML: ''};
let retryHandler = null;
const document = {
  getElementById: id => ({
    'copy-needs': box,
    'copy-check': check,
    'copy-count': count,
    'copy-run': run,
    'copy-slug': slug,
    'copy-proxy': proxy,
    'copy-worker': worker,
    'proxy-list': listBox,
    'copy-needs-retry': {addEventListener: (_, fn) => { retryHandler = fn; }},
  })[id],
};
let answer = {needs: ['net_admin', 'tun_device', 'no_inbound'], volumes: ['mysterium-data-p3']};
let during = null; // runs while the request is out, as an owner's click would
let hold = null; // a request left open until the check answers it, as a slow worker would
const asked = [];
const CP = {api: async (url) => {
  asked.push(url);
  if (hold) { const open = hold; hold = null; return open.promise; }
  if (during) { during(); during = null; }
  if (answer instanceof Error) throw answer;
  return answer;
}};
const opened = () => { const o = {}; o.promise = new Promise((resolve, reject) => { o.resolve = resolve; o.reject = reject; }); return o; };

const page = new Function(
  'document', 'CP', 'esc', 't',
  `${block}\nreturn {fillNeeds, syncTicks, render, set(p, w, ips) { _proxies = p; _workers = w; _boxIps = ips; }};`,
)(document, CP, esc, globalThis.t);
const {fillNeeds, syncTicks} = page;
const sample = id => ({id, name: `Gate ${id}`, kind: 'socks5', host: 'gate.example', port: 1080, cap: {}, copies: [], last_exit_ip: '', rotating: false});
const workers = [{id: 7, name: 'box-a'}, {id: 8, name: 'nas'}];
page.set([sample(3), sample(4), sample(5)], workers, {7: '192.0.2.10', 8: null});
const ticked = () => box.querySelectorAll('input[data-ack]:checked').map(el => el.dataset.ack);

await fillNeeds();
assert.equal(run.disabled, true, 'Run waits for every risk to be ticked');
assert.match(count.textContent, /3/, 'and the counter says how many are left');
assert.match(asked.at(-1), /[?&]worker_id=7(&|$)/, 'the lookup names the box: its volumes come from its record');
assert.equal(ticked().length, 0, 'nothing is ticked for the owner');
assert.match(box.innerHTML, /data-ack="net_admin"/);
assert.equal(check.className, 'copy-check warn', 'risks to accept show as a warning');

// The owner ticks two; the 60 s refresh asks again for the same service and proxy.
tick('net_admin');
tick('no_inbound');
syncTicks();
assert.equal(run.disabled, true, 'one risk left keeps Run off');
await fillNeeds();
assert.deepEqual(ticked(), ['net_admin', 'no_inbound'], 'a refresh of the same service and proxy keeps the ticks');

// The owner ticks one and unticks another while the refresh is out: the boxes show that.
during = () => { tick('tun_device'); untick('net_admin'); };
await fillNeeds();
assert.deepEqual(ticked(), ['tun_device', 'no_inbound'], 'ticks changed during a refresh are kept');
tick('net_admin');
syncTicks();
assert.equal(run.disabled, false, 'every risk ticked turns Run on');
untick('net_admin');
syncTicks();
assert.equal(run.disabled, true, 'an untick turns it off again');

// Another proxy: the ticks answered the old one's needs, so they go.
proxy.value = '4';
await fillNeeds();
assert.equal(ticked().length, 0, 'another proxy clears the ticks');

// The lookup fails: the owner is told, Run stays off, and Try again asks again.
answer = new Error('worker offline');
await fillNeeds();
assert.equal(run.disabled, true, 'Run stays off while the needs are unknown');
assert.equal(check.className, 'copy-check fail');
assert.match(box.innerHTML, /could not read what this service needs behind this proxy \(worker offline\)/);
assert.equal(typeof retryHandler, 'function', 'the retry button asks again');
answer = {needs: ['net_admin'], volumes: []};
await retryHandler();
assert.match(box.innerHTML, /data-ack="net_admin"/, 'a retry that works shows the risks again');
assert.equal(run.disabled, true, 'and Run still waits for the tick');

// The owner ticks, a refresh of the same service and proxy fails, and Try again works: the tick is still there.
tick('net_admin');
answer = new Error('worker offline');
await fillNeeds();
assert.equal(run.disabled, true, 'Run stays off while the needs are unknown');
answer = {needs: ['net_admin'], volumes: []};
await retryHandler();
assert.deepEqual(ticked(), ['net_admin'], 'a failed refresh and its retry keep the ticks');
assert.equal(run.disabled, false, 'and with every tick kept, Run is on');

// The owner unticks while a refresh is out, and that refresh fails: the retry keeps the untick.
during = () => untick('net_admin');
answer = new Error('worker offline');
await fillNeeds();
answer = {needs: ['net_admin'], volumes: []};
await retryHandler();
assert.deepEqual(ticked(), [], 'a tick withdrawn during a failed refresh stays withdrawn after the retry');

// Another box: its record has other volumes, so the form asks again for it.
tick('net_admin');
worker.value = '8';
answer = {needs: ['net_admin'], volumes: ['other-data-p3']};
await fillNeeds();
assert.match(asked.at(-1), /[?&]worker_id=8(&|$)/, 'another box is asked for');
assert.match(box.innerHTML, /other-data-p3/, 'and its volumes are shown');
worker.value = '7';

// The account risk's line names the service and its terms, not another service's.
proxy.value = '5';
answer = {needs: ['account_risk'], volumes: [], name: 'Packetwave', risk_source: 'https://packetwave.example/terms'};
await fillNeeds();
assert.match(box.innerHTML, /Your Packetwave account may be suspended/, 'the account risk names its own service');
assert.match(box.innerHTML, /https:\/\/packetwave\.example\/terms/, 'and links its terms');
assert.doesNotMatch(box.innerHTML, /Honeygain/, 'never Honeygain\'s');

// Nothing to accept: Run is on at once and the panel says so.
proxy.value = '3';
answer = {needs: [], volumes: []};
await fillNeeds();
assert.equal(run.disabled, false, 'a service with no risks can run at once');
assert.equal(check.className, 'copy-check ok');

// The same service already leaves from this exit: a warning that never blocks Run.
page.set([{...sample(3), last_exit_ip: '192.0.2.50'}, sample(4), sample(5)], workers, {7: '192.0.2.10', 8: null});
answer = {needs: [], volumes: [], name: 'Mysterium', devices_per_ip: 1, same_exit: [{worker_id: 8, worker_name: 'nas', proxy_id: null}]};
await fillNeeds();
assert.match(box.innerHTML, /class="ipwarn"/, 'the same exit is named before Run');
assert.match(box.innerHTML, /nas/, 'with the box whose line already leaves from it');
assert.equal(run.disabled, false, 'and Run stays on: it is a warning');
assert.equal(check.className, 'copy-check warn');

// The worker knows the box's own IP and it differs from the exit: only then "another IP".
answer = {needs: [], volumes: []};
await fillNeeds();
assert.match(box.innerHTML, new RegExp(globalThis.t('fleet.copy.fact.device_other_ip').replace(/[.*+?^${}()|[\]\\]/g, '\\$&')), 'a known, different box IP says another IP');
worker.value = '8';
await fillNeeds();
assert.doesNotMatch(box.innerHTML, new RegExp(globalThis.t('fleet.copy.fact.device_other_ip').replace(/[.*+?^${}()|[\]\\]/g, '\\$&')), 'an unknown box IP never claims another IP');
worker.value = '7';

// A copy that exists: Run deploys it again, never a second one.
page.set([{...sample(3), copies: [{worker_id: 7, slug: 'mysterium', acknowledged: []}]}, sample(4), sample(5)], workers, {});
await fillNeeds();
assert.equal(run.textContent, globalThis.t('fleet.copy.deploy_again'), 'an existing copy is deployed again');

// A held cap refuses new copies: Run is off and the reason shows.
page.set([{...sample(3), cap: {capped_at: '2026-01-01T00:00:00', cap_reason: 'Cap of 5 GB reached'}}, sample(4), sample(5)], workers, {});
await fillNeeds();
assert.equal(run.disabled, true, 'a held cap keeps Run off');
assert.match(box.innerHTML, /Cap of 5 GB reached/);
page.set([sample(3), sample(4), sample(5)], workers, {});

// The owner ticks the last risk while a refresh of the same selection is out,
// and that refresh fails: the retry replaces the ticks, so Run must be off.
answer = {needs: ['net_admin', 'tun_device'], volumes: []};
await fillNeeds();
const failing = opened();
hold = failing;
const refresh = fillNeeds();
tick('net_admin');
tick('tun_device');
syncTicks();
assert.equal(run.disabled, false, 'the ticks alone turn Run on while the refresh is out');
failing.reject(new Error('worker offline'));
await refresh;
assert.match(box.innerHTML, /copy-needs-retry/, 'the failed refresh shows the retry');
assert.equal(run.disabled, true, 'a failed refresh leaves Run off, even with every risk ticked during it');
assert.equal(count.textContent, '', 'and the counter no longer says every risk is accepted');

// A refusal keeps Run off.
answer = {refusal: 'Storj needs inbound connections on a published port.'};
await fillNeeds();
assert.equal(run.disabled, true, 'a refused service cannot be run');

// An empty selection says what is missing and keeps Run off.
slug.value = '';
await fillNeeds();
assert.equal(run.disabled, true, 'no service picked keeps Run off');
assert.match(box.innerHTML, /class="say"/, 'and says what is missing');

// A worker change empties the service list while a lookup is out: its late answer is dropped.
for (const late of [o => o.resolve({needs: ['net_admin'], volumes: []}), o => o.reject(new Error('worker offline'))]) {
  slug.value = 'mysterium';
  hold = opened();
  const open = hold;
  const out = fillNeeds();
  slug.value = '';
  await fillNeeds();
  const cleared = box.innerHTML;
  late(open);
  await out;
  assert.equal(box.innerHTML, cleared, 'a late answer or failure for the old service leaves the cleared panel');
  assert.equal(run.disabled, true, 'Run stays as the empty selection left it');
}
console.log('Copy form: the ticks survive a refresh, Run waits for every tick, a failed lookup is shown with a retry.');

// ---- The copy list: the "reduced isolation" flag and Withdraw are for isolation ticks only ----
page.set([{...sample(3), name: 'Gate', copies: [
  {worker_id: 7, slug: 'honeygain', acknowledged: ['account_risk']},
  {worker_id: 7, slug: 'bitping', acknowledged: ['net_raw']},
]}], workers, {});
page.render();
const rows = listBox.innerHTML.split('<tr>').slice(1);
const honeygainRow = rows.find(r => r.includes('data-copy="3:7:honeygain"'));
const bitpingRow = rows.find(r => r.includes('data-copy="3:7:bitping"'));
assert.ok(honeygainRow && bitpingRow, 'both copies are listed');
assert.doesNotMatch(honeygainRow, /reduced isolation/, 'the account risk is no reduced isolation');
assert.match(honeygainRow, /data-cmd="remove"[^>]*>Remove</, 'and its copy is removed, not withdrawn');
assert.match(bitpingRow, /class="flag flag-warn"[^>]*>reduced isolation</, 'NET_RAW still shows the flag, with a style that exists');
assert.match(bitpingRow, /data-cmd="remove"[^>]*>Withdraw</, 'and Withdraw');
assert.doesNotMatch(listBox.innerHTML, /badge-warning/, 'the unstyled badge is gone');

// The empty state offers to add a proxy.
page.set([], workers, {});
page.render();
assert.match(listBox.innerHTML, /data-act="add-proxy"/);
console.log('Copy list: only isolation ticks show the flag and Withdraw.');
