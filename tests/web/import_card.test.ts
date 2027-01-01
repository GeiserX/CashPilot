// The import card of Settings: the real import.js on a small fake page.
// Its refresh and race cases are in settings_collectors.test.ts.
import { describe, expect, test } from 'bun:test';
import { cut, lift, read, t } from './lib/web.ts';

const src = read('static/js/import.js');

// Deploy all read the ticked worker boxes again for each draft. A box ticked
// or unticked during the run sent the later drafts somewhere else than the
// first ones, and with no box ticked it warned once per draft.
describe('Deploy all', () => {
  const DRAFTS = ['alpha', 'beta', 'gamma'];

  /** Deploys all with `ticked`; the ticks become `retickTo` while the first draft deploys. */
  async function deployAll(ticked: string[], retickTo?: string[]) {
    let ticks = ticked;
    const sent: (string | null)[][] = [];
    const warnings: string[] = [];
    const window: any = {};
    lift(cut(src, '  function chosenWorkers(', '  window.importForget'), [], {
      window, workers: [], t: (key: string) => key,
      document: {
        querySelectorAll(sel: string) {
          if (sel === '.import-worker:checked') return ticks.map(wid => ({ dataset: { wid } }));
          if (sel === '[data-import-draft]') return DRAFTS.map(importDraft => ({ dataset: { importDraft } }));
          throw new Error(`unexpected selector ${sel}`);
        },
      },
      CP: {
        confirmPreflight: async () => true,
        toast: (message: string, kind: string) => { if (kind === 'warning') warnings.push(message); },
        async api(path: string) {
          const url = new URL(path, 'http://x');
          sent.push([url.pathname.split('/')[4], url.searchParams.get('worker_id')]);
          if (retickTo) ticks = retickTo;
          return {};
        },
      },
    });
    await window.importDeployAll();
    return { sent, warnings };
  }

  test('every draft goes to the workers ticked when it was pressed', async () => {
    expect((await deployAll(['1'], ['2'])).sent).toEqual(DRAFTS.map(slug => [slug, '1']));
  });

  test('each draft goes to every ticked worker', async () => {
    expect((await deployAll(['1', '2'])).sent).toEqual(DRAFTS.flatMap(slug => [[slug, '1'], [slug, '2']]));
  });

  test('no tick warns once and deploys nothing', async () => {
    expect(await deployAll([])).toEqual({ sent: [], warnings: ['import.deploy.tick'] });
  });
});

/** The whole import.js on a page with one CashFactory file picked. */
function openCard(api: (path: string, opts?: any) => Promise<unknown>) {
  const el: any = {};
  for (const id of ['files', 'paste', 'source', 'preview', 'step2-wait', 'notices', 'rows', 'skipped', 'status',
    'apply-status', 'selection-status', 'apply', 'step2', 'drafts-body']) {
    const own = `import-${id}`;
    el[own] = {
      id: own, hidden: false, value: '', textContent: '', innerHTML: '', files: [], disabled: false, classList: { toggle() {} },
      closest(sel: string) { return sel.split(',').some(part => part.trim() === `#${own}`) ? this : null; },
    };
  }
  el['import-source'].value = 'auto';
  el['import-files'].files = [{ name: 'cashfactory.env', size: 10, text: async () => 'A=1' }];
  const picks = () => [...el['import-rows'].innerHTML.matchAll(/<input[^>]*class="import-pick"[^>]*>/g)].map(([tag]) => ({
    checked: / checked/.test(tag), dataset: { importSlug: /data-import-slug="([^"]+)"/.exec(tag)![1], needs: '' },
  }));
  const listeners: Record<string, ((event: object) => void)[]> = {};
  const toasts: string[][] = [];
  const prompts: string[] = [];
  const window: any = {};
  lift(src, [], {
    window, t, CSS: { escape: String },
    document: {
      getElementById: (id: string) => el[id] || null,
      querySelector: () => ({}),
      querySelectorAll: (sel: string) => (sel === '.import-pick:checked' ? picks().filter(pick => pick.checked)
        : sel === '.import-pick:not(:checked)' ? picks().filter(pick => !pick.checked) : []),
      addEventListener: (type: string, fn: any) => (listeners[type] ||= []).push(fn),
    },
    CP: {
      api, loadCollectors() {}, settingsNote() {},
      inlineConfirm: async (_row: unknown, opts: any) => { prompts.push(opts.title); return true; },
      toast: (message: string, kind: string) => toasts.push([message, kind]),
    },
  });
  return { el, listeners, toasts, prompts, window };
}

// N05: Forget deletes the draft for good and there is no Undo, so the prompt
// and the toast both say how to get the settings back.
test('Forget says how to get the settings back', async () => {
  const deleted: string[] = [];
  const card = openCard(async (path, opts) => { if (opts?.method === 'DELETE') deleted.push(path); return []; });
  await card.window.importForget('honeygain');
  expect(deleted).toEqual(['/api/import/drafts/honeygain']);
  expect(card.prompts[0]).toContain('Importing the same file again brings back what came from the file, '
    + 'but any values you entered by hand must be typed again.');
  expect(card.toasts).toEqual([['Forgot the imported settings for honeygain. Import the same file again to bring back '
    + 'what came from the file; any values you entered by hand must be typed again.', 'success']]);
});

// F81: a preview stayed after the owner changed the tool or the files, and Save
// then sent the files it had kept from that preview. Changing any input now
// hides the preview and forgets those files.
describe.each(['import-files', 'import-source', 'import-paste'])('a changed input: %s', id => {
  async function changeAfterCheck(failCheck: boolean) {
    const applied: string[][] = [];
    const card = openCard(async (path, opts) => {
      if (path === '/api/import/preview') {
        if (failCheck) throw new Error('cashfactory.env, line 4, column 1: this file is damaged.');
        return { source: 'cashfactory', source_name: 'CashFactory',
          rows: [{ slug: 'honeygain', name: 'Honeygain', state: 'ready', selected: true, fields: [] }] };
      }
      if (path === '/api/import/apply') {
        applied.push(opts.body.files.map((file: any) => file.name));
        return { saved: ['honeygain'] };
      }
      return [];
    });
    const { el } = card;
    const look = () => ({ shown: !el['import-preview'].hidden, error: el['import-status'].textContent });
    await card.window.importPreview();
    const before = look();
    if (id === 'import-files') el[id].files = [{ name: 'properties.conf', size: 10, text: async () => 'B=2' }];
    else el[id].value = id === 'import-source' ? 'internetincome' : 'C=3';
    for (const fn of card.listeners[id === 'import-paste' ? 'input' : 'change'] || []) fn({ target: el[id] });
    await card.window.importApply();
    return { before, after: look(), applied, status: el['import-apply-status'].textContent };
  }

  test('withdraws the old preview', async () => {
    const { before, after, applied, status } = await changeAfterCheck(false);
    expect(before.shown).toBe(true);
    expect(after.shown).toBe(false);
    expect(applied).toEqual([]);
    expect(status).toBe('Check the files before saving.');
  });

  test('clears the error of the failed check', async () => {
    const { before, after } = await changeAfterCheck(true);
    expect(before.error).toContain('line 4');
    expect(after.error).toBe('');
  });
});

// F101: a preview with no rows left "Save the 0 ticked services" on.
test.each([
  ['nothing ticked leaves Save off', 0, false, true],
  ['a tick turns Save on', 1, false, false],
  ['a save on its way keeps Save off', 2, true, true],
])('%s', (_name, ticked, pending, disabled) => {
  const button = { disabled: false, textContent: '' };
  lift(`let applyPending = ${pending};\n${cut(src, '  function setStatus(', '  async function readFiles(')}`, ['updateApplyButton'], {
    t,
    document: {
      getElementById: (id: string) => (id === 'import-apply' ? button : null),
      querySelectorAll: (sel: string) => (sel === '.import-pick:checked' ? Array(ticked).fill({}) : []),
    },
  }).updateApplyButton();
  expect(button.disabled).toBe(disabled);
});
