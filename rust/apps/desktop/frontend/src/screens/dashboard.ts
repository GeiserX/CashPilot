// The Dashboard: the earnings, the services running here and their actions, usage,
// reminders, backups and the wallet details.
import { NotReady, AllowServerCommandsThroughFirewall, CollectService, ConfirmStateBackup, ContainerCLI, DeployService, EnableIsolation, ExportIncomeCSV, ExportStateBackup, GetCopyLogs, GetLogs, GetUsage, IgnoreDrift, PlanServiceRemoval, ReminderAction, RemoveServiceReport, RevealWalletSeed, SetServerCommands, StartService, StartServiceCopy, StopService, StopServiceCopy, UndoStateBackup, orWithout } from "../bridge/app";
import { ask } from "../app/ask";
import { openWizard, render } from "../app/hooks";
import { refreshState } from "../app/refresh";
import { maybeResetScroll, pageFoot, pageHead, root, topbar, wireShellNav } from "../app/shell";
import { activeView, onceHere, Reads, state } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { wireWalletCopy } from "../app/wallet_copy";
import { attentionItems, renderAttention } from "../render/attention";
import { backupExportForm, renderStateBackups } from "../render/backups";
import { renderEarningsBars } from "../render/chart";
import { deployNotice, type DeployStatus, runDeployWithStatus } from "../render/deploy_consent";
import { renderFenceStatusLine } from "../render/fence_status";
import { renderAccountIDs, renderFleetSection } from "../render/fleet";
import { escapeHtml, formatBalance } from "../render/format";
import { ht, t } from "../render/i18n";
import { renderIncomeExport } from "../render/income_export";
import { renderLogLines } from "../render/logs";
import { renderJoinedBanner } from "../render/mode";
import { renderReminders, withReminders } from "../render/reminders";
import { deleteDataConfirmText, type RemovalChoice, removalChoice, removeConfirmText, removedText, volumesToCheck } from "../render/removal";
import { renderServerCommands } from "../render/server_commands";
import { wireServerCommandsFirewall } from "../render/server_commands_wire";
import { renderServicesTable } from "../render/services";
import { stallItems } from "../render/stall";
import { renderStallServerNote } from "../render/stall_server";
import { allTimeNote, totalCaption, totalText } from "../render/total";
import { renderUsagePanel } from "../render/usage";
import { phraseWords, renderRevealPanel, type RevealView } from "../render/wallet";
import type { AppState, PointsBalance, RemovalPlan, Service, UsageView } from "../wails";

let selectedService: Service | null = null;

const driftDeploys: Record<string, DeployStatus> = {};

// The dashboard chart's window: the web console opens on 7 days.
let chartDays = 7;

// The usage graphs under it share chartDays. usageContainer is the picked
// container, "" for all of them; usageView is the last answer, kept so a
// dashboard re-render does not blank the charts while the next one loads.
let usageContainer = "";

let usageView: UsageView | null = null;

const usageReads = new Reads();
// The log box shows one log: the one that was asked for last.
const logReads = new Reads();

// Fetch the usage graphs for the current window and container and redraw only
// their panel, so a slow answer never re-renders the dashboard under the user.
// A stale answer (the window or the pick changed meanwhile) is dropped.
async function loadUsage() {
  try {
    const view = await usageReads.ask(() => GetUsage(chartDays, usageContainer));
    if (!view) return;
    usageView = view.value;
    usageContainer = view.value.container;
  } catch (error) {
    // The app is still starting or the store is busy: keep what is drawn.
    const empty = document.querySelector<HTMLDivElement>("#usage-panel");
    if (error instanceof NotReady && empty) empty.innerHTML = `<div class="chart-empty" role="status" data-not-ready><span>${escapeHtml(error.message)}</span></div>`;
    return;
  }
  const panel = document.querySelector<HTMLDivElement>("#usage-panel");
  if (!panel) return;
  panel.innerHTML = renderUsagePanel(usageView);
  wireUsagePanel();
}

function wireUsagePanel() {
  document.querySelector<HTMLSelectElement>("#usage-container")?.addEventListener("change", (event) => {
    usageContainer = (event.target as HTMLSelectElement).value;
    void loadUsage();
  });
}

export function renderDashboard(current: AppState) {
  const services = current.services || [];
  const deployments = current.deployments || [];
  const earnings = current.earnings || [];
  const summary = current.summary;
  const disp = summary?.displayCurrency || current.config.displayCurrency || "USD";
  const copies = current.copies || {};
  const containers = [...deployments, ...Object.values(copies).flat()];
  const upCount = containers.filter((item) => item.status === "running").length;
  const points = summary?.points || [];
  const completedDriftDeploys = Object.entries(driftDeploys)
    .filter(([slug, result]) => result.kind === "ok" && !current.drift?.[slug]?.length)
    .map(([, result]) => result);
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
    balanceReaders: current.balanceReaders,
    inUse: current,
    isolation: current.isolation,
  }).concat(stallItems(current.stalls)), current.reminders);

  root.innerHTML = `
    <div class="app-layout">
      <div class="main-content">
        ${topbar("dashboard", current)}
        <main class="page-content">
        ${pageHead(t("main.dashboard.title"), `
          <button class="btn btn-ghost btn-sm" id="refresh">${ht("main.dashboard.refresh")}</button>
        `)}
        ${current.pairing ? renderJoinedBanner(current.pairing) : ""}
        ${current.serverCommands ? renderServerCommands(current.serverCommands) : ""}
        <!-- The money first and largest; the container count sits at the far
             end, smaller, because it answers a different question. -->
        <section class="stats-grid money-strip" aria-label="${ht("main.dashboard.earningsLabel")}">
          <div class="stat-card stat-card-balance">
            <div class="stat-label">${ht("main.dashboard.balance")}</div>
            <div class="stat-value">${escapeHtml(totalText(summary, disp))}</div>
            <div class="stat-note">${escapeHtml(totalCaption(summary))}</div>
            ${allTimeNote(summary, disp) ? `<div class="stat-note">${escapeHtml(allTimeNote(summary, disp))}</div>` : ""}
          </div>
          <div class="stat-card">
            <div class="stat-label">${ht("main.dashboard.today")}</div>
            <div class="stat-value">${escapeHtml(formatBalance(summary?.today ?? 0, disp))}</div>
            <div class="stat-change">${escapeHtml(changeCaption(summary?.todayChange ?? 0, "day"))}</div>
          </div>
          <div class="stat-card">
            <div class="stat-label">${ht("main.dashboard.month")}</div>
            <div class="stat-value">${escapeHtml(formatBalance(summary?.month ?? 0, disp))}</div>
            <div class="stat-change">${escapeHtml(summary?.monthChange ? changeCaption(summary.monthChange, "month") : t("main.dashboard.soFarThisMonth"))}</div>
          </div>
          <div class="stat-card stat-card-ops">
            <div class="stat-label">${ht("main.dashboard.containersUp")}</div>
            <div class="stat-value">${upCount}${containers.length !== upCount ? ` <span class="stat-qual">${ht("main.dashboard.ofTotal", {total: containers.length})}</span>` : ""}</div>
          </div>
        </section>

        ${renderFenceStatusLine(current.isolation, current.runtime)}
        ${renderAttention(attention, upCount, containers.length, completedDriftDeploys, current)}
        ${renderStallServerNote(current.stallsServer)}

        ${renderReminders(current.reminders, current.services, current)}

        ${renderStateBackups(current.stateBackups)}

        <section class="earnings" aria-labelledby="earnings-title">
          <div class="block-head">
            <h2 class="block-title" id="earnings-title">${ht("main.dashboard.earnedPerDay")}</h2>
            <div class="tab-strip">
              ${[7, 30].map((days) => `<button class="tab-btn ${chartDays === days ? "active" : ""}" data-chart-days="${days}">${ht("main.dashboard.days", {days})}</button>`).join("")}
            </div>
          </div>
          ${renderEarningsBars(summary?.daily || [], disp, chartDays)}
        </section>

        ${renderIncomeExport({
          today: new Date().toISOString().slice(0, 10),
          fiatCurrencies: summary?.fiatCurrencies,
          displayCurrency: disp,
          start: incomeExportDraft.start,
          end: incomeExportDraft.end,
          currency: incomeExportDraft.currency,
          pending: incomeExportDraft.pending,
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
              balanceReaders: current.balanceReaders,
            })}
          </div>
        </section>

        ${points.length ? renderPointsSection(points) : ""}

        ${renderAccountIDs(summary?.accounts)}
        ${current.fleet ? renderFleetSection(current.fleet) : ""}

        <div id="service-output" class="output dashboard-output"></div>
        </main>
        ${pageFoot()}
      </div>
    </div>
  `;
  wireShellNav();
  maybeResetScroll();

  document.querySelector("#refresh")?.addEventListener("click", async () => {
    try {
      await refreshState(true);
      showInfoToast(t("main.dashboard.refreshed"));
    } catch (error) {
      showErrorToast(String(error));
    }
  });
  document.querySelector("#open-wizard-empty")?.addEventListener("click", openWizard);
  document.querySelectorAll<HTMLButtonElement>("[data-chart-days]").forEach((button) => {
    button.addEventListener("click", () => {
      chartDays = Number(button.dataset.chartDays) || 30;
      render();
    });
  });
  wireUsagePanel();
  void loadUsage();
  wireIncomeExport();
  document.querySelectorAll<HTMLButtonElement>("[data-open-service]").forEach((button) => {
    button.addEventListener("click", () => openWizard(button.dataset.openService || ""));
  });
  document.querySelectorAll<HTMLButtonElement>("[data-drift-action]").forEach((button) => {
    button.addEventListener("click", () => void runDriftAction(button.dataset.slug || "", button.dataset.driftAction || ""));
  });
  document.querySelectorAll<HTMLButtonElement>("[data-isolation-action]").forEach((button) => {
    button.addEventListener("click", () => void runEnableIsolation());
  });
  document.querySelector<HTMLInputElement>("[data-server-commands-switch]")?.addEventListener("change", (event) => {
    const on = (event.target as HTMLInputElement).checked;
    void SetServerCommands(on).then(() => refreshState(), (error) => setOutput(t("main.serverCommands.switchFailed", {error: String(error)})));
  });
  wireServerCommandsFirewall(document, {
    allow: AllowServerCommandsThroughFirewall,
    refresh: refreshState,
    setOutput,
    notice: (message) => showInfoToast({ scope: "Server commands", message }),
  });
  document.querySelectorAll<HTMLButtonElement>("[data-row-action]").forEach((button) => {
    button.addEventListener("click", () => {
      const slug = button.dataset.slug || "";
      const action = button.dataset.rowAction || "";
      const copy = Number(button.dataset.copy || "1");
      void (copy > 1 ? runCopyAction(slug, copy, action) : runServiceAction(slug, action));
    });
  });
  wireStateBackups();
  wireWalletDetails();
  document.querySelectorAll<HTMLButtonElement>("[data-reminder-action]").forEach((button) => {
    button.addEventListener("click", () => void runReminderAction(button.dataset));
  });
  alignReminderCells();
  // Escape closes an open narrow-window More menu and gives the focus back to its summary.
  document.querySelector<HTMLElement>(".money-waiting")?.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") return;
    document.querySelectorAll<HTMLDetailsElement>(".mw-overflow[open]").forEach((details) => {
      details.open = false;
      const summary = details.querySelector<HTMLElement>("summary");
      if (summary && details.contains(document.activeElement)) summary.focus();
    });
  });
}

const incomeExportDraft = {
  start: "",
  end: "",
  currency: "",
  pending: false,
  statusText: "",
  statusClass: "",
};

function syncIncomeExportDOM() {
  const submit = document.querySelector<HTMLButtonElement>("#income-export-submit");
  if (submit) submit.disabled = incomeExportDraft.pending;
  const status = document.querySelector<HTMLElement>("#income-export-status");
  if (status) {
    status.className = incomeExportDraft.statusClass
      ? `income-export-status ${incomeExportDraft.statusClass}`
      : "income-export-status";
    status.textContent = incomeExportDraft.statusText;
  }
}

function wireIncomeExport() {
  const form = document.querySelector<HTMLFormElement>("#income-export-form");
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

  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (incomeExportDraft.pending) return;
    incomeExportDraft.start = startInput?.value || "";
    incomeExportDraft.end = endInput?.value || "";
    incomeExportDraft.currency = currencyInput?.value || "USD";
    incomeExportDraft.pending = true;
    incomeExportDraft.statusText = "";
    incomeExportDraft.statusClass = "";
    syncIncomeExportDOM();
    try {
      const savedPath = await ExportIncomeCSV(
        incomeExportDraft.start,
        incomeExportDraft.end,
        incomeExportDraft.currency,
      );
      if (savedPath) {
        incomeExportDraft.statusClass = "text-ok";
        incomeExportDraft.statusText = t("incomeExport.saved", { path: savedPath });
      }
    } catch (error) {
      incomeExportDraft.statusClass = "text-err";
      incomeExportDraft.statusText = String(error);
    } finally {
      incomeExportDraft.pending = false;
      syncIncomeExportDOM();
    }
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
async function runReminderAction(data: DOMStringMap) {
  try {
    await ReminderAction(data.slug || "", data.rule || "", data.reminderAction || "", data.occurrence || "", Number(data.days || "0"));
    await refreshState();
  } catch (error) {
    setOutput(String(error));
  }
}

// The "Back these up" card: confirm, undo, and the export form under a row.
function wireStateBackups() {
  document.querySelectorAll<HTMLButtonElement>("[data-backup-action]").forEach((button) => {
    button.addEventListener("click", async () => {
      const slug = button.dataset.slug || "";
      const action = button.dataset.backupAction;
      if (action === "export") {
        const row = button.closest<HTMLElement>("[data-backup-row]");
        const next = row?.nextElementSibling;
        if (next?.classList.contains("backup-form")) {
          next.remove();
          return;
        }
        row?.insertAdjacentHTML("afterend", backupExportForm(slug));
        wireBackupForm(row?.nextElementSibling as HTMLFormElement);
        return;
      }
      try {
        await (action === "undo" ? UndoStateBackup(slug) : ConfirmStateBackup(slug));
        await refreshState();
      } catch (error) {
        showErrorToast(String(error));
      }
    });
  });
}

function wireBackupForm(form: HTMLFormElement | null) {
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
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const recipient = form.querySelector<HTMLInputElement>("input[name=mode]:checked")?.value === "recipient";
    // A typo here makes a file nobody can open, marked as a confirmed backup.
    if (!recipient && secret.value !== repeat.value) {
      showErrorToast(t("main.backup.passphrasesDiffer"));
      repeat.value = "";
      return;
    }
    const value = secret.value;
    const again = repeat.value;
    secret.value = "";
    repeat.value = "";
    const button = form.querySelector<HTMLButtonElement>("button[type=submit]")!;
    button.disabled = true;
    button.textContent = t("main.backup.encrypting");
    try {
      const path = await ExportStateBackup(form.dataset.slug || "", recipient ? "" : value, recipient ? "" : again, recipient ? value : "");
      if (path) {
        showInfoToast(t("main.backup.saved", {path}));
        await refreshState();
        return;
      }
    } catch (error) {
      showErrorToast(String(error));
    }
    button.disabled = false;
    button.textContent = t("main.backup.encryptAndSave");
  });
}

// The change against the day or the month before, as a caption under the amount.
function changeCaption(pct: number, period: "day" | "month") {
  if (!pct || !Number.isFinite(pct)) return period === "day" ? t("main.change.noneDay") : t("main.change.noneMonth");
  const args = {arrow: pct > 0 ? "▲" : "▼", pct: Math.abs(pct).toFixed(1)};
  return period === "day" ? t("main.change.day", args) : t("main.change.month", args);
}

function renderPointsSection(points: PointsBalance[]) {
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
          <div class="earning-chip points" title="${escapeHtml(formatBalance(item.balance, item.currency))}">
            <span>${escapeHtml(item.name || item.platform)}</span>
            <strong>${escapeHtml(formatBalance(item.balance, item.currency))}</strong>
            <small>${escapeHtml(item.currency)}</small>
          </div>
        `).join("")}
      </div>
    </section>
  `;
}

// token marks the reveal request a busy view waits on: an answer that arrives
// after a Cancel, another reveal or leaving the dashboard finds it gone and drops
// the phrase instead of drawing it.
let revealed: { slug: string; view: RevealView; timer: number | null; token?: object } | null = null;

const REVEAL_MS = 60_000;

export function hideRevealedSeed() {
  if (!revealed) return;
  if (revealed.timer !== null) window.clearTimeout(revealed.timer);
  if (revealed.view.kind === "shown") revealed.view.words.fill("");
  revealed = null;
}

// The dashboard's wallet line: the address's Copy button and the reveal. Called after
// every dashboard draw, so a redraw keeps a reveal that is still within its minute.
function wireWalletDetails() {
  wireWalletCopy(document);
  document.querySelectorAll<HTMLElement>("[data-wallet-reveal-slot]").forEach((slot) => drawReveal(slot));
  if (revealed && !document.querySelector(`[data-wallet-reveal-slot="${revealed.slug}"]`)) hideRevealedSeed();
}

function drawReveal(slot: HTMLElement) {
  const slug = slot.dataset.walletRevealSlot || "";
  const name = state?.services?.find((service) => service.slug === slug)?.name || slug;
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
  const show = async () => {
    // One request at a time, and none for an empty box: each try counts against
    // the three the backend allows in ten minutes.
    if (revealed?.slug === slug && revealed.view.kind === "ask" && revealed.view.busy) return;
    const input = slot.querySelector<HTMLInputElement>("[data-wallet-reveal-name]");
    const typed = input?.value || "";
    if (!typed.trim()) {
      input?.focus();
      return;
    }
    const token = {};
    revealed = { slug, view: { kind: "ask", busy: true }, timer: null, token };
    drawReveal(slot);
    const stale = () => revealed?.token !== token || activeView !== "dashboard";
    try {
      const phrase = await RevealWalletSeed(slug, typed);
      if (stale()) {
        phraseWords(phrase).fill("");
        return;
      }
      hideRevealedSeed();
      const timer = window.setTimeout(() => {
        hideRevealedSeed();
        const current = document.querySelector<HTMLElement>(`[data-wallet-reveal-slot="${slug}"]`);
        if (current) drawReveal(current);
      }, REVEAL_MS);
      revealed = { slug, view: { kind: "shown", words: phraseWords(phrase) }, timer };
    } catch (error) {
      if (stale()) return;
      revealed = { slug, view: { kind: "ask", error: String(error) }, timer: null };
    }
    const current = document.querySelector<HTMLElement>(`[data-wallet-reveal-slot="${slug}"]`);
    if (current) drawReveal(current);
  };
  slot.querySelector("[data-wallet-reveal-show]")?.addEventListener("click", () => void show());
  slot.querySelector<HTMLInputElement>("[data-wallet-reveal-name]")?.addEventListener("keydown", (event) => {
    // A held Enter on the button that opened this box repeats into it once it has
    // focus: only a fresh press, outside an IME composition, asks.
    if (event.key !== "Enter" || event.repeat || event.isComposing) return;
    event.preventDefault();
    void show();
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

async function askAboutRemoval(slug: string, serviceName: string, here: () => boolean): Promise<RemovalAnswers | null> {
  const cli = await ContainerCLI(slug).catch(orWithout(""));
  let plan: RemovalPlan;
  try {
    plan = await PlanServiceRemoval(slug);
  } catch (error) {
    if (error instanceof NotReady) throw error;
    if (!here()) return null;
    // The removal keeps any saved login (services.Manager.remove).
    return (await ask(`${t("main.service.removeConfirm", {name: serviceName})}\n\n${t("removal.loginStays")}`)) === "yes" ? {deleteData: false, allowCritical: false, plan: null, cli} : null;
  }
  if (!here() || (await ask(removeConfirmText(serviceName, plan, cli))) !== "yes") return null;
  const dataQuestion = deleteDataConfirmText(serviceName, plan);
  if (!dataQuestion) return {deleteData: false, allowCritical: false, plan, cli};
  return {...removalChoice(plan, (await ask(dataQuestion)) === "yes"), plan, cli};
}

async function runServiceAction(slug: string, action: string) {
  selectedService = state?.services.find((svc) => svc.slug === slug) || null;
  try {
    let removal: RemovalAnswers | null = null;
    if (action === "remove") {
      const name = selectedService?.name || slug;
      removal = await onceHere(`remove ${slug}`, (here) => askAboutRemoval(slug, name, here));
      if (!removal) return;
    }
    if (action === "collect") {
      const record = await CollectService(slug);
      await refreshState();
      setOutput(record.error ? record.error : t("main.service.collected", {amount: formatBalance(record.balance, record.currency)}));
      return;
    }
    if (action === "logs") {
      const log = await logReads.ask(() => GetLogs(slug, 200));
      if (log) setLogs(log.value);
      return;
    }
    if (action === "stop") {
      await StopService(slug);
      setOutput(t("main.service.stopped", {slug}));
    }
    if (action === "start") {
      await StartService(slug);
      setOutput(t("main.service.started", {slug}));
    }
    if (action === "remove" && removal) {
      // The fingerprint of the plan the questions named: a service that changed
      // since is refused, so an answer never covers data it did not name. The
      // post-removal volume check and engine identity run on the same bound engine
      // connection under the same service lock before it is released.
      const names = removal.plan ? volumesToCheck(removal.plan) : [];
      const report = await RemoveServiceReport(slug, removal.deleteData, removal.allowCritical, removal.plan?.fingerprint ?? "", names, removal.plan !== null);
      const present: string[] | null = removal.plan && report?.checked ? (report.volumesPresent ?? []) : null;
      // Refresh first, then write the message. The generic "complete" line below used
      // to land on top of this one, so the user never got to read which of the two
      // removals actually happened - the one fact they need after an irreversible act.
      await refreshState();
      const cli = report?.cli || removal.cli || await ContainerCLI(slug).catch(() => "");
      const engine = report?.engine || "";
      setOutput(removedText(slug, removal.plan, removal.deleteData, present, cli, engine));
      return;
    }
    await refreshState();
    setOutput(t("main.service.actionComplete", {slug, action}));
  } catch (error) {
    setOutput(String(error));
  }
}

// The two buttons on a "Needs fixing" row. Redeploy sends no credentials, no image and
// no copy count, so the deploy keeps the saved credentials, the image in use and the
// number of copies, and rebuilds the rest from the current catalog.
async function runDriftAction(slug: string, action: string) {
  const name = state?.services.find((svc) => svc.slug === slug)?.name || slug;
  if (driftDeploys[slug]?.kind === "busy") return;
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
    const answer = await runDeployWithStatus(t("main.drift.redeploying", {name}), say, async () => {
      await DeployService(slug, {}, null, null);
      return { kind: "ok", text: t("main.drift.redeployed", {name}) };
    });
    if (answer.kind === "ok") await refreshState().catch(() => undefined);
    return;
  }
  if (action === "ignore") {
    try {
      await IgnoreDrift(slug);
      delete driftDeploys[slug];
      await refreshState();
      setOutput(t("main.drift.ignored", {name}));
    } catch (error) {
      setOutput(String(error));
    }
  }
}

// "Turn on isolation": the fence goes up, then each running earner is redeployed onto
// the fenced network with the credentials, image and copies it already has.
async function runEnableIsolation() {
  const names = state?.isolation?.outside || [];
  if ((await ask(t("main.isolation.confirm", {n: names.length}))) !== "yes") return;
  try {
    setOutput(t("main.isolation.turningOn"));
    const result = await EnableIsolation();
    await refreshState();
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
  } catch (error) {
    setOutput(String(error));
  }
}

// Logs, Stop and Start on copy n (2 and up) of a service. Copy 1 is the service and
// goes through runServiceAction.
async function runCopyAction(slug: string, n: number, action: string) {
  try {
    if (action === "logs") {
      const log = await logReads.ask(() => GetCopyLogs(slug, n, 200));
      if (log) setLogs(log.value);
      return;
    }
    if (action === "stop") await StopServiceCopy(slug, n);
    if (action === "start") await StartServiceCopy(slug, n);
    await refreshState();
    setOutput(action === "stop" ? t("main.copy.stopped", {slug, n}) : t("main.copy.started", {slug, n}));
  } catch (error) {
    setOutput(String(error));
  }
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
