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

/**
 * Each script element of a page: its start tag and its body. A browser reads the tag
 * name in any case and ends the body at the first `</script`, so this does the same,
 * by position and without a regular expression for the tag.
 */
export function scriptElements(html: string): { tag: string; body: string }[] {
  const lower = html.toLowerCase();
  const found: { tag: string; body: string }[] = [];
  let at = 0;
  for (;;) {
    const start = lower.indexOf('<script', at);
    if (start < 0) return found;
    at = start + '<script'.length;
    if (!' \t\n\r\f/>'.includes(lower[at] ?? '')) continue; // another tag, such as <scripts>
    const open = lower.indexOf('>', at);
    if (open < 0) return found;
    const close = lower.indexOf('</script', open);
    found.push({ tag: html.slice(start, open + 1), body: html.slice(open + 1, close < 0 ? html.length : close) });
    if (close < 0) return found;
    at = close;
  }
}

/** One function of an indented script, by name. */
export function functionSource(src: string, name: string): string {
  const head = ['  function ', '  async function '].map(kind => `${kind}${name}(`).find(line => src.includes(`\n${line}`));
  if (!head) throw new Error(`no function ${name}`);
  return `${cut(src, head, '\n  }\n')}\n  }\n`;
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

/** Runs `body` with the page in another time zone. */
export function inZone<T>(zone: string, body: () => T): T {
  const before = process.env.TZ;
  process.env.TZ = zone;
  try {
    return body();
  } finally {
    if (before === undefined) delete process.env.TZ;
    else process.env.TZ = before;
  }
}

/** Lets every promise that is ready run. */
export async function settle() {
  for (let i = 0; i < 20; i++) await new Promise(resolve => setImmediate(resolve));
}
