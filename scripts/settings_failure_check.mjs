// Run the real Settings failure path against a stub DOM.
//
// CashPilot-cn3: /api/env-info and /api/collectors/meta each carry their own
// .catch, so the only call in loadSettings' Promise.all that can reject is
// /api/config — and its rejection aborts the whole thing before either render
// function runs. Both panels then keep the template's "Loading..." string, and
// the catch body was empty, so nothing ever corrected it. An expired session or
// a restarting server looked like a page that simply never finished loading.
//
// A string test can prove the catch is no longer empty. It cannot prove that
// BOTH containers get written, or that what lands in them says anything useful.
// So this executes the real functions.
//
//   node scripts/settings_failure_check.mjs
//
// Also drives credential-health redraws and the notification bell: unchanged
// polls keep the focused Update button, changed rows restore its equivalent,
// and one service with two forecasts shows the worse one.
//
// Exits non-zero on any mismatch.
import './i18n_stub.mjs';
import {readFileSync} from 'node:fs';

const src = readFileSync('app/static/js/app.js', 'utf8');
const grab = name => {
  const i = src.search(new RegExp(`(?:function ${name}\\(|const ${name} =)`));
  if (i < 0) {
    console.error(`FAIL: ${name} is not defined in app/static/js/app.js`);
    process.exit(1);
  }
  const rest = src.slice(i);
  const end = rest.search(/\n  (?:async )?function [A-Za-z_]/);
  return rest.slice(0, end > 0 ? end : 2000);
};

// A DOM small enough to be obviously correct: two containers holding exactly
// what the template ships.
const made = {};
const document = {
  getElementById(id) {
    if (!['env-vars-container', 'collectors-container'].includes(id)) return null;
    if (!made[id]) made[id] = {innerHTML: 'Loading...'};
    return made[id];
  },
};

const fns = grab('escapeHtml') + '\n' + grab('settingsLoadFailureMessage') + '\n' + grab('settingsPanelsFailed');
const run = new Function('document', `${fns}; return {settingsLoadFailureMessage, settingsPanelsFailed};`)(document);

let bad = 0;
const check = (label, cond, detail) => {
  console.log(`  ${cond ? 'ok  ' : 'FAIL'} ${label}${cond ? '' : `  <- ${detail}`}`);
  if (!cond) bad++;
};

// --- the message itself -----------------------------------------------------
const msg = run.settingsLoadFailureMessage(new Error('401 Unauthorized'));
check('names a cause', /session|expired/i.test(msg), msg);
check('names an action', /reload|sign in/i.test(msg), msg);
check('carries the underlying detail', msg.includes('401 Unauthorized'), msg);

const bare = run.settingsLoadFailureMessage(undefined);
check('survives an error with no message', bare.length > 0 && !bare.includes('undefined'), bare);

// --- what actually lands in the panels --------------------------------------
run.settingsPanelsFailed(new Error('boom'));
for (const id of ['env-vars-container', 'collectors-container']) {
  const html = made[id].innerHTML;
  check(`${id} no longer says Loading`, !html.includes('Loading...'), html);
  check(`${id} explains itself`, /session|expired/i.test(html), html);
}

// --- the message is escaped before it reaches innerHTML ---------------------
// The detail comes from a server response, so it is untrusted.
made['env-vars-container'] = {innerHTML: 'Loading...'};
made['collectors-container'] = {innerHTML: 'Loading...'};
run.settingsPanelsFailed(new Error('<img src=x onerror=alert(1)>'));
check(
  'the error detail is escaped, not injected',
  !made['env-vars-container'].innerHTML.includes('<img'),
  made['env-vars-container'].innerHTML,
);

// --- health polls keep the owner's place, and the bell picks the worst row ---
const statusStart = src.indexOf('  const CREDENTIAL_STATUS = {');
const statusEnd = src.indexOf('\n\n  function credentialStatus', statusStart);
if (statusStart < 0 || statusEnd < 0) {
  console.error('FAIL: CREDENTIAL_STATUS is not defined in app/static/js/app.js');
  process.exit(1);
}

const healthCard = {style: {}};
const healthLink = {hidden: false};
const healthBody = {
  _html: '',
  writes: 0,
  controls: [],
  get innerHTML() { return this._html; },
  set innerHTML(html) {
    if (healthDocument.activeElement && this.controls.includes(healthDocument.activeElement)) {
      healthDocument.activeElement = null;
    }
    // Browser fragment serialization decodes &#39; to an apostrophe.
    this._html = html.replaceAll('&#39;', "'");
    this.writes++;
    this.controls = [...this._html.matchAll(/<button\b[^>]*>/g)].map(match => {
      const tag = match[0];
      const data = name => tag.match(new RegExp(`\\s${name}="([^"]*)"`))?.[1] || '';
      const control = {dataset: {pollKey: data('data-poll-key'), action: data('data-action'), a1: data('data-a1')}};
      control.closest = () => control;
      control.getAttribute = data;
      control.focus = () => { healthDocument.activeElement = control; };
      return control;
    });
  },
  contains(control) { return this.controls.includes(control); },
  querySelectorAll(selector) { return selector === 'a[href], button' ? this.controls : []; },
};
const notifyBadge = {style: {}, textContent: ''};
const notifyList = {innerHTML: '', contains: () => false};
const healthDocument = {
  activeElement: null,
  getElementById(id) {
    return {
      'credential-health-card': healthCard,
      'credential-health-body': healthBody,
      'credential-health-link': healthLink,
      'notify-badge': notifyBadge,
      'notify-list': notifyList,
    }[id] || null;
  },
};
const healthRun = new Function('document', `
  const _isOwner = true;
  const markCollectorExpiry = () => {};
  const notifyDevicesHtml = () => '';
  const DOCKER_LOST_DOC = '';
  let _badgeOffSeen = null;
  ${src.slice(statusStart, statusEnd)}
  ${grab('escapeHtml')}
  ${grab('_pollMarkup')}
  ${grab('pollKey')}
  ${grab('disabledAccountAnchor')}
  ${grab('joinAnd')}
  ${grab('pollControlKey')}
  ${grab('renderPollRegion')}
  ${grab('credentialStatus')}
  ${grab('credentialForecasts')}
  ${grab('credentialChip')}
  ${grab('credentialHealthHtml')}
  ${grab('renderCredentialHealth')}
  ${grab('isCollectorFailure')}
  ${grab('isCollectorProblem')}
  ${grab('collectorAttention')}
  ${grab('renderCollectorAlerts')}
  return {
    renderCredentialHealth,
    renderCollectorAlerts,
    setState(part, value) { _settings[part] = value; },
    health: () => _settings.health,
  };
`)(healthDocument);

const healthRows = [
  {service: 'alpha', field: 'session_cookie', status: 'expiring_soon', age_hours: 1, why: "Bytelixir's session is ageing"},
  {service: 'alpha', field: 'api_token', status: 'expiring_soon', age_hours: 2},
];
healthRun.setState('health', healthRows);
healthRun.renderCredentialHealth();
const initialWrites = healthBody.writes;
const originalFocus = healthBody.controls[1];
originalFocus.focus();
healthRun.setState('health', healthRows.map(row => ({...row})));
healthRun.renderCredentialHealth();
check(
  'an unchanged health poll neither redraws nor drops keyboard focus',
  healthBody.writes === initialWrites && healthDocument.activeElement === originalFocus,
  `writes=${healthBody.writes}, initial=${initialWrites}, focus preserved=${healthDocument.activeElement === originalFocus}`,
);

healthRun.setState('health', healthRows.map((row, index) => index === 1 ? {...row, status: 'likely_expired'} : {...row}));
healthRun.renderCredentialHealth();
check(
  'focus follows the same field and action when a health row moves from second to first',
  healthDocument.activeElement === healthBody.controls[0]
    && healthDocument.activeElement?.dataset.pollKey === originalFocus.dataset.pollKey
    && healthDocument.activeElement?.dataset.a1 === 'alpha'
    && healthDocument.activeElement?.dataset.action === 'openCollectorSection',
  `focused control: ${JSON.stringify(healthDocument.activeElement?.dataset || null)}`,
);

const forecastRows = [
  {service: 'alpha', field: 'session_cookie', status: 'expiring_soon'},
  {service: 'alpha', field: 'unknown', status: 'constructor'},
  {service: 'alpha', field: 'api_token', status: 'likely_expired'},
];
healthRun.setState('alerts', {alerts: []});
healthRun.setState('health', forecastRows);
healthRun.renderCollectorAlerts();
check(
  'the bell shows the most severe forecast for a service',
  notifyList.innerHTML.includes('api token') && !notifyList.innerHTML.includes('session cookie'),
  notifyList.innerHTML,
);
check(
  'choosing the worst forecast does not reorder stored health',
  healthRun.health().map(row => row.field).join(',') === 'session_cookie,unknown,api_token',
  JSON.stringify(healthRun.health()),
);

// Notifications left collector alerts out of the badge. A failed alert read
// (alerts null) with the same forecast still standing must not count it.
const forecastOnly = [{service: 'alpha', field: 'api_token', status: 'expiring_soon'}];
healthRun.setState('alerts', {alerts: [], badge_off: ['collector']});
healthRun.setState('health', forecastOnly);
healthRun.renderCollectorAlerts();
const shownAfterRead = notifyBadge.style.display;
healthRun.setState('alerts', null);
healthRun.renderCollectorAlerts();
check(
  'a failed alert read keeps the badge exclusions the last read carried',
  shownAfterRead === 'none' && notifyBadge.textContent === '?' && notifyList.innerHTML.includes('api token'),
  `after read: ${shownAfterRead}; after failure: ${JSON.stringify(notifyBadge.textContent)}`,
);

console.log(bad ? `\nRESULT: FAIL (${bad})` : '\nRESULT: PASS');
process.exit(bad ? 1 : 0);
