// F14: a box that earned nothing is red only when it is known to lose money.
//
// With no electricity price saved, Fleet coloured any zero gross as a loss.
// That sentence asks for a price; it is no failure. Red stays for a losing
// verdict, and for "earned nothing measurable", which the API says only once
// the draw is measured (and the break-even price is then set).
import { expect, test } from 'bun:test';
import { cut, lift, read, t } from './lib/web.ts';

const CODE = cut(read('templates/fleet.html'), '  // Running costs: per machine,', '  // How many workers share each display name.');

async function tone(machine: object) {
  const body = { innerHTML: '', querySelectorAll: () => [], addEventListener() {} };
  const elements: any = { 'fleet-economics-card': { style: {} }, 'fleet-economics-body': body };
  await lift(CODE, ['loadFleetEconomics'], {
    t, brk: String, _isOwner: true,
    document: { getElementById: (id: string) => elements[id] || null },
    CP: {
      api: async (path: string) => (path === '/api/fleet/economics'
        ? { machines: [machine], tariff_price_per_kwh: null } : { services: [] }),
      formatCurrency: (v: number) => `$${Number(v).toFixed(2)}`, toast() {},
    },
  }).loadFleetEconomics();
  return /<span class="verdict([^"]*)">/.exec(body.innerHTML)?.[1].trim();
}
const NO_PRICE = {
  kind: 'worker', machine: 'local', verdict: 'unknown', monthly_gross: 0, monthly_cost: null, monthly_net: null,
  summary: 'local earned 0.00 last month. Without your electricity price CashPilot Club cannot say.',
};

test('no price yet is a prompt, not a failure', async () => {
  expect(await tone(NO_PRICE)).toBe('');
});

test('nothing measurable against a measured draw stays red', async () => {
  expect(await tone({ ...NO_PRICE, break_even_price_per_kwh: 0 })).toBe('text-fail');
});

test('a losing verdict stays red', async () => {
  expect(await tone({ ...NO_PRICE, verdict: 'losing_money', monthly_gross: 1, monthly_cost: 3, monthly_net: -2 }))
    .toBe('text-fail');
});
