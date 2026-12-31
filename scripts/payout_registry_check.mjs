// Run the REAL payouts.html renderers and check what each payout state produces.
//
// CashPilot-luj tier 1. The registry distinguishes four states, and the whole
// value of the page is that they stay distinguishable on screen:
//
//   external + an address  -> show it
//   external + nothing     -> "Not set", and it is ACTIONABLE (money may be
//                             going nowhere)
//   internal               -> there is NO address, BY DESIGN
//   minted                 -> the container made a wallet the user has never seen
//   unknown                -> OUR gap in the catalog, never the user's mistake
//
// Collapsing "internal" into "not set" is the specific regression this guards.
// One is nothing to do; the other is a service earning into an address the user
// never supplied. They must not render alike.
//
// pytest cannot see any of this: the renderers live inside a <script> block in a
// Jinja template, and asserting that the template *contains* a string would only
// prove a literal is present, not which state produces it. So the functions are
// extracted and run for real, and the OUTPUT is inspected.
//
// No browser needed: these renderers build strings and touch no DOM.
//   node scripts/payout_registry_check.mjs
// Exits non-zero on any mismatch.
import {readFileSync} from 'node:fs';
import {runInNewContext} from 'node:vm';
import './i18n_stub.mjs';

const html = readFileSync('app/templates/payouts.html', 'utf8');

function extract(name, source = html) {
  const start = source.indexOf(`function ${name}(`);
  if (start < 0) throw new Error(`The page no longer defines ${name}() — this check is stale`);
  const i = source.indexOf('{', start);
  let depth = 0;
  for (let j = i; j < source.length; j++) {
    if (source[j] === '{') depth++;
    else if (source[j] === '}' && --depth === 0) return source.slice(start, j + 1);
  }
  throw new Error(`unbalanced braces reading ${name}()`);
}

// Evaluate the real esc/payoutAddressCell/payoutRow together, since they call
// one another. A stub for esc() here would let escaping break while this stayed
// green — exactly the failure these harnesses exist to catch.
const src = [extract('esc'), extract('payoutAddressCell'), extract('cashOutLink'), extract('balanceCell'), extract('receiptLine'), extract('receiptWhy'), extract('findingLine'), extract('criticalStateRow'), extract('backupBoxRow'), extract('exportForm'), extract('runsOnCell'), extract('stateCell'), extract('payoutRow')].join('\n');
// payoutRow reads the module-level _balances map, so give it an empty one --
// the balance cell is exercised directly below.
const {payoutAddressCell, payoutRow, cashOutLink, balanceCell, receiptLine, findingLine, criticalStateRow, exportForm, runsOnCell, stateCell} = new Function(
  `const _balances = {}; const _receipts = {}; const _findings = {}; ${src}; return {payoutAddressCell, payoutRow, cashOutLink, balanceCell, receiptLine, findingLine, criticalStateRow, exportForm, runsOnCell, stateCell};`
)();

let failures = 0;
function check(label, cond, detail) {
  if (cond) return;
  failures++;
  console.error(`FAIL: ${label}${detail ? `\n      ${detail}` : ''}`);
}

// ---------------------------------------------------------------------------
// The four states must be distinguishable from one another.
// ---------------------------------------------------------------------------
const external = payoutAddressCell({model: 'external', address: '0xabc123'});
const missing = payoutAddressCell({model: 'external', address: null});
const internal = payoutAddressCell({model: 'internal', address: null});
const minted = payoutAddressCell({model: 'minted', address: null});
const unknown = payoutAddressCell({model: 'unknown', address: null});

check('a resolved external address is shown', external.includes('0xabc123'), external);

check('an unset external address says "Not set"', /not set/i.test(missing), missing);

check(
  'internal does NOT render as "Not set" — nothing is missing',
  !/not set/i.test(internal),
  `internal rendered: ${internal}`
);
check('internal explains the balance is held', /held by the service/i.test(internal), internal);

// A box without an address must not hide that another box did not answer.
const both = payoutAddressCell({model: 'external', address: null, address_missing: true, address_unchecked: 'outside'});
check('"Not set" keeps "Not checked on every box" beside it', /not set/i.test(both) && /not checked on every box/i.test(both), both);
const onlyMissing = payoutAddressCell({model: 'external', address: null, address_missing: true, address_unchecked: null});
check('"Not set" alone claims no unchecked box', !/not checked/i.test(onlyMissing), onlyMissing);

check('minted does not claim an address', !/0x/.test(minted) && !/not set/i.test(minted), minted);
check('minted says the container generates one', /generates its own/i.test(minted), minted);

check('unknown is phrased as our gap', /not classified/i.test(unknown), unknown);
check('unknown is not an accusation', !/not set/i.test(unknown), unknown);

// All five states must be pairwise distinct strings, or the page is lying by
// omission somewhere.
const states = {external, missing, internal, minted, unknown};
for (const [a, av] of Object.entries(states)) {
  for (const [b, bv] of Object.entries(states)) {
    if (a < b) check(`"${a}" and "${b}" render differently`, av !== bv, `both: ${av}`);
  }
}

// The actionable state must be visually louder than the by-design ones.
check(
  'only the actionable state uses the warning class',
  missing.includes('payout-missing')
    && !internal.includes('payout-missing')
    && !minted.includes('payout-missing')
    && !unknown.includes('payout-missing'),
  `missing=${missing}\n      internal=${internal}`
);

// ---------------------------------------------------------------------------
// Row-level: urgency belongs to DEPLOYED services only.
// ---------------------------------------------------------------------------
const deployedMissing = payoutRow({slug: 'storj', name: 'Storj', model: 'external', address: null, address_missing: true, deployed: true});
const undeployedMissing = payoutRow({slug: 'storj', name: 'Storj', model: 'external', address: null, address_missing: true, deployed: false});

check('a deployed service with no address is flagged', deployedMissing.includes('payout-row-actionable'), deployedMissing);
check(
  'an UNDEPLOYED service with no address is NOT flagged — it is information, not a problem',
  !undeployedMissing.includes('payout-row-actionable'),
  undeployedMissing
);

// ---------------------------------------------------------------------------
// Escaping. The address comes out of a deployed container's environment.
// ---------------------------------------------------------------------------
const hostile = payoutRow({
  slug: 's', name: '<img src=x onerror=alert(1)>', model: 'external',
  address: '"><script>alert(1)</script>', address_missing: false, deployed: true,
});
check('a hostile name is escaped', !hostile.includes('<img src=x'), hostile);
check('a hostile address is escaped', !hostile.includes('<script>'), hostile);
check('the escaped form is still present', hostile.includes('&lt;script&gt;'), hostile);

// ---------------------------------------------------------------------------
// Negative controls. A control that PASSES means the check above it is wrong.
// ---------------------------------------------------------------------------
check(
  'CONTROL: internal must not accidentally satisfy the "shows an address" test',
  !internal.includes('0xabc123'),
  internal
);
check(
  'CONTROL: an absent model falls through to unknown, never to external',
  !/not set/i.test(payoutAddressCell({})) && /not classified/i.test(payoutAddressCell({})),
  payoutAddressCell({})
);

// ---------------------------------------------------------------------------
// The on-chain column (dv6 tier 2). Same rule, one level down.
// ---------------------------------------------------------------------------
const bKnown = balanceCell({state: 'known', amount: '1.5', symbol: 'ETH'});
const bZero = balanceCell({state: 'known', amount: '0', symbol: 'ETH'});
const bUnreachable = balanceCell({state: 'unreachable', detail: 'timeout'});
const bUnsupported = balanceCell({state: 'unsupported'});
const bInvalid = balanceCell({state: 'invalid'});
const bNone = balanceCell(undefined);

check('a known balance is shown with its symbol', bKnown.includes('1.5') && bKnown.includes('ETH'), bKnown);
check('a real zero balance IS shown as 0', bZero.includes('0'), bZero);

check(
  'THE ONE THAT MATTERS: unreachable does not render as a number',
  !/\d/.test(bUnreachable.replace(/[^>]*>/g, '')) && /could not check/i.test(bUnreachable),
  bUnreachable
);
check(
  'unreachable and a zero balance look different',
  bUnreachable !== bZero && !bUnreachable.includes('payout-balance"'),
  `unreachable=${bUnreachable}\n      zero=${bZero}`
);
check(
  'a row that was never queried is an em dash, not "could not check"',
  bNone.includes('&mdash;') && !/could not check/i.test(bNone),
  bNone
);
check('unsupported is also an em dash, not an error', bUnsupported.includes('&mdash;'), bUnsupported);
check('an invalid address says so', /not valid/i.test(bInvalid), bInvalid);

const bPending = balanceCell({state: 'known', amount: '2', symbol: 'BTC', pending: '0.01', source: 'mempool.space'});
const bSpending = balanceCell({state: 'known', amount: '2', symbol: 'BTC', pending: '-0.01'});
const bNothingPending = balanceCell({state: 'known', amount: '0', symbol: 'BTC', pending: '0'});
const bPrivate = balanceCell({state: 'unsupported', private: true, detail: 'Needs a private view key'});
const bDisabled = balanceCell({state: 'unsupported', detail: 'Turned off in the UI environment'});
const bSource = balanceCell({state: 'known', amount: '1', source: '"<host>'});

check('the confirmed amount stays separate from incoming funds', bPending.includes('2 BTC</span>') && bPending.includes('(+0.01 pending)'), bPending);
check('the confirmed amount names its source', bPending.includes('title="Read from mempool.space"'), bPending);
check('a pending spend keeps its sign', bSpending.includes('(&minus;0.01 pending)'), bSpending);
check('zero pending produces no pending label', !bNothingPending.includes('payout-pending'), bNothingPending);
check('a private chain explains why it is unreadable', bPrivate.includes('private chain') && bPrivate.includes('Needs a private view key'), bPrivate);
check('a disabled endpoint explains the dash', bDisabled.includes('&mdash;') && bDisabled.includes('Turned off'), bDisabled);
check('the source is escaped in the tooltip', bSource.includes('&quot;&lt;host&gt;') && !bSource.includes('<host>'), bSource);


check(
  'CONTROL: a hostile amount is escaped in the balance cell',
  !balanceCell({state: 'known', amount: '<script>x</script>', symbol: 'E'}).includes('<script>'),
  balanceCell({state: 'known', amount: '<script>x</script>', symbol: 'E'})
);

// ---------------------------------------------------------------------------
// Irreplaceable state (e8u). The catalog's own sentence is the warning.
// ---------------------------------------------------------------------------
const crit = criticalStateRow({
  slug: 'proxybase-xyz', name: 'ProxyBase Markets',
  critical_state: [{target: '/home/proxybase/.proxybase', holds: 'This volume IS the money.'}],
});
check('the volume path is shown', crit.includes('/home/proxybase/.proxybase'), crit);
check(
  "the catalog's SPECIFIC sentence survives, not a generic warning",
  crit.includes('This volume IS the money.'),
  crit
);
check('the service is named', crit.includes('ProxyBase Markets'), crit);

check(
  'CONTROL: a service with no critical state renders no list items',
  !criticalStateRow({slug: 'x', name: 'X', critical_state: []}).includes('<li>'),
  criticalStateRow({slug: 'x', name: 'X', critical_state: []})
);
check(
  'CONTROL: a missing critical_state does not throw or invent one',
  !criticalStateRow({slug: 'x', name: 'X'}).includes('<li>'),
  criticalStateRow({slug: 'x', name: 'X'})
);
check(
  'a hostile holds string is escaped',
  !criticalStateRow({slug: 'x', name: 'X', critical_state: [{target: '/t', holds: '<img src=x>'}]}).includes('<img src=x>'),
  'escaping failed'
);

// ---------------------------------------------------------------------------
// Backups (2026-10-31). The card is advice: each box says whether its backup is
// confirmed, in words, and offers the way to confirm it and the way back.
// ---------------------------------------------------------------------------
function withBox(box) {
  return criticalStateRow({slug: 'mysterium', name: 'Mysterium', critical_state: [{target: '/v', holds: 'h'}],
    backup: {confirmed: box.state === 'confirmed', boxes: [Object.assign({worker_id: 1, name: 'box-a', online: true, tracks_changes: true}, box)]}});
}
const none = withBox({state: 'none'});
check('an unconfirmed box offers "I have a backup"', none.includes('No backup confirmed') && none.includes('data-backup-action="confirm"'), none);
check('... and the download', none.includes('data-backup-action="export"') && none.includes('data-worker="1"'), none);
const done = withBox({state: 'confirmed', confirmed_at: '2026-10-31 09:00:00', method: 'manual'});
check('a confirmed box shows the date', done.includes('Backup confirmed 2026-10-31'), done);
check('... quietly, and can be undone', done.includes('payout-na') && !done.includes('payout-missing') && done.includes('data-backup-action="undo"'), done);
check('... and no longer asks to confirm', !done.includes('data-backup-action="confirm"'), done);
const viaExport = withBox({state: 'confirmed', confirmed_at: '2026-10-31 09:00:00', method: 'export'});
check('a downloaded backup says so', viaExport.includes('downloaded here'), viaExport);
const blind = withBox({state: 'confirmed', confirmed_at: '2026-10-31', tracks_changes: false});
check('a worker that cannot see changes says so', blind.includes('too old to notice a new volume'), blind);
const changed = withBox({state: 'changed', confirmed_at: '2026-05-01 09:00:00'});
check('a new volume asks again, naming the old date', changed.includes('volume changed since the backup of 2026-05-01') && changed.includes('data-backup-action="confirm"'), changed);
const expired = withBox({state: 'expired', confirmed_at: '2026-01-01'});
check('an old confirmation asks again', expired.includes('more than six months ago'), expired);
const recheck = withBox({state: 'recheck', confirmed_at: '2026-10-01'});
check('a confirmation from before the fingerprint asks once more', recheck.includes('Confirm it once more'), recheck);
const offline = withBox({state: 'none', online: false});
check('an offline box is marked', offline.includes('box-a (offline)'), offline);
const hostileBox = withBox({state: 'none', name: '<img src=x>', worker_id: '"><b>'});
check('a hostile box name or id is escaped', !hostileBox.includes('<img src=x>') && !hostileBox.includes('"><b>'), hostileBox);
check('CONTROL: no backup block when the service has none', !criticalStateRow({slug: 'x', name: 'X', critical_state: []}).includes('payout-backup-box'), 'none');
const form = exportForm('mysterium', 1);
check('the export form takes a passphrase or a public key, as a password field', form.includes('value="passphrase"') && form.includes('value="recipient"') && form.includes('type="password"'), form);
check('the export form asks for the passphrase twice', form.includes('name="secret_repeat"') && form.includes('Repeat the passphrase'), form);
check('the export form warns that a lost secret means a lost backup', form.includes('cannot be opened by anyone'), form);

// ---------------------------------------------------------------------------
// Set outside CashPilot, and where each service runs (2026-10-30). Mysterium
// and Anyone read "Not set" while both wallets were set on every box, and a
// row no box ran read "deployed".
// ---------------------------------------------------------------------------
const outside = payoutAddressCell({model: 'external', address: null, addresses: [], address_missing: false, address_unchecked: 'outside'});
check('a wallet set outside CashPilot and not read is "not checked"', outside.includes('Set outside CashPilot Club, not checked'), outside);
check('... and never "Not set"', !outside.includes('Not set'), outside);
const inApp = payoutAddressCell({model: 'external', address: null, addresses: [], address_missing: false, address_unchecked: 'app'});
check('a wallet linked in the provider app says so', inApp.includes("provider's app") && !inApp.includes('Not set'), inApp);
const read = payoutAddressCell({model: 'external', address: '0xaaa', addresses: [{address: '0xaaa', servers: ['bravo', 'charlie']}], address_missing: false, address_unchecked: null});
check('a wallet a box read back is shown', read.includes('0xaaa') && !read.includes('Not set'), read);
const differ = payoutAddressCell({model: 'external', address: null, addresses: [{address: '0xaaa', servers: ['charlie']}, {address: '0xbbb', servers: ['alpha']}], address_missing: false});
check('boxes with different wallets each show theirs with the box name', differ.includes('0xaaa') && differ.includes('0xbbb') && differ.includes('alpha'), differ);
const hostileAddr = payoutAddressCell({model: 'external', address: null, addresses: [{address: '"><img src=x>', servers: ['charlie']}, {address: '0xbbb', servers: ['<b>box</b>']}], address_missing: false});
check('a hostile address or box name in a multi-wallet row is escaped', !hostileAddr.includes('<img src=x>') && !hostileAddr.includes('"><') && !hostileAddr.includes('<b>box'), hostileAddr);
const recordGap = payoutAddressCell({model: 'external', address: null, addresses: [], address_missing: false, address_unchecked: 'record'});
check('a box with no deploy record to read says so', recordGap.includes('No deploy record') && !recordGap.includes('Not set'), recordGap);
const settingsGap = payoutAddressCell({model: 'external', address: null, addresses: [], address_missing: false, address_unchecked: 'settings'});
check('a pool address in Settings that could not be read says so, never "Not set"', settingsGap.includes('Saved in Settings, could not be read') && !settingsGap.includes('Not set'), settingsGap);
check('boxes that could not be read are not called "No box runs it"', runsOnCell({runs_on: [], recorded: true, runs_on_unknown: true}).includes('Could not read the boxes'), 'unknown');
check('a credentials-only row stays balance only when the boxes are unknown', stateCell({runs_on_unknown: true, tracked_only: true, recorded: true}).includes('balance only'), 'tracked');
const partlyMissing = payoutAddressCell({model: 'external', address: '0xaaa', addresses: [{address: '0xaaa', servers: ['charlie']}], address_missing: true, address_missing_on: ['alpha']});
check('a box whose record has no wallet is still "Not set", named', partlyMissing.includes('Not set on alpha'), partlyMissing);

const runs = runsOnCell({runs_on: [{name: 'charlie', status: 'running', online: true}, {name: 'bravo', status: 'exited', online: true}, {name: 'alpha', status: 'running', online: false}]});
check('runs on names every box', runs.includes('charlie') && runs.includes('bravo (exited)') && runs.includes('alpha (offline)'), runs);
const nowhere = runsOnCell({runs_on: [], recorded: true, tracked_only: false});
check('a recorded service no box runs says so', nowhere.includes('No box runs it'), nowhere);
check('its status is not "deployed"', stateCell({deployed: false, recorded: true}).includes('not running'), stateCell({deployed: false, recorded: true}));
check('CONTROL: a running one is deployed', stateCell({deployed: true, recorded: true}).includes('deployed'), stateCell({deployed: true}));
const balanceOnly = runsOnCell({runs_on: [], recorded: true, tracked_only: true});
check('a credentials-only row is not called broken', balanceOnly.includes('Not seen on any box') && !balanceOnly.includes('No box runs'), balanceOnly);
check('a hostile box name is escaped', !runsOnCell({runs_on: [{name: '<img src=x>', status: 'running', online: true}]}).includes('<img src=x>'), 'escaping failed');

// Run the page's DOMContentLoaded callback so this catches a missing initializer.
const payoutScript = html.match(/<script[^>]*>([\s\S]*?)<\/script>/)[1];
const appJs = readFileSync('app/static/js/app.js', 'utf8');
const partitionFiatCodes = new Function(`${extract('partitionFiatCodes', appJs)}; return partitionFiatCodes;`)();
const currencyOptions = ['USD'];
const fields = {
  start: {},
  end: {},
  currency: {value: 'USD', add(option) { currencyOptions.push(option.value); }},
  format: {value: 'cashpilot'},
};
const byId = {};
let onReady, onPreset;
let now = '2026-12-31T23:59:00Z';
const incomeForm = {
  elements: {namedItem(name) { return fields[name]; }},
  addEventListener(event, callback) { if (event === 'click') onPreset = callback; },
};
runInNewContext(payoutScript, {
  t: globalThis.t,
  document: {
    body: {dataset: {page: 'payouts'}},
    addEventListener(event, callback) { if (event === 'DOMContentLoaded') onReady = callback; },
    getElementById(id) { return byId[id] ||= {addEventListener() {}, dataset: {retentionDays: '400'}}; },
    querySelector(selector) { return selector === '.income-export-form' ? incomeForm : null; },
  },
  CP: {
    partitionFiatCodes,
    async api(path) {
      if (path === '/api/exchange-rates') return {fiat: {USD: 1, EUR: 0.9}};
      throw new Error('Payout registry is outside this check');
    },
  },
  Date: class extends Date {
    constructor() { super(now); }
  },
  Option: function Option(_label, value) { this.value = value; },
  localStorage: {getItem(key) { return key === 'cp-display-currency' ? 'EUR' : null; }},
});
onReady?.();
await new Promise(resolve => setImmediate(resolve));

check('income export loads EUR and selects the saved currency', currencyOptions.join(',') === 'USD,EUR' && fields.currency.value === 'EUR');
check('income export caps both dates at today in UTC on load', fields.start.max === '2026-12-31' && fields.end.max === '2026-12-31');
check('the Koinly months note stays hidden for the CashPilot CSV', byId['koinly-window-note']?.hidden === true, byId['koinly-window-note']);
now = '2027-01-01T00:01:00Z';
onPreset?.({target: {closest: () => ({dataset: {incomeRange: 'this'}})}});
check('this year fills the new year after UTC midnight', fields.start.value === '2027-01-01' && fields.end.value === '2027-01-01');
check('this year refreshes both date limits', fields.start.max === '2027-01-01' && fields.end.max === '2027-01-01');
now = '2027-01-02T00:01:00Z';
onPreset?.({target: {closest: () => ({dataset: {incomeRange: 'last'}})}});
check('last year fills the previous calendar year after UTC midnight', fields.start.value === '2026-01-01' && fields.end.value === '2026-12-31');
check('last year refreshes both date limits', fields.start.max === '2027-01-02' && fields.end.max === '2027-01-02');

// ---------------------------------------------------------------------------
// Receipts (CashPilot-l09j). A fact about the address, never an accusation,
// and only ever shown beside the address it is about.
{
  const A = 'bc1qexampleaddress';
  const seen = receiptLine({state: 'known', arrived: true, address: A}, A);
  check('a receipt says transfers have arrived', seen.includes('transfers have arrived'), seen);
  const none = receiptLine({state: 'known', arrived: false, address: A}, A);
  check('a complete empty history says nothing received yet', none.includes('nothing received yet') && !none.includes('payout-missing'), none);
  const noKey = receiptLine({state: 'no_key', address: A}, A);
  check('no key says not checked and names the variable', noKey.includes('receipts not checked') && noKey.includes('CASHPILOT_ETHERSCAN_API_KEY'), noKey);
  for (const state of ['unreachable', 'unsupported', 'invalid', 'some_future_state']) {
    const out = receiptLine({state, arrived: null, address: A, detail: 'x'}, A);
    check(`receipt state ${state} reads as not checked`, out.includes('receipts not checked') && !out.includes('nothing received yet'), out);
  }
  check('known without a boolean is not read as nothing', !receiptLine({state: 'known', arrived: null, address: A}, A).includes('nothing received yet'));
  check('an answer about another address is not shown', receiptLine({state: 'known', arrived: true, address: 'bc1qother'}, A) === '');
  check('a row with no single address shows nothing', receiptLine({state: 'known', arrived: true, address: A}, null) === '');
  check('a missing answer renders nothing', receiptLine(undefined, A) === '');
  const hostile = receiptLine({state: 'unreachable', address: A, detail: '"><img src=x onerror=alert(1)>', reason: '"><img src=x>'}, A);
  check('a hostile detail or reason never reaches the page', !hostile.includes('<img') && !hostile.includes('onerror'), hostile);
  const why = receiptLine({state: 'unreachable', address: A, detail: 'English only', reason: 'rate_limited'}, A);
  check('the reason is shown from the translations, not the English detail', why.includes(t('payouts.rcpt.why.rate_limited')) && !why.includes('English only'), why);
  // The fallback is checked against the English text itself, not through the
  // same lookup the page uses, so a lookup that returns its raw key fails here.
  const UNKNOWN = 'CashPilot Club could not tell whether anything arrived at this address.';
  for (const reason of [undefined, null, 'some_future_reason', 'toString', '__proto__', {toString: null}, ['rate_limited'], 42]) {
    let out;
    try {
      out = receiptLine({state: 'unreachable', address: A, reason}, A);
    } catch (err) {
      out = `threw ${err}`;
    }
    check(`an unknown reason (${typeof reason === 'object' ? JSON.stringify(reason) : reason}) reads as could not tell`, out.includes(UNKNOWN), out);
  }
  // A translation with an apostrophe must reach the title attribute escaped.
  const kaspa = receiptLine({state: 'unreachable', address: A, reason: 'kaspa_history'}, A);
  check('a reason text with a quote is escaped in the tooltip', kaspa.includes('Kaspa&#39;s explorer') && !kaspa.includes("Kaspa's"), kaspa);
}

// The overdue warning (CashPilot-ftrt): the one judgement the page makes, shown
// only beside its own address and only with a real number of days.
{
  const A = 'bc1qexampleaddress';
  const f = {address: A, held_days: 9, minimum: '0.01048576', currency: 'BTC'};
  const out = findingLine(f, A);
  check('an overdue payout is shown as a warning with its days', out.includes('payout looks overdue (9 days)') && out.includes('payout-missing'), out);
  check('the tooltip names the minimum, the unit and the days', out.includes('0.01048576 BTC payout minimum for 9 days'), out);
  check('one day reads in the singular', findingLine({...f, held_days: 1}, A).includes('(1 day)'));
  check('a warning about another address is not shown', findingLine({...f, address: 'bc1qother'}, A) === '');
  check('a row with no single address shows no warning', findingLine(f, null) === '');
  check('no warning renders nothing', findingLine(undefined, A) === '');
  for (const days of [0, -3, NaN, Infinity, '9', null, undefined]) {
    check(`held_days ${String(days)} shows no warning`, findingLine({...f, held_days: days}, A) === '');
  }
  const hostile = findingLine({...f, minimum: '"><img src=x onerror=alert(1)>', currency: '<b>x</b>'}, A);
  check('a hostile minimum or unit never reaches the page', !hostile.includes('<img') && !hostile.includes('<b>'), hostile);
}

// The receipts request: failure shows a notice with Retry, success hides it,
// and an older request that ends late changes nothing.
{
  const notice = {style: {display: 'none'}};
  let filled = 0;
  const pending = [];
  const ctx = {
    document: {getElementById: (id) => (id === 'payout-receipts-failed' ? notice : null)},
    CP: {api: () => new Promise((resolve, reject) => pending.push({resolve, reject}))},
    fillBalanceCells: () => { filled++; },
    _receipts: {},
  };
  const page = (() => {
    const pre = html.slice(html.indexOf('var _receiptsRequest'), html.indexOf('async function loadReceipts'));
    return runInNewContext(`(function () { var _receipts = {}; var _findings = {}; ${pre} async ${extract("loadReceipts")} return {loadReceipts, get receipts() { return _receipts; }, get findings() { return _findings; }}; })()`, ctx);
  })();
  const settle = () => new Promise((r) => setImmediate(r));

  let p = page.loadReceipts(); pending.shift().reject(new Error('down')); await p; await settle();
  check('a failed receipts request shows the notice', notice.style.display === '', JSON.stringify(notice));
  p = page.loadReceipts(); pending.shift().reject(new Error('down')); await p; await settle();
  check('a second failure keeps the notice', notice.style.display === '');
  p = page.loadReceipts(); pending.shift().resolve({receipts: {x: {state: 'known'}}, findings: {x: {held_days: 8}}}); await p; await settle();
  check('a later success hides the notice and fills the rows', notice.style.display === 'none' && filled === 1 && 'x' in page.receipts);
  check('the warnings arrive with the receipts', 'x' in page.findings);
  p = page.loadReceipts(); pending.shift().reject(new Error('down')); await p; await settle();
  check('a failed refresh takes the warnings down and redraws', Object.keys(page.findings).length === 0 && 'x' in page.receipts && filled === 2);
  p = page.loadReceipts(); pending.shift().resolve({receipts: {x: {state: 'known'}}, findings: {}}); await p; await settle();

  const older = page.loadReceipts();
  const newer = page.loadReceipts();
  const [first, second] = [pending.shift(), pending.shift()];
  second.resolve({receipts: {y: {state: 'known'}}}); await newer; await settle();
  first.reject(new Error('late')); await older; await settle();
  check('an older request that fails late does not bring the notice back', notice.style.display === 'none', JSON.stringify(notice));
  check('the newer answer stays', 'y' in page.receipts && filled === 4);

  const retry = html.match(/getElementById\('payout-receipts-retry'\)[\s\S]{0,120}addEventListener\('click', loadReceipts\)/);
  check('the Retry button runs the receipts request again', Boolean(retry));
}

// F63: a balance-only row (credentials, nothing deployed) was listed under
// "Deployed" while the Deployed count beside it said 0. Run the real
// applyFilter() and see which table each row lands in.
{
  const nodes = {};
  const node = id => (nodes[id] = nodes[id] || {id, value: '', innerHTML: '', textContent: '', hidden: false, open: false});
  const applyFilter = new Function('document', 't', `
    var _entries = arguments[2], _balances = {}, _receipts = {}, _findings = {}, _restOpenBeforeFilter = null;
    ${src}; ${extract('renderTable')}; ${extract('applyFilter')}; return applyFilter;`);
  const entries = [
    {slug: 'honeygain', name: 'Honeygain', deployed: false, recorded: true, tracked_only: true, runs_on: []},
    {slug: 'earnapp', name: 'EarnApp', deployed: true, recorded: true, tracked_only: false, runs_on: [{name: 'a', status: 'running', online: true}]},
    {slug: 'repocket', name: 'Repocket', deployed: false, recorded: true, tracked_only: false, runs_on: []},
    {slug: 'grass', name: 'Grass', deployed: false, recorded: false, tracked_only: false, runs_on: []},
  ];
  applyFilter({getElementById: node}, globalThis.t, entries)();
  const top = node('payout-table-container').innerHTML;
  const fold = node('payout-rest-container').innerHTML;
  check('a deployed service leads', top.includes('data-slug="earnapp"'), top);
  check('a recorded service no box runs stays up top, to be fixed', top.includes('data-slug="repocket"'), top);
  check('a balance-only row is not listed under Deployed', !top.includes('data-slug="honeygain"'), top);
  check('it is listed with the services not deployed', fold.includes('data-slug="honeygain"'), fold);
  check('the fold counts it', node('payout-rest-count').textContent === '2', node('payout-rest-count').textContent);
}

if (failures) {
  console.error(`\n${failures} payout-registry render check(s) failed`);
  process.exit(1);
}
console.log('payout registry render checks passed');
