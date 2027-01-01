// Daily rewards: the real claim functions of app.js.
//
// * A paused auto-claim row tells the owner to claim on the provider's page and
//   then press Resume, so the owner's row links that page next to Resume.
//   Everyone else gets no Resume button, so their text does not ask for it.
// * On the service detail, the auto-claim switch comes first and the reason it
//   is or is not offered sits under it, as docs/daily-rewards.md says.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, escapeHtml, functionSource, lift, read, t } from './lib/web.ts';

const src = read(APP_JS);
const NAMES = ['hasReferral', 'webLink', 'accountLink', 'citationLink', 'claimTime', 'claimWindow', 'claimResult',
  'claimAmount', 'claimAutoReason', 'claimPausedText', 'claimResumeButton', 'claimRow', 'claimAutoSwitch',
  'claimAutoState', 'loadDailyRewardCard'];
const CODE = [
  'let _isOwner = true; let _canWrite = true; let _dailyReward = null; let _dailyRewardLoad = 0;',
  cut(src, '  const CLAIM_TAGS = {', '  const CLAIM_RESULTS = ['),
  cut(src, '  const CLAIM_RESULTS = [', '\n'),
  ...NAMES.map(name => functionSource(src, name)),
].join('\n');

/** A page; `api` answers its reads, and an Error is a failed read. */
function makePage(api: (url: string) => unknown = () => ({ items: [], entries: [] })) {
  const body = { innerHTML: '' };
  const elements: any = { 'daily-reward-card': { style: {} }, 'daily-reward-body': body };
  const run = lift(CODE, ['claimRow', 'loadDailyRewardCard',
    'as: (owner, writer) => { _isOwner = owner; _canWrite = writer; }',
    'shown: () => _dailyReward && _dailyReward.svc.slug'], {
    document: { getElementById: (id: string) => elements[id] || null },
    api: async (url: string) => {
      const answer = await api(url);
      if (answer instanceof Error) throw answer;
      return answer;
    },
    t, escapeHtml, formatAmount: String, obligationDate: String, console: { warn() {} },
  });
  return { ...run, body };
}

const OPEN_LINK = 'href="https://acme.example/rewards"';
const RESUME = 'data-action="claimRewardResume"';
const paused = (why: string) => ({
  slug: 'acme', name: 'Acme', what: 'Monthly pool', how: '', window: 'month', hours: null, claim: 'dashboard',
  url: 'https://acme.example/rewards', manual: 'call', due: null, state: 'needs_you', last: null,
  auto: { offered: true, enabled: true, paused: why, verdict: 'allowed', next_attempt_at: null },
});
const row = (why: string, owner = true, writer = true): string => {
  const page = makePage();
  page.as(owner, writer);
  return page.claimRow(paused(why));
};

describe('a paused row', () => {
  test('the owner gets the provider\'s page next to Resume', () => {
    const html = row('captcha');
    expect(html).toContain('press Resume');
    expect(html).toContain(OPEN_LINK);
    expect(html.indexOf(OPEN_LINK)).toBeLessThan(html.indexOf(RESUME));
    // A plain link: the Claim route would claim in place, and a pause refuses it.
    const at = html.indexOf(OPEN_LINK);
    expect(html.slice(html.lastIndexOf('<a ', at), html.indexOf('</a>', at))).not.toContain('data-action');
  });

  test('a refused login is fixed in Settings, not on the provider\'s page', () => {
    const html = row('auth');
    expect(html).toContain('Settings');
    expect(html).toContain(RESUME);
    expect(html).not.toContain(OPEN_LINK);
  });

  test.each([['writer', true], ['reader', false]] as const)(
    'a %s is not told to press a button they do not have', (_role, writer) => {
      for (const why of ['captcha', 'auth']) {
        const html = row(why, false, writer);
        expect(html).not.toContain('claimRewardResume');
        expect(html.replaceAll('resume it', '')).not.toContain('Resume');
        expect(html).toContain('Only the owner can resume it.');
      }
    });
});

const acme = {
  slug: 'acme', name: 'Acme',
  daily_reward: {
    exists: true, what: 'Monthly pool', window: 'month', claim: 'dashboard', url: 'https://acme.example/rewards',
    auto_claim: { verdict: 'forbidden', source: 'https://acme.example/terms', clause: 'no bots' },
  },
};
const myst = { ...acme, slug: 'myst', daily_reward: { ...acme.daily_reward, auto_claim: { verdict: 'allowed' } } };
// Auto-claim on, as the live row says.
const ON = {
  items: [{ slug: 'myst', state: 'unknown', auto: { offered: true, enabled: true, verdict: 'allowed', next_attempt_at: null } }],
};
const logUrl = (slug: string) => `/api/claims/${slug}/log?limit=10`;
const firstInput = (html: string) => html.slice(html.indexOf('<input'), html.indexOf('>', html.indexOf('<input')));

describe('the detail card', () => {
  test('the reason sits under the switch', async () => {
    const page = makePage();
    await page.loadDailyRewardCard(acme);
    const html = page.body.innerHTML;
    const at = ['class="claim-switch"', 'class="claim-auto"', 'claim-log-h'].map(part => html.indexOf(part));
    expect(at[0]).toBeGreaterThanOrEqual(0);
    expect(at[1]).toBeGreaterThan(at[0]);
    expect(at[2]).toBeGreaterThan(at[1]);
    // Not offered: the switch is off and greyed out.
    expect(firstInput(html)).toContain(' disabled');
    expect(firstInput(html)).not.toContain(' checked');
  });

  test('a failed state read is not shown as auto-claim off', async () => {
    const page = makePage(url => (url === '/api/claims' ? new Error('HTTP 503') : { entries: [] }));
    await page.loadDailyRewardCard(myst);
    expect(page.body.innerHTML).not.toContain('claimRewardAuto');
    expect(page.body.innerHTML).toContain('Failed to load: HTTP 503');
    expect(page.body.innerHTML).toContain('claim-log-h'); // the log still loaded
  });

  test('a failed log read keeps the live switch', async () => {
    const page = makePage(url => (url === '/api/claims' ? ON : new Error('HTTP 500')));
    await page.loadDailyRewardCard(myst);
    const html = page.body.innerHTML;
    expect(firstInput(html)).toContain('claimRewardAuto');
    expect(firstInput(html)).toContain(' checked');
    expect(firstInput(html)).not.toContain(' disabled');
    expect(html.slice(html.indexOf('claim-log-h'))).toContain('Failed to load: HTTP 500');
  });

  test('a load another overtook draws nothing', async () => {
    // Open acme, then myst while acme's reads still wait; acme answers last.
    const held = Promise.withResolvers();
    const page = makePage(url => {
      if (url === '/api/claims') return ON;
      return url === logUrl('acme') ? held.promise : { entries: [] };
    });
    const first = page.loadDailyRewardCard(acme);
    await page.loadDailyRewardCard(myst);
    held.resolve({ entries: [] });
    await first;
    expect(page.shown()).toBe('myst');
    expect(page.body.innerHTML).toContain('data-a1="myst"');
    expect(page.body.innerHTML).not.toContain('data-a1="acme"');
  });
});
