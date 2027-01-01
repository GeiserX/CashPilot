// A service that also pays on a VPS prefers a home IP; the screens must not say it needs one.
//
// IdlePay and Earn.fm set both residential_ip and vps_ip. The catalog's Needs
// column and the setup wizard's badge still said "residential IP", so a VPS
// user read them as "not for me". Both expressions run on the real catalog.
import { expect, test } from 'bun:test';
import { catalog } from './lib/catalog.ts';
import { APP_JS, cut, lift, read, t } from './lib/web.ts';

const src = read(APP_JS);
const needsCode = cut(src, '    const needs = [];', '    if (svc.requirements && svc.requirements.gpu)');
const badgeLines = src.split('\n').filter(line => line.includes('badge badge-residential'));
const residential = catalog.filter(svc => svc.requirements?.residential_ip);
const both = residential.filter(svc => svc.requirements.vps_ip === true).map(svc => svc.slug);

test('the catalog still has services of both kinds', () => {
  expect(both).toEqual(expect.arrayContaining(['idlepay', 'earnfm']));
  expect(residential.length).toBeGreaterThan(both.length);
  expect(badgeLines).toHaveLength(1);
});

test.each(residential.map(svc => [svc.slug, svc] as const))('%s', (slug, svc) => {
  const { needs } = lift(needsCode, ['needs'], { svc, t });
  // The line is one `${…}` of a template.
  const { badge } = lift(`const badge = ${badgeLines[0].trim().slice(2, -1)};`, ['badge'], { svc, t });
  const preferred = both.includes(slug) ? ' preferred' : '';
  expect(needs).toEqual([`residential IP${preferred}`]);
  expect(badge).toContain(`>Residential IP${preferred}<`);
});
