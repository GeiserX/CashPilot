// The Join my CashPilot form, on the first-run screen and in Settings.
import { JoinCashPilot } from "../bridge/app";
import { t } from "../render/i18n";
import { renderJoinOutcome } from "../render/mode";
import type { JoinResult } from "../wails";
import { loadAppState, publishState } from "./hooks";
import { send } from "./shell";
import { state } from "./store";
import { showErrorToast } from "./toast";

// The join form, on the first run and in Settings: one live heartbeat, then the
// outcome under the form. A failure keeps what the user pasted; a success clears
// the fields, which hold the key, and offers Continue.
export function wireJoinForm(scope: ParentNode, onBack: () => void, onContinue: () => void | Promise<void>) {
  const form = scope.querySelector<HTMLFormElement>("#join-form");
  if (!form) return;
  scope.querySelector<HTMLButtonElement>("#join-back")?.addEventListener("click", onBack);
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const field = (name: string) => form.querySelector<HTMLInputElement | HTMLTextAreaElement>(`[name=${name}]`)!.value;
    const sent = {block: field("block"), url: field("url"), key: field("key")};
    const before = state?.pairing?.revision;
    void send("#join-form", () => JoinCashPilot(sent), (result) => {
      // The page can have been left and opened again meanwhile: the outcome goes there.
      const shown = document.querySelector<HTMLFormElement>("#join-form") ?? form;
      const out = shown.querySelector<HTMLElement>("#join-result")!;
      out.innerHTML = renderJoinOutcome(result, state);
      if (result.ok) joined(shown, out, result);
    }, joinFailed, {readAgain: loadAppState, stored: () => {
      // This join went through, so this form is done. A pairing from before it is no answer to it.
      if (state?.pairing && state.pairing.revision !== before) void Promise.resolve(onContinue()).catch(joinFailed);
    }, say: t("main.join.connecting")});
  });
  const joined = (shown: HTMLFormElement, out: HTMLElement, result: JoinResult) => {
    for (const name of ["block", "key"]) shown.querySelector<HTMLInputElement | HTMLTextAreaElement>(`[name=${name}]`)!.value = "";
    // Joined now: every screen must read the joined state (no local Collect, the
    // server's pairing), whatever the owner opens next, not only after Continue.
    // The server reads every balance from now on, so that part is published at
    // once: the full read below can be slow, or fail, and until it lands a screen
    // opened from the old state offered Collect. A read that was already out when
    // the join went through carries the old state, so publishState drops it.
    // The join's own heartbeat was accepted just now, so the pairing says so.
    // The screen shown follows; the join form's own view is not redrawn, so the
    // outcome and its Continue stay on screen.
    if (state) {
      const now = new Date().toISOString();
      // The server owns the reminders now, as the backend's joined view says.
      const reminders = { joined: true, serverUrl: result.serverUrl, unknown: false, items: [], muted: [] };
      publishState({ ...state, balanceReaders: [], reminders, pairing: { serverUrl: result.serverUrl, lastHeartbeat: now, lastAttempt: now, lastError: "", errorCode: "" } });
    }
    loadAppState().catch(joinFailed);
    shown.querySelector("#join-connect")?.closest(".gate-actions")?.remove();
    out.querySelector<HTMLButtonElement>("#join-continue")?.addEventListener("click", () => void Promise.resolve(onContinue()).catch(joinFailed));
  };
}

const joinFailed = (error: unknown) => showErrorToast({scope: "mode", error: String(error)});
