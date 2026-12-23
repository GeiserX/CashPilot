// The page chrome every screen draws: the top bar, the page head and foot, and the
// wiring they all share (navigation, the currency picker, the release note).
import { DismissReleaseNotice, NotReady, SaveSettings } from "../bridge/app";
import { focusHeading } from "../render/focus";
import { escapeHtml } from "../render/format";
import { ht } from "../render/i18n";
import { notificationMessage } from "../render/reminders";
import { releaseNoticeChange, renderReleaseNotice } from "../render/release_notice";
import { runtimeState } from "../render/runtime_state";
import { renderAddServiceButton, renderTopnav } from "../render/topbar";
import { totalText } from "../render/total";
import type { AppState, NotificationItem, RuntimeStatus } from "../wails";
import { loadAppState, navigate, render } from "./hooks";
import { state, type View } from "./store";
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

export function setStartNote(next: string) {
  startNote = next;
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
    <svg class="brand-logo" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" aria-hidden="true">
      <defs>
        <linearGradient id="brand-sun-gradient" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="#FFD54F"/>
          <stop offset="35%" stop-color="#FF9800"/>
          <stop offset="65%" stop-color="#E91E63"/>
          <stop offset="100%" stop-color="#7B1FA2"/>
        </linearGradient>
        <clipPath id="brand-sun-clip"><circle cx="16" cy="16" r="11"/></clipPath>
      </defs>
      <circle cx="16" cy="16" r="11" fill="url(#brand-sun-gradient)"/>
      <g clip-path="url(#brand-sun-clip)">
        <rect x="4" y="16" width="24" height="1.2" fill="#0A0A1A" opacity="0.85"/>
        <rect x="4" y="18.5" width="24" height="1.5" fill="#0A0A1A" opacity="0.85"/>
        <rect x="4" y="21.5" width="24" height="2" fill="#0A0A1A" opacity="0.85"/>
        <rect x="4" y="25" width="24" height="3" fill="#0A0A1A" opacity="0.85"/>
        <g transform="translate(17.1,12.2) rotate(-17) scale(0.2)" fill="#0A0A1A" opacity="0.65">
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
        <button class="topbar-runtime ${runtimeUsable(current.runtime) ? "" : "text-warn"} ${active === "runtime" ? "active" : ""}" data-view="runtime" title="${escapeHtml(current.runtime.message || "")}">${topbarRuntimeLabel(current.runtime)}</button>
        <span class="topbar-earnings" title="${ht("main.topbar.totalTitle")}">${escapeHtml(totalText(current.summary, disp))}</span>
        <select class="currency-select" id="currency-select" title="${ht("main.topbar.currencyTitle")}">
          ${(current.currencies || ["USD", "EUR"]).map((currency) => `<option value="${currency}" ${currency === current.config.displayCurrency ? "selected" : ""}>${currency}</option>`).join("")}
        </select>
        <details class="notification-menu">
          ${renderAlerts(current.notifications)}
        </details>
      </div>
    </header>
    ${startNote ? `<div class="start-note" role="status" lang="en" dir="ltr">${escapeHtml(startNote)}</div>` : ""}
    ${renderReleaseNotice(current.releaseNotice)}
  `;
}

/**
 * The page of a view whose first read is not ready: its title and the reason, and no
 * table, no zero and no empty list. False for any other error: the caller shows it.
 */
export function renderNotReady(view: View, title: string, error: unknown): boolean {
  if (!(error instanceof NotReady) || !state) return false;
  root.innerHTML = `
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
  `;
  wireShellNav();
  maybeResetScroll();
  focusHeading(root);
  return true;
}

export function runtimeUsable(runtime: RuntimeStatus) {
  return runtime.available || (runtime.nativeAvailable && runtimeState(runtime).kind !== "unknown");
}

export function topbarRuntimeLabel(runtime: RuntimeStatus) {
  const label = runtime.available ? ht("main.topbar.runtimeReady")
    : runtimeState(runtime).kind === "unknown" ? ht("main.topbar.runtimeUnknown")
    : runtime.nativeAvailable ? ht("main.topbar.nativeMode") : ht("main.topbar.runtimeOffline");
  return `<span class="runtime-dot ${runtimeUsable(runtime) ? "ok" : "warn"}"></span>${label}`;
}

export function renderAlerts(notifications: NotificationItem[] | null) {
  return `
    <summary aria-label="${ht("main.alerts.title")}">${ht("main.alerts.title")}${notifications?.length ? ` <span class="notify-badge">${notifications.length}</span>` : ""}</summary>
    <div class="notification-popover">
      <strong>${ht("main.alerts.title")}</strong>
      ${notifications?.length ? notifications.map((item) => `
        <div class="notification-item ${escapeHtml(item.level)}">
          <span>${escapeHtml(item.title)}</span>
          <small>${escapeHtml(notificationMessage(item))}</small>
        </div>
      `).join("") : `<p class="muted">${ht("main.alerts.none")}</p>`}
    </div>
  `;
}

export function updateRuntimeChrome(current: AppState) {
  const button = document.querySelector<HTMLButtonElement>(".topbar-runtime");
  if (button) {
    button.classList.toggle("text-warn", !runtimeUsable(current.runtime));
    button.title = current.runtime.message;
    button.innerHTML = topbarRuntimeLabel(current.runtime);
  }
  const alerts = document.querySelector(".notification-menu");
  if (alerts) alerts.innerHTML = renderAlerts(current.notifications);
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

export function wireShellNav(scope: ParentNode = document) {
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
  currency?.addEventListener("change", async () => {
    try {
      await SaveSettings({displayCurrency: currency.value});
    } catch (error) {
      // Not saved: the box shows the currency in use again.
      currency.value = shown;
      showErrorToast({scope: "settings", error: String(error)});
      return;
    }
    await loadAppState();
    render();
  });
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
