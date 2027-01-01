// F16: Details says how often a service pays and which CPUs its image runs on,
// beside Payout, and only when the catalog has them.
import { expect, test } from 'bun:test';
import { APP_JS, escapeHtml, functionSource, read, t } from './lib/web.ts';

/** The facts grid of a service. Every helper that is not known here draws nothing. */
function facts(svc: object): Record<string, string> {
  const known: any = { t, escapeHtml: (s: unknown) => escapeHtml(s ?? ''), categoryLabel: String, _isOwner: true, _canWrite: true };
  const page = new Proxy(known, {
    has: (_known, key) => key in known || !(key in globalThis),
    get: (_known, key) => (key in known ? known[key] : key === Symbol.unscopables ? undefined : () => ''),
  });
  const html = new Function('page', `with (page) { return (${functionSource(read(APP_JS), 'renderServiceDetail').trim()}); }`)(page)(svc, []);
  return Object.fromEntries([...html.matchAll(/<div class="detail-label">([^<]*)<\/div>\s*<div class="detail-value">([^<]*)<\/div>/g)]
    .map(([, label, value]) => [label, value]));
}
const HONEYGAIN = {
  slug: 'honeygain', name: 'Honeygain', category: 'bandwidth',
  docker: { image: 'honeygain/honeygain:0.8.1', platforms: ['linux/amd64', 'linux/arm64', 'linux/arm/v7'] },
  payment: { methods: ['paypal'], minimum_payout: '$20', frequency: 'On request' },
};

test('details say when it pays and which CPUs it runs on', () => {
  expect(facts(HONEYGAIN)).toMatchObject({ Paid: 'On request', 'CPU architectures': 'linux/amd64, linux/arm64, linux/arm/v7' });
});

test('nothing is shown for a fact the catalog lacks', () => {
  const shown = facts({ ...HONEYGAIN, docker: null, payment: { methods: ['paypal'], minimum_payout: '$20' } });
  expect(Object.keys(shown)).toContain('Payout');
  expect(Object.keys(shown)).not.toContain('Paid');
  expect(Object.keys(shown)).not.toContain('CPU architectures');
});
