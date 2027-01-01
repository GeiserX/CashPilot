// Run the real update card with a worker whose socket proxy policy is stale.
//
// The policy lives in the operator's compose file, which no image update
// changes, so the worker sends the release it needs and the commands that
// bring the compose file to it. Only running renderUpdateCard proves they reach
// the card, escaped, and that a worker cannot plant a javascript: link there.
//
//   node scripts/proxy_policy_card_check.mjs
//
// Exits non-zero on any mismatch.
import './i18n_stub.mjs';
import {readFileSync} from 'node:fs';

const src = readFileSync('app/static/js/app.js', 'utf8');
const grab = name => {
  const i = src.indexOf(`function ${name}(`);
  if (i < 0) {
    console.error(`FAIL: ${name} is not defined in app/static/js/app.js`);
    process.exit(1);
  }
  const rest = src.slice(i);
  const end = rest.search(/\n  (?:async )?function [A-Za-z_]/);
  return rest.slice(0, end > 0 ? end : 4000);
};

const container = {innerHTML: '', querySelector: () => null};
const document = {getElementById: id => (id === 'update-card-container' ? container : null)};
const fns = ['escapeHtml', 'proxyPolicyLink', 'renderUpdateCard'].map(grab).join('\n');
const render = new Function(
  'document',
  `let updateCardWorkerOnly = false; let updateCardWorkerId = 1; ${fns}; return renderUpdateCard;`,
)(document);

let bad = 0;
const check = (label, cond, detail) => {
  console.log(`  ${cond ? 'ok  ' : 'FAIL'} ${label}${cond ? '' : `  <- ${detail}`}`);
  if (!cond) bad++;
};

const base = {current_display: 'v2.1.9', compose_managed: true, known: true, latest: '2.1.9'};
const fix = {
  release: 'v2.1.9',
  command: 'docker compose pull cashpilot-socket-proxy cashpilot-worker',
  url: 'https://github.com/GeiserX/CashPilot/blob/v2.1.9/docker-compose.worker.yml',
  recreate: 'docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker',
};

render({...base, proxy_policy_fix: null}, []);
check('a current policy shows no note', !container.innerHTML.includes('socket proxy'), container.innerHTML);

render({...base, proxy_policy_fix: fix}, []);
const html = container.innerHTML;
const codeboxMatch = html.match(/<div class="codebox"><pre>([\s\S]*?)<\/pre>/);
check('names the release', html.includes('this worker (v2.1.9) needs'), html);
check('codebox pre equals command + newline + recreate',
  codeboxMatch !== null && codeboxMatch[1] === `${fix.command}\n${fix.recreate}`,
  html);
check('links the release compose file', html.includes(`<a href="${fix.url}"`), html);

for (const repo of ['CashPilot-Club', 'CashPilot-Clubx', 'CashPilot-Club.evil', 'CashPilot-Club/../Other']) {
  const url = fix.url.replace('CashPilot', repo);
  render({...base, proxy_policy_fix: {...fix, url}}, []);
  const linked = container.innerHTML.includes(`<a href="${url}"`);
  check(`only the exact repository links (${repo})`, linked === (repo === 'CashPilot-Club'), url);
}

render({...base, proxy_policy_fix: {...fix, url: 'javascript:alert(1)', command: '<img src=x onerror=alert(1)>'}}, []);
const hostile = container.innerHTML;
check('a non-repository URL is not a link', !hostile.includes('href="javascript:'), hostile);
check('a planted tag is escaped', !hostile.includes('<img'), hostile);

const unraid = {
  kind: 'unraid',
  release: fix.release,
  command: 'drumsergio/cashpilot-socket-proxy:4.0.0',
  url: 'https://github.com/GeiserX/CashPilot/blob/main/docs/app-stores.md#unraid-community-applications',
};
render({...base, compose_managed: false, proxy_policy_fix: unraid}, []);
const unraidHtml = container.innerHTML;
const blocks = Array.from(unraidHtml.matchAll(/<pre class="mono">([^<]*)<\/pre>/g), match => match[1]);
check('Unraid shows one repository image block (no recreate or promote block)',
  JSON.stringify(blocks) === JSON.stringify([unraid.command]),
  unraidHtml);
check('Unraid tells users to set Repository and remove 3.x Post Arguments',
  unraidHtml.includes('set Repository'),
  unraidHtml);

console.log(bad ? `\nRESULT: FAIL (${bad})` : '\nRESULT: PASS');
process.exit(bad ? 1 : 0);
