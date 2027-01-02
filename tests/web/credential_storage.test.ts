// The Settings cards for the encryption key and the earner credentials say the right thing.
//
// encryptionKeyStatusHtml, earnerSecretsHtml and the overview that fills the
// "Needs your attention" block run from the real app.js, with the real i18n.js
// and en.json, so a message that lost an argument or a select that lost a
// branch shows here.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, escapeHtml, functionSource, lift, read, t } from './lib/web.ts';

const src = read(APP_JS);

// ---- The key card ----

const keyCard = lift(functionSource(src, 'encryptionKeyStatusHtml'), ['encryptionKeyStatusHtml'], { t, escapeHtml });

/** The paragraphs of the key card for one key status. */
function key(status = {}): string[] {
  const html: string = keyCard.encryptionKeyStatusHtml({
    source: 'data', file: null, data_file: '/data/.fernet_key', data_copy: 'same',
    env_same: false, outside: false, removable: false, ...status,
  });
  return [...html.matchAll(/<p[^>]*>(.*?)<\/p>/g)].map(m => m[1]);
}
const some = (lines: string[], ...words: string[]) => lines.some(line => words.some(w => line.includes(w)));

describe('the key card', () => {
  test('a default install is told its key sits with the data', () => {
    const lines = key();
    expect(lines).toHaveLength(1);
    expect(lines[0]).toContain('in the data folder (/data/.fernet_key)');
    expect(lines[0]).toContain('can decrypt every stored credential');
  });

  test('the same key in the variable offers the way out', () => {
    expect(some(key({ env_same: true, removable: true }), 'CASHPILOT_ENCRYPTION_KEY holds the same key')).toBe(true);
  });

  test('a key file with a copy left asks to delete the copy', () => {
    const lines = key({ source: 'file', file: '/run/secrets/k', removable: true });
    expect(lines[0]).toContain('comes from /run/secrets/k, outside the data folder');
    expect(lines[1]).toContain('still in the data folder (/data/.fernet_key)');
    expect(lines.some(line => line.startsWith('Done'))).toBe(false);
  });

  test('a key file inside the data folder is said to be there', () => {
    const lines = key({ source: 'file', file: '/data/key', file_inside: true });
    expect(lines[0]).toContain('in the data folder (/data/key)');
    expect(some(lines, 'outside the data folder', 'still in the data folder')).toBe(false);
  });

  test('a finished move says done', () => {
    const lines = key({ source: 'file', file: '/run/secrets/k', data_copy: 'none', outside: true });
    expect(lines).toHaveLength(2);
    expect(lines[1]).toStartWith('Done: the data folder holds no copy of the key');
  });

  test('another key left in the folder is named and kept', () => {
    const lines = key({ source: 'file', file: '/run/secrets/k', data_copy: 'different' });
    expect(some(lines, 'older key file (/data/.fernet_key) that is not the key in use')).toBe(true);
  });

  test('a path is escaped', () => {
    expect(key({ source: 'file', file: '/run/<b>' })[0]).toContain('/run/&lt;b&gt;');
  });
});

// ---- The earner card and the overview, cut out of app.js by their comment markers ----

const blocks = [
  cut(src, "  // The fleet's totals: earners whose passwords", '  let _earnerRows = [];'),
  cut(src, '  const CREDENTIAL_STATUS = {', '  // The status chip of one credential'),
  cut(src, '  function disabledAccountAnchor(', '  function pollControlKey('),
  cut(src, '  // "a", "a and b", "a, b and c"', '  // The attention rows as HTML.'),
];
const { earnerSecretsHtml, settingsOverview: overview } = lift(
  `let _collectorNames = {};\n${blocks.join('\n')}`, ['earnerSecretsHtml', 'settingsOverview'], { t, escapeHtml });

/** The words of the HTML, one space between tags. */
const words = (html: string) => html.replace(/<[^>]+>/g, ' ').trim().split(/\s+/).join(' ');
const box = (row = {}) => ({ worker_id: 1, worker: 'box-a', kind: 'docker', mode: 'env', in_file: 0, in_config: 0, ...row });
const NO_COUNTS = { in_file: null, in_config: null };

describe('the earner credentials card', () => {
  test('no worker', () => {
    expect(words(earnerSecretsHtml([]))).toBe('No workers yet.');
  });

  test.each([
    [box({ mode: 'file', in_file: 3, in_config: 0 }), 'A file', 'Nothing to do'],
    [box({ mode: 'file', in_file: 2, in_config: 1 }), 'A file', 'Redeploy 1 earner'],
    [box({ mode: 'env', in_config: 4 }), 'Container settings', 'Turn on file mode'],
    [box({ mode: 'unavailable', in_config: 4 }), 'Cannot use a file', 'Use the standard worker image'],
    [box({ mode: null }), 'Too old to say', 'Update the worker first'],
    [box({ kind: 'android', mode: null, ...NO_COUNTS }), 'No containers', 'Nothing to do: a phone'],
    [box({ kind: 'desktop', mode: null, ...NO_COUNTS }), 'Too old to say', 'Update CashPilot Club Desktop'],
    [box({ kind: 'desktop', mode: 'file', ...NO_COUNTS }), 'A file', 'File mode is on'],
  ])('each box says its mode and what to do: %j', (row, mode, todo) => {
    const text = words(earnerSecretsHtml([row]));
    expect(text).toContain(mode);
    expect(text).toContain(todo);
  });

  test('the meter counts earners, not boxes', () => {
    const text = words(earnerSecretsHtml([
      box({ worker_id: 1, mode: 'file', in_file: 5, in_config: 3 }),
      box({ worker_id: 2, worker: 'box-b', in_config: 4 }),
      box({ worker_id: 3, worker: 'phone', kind: 'android', mode: null, ...NO_COUNTS }),
      box({ worker_id: 4, worker: 'box-c', ...NO_COUNTS }),
    ]));
    expect(text).toContain('5 of 12 earners protected');
    expect(text).toContain('In a file: 5');
    expect(text).toContain('In container settings: 7');
    // box-c only: a phone runs no containers, so it has nothing to report.
    expect(text).toContain('Not reported: 1 box');
    expect(text).not.toContain('{');
  });

  // A Desktop has no compose file and no worker image, whatever mode it reports.
  test.each([
    [{ mode: 'env', in_config: 4 }, 'Start CashPilot Club Desktop with the environment variable'],
    [{ mode: 'unavailable', in_config: 4 }, 'Update CashPilot Club Desktop'],
    [{ mode: 'file', in_file: 1, in_config: 2 }, 'Redeploy 2 earners in CashPilot Club Desktop'],
    [{ mode: 'file', in_file: 3, in_config: 0 }, 'Nothing to do'],
  ])('a desktop never gets Docker steps: %j', (row, todo) => {
    const html = earnerSecretsHtml([box({ kind: 'desktop', ...row })]);
    expect(words(html)).toContain(todo);
    expect(html).not.toContain('toggleEarnerSteps'); // Show steps are the Docker worker's steps
    expect(html).not.toContain('#set-about'); // a Desktop updates itself, not from About
    expect(words(html)).not.toContain('standard worker image');
    expect(words(html)).not.toContain('Turn on file mode Show');
  });

  test('a box without counts says not reported', () => {
    const text = words(earnerSecretsHtml([box({ mode: 'file', ...NO_COUNTS })]));
    expect(text.split('not reported')).toHaveLength(3);
  });

  test('a name is escaped', () => {
    const html = earnerSecretsHtml([box({ worker: '<b>x</b>' })]);
    expect(html).not.toContain('<b>x</b>');
    expect(html).toContain('&lt;b&gt;x&lt;/b&gt;');
  });
});

const LOADED = {
  collectors: {
    meta: [
      { slug: 'alpha', name: 'Alpha', fields: [{ key: 'alpha_token', required: true, secret: true }] },
      { slug: 'beta', name: 'Beta', fields: [{ key: 'beta_email', required: true }] },
    ],
    config: { _secrets: { alpha_token: true } },
  },
  health: [],
  identities: [{ kind: 'env', status: 'active' }],
  key: { source: 'file', outside: true, removable: false },
  earners: [box({ mode: 'file', in_file: 2, in_config: 0 })],
  env: [],
  drafts: 0,
  update: { box: 'box-a', info: { known: true, latest: '3.1.0', current_display: 'v3.1.0' } },
  alerts: { collected: true, last_run_age_seconds: 720 },
};
const without = (part: string) => Object.fromEntries(Object.entries(LOADED).filter(([name]) => name !== part));
const whats = (out: any): string[] => out.rows.map((r: any) => r.what);
const rowsOf = (out: any, what: string): any[] => out.rows.filter((r: any) => r.what === what);
const FAILED_RUN = '1 collector failed its last run';

describe('the attention block', () => {
  test('a tidy install needs nothing and says what is in order', () => {
    const out = overview(LOADED);
    expect(out.rows).toEqual([]);
    expect(out.done).toBeTruthy();
    expect(out.failed).toBeFalsy();
    for (const line of ['1 of 2 services set up', 'Last collection 12 min ago', 'Key outside the data folder',
      '2 of 2 protected', 'box-a runs v3.1.0, the newest release']) expect(out.fine).toContain(line);
    expect(out.status['set-earner-secrets']).toEqual({ text: '2 of 2 protected', tone: 'ok' });
  });

  test('every problem gets a row with a way to fix it', () => {
    const out = overview({
      ...LOADED,
      collectors: { ...LOADED.collectors, config: { _secrets: {}, beta_email: '' } },
      health: [{ service: 'alpha', field: 'token', status: 'expiring_soon', age_hours: 5 }],
      key: { source: 'data', outside: false, removable: false },
      earners: [
        box({ worker_id: 1, in_config: 3 }),
        box({ worker_id: 2, worker: 'box-b', mode: null }),
        box({ worker_id: 3, worker: 'phone', kind: 'android', mode: null, ...NO_COUNTS }),
      ],
    });
    expect(whats(out)).toContain('alpha login expires soon');
    expect(whats(out)).toContain('Encryption key in the data folder');
    expect(whats(out)).toContain('Earner passwords are in Docker');
    expect(whats(out)).toContain('1 box is too old to report'); // the phone is not a box that an update fixes
    for (const row of out.rows) {
      expect(row.href).toStartWith('#');
      expect(row.label).toBeTruthy();
    }
    expect(out.status['set-key'].tone).toBe('warn');
    expect(out.status['set-earner-secrets']).toEqual({ text: '0 of 3 protected', tone: 'warn' });
  });

  const rejected = { service: 'alpha', status: 'likely_expired', age_hours: 1 };
  const twoFields = { ...LOADED, health: [{ ...rejected, field: 'email' }, { ...rejected, field: 'password' }] };

  test('a login turned down field by field is one row', () => {
    const out = overview(twoFields);
    const logins = rowsOf(out, 'alpha login has likely expired');
    expect(logins).toHaveLength(1);
    expect(logins[0].where).toBe('email and password');
    expect(out.status['credential-health-card'].tone).toBe('fail');
  });

  test('the health line counts logins, not fields', () => {
    expect(overview(twoFields).status['credential-health-card'].text).toBe('1 likely expired');
  });

  test('a collector that failed its last run gets a row', () => {
    const out = overview({
      ...LOADED,
      alerts: {
        collected: true, last_run_age_seconds: 600, collection_stale: false,
        alerts: [
          { kind: 'collector', platform: 'beta', error: 'HTTP 500' },
          { kind: 'collector', platform: 'alpha', error: '401' },
          { kind: 'image_update', platform: 'beta', error: '' },
        ],
      },
      health: [{ service: 'alpha', field: 'token', status: 'likely_expired', age_hours: 1 }],
    });
    const failed = rowsOf(out, FAILED_RUN);
    expect(failed).toHaveLength(2);
    expect(failed[0].why).toContain('beta');
    expect(failed[1].why).toContain('alpha');
    expect(some(whats(out), 'alpha login')).toBe(false); // the failure is the row, as in the bell
    const updates = out.rows.filter((r: any) => r.href === '/fleet#fleet-updates');
    expect(updates.map((r: any) => r.what)).toEqual(['App image updates']);
  });

  test('the tax export reminder points at payouts, not the dashboard', () => {
    const tax = {
      kind: 'reminder', category: 'tax_export', platform: 'Income export',
      error: 'Export 2026 before the filing season.', url: '/payouts#income-export-title',
    };
    const out = overview({ ...LOADED, alerts: { collected: true, alerts: [tax] } });
    // The Dashboard does not show this reminder.
    expect(out.rows.map((r: any) => [r.what, r.why, r.href])).toEqual([
      ['Income export', 'Export 2026 before the filing season.', '/payouts#income-export-title'],
    ]);
    expect(out.rows[0].label).toBe('Open the export');
  });

  test('an image update on its own is not a collector failure', () => {
    const alerts = { collected: true, alerts: [{ kind: 'image_update', platform: 'beta', error: 'Build waiting' }] };
    expect(overview({ ...LOADED, alerts }).rows.map((r: any) => [r.what, r.href]))
      .toEqual([['App image updates', '/fleet#fleet-updates']]);
  });

  test.each(['expiring_soon', 'likely_expired'])('an observed failure is never hidden by a forecast: %s', status => {
    const out = overview({
      ...LOADED,
      alerts: {
        collected: true, last_run_age_seconds: 60, collection_stale: false,
        alerts: [{ kind: 'collector', platform: 'alpha', error: '401' }],
      },
      health: [{ service: 'alpha', field: 'token', status, age_hours: 1 }],
    });
    const failed = rowsOf(out, FAILED_RUN);
    expect(failed).toHaveLength(1);
    expect(failed[0]).toMatchObject({ tone: 'fail', open: 'alpha' });
    expect(whats(out).some(what => what.startsWith('alpha login'))).toBe(false);
  });

  test('a stopped collection gets a row and no fine line', () => {
    const alerts = { collected: true, last_run_age_seconds: 4 * 3600, collection_stale: true, alerts: [] };
    const out = overview({ ...LOADED, alerts });
    const stale = rowsOf(out, 'Collection has stopped');
    expect(stale).toHaveLength(1);
    expect(stale[0].run).toBe('testCollectors');
    expect(stale[0].why).toContain('Last collection 4 hours ago');
    expect(some(out.fine, 'Last collection')).toBe(false);
  });

  test('an observed failure wins even without the collector card', () => {
    const alerts = { collected: true, alerts: [{ platform: 'alpha', error: 'HTTP 401' }] };
    const health = [{ service: 'alpha', field: 'token', status: 'expiring_soon' }];
    const out = overview({ ...LOADED, collectors: null, alerts, health });
    expect(whats(out)).toEqual([FAILED_RUN]);
    expect(out.rows[0].why).toContain('alpha');
    expect(out.rows[0].href).toBe('/');
  });

  test('a configured collector that has never run gets an attention row', () => {
    const out = overview({ ...LOADED, alerts: { collected: false, alerts: [] } });
    expect(whats(out)).toEqual(['Not collected yet']);
    expect(out.rows[0].run).toBe('testCollectors');
  });

  test('one checked box is no claim about the others', () => {
    const out = overview({ ...LOADED, update: { ...LOADED.update, boxes: 2 } });
    expect(some(out.fine, 'newest release')).toBe(false);
    expect(out.status['set-about']).toEqual({ text: 'box-a up to date. See About for each box', tone: '' });
  });

  test('a failed or pending alert read is never all clear', () => {
    const failed = overview({ ...LOADED, alerts: null });
    expect(failed.done).toBeTruthy();
    expect(failed.failed).toBeTruthy();
    expect(overview(without('alerts')).done).toBeFalsy();
  });

  test('a failed draft read clears the count and fails the check', () => {
    const failed = overview({ ...LOADED, drafts: null });
    expect(failed.done).toBeTruthy();
    expect(failed.failed).toBeTruthy();
    expect(failed.status).not.toHaveProperty('set-import');
  });

  test('a whole run failure is its own row', () => {
    // The server adds kind "collector" to an alert that has none, as /api/collector-alerts does.
    const out = overview({
      ...LOADED,
      alerts: {
        collected: true, last_run_age_seconds: 60, collection_stale: false,
        alerts: [
          { kind: 'collector', platform: 'collection', error: 'Collection run failed' },
          { kind: 'collector', platform: 'no-such-card', error: 'HTTP 500' },
        ],
      },
    });
    const run = rowsOf(out, 'The last collection run failed');
    expect(run).toHaveLength(1);
    expect(run[0]).toMatchObject({ run: 'testCollectors', href: '#set-collection' });
    const failing = rowsOf(out, FAILED_RUN);
    expect(failing).toHaveLength(1);
    expect(failing[0].why).toContain('no-such-card');
    expect(failing[0].href).toBe('/');
  });

  test('a provider that turned the account off gets a row', () => {
    const out = overview({
      ...LOADED,
      alerts: {
        collected: true, last_run_age_seconds: 60, collection_stale: false,
        alerts: [{ kind: 'account_disabled', platform: 'beta', error: 'Beta disabled the account' }],
      },
    });
    const off = rowsOf(out, '1 provider account is turned off');
    expect(off).toHaveLength(1);
    expect(off[0]).toMatchObject({ tone: 'fail', label: 'Open the dashboard', href: '/#account-disabled-beta' });
    expect(off[0].why).toContain('beta');
  });

  // The bell counts each alert, so Settings never says nothing to fix beside it.
  test.each(['account_disabled', 'activity_lan', 'container', 'docker', 'flatline', 'image_update', 'missing',
    'notice', 'payout', 'proxied', 'stall', 'worker'])('every alert the bell counts is a row: %s', kind => {
    const out = overview({
      ...LOADED,
      alerts: {
        collected: true, last_run_age_seconds: 60, collection_stale: false,
        alerts: [{ kind, platform: 'beta', error: 'sample' }],
      },
    });
    expect(out.rows).not.toBeEmpty();
  });

  // No count is no claim that the passwords are safe.
  test.each([
    { kind: 'desktop', mode: 'env' },
    { kind: 'desktop', mode: null },
    { mode: 'env' },
    { mode: 'unavailable' },
  ])('a box without counts is never all clear: %j', row => {
    const out = overview({ ...LOADED, earners: [box({ ...row, ...NO_COUNTS })] });
    const rows = rowsOf(out, '1 box may keep earner passwords in Docker');
    expect(rows).toHaveLength(1);
    expect(rows[0].href).toBe('#set-earner-secrets');
    expect(rows[0].why).toContain('box-a');
    expect(out.status['set-earner-secrets']).toEqual({ text: '1 box not counted', tone: 'warn' });
  });

  test('an old Docker box keeps its own row only', () => {
    const out = overview({ ...LOADED, earners: [box({ mode: null, ...NO_COUNTS })] });
    expect(whats(out)).toContain('1 box is too old to report');
    expect(whats(out)).not.toContain('1 box may keep earner passwords in Docker');
    expect(out.status['set-earner-secrets'].text).not.toBe('No earners to protect');
  });

  test('a file mode box without counts still needs attention', () => {
    const out = overview({ ...LOADED, earners: [box({ mode: 'file', ...NO_COUNTS })] });
    expect(whats(out)).toEqual(['1 box may keep earner passwords in Docker']);
    expect(out.rows[0].why).toContain('sends no earner count');
    expect(out.status['set-earner-secrets']).toEqual({ text: '1 box not counted', tone: 'warn' });
  });

  test('a collector with only an optional value counts as set up', () => {
    const storj = { slug: 'storj', name: 'Storj', fields: [{ key: 'storj_api_url', required: false }] };
    const out = overview({
      ...LOADED,
      collectors: {
        meta: [...LOADED.collectors.meta, storj],
        config: { ...LOADED.collectors.config, storj_api_url: 'http://storj.example:14002' },
      },
    });
    expect(out.fine).toContain('2 of 3 services set up');
  });

  test('an older key file is named only when there is one', () => {
    const status = (data_copy: string) =>
      overview({ ...LOADED, key: { source: 'file', outside: false, data_copy } }).status['set-key'].text;
    expect(status('none')).not.toBe('An older key file is left');
    expect(status('different')).toBe('An older key file is left');
  });

  test('the key copy row says it opens the key card', () => {
    const out = overview({ ...LOADED, key: { source: 'file', outside: false, removable: true, data_copy: 'same' } });
    const [row] = rowsOf(out, 'A copy of the key is in the data folder');
    expect(row).toMatchObject({ label: 'Open the key card', href: '#set-key' });
    expect(row.run).toBeFalsy();
  });

  test('with no collector set up it says so', () => {
    const out = overview({ ...LOADED, collectors: { ...LOADED.collectors, config: { _secrets: {} } } });
    expect(whats(out)).toContain('No collector set up yet');
    expect(some(out.fine, 'Last collection')).toBe(false);
  });

  test('it never says all clear before every check answered', () => {
    const out = overview(without('earners'));
    expect(out.rows).toEqual([]);
    expect(out.done).toBeFalsy();
  });

  test('a failed check is said', () => {
    const out = overview({ ...LOADED, key: null });
    expect(out.done).toBeTruthy();
    expect(out.failed).toBeTruthy();
  });
});
