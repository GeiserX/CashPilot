// What every dashboard test needs: the shipped files, the page's t(), and a way
// to run one function of app.js alone.
import { readFileSync } from 'node:fs';

// The folder that holds static/, templates/ and i18n/. The only place in
// tests/web that names it.
export const WEB = new URL('../../../app/', import.meta.url);

// mutations.test.ts sets this to run a test against a broken copy of one file:
// {"path", "from", "to"}.
const mutation = JSON.parse(process.env.CASHPILOT_WEB_MUTATION || 'null');

/** A shipped file as text, by its path below WEB. */
export function read(path: string): string {
  const text = readFileSync(new URL(path, WEB), 'utf8');
  if (mutation?.path !== path) return text;
  if (text.split(mutation.from).length !== 2) throw new Error(`mutation: not exactly once in ${path}: ${mutation.from}`);
  return text.replace(mutation.from, () => mutation.to);
}

export const APP_JS = 'static/js/app.js';

/** The text from `start` up to `end`. Fails when the block moved. */
export function cut(src: string, start: string, end: string): string {
  const from = src.indexOf(start);
  const to = src.indexOf(end, from);
  if (from < 0 || to <= from) throw new Error(`block moved: ${start}`);
  return src.slice(from, to);
}

/** One function of an indented script, by name. */
export function functionSource(src: string, name: string): string {
  return `${cut(src, `  function ${name}(`, '\n  }\n')}\n  }\n`;
}

/** Runs `code` with `globals` in place of the page's, and returns the `names` it declares. */
export function lift(code: string, names: string[], globals: Record<string, unknown> = {}): any {
  return new Function(...Object.keys(globals), `${code}\nreturn { ${names.join(', ')} };`)(...Object.values(globals));
}

/** The page's own i18n.js, with the English messages. */
function loadI18n(): any {
  const window: any = { CP_I18N: { lang: 'en', dir: 'ltr', messages: JSON.parse(read('i18n/en.json')) } };
  const document = { readyState: 'complete', querySelectorAll: () => [], cookie: '' };
  lift(read('static/js/i18n.js'), [], { window, document, navigator: { languages: ['en'], language: 'en' } });
  return window;
}
export const { t, CPI18N } = loadI18n();

export const escapeHtml = (s: unknown) => String(s)
  .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');
