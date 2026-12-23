// The credential inputs one service's wizard card renders, extracted from main.ts
// so it can be TESTED.
//
// A service's form is its container contract (catalog docker.env) PLUS whatever its
// earnings collector needs on top, and the two are frequently different credentials:
// Repocket's container authenticates with an API key from the dashboard while its
// collector signs in with the account password, and a cookie-driven collector
// (EarnApp, Salad, PacketStream) needs a browser cookie the container never sees.
//
// The collector half now arrives from the backend (AppState.collectorFields, built
// from internal/collectors) rather than a table kept in the frontend. That table went
// stale in exactly the way this file exists to stop: the web catalog renamed
// Repocket's env keys to RP_EMAIL/RP_API_KEY, no frontend entry was added, and the
// form stopped asking for the only credentials its collector can use.
//
// Pure: takes the service and the backend's map, returns the fields to render.

import type { CollectorField, Service } from "../wails";
import { t } from "./i18n.js"; // .js so the emitted ESM resolves in Node
import { catalogText, mentionsAddress, type TextOwner } from "./catalog_text.js";
import { hasReferralLink } from "./domain.js";

/**
 * earnings marks a field only the earnings collector reads. The deploy never
 * needs it, so the card never marks it * and Deploy never waits for it.
 */
export type ServiceField = CollectorField & { default?: string; earnings?: boolean };

/** Whether Deploy needs this field filled: required by the container, no default. */
export function deployNeeds(field: ServiceField): boolean {
  return Boolean(field.required) && !field.earnings && !field.default;
}

/**
 * The mark after a field's label: * for what the deploy needs, "(for earnings)"
 * for a login only the earnings collector needs. A * the deploy does not wait for
 * would promise a check that never comes.
 */
export function fieldMark(field: ServiceField): string {
  if (deployNeeds(field)) return " *";
  return field.required && field.earnings ? ` ${t("fields.forEarnings")}` : "";
}

/**
 * Catalog text as plain text, never markup (render/catalog_text.ts). `owner` is the
 * service the text belongs to: only then may a link's address show, and only on that
 * provider's own domain and within its referral rule. Every caller escapes the result.
 */
export function stripHtml(value: string, owner?: TextOwner | null): string {
  return catalogText(value, owner);
}

// Up to this many characters a description is a short hint and fits in the
// input's placeholder. A longer one, or one that names an address, is guidance the
// user needs while typing, and a placeholder disappears at the first keystroke.
const SHORT_HINT = 40;

/**
 * Where a field's description goes: `placeholder` for a short hint, `help` for
 * guidance shown as text under the input that stays while the user types. A
 * description that only repeats the key or the label is neither.
 */
export function fieldGuidance(field: Pick<ServiceField, "key" | "label" | "description">): { placeholder: string; help: string } {
  const description = (field.description || "").trim();
  if (!description || description === field.key || description === field.label) return { placeholder: "", help: "" };
  const short = description.length <= SHORT_HINT && !mentionsAddress(description);
  return short ? { placeholder: description, help: "" } : { placeholder: "", help: description };
}

/**
 * serviceFormFields returns the inputs to render for a service, in order: every
 * docker.env variable the container declares, then every collector-only field the
 * backend declares for that slug which docker.env does not already cover. A
 * collector-only field carries earnings: the deploy does not read it.
 *
 * docker.env wins on a shared key because it carries the deploy-time extras (a
 * default value, the container's own label) and saving one value under one key is
 * what both the deploy and the collect path then read.
 */
export function serviceFormFields(
  service: Service,
  collectorFields: Record<string, CollectorField[]> | null | undefined,
): ServiceField[] {
  // A wallet seed lives in a file in the node's own volume (render/wallet.ts): it is
  // never a field, so it is never typed, saved or sent back.
  const collector = (collectorFields || {})[service.slug] || [];
  const extraSecrets = new Set([
    ...collector.filter((item) => item.secret).map((item) => item.key),
    ...(service.native?.env || []).filter((item) => item.secret).map((item) => item.key),
  ]);
  const env = (service.docker?.env || []).filter((item) => !item.seedFile).map((item) => ({
    key: item.key,
    label: item.label || item.key,
    // Field help shows in every state, so a referral provider's shows no address:
    // its signup is drawn by the signup section, and only while not in use.
    description: stripHtml(item.description || item.key, hasReferralLink(service) ? null : service),
    secret: item.secret || extraSecrets.has(item.key),
    required: item.required,
    default: item.default,
    pattern: item.pattern,
  }));
  const envKeys = new Set(env.map((item) => item.key));
  return [...env, ...collector.filter((item) => !envKeys.has(item.key)).map((item) => ({
    ...item, secret: extraSecrets.has(item.key), earnings: true,
  }))];
}
