// Test login (app_credential_check.go): a button under the credential fields of a
// service whose login can be checked cheaply, and the sentence that says what the
// provider answered. The sentence never repeats a value from the form: the
// backend answers with an outcome code only.
import { escapeHtml } from "./format.js";
import { ht } from "./i18n.js";
import type { CredentialCheckResult } from "../wails";

/** The button and its empty result line, or "" when slug has no safe check. */
export function credentialCheckControl(slug: string, name: string, checkable: string[] | null | undefined): string {
  if (!checkable?.includes(slug)) return "";
  return `
    <div class="credential-check-row">
      <button type="button" class="secondary" data-credential-check="${escapeHtml(slug)}" data-service-name="${escapeHtml(name)}">${ht("wizard.credentialCheck.button")}</button>
      <p class="credential-check muted" data-credential-check-result="${escapeHtml(slug)}" role="status" aria-live="polite"></p>
    </div>
  `;
}

/** The sentence for a result, or for "pending" while the provider is asked. */
export function renderCredentialCheck(result: CredentialCheckResult | "pending", name: string): string {
  if (result === "pending") return ht("wizard.credentialCheck.checking", {name});
  switch (result.outcome) {
    case "ok": return ht("wizard.credentialCheck.ok", {name});
    case "rejected": return ht("wizard.credentialCheck.rejected", {name});
    case "missing": return ht("wizard.credentialCheck.missing");
    case "unreachable": return ht("wizard.credentialCheck.unreachable", {name});
    case "providerBusy": return ht("wizard.credentialCheck.providerBusy", {name});
    case "providerDown": return ht("wizard.credentialCheck.providerDown", {name});
    case "cooldown": return ht("wizard.credentialCheck.cooldown", {name, seconds: Math.max(1, result.retryAfter || 20)});
    case "unsupported": return ht("wizard.credentialCheck.unsupported");
    default: return ht("wizard.credentialCheck.unexpected", {name});
  }
}

/** ok reads as success, a refusal as a warning, the rest as neutral. */
export function credentialCheckTone(result: CredentialCheckResult | "pending"): "ok" | "warn" | "" {
  if (result === "pending") return "";
  if (result.outcome === "ok") return "ok";
  if (result.outcome === "rejected" || result.outcome === "missing") return "warn";
  return "";
}

/**
 * Counts edits per card, so an answer for values the user has since changed is
 * dropped. start() returns a function that says whether the card is still as
 * it was when the check began.
 */
export function credentialEdits() {
  const generations = new Map<string, number>();
  return {
    edited(slug: string) { generations.set(slug, (generations.get(slug) || 0) + 1); },
    start(slug: string): () => boolean {
      const at = generations.get(slug) || 0;
      return () => (generations.get(slug) || 0) === at;
    },
  };
}
