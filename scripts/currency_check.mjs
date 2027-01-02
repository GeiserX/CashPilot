// Exercise formatCurrency and effectiveDisplayCurrency against controlled
// exchange-rate state, so the result does not depend on the locale of whoever
// runs it.
//
// Two defects this pins down, both found in a real browser and neither visible
// to a string test:
//
//   * formatCurrency stamped the display currency's symbol on an UNCONVERTED
//     USD figure when that currency had no rate, so $24.90 rendered as
//     "£24.90" — the same number wearing a different sign. Rates load
//     asynchronously, so this hit every figure on every page load until they
//     arrived, and hit permanently for a currency with no rate at all.
//
//   * The payout queue decided whether to print an approximate conversion by
//     comparing FORMATTED STRINGS ("$24.90" vs "24.90 USD"), which differ even
//     when no conversion happened, so it printed "24.90 USD (≈ $24.90)".
//
//   node scripts/currency_check.mjs
//
// Exits non-zero on any mismatch.
import './i18n_stub.mjs';
import {readFileSync} from 'node:fs';

const src = readFileSync('app/static/js/app.js','utf8');
const grab = name => {
  const i = src.indexOf(`function ${name}(`);
  const rest = src.slice(i);
  const end = rest.search(/\n  (?:async )?function [A-Za-z_]/);
  return rest.slice(0, end > 0 ? end : 2000);
};
// formatCurrency writes an unpriced coin through formatAmount, which needs isFiatCurrency.
const fns = ['effectiveDisplayCurrency', 'serviceBalanceDisplayMode', 'formatCurrency', 'isFiatCurrency', 'formatAmount'].map(grab).join('\n');

const cases = [
  ['USD payout, USD dashboard          ', 'USD', 'USD', {USD:1}, {}, false],
  ['USD payout, GBP dashboard + rate    ', 'USD', 'GBP', {USD:1, GBP:0.745}, {}, true],
  ['USD payout, GBP dashboard, NO rate  ', 'USD', 'GBP', {USD:1}, {}, false],
  ['MYST payout, no crypto rate         ', 'MYST', 'USD', {USD:1}, {}, false],
  ['MYST payout, crypto rate, USD dash  ', 'MYST', 'USD', {USD:1}, {MYST:0.087}, true],
];
let bad = 0;
for (const [label, native, disp, fiat, crypto, expectApprox] of cases) {
  const f = new Function('_displayCurrency','_exchangeRates',
    `${fns}; return {eff: effectiveDisplayCurrency, fmt: formatCurrency};`)(disp, {fiat, crypto_usd: crypto});
  const shows = f.eff(native) !== native;
  const ok = shows === expectApprox;
  if (!ok) bad++;
  console.log(`${label} approx=${String(shows).padEnd(5)} expected=${String(expectApprox).padEnd(5)} ${ok?'ok':'MISMATCH'}   (${f.fmt(24.90, native)})`);
}

// Stale-rate reporting (CashPilot-dfw).
//
// exchange_rates.py keeps a separate staleness clock per source and publishes
// crypto_stale / fiat_stale on /api/exchange-rates. Nothing read either, so a
// token balance kept being converted at a price that could be hours or days old
// with nothing on screen changing. This is conditional logic about which source
// matters to which viewer, so it is RUN rather than read.
const staleFn = grab('staleRateNotice');
const staleCases = [
  ['fresh rates, USD viewer            ', {crypto_stale:false, fiat_stale:false}, 'USD', false, null],
  ['fresh rates, GBP viewer            ', {crypto_stale:false, fiat_stale:false}, 'GBP', false, null],
  ['crypto stale, USD viewer           ', {crypto_stale:true,  fiat_stale:false}, 'USD', true,  'crypto prices'],
  ['crypto stale, GBP viewer           ', {crypto_stale:true,  fiat_stale:false}, 'GBP', true,  'crypto prices'],
  // A USD viewer is not affected by a stale USD->X table, and warning them
  // would be the noise that teaches people to ignore warnings.
  ['fiat stale, USD viewer             ', {crypto_stale:false, fiat_stale:true},  'USD', false, null],
  ['fiat stale, GBP viewer             ', {crypto_stale:false, fiat_stale:true},  'GBP', true,  'GBP exchange rates'],
  ['both stale, GBP viewer             ', {crypto_stale:true,  fiat_stale:true},  'GBP', true,  'and'],
  // Absent is not stale: an older UI, or a payload that never carried the field.
  ['field absent entirely              ', {}, 'GBP', false, null],
];
for (const [label, rates, disp, expectNotice, mustMention] of staleCases) {
  const f = new Function('_displayCurrency','_exchangeRates',
    `${staleFn}; return staleRateNotice;`)(disp, {fiat:{USD:1,GBP:0.79}, crypto_usd:{MYST:0.087}, ...rates});
  const notice = f();
  let ok = Boolean(notice) === expectNotice;
  if (ok && mustMention) ok = notice.includes(mustMention);
  if (!ok) bad++;
  console.log(`${label} notice=${String(Boolean(notice)).padEnd(5)} expected=${String(expectNotice).padEnd(5)} ${ok?'ok':'MISMATCH'}   ${notice ? '"'+notice+'"' : ''}`);
}

// The catalog's estimates ('whole' digits) drop the cents only when the amount
// SHOWN has none. Deciding on the USD input showed a $1 bound as "€1" at 0.8
// EUR per USD, where it is €0.80.
const money = (n, currency, digits) => new Intl.NumberFormat(undefined, {
  style: 'currency', currency, minimumFractionDigits: digits, maximumFractionDigits: digits,
}).format(n);
const wholeCases = [
  ['$1 bound, EUR at 0.8                ', 1, 'EUR', {USD:1, EUR:0.8}, money(0.8, 'EUR', 2)],
  ['$5 bound, EUR at 0.86               ', 5, 'EUR', {USD:1, EUR:0.86}, money(4.3, 'EUR', 2)],
  ['$10 bound, EUR at 0.8               ', 10, 'EUR', {USD:1, EUR:0.8}, money(8, 'EUR', 0)],
  ['$5 bound, USD                       ', 5, 'USD', {USD:1}, money(5, 'USD', 0)],
  ['$2.5 bound, USD                     ', 2.5, 'USD', {USD:1}, money(2.5, 'USD', 2)],
  ['$5 bound, EUR with no rate yet      ', 5, 'EUR', {USD:1}, money(5, 'USD', 0)],
  // 1.005 as a double is 1.00499...: rounding by hand made it "€1", the
  // formatter's half-expand rounding makes it "€1.01".
  ['$0.5 bound, EUR at 2.01             ', 0.5, 'EUR', {USD:1, EUR:2.01}, money(1.005, 'EUR', 2)],
  ['$4.999 bound, USD                   ', 4.999, 'USD', {USD:1}, money(5, 'USD', 0)],
];
for (const [label, usd, disp, fiat, want] of wholeCases) {
  const fmt = new Function('_displayCurrency','_exchangeRates',
    `${fns}; return formatCurrency;`)(disp, {fiat, crypto_usd: {}});
  const got = fmt(usd, 'USD', 'whole');
  const ok = got === want;
  if (!ok) bad++;
  console.log(`${label} got=${got.padEnd(8)} expected=${want.padEnd(8)} ${ok?'ok':'MISMATCH'}`);
}

// ISO-4217 currency-specific decimals (JPY: 0, KWD: 3, EUR/USD: 2), halfExpand
// rounding, native precision preservation (12.5 JPY stays 12.5), and non-USD fiat conversion.
const isoCases = [
  ['USD -> JPY (0 decimals)             ', 10, 'USD', 'JPY', {USD:1, JPY:150}, {USD:2, JPY:0}, money(1500, 'JPY', 0)],
  ['USD -> JPY halfExpand (12.5 -> 13)  ', 1, 'USD', 'JPY', {USD:1, JPY:12.5}, {USD:2, JPY:0}, money(13, 'JPY', 0)],
  ['USD -> JPY halfExpand (13.5 -> 14)  ', 1, 'USD', 'JPY', {USD:1, JPY:13.5}, {USD:2, JPY:0}, money(14, 'JPY', 0)],
  ['USD -> KWD (3 decimals)             ', 10, 'USD', 'KWD', {USD:1, KWD:0.31}, {USD:2, KWD:3}, money(3.1, 'KWD', 3)],
  ['USD -> KWD halfExpand (1.2345)      ', 1, 'USD', 'KWD', {USD:1, KWD:1.2345}, {USD:2, KWD:3}, money(1.235, 'KWD', 3)],
  ['USD -> EUR (2 decimals)             ', 10, 'USD', 'EUR', {USD:1, EUR:0.9}, {USD:2, EUR:2}, money(9, 'EUR', 2)],
  ['USD -> EUR halfExpand (1.125)       ', 1, 'USD', 'EUR', {USD:1, EUR:1.125}, {USD:2, EUR:2}, money(1.13, 'EUR', 2)],
  ['USD -> JPY without fiat_decimals    ', 10, 'USD', 'JPY', {USD:1, JPY:150}, undefined, money(1500, 'JPY', 0)],
  ['USD -> KWD without fiat_decimals    ', 10, 'USD', 'KWD', {USD:1, KWD:0.31}, undefined, money(3.1, 'KWD', 3)],
  ['EUR native -> USD dashboard         ', 80, 'EUR', 'USD', {USD:1, EUR:0.8}, {USD:2, EUR:2}, money(100, 'USD', 2)],
  ['JPY native -> USD dashboard         ', 1500, 'JPY', 'USD', {USD:1, JPY:150}, {USD:2, JPY:0}, money(10, 'USD', 2)],
  ['JPY native -> JPY dashboard (12.5)  ', 12.5, 'JPY', 'JPY', {USD:1, JPY:150}, {USD:2, JPY:0}, new Intl.NumberFormat(undefined, {style:'currency', currency:'JPY', minimumFractionDigits:0, maximumFractionDigits:2}).format(12.5)],
];
for (const [label, amt, native, disp, fiat, fiat_decimals, want] of isoCases) {
  const rates = fiat_decimals ? {fiat, fiat_decimals, crypto_usd: {}} : {fiat, crypto_usd: {}};
  const f = new Function('_displayCurrency','_exchangeRates',
    `${fns}; return {eff: effectiveDisplayCurrency, fmt: formatCurrency};`)(disp, rates);
  const got = f.fmt(amt, native);
  const ok = got === want && f.eff(native) === disp;
  if (!ok) bad++;
  console.log(`${label} got=${got.padEnd(12)} expected=${want.padEnd(12)} eff=${f.eff(native)} ${ok?'ok':'MISMATCH'}`);
}

// Shared canonical native vector across all four surfaces.
const amountCases = [
  ['formatAmount JPY 1500               ', 1500, 'JPY', '1500'],
  ['formatAmount JPY 12.5 (keep .5)     ', 12.5, 'JPY', '12.5'],
  ['formatAmount JPY 12.25              ', 12.25, 'JPY', '12.25'],
  ['formatAmount JPY 12.345 (halfExpand)', 12.345, 'JPY', '12.35'],
  ['formatAmount JPY 12.001 (trim .00)  ', 12.001, 'JPY', '12'],
  ['formatAmount KWD 1.2                ', 1.2, 'KWD', '1.200'],
  ['formatAmount KWD 1.2345 (halfExpand)', 1.2345, 'KWD', '1.235'],
  ['formatAmount BHD 1.2                ', 1.2, 'BHD', '1.200'],
  ['formatAmount EUR 1.005 (halfExpand) ', 1.005, 'EUR', '1.01'],
  ['formatAmount EUR 1.125 (halfExpand) ', 1.125, 'EUR', '1.13'],
  ['formatAmount USD 2.675 (halfExpand) ', 2.675, 'USD', '2.68'],
  ['formatAmount KRW 1000               ', 1000, 'KRW', '1000'],
];
for (const [label, amt, cur, want] of amountCases) {
  const fmtAmt = new Function('_displayCurrency','_exchangeRates',
    `${fns}; return formatAmount;`)('USD', {fiat: {USD:1, EUR:0.9, JPY:150, KWD:0.31, BHD:0.376, KRW:1350}, crypto_usd: {}});
  const got = fmtAmt(amt, cur);
  const ok = got === want;
  if (!ok) bad++;
  console.log(`${label} got=${got.padEnd(12)} expected=${want.padEnd(12)} ${ok?'ok':'MISMATCH'}`);
}

// Service balance cell mode compares currency codes, not formatted strings:
// CHF with CHF display is priced ('same-currency', never 'no-price'),
// and EUR with EUR display is 'same-currency' (never duplicated).
const modeCases = [
  ['CHF native, CHF display, priced     ', 'CHF', 'CHF', {USD:1, CHF:0.88}, {}, 'same-currency'],
  ['EUR native, EUR display, priced     ', 'EUR', 'EUR', {USD:1, EUR:0.9}, {}, 'same-currency'],
  ['EUR native, USD display, priced     ', 'EUR', 'USD', {USD:1, EUR:0.9}, {}, 'converted'],
  ['MYST native, USD display, unpriced  ', 'MYST', 'USD', {USD:1}, {}, 'no-price'],
  ['CHF native, USD display, unpriced   ', 'CHF', 'USD', {USD:1}, {}, 'no-price'],
];
for (const [label, native, disp, fiat, crypto, want] of modeCases) {
  const modeFn = new Function('_displayCurrency','_exchangeRates',
    `${fns}; return serviceBalanceDisplayMode;`)(disp, {fiat, crypto_usd: crypto});
  const got = modeFn(native);
  const ok = got === want;
  if (!ok) bad++;
  console.log(`${label} got=${got.padEnd(14)} expected=${want.padEnd(14)} ${ok?'ok':'MISMATCH'}`);
}

// Run the real renderServiceRow() from app.js end-to-end on the balance cell so
// reverting app.js back to formatCurrency(...).includes(currency) fails here.
const rowFns = [
  'effectiveDisplayCurrency',
  'serviceBalanceDisplayMode',
  'formatCurrency',
  'formatNative',
  'isFiatCurrency',
  'formatAmount',
  'renderServiceRow',
].map(grab).join('\n');

const rowStubs = `
  const escapeHtml = s => String(s ?? '').replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;');
  const statusLabelOf = s => s;
  const dashboardLink = () => null;
  const brk = s => s;
  const cashOutGuideLink = () => '';
  const readingAge = () => null;
  const cashoutFor = () => ({});
  const instanceState = () => 'ok';
  const routeBadge = () => '';
  const layersBadge = () => '';
  const diskCell = () => '';
  const gpuCell = () => '';
  const _isOwner = false;
  const _canWrite = false;
  const CUSTOM_SERVICE_TITLE = '';
  const ICON_RESTART = '';
  const ICON_STOP = '';
  const ICON_LOGS = '';
`;

const noPriceText = globalThis.t('app.row.no_price');
const rowCases = [
  {
    label: 'renderServiceRow CHF on CHF (priced)',
    native: 'CHF', disp: 'CHF', amt: 10,
    fiat: {USD: 1, CHF: 0.88}, crypto: {},
    mustInclude: [money(10, 'CHF', 2)],
    mustNotInclude: [noPriceText, '10.00 CHF'],
  },
  {
    label: 'renderServiceRow EUR on EUR (priced)',
    native: 'EUR', disp: 'EUR', amt: 10,
    fiat: {USD: 1, EUR: 0.9}, crypto: {},
    mustInclude: [money(10, 'EUR', 2)],
    mustNotInclude: [noPriceText, '10.00 EUR'],
  },
  {
    label: 'renderServiceRow EUR on USD (priced)',
    native: 'EUR', disp: 'USD', amt: 10,
    fiat: {USD: 1, EUR: 0.8}, crypto: {},
    mustInclude: [money(12.5, 'USD', 2), '<div class="cell-sub">10.00 EUR</div>'],
    mustNotInclude: [noPriceText],
  },
  {
    label: 'renderServiceRow MYST on USD (unpriced)',
    native: 'MYST', disp: 'USD', amt: 10,
    fiat: {USD: 1}, crypto: {},
    mustInclude: [`<div class="cell-sub">${noPriceText}</div>`],
    mustNotInclude: [],
  },
];

for (const tc of rowCases) {
  const renderRow = new Function('_displayCurrency', '_exchangeRates',
    `${rowStubs}\n${rowFns}\nreturn renderServiceRow;`)(tc.disp, {fiat: tc.fiat, crypto_usd: tc.crypto});
  const html = renderRow(
    {slug: 'demo', name: 'Demo', container_status: 'running', balance: tc.amt, balance_known: true, currency: tc.native, instances: 1, instance_details: [{}]},
    {balance: tc.amt, currency: tc.native, delta: 0},
  );
  const m = html.match(/<td class="c-bal c-num">([\s\S]*?)<\/td>/);
  const cell = m ? m[1] : '';
  const missing = tc.mustInclude.filter(s => !cell.includes(s));
  const forbidden = tc.mustNotInclude.filter(s => cell.includes(s));
  const ok = Boolean(m) && missing.length === 0 && forbidden.length === 0;
  if (!ok) bad++;
  console.log(`${tc.label.padEnd(40)} ${ok ? 'ok' : 'MISMATCH'}   cell=${cell}`);
  if (!ok) {
    if (missing.length) console.log(`  missing: ${JSON.stringify(missing)}`);
    if (forbidden.length) console.log(`  forbidden: ${JSON.stringify(forbidden)}`);
  }
}

console.log(bad ? '\nRESULT: FAIL' : '\nRESULT: PASS');
process.exit(bad ? 1 : 0);
