// First run's sign-up step: the providers a new user can create accounts with
// before deploying, as the web app's onboarding step 3 lists them
// (GeiserX/CashPilot app/routers/auth.py onboarding_signup_providers and
// app/templates/onboarding.html).
//
// The order is the catalog's own order, the one the catalog page lists: the Go
// catalog sorts it once (internal/catalog catalogLess) and this step keeps it.
//
// Every row has one link. Its Sign up button opens the catalog's signup_url
// character for character, so a referral link keeps its code (the same rule as
// details.ts signupButton). A provider with a referral link gets only that link;
// a provider without one gets its website. The line under the list says that
// Sign up links may carry a referral code.
//
// Pure: takes catalog data, returns HTML. main.ts wires the buttons.

import type { Service } from "../wails";
import { codeEntryCopy } from "./details.js"; // .js so the emitted ESM resolves in Node
import { signupLink, type UseSnapshot, useStateOf } from "./domain.js";
import { kindLabel } from "./catalog.js";
import { escapeHtml } from "./format.js";
import { gradeBadge, gradeLegend, scoreText } from "./rating.js";
import { ht, t } from "./i18n.js";

export interface SignupProvider {
  service: Service;
  /** The link the Sign up button opens: the catalog's signup_url, else the website. */
  signupUrl: string;
  /** True when the link carries a referral code (code and signup_url both set). */
  hasReferral: boolean;
  /** The new user's bonus, shown only with a referral link. */
  refereeBonus: string;
  rated: boolean;
  grade: string;
}

/**
 * The providers the sign-up step lists, in catalog order. Active or beta, allowed in a
 * container, with an account to create and a link to open. A service the user
 * added from an image is not a provider anyone reviewed, so it is left out.
 */
export function signupProviders(services: Service[] | null | undefined, inUse?: UseSnapshot | string[] | null): SignupProvider[] {
  const out: SignupProvider[] = [];
  for (const service of services || []) {
    if (service.custom) continue;
    if (service.status !== "active" && service.status !== "beta") continue;
    if (service.requirements?.containerProhibited === true) continue;
    const ref = service.referral;
    if (ref?.account === false) continue;
    // In use, a referral provider offers no signup (signupLink).
    const signupUrl = signupLink(service, useStateOf(inUse, service.slug));
    if (!signupUrl) continue;
    const hasReferral = Boolean(ref?.code && ref?.signupUrl);
    const r = service.ratingResult;
    const rated = Boolean(r?.rated);
    out.push({
      service,
      signupUrl,
      hasReferral,
      refereeBonus: hasReferral ? (ref?.bonus?.referee || "").trim() : "",
      rated,
      grade: rated ? r?.grade || "" : "",
    });
  }
  return out;
}

function providerRow(p: SignupProvider): string {
  const s = p.service;
  const rating = s.ratingResult;
  const grade = p.grade ? gradeBadge(rating) : "";
  const con = rating?.topCons?.[0];
  // The score in the one form every screen uses (scoreText), never Go's English
  // summary, which repeats the letter and carries its own evidence warning.
  const explanation = grade && rating ? [
    scoreText(rating),
    rating.thinEvidence ? t("rating.thinEvidence", { n: rating.unknownCount }) : "",
    con?.text,
    con?.text && con.checkedOn ? t("rating.checked", { day: con.checkedOn }) : "",
  ].filter(Boolean).join(" · ") : "";
  const kind = kindLabel(s.category) || s.category;
  const bonus = p.refereeBonus ? `<p class="onboarding-provider-bonus">${ht("details.bonus", { bonus: p.refereeBonus })}</p>` : "";
  const entry = (s.referral?.codeEntry || "").trim();
  const code = entry && p.hasReferral
    ? `<p class="referral-code">${ht("details.typeCode", { name: s.name, code: entry })} ${codeEntryCopy(s, ht("details.copy"))}</p>`
    : "";
  return `
    <div class="onboarding-provider-row" role="listitem" data-slug="${escapeHtml(s.slug)}">
      <div class="onboarding-provider-info">
        <div class="onboarding-provider-head">
          <span class="onboarding-provider-name">${escapeHtml(s.name)}</span>
          ${grade}
          ${kind ? `<span class="badge">${escapeHtml(kind)}</span>` : ""}
        </div>
        ${explanation ? `<p class="muted compact-copy">${escapeHtml(explanation)}</p>` : ""}
        ${bonus}
        ${code}
      </div>
      <div class="onboarding-provider-actions">
        <button class="btn btn-secondary btn-sm" data-url="${escapeHtml(p.signupUrl)}">${ht("catalog.signUp")}</button>
      </div>
    </div>`;
}

/**
 * The sign-up step's panel: the list, the referral disclosure when any row has a
 * referral link, then Skip and Continue. Both buttons only move on; nothing is
 * saved and nothing is sent.
 */
export function renderProvidersStep(services: Service[] | null | undefined, inUse?: UseSnapshot | string[] | null): string {
  const providers = signupProviders(services, inUse);
  const list = providers.length
    ? `${gradeLegend(providers.map((p) => p.service))}<div class="onboarding-providers" role="list">${providers.map(providerRow).join("")}</div>`
    : "";
  const disclosure = providers.some((p) => p.hasReferral)
    ? `<p class="muted compact-copy onboarding-providers-note">${ht("firstrun.providers.disclosure")}</p>`
    : "";
  return `
    <h1 class="gate-title">${ht("firstrun.providers.title")}</h1>
    <p class="gate-lede">${ht("firstrun.providers.lede")}</p>
    ${list}
    ${disclosure}
    <div class="gate-actions">
      <button type="button" class="btn btn-primary btn-lg" id="providers-continue">${ht("mode.continue")}</button>
      <button type="button" class="btn btn-ghost btn-lg" id="providers-skip">${ht("firstrun.providers.skip")}</button>
    </div>
  `;
}
