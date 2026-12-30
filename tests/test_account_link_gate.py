"""Account links show only once the service is in use.

An account link (cashout.dashboard_url, daily_reward.url, device_link.url,
support_url, a reminder's page) opens a page behind the provider's sign-in. For a
provider with a referral link, a new user who opens it before signing up can make
an account there without the referral code. So app.js renders every account link
through accountLink(), which hides it until the service is in use (svc.in_use, as
the API computes it). Before that the card offers only the referral signup link.

The daily reward card of a service not in use draws no link to the provider's
reward page; in use, it does; a provider without a referral link always keeps it.
This ran red on app.js before accountLink(). Every other surface, for every real
referral provider in both states, is in tests/test_referral_render_matrix.py.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
#: The app.js under test; TEST_APP_JS runs the same checks on another copy (an
#: older commit) to show they go red on it.
APP_JS = Path(os.environ.get("TEST_APP_JS") or ROOT / "app/static/js/app.js")

_HARNESS = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
const grab = (name, optional) => {
  const i = src.indexOf(`function ${name}(`);
  if (i < 0) { if (optional) return ''; throw new Error(`${name} is not in app.js`); }
  const end = src.indexOf('\n  }\n', i);
  return src.slice(src.lastIndexOf('\n', i) + 1, end + 4);
};
const constsStart = src.indexOf('  const CLAIM_TAGS = {');
const constsEnd = src.indexOf('\n', src.indexOf('  const CLAIM_RESULTS = ['));
const fns = [['hasReferral', true], ['webLink', true], ['accountLink', true], ['citationLink', true], ['claimTime'], ['claimWindow'], ['claimResult'],
  ['claimAmount'], ['claimAutoReason'], ['claimPausedText'], ['claimResumeButton'], ['claimAutoSwitch'],
  ['claimAutoState'], ['loadDailyRewardCard']].map(([n, o]) => grab(n, o)).join('\n');
const el = { 'daily-reward-card': { style: {} }, 'daily-reward-body': { innerHTML: '' } };
const document = { getElementById: id => el[id] || null };
const api = async url => (url === '/api/claims' ? { items: [] } : { entries: [] });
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
   return { loadDailyRewardCard };`,
)(document, api, globalThis.t, console, ...names.map(n => stubs[n]));
const base = { name: 'Clore', daily_reward: { exists: true, what: 'Daily bonus', window: 'day',
  claim: 'dashboard', url: 'https://clore.example/rewards', auto_claim: { verdict: 'forbidden' } } };
const referral = { code: 'ABC', signup_url: 'https://clore.example/register?ref=ABC' };
(async () => {
  const out = {};
  for (const [key, svc] of Object.entries({
    referral_not_in_use: { ...base, slug: 'a', referral, in_use: false },
    referral_in_use: { ...base, slug: 'b', referral, in_use: true },
    no_referral_not_in_use: { ...base, slug: 'c', in_use: false },
  })) {
    await run.loadDailyRewardCard(svc);
    out[key] = el['daily-reward-body'].innerHTML;
  }
  console.log(JSON.stringify(out));
})().catch(err => { console.log(JSON.stringify({ error: String(err && err.stack || err) })); });
"""

REWARD_LINK = 'href="https://clore.example/rewards"'


@pytest.fixture(scope="module")
def cards():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS)], capture_output=True, text=True, check=True, timeout=60
    )
    data = json.loads(out.stdout)
    assert "error" not in data, data.get("error")
    return data


class TestDailyRewardCard:
    def test_a_referral_provider_not_in_use_shows_no_reward_page_link(self, cards):
        assert "Daily bonus" in cards["referral_not_in_use"]
        assert REWARD_LINK not in cards["referral_not_in_use"]

    def test_the_link_shows_once_the_service_is_in_use(self, cards):
        assert REWARD_LINK in cards["referral_in_use"]

    def test_a_provider_without_a_referral_link_keeps_its_link(self, cards):
        assert REWARD_LINK in cards["no_referral_not_in_use"]
