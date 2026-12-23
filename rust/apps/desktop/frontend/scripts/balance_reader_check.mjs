#!/usr/bin/env node
// Browser-free checks on the setup card's "balance not tracked" note. A service
// with no balance reader used to be deployed with nothing said, and the first sign
// was a "No reading" item after a Collect that could never work. The backend sends
// the services it can read (AppState.balanceReaders); the card says so before the
// deploy for any other. No list (an older backend, or a joined Desktop, whose server
// reads the balances) is unknown, and says nothing.
//
//   node scripts/balance_reader_check.mjs      # against ./.harness-build

import { renderWizardServiceSetup } from "../.harness-build/render/wizard.js";
import { renderServicesTable } from "../.harness-build/render/services.js";
import { attentionItems, renderAttention } from "../.harness-build/render/attention.js";
import { t } from "../.harness-build/render/i18n.js";
import { SESSION_DISCLOSURE_VERSION } from "../.harness-build/render/session.js";
import * as wizard from "../.harness-build/render/wizard.js";

let failures = 0;
let checks = 0;
function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const readers = ["earnfm", "honeygain", "repocket"];
const service = (slug, name) => ({slug, name, status: "active", website: "https://example.test", docker: {env: []}});
const card = (svc, list) => renderWizardServiceSetup(svc, {}, "host", null, null, null, null, null, null, null, false, null, null, undefined, null, null, list);

const unread = card(service("proxybase-xyz", "ProxyBase Markets"), readers);
check("a service with no reader says its balance is not tracked", unread.includes("data-no-balance-reader") && unread.includes("ProxyBase Markets"), unread.slice(0, 600));
check("the note comes before the deploy button", unread.indexOf("data-no-balance-reader") < unread.indexOf('data-wizard-action="deploy"'));
check("a service with a reader has no note", !card(service("honeygain", "Honeygain"), readers).includes("data-no-balance-reader"));
check("no list is unknown: no note", !card(service("proxybase-xyz", "ProxyBase Markets"), null).includes("data-no-balance-reader"));
check("an older caller without the argument: no note", !renderWizardServiceSetup(service("proxybase-xyz", "ProxyBase Markets"), {}, "host").includes("data-no-balance-reader"));
check("the name is escaped", !card(service("x", "<img src=x onerror=y>"), readers).includes("<img"));

// The Collect button on a service with no reader could never work: the backend
// refuses it (CollectService). The card and the dashboard rows hide it then, and
// keep it when the backend sends no list (an older backend, or a joined Desktop).
const collectButton = 'data-wizard-action="collect"';
check("the setup card of a service with no reader has no Collect", !unread.includes(collectButton), unread);
check("the setup card of a service with a reader keeps Collect", card(service("honeygain", "Honeygain"), readers).includes(collectButton));
check("no list on the setup card: Collect stays", card(service("proxybase-xyz", "ProxyBase Markets"), null).includes(collectButton));
check("an older caller of the setup card: Collect stays", renderWizardServiceSetup(service("proxybase-xyz", "ProxyBase Markets"), {}, "host").includes(collectButton));
const pool = {...service("supportxmr", "SupportXMR"), collector: {accrual: "pool"}};
check("a pool with a reader keeps Check pool balance", card(pool, ["supportxmr"]).includes(collectButton));

const deployment = (slug) => ({slug, name: slug, image: `${slug}:1`, status: "running", cpuPercent: 0, memoryMb: 0, runtime: "docker"});
const table = (list) => renderServicesTable({
  services: [service("proxybase-xyz", "ProxyBase Markets"), service("honeygain", "Honeygain"), service("golem", "Golem")],
  deployments: [deployment("proxybase-xyz"), deployment("honeygain")],
  // golem runs elsewhere and kept a balance read before.
  earnings: [{platform: "golem", balance: 4.2, currency: "USD"}],
  displayCurrency: "USD",
  balanceReaders: list,
});
const collectRow = (html, slug) => html.includes(`data-row-action="collect" data-slug="${slug}"`);
const withList = table(readers);
check("a deployed service with no reader has no Collect in its row", !collectRow(withList, "proxybase-xyz"), withList);
check("a deployed service with a reader keeps Collect in its row", collectRow(withList, "honeygain"));
check("a service elsewhere with no reader has no Collect in its row", !collectRow(withList, "golem"));
check("its other row actions stay", withList.includes('data-row-action="logs" data-slug="proxybase-xyz"'));
const noList = table(null);
check("no list in the table: every Collect stays", ["proxybase-xyz", "honeygain", "golem"].every((slug) => collectRow(noList, slug)), noList);
const unset = table(undefined);
check("an older caller of the table: every Collect stays", ["proxybase-xyz", "honeygain", "golem"].every((slug) => collectRow(unset, slug)));

// A joined Desktop collects nothing by hand: the backend refuses every Collect then,
// and sends an empty list. Nothing offers Collect or Retry. Its server reads the
// balances, so the card does not say they cannot be read either.
const joinedCard = (svc) => renderWizardServiceSetup(svc, {}, "host", null, null, null, null, null, null, null, false, null, null, undefined, null, null, [], true);
const joinedUnread = joinedCard(service("proxybase-xyz", "ProxyBase Markets"));
check("joined: the setup card has no Collect", !joinedUnread.includes(collectButton), joinedUnread);
check("joined: a service with a reader here has no Collect either", !joinedCard(service("honeygain", "Honeygain")).includes(collectButton));
check("joined: no 'cannot read the balance' note, the server reads it", !joinedUnread.includes("data-no-balance-reader"));
const joinedTable = table([]);
check("joined: no Collect in any row", !["proxybase-xyz", "honeygain", "golem"].some((slug) => collectRow(joinedTable, slug)), joinedTable);

const runtimeOk = { available: true, nativeAvailable: true, message: "" };
const attention = (list) => renderAttention(attentionItems({
  runtime: runtimeOk,
  services: [service("honeygain", "Honeygain"), service("proxybase-xyz", "ProxyBase Markets")],
  deployments: [],
  earnings: [{platform: "honeygain", error: "Honeygain login failed"}, {platform: "earnfm", error: "x", errorKind: "unread"}],
  balanceReaders: list,
}), 0, 0);
const retry = (html, slug) => html.includes(`data-row-action="collect" data-slug="${slug}"`);
const attnJoined = attention([]);
check("joined: Needs attention offers no Retry", !retry(attnJoined, "honeygain") && !retry(attnJoined, "earnfm"), attnJoined);
check("joined: the reading's problem is still listed", attnJoined.includes("Honeygain login failed"));
check("a reader here: Retry stays", retry(attention(readers), "honeygain") && retry(attention(readers), "earnfm"));
check("no list (an older backend): Retry stays", retry(attention(null), "honeygain") && retry(attention(undefined), "earnfm"));

// The card never promises tracking for a service whose balance cannot be read: the
// install tip says to install the app, and the one sentence about the balance is true.
const promise = t("wizard.manualTip");
const manual = {...service("nodle", "Nodle"), manualOnly: true, platforms: ["android", "ios"]};
const manualCard = card(manual, readers);
check("a manual service with no reader: no promise to track earnings", !manualCard.includes(promise), manualCard);
check("a manual service with no reader: the note says it is not tracked", manualCard.includes("data-no-balance-reader"));
check("a manual service with a reader keeps its tip", card({...manual, slug: "honeygain"}, readers).includes(promise));
check("a manual service, no list: its tip stays", card(manual, null).includes(promise));
check("joined, a manual service: its tip stays, the server may read it", renderWizardServiceSetup(manual, {}, "host", null, null, null, null, null, null, null, false, null, null, undefined, null, null, [], true).includes(promise));
const gated = {...service("traffmonetizer-app", "Desktop App"), manualOnly: true, platforms: ["windows"]};
const consented = { [gated.slug]: { textVersion: SESSION_DISCLOSURE_VERSION, acceptedAt: "2026-11-24T18:30:00Z" } };
const gatedCard = (list) => renderWizardServiceSetup(gated, {}, "host", null, null, null, null, null, null, consented, false, null, null, undefined, null, null, list);
check("a consented desktop app with no reader: no promise to track earnings", !gatedCard(readers).includes(t("session.slot.install")), gatedCard(readers));
check("a consented desktop app with no reader: its install step stays", gatedCard(readers).includes("data-session-install"));
check("a consented desktop app with a reader keeps its install tip", gatedCard([...readers, gated.slug]).includes(t("session.slot.install")));
// The setup summary labels such a service by what it is, not "Tracking".
const summary = wizard.wizardSummaryStatus;
check("the summary status is a render function", typeof summary === "function");
if (typeof summary === "function") {
  check("summary: a manual service with no reader is not 'Tracking'", summary(manual, false, readers, false) !== t("main.wizard.summary.tracking"));
  check("summary: a manual service with a reader is 'Tracking'", summary({...manual, slug: "honeygain"}, false, readers, false) === t("main.wizard.summary.tracking"));
  check("summary: joined, a manual service says the server reads it", summary(manual, false, [], true) === t("main.wizard.summary.byServer"));
  check("summary: no list, a manual service stays 'Tracking'", summary(manual, false, null, false) === t("main.wizard.summary.tracking"));
  check("summary: a Docker service is Ready", summary(service("honeygain", "Honeygain"), false, readers, false) === t("main.wizard.summary.ready"));
}

// A joined Desktop collects nothing itself, so a pool's Check pool balance is hidden.
// The address must still be saved: Save takes its place, and the tip and summary say
// what is on screen, and that the server this Desktop joined reads the balance.
const pool2 = {...service("supportxmr", "SupportXMR"), manualOnly: true, collector: {accrual: "pool"}};
const poolFields = {supportxmr: [{key: "SUPPORTXMR_ADDRESS", label: "Monero payout address", required: true}]};
const poolCard = (list, joined) => renderWizardServiceSetup(pool2, poolFields, "host", null, null, null, null, null, null, null, false, null, null, undefined, null, null, list, joined);
const joinedPool = poolCard([], true);
const saveButton = 'data-wizard-action="save"';
check("joined pool: Save is offered", joinedPool.includes(saveButton), joinedPool);
check("joined pool: no Check pool balance", !joinedPool.includes(collectButton));
check("joined pool: the tip names no hidden button", !joinedPool.includes(t("wizard.checkPool")), joinedPool);
check("joined pool: the tip says the joined server reads the balance", joinedPool.includes(t("wizard.poolTipJoined")));
// The address is saved here only: the server never receives it, so the tip must
// not promise the server reads this address, and says to add it there.
check("joined pool: the tip says the address stays here and must be added on the server", /on this computer only/.test(joinedPool) && /add it on that server too/.test(joinedPool), joinedPool);
const localPool = poolCard(["supportxmr"], false);
check("local pool with a reader: Check pool balance saves and reads, no separate Save", localPool.includes(collectButton) && !localPool.includes(saveButton) && localPool.includes(t("wizard.poolTip")));
check("no list (an older backend): the pool card is as before", poolCard(null, false).includes(collectButton) && !poolCard(null, false).includes(saveButton));
const unreadPool = poolCard(["honeygain"], false);
check("a pool with no reader here: Save is offered, no Check pool balance", unreadPool.includes(saveButton) && !unreadPool.includes(collectButton) && !unreadPool.includes(t("wizard.checkPool")), unreadPool);
if (typeof summary === "function") {
  check("summary: a joined pool says the server reads it", summary(pool2, false, [], true) === t("main.wizard.summary.byServer"));
}

if (failures) {
  console.error(`balance_reader_check: ${failures} of ${checks} checks failed`);
  process.exit(1);
}
console.log(`balance_reader_check: ${checks} checks passed`);
