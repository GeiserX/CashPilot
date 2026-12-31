"""Daily rewards in the browser: the real claim functions of app.js, run in node.

* A paused auto-claim row tells the owner to claim on the provider's page and
  then press Resume, so the owner's row links that page next to Resume.
  Everyone else gets no Resume button, so their text does not ask for it.
* On the service detail, the auto-claim switch comes first and the reason it
  is or is not offered sits under it, as docs/daily-rewards.md says.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
APP_JS = ROOT / "app/static/js/app.js"

_HARNESS = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
const grab = name => {
  const i = src.indexOf(`function ${name}(`);
  if (i < 0) throw new Error(`${name} is not in app.js`);
  const end = src.indexOf('\n  }\n', i);
  if (end < 0) throw new Error(`${name} has no end in app.js`);
  return src.slice(src.lastIndexOf('\n', i) + 1, end + 4);
};
const constsStart = src.indexOf('  const CLAIM_TAGS = {');
const constsEnd = src.indexOf('\n', src.indexOf('  const CLAIM_RESULTS = ['));
if (constsStart < 0 || constsEnd < 0) throw new Error('the claim constants are not in app.js');
const fns = ['hasReferral', 'webLink', 'accountLink', 'citationLink', 'claimTime', 'claimWindow', 'claimResult', 'claimAmount', 'claimAutoReason', 'claimPausedText',
  'claimResumeButton', 'claimRow', 'claimAutoSwitch', 'claimAutoState', 'loadDailyRewardCard']
  .map(grab).join('\n');

const el = { 'daily-reward-card': { style: {} }, 'daily-reward-body': { innerHTML: '' } };
const document = { getElementById: id => el[id] || null };
let listed = { items: [] };
// Each test's answers: a value, or an Error the read rejects with; ``gate``
// holds a read until the test lets it go.
let answers = {};
let gate = null;
const api = async url => {
  if (gate) await gate(url);
  const answer = url in answers ? answers[url] : (url === '/api/claims' ? listed : { entries: [] });
  if (answer instanceof Error) throw answer;
  return answer;
};
const console = { warn() {}, log: (...a) => globalThis.console.log(...a) };
const stubs = {
  escapeHtml: s => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;'),
  formatAmount: n => String(n),
  obligationDate: s => String(s),
};
const names = Object.keys(stubs);
const run = new Function('document', 'api', 't', 'console', ...names,
  `let _isOwner = true; let _canWrite = true; let _dailyReward = null; let _dailyRewardLoad = 0;
   ${src.slice(constsStart, constsEnd)}
   ${fns};
   return { as(owner, writer) { _isOwner = owner; _canWrite = writer; }, claimRow, loadDailyRewardCard,
     shown() { return _dailyReward && _dailyReward.svc.slug; } };`,
)(document, api, globalThis.t, console, ...names.map(n => stubs[n]));

const paused = why => ({
  slug: 'acme', name: 'Acme', what: 'Monthly pool', how: '', window: 'month', hours: null, claim: 'dashboard',
  url: 'https://acme.example/rewards', manual: 'call', due: null, state: 'needs_you', last: null,
  auto: { offered: true, enabled: true, paused: why, verdict: 'allowed', next_attempt_at: null },
});

(async () => {
  const rows = {};
  for (const [role, owner, writer] of [['owner', true, true], ['writer', false, true], ['reader', false, false]]) {
    run.as(owner, writer);
    rows[role] = { captcha: run.claimRow(paused('captcha')), auth: run.claimRow(paused('auth')) };
  }
  const svc = { slug: 'acme', name: 'Acme', daily_reward: { exists: true, what: 'Monthly pool', window: 'month',
    claim: 'dashboard', url: 'https://acme.example/rewards',
    auto_claim: { verdict: 'forbidden', source: 'https://acme.example/terms', clause: 'no bots' } } };
  run.as(true, true);
  await run.loadDailyRewardCard(svc);
  const detail = el['daily-reward-body'].innerHTML;

  // Auto-claim on, as the live row says; then each read fails on its own.
  const myst = { ...svc, slug: 'myst', daily_reward: { ...svc.daily_reward, auto_claim: { verdict: 'allowed' } } };
  const on = { slug: 'myst', state: 'unknown', auto: { offered: true, enabled: true, verdict: 'allowed', next_attempt_at: null } };
  const logUrl = slug => `/api/claims/${slug}/log?limit=10`;
  answers = { '/api/claims': new Error('HTTP 503') };
  await run.loadDailyRewardCard(myst);
  const claimsFailed = el['daily-reward-body'].innerHTML;
  answers = { '/api/claims': { items: [on] }, [logUrl('myst')]: new Error('HTTP 500') };
  await run.loadDailyRewardCard(myst);
  const logFailed = el['daily-reward-body'].innerHTML;

  // Open acme, then myst while acme's reads still wait; acme answers last.
  answers = { '/api/claims': { items: [on] }, [logUrl('myst')]: { entries: [] } };
  let release;
  const held = new Promise(resolve => { release = resolve; });
  gate = url => (url === logUrl('acme') ? held : null);
  const first = run.loadDailyRewardCard(svc);
  gate = null;
  await run.loadDailyRewardCard(myst);
  release();
  await first;
  const stale = { body: el['daily-reward-body'].innerHTML, shown: run.shown() };
  console.log(JSON.stringify({ rows, detail, claimsFailed, logFailed, stale }));
})().catch(err => { console.log(JSON.stringify({ error: String(err && err.stack || err) })); });
"""


@pytest.fixture(scope="module")
def result():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS)],
        capture_output=True,
        text=True,
        check=True,
        timeout=60,
    )
    data = json.loads(out.stdout)
    assert "error" not in data, data.get("error")
    return data


OPEN_LINK = 'href="https://acme.example/rewards"'


class TestPausedRow:
    def test_the_owner_gets_the_providers_page_next_to_resume(self, result):
        row = result["rows"]["owner"]["captcha"]
        assert "press Resume" in row and 'data-action="claimRewardResume"' in row
        assert OPEN_LINK in row and row.index(OPEN_LINK) < row.index('data-action="claimRewardResume"')
        # A plain link: the Claim route would claim in place, and a pause refuses it.
        link = row[row.rfind("<a ", 0, row.index(OPEN_LINK)) : row.index("</a>", row.index(OPEN_LINK))]
        assert "data-action" not in link

    def test_a_refused_login_is_fixed_in_settings_not_on_the_providers_page(self, result):
        row = result["rows"]["owner"]["auth"]
        assert "Settings" in row and 'data-action="claimRewardResume"' in row
        assert OPEN_LINK not in row

    @pytest.mark.parametrize("role", ["writer", "reader"])
    def test_nobody_else_is_told_to_press_a_button_they_do_not_have(self, result, role):
        for row in result["rows"][role].values():
            assert "claimRewardResume" not in row
            assert "Resume" not in row.replace("resume it", "")
            assert "Only the owner can resume it." in row


class TestDetailCard:
    def test_the_reason_sits_under_the_switch(self, result):
        detail = result["detail"]
        switch = detail.index('class="claim-switch"')
        reason = detail.index('class="claim-auto"')
        assert switch < reason < detail.index("claim-log-h")
        # Not offered: the switch is off and greyed out.
        tag = detail[detail.rfind("<input", 0, reason) : detail.index(">", detail.rfind("<input", 0, reason))]
        assert " disabled" in tag and " checked" not in tag


class TestFailedReads:
    def test_a_failed_state_read_is_not_shown_as_auto_claim_off(self, result):
        card = result["claimsFailed"]
        assert "claimRewardAuto" not in card and "Failed to load: HTTP 503" in card
        # The log still loaded.
        assert "claim-log-h" in card

    def test_a_failed_log_read_keeps_the_live_switch(self, result):
        card = result["logFailed"]
        tag = card[card.index("<input") : card.index(">", card.index("<input"))]
        assert "claimRewardAuto" in tag and " checked" in tag and " disabled" not in tag
        assert "Failed to load: HTTP 500" in card[card.index("claim-log-h") :]


def test_a_load_another_overtook_draws_nothing(result):
    stale = result["stale"]
    assert stale["shown"] == "myst"
    assert 'data-a1="myst"' in stale["body"] and 'data-a1="acme"' not in stale["body"]
