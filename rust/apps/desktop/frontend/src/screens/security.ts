import { NotReady, SecureVMInstall, SecureVMOpenScreen, SecureVMPickISO, SecureVMPlace, SecureVMRemoveHostCopies, SecureVMSetMedia, SecureVMStart, SecureVMStatus, SecureVMStop, SecureVMUndo, SecureVMUndoPlan, SecureVMVerify } from "../bridge/app";
import { maybeResetScroll, pageFoot, pageHead, root, topbar, wireShellNav } from "../app/shell";
import { activeView } from "../app/store";
import { showErrorToast } from "../app/toast";
import { escapeHtml } from "../render/format";
import { t } from "../render/i18n";
import { canEditSecureVMMedia, hasSecureVMMedia, renderSecureVM, secureVMInstallReady, unreadSecureVM, type SecureVMMedia } from "../render/securevm";
import type { AppState, SecureVMRemoveResult, SecureVMStatus as SecureVMReading, SecureVMUndoPlan as SecureVMPlan } from "../wails";

// The Security page: the Secure VM, its fence proof and where each earner
// runs (render/securevm.ts). It reads the status every few seconds while open,
// because Install and Verify run for minutes and the guard changes it alone.
let secureVM: SecureVMReading | null = null;

let secureVMAskUndo = false;

let secureVMRemoval: SecureVMRemoveResult | null = null;

// Linux: what Undo will delete and keep, read when its question opens, and
// why that read failed ("" while it runs).
let secureVMUndoPlan: SecureVMPlan | null = null;
let secureVMUndoPlanError = "";

// secureVMUndoGen numbers each Undo question; a plan read for an earlier
// question, closed or replaced since, never fills the open one.
let secureVMUndoGen = 0;

// secureVMPlacesInFlight counts the placements sent and not settled. One
// that settles while the Undo question is open reads its plan again, so
// the question never lists the earners from before that placement.
let secureVMPlacesInFlight = 0;

let secureVMTimer: number | undefined;

// The Windows ISO, edition and key of a first install on Windows. They live
// here because the page redraws every few seconds; the key leaves this page
// only in SecureVMSetMedia, right before Install.
const secureVMMedia: SecureVMMedia = { iso: "", edition: "pro", key: "" };

export function renderSecurityView(current: AppState) {
  root.innerHTML = `
    <div class="app-layout">
      <div class="main-content">
        ${topbar("security", current)}
        <main class="page-content">
          ${pageHead(t("main.security.title"))}
          <div id="securevm-slot">${renderSecureVM(secureVM, { askUndo: secureVMAskUndo, undoPlan: secureVMUndoPlan, undoPlanError: secureVMUndoPlanError, removal: secureVMRemoval, media: secureVMMedia })}</div>
        </main>
        ${pageFoot()}
      </div>
    </div>
  `;
  wireShellNav();
  maybeResetScroll();
  wireSecureVM();
  void refreshSecureVM();
  if (secureVMTimer === undefined) {
    secureVMTimer = window.setInterval(() => {
      if (activeView !== "security" || !document.querySelector("#securevm-slot")) {
        window.clearInterval(secureVMTimer);
        secureVMTimer = undefined;
        return;
      }
      // A read can take longer than the tick; another one then would only
      // queue up behind it.
      if (secureVMPolling) return;
      secureVMPolling = true;
      void refreshSecureVM().finally(() => { secureVMPolling = false; });
    }, 3000);
  }
}

// secureVMSeq numbers each read, so a slow read that ends after a newer one
// cannot draw the older status over it.
let secureVMSeq = 0;

let secureVMPolling = false;

async function refreshSecureVM() {
  const seq = ++secureVMSeq;
  let status: SecureVMReading;
  try {
    status = await SecureVMStatus();
  } catch (error) {
    if (seq !== secureVMSeq) return;
    const place = document.querySelector<HTMLDivElement>("#securevm-slot");
    if (error instanceof NotReady && place) {
      // The page says it once, and nothing asks again until the page is opened again.
      place.innerHTML = `<p class="tip" role="status" data-not-ready>${escapeHtml(error.message)}</p>`;
      window.clearInterval(secureVMTimer);
      secureVMTimer = undefined;
      return;
    }
    showErrorToast({scope: "securevm", error: String(error)});
    // The last reading is stale now: show it as unread until a read works.
    if (!secureVM) return;
    status = unreadSecureVM(secureVM);
  }
  if (seq !== secureVMSeq) return;
  secureVM = status;
  const slot = document.querySelector<HTMLDivElement>("#securevm-slot");
  if (!slot || activeView !== "security") return;
  const focus = secureVMFocusSelector(slot);
  const active = document.activeElement;
  const selection = focus && active instanceof HTMLInputElement && active.selectionStart !== null && active.selectionEnd !== null
    ? { start: active.selectionStart, end: active.selectionEnd, direction: active.selectionDirection ?? undefined }
    : undefined;
  slot.innerHTML = renderSecureVM(secureVM, { askUndo: secureVMAskUndo, undoPlan: secureVMUndoPlan, undoPlanError: secureVMUndoPlanError, removal: secureVMRemoval, media: secureVMMedia });
  wireSecureVM();
  if (focus) {
    const el = slot.querySelector<HTMLElement>(focus);
    el?.focus();
    if (el instanceof HTMLInputElement && selection) {
      el.setSelectionRange(selection.start, selection.end, selection.direction);
    }
  }
}

// secureVMFocusSelector names the focused control by its data attributes, so
// the redraw every few seconds puts the keyboard focus back on the same one.
// Only data-securevm-* and data-slug count, so every focusable control in the
// slot carries one: the Copy buttons have data-securevm-copy and the Get
// ISO link data-securevm-link for this.
function secureVMFocusSelector(slot: HTMLElement): string {
  const el = document.activeElement;
  if (!(el instanceof HTMLElement) || !slot.contains(el)) return "";
  const parts = Array.from(el.attributes)
    .filter((a) => a.name.startsWith("data-securevm") || a.name === "data-slug")
    .map((a) => `[${a.name}="${CSS.escape(a.value)}"]`);
  return parts.length ? el.tagName.toLowerCase() + parts.join("") : "";
}

// runSecureVM starts an action and redraws at once, so the page shows it busy;
// the action's own result redraws again when it ends.
function runSecureVM(action: () => Promise<unknown>) {
  const done = action().catch((error) => showErrorToast({scope: "securevm", error: String(error)}));
  window.setTimeout(() => void refreshSecureVM(), 300);
  void done.then(() => refreshSecureVM());
}

// readSecureVMUndoPlan reads what Undo will delete and keep for the open
// question. Until it answers, the plan is empty and Yes is off; an answer
// for a question closed or read again since is dropped.
function readSecureVMUndoPlan() {
  const gen = ++secureVMUndoGen;
  secureVMUndoPlan = null;
  secureVMUndoPlanError = "";
  void refreshSecureVM();
  void SecureVMUndoPlan().then((plan) => {
    if (gen !== secureVMUndoGen || !secureVMAskUndo) return;
    secureVMUndoPlan = plan;
    void refreshSecureVM();
  }).catch((error) => {
    if (gen !== secureVMUndoGen || !secureVMAskUndo) return;
    secureVMUndoPlanError = String(error);
    showErrorToast({scope: "securevm", error: String(error)});
    void refreshSecureVM();
  });
}

function wireSecureVM() {
  const slot = document.querySelector<HTMLDivElement>("#securevm-slot");
  if (!slot) return;
  slot.querySelectorAll<HTMLButtonElement>("[data-securevm-action]").forEach((button) => {
    button.addEventListener("click", () => {
      switch (button.dataset.securevmAction) {
        case "install":
          secureVMRemoval = null;
          runSecureVM(async () => {
            if (secureVM && canEditSecureVMMedia(secureVM) && hasSecureVMMedia(secureVMMedia)) {
              await SecureVMSetMedia(secureVMMedia.iso, secureVMMedia.edition, secureVMMedia.key);
            }
            await SecureVMInstall();
            secureVMMedia.key = "";
          });
          break;
        case "pick-iso":
          void SecureVMPickISO().then((iso) => {
            if (iso) secureVMMedia.iso = iso;
            void refreshSecureVM();
          }).catch((error) => showErrorToast({scope: "securevm", error: String(error)}));
          break;
        case "remove-host-copies": runSecureVM(SecureVMRemoveHostCopies); break;
        case "verify": runSecureVM(SecureVMVerify); break;
        case "start": runSecureVM(SecureVMStart); break;
        case "stop": runSecureVM(SecureVMStop); break;
        case "screen": runSecureVM(() => SecureVMOpenScreen("")); break;
        case "undo-ask":
          secureVMAskUndo = true;
          // While a placement is in flight, the plan stays unread and Yes
          // off: the placement reads it once it settles.
          if (secureVM?.platform === "linux" && secureVMPlacesInFlight === 0) {
            readSecureVMUndoPlan();
          } else {
            secureVMUndoGen++;
            secureVMUndoPlan = null;
            secureVMUndoPlanError = "";
            void refreshSecureVM();
          }
          break;
        case "undo-cancel":
          secureVMUndoGen++;
          secureVMAskUndo = false;
          secureVMUndoPlan = null;
          secureVMUndoPlanError = "";
          void refreshSecureVM();
          break;
        case "undo":
          secureVMUndoGen++;
          secureVMAskUndo = false;
          secureVMUndoPlan = null;
          secureVMUndoPlanError = "";
          runSecureVM(async () => {
            secureVMRemoval = await SecureVMUndo().catch((error) => {
              showErrorToast({scope: "securevm", error: String(error)});
              return null;
            });
          });
          break;
      }
    });
  });
  slot.querySelector<HTMLSelectElement>("[data-securevm-edition]")?.addEventListener("change", (ev) => {
    secureVMMedia.edition = (ev.target as HTMLSelectElement).value === "home" ? "home" : "pro";
  });
  slot.querySelector<HTMLInputElement>("[data-securevm-key]")?.addEventListener("input", (ev) => {
    secureVMMedia.key = (ev.target as HTMLInputElement).value;
    const install = slot.querySelector<HTMLButtonElement>('[data-securevm-action="install"]');
    if (install && secureVM && !secureVM.busy) install.disabled = !secureVMInstallReady(secureVM, secureVMMedia);
  });
  slot.querySelectorAll<HTMLButtonElement>("[data-securevm-place]").forEach((button) => {
    button.addEventListener("click", () => {
      // The open Undo question lists the VM's earners: no placement changes
      // them meanwhile, even from a button drawn before it opened.
      if (secureVMAskUndo) return;
      const where = button.dataset.securevmPlace === "vm" ? "vm" : "host";
      secureVMPlacesInFlight++;
      runSecureVM(() => SecureVMPlace(button.dataset.slug || "", where).finally(() => {
        secureVMPlacesInFlight--;
        // The Undo question opened while placements ran: its plan may miss
        // an earner just placed, so it is read once the last one settles.
        if (secureVMPlacesInFlight === 0 && secureVMAskUndo && secureVM?.platform === "linux") readSecureVMUndoPlan();
      }));
    });
  });
  slot.querySelectorAll<HTMLButtonElement>("[data-securevm-signin]").forEach((button) => {
    button.addEventListener("click", () => runSecureVM(() => SecureVMOpenScreen(button.dataset.securevmSignin || "")));
  });
}
