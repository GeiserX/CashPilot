// The static web demo (scripts/ui_demo_export.mjs) on what a visitor meets.
//
// The export runs on a seeded instance and writes demo.js, demo.css and
// api.json for cashpilot.club/demo/. Several things there are easy to lose on
// the next export, so its real code runs here.
import { expect, test } from 'bun:test';
import { lift, read } from './lib/web.ts';

// The exporter without its imports and its command line. Through read(), so
// mutations.test.ts can break it.
const code = read('../scripts/ui_demo_export.mjs').split('\nif (process.argv[1] ')[0]
  .replace(/^import .*$/gm, '').replace(/^export /gm, '');
const { apiAnswer, captureApi, DEMO_CSS, DEMO_JS, dropLoopbackDashboards } =
  lift(code, ['apiAnswer', 'captureApi', 'DEMO_CSS', 'DEMO_JS', 'dropLoopbackDashboards']);

/** A reply as Playwright gives it: ok and status are methods, unlike the browser's fetch. */
const reply = (status: number, text = '{}') => ({
  ok: () => status >= 200 && status < 300, status: () => status, json: async () => JSON.parse(text),
});

test('a dashboard on the visitor\'s own machine is not linked', () => {
  // Storj's dashboard is localhost:14002: a public page must not open a port there.
  const link = (dashboard_url: string) => ({ cashout: { dashboard_url } });
  expect(dropLoopbackDashboards({
    '/api/services/storj': link('http://localhost:14002'),
    '/api/services/deployed': ['http://127.0.0.1:9980/wallet', 'http://[::1]:1633', 'https://dashboard.honeygain.com/', 'not a url'].map(link),
    // Only a service's cashout link is a link the dashboard renders.
    '/api/other': { dashboard_url: 'http://localhost:1' },
  })).toEqual({
    '/api/services/storj': { cashout: { dashboard_url: null } },
    '/api/services/deployed': [null, null, 'https://dashboard.honeygain.com/', 'not a url'].map(url => link(url as string)),
    '/api/other': { dashboard_url: 'http://localhost:1' },
  });
});

test('a server error is reported even when its body is not JSON', async () => {
  const captured = {};
  const problems: string[] = [];
  for (const [key, status, text] of [
    ['/api/usage?days=7', 500, 'Internal Server Error'], ['/api/broken', 502, '{"detail": "down"}'],
    ['/api/plain', 200, 'not json'], ['/api/fine', 200, '{"ok": true}'],
  ] as const) await captureApi(reply(status, text), key, captured, problems, '/');
  expect(problems).toEqual(['/: /api/usage?days=7 answered 500', '/: /api/broken answered 502']);
  // A JSON error is kept with its status; a body that is not JSON is left out.
  expect(captured).toEqual({ '/api/broken': { __status: 502, body: { detail: 'down' } }, '/api/fine': { ok: true } });
});

/** demo.js on a page with just enough around it, over a recorded api.json. */
function openDemo() {
  const bundle = {
    '/api/usage?days=7': apiAnswer(reply(200), { worker_id: 2, points: [1] }),
    '/api/usage?days=30&worker_id=2': { worker_id: 2, points: [1, 2, 3] },
    '/api/pending': apiAnswer(reply(202), { pending: true }),
    '/api/earnings/daily?days=7': apiAnswer(reply(403), { detail: 'no' }),
  };
  const origin = 'https://demo.test';
  const notices: string[] = [];
  const listeners: any = {};
  let banner = '';
  const window: any = {
    fetch: async (input: string) => (new URL(input, origin).pathname === '/demo/api.json'
      ? new Response(JSON.stringify(bundle)) : new Response('', { status: 599 })),
  };
  lift(DEMO_JS, [], {
    window, fetch: window.fetch, location: { href: `${origin}/demo/`, origin },
    document: {
      currentScript: { dataset: { prefix: '/demo/', now: String(Date.UTC(2026, 11, 10)) } },
      addEventListener(type: string, fn: unknown) { listeners[type] = fn; },
      getElementById: () => null,
      createElement: () => ({ setAttribute() {}, classList: { add() {}, remove() {} }, set textContent(text: string) { notices.push(text); } }),
      body: { appendChild() {}, prepend(bar: any) { banner = bar.innerHTML; } },
    },
  });
  listeners.DOMContentLoaded();
  return {
    notices, banner,
    async call(path: string, init?: object) {
      const res = await window.fetch(path, init);
      return { status: res.status, body: await res.json() };
    },
  };
}

test('recorded answers keep their status and body', async () => {
  const { call } = openDemo();
  expect(await call('/api/usage?days=7')).toEqual({ status: 200, body: { worker_id: 2, points: [1] } });
  expect(await call('/api/pending')).toEqual({ status: 202, body: { pending: true } });
  expect(await call('/api/earnings/daily?days=7')).toEqual({ status: 403, body: { detail: 'no' } });
});

test('the 30-day usage view before a box is picked answers', async () => {
  // With the box the 7-day view starts on.
  const { call } = openDemo();
  expect(await call('/api/usage?days=30')).toEqual({ status: 200, body: { worker_id: 2, points: [1, 2, 3] } });
  // A view the export never read is still refused, not guessed.
  expect((await call('/api/usage?days=90')).status).toBe(404);
});

test('the demo says changes to the sample data are not saved', async () => {
  // The currency choice is kept in the browser, so "nothing is saved" was false.
  const { call, notices, banner } = openDemo();
  const { status, body } = await call('/api/collect', { method: 'POST' });
  expect(status).toBe(403);
  for (const text of [body.detail, notices.at(-1), banner]) {
    expect(text).toContain('Changes to the sample data are not saved.');
    expect(text).not.toContain('Nothing you do');
  }
});

test('the demo hides Sign out', () => {
  const hidden = DEMO_CSS.slice(0, DEMO_CSS.indexOf('{ display: none !important; }'));
  expect(hidden).toContain('form[action="/logout"]');
  expect(hidden).toContain('.avatar-dropdown-divider');
});
