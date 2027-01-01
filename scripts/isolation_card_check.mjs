// The result of the isolation check on a Fleet card: what each row claims for
// reports of a current worker and of one too old to say what it could not send.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import './i18n_stub.mjs';

const source = readFileSync('app/templates/fleet.html', 'utf8');
const from = source.indexOf('  function renderIsolation(r) {');
const to = source.indexOf('\n  }\n', from) + 4;
assert(from >= 0 && to > from);
const esc = s => String(s).replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
const renderIsolation = new Function('esc', 't', `${source.slice(from, to)}; return renderIsolation;`)(esc, globalThis.t);

// {row name: [state, tone, tooltip]} as the card shows them.
function rows(report) {
  const html = renderIsolation({status: 'isolated', ...report});
  const found = html.matchAll(/<span class="iso-target ([\w-]+)" title="([^"]*)"><span class="mono">([^<]*)<\/span> <span class="iso-state">([^<]*)</g);
  return Object.fromEntries([...found].map(([, tone, tip, name, state]) => [name, [state, tone, tip]]));
}

const ipv4 = [
  {address: '192.168.1.5:22', label: 'ssh', reachable: false},
  {address: '192.168.1.1:80', label: 'router', reachable: true},
];
const proven = {rule: 'host', range: 'this host', address: '172.18.0.1:9', reachable: false, proven: true};
const missed = {rule: 'cgnat', range: '100.64.0.0/10', address: '100.127.255.254:9', reachable: false, proven: false};
const v6 = {rule: 'ipv6-host', range: 'this host over IPv6', address: '[fe80::1%eth0]:9', optional: true};

const current = rows({
  groups: [
    {label: 'This host', targets: ipv4, not_tested: [{address: '[fd77::1]:22', label: 'ula'}]},
    {label: 'Your LAN', targets: [{address: '[fd77::2]:80', label: 'sent', reachable: false}], not_tested: []},
  ],
  fence: {backend: 'nft', ranges: [proven, missed], not_tested: [v6]},
});
assert.deepEqual(current['192.168.1.5:22'].slice(0, 2), ['blocked', 'iso-ok']);
assert.deepEqual(current['192.168.1.1:80'].slice(0, 2), ['reachable', 'iso-fail']);
assert.deepEqual(current['[fd77::1]:22'].slice(0, 2), ['not tested', 'iso-skip']);
assert.match(current['[fd77::1]:22'][2], /no way to send/);
assert.deepEqual(current['[fd77::2]:80'].slice(0, 2), ['blocked', 'iso-ok'], 'a sent IPv6 connect is still judged');
assert.deepEqual(current['this host'].slice(0, 2), ['dropped', 'iso-ok']);
assert.deepEqual(current['100.64.0.0/10'].slice(0, 2), ['not caught', 'iso-fail'], 'a sent connect still says it');
assert.deepEqual(current['this host over IPv6'].slice(0, 2), ['not tested: the earner has no IPv6', 'iso-skip']);

const onlyUntested = rows({groups: [], fence: {ranges: [], not_tested: [v6]}});
assert.equal(onlyUntested['this host over IPv6'][0], 'not tested: the earner has no IPv6');

const leak = rows({groups: [], fence: {ranges: [{...v6, reachable: true, proven: false}], not_tested: []}});
assert.deepEqual(leak['this host over IPv6'].slice(0, 2), ['not caught', 'iso-fail'], 'a real IPv6 leak stays red');

const old = rows({
  groups: [{label: 'This host', targets: [...ipv4,
    {address: '[fd77::1]:22', label: 'ula', reachable: false},
    {address: '[fd77::2]:22', label: 'leak', reachable: true}]}],
  fence: {backend: 'nft', ranges: [proven, missed, {...v6, reachable: false, proven: false}]},
});
assert.equal(old['192.168.1.5:22'][0], 'blocked');
assert.deepEqual(old['[fd77::1]:22'], ['unknown', 'iso-skip', 'ula. update this worker']);
assert.equal(old['[fd77::2]:22'][0], 'reachable');
assert.equal(old['100.64.0.0/10'][0], 'not caught');
assert.deepEqual(old['this host over IPv6'].slice(0, 2), ['unknown', 'iso-skip']);

console.log('The isolation card says "not tested" for what the earner could not send, and "unknown" for an old worker\'s IPv6 rows.');
