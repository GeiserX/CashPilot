// Toasts: short messages in the bottom corner that go away by themselves.
import { escapeHtml } from "../render/format";
import { t } from "../render/i18n";

// showToast renders a non-intrusive, auto-dismissing toast into the bottom-right stack.
// Backend app:error / app:notice events arrive outside a normal state render, so they
// cannot flow through the notification bell (which is rebuilt from GetAppState); this
// is their surface. title + message are escapeHtml'd before the innerHTML sink.
function toastStack(): HTMLElement {
  let stack = document.querySelector<HTMLDivElement>("#toast-stack");
  if (!stack) {
    stack = document.createElement("div");
    stack.id = "toast-stack";
    stack.ariaLive = "polite";
    stack.style.cssText = "position:fixed;bottom:16px;inset-inline-end:16px;z-index:9999;display:grid;gap:8px;width:320px;max-width:calc(100vw - 32px);";
    document.body.appendChild(stack);
  }
  return stack;
}
// There from the start: a screen reader tells only what comes into a live region that it knows.
toastStack();

function showToast(className: string, borderVar: string, title: string, message: string) {
  if (!message) return;
  const toast = document.createElement("div");
  toast.className = className;
  toast.style.cssText = `border-inline-start-color:var(${borderVar});background:var(--bg-secondary);box-shadow:0 18px 60px rgba(0,0,0,0.45);`;
  // pre-line: a message's own line breaks show, so a command stays on its own line.
  toast.innerHTML = `<span>${escapeHtml(title)}</span><small style="white-space:pre-line">${escapeHtml(message)}</small>`;
  toastStack().appendChild(toast);
  setTimeout(() => toast.remove(), 8000);
}

// showErrorToast surfaces a backend app:error (a background or startup failure that
// arrives outside a normal state render). It is also reused by the frontend action
// handlers to report a rejected bound call on views without an output pre.
export function showErrorToast(payload: {scope?: string; error?: string} | string) {
  const scope = typeof payload === "object" && payload ? payload.scope ?? "" : "";
  const message = typeof payload === "object" && payload ? payload.error ?? "" : String(payload);
  showToast("notification-item error", "--error", scope ? t("main.toast.scopedError", {scope: scopeLabel(scope)}) : t("main.toast.error"), message);
}

// showInfoToast surfaces a backend app:notice — an informational advisory (e.g. a
// "restart required" heads-up) styled distinctly from an error so a successful action
// is not reported as a failure.
export function showInfoToast(payload: {scope?: string; message?: string} | string) {
  const scope = typeof payload === "object" && payload ? payload.scope ?? "" : "";
  const message = typeof payload === "object" && payload ? payload.message ?? "" : String(payload);
  showToast("notification-item", "--warning", scope ? t("main.toast.scopedNotice", {scope: scopeLabel(scope)}) : t("main.toast.notice"), message);
}

// A toast's scope as its title says it. The scopes are this file's own and the
// backend's (emitError, emitNotice); one this list does not know is shown as sent.
function scopeLabel(scope: string) {
  switch (scope) {
    case "activity":
      return t("main.scope.activity");
    case "background":
      return t("main.scope.background");
    case "cash-out":
      return t("main.scope.cashOut");
    case "clipboard":
      return t("main.scope.clipboard");
    case "consent":
      return t("main.scope.consent");
    case "credentials":
      return t("main.scope.credentials");
    case "custom service":
      return t("main.scope.customService");
    case "fleet":
      return t("main.scope.fleet");
    case "import":
      return t("main.scope.import");
    case "language":
      return t("main.scope.language");
    case "mode":
      return t("main.scope.mode");
    case "proxies":
      return t("main.scope.proxies");
    case "proxy":
      return t("main.scope.proxy");
    case "proxy test":
      return t("main.scope.proxyTest");
    case "securevm":
      return t("main.scope.securevm");
    case "restore":
      return t("main.scope.restore");
    case "runtime":
      return t("main.scope.runtime");
    case "Server commands":
      return t("main.scope.serverCommands");
    case "settings":
      return t("main.scope.settings");
    case "worker":
      return t("main.scope.worker");
    default:
      return scope;
  }
}
