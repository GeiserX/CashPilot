// The Catalog page leads each group with the services that pay the project.
//
// #435 gave the catalog a `priority` (1 first). A later redesign of the page
// sorted both groups by name again, so services that pay nothing sat above
// Honeygain. The page keeps the order of the API, the setup wizard, the README
// and Desktop: priority first, then the rest by category and name.
import { describe, expect, test } from 'bun:test';
import { catalog } from './lib/catalog.ts';
import { APP_JS, cut, lift, read, t } from './lib/web.ts';

const code = cut(read(APP_JS), '  function filterCatalog() {', '  function renderCatalogCard(svc) {');

/** The slugs of each group, in page order. */
function groups(services: any[], category = 'all'): Record<string, string[]> {
  const grid = { innerHTML: '' };
  lift(code, ['filterCatalog'], {
    t,
    document: {
      querySelector: (sel: string) => (sel === '.filter-tab.active' ? { dataset: { category } } : null),
      getElementById: (id: string) => ({ 'catalog-grid': grid, 'catalog-search': { value: '' } } as any)[id] || null,
    },
    catalogServices: services,
    renderCatalogCard: (svc: any) => `<tr data-slug="${svc.slug}"></tr>`,
  }).filterCatalog();
  return Object.fromEntries([...grid.innerHTML.matchAll(/<tbody class="cat-group">(.*?)<\/tbody>/gs)].map(([, body]) => [
    body.match(/scope="colgroup">([^<]+?) <span/)![1],
    [...body.matchAll(/data-slug="([^"]+)"/g)].map(m => m[1]),
  ]));
}

describe('the real catalog', () => {
  // /api/services/available hides these statuses.
  const services = catalog.filter(svc => !['broken', 'dead', 'dropped'].includes(svc.status))
    .map(({ slug, name, category, priority }) => ({ slug, name, category, priority }));
  const fold = (name: string) => name.toLowerCase().normalize('NFD').replace(/\p{M}/gu, '');
  const less = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);
  const expected = (list: typeof services) => [...list].sort((a, b) =>
    (a.priority ?? Infinity) === (b.priority ?? Infinity)
      ? less(a.category, b.category) || less(fold(a.name), fold(b.name))
      : (a.priority ?? Infinity) - (b.priority ?? Infinity)).map(svc => svc.slug);

  test('the first bandwidth row is the first priority', () => {
    expect(groups(services, 'bandwidth')['Not running'][0]).toBe('bytelixir');
  });

  test.each(['all', ...new Set(services.map(svc => svc.category))])(
    'a tab lists by priority, then category, then name: %s', category => {
      const shown = services.filter(svc => category === 'all' || svc.category === category);
      expect(groups(services, category)['Not running']).toEqual(expected(shown));
    });
});

describe('both groups', () => {
  const bandwidth = (slug: string, name: string, more = {}) => ({ slug, name, category: 'bandwidth', ...more });
  const ROWS = [
    bandwidth('alpha', 'alpha'), bandwidth('zeta', 'Zeta', { priority: 2 }), bandwidth('beta', 'Beta'),
    bandwidth('mu', 'Mu', { priority: 1 }), bandwidth('omega', 'Omega', { priority: 3 }),
  ];

  test('running and not running each lead with priority', () => {
    const rows = ROWS.map(row => ({ ...row, deployed: ['alpha', 'zeta', 'mu'].includes(row.slug) }));
    expect(groups(rows)).toEqual({ 'Running in your fleet': ['mu', 'zeta', 'alpha'], 'Not running': ['omega', 'beta'] });
  });

  test('an installed service that does not run is not listed as running', () => {
    // `running` is absent when no box can say; the service then stays where `deployed` puts it.
    expect(groups([
      bandwidth('up', 'Up', { deployed: true, running: true }),
      bandwidth('stopped', 'Stopped', { deployed: true, running: false }),
      bandwidth('unseen', 'Unseen', { deployed: true }),
      bandwidth('absent', 'Absent', { deployed: false }),
    ])).toEqual({ 'Running in your fleet': ['unseen', 'up'], 'Not running': ['absent', 'stopped'] });
  });

  test('entries without a priority follow by name, whatever the case', () => {
    expect(groups(ROWS)['Not running']).toEqual(['mu', 'zeta', 'omega', 'alpha', 'beta']);
  });

  test('accents do not count, and equal names keep the input order', () => {
    const zeta = bandwidth('zeta', 'Zeta', { priority: 2 });
    const accented = bandwidth('accented', 'Éclair', { priority: 2 });
    const plain = bandwidth('plain', 'eclair', { priority: 2 });
    expect(groups([zeta, accented, plain])['Not running']).toEqual(['accented', 'plain', 'zeta']);
    expect(groups([plain, accented, zeta])['Not running']).toEqual(['plain', 'accented', 'zeta']);
  });

  test('names that differ only in case keep the catalog order', () => {
    const upper = bandwidth('upper', 'Alpha');
    const lower = bandwidth('lower', 'alpha');
    expect(groups([upper, lower])['Not running']).toEqual(['upper', 'lower']);
    expect(groups([lower, upper])['Not running']).toEqual(['lower', 'upper']);
  });

  test('the All tab groups entries without a priority by category', () => {
    expect(groups([
      { slug: 'aaa-miner', name: 'Aaa', category: 'mining' },
      { slug: 'zzz-proxy', name: 'Zzz', category: 'bandwidth' },
      { slug: 'top', name: 'Top', category: 'mining', priority: 1 },
    ])['Not running']).toEqual(['top', 'zzz-proxy', 'aaa-miner']);
  });
});
