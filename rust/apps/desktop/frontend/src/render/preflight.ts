// The pre-deploy reality check, shown in the wizard right above the Deploy button.
//
// It answers one question: what, on THIS machine, will stop this service earning?
// The backend assesses the service (internal/preflight). The app's latest
// Docker reading says whether a local deploy can run. Three rules hold it together, with checks in
// scripts/preflight_render_check.mjs:
//
//   1. It never blocks. Even "this will earn nothing here" renders as a panel the
//      user reads and then deploys anyway if they want to. Nothing here disables
//      the Deploy button, and nothing here is a modal. The one exception is not a
//      verdict: a Docker app without a ready runtime says so and offers Set up
//      Docker, because the deploy itself is refused.
//   2. What was NOT checked is always shown. A clean result that hides the list
//      reads as a guarantee about things nobody looked at.
//   3. The service findings appear only after the backend answers.
//
// Pure: takes a report (or null) and returns an HTML string.

import { citationLink } from "./citation.js";
import type { PreflightReport, RuntimeStatus, Service } from "../wails";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { disclosureFacts, hasReferralLink, registrableDomain, UNKNOWN } from "./details.js";
import { ht, t } from "./i18n.js";
import { scoreText } from "./rating.js";
import { runtimeState, setupDockerButton } from "./runtime_state.js";

/** The four verdicts, in the same vocabulary the Go side and the web app use. */
const TONES: Record<string, { color: string; tint: string }> = {
  will_earn_nothing: { color: "var(--error)", tint: "rgba(248, 113, 113, 0.14)" },
  reduced_earnings: { color: "var(--warning)", tint: "rgba(245, 158, 11, 0.14)" },
  check_these: { color: "var(--warning)", tint: "rgba(245, 158, 11, 0.14)" },
  looks_fine: { color: "var(--success)", tint: "rgba(34, 197, 94, 0.12)" },
};

/** An unrecognised verdict still renders, in neutral colours and with no claim. */
const NEUTRAL = { label: "", color: "var(--warning)", tint: "rgba(245, 158, 11, 0.10)" };

/** A known verdict's badge words. */
function verdictLabel(verdict: string): string {
  switch (verdict) {
    case "will_earn_nothing":
      return t("preflight.verdict.willEarnNothing");
    case "reduced_earnings":
      return t("preflight.verdict.reducedEarnings");
    case "check_these":
      return t("preflight.verdict.checkThese");
    case "looks_fine":
      return t("preflight.verdict.looksFine");
    default:
      return "";
  }
}

function tone(verdict: string) {
  const known = TONES[verdict];
  return known ? { ...known, label: verdictLabel(verdict) } : NEUTRAL;
}

/** Why a local Docker deploy cannot proceed, or "" if Docker is ready or unneeded. */
export function localDockerGap(service: Service | undefined, runtime: RuntimeStatus): string {
  if (runtime.available || !service?.docker?.image?.trim()) return "";
  if (!service.custom && runtime.nativeServices?.includes(service.name)) return "";
  switch (runtimeState(runtime).kind) {
    case "unknown":
      return t("preflight.gap.unknown");
    case "not-installed":
      return t("preflight.gap.notInstalled", { service: service.name });
    default:
      return t("preflight.gap.notReady", { service: service.name });
  }
}

/**
 * A miner's own fee, shown before deploy wherever the miner will run. The fee is a
 * fact about the miner, not about this computer, so it does not wait for the
 * backend and does not disappear when the deploy goes to a fleet worker.
 *
 * A fee the catalog does not state renders as "not stated", never as 0%.
 * requirements.hosting_note is never shown: Desktop cannot see the connection type.
 */
export function minerFee(service: Service | undefined): string {
  const mining = service?.mining;
  if (!mining) return "";
  const fee = typeof mining.devFeePercent === "number" && Number.isFinite(mining.devFeePercent) ? mining.devFeePercent : null;
  const headline = fee === null
    ? ht("preflight.fee.notStated")
    : ht("preflight.fee.stated", { fee: String(fee) });
  const pool = mining.poolFeeNote?.trim() ? `<p class="preflight-summary">${escapeHtml(mining.poolFeeNote.trim())}</p>` : "";
  // Only an external payout reaches the user's wallet. An internal one (Kryptex)
  // stays in the pool's account until the user asks for it.
  const payout = service?.payout?.model === "internal"
    ? ht("preflight.payout.internal")
    : ht("preflight.payout.external");
  // A provider with a referral link gets that one link only: a fee source on its
  // own site would be a second, plain way to its sign-up, so it is left out.
  const ownSite = Boolean(service && hasReferralLink(service))
    && [service?.referral?.signupUrl, service?.website].some((url) => registrableDomain(url) && registrableDomain(url) === registrableDomain(mining.devFeeSource));
  const source = !ownSite && mining.devFeeSource?.startsWith("https://")
    ? `<div>${citationLink(mining.devFeeSource, ht("preflight.fee.source"), "fee")}</div>`
    : "";
  return `
    <section class="preflight" data-miner-fee style="border-inline-start: 3px solid var(--border-strong); background: var(--accent-soft);">
      <strong>${headline}</strong>
      ${pool}
      <p class="muted preflight-unchecked">${payout}</p>
      ${source}
    </section>
  `;
}

/**
 * Render the pre-deploy check for a service on this computer.
 *
 * `report` is null while the check is still running, or when it failed — both
 * render nothing rather than an empty panel that implies an answer.
 */
export function renderPreflight(report: PreflightReport | null | undefined, workerId: number | null = null, dockerGap = "", service?: Service): string {
  let summary = dockerGap || report?.summary;
  if (workerId !== null || !summary) return "";
  // The local checks do not assess the provider, the line or image availability.
  // Risk is catalog prose, so never infer safety from its wording or a missing field.
  let level = dockerGap ? "will_earn_nothing" : report?.verdict ?? "";
  if (level === "looks_fine" && !report?.blocking) {
    summary = t("preflight.localClear");
    if (service?.custom) {
      level = "check_these";
      summary = t("preflight.uncheckedImage");
    } else if (service) {
      const rating = service.ratingResult;
      const missing = disclosureFacts(service).some((fact) => fact.value === UNKNOWN);
      if (!rating?.rated || rating.grade === "D" || rating.grade === "F" || rating.thinEvidence || missing) {
        level = "check_these";
        // The letter and the score in the form every screen prints (scoreText), never
        // Go's English summary ("C, 13 of 20"), which no language setting changes.
        const grade = rating?.rated ? [rating.grade, scoreText(rating)].filter(Boolean).join(" · ") : t("rating.notRated");
        summary = `${t("rating.title")} · ${grade}. ${t("preflight.review")}`;
        if (missing) summary += " " + t("preflight.missingDisclosure");
      }
    }
  }
  const verdict = tone(level);
  const findings = report?.findings || [];
  const notChecked = report?.notChecked || [];

  const badge = verdict.label
    ? `<span class="badge" style="text-transform: none; color: ${verdict.color}; background: ${verdict.tint}; border-color: ${verdict.color};">${escapeHtml(verdict.label)}</span>`
    : "";

  const list = findings.length
    ? `<ul class="preflight-findings">
        ${findings
          .map((finding) => {
            const row = tone(finding.verdict);
            return `<li style="border-inline-start: 3px solid ${row.color};">${escapeHtml(finding.message)}</li>`;
          })
          .join("")}
      </ul>`
    : "";

  // Always rendered when the backend named anything: the honest half of a clean
  // result is the list of things nobody looked at.
  const unchecked = notChecked.length
    ? `<p class="muted preflight-unchecked">${ht("preflight.notChecked", { items: notChecked.join("; ") })}</p>`
    : "";

  return `
    <section class="preflight" style="border-inline-start: 3px solid ${verdict.color}; background: ${verdict.tint};">
      <div class="preflight-head">
        <strong>${ht("preflight.title")}</strong>
        ${badge}
      </div>
      <p class="preflight-summary">${escapeHtml(summary)}</p>
      ${dockerGap || report?.blocking ? `<p class="preflight-blocked" data-preflight-blocked>${ht("preflight.refused")} ${setupDockerButton()}</p>` : ""}
      ${list}
      ${unchecked}
    </section>
  `;
}
