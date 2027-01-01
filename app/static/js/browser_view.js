// The screen of one browser. noVNC comes from our own files, and the picture from this server.
// It asks for a ticket first: the address of a WebSocket can end in a log, and a used ticket
// opens nothing.
import RFB from '../vendor/novnc-1.7.0/core/rfb.js';
import keysyms from '../vendor/novnc-1.7.0/core/input/keysymdef.js';

const byId = id => document.getElementById(id);
const view = byId('browser-view');
const screen = byId('cpb-screen');
const state = byId('browser-state');
const again = byId('browser-again');
const typing = byId('browser-type');
const text = byId('browser-text');
const keysButton = byId('browser-keys');
const fullButton = byId('browser-full');
const tools = byId('browser-tools');
const api = `/api/workers/${encodeURIComponent(screen.dataset.workerId)}/desktops/${encodeURIComponent(screen.dataset.desktopId)}`;
const ENTER = 0xff0d;
const TAB = 0xff09;
// A way that opened and then says nothing would leave "connecting" on the page for ever.
const CONNECT_WITHIN = 20000;

let rfb = null;
let attempt = 0;
let next = null;

view.querySelector('main > header').append(tools);

// What the page says over the screen, and the one thing the person can do about it.
function say(message, label = '', action = null) {
  byId('browser-state-text').textContent = message;
  state.hidden = !message;
  again.hidden = !action;
  again.textContent = label;
  next = action;
}

function connected(yes) {
  view.classList.toggle('is-connected', yes);
  tools.hidden = !yes;
  if (!yes) { typing.hidden = true; text.value = ''; keysButton.setAttribute('aria-expanded', 'false'); }
}

const wait = ms => new Promise((resolve) => { setTimeout(resolve, ms); });

// `mine` ends an old attempt: a second press must not leave two of them running.
// `second`: the socket did not open after a good ticket. See stream().
async function open(second = false) {
  attempt += 1;
  const mine = attempt;
  const current = () => mine === attempt;
  connected(false);
  say(t('browsers.view.connecting'));
  try {
    for (;;) {
      const desktop = await CP.api(api);
      if (!current()) return;
      if (desktop.status === 'running') break;
      if (desktop.status !== 'starting') {
        const why = [t('browsers.view.not_running'), desktop.status_detail].filter(Boolean).join(' ');
        say(why, t('app.start'), start);
        return;
      }
      say(t('browsers.view.starting'));
      await wait(3000);
      if (!current()) return;
    }
    const ticket = await ask();
    if (ticket && current()) stream(ticket, current, second);
  } catch (err) {
    if (current()) failed(err);
  }
}

// The server looks at the whole way before it gives a ticket, so a refusal says what is missing.
async function ask() {
  try {
    return (await CP.api(`${api}/stream-ticket`, { method: 'POST' })).ticket;
  } catch (err) {
    // 409 is only "not running", and the browser did run a moment ago.
    if (err.status !== 409) throw err;
    const { status } = await CP.api(api);
    if (status === 'starting') throw err;
    say(err.message, t('app.start'), start);
    return null;
  }
}

// The server's text says it: no such browser, a worker that is too old, not paired or silent.
function failed(err) {
  if (err.status === 401) { location.reload(); return; }
  say(err.message, t('app.retry'), () => open());
}

async function start() {
  say(t('browsers.view.starting'));
  try {
    await CP.api(`${api}/start`, { method: 'POST' });
    await open();
  } catch (err) {
    failed(err);
  }
}

function stream(ticket, current, second) {
  const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const path = window.CP_URL(`${api}/stream`);
  let worked = false;
  screen.replaceChildren();
  rfb = new RFB(screen, `${scheme}//${location.host}${path}?ticket=${encodeURIComponent(ticket)}`);
  const mine = rfb;
  // The whole desktop in the window. Its own size stays, for other viewers.
  rfb.scaleViewport = true;
  const late = setTimeout(() => mine.disconnect(), CONNECT_WITHIN);
  // No "clipboard" listener and no paste: what one side copies never goes to the other by itself.
  rfb.addEventListener('connect', () => {
    clearTimeout(late);
    if (!current()) { mine.disconnect(); return; }
    worked = true;
    connected(true);
    say('');
    const canvas = screen.querySelector('canvas');
    canvas.tabIndex = 0;
    canvas.setAttribute('aria-label', screen.getAttribute('aria-label'));
    canvas.setAttribute('aria-describedby', 'browser-hint');
    if (document.activeElement === document.body) mine.focus({ preventScroll: true });
  });
  rfb.addEventListener('disconnect', () => {
    clearTimeout(late);
    if (!current()) return;
    rfb = null;
    connected(false);
    // A page cannot read why a WebSocket did not open, but the answer to a new ticket says it.
    // Once only, so a way that never opens does not end in a loop.
    if (!worked && !second) { open(true); return; }
    say(worked ? t('browsers.view.ended') : t('browsers.view.no_way'), t('app.retry'), () => open());
  });
}

again.addEventListener('click', () => { if (next) next(); });

// Every key goes to the browser, Tab too, so there must be a way out for who has no mouse.
let escapeAt = 0;
screen.addEventListener('keydown', (event) => {
  if (event.key !== 'Escape' || event.repeat) { escapeAt = 0; return; }
  const now = event.timeStamp;
  if (escapeAt && now - escapeAt < 600) {
    escapeAt = 0;
    keysButton.focus();
  } else {
    escapeAt = now;
  }
}, true);

keysButton.addEventListener('click', () => {
  typing.hidden = !typing.hidden;
  keysButton.setAttribute('aria-expanded', String(!typing.hidden));
  text.value = '';
  if (!typing.hidden) text.focus();
});

typing.addEventListener('submit', (event) => {
  event.preventDefault();
  const typed = text.value;
  text.value = '';
  for (const letter of typed) rfb?.sendKey(keysyms.lookup(letter.codePointAt(0)), null);
});
typing.addEventListener('click', (event) => {
  const key = event.target.dataset.key;
  if (key) rfb?.sendKey(key === 'Tab' ? TAB : ENTER, key);
});

// iPhones have no full screen for a page.
fullButton.hidden = !document.fullscreenEnabled;
fullButton.addEventListener('click', () => {
  if (document.fullscreenElement) document.exitFullscreen();
  else view.requestFullscreen().catch(() => {});
});
document.addEventListener('fullscreenchange', () => {
  fullButton.setAttribute('aria-pressed', String(document.fullscreenElement === view));
});

window.addEventListener('pagehide', () => { attempt += 1; rfb?.disconnect(); });

open();
