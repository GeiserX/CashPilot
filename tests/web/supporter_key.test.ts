// The supporter key controls handle requests that finish out of order.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, lift, read } from './lib/web.ts';

const CODE = cut(read(APP_JS), '  // Settings > About: the optional supporter key.', '  function selectUpdateWorker(');

function openControls() {
  const nodes: any = {
    'supporter-key': {}, 'supporter-key-input': { value: 'key A' }, 'supporter-mark': { hidden: true, textContent: '' },
    'supporter-key-remove': { hidden: true }, 'supporter-key-status': { textContent: '' },
  };
  const requests: any[] = [];
  const controls = lift(CODE, ['loadSupporterKey', 'saveSupporterKey', 'removeSupporterKey'], {
    t: (key: string) => key,
    document: { getElementById: (id: string) => nodes[id] || null },
    api: (url: string, options: any) => new Promise((resolve, reject) => {
      expect(url).toBe('/api/supporter-key');
      requests.push({ options, resolve, reject });
    }),
  });
  const state = () => ({
    markHidden: nodes['supporter-mark'].hidden, removeHidden: nodes['supporter-key-remove'].hidden,
    note: nodes['supporter-key-status'].textContent,
  });
  return { ...controls, requests, state, input: nodes['supporter-key-input'] };
}
const OLD = { supporter: true, stored: true, name: 'Old supporter' };

describe.each(['save', 'remove'])('the first read never overwrites a %s', action => {
  test.each(['during-write', 'late-result', 'late-error'])('%s', async timing => {
    const page = openControls();
    const initial = page.state();
    const saving = action === 'save';
    const reading = page.loadSupporterKey();
    const writing = saving ? page.saveSupporterKey() : page.removeSupporterKey();
    if (timing === 'during-write') {
      page.requests[0].resolve(OLD);
      await reading;
      expect(page.state()).toEqual(initial);
    }
    page.requests[1].resolve({ supporter: saving, stored: saving });
    await writing;
    if (timing === 'late-result') page.requests[0].resolve(OLD);
    if (timing === 'late-error') page.requests[0].reject(new Error('Network error'));
    await reading;
    expect(page.state()).toEqual({
      markHidden: !saving, removeHidden: !saving, note: `app.supporter.${saving ? 'saved' : 'removed'}`,
    });
  });
});

test.each([['unchanged', 'key A', ''], ['edited', 'key B', 'key B']])(
  'save clears only the value it submitted: %s', async (_name, typed, left) => {
    const page = openControls();
    const writing = page.saveSupporterKey();
    page.input.value = typed;
    page.requests[0].resolve({ supporter: true, stored: true });
    await writing;
    expect(page.requests[0].options.body.key).toBe('key A');
    expect(page.input.value).toBe(left);
  });
