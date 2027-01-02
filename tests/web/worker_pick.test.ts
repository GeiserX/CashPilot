// The deploy forms tick the only online box, so Deploy works on the first click.
import { expect, test } from 'bun:test';
import { APP_JS, functionSource, lift, read, t } from './lib/web.ts';

/** The inputs of a class or type in the box list, as [checked, disabled]. */
function inputs(tag: RegExp, svc: object, workers: object[]): boolean[][] {
  const { rows } = lift(functionSource(read(APP_JS), 'workerCheckboxList'), ['workerCheckboxList'], {
    t, escapeHtml: String, isDesktopWorker: () => false,
    workerCopies: (worker: any, slug: string) => (worker.containers || []).filter((c: any) => c.slug === slug),
  }).workerCheckboxList(svc, workers, 'cb');
  return [...rows.matchAll(tag)].map(([html]) => [/ checked/.test(html), / disabled/.test(html)]);
}
const boxes = (workers: object[]) => inputs(/<input type="checkbox"[^>]*>/g, { slug: 'mysterium' }, workers);

test('the only online box starts ticked', () => {
  expect(boxes([{ id: 1, name: 'local' }])).toEqual([[true, false]]);
});

test('with two boxes the owner still picks', () => {
  expect(boxes([{ id: 1, name: 'a' }, { id: 2, name: 'b' }])).toEqual([[false, false], [false, false]]);
});

test('a box that runs it stays locked', () => {
  expect(boxes([{ id: 1, name: 'local', containers: [{ slug: 'mysterium' }] }])).toEqual([[true, true]]);
});

test.each([
  ['copies with their own volume stay locked on a worker without copy volumes', true, ['instances'], true],
  ['copies with their own volume open on a worker with copy volumes', true, ['instances', 'copy_volumes'], false],
  ['copies without a volume need only instances', false, ['instances'], false],
])('%s', (_name, copies_need_volumes, features, locked) => {
  const counts = inputs(/<input class="form-input instances-input"[^>]*>/g,
    { slug: 'demo', max_instances: 10, copies_need_volumes }, [{ id: 1, name: 'box', system_info: { features } }]);
  expect(counts.map(([, disabled]) => disabled)).toEqual([locked]);
});
