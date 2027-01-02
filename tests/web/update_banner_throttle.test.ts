// The update banner shows a plain release at most once a week, a security one at once.
//
// Issue #715: a banner for each release teaches the operator to dismiss it
// unread. After a dismissal the banner stays hidden for a week whatever plain
// releases come. A release that fixes a security problem shows at once, until
// that release itself is dismissed. The two dismissals are kept apart.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, lift, read } from './lib/web.ts';

const CODE = cut(read(APP_JS), '  // A newer release is available (CashPilot-w0ss).', '  // The full ids and links of devices a provider says');
const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const NOW = 1_800_000_000_000;
type Store = Record<string, string>;

const release = (latest = 'v3.8.0', security_latest: string | null = null, more = {}) => ({
  enabled: true, known: true, current: '3.7.0', latest, behind: true, security: security_latest !== null, security_latest, ...more,
});
const dismissed = (version: string, age: number): Store => ({ 'cp-update-dismissed': version, 'cp-update-dismissed-at': String(NOW - age) });

/** Opens a page at `now`; `click` presses Dismiss. */
async function open(state: object, stored: Store = {}, { now = NOW, click = false, noStorage = false } = {}) {
  const store = { ...stored };
  let security = false;
  const banner = { hidden: true, classList: { toggle(c: string, on: boolean) { if (c === 'update-banner-security') security = on; } } };
  const els: any = {
    'update-banner': banner, 'update-banner-text': { textContent: '' }, 'update-banner-link': { href: '#' },
    'update-banner-dismiss': { onclick: null },
  };
  await lift(CODE, ['checkForUpdate'], {
    document: { getElementById: (id: string) => els[id] || null },
    localStorage: {
      getItem(key: string) { if (noStorage) throw new Error('denied'); return store[key] ?? null; },
      setItem(key: string, value: unknown) { if (noStorage) throw new Error('denied'); store[key] = String(value); },
    },
    Date: { now: () => now },
    t: (key: string, params: any) => `${key}|${params?.version}`,
    api: async () => state,
  }).checkForUpdate();
  const shown = !banner.hidden;
  if (click) {
    expect(shown).toBe(true);
    els['update-banner-dismiss'].onclick();
  }
  return { shown, text: els['update-banner-text'].textContent, link: els['update-banner-link'].href, security, store };
}

describe('a plain release', () => {
  test('shows when nothing was dismissed', async () => {
    const page = await open(release());
    expect(page).toMatchObject({ shown: true, security: false });
    expect(page.text).toStartWith('app.banner.update|');
    expect(page.link).toEndWith('/releases/tag/v3.8.0');
  });

  test.each([[3, false], [8, true]])('%p days after a dismissal, shown: %p', async (days, shown) => {
    expect((await open(release(), dismissed('v3.7.5', days * DAY))).shown).toBe(shown);
  });

  test('a dismissal starts the week', async () => {
    const { store } = await open(release(), {}, { click: true });
    expect(store).toEqual(dismissed('v3.8.0', 0));
    expect((await open(release('v3.9.0'), store, { now: NOW + 6 * DAY })).shown).toBe(false);
    expect((await open(release('v3.9.0'), store, { now: NOW + 7 * DAY })).shown).toBe(true);
  });

  test('a version dismissed under the old per-version rule stays dismissed', async () => {
    expect((await open(release(), { 'cp-update-dismissed': 'v3.8.0' })).shown).toBe(false);
  });

  test('disabled storage shows the banner', async () => {
    expect((await open(release(), {}, { noStorage: true })).shown).toBe(true);
  });

  test.each([
    ['nothing newer', release('v3.8.0', null, { behind: false })],
    ['a fix the server does not vouch for', release('v3.8.0', 'v3.7.6', { known: false, latest: null, behind: false, security: false })],
    ['a build without a version', release('v3.8.0', null, { current: 'dev', known: false, behind: false })],
  ])('%s shows nothing', async (_name, state) => {
    expect((await open(state)).shown).toBe(false);
  });
});

describe('a security release', () => {
  const FIX = release('v3.8.0', 'v3.7.6');

  test('shows an hour after a dismissal and links the notes of the fix', async () => {
    const page = await open(FIX, dismissed('v3.7.5', HOUR));
    expect(page).toMatchObject({ shown: true, security: true, text: 'app.banner.update_security|v3.7.6' });
    expect(page.link).toEndWith('/releases/tag/v3.7.6');
  });

  test('once dismissed it stays hidden, and a newer one shows at once', async () => {
    const { store } = await open(FIX, { 'cp-update-dismissed-at': String(NOW - HOUR) }, { click: true });
    expect(store).toMatchObject({ 'cp-update-dismissed-security': 'v3.7.6', 'cp-update-dismissed-at': String(NOW) });
    expect((await open(FIX, store, { now: NOW + HOUR })).shown).toBe(false);
    expect((await open(release('v3.8.1', 'v3.8.1'), store, { now: NOW + 2 * HOUR })).shown).toBe(true);
  });

  test('dismissing an older fix does not dismiss the newest plain release', async () => {
    // The banner named v3.7.6; the user never saw a v3.8.0 banner, so after the week it must show.
    const { store } = await open(FIX, {}, { click: true });
    expect((await open(FIX, store, { now: NOW + 6 * DAY })).shown).toBe(false);
    const later = await open(FIX, store, { now: NOW + 8 * DAY });
    expect(later.shown).toBe(true);
    expect(later.text).toStartWith('app.banner.update|');
    expect(later.link).toEndWith('/releases/tag/v3.8.0');
  });

  test('dismissed while it is the newest, it stays dismissed', async () => {
    const state = release('v3.8.1', 'v3.8.1');
    const { store } = await open(state, {}, { click: true });
    expect((await open(state, store, { now: NOW + 30 * DAY })).shown).toBe(false);
  });

  test('a patch in the running series shows though not behind', async () => {
    expect(await open(release('v3.7.1', 'v3.7.1', { behind: false }))).toMatchObject({ shown: true, security: true });
  });

  test('shows when the newest tag is unknown', async () => {
    // Cold start: /releases/latest was refused, the release list was read.
    const page = await open(release('v3.8.0', 'v3.7.6', { known: false, latest: null, behind: false }));
    expect(page).toMatchObject({ shown: true, security: true });
    expect(page.link).toEndWith('/releases/tag/v3.7.6');
  });

  test('a release dismissed before it was known as security stays dismissed', async () => {
    expect((await open(release('v3.8.0', 'v3.8.0'), dismissed('v3.8.0', HOUR))).shown).toBe(false);
  });

  test('dismissing it keeps the ordinary dismissal', async () => {
    // v3.8.0 dismissed while the release list was unreachable; later the list
    // names v3.7.6 as a security fix, and that notice is dismissed too.
    const plain = await open(release(), {}, { click: true });
    const { store } = await open(FIX, plain.store, { now: NOW + HOUR, click: true });
    expect(store).toEqual({
      'cp-update-dismissed': 'v3.8.0', 'cp-update-dismissed-security': 'v3.7.6', 'cp-update-dismissed-at': String(NOW + HOUR),
    });
    expect((await open(FIX, store, { now: NOW + 9 * DAY })).shown).toBe(false);
  });
});
