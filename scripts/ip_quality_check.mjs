// Run the REAL app/static/js/ip_quality.js and check what it draws and sends.
//
// The badge goes into Fleet rows as HTML, so a network name from a public list
// must come out escaped, and a score the page should not show (checks off, a
// private address, an older server) must draw nothing. The Settings section
// must never send an empty key box, which would erase a saved key the page
// cannot show, and must not send a mode the environment fixes.
//   node scripts/ip_quality_check.mjs
// Exits non-zero on any mismatch.
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
import {t} from './i18n_stub.mjs';

const src = readFileSync('app/static/js/ip_quality.js', 'utf8');
let failures = 0;
const check = (ok, what) => {
  if (!ok) { failures += 1; console.error(`FAIL: ${what}`); } else console.log(`ok: ${what}`);
};

// ---- the badge, with no Settings section on the page ----
const ctx = {t, globalThis: null, document: {getElementById: () => null}};
ctx.globalThis = ctx;
vm.runInNewContext(src, ctx);
const {badge, title} = ctx.CPIpScore;

const score = (over) => ({
  verdict: 'good', score: 85, ip_type: 'residential', state: 'fresh', mode: 'online',
  flags: {hosting: false, vpn: false, proxy: false, tor: false, abuse: false},
  asn: {number: 64500, name: 'Example Home', country: 'ES'},
  reasons: ['residential'], sources: [{id: 'proxycheck', ok: true, checked_at: 'x'}],
  ...over,
});

check(badge(null) === '' && badge(undefined) === '' && badge('x') === '', 'no score draws nothing');
check(badge(score({state: 'off'})) === '', 'checks off draws nothing');
check(badge(score({state: 'not_public'})) === '', 'a private address draws nothing');
check(badge({ip_quality: 'old shape'}) === '', 'an older server answer draws nothing');

const good = badge(score());
check(good.includes('flag-ok') && good.includes('>Home · good<'), 'a confirmed home line is a green "Home · good"');
check(title(score()).includes('proxycheck.io'), 'the tooltip names the service that saw the address');

const tor = badge(score({verdict: 'poor', score: 5, ip_type: 'hosting', flags: {tor: true}, reasons: ['tor_exit']}));
check(tor.includes('flag-warn') && tor.includes('>Tor · poor<'), 'a Tor exit says Tor, not Datacenter');

const fair = badge(score({verdict: 'fair', score: 60, reasons: ['residential_asn'], sources: [], state: 'local_only'}));
check(!/flag-(ok|warn)/.test(fair) && fair.includes('>Home · fair<'), 'a home line from the network table alone is fair, with no colour');
check(title(score({sources: [], state: 'local_only'})).includes('local lists only') && !title(score({sources: [], state: 'local_only'})).includes('sent this address nowhere'), 'a local-only score describes its local sources without claiming never sent');

check(badge(score({verdict: 'unknown', score: null, ip_type: 'unknown', reasons: ['no_data']})).includes('IP not scored'), 'unknown says not scored, never clean');

const evil = title(score({asn: {number: 64501, name: '<img src=x onerror=alert(1)>"\'', country: 'ES'}}));
const evilBadge = badge(score({asn: {number: 64501, name: '<img src=x onerror=alert(1)>"\'', country: 'ES'}}));
check(evil.includes('<img') && !evilBadge.includes('<img') && evilBadge.includes('&lt;img') && !/title="[^"]*"'/.test(evilBadge), 'a network name is escaped in the badge');

const odd = title(score({reasons: ['residential', 'made_up_code']}));
check(!odd.includes('made_up_code'), 'an unknown reason code is dropped, not shown raw');

const pending = title(score({state: 'pending'}));
check(pending.includes('queued'), 'a queued lookup says so');

// ---- Settings → IP checks ----
function settings(answer) {
  let html = '';
  const sent = [];
  let clickHandler = null;
  const inputs = [];
  const root = {
    addEventListener: (type, fn) => { if (type === 'click') clickHandler = fn; },
    querySelector: (sel) => {
      if (sel === '[data-ipq-error]') return {hidden: true, textContent: ''};
      if (sel === 'input[name="ipq-mode"]:checked') {
        const m = html.match(/value="(\w+)" checked/);
        return m ? {value: root.picked || m[1]} : null;
      }
      return null;
    },
    querySelectorAll: (sel) => (sel === '[data-ipq-key]' ? inputs : []),
  };
  Object.defineProperty(root, 'innerHTML', {
    get: () => html,
    set: (v) => {
      html = v;
      inputs.length = 0;
      for (const m of v.matchAll(/data-ipq-key="(\w+)"/g)) inputs.push({value: '', getAttribute: () => m[1]});
    },
  });
  const sctx = {
    t,
    globalThis: null,
    document: {getElementById: (id) => (id === 'ip-checks-body' ? root : null)},
    CP: {
      api: async (path, opts) => {
        if (opts && opts.method === 'POST') { sent.push(opts.body.data); return {}; }
        return JSON.parse(JSON.stringify(answer));
      },
      toast: () => {},
    },
  };
  sctx.globalThis = sctx;
  vm.runInNewContext(src, sctx);
  const click = (attrs) => clickHandler({target: {closest: (sel) => {
    const key = sel.slice(1, -1).split('=')[0];
    return key in attrs ? {getAttribute: () => attrs[key]} : null;
  }}});
  return {root, sent, inputs, click, html: () => html};
}

const answer = {
  mode: 'local', mode_from_env: false, custom_host: null,
  network_table: {present: true, rows: 500000, age_seconds: 7200},
  lists: [{id: 'tor', present: true, rows: 1200, age_seconds: 600}, {id: 'ipsum', present: false, rows: null, age_seconds: null}],
  sources: [
    {id: 'proxycheck', host: 'proxycheck.io', key_set: true, key_required: false, daily_cap: 800, used_today: 3, paused_for: 0},
    {id: 'abuseipdb', host: 'api.abuseipdb.com', key_set: false, key_required: true, daily_cap: 0, used_today: 0, paused_for: 0},
  ],
};

const tick = () => new Promise((r) => setTimeout(r, 0));
{
  const page = settings(answer);
  await tick();
  check(page.html().includes('value="local" checked'), 'Settings shows the saved mode');
  check(page.html().includes('Not downloaded yet') && page.html().includes('1200 entries'), 'Settings shows each list and its size');
  check(!/type="password"[^>]*value=/.test(page.html()), 'no key value is ever put in the page');
  page.root.picked = 'online';
  page.click({'data-ipq-save': ''});
  await tick();
  check(page.sent.length === 1 && page.sent[0].ip_checks === 'online', 'Save sends the chosen mode');
  check(!Object.keys(page.sent[0]).some((k) => k.endsWith('api_key')), 'an empty key box is not sent, so a saved key stays');
  page.inputs[1].value = '  k-123 ';
  page.click({'data-ipq-save': ''});
  await tick();
  check(page.sent[1].ip_checks_abuseipdb_api_key === 'k-123' && !('ip_checks_proxycheck_api_key' in page.sent[1]), 'a typed key is sent trimmed, and only that one');
  page.inputs[1].value = 'draft-abuse-key';
  page.click({'data-ipq-clear': 'proxycheck'});
  await tick();
  check(JSON.stringify(page.sent[2]) === '{"ip_checks_proxycheck_api_key":""}', 'Remove key sends only that key, empty');
  check(page.inputs[1].value === 'draft-abuse-key', 'Remove key preserves unrelated draft key inputs across reload');
}
{
  const page = settings({...answer, mode_from_env: true});
  await tick();
  check(page.html().includes('disabled') && page.html().includes('CASHPILOT_IP_CHECKS'), 'a mode fixed by the environment is shown locked');
  page.click({'data-ipq-save': ''});
  await tick();
  check(!('ip_checks' in page.sent[0]), 'a mode fixed by the environment is never sent');
}

if (failures) { console.error(`${failures} check(s) failed`); process.exit(1); }
console.log('ip_quality.js checks passed');
