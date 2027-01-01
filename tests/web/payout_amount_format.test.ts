// The dashboard writes coin amounts in full.
//
// toFixed(2) turned a 0.01599128 BTC payout into "0.02", and the services
// table's toFixed(4) turned 0.000613902892 XMR into "0.0006". formatAmount is
// the one helper every payout and balance figure in its own unit goes through.
import { expect, test } from 'bun:test';
import { APP_JS, cut, lift, read } from './lib/web.ts';

const src = read(APP_JS);
const { formatAmount, formatNative, formatCurrency } = lift(
  cut(src, '  function formatCurrency(val, nativeCurrency, digits) {', '  function setTextContent(id, text) {'),
  ['formatAmount', 'formatNative', 'formatCurrency'],
  { _exchangeRates: { fiat: { USD: 1, EUR: 0.92 }, crypto_usd: {} }, _displayCurrency: 'USD' });

// The server writes the same strings: format_amount in rust/crates/payouts/tests/server.rs.
test.each([
  [0.01599128, 'BTC', '0.01599128'],
  [0.00012345, 'BTC', '0.00012345'],
  [0.000613902892, 'XMR', '0.00061390289'],
  [0.000000004, 'XMR', '0.000000004'],
  [1.23456789, 'BTC', '1.23456789'],
  [1.5, 'BTC', '1.50'],
  [123, 'GRASS', '123.00'],
  [24.9, 'USD', '24.90'],
  [12.3456, 'EUR', '12.35'],
  [12.3456, null, '12.35'],
])('%p %p is written %p', (value, currency, text) => {
  expect(formatAmount(value, currency)).toBe(text);
});

test('the services table keeps a monero balance in full', () => {
  expect(formatNative(5, 'USD')).toBeNull();
  expect(formatNative(0.000613902892, 'XMR')).toBe('0.00061390289 XMR');
});

test('a coin with no price keeps its small units', () => {
  // With no price for XMR the services table shows formatCurrency, not formatNative.
  expect(formatCurrency(0.000613902892, 'XMR')).toBe('0.00061390289 XMR');
  expect(formatCurrency(0.00001, 'BTC')).toBe('0.00001 BTC');
});

test.each([
  ['the pending payout', 'const native = `${formatAmount(p.amount, nativeCurrency)} ${nativeCurrency}`;'],
  ['the cash-out reminder', '${formatAmount(item.balance, cur)} ${cur}'],
  ['the payout card', 'const money = value => (unit ? `${formatAmount(value, unit)} ${unit}` : formatCurrency(value));'],
  ['the cash-out list', "${escapeHtml(formatAmount(p.amount, p.currency))} ${escapeHtml(p.currency || '')}"],
])('%s goes through the helper', (_site, line) => {
  expect(src).toContain(line);
});
