// The "Money waiting" panel under Needs attention: what to claim, withdraw or keep
// active before a provider writes off the money (internal/obligations, a port of
// the web app's #814). Each row says which provider, what to do, by when and what
// is lost if not.
//
// Catalog text goes through escapeHtml. A failed check reads "Could not check",
// never an all-clear. The panel hides while there is nothing to do, like the web
// one: an empty panel every day teaches people to skip the one day it matters.
//
// Pure: takes plain state, returns HTML.

import { citationLink } from "./citation.js";
import type { NotificationItem, ReminderItem, RemindersView, Service } from "../wails";
import type { AttentionItem } from "./attention.js";
import { escapeHtml, formatNativeAmount } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { accountLink, type InUse, type UseSnapshot, useStateOf } from "./domain.js";
import { ht, intlLocale, raw, t } from "./i18n.js";

/** A reminder action's tag, or "" for one this file does not know. */
function actionTag(action: string): string {
  switch (action) {
    case "claim":
      return t("reminders.tag.claim");
    case "withdraw":
      return t("reminders.tag.withdraw");
    case "keep-active":
      return t("reminders.tag.keepActive");
    default:
      return "";
  }
}

/** "22 Jan 2027" for a YYYY-MM-DD day, drawn as that day whatever the time zone. */
export function reminderDate(iso: string): string {
  const [y, m, d] = String(iso || "").split("-").map(Number);
  if (!y || !m || !d || m > 12) return iso;
  const month = new Intl.DateTimeFormat(intlLocale(), { month: "short", timeZone: "UTC" }).format(Date.UTC(y, m - 1, 1));
  return t("reminders.date", { day: d, month, year: y });
}

/**
 * "by 22 Jan 2027, 52 days", "… today", "… 3 days ago"; "" with no due date, and
 * on a fixed date's last day: its safe day is behind it, "1 day ago" would read as
 * missed, and reminderCloses says it all.
 */
export function reminderWhen(item: ReminderItem): string {
  if (!item.due || item.stage === "closing") return "";
  const date = reminderDate(item.due);
  const by = item.censored ? t("reminders.byOrEarlier", { date }) : t("reminders.by", { date });
  const n = item.daysLeft;
  if (n == null) return by;
  if (n < 0) return t("reminders.ago", { by, n: -n });
  if (n === 0) return t("reminders.today", { by });
  return t("reminders.left", { by, n });
}

/**
 * Why a fixed date is due the day before it (internal/obligations SafeDay): the
 * provider states no hour. On the date itself it may already be closed. "" for
 * every other reminder.
 */
export function reminderCloses(item: ReminderItem): string {
  if (!item.closes) return "";
  return item.stage === "closing" ? t("reminders.closing") : t("reminders.closes", { date: reminderDate(item.closes) });
}

/** The bell's line for a notification: a fixed-date reminder reads as on Money waiting. */
export function notificationMessage(item: NotificationItem): string {
  const r = item.reminder;
  if (!r) return item.message;
  return [reminderWhen(r), reminderCloses(r)].filter(Boolean).join(" · ");
}

function urgent(item: ReminderItem): boolean {
  return item.stage === "overdue" || item.stage === "closing" || (item.daysLeft != null && item.daysLeft <= 7);
}

function button(action: string, item: { slug: string; rule: string }, label: string, extra = ""): string {
  return `<button class="btn btn-ghost btn-sm" data-reminder-action="${action}" data-slug="${escapeHtml(item.slug)}" data-rule="${escapeHtml(item.rule)}"${extra}>${escapeHtml(label)}</button>`;
}

/**
 * The rules link names the kind of rule and the site, so nobody has to click to
 * learn what it opens: "Claim rules on help.example.com, checked 24 Nov 2026".
 * "" when the source is missing or not a URL.
 */
function rulesLink(item: ReminderItem): string {
  if (!item.source) return "";
  let host = "";
  try {
    host = new URL(item.source).hostname;
  } catch {
    return "";
  }
  if (!host) return "";
  const key = item.action === "claim" ? "reminders.rules.claim"
    : item.action === "withdraw" ? "reminders.rules.withdraw"
    : item.action === "keep-active" ? "reminders.rules.keepActive"
    : "reminders.rules.act";
  const rules = ht(key, { host: raw(`<span class="mw-host">${escapeHtml(host)}</span>`) });
  const text = item.checked
    ? ht("reminders.rulesChecked", { rules: raw(rules), date: raw(`<span class="mw-date">${escapeHtml(reminderDate(item.checked))}</span>`) })
    : rules;
  return citationLink(item.source, `${text}<span aria-hidden="true"> ↗</span>`, "rules");
}

/**
 * Every action sits on one line under the row text: Open, the answer,
 * "Snooze [1 day] [1 week]" and "Mute [This reminder] [All name]". Only a
 * narrow panel moves Snooze and Mute into More, which opens in the flow under
 * the line. The same buttons are drawn twice, once per width; CSS shows one set
 * (.mw-wide / .mw-overflow). Same row as the web app's Money waiting.
 */
function reminderRow(item: ReminderItem, service: Service | null, inUse: InUse): string {
  const cash = item.kind === "cash-out";
  let tag = actionTag(item.action) || t("reminders.tag.act");
  if (cash) tag = t("reminders.tag.cashOut");
  if (item.stage === "overdue") tag = t("reminders.tag.overdue");
  if (item.stage === "closing") tag = t("reminders.tag.closing");
  if (item.stage === "recheck") tag = t("reminders.tag.arrived");
  const level = item.stage === "overdue" || item.stage === "closing" ? "fail" : urgent(item) || item.stage === "recheck" ? "warn" : "ask";

  let what = escapeHtml(item.title);
  if (cash && item.balance != null) {
    const currency = item.currency || "USD";
    what += `: ${escapeHtml(`${formatNativeAmount(Number(item.balance), currency)} ${currency}`)}`;
  }
  const parts = [`<span class="mw-title">${what}</span>`];
  const when = reminderWhen(item);
  if (when) parts.push(`<span class="mw-when">${escapeHtml(when)}</span>`);
  if (item.stage === "recheck") parts.push(`<span class="mw-loss">${ht("reminders.recheck")}</span>`);
  else if (item.stage === "overdue") parts.push(`<span class="mw-loss">${ht("reminders.overdue")}</span>`);
  const closes = reminderCloses(item);
  if (closes) parts.push(`<span class="mw-loss">${escapeHtml(closes)}</span>`);
  parts.push(`<span class="mw-loss">${escapeHtml(item.loss)}</span>`);
  const meta: string[] = [];
  if (item.how) meta.push(`<details class="mw-how"><summary>${ht("reminders.how")}</summary><span class="mw-how-body">${escapeHtml(item.how)}</span></details>`);
  const rules = rulesLink(item);
  if (rules) meta.push(rules);
  if (meta.length) parts.push(`<div class="mw-meta">${meta.join("")}</div>`);

  const aria = (label: string) => (label ? ` aria-label="${escapeHtml(label)}"` : "");
  const snooze = (days: number, label: string, long = "") => button("snooze", item, label, ` data-days="${days}"${aria(long)}`);
  const mute = (rule: string, label: string, long = "") => button("mute", { slug: item.slug, rule }, label, aria(long));
  // Past the deadline is too late, whatever the stage: a recheck keeps its own stage after the due date.
  const pastDue = item.stage === "overdue" || (item.daysLeft != null && item.daysLeft < 0);
  const noSnooze = pastDue ? ht("reminders.tooLate") : ht("reminders.tooClose");

  const bar: string[] = [];
  // The provider's page is an account link: a referral provider's shows only while
  // the current read says it is in use, whatever the reminder list says (accountLink).
  const open = item.url ? accountLink(service, item.url, inUse) : "";
  if (open) bar.push(`<span class="mw-c-open"><button class="btn btn-primary btn-sm" data-url="${escapeHtml(open)}">${ht("reminders.open", { name: item.name })}</button></span>`);
  if (item.canDone) {
    const label = item.stage === "recheck" ? t("reminders.arrivedButton") : cash || item.action === "withdraw" ? t("reminders.requested") : t("reminders.done");
    bar.push(`<span class="mw-c-answer">${button("done", item, label, ` data-occurrence="${escapeHtml(item.occurrence)}"`)}</span>`);
  }
  if (item.canSnooze) {
    bar.push(`<span class="mw-seg mw-wide" role="group"${aria(t("reminders.snooze"))}><span class="mw-seg-label" aria-hidden="true">${ht("reminders.snooze")}</span>${snooze(1, t("reminders.snooze1d"), t("reminders.snooze1dLong"))}${snooze(7, t("reminders.snooze7d"), t("reminders.snooze7dLong"))}</span>`);
  } else {
    bar.push(`<span class="mw-nosnooze mw-wide">${noSnooze}</span>`);
  }
  bar.push(`<span class="mw-seg mw-mute mw-wide" role="group"${aria(t("reminders.mute"))} aria-describedby="money-waiting-scope"><span class="mw-seg-label" aria-hidden="true">${ht("reminders.mute")}</span>${mute(item.rule, t("reminders.muteThis"), t("reminders.muteThisLong"))}${mute("*", t("reminders.muteAllShort", { name: item.name }), t("reminders.muteAll", { name: item.name }))}</span>`);
  const menu = item.canSnooze
    ? `${snooze(1, t("reminders.snoozeDay"))}${snooze(7, t("reminders.snoozeWeek"))}<hr>`
    : `<span class="mw-menu-hint">${noSnooze}</span>`;
  bar.push(`<details class="mw-overflow"><summary class="btn btn-ghost btn-sm"${aria(t("reminders.moreFor", { name: item.name }))}>${ht("reminders.more")}</summary><div class="mw-menu">${menu}${mute(item.rule, t("reminders.muteThisLong"))}${mute("*", t("reminders.muteAll", { name: item.name }))}<span class="mw-menu-hint">${ht("reminders.scope")}</span></div></details>`);
  parts.push(`<div class="mw-bar">${bar.join("")}</div>`);

  return `
    <div class="attn-row attn-${level} mw-row" data-reminder="${escapeHtml(item.slug)}:${escapeHtml(item.rule)}">
      <span class="attn-tag">${escapeHtml(tag)}</span>
      <span class="attn-what">${escapeHtml(item.name)}</span>
      <div class="mw-main">${parts.join("")}</div>
    </div>`;
}

/**
 * The whole panel, or "" when there is nothing to show. services and inUse (the
 * AppState) decide each row's Open button, as on every other surface: a referral
 * provider's page shows only while it is surely in use; no read is unknown.
 */
export function renderReminders(view: RemindersView | null | undefined, services?: Service[] | null, inUse?: UseSnapshot | null): string {
  if (!view) return "";
  if (view.joined) {
    return `
    <section class="attention money-waiting attention-quiet" aria-label="${ht("reminders.title")}">
      <p class="mw-note">${ht("reminders.joined")}</p>
    </section>`;
  }
  const head = (count: string) => `
      <div class="block-head">
        <h2 class="block-title" id="money-waiting-title">${ht("reminders.title")}${count}</h2>
      </div>`;
  if (view.unknown) {
    return `
    <section class="attention money-waiting" aria-labelledby="money-waiting-title">${head("")}
      <div class="attn-list"><div class="attn-row attn-warn"><span class="attn-tag">${ht("reminders.tag.unknown")}</span><span class="attn-what">${ht("reminders.title")}</span><span class="attn-why">${ht("reminders.unknown")}</span><span class="attn-actions"></span></div></div>
    </section>`;
  }
  const items = view.items || [];
  const muted = view.muted || [];
  if (!items.length && !muted.length) return "";
  const foot = muted.length
    ? `<div class="attn-foot mw-foot">${ht("reminders.mutedList")} ${muted
        .map((m) => `${escapeHtml(m.name)}, ${escapeHtml(m.title)} <button class="btn btn-ghost btn-sm" data-reminder-action="unmute" data-slug="${escapeHtml(m.slug)}" data-rule="${escapeHtml(m.rule)}">${ht("reminders.unmute")}</button>`)
        .join(" · ")}</div>`
    : "";
  return `
    <section class="attention money-waiting" aria-labelledby="money-waiting-title">${head(items.length ? ` <span class="count">${items.length}</span>` : "")}
      <p class="mw-intro">${ht("reminders.intro")}</p>
      ${items.length ? `<p class="mw-scope" id="money-waiting-scope">${ht("reminders.scope")}</p>` : ""}
      ${items.length ? `<div class="attn-list">${items.map((item) => reminderRow(item, (services || []).find((s) => s.slug === item.slug) || null, useStateOf(inUse, item.slug))).join("")}</div>` : ""}
      ${foot}
    </section>`;
}

/**
 * Needs attention gets one row while a reminder is overdue or due within 7 days,
 * so "Nothing needs you" is never said the week a deadline falls.
 */
export function reminderAttention(view: RemindersView | null | undefined): AttentionItem[] {
  if (!view || view.joined || view.unknown) return [];
  const due = (view.items || []).filter(urgent);
  if (!due.length) return [];
  const overdue = due.some((i) => i.stage === "overdue");
  const closing = due.some((i) => i.stage === "closing");
  const list = due.map((i) => [`${escapeHtml(i.name)}: ${escapeHtml(i.title)}`, escapeHtml(reminderWhen(i))].filter(Boolean).join(", ")).join("; ");
  return [{
    level: overdue || closing ? "fail" : "warn",
    tag: overdue ? t("reminders.tag.overdue") : closing ? t("reminders.tag.closing") : t("reminders.tag.deadline"),
    what: due.length === 1 ? due[0].name : t("reminders.count", { n: due.length }),
    why: `${list}. ${ht("reminders.seeBelow")}`,
    actions: "",
  }];
}

/** The attention list with the reminder row in place, failures still first. */
export function withReminders(items: AttentionItem[], view: RemindersView | null | undefined): AttentionItem[] {
  const order = { fail: 0, warn: 1 };
  return [...items, ...reminderAttention(view)].sort((a, b) => order[a.level] - order[b.level]);
}
