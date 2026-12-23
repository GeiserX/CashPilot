// Which provider an address belongs to, and whether a provider has a referral link.
// Moved out of details.ts so fields.ts and catalog_text.ts can use them without an
// import cycle; details.ts re-exports them.
//
// Pure: no DOM, no globals.

import type { Service } from "../wails";

/**
 * True when the provider has a referral link: a code and the signup URL that carries
 * it. Such a provider gets that one link and no other link to its site anywhere the
 * link is offered, because a plain link beside it lets a new user sign up without
 * the code.
 */
export function hasReferralLink(service: Pick<Service, "referral">): boolean {
  return Boolean((service.referral?.code || "").trim() && (service.referral?.signupUrl || "").trim());
}

/**
 * Which links to a provider a surface may show. A provider with a referral link is
 * in one of three states that never mix, decided by the backend from one read per
 * AppState (Go App.eligibility; AppState.inUse, inUseUnknown, inUseAllUnknown):
 *   false (not in use): its referral signup link only (signupLink);
 *   true (in use):      its account links only (accountLink: cashout.dashboardUrl,
 *                       dailyReward.url, deviceLink.url, supportUrl, a reminder's
 *                       page), and no signup;
 *   null (unknown, an input could not be read): no provider link at all.
 * A provider without a referral link shows both. scripts/referral_links_check.mjs
 * renders every surface in every state and checks the links and the visible text.
 */
export type InUse = boolean | null;

/** The backend's in-use read as AppState carries it, or a plain list of the slugs in use. */
export interface UseSnapshot {
  inUse?: string[] | null;
  inUseUnknown?: string[] | null;
  inUseAllUnknown?: boolean | null;
}

/** One slug's state in a snapshot: true, false, or null when it is unknown or there is no read. */
export function useStateOf(snapshot: UseSnapshot | string[] | null | undefined, slug: string): InUse {
  if (!snapshot) return null;
  const snap: UseSnapshot = Array.isArray(snapshot) ? { inUse: snapshot } : snapshot;
  // A snapshot with no list (an AppState without the field, or null) is no read.
  if (!Array.isArray(snap.inUse)) return null;
  if (snap.inUse.includes(slug)) return true;
  if (snap.inUseAllUnknown || (snap.inUseUnknown || []).includes(slug)) return null;
  return false;
}

export function signupLink(service: Pick<Service, "referral" | "website">, inUse: InUse): string {
  if (hasReferralLink(service)) return inUse === false ? service.referral.signupUrl.trim() : "";
  return (service.referral?.signupUrl || "").trim() || (service.website || "").trim();
}

/** An account link, or "" for a referral provider not surely in use (see signupLink). */
export function accountLink(service: Pick<Service, "referral"> | null | undefined, url: string | undefined | null, inUse: InUse): string {
  const link = String(url || "").trim();
  return service && hasReferralLink(service) && inUse !== true ? "" : link;
}

/** The lower-case host of an https link, or "" when it is not https, has no host, or is an IP address. */
export function httpsHost(raw: string | undefined | null): string {
  const link = String(raw || "");
  if (!link.startsWith("https://")) return "";
  let host: string;
  try {
    host = new URL(link).hostname.toLowerCase().replace(/\.+$/, "");
  } catch {
    return "";
  }
  // The URL parser writes every IPv4 form as dotted digits and IPv6 in brackets.
  if (!host || host.startsWith("[") || /^[0-9.]+$/.test(host)) return "";
  return host;
}

/**
 * The last two labels of an https link's host, or "" when it is not https, has no
 * such host, is an IP address, or sits under a registry suffix such as co.uk,
 * whose last two labels every other site there shares. Go's
 * internal/catalog.RegistrableDomain also reads the public-suffix list; the
 * claim button checks Go's answer through dailyReward.site.
 */
export function registrableDomain(raw: string | undefined | null): string {
  const labels = httpsHost(raw).split(".").filter(Boolean);
  if (labels.length < 2) return "";
  const [second, last] = labels.slice(-2);
  if (last.length === 2 && REGISTRY_SECOND_LEVELS.has(second)) return "";
  return `${second}.${last}`;
}

const REGISTRY_SECOND_LEVELS = new Set(["ac", "co", "com", "edu", "gob", "go", "gov", "ne", "net", "nom", "or", "org"]);
