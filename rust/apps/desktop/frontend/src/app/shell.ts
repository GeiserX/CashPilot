// The page chrome every screen draws: the top bar, the page head and foot, and the
// wiring they all share (navigation, the currency picker, the release note).
import { DismissReleaseNotice, NO_ANSWER_MS, NotReady, SaveSettings, StartNoteShown } from "../bridge/app";
import { focusHeading } from "../render/focus";
import { notReady } from "../render/not_ready";
import { escapeHtml } from "../render/format";
import { ht, t } from "../render/i18n";
import { notificationMessage } from "../render/reminders";
import { releaseNoticeChange, renderReleaseNotice } from "../render/release_notice";
import { runtimeState } from "../render/runtime_state";
import { renderAddServiceButton, renderTopnav } from "../render/topbar";
import { totalText } from "../render/total";
import type { AppState, NotificationItem, RuntimeStatus } from "../wails";
import { loadAppState, navigate, render } from "./hooks";
import { activeView, state, type View, visit } from "./store";
import { showErrorToast } from "./toast";
export const root = document.querySelector<HTMLDivElement>("#app")!;

// The version of the program, from Rust (main.ts reads it at start). "" until then.
let version = "";

export function setVersion(next: string) {
  version = next;
}

// What the start says about the data of an earlier version, in English. It stays on
// every page until the window closes. "" when there is nothing to say.
let startNote = "";
let startNoteSaid = false;

export function setStartNote(next: string) {
  startNote = next;
}

// Rust gives the news of an update again at each start until the user has seen them.
function sayStartNoteShown() {
  if (startNoteSaid || !root.querySelector(".start-note")) return;
  startNoteSaid = true;
  void StartNoteShown().catch(showErrorToast);
}

// One bar, no sidebar: brand, the views, then the money and the alerts. The page
// title moves into the page itself (pageHead), like the web console.
export function pageHead(title: string, actions = "") {
  return `
    <div class="page-head">
      <h1 class="page-title">${escapeHtml(title)}</h1>
      ${actions ? `<div class="page-actions">${actions}</div>` : ""}
    </div>
  `;
}

export function pageFoot() {
  return `
    <footer class="page-foot">
      <span>CashPilotClub Desktop${version ? ` v${escapeHtml(version)}` : ""}</span>
      <button class="footer-link" data-url="https://github.com/GeiserX/CashPilot">${ht("main.foot.source")}</button>
      <button class="footer-link" data-url="https://github.com/GeiserX/CashPilot/issues">${ht("main.foot.reportProblem")}</button>
      <button class="footer-link" data-url="https://github.com/sponsors/GeiserX">${ht("main.foot.sponsor")}</button>
    </footer>
  `;
}

export function officialLogoMark() {
  return `
    <svg class="brand-logo" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" aria-hidden="true">
      <defs>
        <linearGradient id="cpSun" x1="0%" y1="0%" x2="0%" y2="100%">
          <stop offset="0%" stop-color="#FFD54F"/>
          <stop offset="40%" stop-color="#FF9800"/>
          <stop offset="72%" stop-color="#E91E63"/>
          <stop offset="100%" stop-color="#AB47BC"/>
        </linearGradient>
        <mask id="cpBands">
          <rect width="256" height="256" fill="#fff"/>
          <rect x="16" y="150" width="224" height="10" fill="#000"/>
          <rect x="16" y="172" width="224" height="13" fill="#000"/>
          <rect x="16" y="197" width="224" height="16" fill="#000"/>
        </mask>
      </defs>
      <g transform="translate(128,128) scale(1.3333333) translate(-128,-132)">
        <circle cx="128" cy="132" r="96" fill="url(#cpSun)" mask="url(#cpBands)"/>
        <g transform="translate(130,112) rotate(-17) scale(1.85)" fill="#0a0608" opacity="1">
          <path d="M37,1.2 C35.8,-1.8 32,-3.8 26,-3.9 L-22,-3.9 L-36.5,-4.8 L-37.6,-3.2 L-15,3.6 L24,3.8 C30.5,3.8 35,3 37,1.2 Z"/>
          <path d="M-25,-3.9 L-31.8,-18.4 L-37.2,-18.6 L-36.4,-4.6 Z"/>
          <path d="M-28.8,-18.6 L-42.5,-19.6 L-42.2,-17.6 L-31,-16.8 Z"/>
          <path d="M-10,-7.2 L-23,-7.2 C-25.4,-7.2 -25.4,-1.8 -23,-1.8 L-10,-1.8 C-8.4,-1.8 -8.4,-7.2 -10,-7.2 Z"/>
          <path d="M9,3 L-6,3.4 L-16.8,12.6 L-19.5,9.4 L-20.2,9.6 L-18.6,13.4 L-12.2,13.2 Z"/>
        </g>
      </g>
    </svg>
  `;
}

const POPULAR_CURRENCIES = [
  "USD", "EUR", "GBP", "JPY", "CAD", "AUD", "CHF", "CNY", "INR",
  "BRL", "MXN", "PLN", "SEK", "NOK", "DKK", "CZK", "HUF", "RON",
];

function renderCurrencyOptions(currencies: string[], selected: string): string {
  const available = new Set(currencies);
  const popular = POPULAR_CURRENCIES.filter((code) => available.has(code));
  const popularSet = new Set(popular);
  const remaining = currencies.filter((code) => !popularSet.has(code)).sort();
  const option = (code: string) =>
    `<option value="${escapeHtml(code)}" ${code === selected ? "selected" : ""}>${escapeHtml(code)}</option>`;
  const parts = popular.map(option);
  if (parts.length > 0 && remaining.length > 0) {
    parts.push('<option disabled>──────────</option>');
  }
  for (const code of remaining) {
    parts.push(option(code));
  }
  return parts.join("");
}

export function topbar(active: View, current: AppState) {
  // The total was computed IN summary.displayCurrency, so it must be labelled
  // with that -- not with the configured preference, which can differ (the
  // summary is a snapshot and the setting can change under it). Falling back to
  // config only when the summary has no currency of its own.
  const disp = current.summary?.displayCurrency || current.config.displayCurrency || "USD";
  return `
    <header class="topbar">
      <div class="topbar-brand">
        ${officialLogoMark()}
        <span>CashPilotClub</span>
      </div>
      ${renderTopnav(active)}
      <div class="topbar-right">
        ${renderAddServiceButton(active)}
        <button class="topbar-runtime ${runtimeUsable(current.runtime) ? "" : "text-warn"} ${active === "runtime" ? "active" : ""}" data-view="runtime" title="${escapeHtml(dockerTitle(current.runtime))}">${topbarRuntimeLabel(current.runtime)}</button>
        <span class="topbar-earnings" title="${ht("main.topbar.totalTitle")}">${escapeHtml(totalText(current.summary, disp))}</span>
        <select class="currency-select" id="currency-select" title="${ht("main.topbar.currencyTitle")}">
          ${renderCurrencyOptions(current.currencies || ["USD", "EUR"], current.config.displayCurrency)}
        </select>
        <details class="notification-menu">
          ${renderAlerts(current.notifications, notReady(current, "notifications"))}
        </details>
      </div>
    </header>
    ${startNote ? `<div class="start-note" role="status" dir="auto">${escapeHtml(startNote)}</div>` : ""}
    ${renderReleaseNotice(current.releaseNotice)}
  `;
}

/**
 * The page of a view whose first read is not ready: its title and the reason, and no
 * table, no zero and no empty list. False for any other error.
 */
function renderNotReady(view: View, title: string, error: unknown): boolean {
  if (!(error instanceof NotReady) || !state) return false;
  drawPage(`
    <div class="app-layout">
      <div class="main-content">
        ${topbar(view, state)}
        <main class="page-content">
          ${pageHead(title)}
          <p class="tip" role="status" data-not-ready>${escapeHtml(error.message)}</p>
        </main>
        ${pageFoot()}
      </div>
    </div>
  `);
  focusHeading(root);
  return true;
}

/**
 * The page of a view that could not be read. A page that is still on screen stays, with
 * all that was typed in it, and the error is a toast. Otherwise the error is the page: the
 * old page was left, so its timers and forms are gone.
 */
export function renderPageError(view: View, title: string, error: unknown) {
  if (renderNotReady(view, title, error)) return;
  const page = document.querySelector("main");
  if (page && !page.hasAttribute("inert") && !page.querySelector("[data-page-error]")) {
    showErrorToast({scope: view, error: String(error)});
    return;
  }
  if (!state) return;
  drawPage(`
    <div class="app-layout">
      <div class="main-content">
        ${topbar(view, state)}
        <main class="page-content">
          ${pageHead(title)}
          <p class="tip" role="alert" tabindex="-1" data-page-error>${escapeHtml(String(error))}</p>
          <button class="btn btn-primary" data-page-retry>${ht("boot.failed.retry")}</button>
        </main>
        ${pageFoot()}
      </div>
    </div>
  `, (scope) => scope.querySelector("[data-page-retry]")?.addEventListener("click", render));
  document.querySelector<HTMLElement>("[data-page-error]")?.focus();
}

export function runtimeUsable(runtime: RuntimeStatus) {
  return runtime.available || (runtime.nativeAvailable && runtimeState(runtime).kind !== "unknown");
}

/** What Rust says about Docker, or that this version cannot look at it. */
function dockerTitle(runtime: RuntimeStatus) {
  return runtimeState(runtime).kind === "not-available" ? t("notReady.docker") : runtime.message || "";
}

export function topbarRuntimeLabel(runtime: RuntimeStatus) {
  const label = runtime.available ? ht("main.topbar.runtimeReady")
    : ["unknown", "not-available"].includes(runtimeState(runtime).kind) ? ht("main.topbar.runtimeUnknown")
    : runtime.nativeAvailable ? ht("main.topbar.nativeMode") : ht("main.topbar.runtimeOffline");
  return `<span class="runtime-dot ${runtimeUsable(runtime) ? "ok" : "warn"}"></span>${label}`;
}

/** partly: some kinds of alerts have no source yet, so an empty list is no "none". */
export function renderAlerts(notifications: NotificationItem[] | null, partly = false) {
  return `
    <summary aria-label="${ht("main.alerts.title")}">${ht("main.alerts.title")}${notifications?.length ? ` <span class="notify-badge">${notifications.length}</span>` : ""}</summary>
    <div class="notification-popover">
      <strong>${ht("main.alerts.title")}</strong>
      ${notifications?.length ? notifications.map((item) => `
        <div class="notification-item ${escapeHtml(item.level)}">
          <span>${escapeHtml(item.title)}</span>
          <small>${escapeHtml(notificationMessage(item))}</small>
        </div>
      `).join("") : `<p class="muted"${partly ? " data-not-ready" : ""}>${partly ? ht("notReady.short") : ht("main.alerts.none")}</p>`}
    </div>
  `;
}

export function updateRuntimeChrome(current: AppState) {
  const button = document.querySelector<HTMLButtonElement>(".topbar-runtime");
  if (button) {
    button.classList.toggle("text-warn", !runtimeUsable(current.runtime));
    button.title = dockerTitle(current.runtime);
    button.innerHTML = topbarRuntimeLabel(current.runtime);
  }
  const alerts = document.querySelector(".notification-menu");
  if (alerts) alerts.innerHTML = renderAlerts(current.notifications, notReady(current, "notifications"));
  updateReleaseNotice(current);
}

// A release check that ends while a page is open shows its note there, without
// redrawing the page: only the note under the top bar changes.
function updateReleaseNotice(current: AppState) {
  const topbarEl = document.querySelector(".topbar");
  if (!topbarEl) return;
  const existing = document.querySelector<HTMLElement>(".release-notice");
  const close = existing?.querySelector<HTMLElement>("[data-release-dismiss]");
  const link = existing?.querySelector<HTMLElement>("[data-url]");
  const shown = existing ? {version: close?.dataset.releaseDismiss || "", url: link?.dataset.url || ""} : null;
  const change = releaseNoticeChange(shown, current.releaseNotice);
  if (change.action === "keep") return;
  if (change.action === "remove") {
    existing?.remove();
    return;
  }
  const holder = document.createElement("template");
  holder.innerHTML = change.html;
  const fresh = holder.content.firstElementChild as HTMLElement | null;
  if (!fresh) return;
  if (existing) existing.replaceWith(fresh);
  else topbarEl.after(fresh);
  wireReleaseDismiss(fresh);
}

// Each × is wired once, however often the shell wiring runs over it.
const wiredDismiss = new WeakSet<HTMLElement>();

function wireReleaseDismiss(scope: ParentNode) {
  scope.querySelectorAll<HTMLButtonElement>("[data-release-dismiss]").forEach((button) => {
    if (wiredDismiss.has(button)) return;
    wiredDismiss.add(button);
    button.addEventListener("click", async () => {
      // Only the note goes: the page and what was typed in it stay as they are.
      button.closest(".release-notice")?.remove();
      try {
        await DismissReleaseNotice(button.dataset.releaseDismiss || "");
        await loadAppState();
      } catch (error) {
        showErrorToast({scope: "settings", error: String(error)});
      }
    });
  });
}

export function wireShellNav(scope: ParentNode) {
  scope.querySelectorAll<HTMLButtonElement>("[data-view]").forEach((button) => {
    button.addEventListener("click", () => {
      const next = button.dataset.view;
      if (next === "dashboard" || next === "wizard" || next === "catalog" || next === "settings" || next === "fleet" || next === "activity" || next === "import" || next === "runtime" || next === "security") {
        navigate(next);
      }
    });
  });
  wireReleaseDismiss(scope);
  const currency = scope.querySelector<HTMLSelectElement>("#currency-select");
  const shown = currency?.value ?? "";
  currency?.addEventListener("change", () => void send("#currency-select", () => SaveSettings({displayCurrency: currency.value}), async () => {
    await loadAppState().catch((error) => showErrorToast({scope: "settings", error: String(error)}));
    render();
  }, (error) => {
    // Not saved: the box shows the currency in use again.
    currency.value = shown;
    showErrorToast({scope: "settings", error: String(error)});
  }, { readAgain: loadAppState }));
}

// A view opened from the navigation starts at the top. The next draw scrolls up
// once, after the page is in place.
let resetScrollAfterRender = false;

export function requestScrollReset() {
  resetScrollAfterRender = true;
}

export function maybeResetScroll() {
  if (!resetScrollAfterRender) return;
  resetScrollAfterRender = false;
  requestAnimationFrame(() => window.scrollTo({top: 0, left: 0}));
}

export function capitalize(value: string) {
  return value ? value.charAt(0).toUpperCase() + value.slice(1) : "";
}

// FORMS AND ANSWERS
//
// 1. What is being sent is locked as a whole (send). From the click until the write settles
//    nothing in its area can be changed, and no second write of the same area starts. The
//    refresh after it locks nothing.
// 2. No answer draws over a form in use (draw). A form is in use while the user has it open,
//    changed something in it or has the cursor in it, and while it is being sent. The page
//    around it is drawn at once, and the form when it is released. When what it belongs to is
//    gone, it goes too.

const FIELD = "input, select, textarea";

/**
 * Every form: where it is and, when the user opens it, what is there while it is open. Its
 * first attribute names the form when a page has several, on the form or on what it is in.
 */
export const FORMS: [at: string, opened?: string][] = [
  ["#join-form", "#join-form"],
  ["[data-device-form]"],
  ["[data-proxy-editor]", "form"],
  ["[data-proxy-list]", "form"],
  ["[data-proxy-copy-form]"],
  ["[data-custom-editor]", "form"],
  ["#import-input"],
  ["#import-preview"],
  ["#settings-variables"],
  ["#image-updates-slot"],
  ["#restore-preview", "form"],
  // Also while it shows a login check: that belongs to what is typed.
  ["[data-form-slug]", "[data-credential-check-result]:not(:empty)"],
  ["[data-compose-arch]"],
  ["[data-third-party-ack]"],
  ["[data-import-deploy-panel]", "[data-consent-active]"],
  ["[data-payouts-slug] .payout-record", "[open]"],
  [".backup-form[data-slug]", "form"],
  ["#income-export-form"],
  ["[data-wallet-reveal-slot]", '[data-wallet-reveal-view="ask"]'],
];

/** What the user types in to see less of a page. It stays while the cursor is in it. */
export const FILTERS = "#catalog-search";

/** Whether a field differs from what was drawn. */
function changed(field: Element): boolean {
  const { type, checked, defaultChecked, value, defaultValue, validity, dataset } = field as HTMLInputElement;
  if (field.matches("select")) {
    const options = [...(field as unknown as HTMLSelectElement).options];
    const drawn = options.find((option) => option.defaultSelected) ?? options.find((option) => !option.disabled);
    return options.some((option) => option.selected !== (option === drawn));
  }
  return type === "checkbox" || type === "radio" ? checked !== defaultChecked : value !== defaultValue || validity.badInput || dataset.clear === "true";
}

function inUse(form: Element): boolean {
  const opened = FORMS.find(([at]) => form.matches(at))?.[1];
  return Boolean(opened && (form.matches(opened) || form.querySelector(opened)))
    || [...locks.values()].some(({ sent }) => sent.some((part) => form.contains(part)))
    || [form, ...form.querySelectorAll(FIELD)].some((field) => field.matches(FIELD) && (field === document.activeElement || changed(field)));
}

/** The forms in use in a part of the page. One inside another goes with the outer one. */
function formsInUse(scope: ParentNode): HTMLElement[] {
  const found = FORMS.flatMap(([at]) => [...scope.querySelectorAll<HTMLElement>(at)]).filter(inUse);
  return found.filter((form) => !found.some((other) => other !== form && other.contains(form)));
}

/** The same form in newer markup: the one with its name. Two of one name are no answer. */
function twinOf(form: Element, fresh: Element): Element | undefined {
  const at = FORMS.find(([place]) => form.matches(place))?.[0] ?? FILTERS;
  const attribute = /\[([\w-]+)\]/.exec(at)?.[1] ?? "id";
  const name = (one: Element) => one.closest(`[${attribute}]`)?.getAttribute(attribute);
  const same = [...fresh.querySelectorAll(at)].filter((other) => name(other) === name(form));
  return same.length === 1 ? same[0] : undefined;
}

const depth = (node: Element, top: Element): number => (node === top ? 0 : 1 + depth(node.parentElement!, top));
const childWith = (parent: Element, node: Element) => [...parent.children].find((child) => child.contains(node))!;

/** Puts the children of `fresh` in place of those of `now`. Only `form` stays, for its twin. */
function merge(now: Element, fresh: Element, twin: Element, form: Element) {
  const [next, old] = [childWith(fresh, twin), childWith(now, form)];
  const nodes = [...fresh.childNodes];
  for (const node of [...now.childNodes]) if (node !== old) node.remove();
  old.before(...nodes.slice(0, nodes.indexOf(next)));
  old.after(...nodes.slice(nodes.indexOf(next) + 1));
  if (next !== twin) merge(old, next, twin, form);
}

/**
 * Puts newer markup on the page with the forms in use in the places of their twins. One
 * without a twin goes: what it belonged to is gone.
 */
function drawAround(at: Element, fresh: Element, forms: Element[]) {
  const cursor = document.activeElement as HTMLInputElement | null;
  const { selectionStart = null, selectionEnd = null, selectionDirection = null } = cursor ?? {};
  const pairs = forms.map((form) => [twinOf(form, fresh), form] as const).filter((pair): pair is readonly [Element, Element] => Boolean(pair[0]));
  // The one with the cursor is not moved when its place is as deep as before.
  const still = pairs.find(([twin, form]) => form.contains(cursor) && depth(twin, fresh) === depth(form, at));
  const seen = pairs.filter((pair) => pair !== still).filter(([twin, form]) => {
    const visible = form.getClientRects().length > 0;
    twin.replaceWith(form);
    return visible;
  });
  if (still) merge(at, fresh, ...still);
  else at.replaceChildren(...fresh.childNodes);
  // Its new place can be in a closed part of the page.
  for (const [, form] of seen) {
    for (let part = form.parentElement?.closest("details"); part; part = part.parentElement?.closest("details")) part.open = true;
  }
  if (!cursor?.isConnected || document.activeElement === cursor || !forms.some((form) => form.contains(cursor))) return;
  cursor.focus({ preventScroll: true });
  if (selectionStart !== null) cursor.setSelectionRange(selectionStart, selectionEnd, selectionDirection ?? undefined);
}

// The forms that were in use when newer markup came. It is drawn when they are released.
const held = new Set<Element>();
// While the button of the mouse is down nothing is released: the click is still to come.
let pressed = false;

function release() {
  if (pressed || ![...held].some((form) => form.isConnected && !inUse(form))) return;
  held.clear();
  render();
}
// A click without a pointer is Enter or Space: it can close a form and keep the focus.
for (const type of ["focusout", "input", "change", "click"]) document.addEventListener(type, () => setTimeout(release, 0));
document.addEventListener("pointerdown", () => { pressed = true; }, true);
for (const type of ["pointerup", "pointercancel"]) {
  document.addEventListener(type, () => {
    pressed = false;
    setTimeout(release, 0);
  }, true);
}

/** The names of the element that has the focus, as a selector. */
function focusKey(): string {
  const element = document.activeElement;
  if (!element || element === document.body) return "";
  const names = [...element.attributes].filter(({ name }) => name === "id" || name === "name" || name.startsWith("data-") || (name === "value" && element.matches("[type=radio]")));
  return names.map(({ name, value }) => `[${name}="${CSS.escape(value)}"]`).join("");
}

/** Gives the focus back to what had it, when the user has not moved on. */
function refocus(key: string) {
  if (key && document.activeElement === document.body) root.querySelector<HTMLElement>(key)?.focus({ preventScroll: true });
}

/**
 * Draws a part of a page. `wire` gets the new markup and looks for its buttons in it: a form
 * in use, which stays as it is, has its own already.
 */
export function draw(at: HTMLElement, html: string, wire: (scope: ParentNode) => void = () => {}) {
  if (FORMS.some(([form]) => at.matches?.(form)) && inUse(at)) {
    held.add(at);
    return;
  }
  held.delete(at);
  const focus = focusKey();
  const forms = formsInUse(at);
  const filters = [...at.querySelectorAll(FILTERS)].filter((filter) => filter === document.activeElement);
  forms.forEach((form) => held.add(form));
  try {
    if (forms.length + filters.length === 0) {
      at.innerHTML = html;
      wire(at);
    } else {
      const fresh = at.cloneNode(false) as HTMLElement;
      fresh.innerHTML = html;
      wire(fresh);
      drawAround(at, fresh, [...forms, ...filters]);
    }
  } finally {
    // Also when wire failed: what is being sent stays locked.
    showLocks();
    refocus(focus);
  }
}

// The page on show: the view, the visit and, in the wizard and the first run, the step.
let drawn = "";

/** Draws the page of the active view. Another page or another step ends the forms. */
export function drawPage(html: string, wire: (scope: ParentNode) => void = () => {}, step = "") {
  const page = `${activeView} ${visit} ${step}`;
  if (page !== drawn) {
    root.innerHTML = "";
    // Nor are they kept in memory, with what was typed in them.
    held.clear();
  }
  drawn = page;
  draw(root, html, (scope) => {
    wireShellNav(scope);
    wire(scope);
  });
  sayStartNoteShown();
  maybeResetScroll();
}

/**
 * Ends a form that the user opened: it was cancelled, or what it held is saved. One that is
 * always on its page is emptied instead, or drawn again in the same step.
 */
export function closeForm(at: string) {
  document.querySelectorAll(at).forEach((form) => {
    form.remove();
    // Nor is it kept in memory, with what was typed in it.
    held.delete(form);
  });
}

/** What a form holds is stored now, so that is what it was drawn with. Its secrets go. */
export function formSaved(at: string) {
  const fields = [...document.querySelectorAll(at)].flatMap((part) => [part, ...part.querySelectorAll(FIELD)]) as HTMLInputElement[];
  for (const field of fields.filter((part) => part.matches(FIELD))) {
    if (field.matches("[type=password], [data-secret]")) field.value = "";
    if (field.matches("select")) for (const option of (field as unknown as HTMLSelectElement).options) option.defaultSelected = option.selected;
    else if (field.type === "checkbox" || field.type === "radio") field.defaultChecked = field.checked;
    else if (field.type !== "file") field.defaultValue = field.value;
    delete field.dataset.clear;
  }
}

interface Lock {
  /** What was on the page when it was sent. After a return to the page it is drawn anew. */
  sent: Element[];
  note: HTMLElement | null;
  /** What had the focus in the area. */
  focus: Element | null;
  key: string;
}
/** The areas that are being sent, by their selector. */
const locks = new Map<string, Lock>();

/** Locks every area that is being sent, also after a draw, with its note beside it. */
export function showLocks() {
  for (const [area, { note }] of locks) {
    const parts = document.querySelectorAll(area);
    parts.forEach((part) => part.setAttribute("inert", ""));
    // Beside it, never in it: a screen reader reads nothing in a locked area.
    const beside = document.querySelector(area.split(", ")[0]) ?? parts[0];
    if (note) (beside?.closest("table, ul") ?? beside)?.after(note);
  }
}

function unlock(area: string, { note, focus, key }: Lock) {
  locks.delete(area);
  document.querySelectorAll(area).forEach((part) => part.removeAttribute("inert"));
  note?.remove();
  showLocks();
  if (document.activeElement !== document.body) return;
  if (focus?.isConnected) (focus as HTMLElement).focus({ preventScroll: true });
  else refocus(key);
}

export interface Sending<R = unknown> {
  /**
   * Reads what is stored, and keeps it for the draw that follows. With it the area says after 45 s that no answer came,
   * and is free once this read worked. Without it the write can take minutes (a container, a
   * window of the system) and the area stays locked until it settles. It ends no form: it is
   * also called for an answer that comes later, when the user can have typed something new.
   */
  readAgain?: () => Promise<R>;
  /** After Check again, while the form still holds what was sent: ends it when that is stored. */
  stored?: (read: R) => unknown;
  /** What the note says meanwhile. sayMeanwhile changes it. */
  say?: string;
}

/** Another text for the note of an area that is being sent with `say`; none takes it away. */
export function sayMeanwhile(area: string, text = "") {
  const note = locks.get(area)?.note;
  if (note) note.textContent = text;
}

/**
 * Sends one write. `area` is the selector of all that is locked for it, and its name: while
 * it runs, a second one of the same area does not start. The note stands beside the first.
 */
export async function send<T, R>(
  area: string, write: () => Promise<T>, use: (value: T) => unknown, fail: (error: unknown) => unknown, { readAgain, stored, say = readAgain ? t("savenote.saving") : "" }: Sending<R> = {},
): Promise<void> {
  // Also when another write has locked a part of it, or the page is left already.
  const sent = [...document.querySelectorAll(area)];
  if (locks.has(area) || sent.some((part) => part.closest("[inert]"))) return;
  const active = document.activeElement;
  const note = say || readAgain ? document.createElement("p") : null;
  const lock: Lock = { sent, note, focus: active?.closest?.(area) ? active : null, key: focusKey() };
  if (note) {
    note.className = "muted compact-copy";
    note.setAttribute("role", "status");
    note.textContent = say;
  }
  locks.set(area, lock);
  showLocks();
  const timer = readAgain && setTimeout(() => {
    if (!note) return;
    note.innerHTML = `${ht("runtime_state.attention.tag.unknown")} <button class="secondary compact-btn" data-check-again>${ht("runtimepage.checkAgain")}</button>`;
    note.querySelector("button")?.addEventListener("click", async () => {
      let read: R;
      try {
        read = await readAgain();
      } catch (error) {
        showErrorToast(String(error));
        return;
      }
      if (locks.get(area) !== lock) return;
      stored?.(read);
      unlock(area, lock);
      render();
    });
  }, NO_ANSWER_MS);
  let settled: () => unknown;
  let late = () => {};
  try {
    const value = await write();
    settled = () => use(value);
  } catch (error) {
    settled = () => fail(error);
    late = () => showErrorToast(String(error));
  }
  clearTimeout(timer);
  if (locks.get(area) === lock) {
    unlock(area, lock);
    await settled();
    return;
  }
  // The user went on without this answer: the page shows what is stored now.
  late();
  await readAgain?.().catch((error) => showErrorToast(String(error)));
  render();
}
