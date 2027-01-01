// Settings > Notifications: an edit the owner has not saved yet is not lost, and
// a save says what happened to it.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, functionSource, inZone, lift, read, settle, t } from './lib/web.ts';

const src = read(APP_JS);
const FORM = {
  'notify-quiet-on': { checked: true }, 'notify-quiet-from': { value: '22:30' }, 'notify-quiet-to': { value: '07:00' },
};
const STATE = "let _notifyGroups = [{ id: 'payouts' }]; let _notifyDays = [0];";
const node = (tag: string): any => ({
  tag, textContent: '', children: [] as any[],
  append(...kids: any[]) {
    for (const kid of kids) {
      if (typeof kid !== 'string') this.children.push(kid);
      this.textContent += typeof kid === 'string' ? kid : kid.textContent;
    }
  },
});

/** Presses Save alone. `api` is the page's api(), or the source of the real one with a stubbed fetch. */
async function save(names: string[], globals: object) {
  const el: any = { ...FORM, 'notify-container': { inert: false }, 'notify-save-status': node('span') };
  await lift(`${STATE}\n${names.map(name => functionSource(src, name)).join('\n')}`, ['saveNotifications'], {
    t, notifyKindsFromForm: () => ({}), renderNotifications() {},
    document: { getElementById: (id: string) => el[id] || null, querySelector: () => null, createElement: node },
    ...globals,
  }).saveNotifications();
  return el['notify-save-status'];
}

// F99: signing in again on this page would reload it and lose the draft, so the
// status links the sign-in page in a new tab. Any other failure has no link.
describe('a refused save', () => {
  const refused = (status: number) => save(['api', 'saveNotifications'], {
    fetch: async () => ({ ok: false, status, json: async () => ({ detail: 'Not authenticated' }) }),
    globalThis: { CP_BASE: '/cp' }, askStepUp: async () => null, askConfirm: async () => false,
  });

  test('an ended session offers sign-in in a new tab', async () => {
    const status = await refused(401);
    expect(status.textContent).toStartWith('Could not save: Not authenticated');
    expect(status.children.find((kid: any) => kid.tag === 'a')).toMatchObject({
      href: '/cp/login', target: '_blank', rel: 'noopener',
      textContent: 'Sign in again in a new tab, then save here. Your changes are kept.',
    });
  });

  test('another failure has no sign-in link', async () => {
    const status = await refused(500);
    expect(status.textContent).toBe('Could not save: Not authenticated');
    expect(status.children).toEqual([]);
  });
});

// F110: the quiet hours are in UTC and the save time is in the browser's zone,
// so the save time carries its zone.
test('the save time names its zone', async () => {
  // inZone covers the whole save: nothing in it waits on a timer.
  const before = process.env.TZ;
  process.env.TZ = 'Europe/Madrid';
  try {
    // Madrid is GMT+1 or GMT+2 (CET/CEST): either way the zone is named.
    expect((await save(['saveNotifications'], { api: async () => ({}) })).textContent).toMatch(/^Saved at .*(GMT\+[12]|CES?T)/);
  } finally {
    if (before === undefined) delete process.env.TZ;
    else process.env.TZ = before;
  }
});

/**
 * The Settings page. A collector save or clear calls loadSettings again; if that
 * redrew Notifications, the unsaved choices would go back to the stored ones
 * while the status still said "Not saved yet".
 */
function openSettings({ collectors = false, putFails = false } = {}) {
  const seen = { urls: [] as string[], notifyLoads: 0, draws: 0, duringPut: null as unknown };
  const el: any = { ...FORM, 'notify-container': { inert: false }, 'notify-save-status': { textContent: '' } };
  if (collectors) el['collectors-container'] = {};
  const button = { disabled: false };
  const lock = () => ({ inert: el['notify-container'].inert, saveDisabled: button.disabled });
  const code = ['loadSettings', 'loadCollectors', 'cardSnapshot', 'noteSavedCard', 'emptySentPasswords',
    'saveCollectorCredentials', 'clearServiceCredentials', 'saveNotifications'].map(name => functionSource(src, name));
  const run = lift(`${STATE}
    const _collectorSaved = new Map(); let _collectorReads = 0; let _settingsEnvReads = 0; let _pendingCollector = null;
    ${code.join('\n')}`, ['saveCollectorCredentials', 'clearServiceCredentials', 'saveNotifications'], {
    t, escapeHtml: String, CSS: { escape: String }, settingsLoadFailureMessage: () => '', notifyKindsFromForm: () => ({}),
    document: {
      getElementById: (id: string) => el[id] || null,
      querySelector: (sel: string) => (sel === '[data-action="saveNotifications"]' ? button : null),
      querySelectorAll: (sel: string) => (sel === '.collector-input'
        ? [{ dataset: { config: 'honeygain_email' }, value: 'a@example.com' }] : []),
    },
    async api(url: string, opts: any = {}) {
      seen.urls.push(`${opts.method || 'GET'} ${url}`);
      if (url !== '/api/notifications' || opts.method !== 'PUT') return url === '/api/config' ? {} : [];
      seen.duringPut = lock();
      await null;
      if (putFails) throw new Error('500 boom');
      return { settings: {}, groups: [] };
    },
    loadNotifications() { seen.notifyLoads++; },
    drawCollectors() { seen.draws++; },
    askConfirm: async () => true, inlineConfirm: async () => true,
    ...Object.fromEntries(['populateCurrencyDropdown', 'loadUpdateCard', 'loadIdentities', 'loadEncryptionKey',
      'loadEarnerSecrets', 'renderEnvVars', 'renderCollectors', 'loadCredentialHealth', 'settingsPanelsFailed', 'toast',
      'closeModal', 'renderNotifications', 'loadCollectorAlerts', 'settingsNote'].map(name => [name, () => {}])),
  });
  return { ...run, seen, lock, status: () => el['notify-save-status'].textContent };
}
const count = (urls: string[], url: string) => urls.filter(x => x === url).length;

describe('a saved login keeps unsaved notification choices', () => {
  test('saving or clearing a login does not reload notifications', async () => {
    const page = openSettings();
    await page.saveCollectorCredentials();
    await page.clearServiceCredentials('honeygain', 'Honeygain');
    await settle();
    // Both really ran loadSettings.
    expect(count(page.seen.urls, 'GET /api/config')).toBe(2);
    expect(page.seen.notifyLoads).toBe(0);
    expect(page.seen.urls.filter(url => url.includes('/api/notifications'))).toEqual([]);
  });

  test('on the Settings page both refresh only the collectors', async () => {
    const page = openSettings({ collectors: true });
    await page.saveCollectorCredentials();
    await settle();
    expect(page.seen.draws).toBe(1);
    await page.clearServiceCredentials('honeygain', 'Honeygain');
    await settle();
    expect(page.seen.draws).toBe(2);
    expect(count(page.seen.urls, 'GET /api/collectors/meta')).toBe(2);
    expect(page.seen.notifyLoads).toBe(0);
    expect(page.seen.urls.filter(url => url.includes('/api/notifications'))).toEqual([]);
  });

  test('the Settings page loads notifications once at start', () => {
    expect(cut(src, "case 'settings': {", '\n        break;').split('loadNotifications();')).toHaveLength(2);
  });
});

// The reply to Save redraws the form, so an edit made while it runs would be lost.
test.each([false, true])('the form is inert and Save is off until the reply is in, failed: %p', async putFails => {
  const page = openSettings({ putFails });
  await page.saveNotifications();
  expect(page.seen.duringPut).toEqual({ inert: true, saveDisabled: true });
  expect(page.lock()).toEqual({ inert: false, saveDisabled: false });
  if (putFails) expect(page.status()).toContain('500 boom');
});
