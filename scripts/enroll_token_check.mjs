// The one-use expiry line of Fleet's "Add a box" token (fleet.html) says the
// token still works. It must go once the token cannot work any more: revoked
// from the page, or found revoked, expired or used by the poll.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
import './i18n_stub.mjs';

const source = readFileSync('app/templates/fleet.html', 'utf8');
const from = source.indexOf('  // Add a box, new server with a one-time token.');
const to = source.indexOf('\n\n  loadApiKeyStatus();', from);
assert(from >= 0 && to > from);

function run(pollView) {
  const elements = new Map();
  const el = id => {
    if (!elements.has(id)) {
      const listeners = {};
      elements.set(id, {
        id, hidden: false, textContent: '', value: '', className: '', disabled: false, listeners,
        addEventListener: (type, fn) => { listeners[type] = fn; },
        focus() {}, reset() {},
      });
    }
    return elements.get(id);
  };
  const timers = [];
  const api = async (path, opts = {}) => {
    if (opts.method === 'POST') return {id: 7, command: 'docker run ...', expires_at: '2026-12-15 21:59:00'};
    if (opts.method === 'DELETE') return {status: 'revoked'};
    return pollView;
  };
  vm.runInNewContext(source.slice(from, to), {
    t: globalThis.t,
    document: {getElementById: el},
    window: {location: {origin: 'http://ui'}},
    _loopback: false,
    CP: {api, toast() {}},
    setTimeout: fn => { timers.push(fn); return timers.length; },
    clearTimeout() {},
    loadFleet() {},
    Date, isNaN, String,
  });
  return {el, timers};
}

async function generated(pollView) {
  const page = run(pollView);
  await page.el('enroll-form').listeners.submit({preventDefault() {}});
  assert.match(page.el('enroll-expires').textContent, /works once/);
  assert.equal(page.el('enroll-expires').hidden, false);
  return page;
}

const revoked = await generated({state: 'live', worker: null});
await revoked.el('enroll-revoke').listeners.click();
assert.match(revoked.el('enroll-status').textContent, /revoked/i);
assert.equal(revoked.el('enroll-expires').hidden, true, 'A revoked token must not still say it works once until a time');

for (const state of ['revoked', 'expired', 'used']) {
  const page = await generated({state, worker: null});
  await page.timers.shift()();
  assert.equal(page.el('enroll-expires').hidden, true, `A ${state} token must not still say it works once`);
}

const live = await generated({state: 'live', worker: null});
await live.timers.shift()();
assert.equal(live.el('enroll-expires').hidden, false, 'A live token keeps its expiry');

// A new token after a revoked one shows its own expiry again.
await revoked.el('enroll-again').listeners.click();
await revoked.el('enroll-form').listeners.submit({preventDefault() {}});
assert.equal(revoked.el('enroll-expires').hidden, false);

console.log('The enrollment token expiry shows only while the token can still work.');
