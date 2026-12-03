"""The Add a box panel's script, run in node against a page made of plain objects.

The script is taken from app/templates/fleet.html as it ships. Timers and API
replies are under the test's control, so each case can order them exactly.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

FLEET_HTML = Path(__file__).resolve().parents[1] / "app" / "templates" / "fleet.html"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const scenario = process.argv[process.argv.length - 1];
const start = "  (function () {\n    const form = document.getElementById('enroll-form');";
const from = src.indexOf(start);
const to = src.indexOf('\n  })();', from) + '\n  })();'.length;
if (from < 0 || to <= from) { console.log(JSON.stringify({ error: 'block moved' })); process.exit(0); }

const els = {};
const el = id => els[id] || (els[id] = {
  id, value: '', hidden: false, textContent: '', className: '', handlers: {},
  addEventListener(ev, fn) { this.handlers[ev] = fn; }, focus() {}, reset() { this.value = ''; },
});
el('enroll-form');
let timers = [];
let nextTimer = 1;
const replies = [];
const toasts = [];
const api = (url, opts) => new Promise((resolve, reject) => replies.push({ url, opts, resolve, reject }));
const env = {
  document: { getElementById: el, createRange() {} },
  window: { location: { origin: 'http://192.168.1.10:8080' }, getSelection() {} },
  navigator: {},
  CP: { api, toast(message, kind) { toasts.push(kind); } },
  t: (key) => key,
  loadFleet() {},
  _loopback: false,
  setTimeout: (fn) => { const id = nextTimer++; timers.push({ id, fn }); return id; },
  clearTimeout: (id) => { timers = timers.filter(x => x.id !== id); },
};
new Function(...Object.keys(env), src.slice(from, to))(...Object.values(env));

const tick = () => new Promise(r => setImmediate(r));
async function submit(id) {
  el('enroll-form').handlers.submit({ preventDefault() {} });
  await tick();
  replies.shift().resolve({ id, command: 'cmd ' + id, expires_at: '2026-12-03 10:00:00' });
  await tick();
}
async function runTimer() {
  const timer = timers.shift();
  timer.fn();
  await tick();
}
const report = () => console.log(JSON.stringify({
  status: el('enroll-status').textContent,
  revokeHidden: el('enroll-revoke').hidden,
  timers: timers.length,
  pending: replies.map(r => r.url),
  toasts,
  revokeDisabled: !!el('enroll-revoke').disabled,
}));

(async () => {
  if (scenario === 'removed') {
    await submit(1);
    await runTimer();
    replies.shift().resolve({ id: 1, state: 'used', worker: null });
    await tick();
  } else if (scenario === 'waiting') {
    await submit(1);
    await runTimer();
    replies.shift().resolve({ id: 1, state: 'live', worker: null });
    await tick();
  } else if (scenario === 'stale') {
    await submit(1);
    await runTimer();
    const old = replies.shift();
    el('enroll-again').handlers.click();
    await submit(2);
    old.resolve({ id: 1, state: 'used', worker: { name: 'a', enrollment: 'confirmed', reachable: false } });
    await tick();
  } else if (scenario === 'stale-error') {
    await submit(1);
    await runTimer();
    const old = replies.shift();
    el('enroll-again').handlers.click();
    await submit(2);
    old.reject(new Error('offline'));
    await tick();
  } else if (scenario === 'stale-revoke') {
    await submit(1);
    el('enroll-revoke').handlers.click();
    await tick();
    const revoke = replies.pop();
    el('enroll-again').handlers.click();
    await submit(2);
    revoke.resolve({ revoked: true });
    await tick();
  } else if (['revoked-elsewhere', 'expired', 'joined', 'incomplete'].includes(scenario)) {
    await submit(1);
    await runTimer();
    const views = {
      'revoked-elsewhere': { id: 1, state: 'revoked', worker: null },
      expired: { id: 1, state: 'expired', worker: null },
      joined: { id: 1, state: 'used', worker: { name: 'b', enrollment: 'pending' } },
      incomplete: { id: 1, state: 'used', worker: { name: 'b', enrollment: 'incomplete' } },
    };
    replies.shift().resolve(views[scenario]);
    await tick();
  } else if (scenario === 'incomplete-then-confirmed') {
    await submit(1);
    await runTimer();
    replies.shift().resolve({ id: 1, state: 'used', worker: { name: 'b', enrollment: 'incomplete' } });
    await tick();
    if (timers.length) {
      await runTimer();
      replies.shift().resolve({ id: 1, state: 'used', worker: { name: 'b', enrollment: 'confirmed', reachable: true } });
      await tick();
    }
  } else if (scenario === 'stale-revoke-fail') {
    await submit(1);
    el('enroll-revoke').handlers.click();
    await tick();
    const revoke = replies.pop();
    el('enroll-again').handlers.click();
    await submit(2);
    revoke.reject(new Error('locked'));
    await tick();
  } else if (scenario === 'double-revoke') {
    await submit(1);
    el('enroll-revoke').handlers.click();
    await tick();
    el('enroll-revoke').handlers.click();
    await tick();
    const first = replies.shift();
    const second = replies.shift();
    first.resolve({ revoked: true });
    await tick();
    if (second) { second.reject(new Error('not revocable')); await tick(); }
  } else if (scenario === 'poll-during-revoke') {
    await submit(1);
    await runTimer();
    const inflight = replies.shift();
    el('enroll-revoke').handlers.click();
    await tick();
    replies.pop().resolve({ revoked: true });
    await tick();
    inflight.resolve({ id: 1, state: 'live', worker: null });
    await tick();
  }
  report();
})();
"""


def _run(scenario: str) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, "-e", _HARNESS, str(FLEET_HTML), scenario],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_control_an_unused_token_keeps_waiting():
    result = _run("waiting")
    assert result["status"] == "fleet.enroll.status.waiting"
    assert result["timers"] == 1


def test_a_token_whose_server_was_removed_stops_waiting():
    """The token is spent, so no server can ever complete it: waiting would poll forever."""
    result = _run("removed")
    assert result["status"] == "fleet.enroll.status.removed"
    assert result["timers"] == 0
    assert result["revokeHidden"] is True


def test_a_reply_for_the_previous_token_leaves_the_next_one_alone():
    result = _run("stale")
    assert result["revokeHidden"] is False
    assert result["status"] == "fleet.enroll.status.waiting"
    assert result["timers"] == 1


def test_a_failed_reply_for_the_previous_token_starts_no_second_poll():
    result = _run("stale-error")
    assert result["timers"] == 1


def test_a_revoke_for_the_previous_token_leaves_the_next_one_alone():
    result = _run("stale-revoke")
    assert result["revokeHidden"] is False
    assert result["status"] == "fleet.enroll.status.waiting"
    assert result["timers"] == 1


def test_a_poll_that_was_in_flight_during_a_revoke_starts_no_new_wait():
    result = _run("poll-during-revoke")
    assert result["status"] == "fleet.enroll.status.revoked"
    assert result["timers"] == 0


@pytest.mark.parametrize("scenario", ["revoked-elsewhere", "expired", "joined"])
def test_no_revoke_button_once_the_token_cannot_be_revoked(scenario):
    """Revoked elsewhere, past its hour, or used by a server: a click could only fail or mislead."""
    assert _run(scenario)["revokeHidden"] is True


def test_a_second_click_on_revoke_sends_nothing_and_shows_no_error():
    result = _run("double-revoke")
    assert result["status"] == "fleet.enroll.status.revoked"
    assert result["toasts"] == []
    assert result["pending"] == []


def test_a_server_past_its_confirm_window_is_told_what_to_do():
    result = _run("incomplete")
    assert result["status"] == "fleet.enroll.status.incomplete"


def test_a_server_past_its_confirm_window_that_then_uses_its_key_still_finishes():
    """A server that was off can still confirm the key it saved, so the panel keeps checking."""
    assert _run("incomplete-then-confirmed")["status"] == "fleet.enroll.status.ready"


def test_a_failed_revoke_of_the_previous_token_is_still_reported():
    """The owner asked to cancel that token, so a failure must not pass in silence."""
    result = _run("stale-revoke-fail")
    assert result["toasts"] == ["error"]
    assert result["revokeHidden"] is False
    assert result["revokeDisabled"] is False
    assert result["status"] == "fleet.enroll.status.waiting"


@pytest.mark.parametrize("key", ["fleet.enroll.status.removed", "fleet.enroll.status.incomplete"])
def test_a_server_that_still_runs_the_worker_is_told_how_to_rejoin(key):
    """A new setup command stops on a server where a worker already runs, so the
    message names the step that works there: the new token in its .env."""
    en = json.loads((FLEET_HTML.parents[1] / "i18n" / "en.json").read_text(encoding="utf-8"))
    assert "CASHPILOT_ENROLL_TOKEN" in en[key]
    assert "docker compose up -d" in en[key]
