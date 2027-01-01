// Escape closes the user menu and gives the focus back to the avatar button.
// It closed only on a click elsewhere, unlike every other menu and modal.
import { expect, test } from 'bun:test';
import { APP_JS, functionSource, lift, read } from './lib/web.ts';

test('Escape closes the user menu and focuses its button', () => {
  const listeners: any = {};
  const classes = new Set<string>();
  let active: any = null;
  const toggle: any = { addEventListener: (type: string, fn: unknown) => { toggle[type] = fn; }, focus() { active = toggle; } };
  const item = {};
  const menu = {
    contains: (node: unknown) => node === item,
    classList: {
      add: (c: string) => classes.add(c), remove: (c: string) => classes.delete(c), contains: (c: string) => classes.has(c),
      toggle: (c: string) => (classes.has(c) ? classes.delete(c) : classes.add(c)),
    },
  };
  lift(functionSource(read(APP_JS), 'initAvatarDropdown'), ['initAvatarDropdown'], {
    submitPasswordChange() {},
    document: {
      getElementById: (id: string) => (({ 'avatar-toggle': toggle, 'avatar-dropdown': menu }) as any)[id] || null,
      addEventListener: (type: string, fn: unknown) => (listeners[type] ||= []).push(fn),
      get activeElement() { return active; },
    },
  }).initAvatarDropdown();
  const press = (key: string) => listeners.keydown.forEach((fn: any) => fn({ key }));
  toggle.click({ stopPropagation() {} });
  active = item;
  press('Tab');
  expect(classes.has('open')).toBe(true);
  press('Escape');
  expect(classes.has('open')).toBe(false);
  expect(active).toBe(toggle);
});
