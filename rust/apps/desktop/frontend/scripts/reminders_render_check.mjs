#!/usr/bin/env node
// Browser-free checks on the Money waiting panel: the reminders before a provider
// writes off your earnings (AppState.reminders, internal/obligations).
//
// Each row must say which provider, what to do, by when and what is lost if not,
// with Done where the web app has it. Its actions sit on one line, as on the web:
// Open, the answer, Snooze [1 day] [1 week] and Mute [This reminder] [All name],
// and again in a More menu that CSS shows only on a narrow panel. A failed check is never an all-clear. While
// joined to a CashPilotClub server the panel says the server keeps the reminders and
// shows none. A reminder due within 7 days also reaches Needs attention. A fixed
// date is due the day before it, says why, and shows in the bell with its dates.
//
//   node scripts/reminders_render_check.mjs      # against ./.harness-build

import { renderReminders, reminderAttention, withReminders, reminderWhen, reminderCloses, notificationMessage } from "../.harness-build/render/reminders.js";
import { renderAttention } from "../.harness-build/render/attention.js";
import { setLocale, currentLocale } from "../.harness-build/render/i18n.js";
import { readFileSync, readdirSync } from "node:fs";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const grass = {
  slug: "grass", name: "Grass", rule: "claim-stage2-usdc", kind: "rule", action: "claim",
  title: "Claim your Grass Stage 2 USDC", loss: "Grass keeps every Stage 2 allocation not claimed by 22 Jan 2027.",
  occurrence: "2027-01-22", stage: "d60", due: "2027-01-22", daysLeft: 52, censored: false,
  how: "Sign in on app.grass.io and open the Allocation tab.", url: "https://app.grass.io/dashboard",
  source: "https://x.com/grassfdn/status/1", checked: "2026-11-24", canDone: true, canSnooze: true,
};
const honeygain = {
  slug: "honeygain", name: "Honeygain", rule: "keep-active-6-months", kind: "rule", action: "keep-active",
  title: "Keep a Honeygain device sharing, or make a payout", loss: "Honeygain treats the unpaid balance as expired.",
  occurrence: "2026-05-01", stage: "overdue", due: "2026-10-28", daysLeft: -3, censored: true,
  how: "", url: "https://dashboard.honeygain.com", source: "", checked: "", canDone: true, canSnooze: false,
};
const cash = {
  slug: "repocket", name: "Repocket", rule: "cash-out", kind: "cash-out", action: "withdraw",
  title: "Cash out your Repocket balance", loss: "Money left at a provider can be lost.",
  occurrence: "2026-11-20", stage: "ready", due: "", daysLeft: null, censored: false,
  how: "", url: "https://repocket.com/dashboard/wallet", source: "", checked: "", canDone: true, canSnooze: true,
  balance: 12.5, currency: "USD", balanceUsd: 12.5,
};

// A due reminder: who, what, by when, what is lost, and Done.
let html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [grass], muted: [] });
check("the panel has its title and count", html.includes("Money waiting") && html.includes('<span class="count">1</span>'), html);
check("the row names the provider", html.includes('<span class="attn-what">Grass</span>'), html);
check("the row says what to do", html.includes("Claim your Grass Stage 2 USDC"), html);
check("the row says by when", html.includes("by 22 Jan 2027, 52 days left"), html);
check("the row says what is lost", html.includes("Grass keeps every Stage 2 allocation"), html);
check("the row has Done for its occurrence",
  html.includes('data-reminder-action="done" data-slug="grass" data-rule="claim-stage2-usdc" data-occurrence="2027-01-22">Done</button>'), html);
check("the row opens the provider's page", html.includes('data-url="https://app.grass.io/dashboard">Open Grass</button>'), html);
check("the row offers Snooze [1 day] [1 week] as a labelled group",
  html.includes('role="group" aria-label="Snooze"') && html.includes('data-days="1" aria-label="Snooze 1 day">1 day</button>')
    && html.includes('data-days="7" aria-label="Snooze 1 week">1 week</button>'), html);
check("the row offers Mute [This reminder] [All name] as a labelled group",
  html.includes('role="group" aria-label="Mute" aria-describedby="money-waiting-scope"')
    && html.includes('data-reminder-action="mute" data-slug="grass" data-rule="claim-stage2-usdc" aria-label="Mute this reminder">This reminder</button>')
    && html.includes('data-reminder-action="mute" data-slug="grass" data-rule="*" aria-label="Mute all Grass reminders">All Grass</button>'), html);
check("the action line runs Open, the answer, Snooze, then Mute",
  (() => {
    const bar = html.slice(html.indexOf('<div class="mw-bar">'));
    const at = ["mw-c-open", "mw-c-answer", 'aria-label="Snooze"', 'aria-label="Mute"', "mw-overflow"].map((s) => bar.indexOf(s));
    return at.every((n, i) => n >= 0 && (i === 0 || n > at[i - 1]));
  })(), html);
check("the narrow More menu has the same actions with full names",
  html.includes('<details class="mw-overflow"><summary class="btn btn-ghost btn-sm" aria-label="More actions for Grass">More</summary>')
    && html.includes('data-days="1">Snooze a day</button>') && html.includes('data-days="7">Snooze a week</button>')
    && html.includes('data-rule="claim-stage2-usdc">Mute this reminder</button>') && html.includes('data-rule="*">Mute all Grass reminders</button>'), html);
check("Not for me is gone", !html.includes("Not for me"), html);
check("the panel says who Done, Snooze and Mute apply to",
  html.includes('<p class="mw-scope" id="money-waiting-scope">Done, Snooze and Mute apply to everyone who uses this CashPilotClub.</p>'), html);
check("the rules link names the rule, the site and the day it was checked",
  html.includes('<button class="mw-rules" data-citation data-url="https://x.com/grassfdn/status/1">Claim rules on <span class="mw-host">x.com</span>, checked <span class="mw-date">24 Nov 2026</span><span aria-hidden="true"> ↗</span></button>'), html);
check("the old Source button is gone", !html.includes("Source"), html);
check("an upcoming reminder is not drawn as urgent", html.includes("attn-row attn-ask"), html);

// Overdue, censored, no snooze.
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [honeygain], muted: [] });
check("an overdue row says so", html.includes(">Overdue<") && html.includes("attn-fail") && html.includes("may already have written this off"), html);
check("a censored due date says or earlier", html.includes("by 28 Oct 2026 or earlier, 3 days ago"), html);
check("an overdue row offers no snooze", !html.includes('data-reminder-action="snooze"'), html);
check("an overdue row says it is too late to snooze", html.includes('<span class="mw-nosnooze mw-wide">Too late to snooze</span>') && !html.includes("Too close"), html);
check("an overdue row can still be muted", html.includes('data-rule="keep-active-6-months" aria-label="Mute this reminder"'), html);
check("a row with no source has no rules link", !html.includes("mw-rules"), html);
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [{ ...honeygain, stage: "recheck", daysLeft: -3, canSnooze: false }], muted: [] });
check("a recheck past its deadline says too late to snooze", html.includes(">Too late to snooze</span>") && !html.includes("Too close"), html);
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [{ ...grass, stage: "d1", daysLeft: 1, canSnooze: false }], muted: [] });
check("a row too near its deadline says too close to snooze", html.includes(">Too close to snooze</span>") && !html.includes('data-reminder-action="snooze"'), html);

// The rules link follows the rule's action, and a bad source draws no link.
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [{ ...honeygain, source: "https://www.example.com/terms", checked: "" }], muted: [] });
check("a keep-active rule links its inactivity rules", html.includes(">Inactivity rules on <span class=\"mw-host\">www.example.com</span><span aria-hidden=\"true\"> ↗</span>"), html);
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [{ ...cash, source: "https://help.example.com/payouts", checked: "2026-11-02" }], muted: [] });
check("a withdraw rule links its payout rules", html.includes("Payout rules on <span class=\"mw-host\">help.example.com</span>, checked <span class=\"mw-date\">2 Nov 2026</span>"), html);
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [{ ...grass, action: "other", source: "https://help.example.com/x" }], muted: [] });
check("another action links its rules", html.includes(">Rules on <span class=\"mw-host\">help.example.com</span>"), html);
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [{ ...grass, source: "not a url" }], muted: [] });
check("a source that is not a URL draws no link", !html.includes("mw-rules"), html);
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [{ ...grass, source: 'https://a.example.com/"><img src=x>' }], muted: [] });
check("the rules link escapes its URL", !html.includes("<img") && html.includes("&quot;&gt;&lt;img"), html);

// Cash-out: the balance, and Requested in place of Done.
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [cash], muted: [] });
check("a cash-out row shows the balance", html.includes("Cash out your Repocket balance: 12.50 USD"), html);
check("a cash-out row says Requested", html.includes(">Requested</button>"), html);
check("a cash-out row has no due date", !html.includes("by "), html);

const jpyCash = { ...cash, balance: 1500, currency: "JPY" };
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [jpyCash], muted: [] });
check("a JPY cash-out row uses 0 decimals", html.includes("Cash out your Repocket balance: 1500 JPY"), html);

const jpyHalfCash = { ...cash, balance: 12.5, currency: "JPY" };
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [jpyHalfCash], muted: [] });
check("a fractional JPY cash-out row keeps its real digit (12.5 JPY)", html.includes("Cash out your Repocket balance: 12.5 JPY"), html);

const kwdCash = { ...cash, balance: 1.2345, currency: "KWD" };
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [kwdCash], muted: [] });
check("a KWD cash-out row uses 3 decimals with halfExpand", html.includes("Cash out your Repocket balance: 1.235 KWD"), html);

// Catalog text is escaped.
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [{ ...grass, title: "<img src=x onerror=alert(1)>" }], muted: [] });
check("catalog text is escaped", !html.includes("<img") && html.includes("&lt;img"), html);

// Nothing to do: hidden. A failed check: never an all-clear.
// A referral provider's page is an account link: it shows only while the current
// read says the service is in use. A reminder for a provider without one keeps it.
{
  const earnapp = { slug: "earnapp", name: "EarnApp", referral: { signupUrl: "https://earnapp.com/i/code", code: "code" } };
  const plain = { slug: "grass", name: "Grass", referral: { signupUrl: "", code: "" } };
  const item = { ...grass, slug: "earnapp", name: "EarnApp", url: "https://earnapp.com/dashboard" };
  const view = { joined: false, serverUrl: "", unknown: false, items: [item, grass], muted: [] };
  const opens = (snapshot) => renderReminders(view, [earnapp, plain], snapshot).includes('data-url="https://earnapp.com/dashboard"');
  check("in use, the reminder opens the referral provider's page", opens({ inUse: ["earnapp"], inUseUnknown: [] }));
  check("not in use, the reminder shows no referral provider's page", !opens({ inUse: [], inUseUnknown: [] }));
  check("unknown, the reminder shows no referral provider's page", !opens({ inUse: [], inUseAllUnknown: true }));
  check("no read, the reminder shows no referral provider's page", !opens(undefined) && !opens({}));
  check("a provider without a referral link keeps its page", renderReminders(view, [earnapp, plain], { inUse: [] }).includes('data-url="https://app.grass.io/dashboard"'));
}

check("nothing to do hides the panel", renderReminders({ joined: false, serverUrl: "", unknown: false, items: [], muted: [] }) === "");
check("no state hides the panel", renderReminders(null) === "");
html = renderReminders({ joined: false, serverUrl: "", unknown: true, items: [], muted: [] });
check("a failed check says so", html.includes("Could not check"), html);

// Muted reminders are listed with Unmute.
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [], muted: [{ slug: "grass", rule: "*", name: "Grass", title: "Every reminder" }] });
check("muted reminders show with Unmute", html.includes("Muted reminders: Grass, Every reminder") && html.includes('data-reminder-action="unmute" data-slug="grass" data-rule="*"'), html);

// Joined: one line, no reminders.
html = renderReminders({ joined: true, serverUrl: "https://hub.example", unknown: false, items: [grass], muted: [] });
check("joined says the server keeps the reminders", html.includes("your CashPilotClub server keeps the payout reminders"), html);
check("joined shows no reminder", !html.includes("Claim your Grass") && !html.includes("data-reminder-action"), html);
check("joined adds nothing to Needs attention", reminderAttention({ joined: true, serverUrl: "", unknown: false, items: [honeygain], muted: [] }).length === 0);

// Needs attention: one row while something is overdue or due within 7 days.
check("an upcoming reminder stays out of Needs attention", reminderAttention({ joined: false, serverUrl: "", unknown: false, items: [grass], muted: [] }).length === 0);
const soon = { ...grass, daysLeft: 5, stage: "d7" };
let rows = reminderAttention({ joined: false, serverUrl: "", unknown: false, items: [soon], muted: [] });
check("a reminder due within 7 days reaches Needs attention", rows.length === 1 && rows[0].level === "warn" && rows[0].tag === "Deadline", JSON.stringify(rows));
const block = renderAttention(rows, 3, 3);
check("Needs attention then does not say nothing needs you", !block.includes("Nothing needs you") && block.includes("See Money waiting below"), block);
rows = withReminders([{ level: "warn", tag: "Outdated", what: "Bitping", why: "", actions: "" }], { joined: false, serverUrl: "", unknown: false, items: [honeygain, soon], muted: [] });
check("an overdue reminder sorts first as a failure", rows[0].level === "fail" && rows[0].tag === "Overdue" && rows[0].what === "2 reminders", JSON.stringify(rows));

check("due today reads today", reminderWhen({ ...grass, daysLeft: 0 }) === "by 22 Jan 2027, today");
check("one day reads singular", reminderWhen({ ...grass, daysLeft: 1 }) === "by 22 Jan 2027, 1 day left");

// A fixed date: due the day before, and the row says why.
const dated = { ...grass, due: "2027-01-21", closes: "2027-01-22", daysLeft: 51 };
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [dated], muted: [] });
check("a fixed date says it closes a day later at an unstated hour",
  html.includes("Closes 22 Jan 2027, at an hour the provider does not state, so act a day early."), html);
check("a rule without a closing date says nothing of it", reminderCloses(honeygain) === "");
const lastDay = { ...dated, stage: "closing", daysLeft: -1 };
html = renderReminders({ joined: false, serverUrl: "", unknown: false, items: [lastDay], muted: [] });
check("the date itself is the last day, drawn as a failure",
  html.includes("attn-row attn-fail") && html.includes(">Last day<") && html.includes("It may already be closed."), html);
rows = reminderAttention({ joined: false, serverUrl: "", unknown: false, items: [lastDay], muted: [] });
check("the last day reaches Needs attention as a failure tagged Last day",
  rows.length === 1 && rows[0].level === "fail" && rows[0].tag === "Last day" && !rows[0].why.includes("ago"), JSON.stringify(rows));
const late = { ...honeygain, stage: "overdue", daysLeft: -2 };
rows = reminderAttention({ joined: false, serverUrl: "", unknown: false, items: [late, lastDay], muted: [] });
check("an overdue one and a last day together read Overdue", rows.length === 1 && rows[0].level === "fail" && rows[0].tag === "Overdue", JSON.stringify(rows));
check("the last day has no countdown: its safe day is behind it", reminderWhen(lastDay) === "" && !html.includes("ago"), html);
check("the bell's last day says only that it may be closed",
  notificationMessage({ level: "warning", title: "Grass deadline", message: "x", reminder: lastDay }) === "It closes today, at an hour the provider does not state. It may already be closed.");

// The bell: a deadline entry reads its dates as the panel does; others keep their message.
check("the bell draws a deadline's dates", notificationMessage({ level: "info", title: "Grass deadline", message: "Due by 2027-01-21.", reminder: dated })
  === "by 21 Jan 2027, 51 days left · Closes 22 Jan 2027, at an hour the provider does not state, so act a day early.");
check("any other notification keeps its message", notificationMessage({ level: "error", title: "x", message: "boom" }) === "boom");

// Every language draws the row's controls in that language. The panel is drawn
// with every control path: Snooze open and closed (too close, too late), both
// Mute groups, the More menu, the note on who the actions apply to, and each
// kind of rules link. No English text of these keys may appear, and each
// translation must.
const CONTROL_KEYS = [
  "reminders.moreFor", "reminders.mute", "reminders.muteThis", "reminders.muteThisLong", "reminders.muteAllShort",
  "reminders.snooze", "reminders.snooze1d", "reminders.snooze1dLong", "reminders.snooze7d", "reminders.snooze7dLong",
  "reminders.tooClose", "reminders.tooLate", "reminders.rules.claim", "reminders.rules.withdraw",
  "reminders.rules.keepActive", "reminders.rules.act", "reminders.rulesChecked", "reminders.scope",
];
// Text is escaped without its apostrophes (ht), attributes with them (escapeHtml).
const escapeText = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
const drawnIn = (html, f) => html.includes(escapeText(f)) || html.includes(escapeText(f).replace(/'/g, "&#039;"));
// The literal text of a message with {name} filled in as drawn, split around its other placeholders.
const fragments = (message) => message.replaceAll("{name}", "Grass").split(/\{[^}]+\}/).map((f) => f.trim()).filter((f) => f.length > 2);
// A whole label as drawn, as a regex: its own words escaped either way, {name} as
// Grass, {host} and {date} as their spans, and {rules} as the label given. A
// placeholder these keys never use makes no pattern, so the key fails.
const reEscape = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const SPAN = { host: '<span class="mw-host">[^<]+</span>', date: '<span class="mw-date">[^<]+</span>' };
function labelPattern(message, rules = null) {
  let ok = true;
  const source = message.split(/(\{[^}]+\})/).map((part) => {
    const name = /^\{([^}]+)\}$/.exec(part)?.[1];
    if (name === undefined) {
      const text = escapeText(part);
      return `(?:${reEscape(text)}|${reEscape(text.replace(/'/g, "&#039;"))})`;
    }
    if (name === "name") return "Grass";
    if (SPAN[name]) return SPAN[name];
    if (name === "rules" && rules) return `(?:${rules})`;
    ok = false;
    return "";
  }).join("");
  return ok ? source : null;
}
// Every label is drawn whole: as an element's entire text (>label<) or an
// attribute's entire value (="label"), never only as part of a longer label, so a
// two-character label such as 静音 is checked as strictly as a long one. A rules
// label may also sit whole inside its "checked" line.
function drawnWhole(html, messages, key) {
  const message = messages[key];
  if (typeof message !== "string" || message.trim() === "") return false;
  const own = labelPattern(message);
  if (own === null) return false;
  let pattern = own;
  if (key.startsWith("reminders.rules.")) {
    const checked = labelPattern(messages["reminders.rulesChecked"] || "", own);
    if (checked) pattern = `${own}|${checked}`;
  }
  return new RegExp(`(?:>(?:${pattern})<|="(?:${pattern})")`).test(html);
}
// rulesChecked wraps whichever rules label the row has.
const RULES_KEYS = ["reminders.rules.claim", "reminders.rules.withdraw", "reminders.rules.keepActive", "reminders.rules.act"];
function drawnWholeChecked(html, messages) {
  const rules = RULES_KEYS.map((k) => labelPattern(messages[k] || "")).filter(Boolean).join("|");
  const message = messages["reminders.rulesChecked"];
  if (typeof message !== "string" || message.trim() === "" || !rules) return false;
  const pattern = labelPattern(message, rules);
  return pattern !== null && new RegExp(`>(?:${pattern})<`).test(html);
}
const localesDir = new URL("../src/locales/", import.meta.url);
const english = JSON.parse(readFileSync(new URL("en.json", localesDir), "utf8"));
const everyControl = {
  joined: false, serverUrl: "", unknown: false, muted: [],
  items: [
    grass,
    { ...grass, rule: "d1", stage: "d1", daysLeft: 1, canSnooze: false },
    { ...honeygain, source: "https://www.example.com/terms", checked: "2026-11-02" },
    { ...cash, source: "https://help.example.com/payouts", checked: "" },
    { ...grass, rule: "other", action: "other", source: "https://help.example.com/x" },
  ],
};
const languages = readdirSync(localesDir).filter((f) => f.endsWith(".json") && f !== "en.json").map((f) => f.slice(0, -5));
check("the reminder controls are checked in every language", languages.length === 19, languages.join(" "));
for (const code of languages) {
  const translated = JSON.parse(readFileSync(new URL(`${code}.json`, localesDir), "utf8"));
  setLocale(code, translated);
  check(`${code}: the locale is selected`, currentLocale() === code, currentLocale());
  const drawn = renderReminders(everyControl);
  const english_left = CONTROL_KEYS.flatMap((key) => fragments(english[key]).filter((f) => drawnIn(drawn, f)).map((f) => `${key}: "${f}"`));
  check(`${code}: no reminder control is drawn in English`, english_left.length === 0, english_left.join("; "));
  const missing = CONTROL_KEYS.filter((key) => !(key === "reminders.rulesChecked" ? drawnWholeChecked(drawn, translated) : drawnWhole(drawn, translated, key)));
  check(`${code}: every reminder control is drawn whole from its translation`, missing.length === 0, missing.map((k) => `${k}: "${translated[k]}"`).join("; "));
}
// The whole-label check sees a short label: in English, where Mute is drawn whole,
// and not once the label is gone and only "Mute this reminder" holds the word.
setLocale("en");
{
  const drawn = renderReminders(everyControl);
  check("en: every reminder control is drawn whole", CONTROL_KEYS.every((key) => key === "reminders.rulesChecked" ? drawnWholeChecked(drawn, english) : drawnWhole(drawn, english, key)));
  const gone = drawn.replaceAll('aria-label="Mute" ', "").replaceAll('aria-hidden="true">Mute<', 'aria-hidden="true"><');
  check("a short label drawn only inside a longer one is missing", drawnIn(gone, "Mute") && !drawnWhole(gone, english, "reminders.mute"));
}
setLocale("en");

if (failures) {
  console.error(`\n${failures} of ${checks} reminder checks failed`);
  process.exit(1);
}
console.log(`reminders: ${checks} checks passed`);
