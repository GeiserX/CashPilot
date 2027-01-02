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
