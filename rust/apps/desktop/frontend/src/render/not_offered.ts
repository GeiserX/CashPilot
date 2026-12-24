// Services that are on this computer and that the catalog does not offer any more
// (AppState.notOffered). They are not in AppState.services, so no page offers to set
// one up, and they have no address and no code. Here are their names, and which of them
// the provider ended.
//
// Pure: takes the state, returns values.

import type { AppState, EarningsRecord } from "../wails";
import { formatBalance } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { t } from "./i18n.js";
import { reminderDate } from "./reminders.js";

type Known = { services?: { slug: string; name: string }[] | null; notOffered?: AppState["notOffered"] };

/** The name of a service, on offer or not; its slug when nobody knows the name. */
export function serviceName(state: Known | null | undefined, slug: string): string {
  const named = (list?: { slug: string; name: string }[] | null) => list?.find((service) => service.slug === slug)?.name;
  return named(state?.services) || named(state?.notOffered) || slug;
}

/** The services whose provider ended them. */
export function discontinuedSlugs(state: Known | null | undefined): Set<string> {
  return new Set((state?.notOffered || []).filter((service) => service.discontinued).map((service) => service.slug));
}

type Reading = Partial<Pick<EarningsRecord, "balance" | "currency" | "error" | "createdAt">> | undefined;

/** The day of the last good reading, or "" when there never was one. */
export function lastKnownDate(record: Reading): string {
  if (!record || record.error) return "";
  return reminderDate((record.createdAt || "").slice(0, 10)) || t("session.unknownDate");
}

/** The last good reading with its day, for a sentence; "" when there never was one. */
export function lastKnownBalance(record: Reading): string {
  const date = lastKnownDate(record);
  return date && `${formatBalance(record?.balance ?? 0, record?.currency || "")}, ${date}`;
}
