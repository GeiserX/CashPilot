// The dashboard's placement grid: which service runs on which box.
import { expect, test } from 'bun:test';
import { APP_JS, cut, lift, read } from './lib/web.ts';

const holder = { innerHTML: '' };
const words: any = { 'app.status.missing': 'Missing', 'app.place.external': 'Runs elsewhere' };
lift(cut(read(APP_JS), '  function instanceState(', '  function attentionAlertItems('), ['renderPlacement'], {
  document: { getElementById: (id: string) => (id === 'placement-grid' ? holder : null) },
  t: (key: string) => words[key] || key,
  escapeHtml: String,
}).renderPlacement([
  { name: 'Healthy service', container_status: 'running', instance_details: [{ worker_id: 1, status: 'running' }] },
  { name: 'Unplaced service', container_status: 'unknown' },
  { name: 'External service', container_status: 'external' },
  { name: 'Absent service', container_status: 'missing' },
], [{ id: 1, name: 'Birch', status: 'online' }]);
const html = holder.innerHTML;
const missing = cut(html, 'Absent service', '</tr>');

test('a missing service has a failed zero count and a translated label', () => {
  expect(missing).toContain('<td class="pg-count pg-count-fail">0/0</td>');
  expect(missing).toContain('>Missing<');
});

test('it comes first and the other rows stay', () => {
  const at = ['Absent service', 'Healthy service', 'External service'].map(name => html.indexOf(name));
  expect(at).toEqual([...at].sort((a, b) => a - b));
  expect(at[0]).toBeGreaterThanOrEqual(0);
  for (const part of ['class="cell cell-ok"', '<td class="pg-count">1/1</td>', 'class="cell cell-none"',
    '<td class="pg-count">0/0</td>', 'Runs elsewhere']) expect(html).toContain(part);
});
