// A catalog `pattern` reaches the browser and stops a wrong value before the
// deploy request, in both forms that build env fields (the wizard and the
// service detail page). Browser-free: the functions are lifted out of app.js
// and run against stand-ins, the way currency_check.mjs does it.
import './i18n_stub.mjs';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const src = readFileSync('app/static/js/app.js', 'utf8');
const escapeHtml = value => String(value).replaceAll('&', '&amp;').replaceAll('"', '&quot;');
const grab = name => {
  const offset = src.search(new RegExp(`  (?:async )?function ${name}\\(`));
  assert.ok(offset >= 0, name);
  const rest = src.slice(offset);
  const next = rest.search(/\n  (?:async )?function /);
  return next >= 0 ? rest.slice(0, next) : rest;
};
// Every function app.js defines at its top level. A lifted function that calls
// one of them needs it loaded too, or stubbed as a parameter.
const appFunctions = new Set([...src.matchAll(/\n  (?:async )?function ([\w$]+)\(/g)].map(m => m[1]));
// Build the last of `names` from app.js, with the other names loaded beside it
// and `params` as stand-ins. `unreached` names helpers on paths these checks
// never take; each becomes a stand-in that throws if it is called. Refuse to run when the code calls an app.js
// function that is neither loaded nor a stand-in: otherwise a template that
// starts calling a new helper fails later as a bare ReferenceError.
const lift = (params, names, prelude = '', unreached = []) => {
  const stubs = unreached.map(name => `const ${name} = () => { throw new Error('${name} is not loaded'); };`);
  prelude = [...stubs, prelude].join('\n');
  const code = `${prelude}\n${names.map(grab).join('\n')}`;
  const declared = new Set([...names, ...params,
    ...[...prelude.matchAll(/\b(?:const|let|function)\s+([\w$]+)/g)].map(m => m[1])]);
  const missing = [...new Set([...code.matchAll(/(?<![.\w$])([\w$]+)\s*\(/g)].map(m => m[1]))]
    .filter(name => appFunctions.has(name) && !declared.has(name));
  assert.deepEqual(missing, [],
    `${names.at(-1)} calls app.js helper(s) the check does not load: ${missing.join(', ')}. `
    + 'Add each to the names lift() loads, or pass a stand-in as a parameter.');
  return new Function(...params, `${code}\nreturn ${names.at(-1)};`);
};

const fillDeployRisk = lift(['api', 'escapeHtml'], ['webLink', 'citationLink', 'fillDeployRisk'])(
  async () => ({
    mining: { dev_fee_percent: 0, dev_fee_source: 'https://example.com/?a=1&b=2', pool_fee_note: '<untrusted>' },
  }),
  value => escapeHtml(value).replaceAll('<', '&lt;').replaceAll('>', '&gt;'),
);
const riskBody = { innerHTML: '' };
const riskCard = { dataset: { slug: 'xmrig' }, style: { display: 'none' }, querySelector: () => riskBody };
await fillDeployRisk(riskCard);
assert.equal(riskCard.style.display, '');
assert.match(riskBody.innerHTML, /Miner fee: 0% of hashing time/);
assert.match(riskBody.innerHTML, /&lt;untrusted&gt;/);
assert.match(riskBody.innerHTML, /https:\/\/example.com\/\?a=1&amp;b=2/);
assert.match(riskBody.innerHTML, /CashPilot Club lists tracked pool balances as accrued/);
console.log('A miner shows its fee, source and pool note before deploy.');

const fillInternalRisk = lift(['api', 'escapeHtml'], ['webLink', 'citationLink', 'fillDeployRisk'])(
  async () => ({
    mining: { dev_fee_percent: 0, dev_fee_source: 'https://example.com/', payout_model: 'internal' },
  }),
  escapeHtml,
);
const internalBody = { innerHTML: '' };
await fillInternalRisk({ dataset: { slug: 'kryptex-pearl' }, style: {}, querySelector: () => internalBody });
assert.match(internalBody.innerHTML, /keeps your balance in its account until you request a withdrawal/);
assert.doesNotMatch(internalBody.innerHTML, /Payouts arrive in your wallet/);
console.log('A pool that holds the balance does not promise wallet payouts.');

const failedRisk = lift(['api', 'escapeHtml', 'console'], ['webLink', 'citationLink', 'fillDeployRisk'])(
  async () => { throw new Error('unavailable'); }, escapeHtml, {warn() {}},
);
const failedBody = {innerHTML: ''};
const failedCard = {dataset: {slug: 'sample'}, style: {display: 'none'}, querySelector: () => failedBody};
test('a failed risk request leaves a visible warning', async () => {
  await failedRisk(failedCard);
  assert.equal(failedCard.style.display, '');
  assert.match(failedBody.innerHTML, /deploy-risk-unknown/);
  assert.match(failedBody.innerHTML, /Could not check deployment risks/);
});

test('network advice is only for a service that runs in Docker', async () => {
  const advice = {attribution: {headline: 'Traffic notice'}, isolation: {summary: 'Use a bridge'}};
  const shown = async (dataset, risk) => {
    const body = {innerHTML: ''};
    const card = {dataset: {slug: 'sample', ...dataset}, style: {display: 'none'}, querySelector: () => body};
    await lift(['api', 'escapeHtml', 'console'], ['webLink', 'citationLink', 'fillDeployRisk'])(
      async () => { if (!risk) throw new Error('unavailable'); return risk; }, escapeHtml, {warn() {}},
    )(card);
    return card.style.display === 'none' ? '' : body.innerHTML;
  };
  assert.match(await shown({}, advice), /Traffic notice[^]*Use a bridge/);
  assert.equal(await shown({noImage: ''}, advice), '');
  assert.equal(await shown({noImage: ''}, null), '', 'no warning about risks that do not apply');
  const miner = await shown({noImage: ''}, {...advice, mining: {dev_fee_percent: 1, payout_model: 'internal'}});
  assert.match(miner, /Miner fee: 1%/);
  assert.doesNotMatch(miner, /Traffic notice|Use a bridge/);
});

const warnings = [];
const confirmPreflight = lift(['api', '_instancesFor', 'askConfirm'], ['_confirmPreflight'])(
  async () => ({ blocking: false, findings: [
    { verdict: 'check_these', message: 'Routine advice' },
    { verdict: 'check_these', kind: 'hosting_note', message: 'Check your hosting terms.' },
  ] }),
  () => undefined,
  async ({ text }) => { warnings.push(text); return true; },
);
assert.equal(await confirmPreflight('xmrig', [1]), true);
assert.equal(warnings.length, 1);
assert.match(warnings[0], /Check your hosting terms/);
assert.doesNotMatch(warnings[0], /Routine advice/);
console.log('The deploy confirmation shows the hosting terms and lets the user proceed.');

const partialWarnings = [];
const requested = [];
const confirmPartialPreflight = lift(['api', '_instancesFor', 'askConfirm', 'console'], ['_confirmPreflight'])(
  async path => {
    const params = new URL(path, 'https://example.com').searchParams;
    requested.push(params);
    if (params.get('worker_id') === '1') throw new Error('unavailable');
    return {findings: [{verdict: 'will_earn_nothing', message: 'Box 2 would earn nothing.'}]};
  },
  (_slug, id) => id === 2 ? 3 : undefined,
  async ({text}) => { partialWarnings.push(text); return false; },
  {warn() {}},
);
test('a warning from the available box reaches the user', async () => {
  assert.equal(await confirmPartialPreflight('sample', [1, 2]), false);
  assert.match(partialWarnings[0], /Box 2 would earn nothing/);
  assert.deepEqual(requested.map(params => params.get('planned')), ['1,2', '1,2']);
  assert.equal(requested[1].get('instances'), '3');
  assert.equal(await confirmPartialPreflight('sample', [1]), true, 'total preflight outage keeps the advisory flow');
  assert.equal(await confirmPartialPreflight('sample', []), true, 'no boxes means no warnings');
  assert.equal(partialWarnings.length, 1);
});

test('a pending preflight request cannot stall the other findings', async () => {
  const notices = [];
  const assess = lift(['api', '_instancesFor', 'askConfirm', 'console', 'AbortSignal'], ['_confirmPreflight'])(
    async (path, {signal} = {}) => {
      const id = new URL(path, 'https://example.com').searchParams.get('worker_id');
      if (id === '1') throw new Error('unavailable');
      if (id === '2') return {findings: [{verdict: 'will_earn_nothing', message: 'Box 2 would earn nothing.'}]};
      return new Promise((_, reject) => signal?.addEventListener('abort', () => reject(signal.reason)));
    },
    () => undefined,
    async ({text}) => { notices.push(text); return false; },
    {warn() {}},
    {timeout: ms => {
      assert.equal(ms, 5000);
      const controller = new AbortController();
      queueMicrotask(() => controller.abort());
      return controller.signal;
    }},
  );
  const pending = assess('sample', [1, 2, 3]);
  const result = await Promise.race([pending, new Promise(resolve => setImmediate(() => resolve('stalled')))]);
  assert.equal(result, false);
  assert.match(notices[0], /Box 2 would earn nothing/);
});

test('preflight assesses the counts the caller passes, not the form', async () => {
  const sent = [];
  const assess = lift(['api', '_instancesFor', 'askConfirm'], ['_confirmPreflight'])(
    async path => { sent.push(new URL(path, 'https://example.com').searchParams.get('instances')); return {}; },
    () => 9,
    async () => true,
  );
  assert.equal(await assess('sample', [1, 2], new Map([[1, 2], [2, undefined]])), true);
  assert.deepEqual(sent, ['2', null]);
});

test('an Instances edit during preflight does not change the deployed count', async () => {
  let typed = 2;
  const assessed = [];
  const sent = [];
  const run = lift(['document', 'api', 'toast', '_confirmPreflight', 'wizardState', '_imageChoice',
    '_instancesFor', '_showDeviceLink', '_routeChoice', '_confirmDeviceRenames'], ['_applyDeployAnswer', '_deployToWorkers'],
    'const _walletRequest = () => undefined;\nconst _routeAcks = () => [];\nconst dropSignupLinks = () => {};\nconst refreshAccountLinks = () => {};', ['_walletBox', 'showWalletPhrase'])(
    {getElementById: () => null, querySelectorAll: () => []},
    async (_path, {body}) => { sent.push(body.instances); return {}; },
    () => {},
    async (_slug, ids, counts) => { assessed.push(ids.map(id => counts?.get(id))); typed = 5; return true; },
    {deployed: []}, () => undefined, () => typed, () => {}, () => undefined,
    async () => { typed = 7; return false; },
  );
  await run('sample', [1, 2]);
  assert.deepEqual(assessed, [[2, 2]]);
  assert.deepEqual(sent, [2, 2]);
});

// A secret field with a pattern renders the pattern and asks the browser for
// a new secret, never a saved one; a plain field renders neither.
const render = lift(
  ['escapeHtml', '_isOwner'],
  ['isIdentityField', 'identityPickButton', 'onlineDeployWorkers', 'workerCopies', 'runsOn', '_skipRemoveAdvice', '_changeSettingHint', 'envInputFields'],
  'const _detailSvc = null;\nconst _detailWorkers = [];\nconst _setupServices = new Map();\nconst _NO_REMOVE_ADVICE_SLUGS = new Set();',
  ['walletSeedField'],
)(escapeHtml, true);
const envs = [
  { key: 'API_KEY', label: 'API key', secret: true, required: true, pattern: '[a-f0-9-]+' },
  { key: 'EMAIL', label: 'Email', secret: false, required: true },
];
for (const withId of [true, false]) {
  const html = render({ slug: 'svc' }, envs, { withId });
  assert.match(html, /type="password"[^>]*autocomplete="new-password"[^>]*pattern="\[a-f0-9-\]\+"/s);
  assert.match(html, /data-key="API_KEY"/);
  const email = html.match(/<input[^>]*data-key="EMAIL"[^>]*>/s)[0];
  assert.doesNotMatch(email, /autocomplete|pattern=/);
}
console.log('A patterned secret field carries its pattern and autocomplete="new-password" in both forms.');

const minerInput = render({ slug: 'xmrig', mining: {} }, [
  { key: 'POOL_URL', label: 'Pool', default: 'example.com:9000', required: true },
]);
assert.match(minerInput, /placeholder="example.com:9000"\s+value=""/);
assert.doesNotMatch(minerInput, /\srequired(?:\s|>)/);
console.log('A miner default is a blank suggestion until the user enters it.');

// The deploy handler: an invalid typed value is reported and nothing is sent,
// not even the preflight; a valid value is trimmed; a blank required field is
// still refused; a blank optional patterned field passes through untouched.
let inputs = [];
let reports = 0;
let preflights = 0;
let toasts = 0;
const requests = [];
const document = { getElementById: () => null, querySelectorAll: () => inputs };
let deployAnswer = {};
let answers = [];
const api = async (...args) => { requests.push(args); return answers.shift() ?? deployAnswer; };
const shownLinks = [];
// _imageChoice, _instancesFor and _routeChoice read the form's Advanced box,
// Instances box and Route box; undefined is "unchanged", so the request body is
// the env alone. _confirmDeviceRenames asks before a redeploy renames a
// provider device; renameAnswer is what the user clicks.
let renameAnswer = false;
const deploy = lift(['document', 'api', 'toast', '_confirmPreflight', 'wizardState', '_imageChoice', '_instancesFor', '_showDeviceLink', '_routeChoice', '_confirmDeviceRenames'],
  ['_applyDeployAnswer', '_deployToWorkers'], 'const _walletRequest = () => undefined;\nconst _routeAcks = () => [];\nconst dropSignupLinks = () => {};\nconst refreshAccountLinks = () => {};', ['_walletBox', 'showWalletPhrase'])(document, api, () => { toasts++; },
  async () => { preflights++; return true; }, { deployed: [] }, () => undefined, () => undefined,
  (slug, statusEl, links) => shownLinks.push(links), () => undefined, async () => renameAnswer);
const input = (key, value, { valid, required }) => ({ value, required, pattern: '[a-f0-9-]+',
  dataset: { key }, style: {}, checkValidity: () => valid, reportValidity: () => { reports++; } });

inputs = [input('API_KEY', 'account-password', { valid: false, required: true })];
await deploy('svc', [1]);
assert.equal(reports, 1, 'an invalid value is reported to the user');
assert.equal(preflights, 0, 'no preflight for an invalid value');
assert.equal(requests.length, 0, 'no request for an invalid value');

inputs = [input('API_KEY', '', { valid: false, required: true })];
await deploy('svc', [1]);
assert.equal(requests.length, 0, 'a blank required field is still refused');
assert.equal(toasts, 1, 'and the user is told');

inputs = [input('API_KEY', ' 12345678-1234-4abc-8def-123456789abc ', { valid: true, required: true })];
await deploy('svc', [1]);
assert.equal(preflights, 1);
assert.equal(requests.length, 1);
assert.equal(requests[0][1].body.env.API_KEY, '12345678-1234-4abc-8def-123456789abc', 'a valid value is sent trimmed');

inputs = [input('UI_ADDRESS', '', { valid: false, required: false })];
await deploy('svc', [1]);
assert.equal(requests.length, 2, 'a blank optional patterned field never blocks the deploy');
assert.equal(requests[1][1].body.env.UI_ADDRESS, '');
console.log('An invalid typed value stops before preflight; valid values go out trimmed; blanks keep their old meaning.');

// A declined rename sends no rename flag; an accepted one sends it on the
// deploy of every worker in the batch.
assert.equal(requests[1][1].body.rename_devices, undefined, 'a declined rename keeps the device name');
renameAnswer = true;
inputs = [input('API_KEY', '12345678-1234-4abc-8def-123456789abc', { valid: true, required: true })];
await deploy('svc', [1, 2]);
assert.equal(requests.length, 4);
assert.equal(requests[2][1].body.rename_devices, true, 'an accepted rename is sent');
assert.equal(requests[3][1].body.rename_devices, true, 'to every worker in the deploy');
renameAnswer = false;
requests.length = 2;
console.log('A device rename is sent only after the user accepts it, to every worker in the deploy.');

// A deploy whose answer carries a device_link shows the step once per id, even
// when two workers report the same one; an answer without it shows nothing.
const link = { id: 'sdk-node-' + 'a'.repeat(32), url: 'https://earnapp.com/r/x', steps: 'Open this link.' };
deployAnswer = { status: 'deployed', device_link: link };
inputs = [input('API_KEY', '12345678-1234-4abc-8def-123456789abc', { valid: true, required: true })];
shownLinks.length = 0;
await deploy('svc', [1, 2]);
assert.deepEqual(shownLinks.at(-1), [link], 'the step is shown with the id from the deploy answer');
answers = [
  { status: 'deployed', device_link: { ...link, id: 'dev-a' } },
  { status: 'deployed', device_link: { ...link, id: 'dev-b' } },
];
await deploy('svc', [1, 2]);
assert.deepEqual(shownLinks.at(-1).map(l => l.id).sort(), ['dev-a', 'dev-b'], 'each worker device id is shown');
deployAnswer = { status: 'deployed' };
await deploy('svc', [1]);
assert.deepEqual(shownLinks.at(-1), [], 'no device_link, nothing to link');

// The step itself: the id, a copy button and the link, after the status row.
let inserted = '';
const docStub = { getElementById: () => null };
const show = lift(['document', 'escapeHtml', '_deviceLinkUrls'], ['hasReferral', 'webLink', 'accountLink', '_showDeviceLink'])(docStub, escapeHtml, new Map());
show('earnapp', { parentElement: { insertAdjacentHTML: (where, html) => { inserted = `${where}|${html}`; } } }, [link]);
assert.match(inserted, /^afterend\|/);
assert.match(inserted, /Link this device to your account/);
assert.match(inserted, new RegExp(`data-action="copyText" data-a1="${link.id}"`));
assert.match(inserted, /href="https:\/\/earnapp.com\/r\/x"/);
// A device the deploy already added to the account asks for nothing.
show('proxyrack', { parentElement: { insertAdjacentHTML: (where, html) => { inserted = html; } } }, [{ ...link, registered: true }]);
assert.match(inserted, /Added to your account/);
assert.doesNotMatch(inserted, /Link this device|Open link/);
console.log('A deploy that returns a device_link shows the link step with the id, a copy button and the link.');

// The server leaves the address empty when it cannot tell that the service is in
// use. The next read that can tell puts the link back, from the catalog's address.
{
  const urls = new Map();
  const items = [];
  const box = { querySelectorAll: () => items };
  const row = { insertAdjacentHTML: () => {} };
  const load = (names, doc) => lift(['document', 'escapeHtml', '_deviceLinkUrls'],
    ['hasReferral', 'webLink', 'accountLink', ...names])(doc, escapeHtml, urls);
  const draw = load(['_showDeviceLink'], { getElementById: () => null });
  const reconcile = load(['_reconcileDeviceLink'], { getElementById: () => box });
  // One drawn device: its id and the link button it has now.
  const item = id => {
    const el = { dataset: { deviceId: id }, html: '' };
    el.querySelector = () => (el.html ? { remove: () => { el.html = ''; } } : null);
    el.insertAdjacentHTML = (where, html) => { el.html = html; };
    return el;
  };
  const referral = { code: 'c', signup_url: 'https://earnapp.com/i/c' };
  const service = (in_use, url = 'https://earnapp.com/r/${EARNAPP_UUID}') =>
    ({ slug: 'earnapp', referral, in_use, device_link: { id_env: 'EARNAPP_UUID', url } });
  const blanked = { ...link, url: '' };

  items.push(item(link.id), item('dev-added'));
  draw('earnapp', { parentElement: row }, [blanked, { ...blanked, id: 'dev-added', registered: true }]);
  reconcile('earnapp', service(null));
  assert.equal(items[0].html, '', 'no link while the server cannot tell');
  reconcile('earnapp', service(false));
  assert.equal(items[0].html, '', 'no link while the service is not in use');
  reconcile('earnapp', null);
  assert.equal(items[0].html, '', 'no link after a failed read');
  reconcile('earnapp', service(true));
  assert.ok(items[0].html.includes(`href="https://earnapp.com/r/${link.id}"`), `the link is back once the service is in use: ${items[0].html}`);
  assert.equal(items[1].html, '', 'a device already on the account gets no link');
  reconcile('earnapp', null);
  assert.equal(items[0].html, '', 'a failed read takes the link away again');

  items.splice(0, items.length, item('a/b c'));
  draw('earnapp', { parentElement: row }, [{ ...blanked, id: 'a/b c' }]);
  reconcile('earnapp', service(true));
  assert.match(items[0].html, /href="https:\/\/earnapp\.com\/r\/a%2Fb%20c"/, 'the id is encoded in the link');
  items[0].html = '';
  reconcile('earnapp', service(true, 'https://earnapp.com/${OTHER}/${EARNAPP_UUID}'));
  assert.equal(items[0].html, '', 'an address that needs another value gives no broken link');
  console.log('A device link the deploy answer left empty comes back once the service is surely in use.');
}
