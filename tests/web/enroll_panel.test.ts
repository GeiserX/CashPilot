// The Add a box panel's script, from fleet.html, on a page made of plain objects.
// Timers and API replies are under the test's control, so each case orders them exactly.
import { describe, expect, test } from 'bun:test';
import { cut, lift, read } from './lib/web.ts';

const CODE = cut(read('templates/fleet.html'),
  "  (function () {\n    const form = document.getElementById('enroll-form');", '\n  })();') + '\n  })();';
const tick = () => new Promise(resolve => setImmediate(resolve));

function openPanel() {
  const els: any = {};
  const el = (id: string) => (els[id] ||= {
    id, value: '', hidden: false, textContent: '', className: '', handlers: {},
    addEventListener(event: string, fn: unknown) { this.handlers[event] = fn; }, focus() {}, reset() { this.value = ''; },
  });
  let timers: { id: number; fn: () => void }[] = [];
  let nextTimer = 1;
  const replies: any[] = [];
  const toasts: string[] = [];
  lift(CODE, [], {
    document: { getElementById: el, createRange() {} },
    window: { location: { origin: 'http://192.168.1.10:8080' }, getSelection() {} },
    navigator: {},
    CP: {
      api: (url: string) => new Promise((resolve, reject) => replies.push({ url, resolve, reject })),
      toast: (_message: string, kind: string) => toasts.push(kind),
    },
    t: (key: string) => key,
    loadFleet() {},
    _loopback: false,
    setTimeout: (fn: () => void) => { timers.push({ id: nextTimer, fn }); return nextTimer++; },
    clearTimeout: (id: number) => { timers = timers.filter(timer => timer.id !== id); },
  });
  return {
    toasts,
    replies,
    /** Makes a token and lets the panel show its command. */
    async submit(id: number) {
      el('enroll-form').handlers.submit({ preventDefault() {} });
      await tick();
      replies.shift().resolve({ id, command: `cmd ${id}`, expires_at: '2026-12-03 10:00:00' });
      await tick();
    },
    /** Runs the waiting timer: the panel asks about its token. Returns that question. */
    async poll() {
      timers.shift()!.fn();
      await tick();
      return replies.shift();
    },
    async revoke() {
      el('enroll-revoke').handlers.click();
      await tick();
    },
    again: () => el('enroll-again').handlers.click(),
    state: () => ({
      status: el('enroll-status').textContent.replace('fleet.enroll.status.', ''),
      revokeHidden: el('enroll-revoke').hidden,
      timers: timers.length,
    }),
    revokeDisabled: () => !!el('enroll-revoke').disabled,
  };
}

/** A panel with one token, after one answer about it. */
async function answered(state: string, worker: object | null = null) {
  const panel = openPanel();
  await panel.submit(1);
  (await panel.poll()).resolve({ id: 1, state, worker });
  await tick();
  return panel;
}
const WAITING = { status: 'waiting', revokeHidden: false, timers: 1 };

describe('one token', () => {
  test('an unused token keeps waiting', async () => {
    expect((await answered('live')).state()).toMatchObject({ status: 'waiting', timers: 1 });
  });

  test('a token whose server was removed stops waiting', async () => {
    // The token is spent, so no server can ever complete it: waiting would poll forever.
    expect((await answered('used')).state()).toEqual({ status: 'removed', revokeHidden: true, timers: 0 });
  });

  test.each([['revoked', null], ['expired', null], ['used', { name: 'b', enrollment: 'pending' }]])(
    'no Revoke button once the token cannot be revoked: %s', async (state, worker) => {
      expect((await answered(state, worker)).state().revokeHidden).toBe(true);
    });

  test('a server past its confirm window is told what to do', async () => {
    expect((await answered('used', { name: 'b', enrollment: 'incomplete' })).state().status).toBe('incomplete');
  });

  test('such a server that then uses its key still finishes', async () => {
    // A server that was off can still confirm the key it saved, so the panel keeps checking.
    const panel = await answered('used', { name: 'b', enrollment: 'incomplete' });
    (await panel.poll()).resolve({ id: 1, state: 'used', worker: { name: 'b', enrollment: 'confirmed', reachable: true } });
    await tick();
    expect(panel.state().status).toBe('ready');
  });

  test('a second click on Revoke sends nothing and shows no error', async () => {
    const panel = openPanel();
    await panel.submit(1);
    await panel.revoke();
    await panel.revoke();
    expect(panel.replies).toHaveLength(1);
    panel.replies.shift().resolve({ revoked: true });
    await tick();
    expect(panel.state().status).toBe('revoked');
    expect(panel.toasts).toEqual([]);
  });

  test('a poll in flight during a revoke starts no new wait', async () => {
    const panel = openPanel();
    await panel.submit(1);
    const inflight = await panel.poll();
    await panel.revoke();
    panel.replies.pop().resolve({ revoked: true });
    await tick();
    inflight.resolve({ id: 1, state: 'live', worker: null });
    await tick();
    expect(panel.state()).toMatchObject({ status: 'revoked', timers: 0 });
  });
});

describe('a late reply for the previous token', () => {
  /** The panel shows token 2 while `ask` for token 1 has no answer yet. */
  async function second(ask: 'poll' | 'revoke') {
    const panel = openPanel();
    await panel.submit(1);
    const old = ask === 'poll' ? await panel.poll() : (await panel.revoke(), panel.replies.pop());
    panel.again();
    await panel.submit(2);
    return { panel, old };
  }

  test('an answer leaves the next one alone', async () => {
    const { panel, old } = await second('poll');
    old.resolve({ id: 1, state: 'used', worker: { name: 'a', enrollment: 'confirmed', reachable: false } });
    await tick();
    expect(panel.state()).toEqual(WAITING);
  });

  test('a failed answer starts no second poll', async () => {
    const { panel, old } = await second('poll');
    old.reject(new Error('offline'));
    await tick();
    expect(panel.state().timers).toBe(1);
  });

  test('a revoke leaves the next one alone', async () => {
    const { panel, old } = await second('revoke');
    old.resolve({ revoked: true });
    await tick();
    expect(panel.state()).toEqual(WAITING);
  });

  test('a failed revoke is still reported', async () => {
    // The owner asked to cancel that token, so a failure must not pass in silence.
    const { panel, old } = await second('revoke');
    old.reject(new Error('locked'));
    await tick();
    expect(panel.toasts).toEqual(['error']);
    expect(panel.revokeDisabled()).toBe(false);
    expect(panel.state()).toMatchObject({ status: 'waiting', revokeHidden: false });
  });
});

test.each(['removed', 'incomplete'])('a server that still runs the worker is told how to rejoin: %s', status => {
  // A new setup command stops on a server where a worker already runs, so the
  // message names the step that works there: the new token in its .env.
  const text = JSON.parse(read('i18n/en.json'))[`fleet.enroll.status.${status}`];
  expect(text).toContain('CASHPILOT_ENROLL_TOKEN');
  expect(text).toContain('docker compose up -d');
});
