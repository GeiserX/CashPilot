// After an action the page shows the state the box confirmed, without a reload.
//
// Stop said "xmrig stopped" while the row kept "Running". An action now reads
// every panel at once, and once more after the worker's next report, because
// one the worker made just before the action can arrive last. The Manage window
// also offered Stop, and no Start, for a copy that was stopped.
import { describe, expect, test } from 'bun:test';
import { APP_JS, escapeHtml, functionSource, read, settle, t } from './lib/web.ts';

const src = read(APP_JS);
/** One function of app.js. A name that `known` lacks does nothing and draws nothing. */
function load(name: string, known: any, before = '') {
  const page = new Proxy(known, {
    has: (_known, key) => key in known || !(key in globalThis),
    get: (_known, key) => (key in known ? known[key] : key === Symbol.unscopables ? undefined : () => ''),
  });
  return new Function('page', `with (page) { ${before}; return (${functionSource(src, name).trim()}); }`)(page);
}
const PAGE = { t, _isOwner: true, _canWrite: true };

/** Runs one action twice in a row, then lets the timers it left run. */
async function act(name: string, args: unknown[], refused = false) {
  const reads: string[] = [];
  const timers: ({ fn: () => void; ms: number } | null)[] = [];
  const panel = (what: string) => async () => { reads.push(what); };
  const known: any = {
    ...PAGE, loadServicesTable: panel('table'), dropUsedSignups: panel('catalog'), refreshOpenServiceDetail: panel('window'),
    clearTimeout: (id: number) => { if (id) timers[id - 1] = null; },
    setTimeout: (fn: () => void, ms: number) => timers.push({ fn, ms }),
    api: async () => { if (refused) throw new Error('refused'); return {}; },
  };
  const consts = (src.match(/^ {2}(const NEXT_REPORT_MS|let _nextReportTimer) = .*$/gm) || []).join('\n');
  known.refreshAccountLinks = load('refreshAccountLinks', known, consts);
  const run = load(name, known);
  await run(...args);
  await run(...args);
  const atOnce = reads.splice(0);
  const left = timers.filter(timer => timer !== null);
  for (const timer of left) timer.fn();
  await settle();
  return { atOnce, waits: left.map(timer => timer.ms), later: reads, armedAgain: timers.filter(Boolean).length - left.length };
}
const ACTIONS = ['stopService', 'startService', 'restartService', 'workerAction'].map(name =>
  [name, name === 'workerAction' ? ['earnfm', 'stop', 7, 1] : ['earnfm', 7, 1]] as const);
const sorted = (names: string[]) => [...new Set(names)].sort();

describe.each(ACTIONS)('%s', (name, args) => {
  test('reads every panel now and once after the next report', async () => {
    const got = await act(name, [...args]);
    // workerAction opens the window again, which is its one read of the service.
    expect(sorted(got.atOnce)).toEqual(name === 'workerAction' ? ['catalog', 'table'] : ['catalog', 'table', 'window']);
    // Two actions in a row leave one later read, after the 60 s report, and it stops there.
    expect(got.waits).toHaveLength(1);
    expect(got.waits[0]).toBeGreaterThan(60_000);
    expect(got.waits[0]).toBeLessThanOrEqual(90_000);
    expect(sorted(got.later)).toEqual(['catalog', 'table', 'window']);
    expect(got.armedAgain).toBe(0);
  });

  test('a refusal promises no new state', async () => {
    expect((await act(name, [...args], true)).waits).toEqual([]);
  });
});

test.each(['stopEverywhere', 'removeEverywhere', 'removeService', '_applyDeployAnswer', 'redeployCustomService'])(
  'a longer action ends in the same reads: %s', name => {
    expect(functionSource(src, name)).toContain('refreshAccountLinks(true');
  });

test.each([['running', 'stop', 'Stop'], ['restarting', 'stop', 'Stop'], ['exited', 'start', 'Start'],
  ['created', 'start', 'Start'], ['dead', 'start', 'Start']])('the Manage window for a %s copy offers %s', (status, action, label) => {
  const known: any = { ...PAGE, escapeHtml: (s: unknown) => escapeHtml(s ?? ''), workerCopies: () => [{ slug: 'earnfm', status, instance: 1 }] };
  known.instanceState = load('instanceState', known);
  const html: string = load('renderServiceDetail', known)({ slug: 'earnfm', name: 'EarnFM', deployed: true }, [{ id: 7, name: 'nas', status: 'online' }]);
  expect([...html.matchAll(/data-action="workerAction"[^>]*data-a2="(\w+)"[^>]*>([^<]*)</g)].map(m => [m[1], m[2]]))
    .toEqual([['restart', 'Restart'], [action, label]]);
});
