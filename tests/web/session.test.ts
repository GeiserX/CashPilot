// session.js: a tab that could not ask about its session asks again.
import { expect, test } from 'bun:test';
import { lift, read, settle } from './lib/web.ts';

/** Signs out in another tab, then shows this one three times. `answers` are the statuses, null when offline. */
async function run(answers: (number | null)[]) {
  const on: any = {};
  const went: string[] = [];
  let asked = 0;
  const addEventListener = (name: string, fn: unknown) => { on[name] = fn; };
  lift(read('static/js/session.js'), [], {
    window: { CP_BASE: '', addEventListener },
    document: { querySelector: () => ({ addEventListener() {} }), addEventListener, visibilityState: 'visible', documentElement: { style: {} } },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    location: { replace: (url: string) => went.push(url), reload() {} },
    fetch: async () => {
      const status = answers[asked++];
      if (!status) throw new Error('offline');
      return { status, ok: status < 400 };
    },
  });
  on.storage({ key: 'cp-signing-out:', newValue: null });
  await settle();
  for (let i = 0; i < 3; i++) {
    on.visibilitychange();
    await settle();
  }
  return { asked, went };
}

test.each([null, 503])('a failed check is made again when the tab is shown: %p', async first => {
  expect((await run([first, 401, 200, 200])).went).toEqual(['/login']);
});

test('an answered check is not repeated', async () => {
  expect(await run([200, 200, 200, 200])).toEqual({ asked: 1, went: [] });
});
