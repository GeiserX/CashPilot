// F97: the IP rating opens its explanation on a tap, not only on hover.
//
// The badge kept its explanation in a title attribute only, and a phone has no
// hover. The badge is now the summary of a disclosure; the title stays for a mouse.
import { expect, test } from 'bun:test';
import { cut, lift, read, t } from './lib/web.ts';

const page: any = { t };
lift(read('static/js/ip_quality.js'), [], { globalThis: page, window: page, document: undefined, t });
const html: string = page.CPIpScore.badge({
  state: 'ok', verdict: 'poor', score: 27, ip_type: 'hosting', reasons: ['hosting_list'],
  asn: { number: 64501, name: '<b>Example</b> DC', country: 'DE' }, sources: [],
});

test('the badge is a disclosure summary', () => {
  expect(html).toStartWith('<details class="ipq-disc">');
  expect(html).toContain('<summary class="flag ipq flag-warn"');
  expect(html).toContain('>Datacenter · poor</summary>');
});

test('the explanation is in the page, not only in the title', () => {
  const why = cut(html, '<div class="ipq-why">', '</div>');
  expect(why).toStartWith('<div class="ipq-why">IP quality 27/100');
  // Escaped like the title: a network name from a public list is text.
  expect(why).toContain('&lt;b&gt;Example&lt;/b&gt;');
  expect(html).not.toContain('<b>');
});

test('the explanation keeps its lines', () => {
  expect(cut(read('static/css/style.css'), '.ipq-why {', '}')).toContain('white-space: pre-line');
});
