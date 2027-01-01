// Screen readers get the Settings page's names and states, not only its looks.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, escapeHtml, functionSource, lift, read } from './lib/web.ts';

const src = read(APP_JS);
const t = (key: string) => key;
function element(extra = {}): any {
  const attrs: Record<string, string> = {};
  return {
    attrs,
    setAttribute(key: string, value: unknown) { attrs[key] = String(value); },
    removeAttribute(key: string) { delete attrs[key]; },
    toggleAttribute(key: string, on: boolean) { if (on) attrs[key] = ''; else delete attrs[key]; },
    hasAttribute: (key: string) => key in attrs,
    getAttribute: (key: string) => attrs[key] ?? null,
    addEventListener() {},
    ...extra,
  };
}

test('the index marks only the section being read, with a real value', () => {
  // An empty aria-current reads as false.
  const links = ['set-a', 'set-b'].map(id => element({ dataset: { idx: id }, querySelector: () => ({ textContent: `label ${id}` }) }));
  const now = { textContent: '' };
  const byId: any = {
    'settings-index': element({ querySelectorAll: () => links }), 'idx-bar-now': now, 'set-a': { id: 'set-a' }, 'set-b': { id: 'set-b' },
  };
  let observe: (entries: object[]) => void = () => {};
  lift(`let _finishCollectionAnchor = null;\n${functionSource(src, 'initSettingsIndex')}`, ['initSettingsIndex'], {
    document: {
      getElementById: (id: string) => byId[id] || null, querySelector: () => null, addEventListener() {},
      documentElement: { style: { setProperty() {} } },
    },
    location: { hash: '' }, window: { addEventListener() {} }, toggleSettingsIndex() {},
    IntersectionObserver: class { constructor(callback: any) { observe = callback; } observe() {} },
  }).initSettingsIndex();
  const current = () => links.map(link => link.getAttribute('aria-current'));
  const seen = (id: string, isIntersecting: boolean) => ({ target: { id }, isIntersecting });
  observe([seen('set-a', true)]);
  expect(current()).toEqual(['location', null]);
  observe([seen('set-a', false), seen('set-b', true)]);
  expect(current()).toEqual([null, 'location']);
  expect(now.textContent).toBe('label set-b');
});

describe('the inline confirmation', () => {
  const made: any[] = [];
  const { inlineConfirm } = lift(`${cut(src, '  let _closeInlineConfirm = null;', '  function inlineConfirm(')}
    const _collectorGridObserver = null; const layoutCollectorsGrid = () => {};
    ${functionSource(src, 'inlineConfirm')}`, ['inlineConfirm'], {
    t, escapeHtml, window: { confirm: () => true }, MutationObserver: class { observe() {} disconnect() {} },
    document: {
      activeElement: null, body: {}, querySelector: () => null,
      createElement() {
        made.push(element({ querySelector: () => ({ focus() {} }), remove() { this.isConnected = false; } }));
        return made.at(-1);
      },
    },
  });
  const anchor = { closest: () => null, insertAdjacentElement(_where: string, el: any) { el.isConnected = true; } };
  inlineConfirm(anchor, { title: 'Clear the password?', text: 'The collector stops.', ok: 'Clear' });
  inlineConfirm(anchor, { title: 'Forget it?', ok: 'Forget' });
  const [first, second] = made.map(el => ({
    attrs: el.attrs,
    text: Object.fromEntries([...el.innerHTML.matchAll(/<p[^>]*\sid="([^"]+)"[^>]*>([^<]*)<\/p>/g)].map(m => [m[1], m[2]])),
  }));

  test('is named by its title and described by its text', () => {
    expect(first.attrs.role).toBe('alertdialog');
    expect(first.text[first.attrs['aria-labelledby']]).toBe('Clear the password?');
    expect(first.text[first.attrs['aria-describedby']]).toBe('The collector stops.');
  });

  test('without a text it has a name and no dangling description', () => {
    expect(second.text[second.attrs['aria-labelledby']]).toBe('Forget it?');
    expect(Object.keys(second.attrs)).not.toContain('aria-describedby');
  });

  test('two of them never share an id', () => {
    expect(Object.keys(first.text).filter(id => id in second.text)).toEqual([]);
  });
});

describe('the Copy button next to a command', () => {
  async function copy(clipboard?: object) {
    const block = { textContent: 'docker run one\ndocker run two' };
    const button = { textContent: 'settings.copy', closest: (sel: string) => (sel === '.codebox' ? { querySelector: () => block } : null) };
    const selected: string[] = [];
    const toasts: string[][] = [];
    await lift(functionSource(src, 'copyCode'), ['copyCode'], {
      t, setTimeout() {}, navigator: { clipboard },
      document: { createRange: () => ({ selectNodeContents(node: unknown) { this.node = node; } }) },
      window: { getSelection: () => ({ removeAllRanges() { selected.length = 0; }, addRange(range: any) { selected.push(range.node.textContent); } }) },
      toast: (message: string, kind: string) => toasts.push([message, kind]),
    }).copyCode(button);
    return { selected, toasts, label: button.textContent };
  }

  test('without a clipboard the whole block is selected', async () => {
    // Plain http on a LAN address has no clipboard. Line breaks are kept.
    expect(await copy()).toEqual({
      selected: ['docker run one\ndocker run two'], toasts: [['settings.copy_failed', 'warning']], label: 'settings.copy',
    });
  });

  test('with a clipboard the button confirms', async () => {
    const written: string[] = [];
    expect(await copy({ writeText: async (text: string) => { written.push(text); } }))
      .toEqual({ selected: [], toasts: [], label: 'settings.copied' });
    expect(written).toEqual(['docker run one\ndocker run two']);
  });
});

describe('compact tables', () => {
  const css = read('static/css/style.css');
  /** Every declaration block that names `selector`, media queries included: a later rule at a narrower width wins there. */
  const rules = (text: string, selector: string) => [...text.replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .filter(([, selectors]) => selectors.split(',').some(part => part.trim() === selector)).map(([, , body]) => body);
  const HIDDEN = /display\s*:\s*none/;

  // display:none would drop the column headers from the accessibility tree, and
  // data-label text does not put them back.
  test.each(['.es-table thead', '.s-table.stack thead'])('hide their headers from sight only: %s', selector => {
    const bodies = rules(css, selector);
    expect(bodies.filter(body => HIDDEN.test(body))).toEqual([]);
    expect(bodies.some(body => body.includes('clip:') && body.includes('position: absolute'))).toBe(true);
  });

  test('a later override in a narrower query is seen', () => {
    for (const rule of ['display: none', 'display:none', 'display : none']) {
      const planted = `${css}\n@media (max-width: 640px) {\n  .x, .es-table thead { ${rule}; }\n}\n`;
      expect(rules(planted, '.es-table thead').some(body => HIDDEN.test(body))).toBe(true);
    }
  });
});

test('an import error is announced where focus stays', () => {
  // Preview writes its errors to #import-status and leaves focus on the button.
  expect(read('templates/settings.html').match(/<p[^>]*id="import-status"[^>]*>/)?.[0]).toContain('role="alert"');
});
