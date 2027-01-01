// Settings > About: the update card.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, escapeHtml, functionSource, lift, read, settle, t } from './lib/web.ts';

const src = read(APP_JS);

/** The card of one box, as HTML. */
function draw(info: object): string {
  const container = { innerHTML: '', querySelector: () => null };
  lift(`let updateCardWorkerOnly = false; let updateCardWorkerId = 1;
    ${functionSource(src, 'proxyPolicyLink')}\n${functionSource(src, 'renderUpdateCard')}`, ['renderUpdateCard'], {
    t, escapeHtml, document: { getElementById: (id: string) => (id === 'update-card-container' ? container : null) },
  }).renderUpdateCard(info, [{ id: 1, name: 'box-a' }]);
  return container.innerHTML;
}

// F84: a dev build cannot be judged, but the check did fetch a release, and the
// card said "unknown" with three causes none of which was true.
describe('a dev build', () => {
  const DEV = { compose_managed: true, upgrade_mode: 'managed', current: 'dev', known: false, latest: 'v3.7.0' };

  test('still sees the fetched release', () => {
    const html = draw(DEV);
    expect([...html.matchAll(/about-k">[^<]*<\/div><div class="about-v">([^<]*)</g)][1][1]).toContain('v3.7.0');
    expect(html).not.toContain(t('app.update.latest_unknown'));
  });

  test('is not told it runs the newest release', () => {
    expect(draw(DEV)).not.toContain(t('app.update.newest_note'));
    expect(draw(DEV)).toContain(t('app.update.unknown_note'));
  });

  test('no fetched release is still unknown', () => {
    expect(draw({ ...DEV, latest: null })).toContain(t('app.update.latest_unknown'));
  });
});

// CashPilot-t5ja: a server starts announce-only; the button is only for a managed one.
describe('the Update button', () => {
  const BOX = { compose_managed: true, known: true, latest: '3.4.5', current_display: 'v3.4.1', client_id: 'c1' };
  const controls = (info: object) => {
    const html = draw(info);
    return {
      button: html.includes('data-action="runSelfUpdate"'), select: html.includes('id="update-mode-select"'),
      managed: /<option value="managed" selected/.test(html), locked: html.includes(t('app.update.mode_locked')),
    };
  };

  test.each([
    ['an announce box gets the switch and no button', { upgrade_mode: 'announce' }, { button: false, select: true, managed: false, locked: false }],
    ['a box with no mode is announce', {}, { button: false, select: true, managed: false, locked: false }],
    ['a managed box gets the button', { upgrade_mode: 'managed' }, { button: true, select: true, managed: true, locked: false }],
    ['a locked box gets neither', { upgrade_mode: 'managed', upgrade_lock: true }, { button: false, select: false, managed: false, locked: true }],
  ])('%s', (_name, box, expected) => {
    expect(controls({ ...BOX, ...box })).toEqual(expected);
  });

  test('a box without a client id has no switch', () => {
    expect(controls({ ...BOX, client_id: '', upgrade_mode: 'announce' })).toMatchObject({ button: false, select: false });
  });
});

describe('saving the update mode', () => {
  /** Saves "announce" fails or not, and maybe with another box picked while it is on its way: that starts a read. */
  async function save({ fails = true, otherBox = false }) {
    const button = { disabled: false };
    const status = { textContent: '' };
    const select = { value: 'managed', disabled: false };
    let loads = 0;
    const page = lift(`let _updateCardReads = 0;\n${functionSource(src, 'saveUpdateMode')}`,
      ['saveUpdateMode', 'pickOther: () => { _updateCardReads += 1; }'], {
        t, document: { getElementById: (id: string) => (({ 'update-run': button, 'update-mode-status': status }) as any)[id] || null },
        async api() {
          if (otherBox) page.pickOther();
          if (fails) throw new Error('save refused');
        },
        loadUpdateCard: async () => { loads++; },
      });
    await page.saveUpdateMode('c1', select, 'announce');
    return { button: button.disabled, select: select.disabled, value: select.value, status: status.textContent, loads };
  }

  test('a failed save gives the controls back', async () => {
    expect(await save({})).toEqual({ button: false, select: false, value: 'announce', status: 'save refused', loads: 0 });
  });

  test('a failed save after another box was picked leaves the button off', async () => {
    // The button on screen would update the newly picked box from the old box's card.
    expect(await save({ otherBox: true })).toMatchObject({ button: true, select: true });
  });

  test('a saved mode reloads the card', async () => {
    expect((await save({ fails: false })).loads).toBe(1);
  });

  test('a save that lands after another box was picked does not reload the card', async () => {
    // That read draws the box now picked. A reload from here could switch its
    // controls back on while its own save is on its way.
    expect((await save({ fails: false, otherBox: true })).loads).toBe(0);
  });
});

// Picking another worker starts a new read while the last one may still wait.
// The card drew whichever answer came last, while the button acts on the
// selected worker.
describe('the card shows the selected worker', () => {
  /** Opens on worker 1, picks worker 2, then the answers arrive in `order`. */
  async function race(order: number[], fail: number[] = []) {
    const pending: Record<number, () => void> = {};
    const drawn: unknown[] = [];
    const card = lift(cut(src, '  let updateCardWorkerId = null;', '  // The URL comes from the worker'),
      ['loadUpdateCard', 'selectUpdateWorker', 'selected: () => updateCardWorkerId'], {
        document: { getElementById: () => ({ set innerHTML(html: string) { drawn.push(html); } }) },
        t: (key: string, params: any) => (params?.error ? `${key}:${params.error}` : key),
        escapeHtml: String, onlineDeployWorkers: (workers: unknown) => workers, isDesktopWorker: () => false, settingsNote() {},
        async api(path: string) {
          if (path === '/api/workers') return [{ id: 1 }, { id: 2 }];
          const id = Number(new URL(path, 'http://x').searchParams.get('worker_id'));
          return new Promise((resolve, reject) => {
            pending[id] = () => (fail.includes(id) ? reject(new Error(`down-${id}`)) : resolve({ worker: id }));
          });
        },
        renderUpdateCard: (info: any) => drawn.push(info.worker),
      });
    const first = card.loadUpdateCard();
    await settle();
    card.selectUpdateWorker({ value: '2' });
    await settle();
    for (const id of order) { pending[id](); await settle(); }
    await first;
    expect(card.selected()).toBe(2);
    return drawn;
  }

  test('a late answer from the old worker is dropped', async () => {
    expect(await race([2, 1])).toEqual([2]);
  });

  test('the selected worker answering last is drawn', async () => {
    expect(await race([1, 2])).toEqual([2]);
  });

  test('a late failure from the old worker does not replace the card', async () => {
    expect(await race([2, 1], [1])).toEqual([2]);
  });

  test('the selected worker failing shows its own error', async () => {
    expect(await race([1, 2], [2])).toEqual([expect.stringContaining('down-2')]);
  });
});

// 3.x Unraid workers send a three-step fix with `promote`; 4.0 ones send the
// one repository value and no `promote`.
describe('the socket proxy fix on Unraid', () => {
  const url = 'https://github.com/GeiserX/CashPilot/blob/main/unraid/README.md';
  const fix = (proxy_policy_fix: object) => draw({
    compose_managed: false, known: true, latest: '4.0.0', current_display: 'v4.0.0', client_id: 'c1',
    proxy_policy_fix: { kind: 'unraid', url, ...proxy_policy_fix },
  });
  const blocks = (html: string) => [...html.matchAll(/<pre class="mono">([^<]*)<\/pre>/g)].map(m => m[1]);
  const STEPS = 'Run each block separately in the Unraid terminal.';
  const REPOSITORY = 'set Repository to the value below';

  test('a fix with promote shows every block, escaped, and its link', () => {
    const html = fix({
      release: 'v3.7.0', command: 'curl -fsSL https://example/stage.sh | sh', recreate: 'diff -u old.yml new.yml',
      promote: 'mv /tmp/new.yml /boot/config/sockguard.yml && echo <ok>',
    });
    expect(html).toContain(STEPS);
    expect(html).not.toContain(REPOSITORY);
    expect(blocks(html)).toEqual(['curl -fsSL https://example/stage.sh | sh', 'diff -u old.yml new.yml',
      'mv /tmp/new.yml /boot/config/sockguard.yml &amp;&amp; echo &lt;ok&gt;']);
    expect(html).toContain(`<a href="${url}" target="_blank" rel="noopener">${url}</a>`);
  });

  test('a missing recreate step leaves no empty block', () => {
    expect(blocks(fix({ release: 'v3.7.0', command: 'step-one', promote: 'step-promote' }))).toEqual(['step-one', 'step-promote']);
  });

  test('a fix without promote sets the repository', () => {
    const html = fix({ release: 'v4.0.0', command: 'drumsergio/cashpilot-socket-proxy:4.0.0' });
    expect(html).toContain(REPOSITORY);
    expect(html).not.toContain(STEPS);
    expect(blocks(html)).toEqual(['drumsergio/cashpilot-socket-proxy:4.0.0']);
  });
});
