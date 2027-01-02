// F77: changing the currency redraws the header total on every page.
//
// Both currency pickers stored the new currency, but only the Dashboard redrew
// its figures. On any other page the header total stayed in the old unit until
// a reload. On the Dashboard loadDashboardStats already redraws it.
import { expect, test } from 'bun:test';
import { APP_JS, functionSource, lift, read, t } from './lib/web.ts';

/** What a change of the picker `id` reloads on `page`. */
async function reloads(fn: string, id: string, page: string): Promise<string[]> {
  const calls: string[] = [];
  let change = () => {};
  const select = {
    id, value: 'USD', innerHTML: '', appendChild() {},
    addEventListener(_event: string, handler: () => void) { change = handler; },
  };
  await lift(`let _displayCurrency = 'USD';\n${functionSource(read(APP_JS), fn)}`, [fn], {
    t,
    document: { getElementById: (x: string) => (x === id ? select : null), body: { dataset: { page } }, createElement: () => ({}) },
    _exchangeRates: { fiat: { USD: 1, EUR: 0.9 } },
    localStorage: { setItem() {} },
    loadExchangeRates: async () => {}, partitionFiatCodes: () => [['USD', 'EUR'], []], escapeHtml: String,
    toast() {}, renderStaleRateNotice() {}, loadServicesTable() {}, loadUsagePanel() {},
    refreshPayoutQueueCurrency() {}, filterCatalog() {},
    loadTopbarEarnings: () => calls.push('loadTopbarEarnings'),
    loadDashboardStats: () => calls.push('loadDashboardStats'),
  })[fn]();
  select.value = 'EUR';
  change();
  return calls;
}

test('the Settings picker redraws the header total', async () => {
  expect(await reloads('populateCurrencyDropdown', 'settings-currency', 'settings')).toContain('loadTopbarEarnings');
});

test.each(['settings', 'fleet', 'payouts', 'catalog'])('the header picker redraws the total on %s', async page => {
  expect(await reloads('initTopbarCurrency', 'topbar-currency', page)).toContain('loadTopbarEarnings');
});

test('the Dashboard redraws it through its own stats', async () => {
  expect(await reloads('initTopbarCurrency', 'topbar-currency', 'dashboard')).toEqual(['loadDashboardStats']);
});
