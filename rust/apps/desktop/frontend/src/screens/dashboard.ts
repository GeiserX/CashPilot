// The Dashboard: the earnings, the services running here and their actions, usage,
// reminders, backups and the wallet details.
import { NotReady, RefreshDeployments, lacks, AllowServerCommandsThroughFirewall, CollectService, ConfirmStateBackup, ContainerCLI, DeployService, EnableIsolation, ExportIncomeCSV, ExportStateBackup, GetCopyLogs, GetLogs, GetUsage, IgnoreDrift, PlanServiceRemoval, ReminderAction, RemoveServiceReport, RevealWalletSeed, SetServerCommands, StartService, StartServiceCopy, StopService, StopServiceCopy, UndoStateBackup, orWithout } from "../bridge/app";
import { ask } from "../app/ask";
import { loadAppState, openWizard, render } from "../app/hooks";
import { refreshState } from "../app/refresh";
import { closeForm, draw, drawPage, pageFoot, pageHead, sayMeanwhile, send, showLocks, topbar } from "../app/shell";
import { Reads, state, visit } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { wireWalletCopy } from "../app/wallet_copy";
import { attentionItems, renderAttention } from "../render/attention";
import { backupExportForm, renderStateBackups } from "../render/backups";
import { renderEarningsBars } from "../render/chart";
import { deployNotice, type DeployStatus, runDeployWithStatus } from "../render/deploy_consent";
import { renderFenceStatusLine } from "../render/fence_status";
import { renderAccountIDs, renderFleetSection } from "../render/fleet";
import { escapeHtml, formatBalance, formatNativeBalance } from "../render/format";
import { ht, t } from "../render/i18n";
import { renderIncomeExport } from "../render/income_export";
import { renderLogLines } from "../render/logs";
import { lacksLine, missingLine, notReady, notReadyLine } from "../render/not_ready";
import { discontinuedSlugs, lastKnownDate, offeredFence, serviceName } from "../render/not_offered";
import { renderJoinedBanner } from "../render/mode";
import { renderReminders, withReminders } from "../render/reminders";
import { deleteDataConfirmText, type RemovalChoice, removalChoice, removeConfirmText, removedText, volumesToCheck } from "../render/removal";
import { renderServerCommands } from "../render/server_commands";
import { wireServerCommandsFirewall } from "../render/server_commands_wire";
import { renderServicesTable } from "../render/services";
import { stallItems } from "../render/stall";
import { renderStallServerNote } from "../render/stall_server";
import { allTimeNote, gainText, totalCaption, totalIsKnown, totalText, UNKNOWN_TOTAL } from "../render/total";
import { renderUsagePanel } from "../render/usage";
import { REVEAL_MS, phraseWords, renderRevealPanel, type RevealView } from "../render/wallet";
import type { AppState, PointsBalance, RemovalPlan, UsageView } from "../wails";

const driftDeploys: Record<string, DeployStatus> = {};

// The dashboard chart's window: the web console opens on 7 days.
let chartDays = 7;

// The usage graphs under it share chartDays. usageContainer is the picked
// container, "" for all of them; usageView is the last answer, kept so a
// dashboard re-render does not blank the charts while the next one loads.
let usageContainer = "";

let usageView: UsageView | null = null;

const usageReads = new Reads("dashboard");
// The log box shows one log: the one that was asked for last.
const logReads = new Reads("dashboard");

// Fetch the usage graphs for the current window and container and redraw only
// their panel, so a slow answer never re-renders the dashboard under the user.
// A stale answer (the window or the pick changed meanwhile) is dropped.
async function loadUsage() {
  await usageReads.read(() => GetUsage(chartDays, usageContainer), (view) => {
    usageView = view;
    usageContainer = view.container;
    const panel = document.querySelector<HTMLDivElement>("#usage-panel");
    if (panel) draw(panel, renderUsagePanel(usageView), wireUsagePanel);
  }, (error) => {
    // The app is still starting or the store is busy: keep what is drawn.
    const empty = document.querySelector<HTMLDivElement>("#usage-panel");
    if (error instanceof NotReady && empty) empty.innerHTML = `<div class="chart-empty" role="status" data-not-ready><span>${escapeHtml(error.message)}</span></div>`;
  });
}

function wireUsagePanel(panel: ParentNode) {
  panel.querySelector<HTMLSelectElement>("#usage-container")?.addEventListener("change", (event) => {
    usageContainer = (event.target as HTMLSelectElement).value;
    void loadUsage();
  });
}

export function renderDashboard(current: AppState) {
  if (exportOf !== visit) {
    exportOf = visit;
    Object.assign(incomeExportDraft, { start: "", end: "", currency: "", statusText: "", statusClass: "" });
  }
  const services = current.services || [];
  const deployments = current.deployments || [];
  const earnings = current.earnings || [];
  const summary = current.summary;
  const disp = summary?.displayCurrency || current.config.displayCurrency || "USD";
  const copies = current.copies || {};
  const containers = [...deployments, ...Object.values(copies).flat()];
  const upCount = containers.filter((item) => item.status === "running").length;
  const points = summary?.points || [];
  // A number stands only when every part of it is ready.
  const money = !notReady(current, "summary");
  const counted = !notReady(current, "runtime", "copies");
  const card = (known: boolean, value: string, note: string) => known
    ? `<div class="stat-value">${value}</div>${note}`
    : `<div class="stat-value">${UNKNOWN_TOTAL}</div><div class="stat-note" data-not-ready>${ht("notReady.short")}</div>`;
  // Collect is a read of the balance: without the list nobody knows who can be read.
  const balanceReaders = notReady(current, "balanceReaders") ? [] : current.balanceReaders;
  const completedDriftDeploys = Object.entries(driftDeploys)
    .filter(([slug, result]) => result.kind === "ok" && !current.drift?.[slug]?.length)
    .map(([, result]) => result);
  const noRemove = lacks(RemoveServiceReport);
  const attention = withReminders(attentionItems({
    runtime: current.runtime,
    services,
    deployments,
    copies,
    earnings,
    outdated: current.outdatedServices,
    health: current.health,
    drift: current.drift,
    driftDeploys,
    producerStates: current.producerStates,
    balanceReaders,
    inUse: current,
    isolation: current.isolation,
    notOffered: current.notOffered,
    noRemove,
    noDeploy: lacks(DeployService),
  }).concat(stallItems(current.stalls)), current.reminders);

  const noExport = lacks(ExportIncomeCSV);
  const output = document.querySelector("#service-output");
  drawPage(`
    <div class="app-layout">
      <div class="main-content">
        ${topbar("dashboard", current)}
        <main class="page-content">
        ${pageHead(t("main.dashboard.title"), `
          <button class="btn btn-ghost btn-sm" id="refresh">${ht("main.dashboard.refresh")}</button>
        `)}
          ${missingLine(current)}
        ${current.pairing ? renderJoinedBanner(current.pairing) : ""}
        ${current.serverCommands ? renderServerCommands(current.serverCommands) : ""}
        <!-- The money first and largest; the container count sits at the far
             end, smaller, because it answers a different question. -->
        <section class="stats-grid money-strip" aria-label="${ht("main.dashboard.earningsLabel")}">
          <div class="stat-card stat-card-balance">
            <div class="stat-label">${ht("main.dashboard.balance")}</div>
            ${card(money, escapeHtml(totalText(summary, disp)), `
            <div class="stat-note">${escapeHtml(totalCaption(summary))}</div>
            ${allTimeNote(summary, disp) ? `<div class="stat-note">${escapeHtml(allTimeNote(summary, disp))}</div>` : ""}`)}
          </div>
          <div class="stat-card">
            <div class="stat-label">${ht("main.dashboard.today")}</div>
            ${card(money, escapeHtml(gainText(summary, summary?.today, disp)), `
            <div class="stat-change">${escapeHtml(totalIsKnown(summary) ? changeCaption(summary?.todayChange ?? 0, "day") : totalCaption(summary))}</div>`)}
          </div>
          <div class="stat-card">
            <div class="stat-label">${ht("main.dashboard.month")}</div>
            ${card(money, escapeHtml(gainText(summary, summary?.month, disp)), `
            <div class="stat-change">${escapeHtml(!totalIsKnown(summary) ? totalCaption(summary) : summary?.monthChange ? changeCaption(summary.monthChange, "month") : t("main.dashboard.soFarThisMonth"))}</div>`)}
          </div>
          <div class="stat-card stat-card-ops">
            <div class="stat-label">${ht("main.dashboard.containersUp")}</div>
            ${card(counted, `${upCount}${containers.length !== upCount ? ` <span class="stat-qual">${ht("main.dashboard.ofTotal", {total: containers.length})}</span>` : ""}`, "")}
          </div>
        </section>

        ${renderFenceStatusLine(offeredFence(current.isolation, current), current.runtime)}
        ${renderAttention(attention, upCount, containers.length, completedDriftDeploys, current)}
        ${renderStallServerNote(current.stallsServer)}

        ${notReady(current, "reminders") && !current.reminders?.joined
          ? `<section class="attention money-waiting attention-quiet" aria-label="${ht("reminders.title")}"><h2 class="block-title">${ht("reminders.title")}</h2>${notReadyLine()}</section>`
          : renderReminders(current.reminders, current.services, current)}

        ${renderStateBackups(current.stateBackups)}

        <section class="earnings" aria-labelledby="earnings-title">
          <div class="block-head">
            <h2 class="block-title" id="earnings-title">${ht("main.dashboard.earnedPerDay")}</h2>
            <div class="tab-strip">
              ${[7, 30].map((days) => `<button class="tab-btn ${chartDays === days ? "active" : ""}" data-chart-days="${days}">${ht("main.dashboard.days", {days})}</button>`).join("")}
            </div>
          </div>
          ${money ? renderEarningsBars(summary?.daily || [], disp, chartDays) : notReadyLine("div")}
        </section>

        ${noExport ? `<section class="income-export" aria-labelledby="income-export-title">
          <div class="block-head"><h2 class="block-title" id="income-export-title">${ht("incomeExport.title")}</h2></div>
          ${lacksLine(noExport)}
        </section>` : renderIncomeExport({
          today: new Date().toISOString().slice(0, 10),
          fiatCurrencies: summary?.fiatCurrencies,
          displayCurrency: disp,
          start: incomeExportDraft.start,
          end: incomeExportDraft.end,
          currency: incomeExportDraft.currency,
          statusText: incomeExportDraft.statusText,
          statusClass: incomeExportDraft.statusClass,
        })}

        <section class="usage" aria-labelledby="usage-title">
          <div class="block-head">
            <h2 class="block-title" id="usage-title">${ht("main.dashboard.resourceUse")}</h2>
            <span class="block-meta">${ht("main.dashboard.usageMeta", {days: chartDays})}</span>
          </div>
          <div id="usage-panel">${renderUsagePanel(usageView && usageView.days === chartDays ? usageView : null)}</div>
        </section>

        <section class="services-block" aria-labelledby="services-title">
          <div class="block-head">
            <h2 class="block-title" id="services-title">${ht("main.dashboard.services")}</h2>
            <span class="block-meta">${ht("main.dashboard.balancesIn", {currency: disp})}</span>
          </div>
          <div class="table-scroll">
            ${renderServicesTable({
              services,
              deployments,
              earnings,
              breakdown: summary?.breakdown,
              health: current.health,
              serviceDetails: current.serviceDetails,
              outdated: current.outdatedServices,
              drift: current.drift,
              producerStates: current.producerStates,
              copies,
              displayCurrency: disp,
              runtime: current.runtime,
              balanceReaders,
              notOffered: current.notOffered,
              noLogs: lacks(GetLogs),
              noRemove,
            })}
          </div>
        </section>

        ${points.length ? renderPointsSection(points, current) : ""}

        ${renderAccountIDs(summary?.accounts)}
        ${current.fleet ? renderFleetSection(current.fleet) : ""}

        <div id="service-output" class="output dashboard-output"></div>
        </main>
        ${pageFoot()}
      </div>
    </div>
  `, wireDashboard);
  // What the last action said, or the log that is open.
  const place = document.querySelector("#service-output");
  if (output && place !== output) place?.replaceWith(output);
  alignReminderCells();
  void loadUsage();
}

// An action says at once what it did. Then the page reads what it changed.
const refresh = () => refreshState().catch((error) => showErrorToast(String(error)));
// The line stays on the page. The toast is what a screen reader reads, and what is seen
// when the line is below the window.
const sayError = (error: unknown) => {
  setOutput(String(error));
  showErrorToast(String(error));
};
const COMMANDS = "[data-server-commands]";
/** Every button that changes a service or one of its copies, wherever it is on the page. */
const serviceArea = (slug: string) => `[data-row-action]:not([data-row-action="logs"])[data-slug="${slug}"], [data-drift-action][data-slug="${slug}"]`;

function wireDashboard(page: ParentNode) {
  page.querySelector("#refresh")?.addEventListener("click", async () => {
    try {
      await refreshState(true);
      showInfoToast(t(lacks(RefreshDeployments) ? "main.dashboard.refreshedStored" : "main.dashboard.refreshed"));
    } catch (error) {
      showErrorToast(String(error));
    }
  });
  page.querySelector("#open-wizard-empty")?.addEventListener("click", openWizard);
  page.querySelectorAll<HTMLButtonElement>("[data-chart-days]").forEach((button) => {
    button.addEventListener("click", () => {
      chartDays = Number(button.dataset.chartDays) || 30;
      render();
    });
  });
  wireUsagePanel(page);
  wireIncomeExport(page);
  page.querySelectorAll<HTMLButtonElement>("[data-open-service]").forEach((button) => {
    button.addEventListener("click", () => {
      const slug = button.dataset.openService || "";
      openWizard(slug);
      if (!button.hasAttribute("data-fix-credentials")) return;
      // A container key can come before the login that reads the balance.
      const inputs = document.querySelectorAll<HTMLInputElement>(`[data-form-slug="${CSS.escape(slug)}"] [data-wizard-env]`);
      const fields = state?.collectorFields?.[slug];
      const login = [...inputs].find(input => fields?.some(field => field.key === input.dataset.wizardEnv)) ?? inputs[0];
      // The new page scrolls to the top on the next frame.
      requestAnimationFrame(() => {
        if (!login?.isConnected) return;
        login.focus({ preventScroll: true });
        login.scrollIntoView({ block: "center" });
      });
    });
  });
  page.querySelectorAll<HTMLButtonElement>("[data-drift-action]").forEach((button) => {
    button.addEventListener("click", () => runDriftAction(button.dataset.slug || "", button.dataset.driftAction || ""));
  });
  page.querySelectorAll<HTMLButtonElement>("[data-isolation-action]").forEach((button) => {
    button.addEventListener("click", runEnableIsolation);
  });
  page.querySelector<HTMLInputElement>("[data-server-commands-switch]")?.addEventListener("change", (event) => {
    const input = event.target as HTMLInputElement;
    const on = input.checked;
    void send(COMMANDS, () => SetServerCommands(on), refresh, (error) => {
      input.checked = !on;
      setOutput(t("main.serverCommands.switchFailed", {error: String(error)}));
      return refresh();
    }, { readAgain: loadAppState });
  });
  wireServerCommandsFirewall(page, {
    // Windows asks for the administrator, so this waits for the user.
    allow: () => new Promise((resolve, reject) => void send(COMMANDS, AllowServerCommandsThroughFirewall, resolve, reject)),
    refresh,
    setOutput,
    notice: (message) => showInfoToast({ scope: "Server commands", message }),
  });
  page.querySelectorAll<HTMLButtonElement>("[data-row-action]").forEach((button) => {
    button.addEventListener("click", () => {
      const slug = button.dataset.slug || "";
      const action = button.dataset.rowAction || "";
      const copy = Number(button.dataset.copy || "1");
      if (action === "logs") showLogs(slug, copy);
      else if (copy > 1) runCopyAction(slug, copy, action);
      else runServiceAction(slug, action);
    });
  });
  wireStateBackups(page);
  wireWalletDetails(page);
  page.querySelectorAll<HTMLButtonElement>("[data-reminder-action]").forEach((button) => {
    button.addEventListener("click", () => runReminderAction(button.dataset));
  });
  // Escape closes an open narrow-window More menu and gives the focus back to its summary.
  page.querySelector<HTMLElement>(".money-waiting")?.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") return;
    document.querySelectorAll<HTMLDetailsElement>(".mw-overflow[open]").forEach((details) => {
      details.open = false;
      const summary = details.querySelector<HTMLElement>("summary");
      if (summary && details.contains(document.activeElement)) summary.focus();
    });
  });
}

// The visit that the export form and its message belong to. Another one starts empty.
let exportOf = visit;
const incomeExportDraft = {
  start: "",
  end: "",
  currency: "",
  statusText: "",
  statusClass: "",
};

function sayIncomeExport(text: string, tone: string) {
  const status = document.querySelector<HTMLElement>("#income-export-status");
  if (!status) {
    // The page was left, and the form starts empty when it is opened again.
    if (tone === "text-err") showErrorToast(text);
    else showInfoToast(text);
    return;
  }
  Object.assign(incomeExportDraft, { statusText: text, statusClass: tone });
  status.className = tone ? `income-export-status ${tone}` : "income-export-status";
  status.textContent = text;
}

function wireIncomeExport(page: ParentNode) {
  const form = page.querySelector<HTMLFormElement>("#income-export-form");
  if (!form) return;
  const startInput = form.elements.namedItem("start") as HTMLInputElement | null;
  const endInput = form.elements.namedItem("end") as HTMLInputElement | null;
  const currencyInput = form.elements.namedItem("currency") as HTMLSelectElement | null;

  startInput?.addEventListener("input", () => {
    incomeExportDraft.start = startInput.value;
  });
  endInput?.addEventListener("input", () => {
    incomeExportDraft.end = endInput.value;
  });
  currencyInput?.addEventListener("change", () => {
    incomeExportDraft.currency = currencyInput.value;
  });

  form.addEventListener("click", (event) => {
    const button = (event.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-income-range]");
    if (!button || !startInput || !endInput) return;
    const today = new Date().toISOString().slice(0, 10);
    startInput.max = today;
    endInput.max = today;
    const thisYear = button.dataset.incomeRange === "this";
    const year = Number(today.slice(0, 4)) - (thisYear ? 0 : 1);
    startInput.value = `${year}-01-01`;
    endInput.value = thisYear ? today : `${year}-12-31`;
    incomeExportDraft.start = startInput.value;
    incomeExportDraft.end = endInput.value;
  });

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const start = incomeExportDraft.start = startInput?.value || "";
    const end = incomeExportDraft.end = endInput?.value || "";
    const currency = incomeExportDraft.currency = currencyInput?.value || "USD";
    sayIncomeExport("", "");
    // The window of the system that asks where to save stays open as long as the user likes.
    void send("#income-export-form", () => ExportIncomeCSV(start, end, currency), (savedPath) => {
      if (savedPath) sayIncomeExport(t("incomeExport.saved", { path: savedPath }), "text-ok");
    }, (error) => sayIncomeExport(String(error), "text-err"));
  });
}

// Open and the answer start at the same x on every Money waiting row, so Done,
// Snooze and Mute line up: each cell takes the width of the widest of its kind.
function alignReminderCells() {
  const list = document.querySelector<HTMLElement>(".money-waiting .attn-list");
  if (!list) return;
  for (const [cell, prop] of [[".mw-c-open", "--mw-open-w"], [".mw-c-answer", "--mw-answer-w"]]) {
    let widest = 0;
    list.querySelectorAll<HTMLElement>(`${cell} > .btn`).forEach((b) => { widest = Math.max(widest, b.offsetWidth); });
    if (widest) list.style.setProperty(prop, `${widest}px`);
  }
}

// Money waiting: Done, Snooze, Mute and Unmute, then redraw from the backend.
function runReminderAction({ slug = "", rule = "", reminderAction = "", occurrence = "", days = "0" }: DOMStringMap) {
  // All of the service: "All" answers for the other rows too.
  void send(`[data-reminder-action][data-slug="${slug}"]`, () => ReminderAction(slug, rule, reminderAction, occurrence, Number(days)), refresh, sayError, { readAgain: loadAppState });
}

// The "Back these up" card: confirm, undo, and the export form under a row.
function wireStateBackups(page: ParentNode) {
  // A form that is open keeps its place under its row in newer markup.
  for (const { dataset } of document.querySelectorAll<HTMLElement>(".backup-form[data-slug]")) {
    page.querySelector(`[data-backup-row="${dataset.slug}"]`)?.insertAdjacentHTML("afterend", backupExportForm(dataset.slug || ""));
  }
  page.querySelectorAll<HTMLButtonElement>("[data-backup-action]").forEach((button) => {
    button.addEventListener("click", () => {
      const slug = button.dataset.slug || "";
      const action = button.dataset.backupAction;
      const form = document.querySelector<HTMLFormElement>(backupForm(slug));
      if (action === "export") {
        if (form?.matches("[inert]")) return;
        if (form) {
          closeForm(backupForm(slug));
          render();
          return;
        }
        button.closest("[data-backup-row]")?.insertAdjacentHTML("afterend", backupExportForm(slug));
        wireBackupForm(slug);
        showLocks();
        return;
      }
      void send(`[data-backup-row="${slug}"]`, () => (action === "undo" ? UndoStateBackup(slug) : ConfirmStateBackup(slug)), refresh,
        (error) => showErrorToast(String(error)), { readAgain: loadAppState });
    });
  });
}

const backupForm = (slug: string) => `.backup-form[data-slug="${slug}"]`;

function wireBackupForm(slug: string) {
  const form = document.querySelector<HTMLFormElement>(backupForm(slug));
  if (!form) return;
  const secret = form.querySelector<HTMLInputElement>("input[name=secret]")!;
  const repeat = form.querySelector<HTMLInputElement>("input[name=secret_repeat]")!;
  secret.focus();
  // A public key is pasted, not typed, so it has no repeat field.
  form.addEventListener("change", (event) => {
    const target = event.target as HTMLInputElement;
    if (target.name !== "mode") return;
    const passphrase = target.value === "passphrase";
    repeat.hidden = !passphrase;
    repeat.required = passphrase;
    repeat.value = "";
  });
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const recipient = form.querySelector<HTMLInputElement>("input[name=mode]:checked")?.value === "recipient";
    // A typo here makes a file nobody can open, marked as a confirmed backup.
    if (!recipient && secret.value !== repeat.value) {
      showErrorToast(t("main.backup.passphrasesDiffer"));
      repeat.value = "";
      return;
    }
    const [value, again] = [secret.value, repeat.value];
    void send(backupForm(slug), () => ExportStateBackup(slug, recipient ? "" : value, recipient ? "" : again, recipient ? value : ""), (path) => {
      // No place was chosen: the form stays as it is.
      if (!path) return;
      closeForm(backupForm(slug));
      showInfoToast(t("main.backup.saved", {path}));
      return refresh();
    }, (error) => showErrorToast(String(error)), { say: t("main.backup.encrypting") });
  });
}

// The change against the day or the month before, as a caption under the amount.
function changeCaption(pct: number, period: "day" | "month") {
  if (!pct || !Number.isFinite(pct)) return period === "day" ? t("main.change.noneDay") : t("main.change.noneMonth");
  const args = {arrow: pct > 0 ? "▲" : "▼", pct: Math.abs(pct).toFixed(1)};
  return period === "day" ? t("main.change.day", args) : t("main.change.month", args);
}

function renderPointsSection(points: PointsBalance[], current: AppState) {
  const ended = discontinuedSlugs(current);
  const lastKnown = (slug: string) => {
    const date = ended.has(slug) ? lastKnownDate((current.earnings || []).find((record) => record.platform === slug)) : "";
    return date ? `<small>${ht("services.lastKnown", { date })}</small>` : "";
  };
  return `
    <section class="card points-panel">
      <div class="card-header">
        <div>
          <span class="card-title">${ht("main.points.title")}</span>
          <p class="muted compact-copy">${ht("main.points.help")}</p>
        </div>
      </div>
      <div class="earnings-breakdown">
        ${points.map((item) => `
          <div class="earning-chip points" title="${escapeHtml(formatNativeBalance(item.balance, item.currency))}">
            <span>${escapeHtml(item.name || item.platform)}</span>
            <strong>${escapeHtml(formatNativeBalance(item.balance, item.currency))}</strong>
            <small>${escapeHtml(item.currency)}</small>
            ${lastKnown(item.platform)}
          </div>
        `).join("")}
      </div>
    </section>
  `;
}

// token marks the reveal request that runs: an answer that arrives after another reveal or
// after the dashboard was left finds it gone and drops the phrase instead of drawing it.
let revealed: { slug: string; view: RevealView; timer: number | null; token?: object } | null = null;

export function hideRevealedSeed() {
  if (!revealed) return;
  if (revealed.timer !== null) window.clearTimeout(revealed.timer);
  if (revealed.view.kind === "shown") revealed.view.words.fill("");
  revealed = null;
}

// The dashboard's wallet line: the address's Copy button and the reveal. Called after
// every dashboard draw, so a redraw keeps a reveal that is still within its minute.
function wireWalletDetails(page: ParentNode) {
  wireWalletCopy(page);
  page.querySelectorAll<HTMLElement>("[data-wallet-reveal-slot]").forEach(drawReveal);
  if (revealed && !page.querySelector(revealSlot(revealed.slug))) hideRevealedSeed();
}

const revealSlot = (slug: string) => `[data-wallet-reveal-slot="${slug}"]`;

function drawReveal(slot: HTMLElement) {
  const slug = slot.dataset.walletRevealSlot || "";
  const name = serviceName(state, slug);
  const view: RevealView = revealed && revealed.slug === slug ? revealed.view : { kind: "idle" };
  slot.innerHTML = renderRevealPanel(slug, name, view);
  slot.querySelector("[data-wallet-reveal-start]")?.addEventListener("click", () => {
    hideRevealedSeed();
    revealed = { slug, view: { kind: "ask" }, timer: null };
    drawReveal(slot);
    slot.querySelector<HTMLInputElement>("[data-wallet-reveal-name]")?.focus();
  });
  slot.querySelector("[data-wallet-reveal-hide]")?.addEventListener("click", () => {
    hideRevealedSeed();
    drawReveal(slot);
  });
  const redraw = () => {
    const current = document.querySelector<HTMLElement>(revealSlot(slug));
    if (current) drawReveal(current);
  };
  const show = () => {
    const input = slot.querySelector<HTMLInputElement>("[data-wallet-reveal-name]");
    const typed = input?.value || "";
    // One request at a time, and none for an empty box: each try counts against
    // the three the backend allows in ten minutes.
    if (!typed.trim()) {
      input?.focus();
      return;
    }
    const token = {};
    revealed = { slug, view: { kind: "ask" }, timer: null, token };
    void send(revealSlot(slug), () => RevealWalletSeed(slug, typed), (phrase) => {
      if (revealed?.token !== token) {
        phraseWords(phrase).fill("");
        return;
      }
      hideRevealedSeed();
      const timer = window.setTimeout(() => {
        hideRevealedSeed();
        redraw();
      }, REVEAL_MS);
      revealed = { slug, view: { kind: "shown", words: phraseWords(phrase) }, timer };
      redraw();
    }, (error) => {
      if (revealed?.token !== token) return;
      revealed = { slug, view: { kind: "ask", error: String(error) }, timer: null };
      redraw();
      const again = document.querySelector<HTMLInputElement>(`${revealSlot(slug)} [data-wallet-reveal-name]`);
      if (!again) return;
      again.value = typed;
      again.focus();
    });
  };
  slot.querySelector("[data-wallet-reveal-show]")?.addEventListener("click", show);
  slot.querySelector<HTMLInputElement>("[data-wallet-reveal-name]")?.addEventListener("keydown", (event) => {
    // A held Enter on the button that opened this box repeats into it once it has
    // focus: only a fresh press, outside an IME composition, asks.
    if (event.key !== "Enter" || event.repeat || event.isComposing) return;
    event.preventDefault();
    show();
  });
}

// askAboutRemoval puts the two questions to the user: remove the service, and then
// separately, delete the data it saved. The second one names each volume and what it
// holds, because the data behind them - a node identity, a keystore - has no backup
// anywhere and cannot be recreated.
//
// When the plan cannot be read (the container is already gone, or the daemon is down)
// the removal still goes ahead, but only ever as the safe kind: nothing can say what
// the data is, so nothing is deleted.
//
// The plan comes back with the answers, so the line after the removal names what was
// really kept; null says it could not be read. cli is docker, podman, or "" when the
// runtime did not say, for the commands the texts give.
type RemovalAnswers = RemovalChoice & {plan: RemovalPlan | null; cli: string};

async function readRemoval(slug: string): Promise<{cli: string; plan: RemovalPlan | null}> {
  // Both at once: the row is locked until the slower one ends, not for one after the other.
  const [cli, plan] = await Promise.all([ContainerCLI(slug).catch(orWithout("")), PlanServiceRemoval(slug).catch(orWithout(null))]);
  return {cli, plan};
}

async function askAboutRemoval(slug: string, serviceName: string): Promise<RemovalAnswers | null> {
  // A plan that comes after the user left the page opens no question.
  const askedIn = visit;
  const {cli, plan} = await readRemoval(slug);
  sayMeanwhile(serviceArea(slug));
  if (visit !== askedIn) return null;
  if (!plan) {
    // The removal keeps any saved login (services.Manager.remove).
    return (await ask(`${t("main.service.removeConfirm", {name: serviceName})}\n\n${t("removal.loginStays")}`)) === "yes" ? {deleteData: false, allowCritical: false, plan: null, cli} : null;
  }
  if ((await ask(removeConfirmText(serviceName, plan, cli))) !== "yes") return null;
  const dataQuestion = deleteDataConfirmText(serviceName, plan);
  if (!dataQuestion) return {deleteData: false, allowCritical: false, plan, cli};
  return {...removalChoice(plan, (await ask(dataQuestion)) === "yes"), plan, cli};
}

// A log is read, never sent: it locks nothing.
function showLogs(slug: string, copy: number) {
  void logReads.read(() => (copy > 1 ? GetCopyLogs(slug, copy, 200) : GetLogs(slug, 200)), setLogs, sayError);
}

function runServiceAction(slug: string, action: string) {
  const name = serviceName(state, slug);
  const run = (write: () => Promise<unknown>, said: () => string) => void send(serviceArea(slug), write, async () => {
    setOutput(said());
    await refresh();
    setOutput(t("main.service.actionComplete", {slug, action}));
  }, sayError);
  if (action === "stop") run(() => StopService(slug), () => t("main.service.stopped", {slug}));
  if (action === "start") run(() => StartService(slug), () => t("main.service.started", {slug}));
  if (action === "collect") {
    void send(serviceArea(slug), () => CollectService(slug), (record) => {
      const message = record.errorKind === "transient"
        ? t("go.collectors.unmineable.readFailed", { provider: name })
        : record.error || t("main.service.collected", {amount: formatNativeBalance(record.balance, record.currency)});
      setOutput(message);
      if (record.error) showErrorToast({ scope: name, error: message });
      else showInfoToast({ scope: name, message });
      return refresh();
    }, sayError, { say: t("dockerguide.checking") });
  }
  if (action === "remove") {
    // The questions come first, and they read the plan: the row is locked for them too.
    void send(serviceArea(slug), async () => {
      const answers = await askAboutRemoval(slug, name);
      if (!answers) return null;
      sayMeanwhile(serviceArea(slug), t("removal.removing"));
      // The fingerprint of the plan the questions named: a service that changed
      // since is refused, so an answer never covers data it did not name. The
      // post-removal volume check and engine identity run on the same bound engine
      // connection under the same service lock before it is released.
      const names = answers.plan ? volumesToCheck(answers.plan) : [];
      const report = await RemoveServiceReport(slug, answers.deleteData, answers.allowCritical, answers.plan?.fingerprint ?? "", names, answers.plan !== null);
      return { answers, report };
    }, async (done) => {
      if (!done) return;
      const { answers, report } = done;
      const present: string[] | null = answers.plan && report?.checked ? (report.volumesPresent ?? []) : null;
      const say = (cli: string) => setOutput(removedText(slug, answers.plan, answers.deleteData, present, cli, report?.engine || ""));
      const cli = report?.cli || answers.cli;
      say(cli);
      if (!cli) void ContainerCLI(slug).catch(() => "").then((found) => { if (found) say(found); });
      await refresh();
    }, sayError, { say: t("dockerguide.checking") });
  }
}

// The two buttons on a "Needs fixing" row. Redeploy sends no credentials, no image and
// no copy count, so the deploy keeps the saved credentials, the image in use and the
// number of copies, and rebuilds the rest from the current catalog.
async function runDriftAction(slug: string, action: string) {
  const name = serviceName(state, slug);
  if (action === "redeploy") {
    const say = (kind: DeployStatus["kind"], text: string) => {
      driftDeploys[slug] = { kind, text };
      const panel = document.querySelector<HTMLElement>(`[data-drift-deploy-status="${slug}"]`);
      if (panel) panel.innerHTML = deployNotice(kind, text);
    };
    if ((await ask(t("main.drift.redeployConfirm", {name}))) !== "yes") {
      say("cancelled", t("main.deploy.nothingDeployed"));
      return;
    }
    void send(serviceArea(slug), () => runDeployWithStatus(t("main.drift.redeploying", {name}), say, async () => {
      await DeployService(slug, {}, null, null);
      return { kind: "ok", text: t("main.drift.redeployed", {name}) };
    }), (answer) => (answer.kind === "ok" ? refresh() : undefined), sayError);
    return;
  }
  if (action === "ignore") {
    void send(serviceArea(slug), () => IgnoreDrift(slug), () => {
      delete driftDeploys[slug];
      setOutput(t("main.drift.ignored", {name}));
      return refresh();
    }, sayError, { readAgain: loadAppState });
  }
}

// "Turn on isolation": the fence goes up, then each running earner is redeployed onto
// the fenced network with the credentials, image and copies it already has.
async function runEnableIsolation() {
  const names = offeredFence(state?.isolation, state)?.outside || [];
  if ((await ask(t("main.isolation.confirm", {n: names.length}))) !== "yes") return;
  setOutput(t("main.isolation.turningOn"));
  void send("[data-isolation-action]", EnableIsolation, (result) => {
    const failed = Object.entries(result.failed || {});
    const moved = result.moved || [];
    // The status after the moves, not the switch: the last check can find the fence
    // down, or Settings turned off meanwhile.
    const after = result.status;
    // The fence being up does not mean every service is behind it: say the fence is
    // applied, and name any service that did not move as still able to reach the LAN.
    const fence = {mode: after?.mode || t("main.isolation.unknown"), state: after?.state || t("main.isolation.unknown"), error: after?.error ?? ""};
    const head = after && after.mode === "on" && after.state === "applied"
      ? t("main.isolation.up")
      : after?.error ? t("main.isolation.notInPlaceError", fence) : t("main.isolation.notInPlace", fence);
    const movedList = moved.join(", ") || t("main.isolation.none");
    setOutput(failed.length
      ? t("main.isolation.movedSome", {head, moved: movedList, failed: failed.map(([slug, why]) => `${slug} (${why})`).join("; ")})
      : t("main.isolation.moved", {head, moved: movedList}));
    return refresh();
  }, sayError);
}

// Stop and Start on copy n (2 and up) of a service. Copy 1 is the service and goes
// through runServiceAction.
function runCopyAction(slug: string, n: number, action: string) {
  void send(serviceArea(slug), () => (action === "stop" ? StopServiceCopy(slug, n) : StartServiceCopy(slug, n)), () => {
    setOutput(action === "stop" ? t("main.copy.stopped", {slug, n}) : t("main.copy.started", {slug, n}));
    return refresh();
  }, sayError);
}

function setOutput(value: string) {
  const out = document.querySelector<HTMLElement>("#service-output");
  if (!out) return;
  out.classList.remove("output-logs", "log-wrap");
  out.textContent = value;
}

const logWrapKey = "cashpilot-log-wrap";

// Read once from storage, then kept here: a webview that refuses to read or
// write storage still shows logs and still honours the toggle.
let logWrap: boolean | null = null;

function logWrapOn(): boolean {
  if (logWrap === null) {
    try {
      logWrap = localStorage.getItem(logWrapKey) === "1";
    } catch {
      logWrap = false;
    }
  }
  return logWrap;
}

// A log goes into the same box as action messages, one entry per line.
function setLogs(value: string) {
  const out = document.querySelector<HTMLElement>("#service-output");
  if (!out) return;
  const wrap = logWrapOn();
  out.innerHTML = renderLogLines(value || t("logs.empty"), new Date(), wrap);
  out.classList.add("output-logs");
  out.classList.toggle("log-wrap", wrap);
  out.querySelector<HTMLButtonElement>("[data-log-wrap]")?.addEventListener("click", (event) => {
    const on = !out.classList.contains("log-wrap");
    logWrap = on;
    try {
      localStorage.setItem(logWrapKey, on ? "1" : "0");
    } catch {
      // kept in memory
    }
    out.classList.toggle("log-wrap", on);
    (event.currentTarget as HTMLButtonElement).setAttribute("aria-pressed", String(on));
    out.scrollTop = out.scrollHeight;
  });
  out.scrollTop = out.scrollHeight;
}
