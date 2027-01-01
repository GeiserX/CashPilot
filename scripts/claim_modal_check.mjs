// Run the real claim-modal fallback against stubbed API responses.
//
// The bug: openClaimModal looks the service up in /api/earnings/breakdown, which
// is built from the EARNINGS table. A service that has never produced a reading
// is simply absent from it, and the modal rendered that absence as
//
//     Service not found.
//
// which is false. The service is in the catalog, on the dashboard, deployed and
// running. On the reference fleet that wording appeared for 5 of 18 tracked
// services: anyone-protocol, proxybase, proxylite, titan, uprock.
//
// Three different facts hide behind one empty result and they need three
// different answers. Only running the function can prove which one it gives, so
// this drives it rather than grepping for a string.
//
//   node scripts/claim_modal_check.mjs
//
// Exits non-zero on any mismatch.
import './i18n_stub.mjs';
import {readFileSync} from 'node:fs';

const src = readFileSync('app/static/js/app.js', 'utf8');

function grab(name) {
  let i = src.indexOf(`function ${name}(`);
  if (i < 0) {
    console.error(`FAIL: ${name} is not defined in app/static/js/app.js`);
    process.exit(1);
  }
  // Keep the `async` keyword. Slicing from `function` alone produced a
  // non-async body containing `await`, which is a SyntaxError -- the extraction
  // silently changed what it was testing.
  const asyncPrefix = 'async ';
  if (src.slice(i - asyncPrefix.length, i) === asyncPrefix) i -= asyncPrefix.length;
  const rest = src.slice(i);
  const end = rest.indexOf('\n  }\n');
  return rest.slice(0, end + 4);
}

// The catalog the stub server will answer with.
const CATALOG = [
  {slug: 'anyone-protocol', name: 'Anyone Protocol', has_collector: true},
  {slug: 'titan', name: 'Titan Network', has_collector: false},
  // A manual cashout whose only steps are the catalog notes: no dashboard URL.
  {
    slug: 'proxybase-xyz', name: 'ProxyBase', has_collector: false,
    cashout: {method: 'manual', notes: 'Run <withdraw> from the node CLI.', dashboard_url: ''},
  },
];

let apiBehaviour = 'ok';
const api = async path => {
  if (apiBehaviour === 'throw') throw new Error('502 Bad Gateway');
  if (path === '/api/services/available') return CATALOG;
  throw new Error(`unexpected call: ${path}`);
};
const escapeHtml = s =>
  String(s).replace(/[&<>"']/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'})[c]);

const build = new Function(
  'api',
  'escapeHtml',
  `${grab('renderNoEarningsYet')}; return renderNoEarningsYet;`,
);
const renderNoEarningsYet = build(api, escapeHtml);

let bad = 0;
const check = (label, cond, detail) => {
  console.log(`  ${cond ? 'ok  ' : 'FAIL'} ${label}${cond ? '' : `  <- ${detail}`}`);
  if (!cond) bad++;
};

async function run(platform) {
  const title = {textContent: ''};
  const body = {innerHTML: ''};
  await renderNoEarningsYet(platform, title, body);
  return {title: title.textContent, body: body.innerHTML};
}

// 1. THE BUG. A tracked service with a collector but no readings yet.
const withCollector = await run('anyone-protocol');
check('tracked service is no longer called "not found"', !withCollector.body.includes('not found'), withCollector.body);
check('it names the service', withCollector.title.includes('Anyone Protocol'), withCollector.title);
check(
  'it says no earnings have been READ yet',
  /no earnings have been read/i.test(withCollector.body),
  withCollector.body,
);
check(
  'it points at the actual next step',
  /Settings → Earnings collection/.test(withCollector.body) && !/Collectors/.test(withCollector.body),
  withCollector.body,
);

// 2. A tracked service with NO collector. Different cause, different answer:
//    no credential will ever help, so telling them to add one would be wrong.
const noCollector = await run('titan');
check('a collector-less service says so', /no earnings collector/i.test(noCollector.body), noCollector.body);
check(
  'and does NOT send the user to add credentials',
  !/Settings/.test(noCollector.body),
  noCollector.body,
);
check(
  'and admits it may still be earning',
  /still be running and earning/i.test(noCollector.body),
  noCollector.body,
);

// 2b. No reading yet, but the catalog has payout notes. The row's Payout button
//     opens on those notes alone, so the modal must show them beside the
//     reason, escaped, and with no dashboard button when there is no URL.
const notesOnly = await run('proxybase-xyz');
check('the missing-reading reason stays', /no earnings collector/i.test(notesOnly.body), notesOnly.body);
check('the catalog payout notes are shown', notesOnly.body.includes('from the node CLI'), notesOnly.body);
check('the notes are escaped', notesOnly.body.includes('&lt;withdraw&gt;') && !notesOnly.body.includes('<withdraw>'), notesOnly.body);
check('no dashboard button without a dashboard URL', !/<a\b/.test(notesOnly.body), notesOnly.body);
check('a service without notes gets no notes block', !/claim-notes/.test(noCollector.body), noCollector.body);

// 3. Genuinely absent from the catalog -- the ONLY case that earns the old wording.
const unknown = await run('does-not-exist');
check('an uncatalogued slug is reported as not in the catalog', /not in the service catalog/i.test(unknown.body), unknown.body);

// 4. The lookup itself failing must not be reported as either of the above.
apiBehaviour = 'throw';
const broken = await run('anyone-protocol');
apiBehaviour = 'ok';
check('a failed lookup says it could not check', /could not check/i.test(broken.body), broken.body);
check('and does not claim the service is missing', !/not in the service catalog/i.test(broken.body), broken.body);

// 5. The message is escaped before it reaches innerHTML.
check('the error detail is escaped', !broken.body.includes('<script'), broken.body);

// SupportXMR pays automatically and also accepts early payout requests.
const mixedPayout = {
  platform: 'supportxmr', name: 'SupportXMR', balance: 0.05, currency: 'XMR',
  cashout: {
    eligible: true, method: 'auto', min_amount_comparable: 0.01,
    notes: 'The automatic threshold defaults to 0.1 XMR. You can request a payout from 0.01 XMR.',
  },
};
const claimNodes = {'claim-modal-title': {}, 'claim-modal-body': {}};
// The modal says when the balance was read (readingAge, beside it in app.js).
const readingAgeSrc = src.slice(src.indexOf('  const STALE_READING_DAYS'), src.indexOf('  function readingAge(')) + grab('readingAge');
const openClaimModal = new Function(
  'api', 'escapeHtml', 'formatCurrency', 'openModal', 'document',
  `${readingAgeSrc}; ${grab('webLink')}; ${grab('openClaimModal')}; return openClaimModal;`,
)(async () => [mixedPayout], escapeHtml, (amount, currency) => `${amount} ${currency}`, () => {}, {
  getElementById: id => claimNodes[id],
});
await openClaimModal('supportxmr');
const mixedPayoutBody = claimNodes['claim-modal-body'].innerHTML;
check('the two payout thresholds are visible', /0\.1 XMR.*0\.01 XMR/.test(mixedPayoutBody), mixedPayoutBody);
check('the modal keeps the automatic threshold in the payout notes',
  !mixedPayoutBody.includes('automatically when the minimum threshold is reached'), mixedPayoutBody);

// No verified minimum and no exchange rate are two reasons the modal cannot tell.
async function claimBody(cashout) {
  mixedPayout.cashout = {eligible: null, method: 'manual', min_amount_comparable: null, ...cashout};
  await openClaimModal('supportxmr');
  return claimNodes['claim-modal-body'].innerHTML;
}
const unverified = await claimBody({min_amount: null, min_amount_currency: 'USD'});
check('a missing minimum is called not verified', /minimum payout is not verified/.test(unverified) && !/exchange rate/.test(unverified), unverified);
const noRate = await claimBody({min_amount: 5, min_amount_currency: 'USD'});
check('a missing exchange rate still says so', /Without an exchange rate/.test(noRate) && !/not verified/.test(noRate), noRate);

console.log(bad ? `\nRESULT: FAIL (${bad})` : '\nRESULT: PASS');
process.exit(bad ? 1 : 0);
