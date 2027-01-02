// Catalog, worker and rate values show on the page as plain text.
//
// A code, a slug, an env key, a platform or a payout method can hold any
// character. The page shows it as text and keeps its own layout.
import { describe, expect, test } from 'bun:test';
import { draw } from './lib/draw.ts';
import { APP_JS, escapeHtml, functionSource, lift, read } from './lib/web.ts';

const ODD = '<b title="x">\'&';
const ODD_TEXT = '&lt;b title=&quot;x&quot;&gt;&#39;&amp;';

describe('formatCurrency() with a code that Intl does not know', () => {
  const format = (display: string, rates: unknown, native?: string) =>
    lift(functionSource(read(APP_JS), 'formatCurrency'), ['formatCurrency'], {
      _displayCurrency: display, _exchangeRates: rates, formatAmount: String,
    }).formatCurrency(5, native, 2);
  const formatNative = (native: string) => format('USD', { crypto_usd: {}, fiat: {} }, native);

  test('an unknown display code comes back as plain text', () => {
    // A rate exists for the code, but Intl does not know it, so the amount is
    // written with the code itself.
    const text = format(ODD, { fiat: { [ODD]: 2 } });
    expect(text).not.toMatch(/[<>"&]/);
    expect(text).toEndWith('btitlex'); // the letters of the code
  });

  test('a known currency still formats', () => {
    expect(format('EUR', { fiat: { EUR: 0.9 } })).toMatch(/EUR|€/);
  });

  test('a reading currency with no rate comes back as plain text', () => {
    const text = formatNative(ODD);
    expect(text).not.toMatch(/[<>"&]/);
    expect(text).toEndWith('btitlex');
  });

  test('a reading currency with no rate still shows the code', () => {
    expect(formatNative('XMR')).toEndWith('XMR');
  });

  test.each(['$MYST', 'LONGTOKENNAME1234'])('a code that the server accepts shows in full: %s', code => {
    expect(formatNative(code)).toEndWith(` ${code}`);
  });
});

const catalogService = (values = {}) => ({
  slug: 'storj', name: 'Storj', category: 'storage', short_description: 'd', platforms: ['docker'],
  docker: { image: 'x', env: [] }, ...values,
});
const deployedService = (values = {}) => ({
  slug: 'storj', name: 'Storj', deployed: true, docker: { image: 'x', env: [] }, ...values,
});

describe('catalog and worker values are text', () => {
  test('a slug on a catalog card', () => {
    const html = draw('renderCatalogCard', [catalogService({ slug: ODD })]);
    expect(html).not.toContain('<b title');
    expect(html).toContain(ODD_TEXT);
  });

  test('an env key on a setup form', () => {
    const svc = catalogService({ manual_only: true, docker: { image: 'x', env: [{ key: ODD, label: 'L' }] } });
    const html = draw('renderServiceSetupForm', [svc, []]);
    expect(html).not.toContain('<b title');
    expect(html).toContain(ODD_TEXT);
  });

  test('a payout method on a service detail', () => {
    const html = draw('renderServiceDetail', [deployedService({ payout_verified: { method: ODD, quarter: 'Q1' } }), []]);
    expect(html).not.toContain('<b title');
    expect(html).toContain(ODD_TEXT);
  });

  test('a slug on a collector', () => {
    const html = draw('collectorHtml', [{ slug: ODD, name: 'Storj', fields: [] }, {}, 'none']);
    expect(html).not.toContain('<b title');
    expect(html).toContain(ODD_TEXT);
  });

  test('a stored container row', () => {
    const worker = {
      id: 1, name: 'box', status: 'online',
      containers: [{ slug: 'storj', status: ODD, tunnel_status: ODD, instance: 1, net_tx_24h: ODD, net_rx_24h: ODD }],
    };
    expect(draw('renderServiceDetail', [deployedService(), [worker]])).not.toContain('<b title');
  });

  test('platforms on a setup form', () => {
    const svc = catalogService({ platforms: [ODD], manual_only: true, docker: { image: '', env: [] } });
    expect(draw('renderServiceSetupForm', [svc, []])).not.toContain('<b title');
  });

  test('the estimate unit on a service detail', () => {
    const svc = deployedService({ earnings: { monthly_low: 1, monthly_high: 2, per: ODD } });
    expect(draw('renderServiceDetail', [svc, []])).not.toContain('<b title');
  });
});

describe('the isolation check links https pages only', () => {
  const render = (docs: string) =>
    lift(functionSource(read('templates/fleet.html'), 'renderIsolation'), ['renderIsolation'], {
      esc: escapeHtml, t: () => 'how',
    }).renderIsolation({ findings: [{ detail: 'finding', docs }] });

  test('a non-https doc link is dropped', () => {
    const html = render('app:open');
    expect(html).not.toContain('app:open');
    expect(html).not.toContain('<a ');
  });

  test('an https doc is still linked', () => {
    expect(render('https://example.com/x')).toContain('href="https://example.com/x"');
  });
});

describe('the device link', () => {
  // What _showDeviceLink() writes beside the deploy row.
  function show(slug: string, device: object): string {
    let drawn = '';
    const insertAdjacentHTML = (_where: string, html: string) => { drawn += html; };
    const names = ['hasReferral', 'webLink', 'accountLink', '_showDeviceLink'];
    lift(names.map(name => functionSource(read(APP_JS), name)).join('\n'), ['_showDeviceLink'], {
      escapeHtml, t: () => 'x', _deviceLinkUrls: new Map(), document: { getElementById: () => null },
    })._showDeviceLink(slug, { insertAdjacentHTML, parentElement: { insertAdjacentHTML } }, [device]);
    return drawn;
  }

  test('its id shows as text', () => {
    const html = show(ODD, { id: '1', registered: false, steps: 's', url: '' });
    expect(html).not.toContain('id="device-link-<b');
    expect(html).toContain('device-link-&lt;b');
  });

  test.each([['https://example.org/a', 1], ['app:open', 0], ['//example.org/x', 0]])(
    'a reminder has an Open button only for a web address: %s', (url, shown) => {
      const html = show('storj', { id: 'a', registered: false, url });
      expect(html.split('data-device-link')).toHaveLength(Number(shown) + 1);
    });
});

describe('links open a web page', () => {
  const links = (url: string) => ({
    website: url, referral: { signup_url: url }, cashout: { dashboard_url: url, method: 'auto' },
  });
  const linked = (url: string) => catalogService({ manual_only: true, ...links(url), docker: { image: '', env: [] } });

  test.each(['app:open', ' App:open', 'ftp://example.org/x', 'mailto:a@example.org', '//example.org/x'])(
    'an address that is not a web address is left out: %s', url => {
      const html = draw('renderCatalogCard', [linked(url)])
        + draw('renderServiceDetail', [deployedService(links(url)), []])
        + draw('renderServiceSetupForm', [deployedService({ category: 'storage', ...links(url) }), []]);
      expect(html.toLowerCase()).not.toContain(url.trim().toLowerCase());
      expect(html).not.toContain('href=""');
    });

  test.each(['https://example.org/a', 'http://192.168.1.9:8080/'])('a web address still shows: %s', url => {
    expect(draw('renderCatalogCard', [linked(url)])).toContain(`href="${url}"`);
  });
});
