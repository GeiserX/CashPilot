// Run the REAL fleet.html link renderers (docs/fleet-transport.md, sections 7 and 8) on every
// state the server can send, and check what the row says and which buttons it offers.
//   node scripts/fleet_link_check.mjs
// Exits non-zero on any mismatch.
import {readFileSync} from 'node:fs';

const html = readFileSync('app/templates/fleet.html', 'utf8');
const start = html.indexOf('// How the worker is linked to this server');
const end = html.indexOf("let rows = '';", start);
if (start < 0 || end < 0) throw new Error('fleet.html no longer renders the link of a worker');
const messages = JSON.parse(readFileSync('app/i18n/en.json', 'utf8'));
const t = (key, values = {}) => {
  if (!(key in messages)) throw new Error(`no such message: ${key}`);
  return messages[key].replace(/\{(\w+)\}/g, (_, name) => values[name] ?? `{${name}}`);
};
const esc = s => String(s).replace(/[&<>"']/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'}[c]));
const flag = (cls, title, text) => `[${text}]`;
const render = (link, {owner = true, open = true, port = 8443} = {}) => {
  const {linkFlag, linkLines, linkButtons} = new Function(
    't', 'esc', 'brk', 'flag', '_isOwner', '_fleetOpen', '_fleetPort', '_serverPort',
    `${html.slice(start, end)}; return {linkFlag, linkLines, linkButtons};`,
  )(t, esc, esc, flag, owner, open, port || 8443, port);
  const w = {id: 7, name: 'box <1>', link};
  return {flag: linkFlag(w), lines: linkLines(w), buttons: linkButtons(w)};
};

const [ID, NEW] = ['a'.repeat(64), 'b'.repeat(64)];
const seen = {presented_id: NEW, approved: false, taken_by: null};
const back = {can_unpair: true};
// [link, options, badge, text the row must hold, buttons]
const cases = [
  [undefined, {}, '', '', ''],
  [{state: 'legacy', id: null}, {}, '[Legacy (unpinned HTTP)]', '', ''],
  [{state: 'legacy', id: null}, {open: false}, '[Not pinned: port 8443 closed]', '', ''],
  // CASHPILOT_FLEET_PORT is off or not valid, so there is no port to name.
  [{state: 'legacy', id: null}, {open: false, port: ''}, '[Not pinned: port closed]', '', ''],
  [{state: 'closed', id: null}, {open: false, port: ''}, '[Not pinned: port closed]', 'Add a box, on this page, shows why', ''],
  // Set up for the pinned link, but still on plain HTTP: the row itself says why and what to do.
  [{state: 'closed', id: null}, {}, '[Not pinned: port 8443 closed]', 'so it reports over plain HTTP. Publish port 8443', ''],
  [{state: 'closed', id: null}, {open: false}, '[Not pinned: port 8443 closed]', 'The fleet port of this server is not open', ''],
  [{state: 'no_key_pair', id: null}, {}, '[Not pinned: no key pair]', 'cannot read or write its key files', ''],
  [{state: 'no_fleet_url', id: null}, {}, '[Legacy (unpinned HTTP)]', 'add the CASHPILOT_UI_KEY and CASHPILOT_UI_FLEET_URL lines', ''],
  [{state: 'waiting', id: null, ...seen}, {}, '[Legacy (unpinned HTTP): not paired yet]', NEW, 'pair'],
  [{state: 'waiting', id: null, ...seen}, {owner: false}, '[Legacy (unpinned HTTP): not paired yet]', NEW, ''],
  [{state: 'waiting', id: null, ...seen, ...back, approved: true}, {}, '[Legacy (unpinned HTTP): not paired yet]', 'Approved', 'unpair'],
  // The worker stopped reporting after Pair, so its id is no longer shown.
  [{state: 'legacy', id: null, ...back, approved: true}, {}, '[Legacy (unpinned HTTP)]', 'Approved', 'unpair'],
  // An enrolment that was never finished: the server takes only its key pair, and it does not report.
  [{state: 'legacy', id: null, ...back}, {}, '[Legacy (unpinned HTTP)]', '', 'unpair'],
  // The approval is for another id than the one that shows up now.
  [{state: 'waiting', id: null, ...seen, ...back}, {}, '[Legacy (unpinned HTTP): not paired yet]', NEW, 'pair unpair'],
  [{state: 'waiting', id: null, ...seen, taken_by: 'b&b'}, {}, '[Legacy (unpinned HTTP): not paired yet]', 'belongs to b&amp;b', ''],
  [{state: 'unknown', id: null, ...seen}, {}, '[Pinned on the worker only]', NEW, 'pair'],
  [{state: 'pinned', id: ID, ...back}, {}, '[Pinned]', ID, 'unpair'],
  [{state: 'pinned', id: ID, ...back, copy_from: '192.0.2.9'}, {}, '[Pinned]', '192.0.2.9', 'unpair'],
  [{state: 'plain_again', id: ID, ...back}, {}, '[Pinned: plain HTTP refused]', 'Back to Legacy', 'unpair'],
  [{state: 'new_key', id: ID, ...seen, ...back}, {}, '[Another key pair]', NEW, 'pair unpair'],
];
let failed = 0;
for (const [link, options, badge, text, buttons] of cases) {
  const got = render(link, options);
  const found = [...got.buttons.matchAll(/btn-link-(\w+)/g)].map(m => m[1]).join(' ');
  const problems = [];
  if (got.flag !== badge) problems.push(`the badge is ${got.flag}`);
  if (!got.lines.includes(text)) problems.push(`the row lacks "${text}": ${got.lines}`);
  if (found !== buttons) problems.push(`the buttons are "${found}", not "${buttons}"`);
  // Pair names the id that the row shows, never another one.
  if (found.startsWith('pair') && !got.buttons.includes(`data-endpoint-id="${NEW}"`)) problems.push('Pair carries no id');
  if (/<1>/.test(got.buttons)) problems.push('the name is not escaped');
  for (const problem of problems) { failed++; console.error(`${JSON.stringify(link)}: ${problem}`); }
}
// A worker that is not set up for the link, as after an update from 4.0, gets no warning in its row.
if (render({state: 'legacy', id: null}).lines) { failed++; console.error('a Legacy worker got a warning'); }
console.log(`${cases.length} link states, ${failed} problem(s)`);
process.exit(failed ? 1 : 0);
