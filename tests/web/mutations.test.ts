// Proof that the tests in this folder can fail. Each row breaks one line of
// the shipped code, in memory only, and the named test must then go red.
//
// A new test file gets at least one row here. A row whose line is no longer in
// the product exactly once fails: give it the new line.
import { expect, test } from 'bun:test';
import { readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { APP_JS, read } from './lib/web.ts';

type Row = { file: string; breaks: string; path?: string; from: string; to: string };

const ROWS: Row[] = [
  // Values from outside reach the page as text.
  { file: 'outside_values_as_text', breaks: 'an unknown display code comes back as plain text',
    from: "const safeCode = String(currency).replace(/[^A-Za-z0-9$._-]/g, '')", to: 'const safeCode = String(currency)' },
  { file: 'outside_values_as_text', breaks: 'a reading currency with no rate comes back as plain text',
    from: "const safeNative = String(nativeCurrency).replace(/[^A-Za-z0-9$._-]/g, '')", to: 'const safeNative = String(nativeCurrency)' },
  { file: 'outside_values_as_text', breaks: 'a slug on a catalog card',
    from: "' service-card-deployed' : ''}\" data-slug=\"${escapeHtml(svc.slug)}\"", to: "' service-card-deployed' : ''}\" data-slug=\"${svc.slug}\"" },
  { file: 'outside_values_as_text', breaks: 'an env key on a setup form',
    from: 'data-slug="${escapeHtml(svc.slug)}" data-key="${escapeHtml(env.key)}"', to: 'data-slug="${escapeHtml(svc.slug)}" data-key="${env.key}"' },
  { file: 'outside_values_as_text', breaks: 'a payout method on a service detail',
    from: "method: escapeHtml(t('service_detail.payout_method.' + svc.payout_verified.method))", to: "method: t('service_detail.payout_method.' + svc.payout_verified.method)" },
  { file: 'outside_values_as_text', breaks: 'a slug on a collector',
    from: '<details class="collector-section" id="collector-${escapeHtml(col.slug)}">', to: '<details class="collector-section" id="collector-${col.slug}">' },
  { file: 'outside_values_as_text', breaks: 'platforms on a setup form',
    from: "const platforms = (svc.platforms || []).map(p => escapeHtml(platformName(p))).join(', ');", to: "const platforms = (svc.platforms || []).map(p => platformName(p)).join(', ');" },
  { file: 'outside_values_as_text', breaks: 'a non-https doc link is dropped', path: 'templates/fleet.html',
    from: "typeof f.docs === 'string' && /^https:\\/\\//i.test(f.docs)", to: "typeof f.docs === 'string'" },
  { file: 'outside_values_as_text', breaks: 'its id shows as text',
    from: 'const id = `device-link-${escapeHtml(slug)}`;\n    document', to: 'const id = `device-link-${slug}`;\n    document' },
  { file: 'outside_values_as_text', breaks: 'an address that is not a web address is left out',
    from: "return /^https?:\\/\\/[^\\/\\s]/i.test(text) ? text : '';", to: 'return text;' },

  { file: 'reported_values_as_text', breaks: 'shows its cpu as text', from: '`${escapeHtml(svc.cpu)}%`', to: '`${svc.cpu}%`' },
  { file: 'reported_values_as_text', breaks: 'shows its memory as text', from: 'memStr = escapeHtml(svc.memory);', to: 'memStr = svc.memory;' },
  { file: 'reported_values_as_text', breaks: 'shows the status of a copy as text',
    from: 'const iStatus = escapeHtml(status);', to: 'const iStatus = status;' },
  { file: 'reported_values_as_text', breaks: 'a copy number is a number',
    from: 'const copy = Number(inst.instance) || 1;', to: 'const copy = inst.instance || 1;' },
  { file: 'reported_values_as_text', breaks: 'a copy number is a number in the service detail',
    from: 'const copy = Number(inst.container.instance) || 1;', to: 'const copy = inst.container.instance || 1;' },
  { file: 'reported_values_as_text', breaks: 'a hint shows only its allowed tags',
    from: "['A', 'B', 'CODE'].includes(node.tagName)", to: "['A', 'B', 'CODE', 'TABLE'].includes(node.tagName)" },

  // Credentials.
  { file: 'credential_storage', breaks: 'a path is escaped', from: 'lines.map(line => `<p>${escapeHtml(line)}</p>`)', to: 'lines.map(line => `<p>${line}</p>`)' },
  { file: 'credential_storage', breaks: 'another key left in the folder is named and kept',
    from: "st.source !== 'data' && st.data_copy === 'different'", to: "st.source === 'data' && st.data_copy === 'different'" },
  { file: 'credential_storage', breaks: 'a name is escaped',
    from: "<span class=\"name-mono\">${escapeHtml(row.worker || '')}</span>", to: "<span class=\"name-mono\">${row.worker || ''}</span>" },
  { file: 'credential_storage', breaks: 'a desktop never gets Docker steps', from: "else if (kind === 'desktop') {", to: "else if (kind === 'none') {" },
  { file: 'settings_collectors', breaks: 'an accepted password clears even when the refresh fails',
    from: '      emptySentPasswords(slug, sent);\n', to: '' },
  { file: 'settings_collectors', breaks: 'its password is emptied even when the refresh fails',
    from: '      emptySentPasswords(slug, sent, { cleared: true });\n', to: '' },
  { file: 'settings_collectors', breaks: 'an older load keeps the newer environment',
    from: 'const staleEnv = envRead !== _settingsEnvReads;', to: 'const staleEnv = false;' },
  { file: 'settings_collectors', breaks: 'an older preview never replaces a newer one', path: 'static/js/import.js',
    from: "body: { source, files } });\n      if (seq !== previewSeq) return;", to: 'body: { source, files } });' },

  // One row or more for each remaining file, in the order of their names.
  { file: 'activity_page', breaks: 'two names never share an id', path: 'templates/activity.html',
    from: "return '_' + ('000' + c.charCodeAt(0).toString(16)).slice(-4);", to: "return '_';" },
  { file: 'activity_page', breaks: 'not attributable says why', path: 'templates/activity.html',
    from: "if (status === 'host_network' && CGROUP_REASON[reason])", to: 'if (false)' },
  { file: 'catalog_page_order', breaks: 'a tab lists by priority', from: 'const byPriority = (x, y) => (rank(x) - rank(y))', to: 'const byPriority = (x, y) => 0' },
  { file: 'catalog_page_order', breaks: 'an installed service that does not run', from: 'x.deployed && x.running !== false', to: 'x.deployed' },
  { file: 'claims', breaks: 'is not told to press a button they do not have', from: "    if (!_isOwner) return t('claims.paused.other');\n", to: '' },
  { file: 'currency_header_refresh', breaks: 'the header picker redraws the total',
    from: '        // loadDashboardStats redraws the header total; other pages must ask.\n        loadTopbarEarnings();', to: '' },
  { file: 'demo_export', breaks: "a dashboard on the visitor's own machine is not linked", path: '../scripts/ui_demo_export.mjs',
    from: 'if (LOOPBACK.has(host)) value.cashout.dashboard_url = null;', to: '' },
  { file: 'demo_export', breaks: 'the 30-day usage view', path: '../scripts/ui_demo_export.mjs',
    from: "url.searchParams.set('worker_id', start.worker_id);", to: '' },
  { file: 'desktop_critical_remove', breaks: 'is not asked for a delete it refuses',
    from: 'if (!isDesktopWorker(worker)) return false;', to: 'if (worker) return false;' },
  { file: 'earnings_age', breaks: 'two days is stale', from: 'stale: days >= STALE_READING_DAYS', to: 'stale: days > STALE_READING_DAYS' },
  { file: 'enroll_panel', breaks: 'an answer leaves the next one alone', path: 'templates/fleet.html',
    from: "      if (current !== asked || asked.revoked) return;\n      const w = view.worker;", to: '      const w = view.worker;' },
  { file: 'enroll_panel', breaks: 'a second click on Revoke sends nothing', path: 'templates/fleet.html',
    from: 'if (!current || btn.disabled) return;', to: 'if (!current) return;' },
  { file: 'fleet_zero_gross_tone', breaks: 'no price yet is a prompt', path: 'templates/fleet.html',
    from: 'm.monthly_gross === 0 && m.break_even_price_per_kwh != null', to: 'm.monthly_gross === 0' },
  { file: 'import_card', breaks: 'every draft goes to the workers ticked when it was pressed', path: 'static/js/import.js',
    from: 'await deploySlug(slug, targets, completed);', to: 'await deploySlug(slug, undefined, completed);' },
  { file: 'import_card', breaks: 'Forget says how to get the settings back', path: 'i18n/en.json',
    from: 'Forgot the imported settings for {slug}. Import the same file again', to: 'Forgot the imported settings for {slug}. Import a file' },
  { file: 'import_card', breaks: 'withdraws the old preview', path: 'static/js/import.js',
    from: "    ++previewSeq;\n    lastRequest = null;", to: '    ++previewSeq;' },
  { file: 'import_card', breaks: 'nothing ticked leaves Save off', path: 'static/js/import.js', from: 'applyPending || !ticked', to: 'applyPending' },
  { file: 'ipq_badge_tap', breaks: 'the explanation is in the page', path: 'static/js/ip_quality.js',
    from: '<div class="ipq-why">${why}</div>', to: '<div class="ipq-why"></div>' },
  { file: 'log_viewer', breaks: 'a line from another day dates every line', from: 'stamped.some(e => e.day !== today)', to: 'false' },
  { file: 'log_viewer', breaks: 'the title names', from: "t('logs.title_copy', {", to: "t('logs.title_worker', {" },
  { file: 'notifications', breaks: 'an ended session offers sign-in', from: "          status.append(' ', link);\n", to: '' },
  { file: 'notifications', breaks: 'the save time names its zone', from: ", timeZoneName: 'short' }) });", to: ' }) });' },
  { file: 'notifications', breaks: 'the form is inert and Save is off', from: '    if (box) box.inert = true;\n    if (saveBtn) saveBtn.disabled = true;\n    try {\n      const view',
    to: '    try {\n      const view' },
  { file: 'owner_form_errors_together', breaks: 'show both after one submit', path: 'templates/onboarding.html',
    from: 'showErrors(errEl, [passwordError, tokenError]);', to: 'showErrors(errEl, [tokenError]);' },
];

const here = fileURLToPath(new URL('.', import.meta.url));

function mustGoRed({ file, breaks, path = APP_JS, from, to }: Row) {
  // Checked here, not only in the run below: a stale row must not pass as a red test.
  expect(read(path).split(from)).toHaveLength(2);
  const run = Bun.spawnSync([process.execPath, 'test', `./${file}.test.ts`], {
    cwd: here,
    env: { ...process.env, NO_COLOR: '1', CASHPILOT_WEB_MUTATION: JSON.stringify({ path, from, to }) },
  });
  const out = run.stdout.toString() + run.stderr.toString();
  // The named test itself must fail on what it expects, not on a file that no longer loads.
  const failed = out.split('\n').filter(line => line.startsWith('(fail) ')).join('\n');
  expect(failed).toContain(breaks);
  expect(out).toContain('error: expect(');
}

test.each(ROWS.map(row => [row.file, row.breaks, row] as const))('%s: %s', (_file, _breaks, row) => mustGoRed(row), 30_000);

test('a row that matches no product line, or breaks nothing, fails', () => {
  const row = { file: 'reported_values_as_text', breaks: 'shows its cpu as text' };
  expect(() => mustGoRed({ ...row, from: 'no such line in app.js', to: '' })).toThrow();
  const from = '`${escapeHtml(svc.cpu)}%`';
  expect(() => mustGoRed({ ...row, from, to: from })).toThrow();
}, 30_000);

test('every test file has a row', () => {
  const files = readdirSync(here).filter(name => name.endsWith('.test.ts')).map(name => name.replace('.test.ts', ''));
  const covered = new Set(ROWS.map(row => row.file));
  expect(files.filter(name => name !== 'mutations' && !covered.has(name))).toEqual([]);
});
