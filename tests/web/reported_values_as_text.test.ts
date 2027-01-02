// The dashboard shows what a worker or a provider reports as plain text.
//
// A status word, a stats figure, a copy number, a currency code: each comes
// from outside the page and goes into its HTML. Each must read there exactly
// as it was sent, once escaped, whatever characters it holds.
import { describe, expect, test } from 'bun:test';
import { draw } from './lib/draw.ts';
import { APP_JS, functionSource, lift, read } from './lib/web.ts';

const ODD = '<b title="x">\'&';
const ODD_TEXT = '&lt;b title=&quot;x&quot;&gt;&#39;&amp;';
// An amount shows only the letters, digits, dots, lines and dashes of a code.
const ODD_CODE = 'btitlex';
const count = (html: string, part: string) => html.split(part).length - 1;

const instance = (values = {}) => ({
  node: 'box', worker_id: 1, status: 'running', cpu: '1.00', memory: '2.0 MB', instance: 1,
  container_name: 'cashpilot-storj', can_command: true, ...values,
});
const service = (details: object[], values = {}) => ({
  slug: 'storj', name: 'Storj', container_status: 'running', instances: details.length, instance_details: details,
  cpu: '1.00', memory: '2.0 MB', balance: 1, currency: 'USD', ...values,
});
const row = (svc: object, breakdown: object | null = null) => draw('renderServiceRow', [svc, breakdown]);

describe('a service row', () => {
  test.each(['container_status', 'cpu', 'memory'])('shows its %s as text', field => {
    const html = row(service([instance()], { [field]: ODD }));
    expect(html).not.toContain('<b title');
    expect(html).toContain(ODD_TEXT);
  });

  test.each(['status', 'cpu', 'memory'])('shows the %s of a copy as text', field => {
    const html = row(service([instance(), instance({ instance: 2, [field]: ODD })]));
    expect(html).not.toContain('<b title');
    expect(html).toContain(ODD_TEXT);
  });

  test('a status word is escaped once, and known words keep their label', () => {
    expect(row(service([instance()], { container_status: 'a&b' })))
      .toContain('<span class="status-dot a&amp;b"></span> A&amp;b</span>');
    expect(row(service([instance()])))
      .toContain('<span class="badge badge-running"><span class="status-dot running"></span> Running</span>');
  });

  test('a copy number is a number', () => {
    const html = row(service([instance({ instance: ODD }), instance({ instance: 3 })]));
    expect(html).not.toContain('<b title');
    expect(html).toContain('box #1<');
    expect(html).toContain('box #3<');
    expect(html).toContain('data-a3="3"');
  });

  test.each([5, 0.5])('a currency without a price shows as text at a balance of %d', balance => {
    const html = row(service([instance()]), {
      balance, delta: 0.25, signup_bonus: 0.1, currency: ODD,
      cashout: { min_amount_comparable: 10, eligible: false },
    });
    expect(html).not.toContain('<b title');
    // The change, the balance with its second line, the bonus and both ends of the payout bar.
    expect(count(html, ODD_CODE)).toBe(5);
    expect(count(html, ODD_TEXT)).toBe(1);
  });
});

test('a copy number is a number in the service detail', () => {
  const svc = { slug: 'storj', name: 'Storj', deployed: true, docker: { image: 'x', env: [] } };
  const worker = {
    id: 1, name: 'box', status: 'online',
    containers: [
      { slug: 'storj', status: 'running', instance: ODD },
      { slug: 'storj', status: 'running', instance: 2 },
    ],
  };
  const html = draw('renderServiceDetail', [svc, [worker]]);
  expect(html).not.toContain('<b title');
  expect(html).toContain('box #1<');
  expect(html).toContain('box #2<');
});

test('a currency without a price shows as text in the payout window', () => {
  const entry = {
    platform: 'storj', name: 'Storj', balance: 5, currency: ODD,
    cashout: { min_amount_comparable: 10, eligible: false },
  };
  const html = draw('openClaimModal', ['storj'], { '/api/earnings/breakdown': [entry] });
  expect(html).not.toContain('<b title');
  expect(count(html, ODD_CODE)).toBe(3);
});

test('the currency list shows each code as text', () => {
  const rates = { fiat: { EUR: 0.9, [ODD]: 1 }, crypto_usd: {} };
  const html = draw('populateCurrencyDropdown', [], { '/api/exchange-rates': rates });
  expect(html).not.toContain('<b title');
  expect(html).toContain(`<option value="${ODD_TEXT}">${ODD_TEXT}</option>`);
  expect(html).toContain('<option value="EUR">EUR</option>');
});

test('a hint shows only its allowed tags', () => {
  const link: Record<string, string> = { href: 'https://example.com', target: '_blank', id: 'x' };
  const kept = ['A', 'TABLE'];
  const made: string[] = [];
  // A stand-in for the page: a template parses the hint.
  const node = (tag: string, attrs: Record<string, string>, text: string) => ({
    tagName: tag, textContent: text, attributes: Object.entries(attrs).map(([name, value]) => ({ name, value })),
    getAttribute: (n: string) => (n in attrs ? attrs[n] : null),
    setAttribute: (n: string, v: string) => { attrs[n] = v; },
    removeAttribute: (n: string) => delete attrs[n],
    replaceWith: () => kept.splice(kept.indexOf(tag), 1),
  });
  const document = {
    createTextNode: (text: string) => text,
    createElement(tag: string) {
      made.push(tag);
      const found = { querySelectorAll: () => [node('A', link, 'site'), node('TABLE', {}, 'x')] };
      return tag === 'template' ? { content: found } : found;
    },
  };
  lift(functionSource(read(APP_JS), 'sanitizeHint'), ['sanitizeHint'], { document })
    .sanitizeHint('<a>site</a><table>x</table>');
  expect({ made, kept, link }).toEqual({
    made: ['template'],
    kept: ['A'],
    link: { href: 'https://example.com', target: '_blank', rel: 'noopener noreferrer' },
  });
});
