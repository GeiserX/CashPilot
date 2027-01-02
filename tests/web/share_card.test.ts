// The dashboard's share card (share_card.js and its section of app.js).
//
// The Share button draws a 1200x630 PNG in the browser for a post. Sample
// numbers are the default; the user's own numbers are an opt-in, and then only
// a rounded range or percentages, never an exact amount or a name.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, functionSource, lift, read } from './lib/web.ts';

const src = read(APP_JS);
const cardJs = read('static/js/share_card.js');
const dashboard = read('templates/dashboard.html');
const window_: any = {};
lift(cardJs, [], { window: window_ });
const card = window_.CPShareCard;

const REAL = { monthUsd: 37.42, earners: 7, boxes: 2, byCategory: { bandwidth: 20.13, mining: 9.9, depin: 0.7, storage: 6.1 } };
const PAD = 72;

/** Draws the card on a canvas that records the text it is told to write. */
function draw(mode: unknown, { real = REAL, fleet = '', direction = 'inherit' } = {}) {
  const texts: string[] = [];
  const aligns: string[] = [];
  const fleetLines: { size: number; width: number }[] = [];
  const size = (font: string) => Number(font.match(/(\d+)px/)![1]);
  const noop = () => {};
  const context: any = new Proxy({ direction, textAlign: 'start' } as any, {
    get(target, prop) {
      if (prop === 'measureText') return (s: string) => ({ width: String(s).length * size(target.font) * 0.5 });
      if (prop === 'createLinearGradient') return () => ({ addColorStop: noop });
      if (prop !== 'fillText') return prop in target ? target[prop] : noop;
      return (s: string, _x: number, y: number, maxWidth = Infinity) => {
        texts.push(String(s));
        aligns.push(target.textAlign);
        if (y === 340) fleetLines.push({ size: size(target.font), width: Math.min(context.measureText(s).width, maxWidth) });
      };
    },
  });
  const model = card.model(mode, real);
  card.draw(context, model, {
    headline: 'HEAD', month: 'MONTH', sample: 'SAMPLE', tagline: 'TAG', category: String,
    fleet: (earners: number, boxes: number) => fleet || `${earners} earners on ${boxes} boxes`,
    money: (v: number) => `$${v}`, percent: (n: number) => `${n}%`,
  }, null);
  return { model, texts, aligns, fleetLine: fleetLines[0] };
}
const pct = (category: string, share: number) => ({ category, pct: share });

describe('the numbers', () => {
  test('the card is 1200 by 630', () => {
    expect([card.W, card.H]).toEqual([1200, 630]);
  });

  test.each([[0, 0, 5], [-3, 0, 5], [null, 0, 5], [4.99, 0, 5], [5, 5, 10], [37.42, 25, 50], [99.99, 50, 100],
    [100, 100, 250], [4999, 2500, 5000], [5000, 5000, null], [123456, 5000, null]])('%p falls in %p to %p', (usd, low, high) => {
    expect(card.bucket(usd)).toEqual({ low, high });
  });

  test('the split rounds to five and folds small shares into other', () => {
    // 20.13/36.83 = 54.7%, 9.9 = 26.9%, 6.1 = 16.6%, 0.7 = 1.9% -> other, kept at 5.
    expect(card.split(REAL.byCategory)).toEqual([pct('bandwidth', 55), pct('mining', 25), pct('storage', 15), pct('other', 5)]);
    expect(card.split({})).toEqual([]);
    expect(card.split({ weird: 3, bandwidth: 1 })).toEqual([pct('bandwidth', 25), pct('other', 75)]);
  });

  test('a small share stays as other after rounding', () => {
    // 2.4% folds into other and rounds to 0. Without it the card says bandwidth is all of it.
    expect(card.split({ bandwidth: 976, mining: 24 })).toEqual([pct('bandwidth', 95), pct('other', 5)]);
  });

  test.each([
    [{ bandwidth: 34, mining: 33, storage: 33 }, [35, 35, 30]],
    [{ bandwidth: 42, mining: 32, storage: 26 }, [45, 30, 25]],
    [{ bandwidth: 49, mining: 49, storage: 2 }, [50, 45, 5]],
    [{ bandwidth: 50, mining: 50 }, [50, 50]],
  ])('%p adds up to one hundred', (balances, shares) => {
    const split = card.split(balances);
    expect(split.map((entry: any) => entry.pct)).toEqual(shares);
    if ((balances as any).storage === 2) expect(split.at(-1).category).toBe('other');
  });
});

describe('the drawing', () => {
  test.each(['sample', null, 'anything'])('sample is the default and says so: %p', mode => {
    const { model, texts } = draw(mode);
    expect(model.sample).toBe(true);
    expect(texts).toEqual(expect.arrayContaining(['SAMPLE', 'cashpilot.club', 'CashPilot Club']));
    expect(texts).not.toContain('7 earners on 2 boxes');
  });

  test('a real range never shows the exact amount', () => {
    const { model, texts } = draw('range');
    expect(model.sample).toBe(false);
    expect(texts).not.toContain('SAMPLE');
    expect(texts).toEqual(expect.arrayContaining(['$25–$50', '7 earners on 2 boxes']));
    expect(texts.join(' ')).not.toContain('37');
  });

  test('percent mode shows no money at all', () => {
    const { model, texts } = draw('percent');
    expect(model.range).toBeNull();
    expect(texts.filter(text => text.includes('$'))).toEqual([]);
    expect(texts).toContain('bandwidth 55%');
  });

  test('the fleet line shrinks only when it would clip', () => {
    expect(draw('sample').fleetLine.size).toBe(76);
    const polish = draw('sample', { fleet: '12 aplikacji zarobkowych na 3 maszynach' }).fleetLine;
    expect(polish.size).toBeGreaterThanOrEqual(32);
    expect(polish.size).toBeLessThan(76);
    expect(polish.width).toBeLessThanOrEqual(1200 - 2 * PAD);
    expect(draw('sample', { fleet: 'X'.repeat(100) }).fleetLine).toEqual({ size: 32, width: 1200 - 2 * PAD });
  });

  test('text is left-aligned on a right-to-left page', () => {
    // Canvas starts text at "start", so on dir="rtl" text drawn at PAD would run off the left edge.
    expect(new Set(draw('range', { direction: 'rtl' }).aligns)).toEqual(new Set(['left']));
  });
});

describe('the dashboard', () => {
  test('offers it as a button and starts on sample', () => {
    expect(dashboard).toContain('data-action="openShareCard"');
    expect(dashboard).toContain('<input type="radio" name="share-mode" value="sample" checked>');
    expect(dashboard).toContain('/static/js/share_card.js');
    expect(dashboard).toContain('id="share-render-error"');
    const opener = functionSource(src, 'openShareCard');
    expect(opener).toContain('sample.checked = true');
    expect(opener).toContain('_shareReal = null');
  });

  test('the PNG is never sent: the card\'s code makes no request', () => {
    expect(cardJs).not.toMatch(/fetch\(|XMLHttpRequest|api\(/);
  });

  test('the dialog is out of the tab order while closed', () => {
    const overlay = cut(dashboard, 'id="share-modal"', 'class="modal-header"');
    expect(overlay).toStartWith('id="share-modal" inert');
    for (const part of ['role="dialog"', 'aria-modal="true"', 'aria-labelledby="share-title"']) expect(overlay).toContain(part);
    expect(dashboard).toContain('id="share-download"');
  });
});

describe('the dialog', () => {
  const section = cut(src, '  // ---- Share card (app/static/js/share_card.js)', '  async function loadDashboardStats(');
  const tick = () => new Promise(resolve => setImmediate(resolve));

  function openPage() {
    const draws: string[] = [];
    const listeners: any = {};
    const els: any = {};
    const el = (id: string) => (els[id] ||= {
      id, hidden: id !== 'share-canvas', disabled: false, inert: true, classList: { add() {}, remove() {}, contains: () => false },
      getContext: () => ({}), toBlob() { page.blobs++; }, focus() {}, querySelectorAll: () => [],
    });
    const window: any = { CPShareCard: { model: (mode: string) => ({ mode }), draw: (_ctx: unknown, m: any) => draws.push(m.mode) } };
    const page = {
      draws, window, blobs: 0, mode: 'sample', hiddenAtOpen: null as boolean | null,
      // What the API and the web fonts wait for.
      apiGate: Promise.resolve() as Promise<unknown>, fontsGate: Promise.resolve() as Promise<unknown>,
      pick(mode: string) { page.mode = mode; listeners.change.forEach((fn: any) => fn({ target: { name: 'share-mode' } })); },
      close() { listeners['cp-modal-closed'].forEach((fn: any) => fn({ target: { id: 'share-modal' } })); },
      look: () => ({ off: el('share-download').disabled, error: !el('share-render-error').hidden, card: !el('share-canvas').hidden }),
    };
    return Object.assign(page, lift(section, ['openShareCard', 'downloadShareCard', 'renderShareCard'], {
      window, _exchangeRates: {}, t: String, categoryLabel: String, setTimeout,
      api: (url: string) => page.apiGate.then(() => (url.includes('deployed') ? [] : { month: 37, total_workers: 2 })),
      openModal() { page.hiddenAtOpen = el('share-canvas').hidden; },
      Image: class { decode() { return Promise.resolve(); } },
      URL: { createObjectURL: () => 'blob:x', revokeObjectURL() {} },
      document: {
        documentElement: { lang: 'en' }, getElementById: el, activeElement: null, contains: () => true, body: { appendChild() {} },
        querySelector: (sel: string) => (sel.includes(':checked') ? { value: page.mode }
          : sel.includes('[value="sample"]') ? { set checked(on: boolean) { if (on) page.mode = 'sample'; } } : null),
        addEventListener: (type: string, fn: unknown) => { (listeners[type] ||= []).push(fn); },
        createElement: () => ({ click() {}, remove() {} }),
        get fonts() { return { ready: page.fontsGate }; },
      },
    }));
  }
  const READY = { off: false, error: false, card: true };

  test.each(['missing', 'throws'])('a failed draw turns Download off and a retry clears the error: %s', async how => {
    const page = openPage();
    const good = page.window.CPShareCard;
    page.window.CPShareCard = how === 'missing' ? null : { ...good, draw() { throw new Error('draw'); } };
    page.openShareCard();
    await tick();
    expect(page.look()).toEqual({ off: true, error: true, card: false });
    await page.downloadShareCard();
    expect(page.blobs).toBe(0);
    page.window.CPShareCard = good;
    await page.renderShareCard();
    expect(page.look()).toEqual(READY);
  });

  test('opening again never shows the last personal preview', async () => {
    const page = openPage();
    page.openShareCard();
    await tick();
    page.pick('range');
    await tick();
    expect([page.draws.at(-1), page.look().card]).toEqual(['range', true]);
    page.close();
    const fonts = Promise.withResolvers();
    page.fontsGate = fonts.promise;
    page.openShareCard();
    await tick();
    expect(page.hiddenAtOpen).toBe(true);
    expect(page.look()).toMatchObject({ off: true, card: false });
    fonts.resolve(null);
    await tick();
    expect(page.draws.at(-1)).toBe('sample');
    expect(page.look()).toEqual(READY);
  });

  test('an older render that finishes late does not overwrite the card', async () => {
    // Range waits on the API; Sample is picked meanwhile and draws first. The
    // range render must then draw nothing, or the card and the radio disagree.
    const page = openPage();
    page.openShareCard();
    await tick();
    page.draws.length = 0;
    const gate = Promise.withResolvers();
    page.apiGate = gate.promise;
    page.pick('range');
    await tick();
    page.pick('sample');
    await tick(); await tick();
    gate.resolve(null);
    await tick(); await tick(); await tick();
    expect(page.draws).toEqual(['sample']);
  });

  test('Download waits for the first render', async () => {
    // A click before it must not save the blank canvas: the button is off, and a call waits.
    const page = openPage();
    const fonts = Promise.withResolvers();
    page.fontsGate = fonts.promise;
    page.openShareCard();
    await tick();
    expect(page.look().off).toBe(true);
    const done = page.downloadShareCard();
    await tick();
    expect(page.blobs).toBe(0);
    fonts.resolve(null);
    await done;
    await tick();
    expect(page.draws).toEqual(['sample']);
    expect(page.blobs).toBe(1);
    expect(page.look().off).toBe(false);
  });

  test('fonts that never load do not hold the card back', async () => {
    // On a box that blocks Google Fonts, the card draws in the fallback font after 3 s.
    const page = openPage();
    page.fontsGate = new Promise(() => {});
    page.openShareCard();
    await new Promise(resolve => setTimeout(resolve, 3400));
    expect(page.draws).toEqual(['sample']);
    expect(page.look().off).toBe(false);
  }, 10_000);

  test('closing it drops a render in flight', async () => {
    const page = openPage();
    const gate = Promise.withResolvers();
    page.apiGate = gate.promise;
    page.openShareCard();
    await tick();
    page.draws.length = 0;
    page.pick('range');
    await tick();
    page.close();
    gate.resolve(null);
    await tick(); await tick(); await tick();
    expect(page.draws).toEqual([]);
  });
});
