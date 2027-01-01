// The platform names in the setup wizard and the catalog.
import { expect, test } from 'bun:test';
import { APP_JS, lift, read, t } from './lib/web.ts';

const src = read(APP_JS);
// The whole app.js, with three of its private functions handed out.
const { CP } = lift(`${src.slice(0, src.lastIndexOf('  return {'))}
  return { platformName, renderWizardServiceCard, renderCatalogCard }; })();`, ['CP'], {
  t, window: { _userRole: 'owner' }, navigator: { language: 'en' },
  document: { readyState: 'loading', addEventListener() {} },
  MutationObserver: class { observe() {} },
});
const service = {
  slug: 'grass', name: 'Grass', category: 'depin', manual_only: true,
  platforms: ['browser-extension', 'windows', 'macos', 'android', 'ios'],
};

test('every catalog platform reads as its name', () => {
  expect(['android', 'browser-extension', 'docker', 'ios', 'linux', 'macos', 'web', 'windows'].map(CP.platformName))
    .toEqual(['Android', 'Browser extension', 'Docker', 'iOS', 'Linux', 'macOS', 'Web', 'Windows']);
});

test('the wizard card names them', () => {
  expect(CP.renderWizardServiceCard(service))
    .toContain('<div class="manual-notice">Browser extension/Windows/macOS/Android/iOS only');
});

test('the catalog row names the same ones', () => {
  expect(CP.renderCatalogCard({ ...service, deployed: true }))
    .toContain('<td class="cat-plat">Browser extension, Windows, macOS, Android, iOS</td>');
});

test('no platform is capitalised by hand', () => {
  expect(src).not.toContain('p.charAt(0).toUpperCase() + p.slice(1)');
});
