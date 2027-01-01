// A catalog row's Add opens the setup wizard on that one service, and the
// wizard starts at the setup step with it picked. Browser-free: the real
// functions are lifted out of app.js and run against a stub api and a stub DOM,
// as in currency_check.mjs. The Add link's href is fed back into initWizard as
// window.location.search, so the link and the wizard are tested together.
//
//   node scripts/setup_preselect_check.mjs
import './i18n_stub.mjs';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const src = readFileSync('app/static/js/app.js', 'utf8');
const escapeHtml = value => String(value).replaceAll('&', '&amp;').replaceAll('"', '&quot;').replaceAll('<', '&lt;');
const grab = name => {
  const offset = src.search(new RegExp(`  (?:async )?function ${name}\\(`));
  assert.ok(offset >= 0, `${name} is in app.js`);
  const rest = src.slice(offset);
  const next = rest.search(/\n  (?:async )?function /);
  return next >= 0 ? rest.slice(0, next) : rest;
};

// "a&b c+d" needs encoding: unencoded, the query string reads service=a.
const ODD = 'a&b c+d';
const services = [
  { slug: 'honeygain', name: 'Honeygain', category: 'bandwidth', platforms: ['macos'], docker: { image: 'honeygain/honeygain' } },
  { slug: 'storj', name: 'Storj', category: 'storage', docker: { image: 'storjlabs/storagenode' }, deployed: true },
  { slug: ODD, name: 'Odd', category: 'compute', docker: { image: 'odd/odd' } },
  { slug: 'grass', name: 'Grass', category: 'depin', platforms: ['desktop'], website: 'https://grass.io' },
];
const box = (id, slugs, status = 'online') => ({ id, name: `box${id}`, status, containers: slugs.map(slug => ({ slug })) });

// ---- The catalog row --------------------------------------------------------
// grab('capFirst') includes the PLATFORM_NAMES table just before platformName.
const platformHelpers = [grab('capFirst'), grab('platformName')].join('\n');
const renderAs = (isOwner, onlineWorkers) => new Function(
  'escapeHtml', '_isOwner', 'catalogOnlineWorkers',
  `${platformHelpers}\n${grab('categoryLabel')}\n${grab('runsOn')}\n${grab('workerCopies')}\n${grab('gradeBadge')}\n${grab('isThirdPartyImage')}\n${grab('thirdPartyBadge')}\n${grab('hasReferral')}\n${grab('webLink')}\n${grab('signupLink')}\n${grab('renderCatalogCard')}\nreturn renderCatalogCard;`,
)(escapeHtml, isOwner, onlineWorkers);
const row = (slug, { owner = true, workers = null } = {}) => renderAs(owner, workers)(services.find(s => s.slug === slug));
const addHref = html => (html.match(/<a href="(\/setup\?[^"]*)"/) || [])[1];

assert.match(row('honeygain'), /<td class="cat-plat">Docker, macOS<\/td>/);
assert.match(row('honeygain'), /<a href="\/setup\?service=honeygain"[^>]*>Add<\/a>/);
assert.match(row('honeygain'), /data-action="openServiceDetail" data-a1="honeygain">Details</, 'Details still opens the modal');
assert.equal(addHref(row(ODD)), '/setup?service=a%26b%20c%2Bd', 'the slug is URL-encoded');
assert.match(row('storj'), /data-action="openServiceDetail"[^>]*>Manage</);
assert.match(row('storj'), /<a href="\/setup\?service=storj"[^>]*title="Run Storj on another box"[^>]*>Add<\/a>/, 'Add when the boxes are unknown');
assert.match(row('storj', { workers: [box(1, ['storj']), box(2, [])] }), /title="Run Storj on another box"/, 'Add when a box lacks it');
assert.doesNotMatch(row('storj', { workers: [box(1, ['storj']), box(2, ['storj'])] }), /\/setup/, 'no Add when every online box runs it');
assert.doesNotMatch(row('grass'), /\/setup/);
assert.match(row('grass'), />Visit</);
// A row without a Details modal (no Docker image) still reaches the full rating:
// the badge links to the provider's section of the ratings page.
assert.match(row('grass'), /<td class="cat-grade"><span class="muted">not rated<\/span><\/td>/, 'an unrated row says not rated');
assert.doesNotMatch(row('grass'), /grade-link/, 'an unrated row links nowhere');
{
  const rated = { ...services.find(s => s.slug === 'grass'), rating_result: { rated: true, grade: 'F', top_cons: [{ text: 'A con.' }] } };
  const html = renderAs(true, null)(rated);
  assert.match(html, /<a class="grade-link" href="https:\/\/geiserx\.github\.io\/CashPilot\/ratings\/#grass"[^>]*><span class="grade-badge grade-f"/, 'a rated row links its grade to the ratings page');
}
for (const slug of ['honeygain', 'storj', ODD]) {
  assert.doesNotMatch(row(slug, { owner: false }), /\/setup/, `a non-owner gets no Add on ${slug}`);
}
assert.match(row('honeygain', { owner: false }), />Details</, 'a non-owner still opens the modal');
assert.match(row('storj', { owner: false }), />Manage</);
console.log('Catalog rows: Add for the owner (encoded, dropped where the service runs everywhere), Details for everyone.');

// ---- The wizard -------------------------------------------------------------
const CATEGORIES = ['bandwidth', 'storage', 'compute', 'depin', 'mining', 'sensors'];
function stubDom() {
  const cards = CATEGORIES.map(value => {
    const cls = new Set();
    const cb = { value, checked: false };
    return {
      cb, listeners: [],
      classList: { add: c => cls.add(c), remove: c => cls.delete(c), toggle: c => (cls.has(c) ? cls.delete(c) : cls.add(c), cls.has(c)), contains: c => cls.has(c) },
      querySelector: () => cb,
      addEventListener(type, fn) { this.listeners.push(fn); },
    };
  });
  return {
    cards,
    querySelectorAll(sel) {
      if (sel === '.category-card') return cards;
      if (sel === '.category-card.selected input') return cards.filter(c => c.classList.contains('selected')).map(c => c.cb);
      throw new Error(`unexpected selector ${sel}`);
    },
  };
}

async function openWizard(search, { prefs = ['bandwidth'], prefsFail = false, catalogFail = false } = {}) {
  const document = stubDom();
  const toasts = [];
  const api = async path => {
    if (path === '/api/preferences') {
      if (prefsFail) throw new Error('Error 500');
      return { selected_categories: JSON.stringify(prefs) };
    }
    if (path === '/api/services/available') {
      if (catalogFail) throw new Error('Error 502');
      return services;
    }
    throw new Error(`unexpected api ${path}`);
  };
  const loaded = [];
  const wiz = new Function(
    'api', 'toast', 'document', 'window', 'updateWizardUI', 'loadWizardServices', 'loadWizardSetupForms',
    `let wizardState;\n${grab('initWizard')}\n${grab('wizardPreselect')}\n${grab('wizardPreferencesBody')}
     return { initWizard, state: () => wizardState, body: () => wizardPreferencesBody(wizardState) };`,
  )(api, (msg, type) => toasts.push({ msg, type }), document, { location: { search } },
    () => {}, () => loaded.push('services'), () => loaded.push('forms'));
  await wiz.initWizard();
  const checked = document.cards.filter(c => c.cb.checked).map(c => c.cb.value);
  return { ...wiz, toasts, loaded, checked, document };
}
const searchOf = href => href.slice(href.indexOf('?'));

{
  const w = await openWizard(searchOf(addHref(row('honeygain'))));
  assert.equal(w.state().step, 3);
  assert.deepEqual(w.state().selectedServices, ['honeygain']);
  assert.deepEqual(w.loaded, ['services', 'forms']);
}
{
  const w = await openWizard(searchOf(addHref(row('storj'))));
  assert.equal(w.state().step, 3, 'starts at the setup step');
  assert.deepEqual(w.state().selectedServices, ['storj']);
  assert.deepEqual(w.state().categories, ['bandwidth', 'storage']);
  assert.deepEqual(w.checked, ['bandwidth', 'storage'], 'step 1 shows both categories ticked');
  assert.deepEqual(w.loaded, ['services', 'forms']);
  assert.deepEqual(w.toasts, []);
  assert.equal(w.body().selected_categories, JSON.stringify(['bandwidth']), 'finishing does not save the added category');
  // Untick it and tick it again on step 1: now it is the user's pick.
  const storage = w.document.cards.find(c => c.cb.value === 'storage');
  storage.listeners.forEach(fn => fn()); storage.listeners.forEach(fn => fn());
  assert.equal(w.body().selected_categories, JSON.stringify(['bandwidth', 'storage']), 'a category the user ticks is saved');
}
{
  const w = await openWizard(searchOf(addHref(row(ODD))));
  assert.equal(w.state().step, 3, 'an encoded slug reaches the wizard');
  assert.deepEqual(w.state().selectedServices, [ODD]);
}
{
  const w = await openWizard('?service=storj', { prefs: ['storage'] });
  assert.deepEqual(w.state().categories, ['storage'], 'no duplicate category');
  assert.equal(w.body().selected_categories, JSON.stringify(['storage']), 'a saved category stays saved');
}
{
  const w = await openWizard('?service=storj', { prefsFail: true });
  assert.equal(w.state().step, 3);
  assert.equal('selected_categories' in w.body(), false, 'unread preferences are not overwritten with an empty list');
}
{
  const w = await openWizard('?service=nope');
  assert.equal(w.state().step, 1, 'an unknown slug preselects nothing');
  assert.deepEqual(w.toasts, [{ msg: 'No service called "nope" in the catalog', type: 'warning' }]);
}
{
  const w = await openWizard('?service=storj', { catalogFail: true });
  assert.equal(w.state().step, 1);
  assert.equal(w.toasts.length, 1);
  assert.doesNotMatch(w.toasts[0].msg, /No service called/, 'a failed fetch is not reported as an unknown service');
  assert.match(w.toasts[0].msg, /Could not load the catalog/);
}
{
  const w = await openWizard('');
  assert.equal(w.state().step, 1, 'plain /setup starts at step 1');
  assert.equal(w.body().selected_categories, JSON.stringify(['bandwidth']));
}
console.log('/setup?service=<slug> starts the wizard at the setup step with that service picked, and saves only the user\'s categories.');

// ---- A mining pool tracked by payout address --------------------------------
// It has no image, but it is not an app to install: the wizard says so and
// sends the user to the Settings field the collector reads.
{
  const pool = { slug: 'ocean', name: 'OCEAN', category: 'mining', manual_only: true, platforms: [], docker: { image: '', env: [] },
    referral: { account: false, signup_url: 'https://ocean.xyz/getstarted' }, cashout: { dashboard_url: 'https://ocean.xyz/stats' } };
  const app = { manual_only: true, slug: 'grass', name: 'Grass', category: 'depin', platforms: ['desktop'], docker: { image: '' } };
  const referralNote = () => '';
  const form = new Function('escapeHtml', 'referralNote', 'envInputFields',
    `const _setupServices = new Map();\n${platformHelpers}\n${grab('categoryLabel')}\n${grab('hasAccount')}\n${grab('hasReferral')}\n${grab('webLink')}\n${grab('signupLink')}\n${grab('_setupSignupHtml')}\n${grab('renderServiceSetupForm')}\nreturn renderServiceSetupForm;`)(escapeHtml, referralNote, () => '');
  const html = form(pool, []);
  assert.match(html, /<a href="\/settings#collector-ocean"[^>]*>Add your payout address<\/a>/, 'the pool step links to its Settings field');
  assert.match(html, /CashPilot Club runs no miner for it/);
  assert.doesNotMatch(html, /Desktop only|Install the app/, 'a pool is never called a desktop app');
  assert.match(html, /href="https:\/\/ocean\.xyz\/getstarted"/, 'the signup link stays the catalog one');
  assert.match(form(app, []), /Desktop only/, 'an app-only service keeps its install text');
}
console.log('A mining pool step asks for the payout address in Settings, never for an app install.');
