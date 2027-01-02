// F95: Today shows no comparison while nothing has been collected.
//
// The summary sends today_change 0.0 whenever yesterday earned nothing, which
// is every empty install. The page printed it as "+0.0%" beside "Nothing
// collected yet"; it stays blank while has_readings is false.
import { expect, test } from 'bun:test';
import { APP_JS, functionSource, lift, read, t } from './lib/web.ts';

const src = read(APP_JS);

async function changes(card: object) {
  const els: any = {};
  const el = (id: string) => (els[id] ||= {
    textContent: '', title: '', className: '', style: { display: 'none' }, classList: { toggle() {} },
  });
  await lift(`${functionSource(src, 'setChangeIndicator')}\n${functionSource(src, 'loadDashboardStats')}`, ['loadDashboardStats'], {
    t, api: async () => card, document: { getElementById: el }, formatCurrency: (v: number) => `$${v}`,
    setTextContent: (id: string, text: string) => { el(id).textContent = text; },
    toast: (message: string) => { throw new Error(message); }, readingAge: () => null,
  }).loadDashboardStats();
  return { today: el('today-change').textContent, month: el('month-change').textContent };
}
const EMPTY = { total: 0, today: 0, month: 0, today_change: 0, month_change: null, has_readings: false };

test('no readings shows no change', async () => {
  expect(await changes(EMPTY)).toEqual({ today: '', month: '' });
});

test('a measured change still shows', async () => {
  expect((await changes({ ...EMPTY, today: 3, month: 3, today_change: 50, has_readings: true })).today).toBe('+50.0%');
});
