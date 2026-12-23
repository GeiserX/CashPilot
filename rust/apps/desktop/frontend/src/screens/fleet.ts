// The Fleet page: the workers and phones that report here, how they reach this
// computer, and the proxies.
import { AddFleetDevice, AddProxyList, CheckProxyList, CommandWorkerCopy, ContainerCLI, DeleteProxy, DeployProxiedCopy, GetFleetState, GetProxiesState, RemoveFleetDevice, RemoveProxiedCopy, ResetProxyUsage, SaveProxy, StartProxiedCopy, StopProxiedCopy, TestProxy, orWithout } from "../bridge/app";
import { ask } from "../app/ask";
import { readAcks } from "../app/dom";
import { loadAppState, render } from "../app/hooks";
import { copySecret } from "../app/secret_copy";
import { maybeResetScroll, pageFoot, pageHead, renderNotReady, root, topbar, wireShellNav } from "../app/shell";
import { activeView, drewDocker, onceHere, Reads, state } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { keepFormDrafts } from "../app/form_drafts";
import { deployNotice, type DeployStatus, runDeployWithStatus } from "../render/deploy_consent";
import { fleetDeviceMeta } from "../render/fleet";
import { renderFleetConnect } from "../render/fleet_reach";
import { renderFleetSnippets } from "../render/fleet_snippets";
import { escapeHtml } from "../render/format";
import { ht, t } from "../render/i18n";
import { renderThisLine, thisLineHolder } from "../render/ipquality";
import { minerRows, minersToDraw, minerTick, renderMiners, tickGate, watchesMiners } from "../render/miners";
import { keepsLiveProxyEditor, openProxyPasting, proxyListAddDone, proxyListAddInput, proxyListAddStarted, proxyListCheckDone, proxyListCheckFailed, proxyListEdited, type ProxyListInput, proxyListFileRefusal, proxyListValuesFrom, type ProxyPasting, proxyPastingForRedraw, proxyValuesFrom, renderProxiesSection, renderProxyListPreview, sameProxyListInput } from "../render/proxies";
import { proxiedCopyPlan, removeConfirmText, removedText } from "../render/removal";
import { copyCommandQuestion, workerCopiesSection } from "../render/workercopies";
import type { AppState, FleetState, MinerSnapshot, ProxiesState, ProxyView } from "../wails";

let proxyDeployStatus: DeployStatus | undefined;

// The proxy open in the Fleet page's editor ("new" for the add form), and the last
// proxies state, kept so the editor can find the proxy it edits.
let proxyEditing: ProxyView | "new" | null = null;

let proxiesState: ProxiesState | null = null;

// The open Add many proxies box, its last Check the list and what that check was sent,
// or null when it is closed. The pasted text lives in the box's form, which a redraw
// carries over, and in the check it was sent with.
let proxyPasting: ProxyPasting | null = null;
// Raised on every change to the paste box (an edit, a picked file, the box opened or
// closed), so a file read that a later change overtook is dropped.
let pasteRevision = 0;
// Numbers each Add of a pasted list, so the one that ends changes only its own box.
let pasteAddRuns = 0;
// The Checks of the open box. Closing it ends them.
const checkReads = new Reads();

function metricCard(label: string, value: string, caption: string) {
  return `
    <div class="stat-card">
      <div class="stat-label">${escapeHtml(label)}</div>
      <div class="stat-value">${escapeHtml(value)}</div>
      <div class="stat-note">${escapeHtml(caption)}</div>
    </div>
  `;
}

// Fleet's forms whose fields a redraw keeps (app/form_drafts.ts): Add Worker and the
// Run a copy choices with their consent ticks. The proxy editor and the paste box
// keep their own live forms.
const FLEET_FORMS = ".fleet-form, [data-proxy-ack-for]";

// The devices and the proxies are read apart: a refresh after an action reads only the
// proxies, and must not hold back the devices of a page draw.
const fleetReads = new Reads();
const proxyReads = new Reads();

export async function renderFleet() {
  const newest = fleetReads.begin();
  const counts = () => newest() && activeView === "fleet";
  let fleet: FleetState;
  try {
    fleet = await GetFleetState();
  } catch (error) {
    if (!counts() || renderNotReady("fleet", t("main.fleet.title"), error)) return;
    showErrorToast({scope: "fleet", error: String(error)});
    return;
  }
  if (!counts()) return;
  // Null when a newer read of the proxies took over: its answer is there, or comes.
  let proxies: {value: ProxiesState | null} | null;
  try {
    proxies = await proxyReads.ask(GetProxiesState);
  } catch (error) {
    proxies = {value: null};
    if (counts()) showErrorToast({scope: "proxies", error: String(error)});
  }
  if (!state || !counts()) return;
  // Not before: a stale draw must not replace the state wireProxies opens editors from.
  if (proxies) proxiesState = proxies.value;
  drewDocker(state.runtime);
  // The open proxy editor's typed values live only in the DOM; see keepsLiveProxyEditor.
  const liveEditor = document.querySelector<HTMLFormElement>("[data-proxy-editor]");
  const livePaste = document.querySelector<HTMLFormElement>("[data-proxy-list-form]");
  proxyPasting = proxyPastingForRedraw(proxyPasting, livePaste !== null);
  const shownMiners = minersToDraw(fleetMinersLast, fleet);
  // What the owner typed or picked in Fleet's forms (Add Worker, Run a copy) and the
  // focus survive the redraw. Leaving Fleet drew no form, so nothing is kept then.
  const restoreForms = keepFormDrafts(root, FLEET_FORMS);
  root.innerHTML = `
    <div class="app-layout">
      <div class="main-content">
        ${topbar("fleet", state)}
        <main class="page-content">
          ${pageHead(t("main.fleet.title"))}
          <section class="stats-grid">
            ${metricCard(t("main.fleet.workers"), `${fleet.workers}`, t("main.fleet.workersCaption"))}
            ${metricCard(t("main.fleet.mobiles"), `${fleet.mobiles}`, t("main.fleet.mobilesCaption"))}
            ${metricCard(t("main.fleet.online"), `${fleet.online}`, t("main.fleet.onlineCaption"))}
            ${metricCard(t("main.fleet.services"), `${fleet.services}`, t("main.fleet.servicesCaption"))}
          </section>

          <section class="card">
            <div class="card-header">
              <span class="card-title">${ht("main.fleet.add.title")}</span>
            </div>
            ${renderFleetConnect(fleet, renderFleetSnippets(fleet))}
            <div class="fleet-form">
              <input id="fleet-name" placeholder="${ht("main.fleet.add.name")}" />
              <select id="fleet-kind">
                <option value="worker">${ht("main.fleet.add.worker")}</option>
                <option value="mobile">${ht("main.fleet.add.mobile")}</option>
              </select>
              <input id="fleet-endpoint" placeholder="${ht("main.fleet.add.endpoint")}" />
              <input id="fleet-services" placeholder="${ht("main.fleet.add.services")}" />
              <button class="primary compact-btn" id="add-fleet-device">${ht("main.fleet.add.register")}</button>
            </div>
          </section>

          <section class="card">
            <div class="card-header">
              <span class="card-title">${ht("main.fleet.devices")}</span>
            </div>
            <div class="fleet-list">
              ${fleet.devices.map((device) => renderFleetDevice(device, shownMiners?.[String(device.id)], device.id === 0 ? thisLineHolder(fleet.thisLine) : "") + (device.kind === "worker" ? workerCopiesSection(device.id, fleet.workerCommands?.[String(device.id)]) : "")).join("")}
            </div>
          </section>

          ${proxiesState ? renderProxiesSection(proxiesState, proxyEditing, proxyDeployStatus, state.runtime, proxyPasting) : ""}
        </main>
        ${pageFoot()}
      </div>
    </div>
  `;
  wireShellNav();
  maybeResetScroll();
  document.querySelector("#add-fleet-device")?.addEventListener("click", () => void addFleetDevice());
  document.querySelectorAll<HTMLButtonElement>("[data-remove-device]").forEach((button) => {
    button.addEventListener("click", () => void removeFleetDevice(Number(button.dataset.removeDevice || 0)));
  });
  document.querySelectorAll<HTMLButtonElement>("[data-worker-copy]").forEach((button) => {
    button.addEventListener("click", () => void commandWorkerCopy(button, fleet));
  });
  wireProxies();
  const freshEditor = document.querySelector<HTMLFormElement>("[data-proxy-editor]");
  if (liveEditor && freshEditor && keepsLiveProxyEditor(liveEditor.dataset.proxyEditor, freshEditor.dataset.proxyEditor)) {
    freshEditor.replaceWith(liveEditor);
  }
  keepLivePaste(livePaste, document);
  restoreForms();
  if (watchesMiners(fleet)) keepFleetMinersFresh(fleet);
  // Rust copies the snippet with the real key; the page has only the masked one.
  document.querySelectorAll<HTMLButtonElement>("[data-fleet-copy]").forEach((button) => {
    button.addEventListener("click", () => void copySecret(button.dataset.fleetCopy === "mobile" ? "fleet-mobile-snippet" : "fleet-worker-snippet", button));
  });
}

// While Fleet is open, a miner's "read N s ago" and its stale mark age, and a new
// reading arrives without a redraw: read the fleet again every 15 s and redraw only
// the miner rows, so the forms on the page keep what the user typed. A failed read
// draws the last one again, so it still turns stale.
let fleetMinersTimer: number | undefined;
let fleetMinersLast: FleetState | null = null;
const fleetMinersGate = tickGate();
function keepFleetMinersFresh(drawn: FleetState) {
  fleetMinersGate.drew();
  fleetMinersLast = minerTick(fleetMinersLast, drawn);
  if (fleetMinersTimer !== undefined) return;
  fleetMinersTimer = window.setInterval(async () => {
    if (activeView !== "fleet" || !document.querySelector("[data-fleet-miners]")) {
      window.clearInterval(fleetMinersTimer);
      fleetMinersTimer = undefined;
      return;
    }
    const token = fleetMinersGate.start();
    if (token === null) return;
    let next: FleetState | null = null;
    try {
      next = await GetFleetState();
    } catch {
      // drawn again from the last reading below
    }
    if (!fleetMinersGate.finish(token) || activeView !== "fleet") return;
    const fleet = minerTick(fleetMinersLast, next);
    if (!fleet) return;
    fleetMinersLast = fleet;
    const holders = [...document.querySelectorAll<HTMLElement>("[data-fleet-miners]")];
    const rows = minerRows(fleet, holders.map((holder) => holder.dataset.fleetMiners || ""));
    for (const holder of holders) holder.innerHTML = rows[holder.dataset.fleetMiners || ""] ?? "";
    // This computer's line too: it can arrive after the page opened (the first
    // list download), and its rating can change. Only from a read that worked.
    const line = document.querySelector<HTMLElement>("[data-this-line-holder]");
    if (next && line) line.innerHTML = renderThisLine(next.thisLine);
  }, 15_000);
}

// line is "This computer's line" (render/ipquality.ts), drawn on this computer's own card.
function renderFleetDevice(device: FleetState["devices"][number], miners?: MinerSnapshot | null, line = "") {
  return `
    <article class="fleet-device ${device.kind}">
      <div class="split">
        <div>
          <strong><span class="runtime-dot ${device.status === "online" ? "ok" : "warn"}"></span> ${escapeHtml(device.name)}</strong>
          <p class="muted compact-copy">${fleetDeviceMeta(device)}</p>
          ${line}
        </div>
        <div class="device-actions">
          <span class="badge">${escapeHtml(deviceKindLabel(device.kind))}</span>
          ${device.id > 0 ? `<button class="danger compact-btn" data-remove-device="${device.id}">${ht("main.fleet.device.remove")}</button>` : ""}
        </div>
      </div>
      <div class="badge-row">${(device.services || []).map((service) => `<span class="badge success">${escapeHtml(service)}</span>`).join("") || `<span class="badge">${ht("main.fleet.device.noServices")}</span>`}</div>
      <div data-fleet-miners="${device.id}">${renderMiners(miners, device.status === "online")}</div>
    </article>
  `;
}

// A device's kind on its badge. A kind this file does not know is shown as sent.
function deviceKindLabel(kind: string) {
  switch (kind) {
    case "worker":
      return t("main.fleet.device.kindWorker");
    case "mobile":
      return t("main.fleet.device.kindMobile");
    default:
      return kind;
  }
}

// A Docker change on Fleet touches only the Proxies section. Redraw that section
// alone, so the Add Worker form, the Run a copy choices and an open proxy editor
// keep what the user typed.
export function redrawFleetProxies(current: AppState) {
  drewDocker(current.runtime);
  const panel = document.querySelector<HTMLElement>(".proxies-panel");
  if (!panel || !proxiesState) return;
  const liveEditor = panel.querySelector<HTMLFormElement>("[data-proxy-editor]");
  const livePaste = panel.querySelector<HTMLFormElement>("[data-proxy-list-form]");
  proxyPasting = proxyPastingForRedraw(proxyPasting, livePaste !== null);
  const restoreForms = keepFormDrafts(panel, FLEET_FORMS);
  const holder = document.createElement("div");
  holder.innerHTML = renderProxiesSection(proxiesState, proxyEditing, proxyDeployStatus, current.runtime, proxyPasting);
  const fresh = holder.querySelector<HTMLElement>(".proxies-panel");
  if (!fresh) return;
  panel.replaceWith(fresh);
  wireShellNav(fresh);
  wireProxies();
  const freshEditor = fresh.querySelector<HTMLFormElement>("[data-proxy-editor]");
  if (liveEditor && freshEditor && keepsLiveProxyEditor(liveEditor.dataset.proxyEditor, freshEditor.dataset.proxyEditor)) {
    freshEditor.replaceWith(liveEditor);
  }
  keepLivePaste(livePaste, fresh);
  restoreForms(fresh);
}

// The paste box's typed list and settings live only in its form, so a redraw while it
// is open keeps the live form (and the listeners wirePaste gave it) in place of the
// fresh, empty one.
function keepLivePaste(live: HTMLFormElement | null, scope: ParentNode) {
  const fresh = scope.querySelector<HTMLFormElement>("[data-proxy-list-form]");
  if (!live || !fresh) return;
  // A button of the box is disabled while its action runs. The redrawn box can be used
  // again at once: a second Check takes the place of the first.
  live.querySelectorAll<HTMLButtonElement>("button").forEach((button) => { button.disabled = false; });
  fresh.replaceWith(live);
}

// The paste box's text and settings, as the backend reads them.
function pasteValues(): ProxyListInput {
  const form = document.querySelector<HTMLFormElement>("[data-proxy-list-form]");
  const fields: Record<string, string> = {};
  form?.querySelectorAll<HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement>("[data-proxy-list-field]").forEach((el) => {
    fields[el.dataset.proxyListField || ""] = el instanceof HTMLInputElement && el.type === "checkbox" ? String(el.checked) : el.value;
  });
  return { text: fields.text ?? "", values: proxyListValuesFrom(fields) };
}

// A change to the list or its settings drops the last check, so Add only ever adds a
// list the owner checked as it stands; a picked file fills the list, read here and
// never uploaded.
function wirePaste() {
  const form = document.querySelector<HTMLFormElement>("[data-proxy-list-form]");
  if (!form) return;
  const stale = () => {
    pasteRevision += 1;
    proxyPasting = proxyListEdited(proxyPasting);
    const preview = document.querySelector<HTMLElement>("[data-proxy-list-preview]");
    if (preview) preview.innerHTML = "";
  };
  form.addEventListener("input", stale);
  form.addEventListener("change", async (event) => {
    stale();
    const input = event.target;
    if (!(input instanceof HTMLInputElement) || !input.matches("[data-proxy-list-file]")) return;
    const file = input.files?.[0];
    input.value = "";
    if (!file) return;
    const refusal = proxyListFileRefusal(file.size);
    if (refusal) {
      showErrorToast({scope: "proxies", error: refusal});
      return;
    }
    const text = form.querySelector<HTMLTextAreaElement>('[data-proxy-list-field="text"]');
    if (!text) return;
    const revision = pasteRevision;
    const read = await file.text();
    // An edit, another file or a closed box since the pick: the read is dropped.
    if (revision !== pasteRevision || !text.isConnected) return;
    text.value = read;
    // Setting the value fires no input event; the check before the read is stale too.
    stale();
  });
}

// The Proxies section's buttons. Every action re-renders the Fleet page, which reads
// the proxies again, so what is shown is always what the backend now holds.
function wireProxies() {
  const on = (selector: string, handler: (button: HTMLButtonElement) => Promise<void | boolean> | void | boolean) => {
    document.querySelectorAll<HTMLButtonElement>(selector).forEach((button) => {
      button.addEventListener("click", () => void runProxyAction(button, handler));
    });
  };
  const proxyById = (id: number) => proxiesState?.proxies.find((p) => p.id === id) || null;
  on("[data-proxy-new]", () => { proxyEditing = "new"; });
  on("[data-proxy-edit]", (b) => { proxyEditing = proxyById(Number(b.dataset.proxyEdit)); });
  on("[data-proxy-cancel]", () => { proxyEditing = null; });
  wirePaste();
  on("[data-proxy-list-open]", () => { pasteRevision += 1; checkReads.end(); proxyPasting = openProxyPasting(); });
  on("[data-proxy-list-cancel]", () => { pasteRevision += 1; checkReads.end(); proxyPasting = null; });
  document.querySelector<HTMLButtonElement>("[data-proxy-list-check]")?.addEventListener("click", () => void checkPastedList());
  wireProxyListAdd();
  on("[data-proxy-save]", async () => {
    const form = document.querySelector<HTMLFormElement>("[data-proxy-editor]");
    if (!form) return;
    const fields: Record<string, string> = {};
    form.querySelectorAll<HTMLInputElement | HTMLSelectElement>("[data-proxy-field]").forEach((el) => {
      const name = el.dataset.proxyField || "";
      fields[name] = el instanceof HTMLInputElement && el.type === "checkbox" ? String(el.checked) : el.value;
    });
    await SaveProxy(Number(form.dataset.proxyEditor || 0), proxyValuesFrom(fields));
    proxyEditing = null;
  });
  // Pass or fail, the backend records the test's result on the proxy (the test that
  // started last wins), and the Fleet redraw after it draws the card from that
  // record, as a reload does. So a failure redraws too.
  on("[data-proxy-test]", async (b) => {
    try {
      const result = await TestProxy(Number(b.dataset.proxyTest));
      showInfoToast({scope: "proxy test", message: result.country
        ? t("main.proxy.testResultCountry", {ip: result.exitIp ?? "", country: result.country, ms: result.ms ?? ""})
        : t("main.proxy.testResult", {ip: result.exitIp ?? "", ms: result.ms ?? ""})});
    } catch (error) {
      showErrorToast({scope: "proxy test", error: String(error)});
    }
  });
  on("[data-proxy-delete]", async (b) => {
    if ((await ask(t("main.proxy.deleteConfirm"))) !== "yes") return;
    await DeleteProxy(Number(b.dataset.proxyDelete));
  });
  on("[data-proxy-reset]", async (b) => {
    const started = await ResetProxyUsage(Number(b.dataset.proxyReset));
    showInfoToast({scope: "proxy", message: started.length ? t("main.proxy.periodStartedWith", {started: started.join(", ")}) : t("main.proxy.periodStarted")});
  });
  on("[data-proxy-copy-stop]", (b) => StopProxiedCopy(b.dataset.slug || "", Number(b.dataset.proxyCopyStop)));
  on("[data-proxy-copy-start]", (b) => StartProxiedCopy(b.dataset.slug || "", Number(b.dataset.proxyCopyStart)));
  on("[data-proxy-copy-remove]", async (b) => {
    const slug = b.dataset.slug || "";
    const id = Number(b.dataset.proxyCopyRemove);
    // A routed service is removed here: the same question and message as a removal
    // on the dashboard, which say its volumes stay.
    const plan = proxiedCopyPlan(slug, state?.deployments);
    const name = proxyById(id)?.copies.find((c) => c.slug === slug)?.name || slug;
    const yes = await onceHere(`remove copy ${id} ${slug}`, async (here) => {
      const cli = plan ? await ContainerCLI(slug).catch(orWithout("")) : "";
      if (!here()) return null;
      return (await ask(plan ? removeConfirmText(name, plan, cli) : t("main.proxy.removeCopyConfirm"))) === "yes" ? {cli} : null;
    });
    if (!yes) return;
    const {cli} = yes;
    await RemoveProxiedCopy(slug, id);
    // Asked again: the runtime may not have answered before the removal.
    if (plan) showInfoToast({scope: "proxy", message: removedText(slug, plan, false, null, cli || await ContainerCLI(slug).catch(() => ""))});
  });
  on("[data-proxy-run-deploy]", async () => {
    if (proxyDeployStatus?.kind === "busy") return;
    const slug = valueOf("[data-proxy-run-service]");
    const id = Number(valueOf("[data-proxy-run-proxy]"));
    const say = (kind: DeployStatus["kind"], text: string) => {
      proxyDeployStatus = { kind, text };
      const slot = document.querySelector<HTMLElement>("[data-proxy-deploy-status]");
      if (slot) slot.innerHTML = deployNotice(kind, text);
    };
    if (!slug || !id) {
      say("cancelled", t("main.proxy.chooseFirst"));
      return false;
    }
    const service = proxiesState?.candidates.find((item) => item.slug === slug)?.name || slug;
    const proxy = proxyById(id)?.name || t("main.proxy.selected");
    const answer = await runDeployWithStatus(t("main.proxy.deploying", {service, proxy}), say, async () => {
      const result = await DeployProxiedCopy(slug, id, readAcks("data-proxy-ack-for", slug));
      return {
        kind: "ok",
        text: `${result.exitIp ? t("main.proxy.running", {service, proxy, ip: result.exitIp}) : t("main.proxy.runningNoIp", {service, proxy})}${result.warning ? ` ${result.warning}` : ""}`,
      };
    });
    if (answer.kind === "ok") {
      // The ticks were consent for this copy: the redraw must not keep them for the next.
      document.querySelectorAll<HTMLInputElement>("[data-proxy-ack-for]").forEach((tick) => { tick.checked = false; });
      return;
    }
    // A failed redeploy can remove the old running pair before replacement create
    // fails, so fetch current proxy state before redrawing the Proxies section.
    // Redraw only the Proxies section so the error stays beside Run a copy and the
    // Add Worker form outside it keeps what was typed and the focus.
    let fresh: {value: ProxiesState} | null = null;
    try {
      fresh = await proxyReads.ask(GetProxiesState);
    } catch (error) {
      if (activeView === "fleet") showErrorToast({scope: "proxies", error: String(error)});
    }
    if (activeView !== "fleet" || !state) return false;
    if (fresh) proxiesState = fresh.value;
    redrawFleetProxies(state);
    return false;
  });
}

// Check adds nothing. Its table and its button are set in place, so they wait for no
// read of the page. A result for a list the owner changed while it ran is dropped, and
// so is its error.
async function checkPastedList() {
  const sent = pasteValues();
  const button = () => document.querySelector<HTMLButtonElement>("[data-proxy-list-check]");
  const started = button();
  if (started) started.disabled = true;
  try {
    const checked = await checkReads.ask(() => CheckProxyList(sent.text, sent.values));
    if (!checked) return;
    proxyPasting = proxyListCheckDone(proxyPasting, sent, pasteValues(), checked.value);
  } catch (error) {
    // A closed or changed form: its error is about nothing on screen.
    if (activeView === "fleet" && sameProxyListInput(sent, pasteValues())) {
      proxyPasting = proxyListCheckFailed(proxyPasting);
      showErrorToast({scope: "proxies", error: String(error)});
    }
  }
  const preview = document.querySelector<HTMLElement>("[data-proxy-list-preview]");
  if (preview) {
    preview.innerHTML = proxyPasting?.result ? renderProxyListPreview(proxyPasting.result, proxiesState?.proxies ?? [], proxyPasting.adding) : "";
    wireProxyListAdd();
  }
  const shown = button();
  if (shown) shown.disabled = false;
}

function wireProxyListAdd() {
  // Add sends the list and settings that were checked, never the form read again, and
  // runs once: a second click while it runs adds nothing.
  document.querySelector<HTMLButtonElement>("[data-proxy-list-add]")?.addEventListener("click", (event) => void runProxyAction(event.currentTarget as HTMLButtonElement, async () => {
    const input = proxyListAddInput(proxyPasting);
    if (!input || !proxyPasting) return;
    const run = ++pasteAddRuns;
    proxyPasting = proxyListAddStarted(proxyPasting, run);
    let added = false;
    try {
      const result = await AddProxyList(input.text, input.values);
      added = true;
      showInfoToast({scope: "proxies", message: t("proxies.import.added", {n: result.counts.added})});
    } finally {
      // Closes the box only if it still holds the list just added; a failed Add
      // leaves the checked list in place, ready to try again.
      proxyPasting = proxyListAddDone(proxyPasting, run, input, added);
      if (!added) {
        // A redraw while Add ran drew its button disabled; that one is the one shown.
        const shown = document.querySelector<HTMLButtonElement>("[data-proxy-list-add]");
        if (shown) shown.disabled = proxyListAddInput(proxyPasting) === null || !proxyPasting?.result?.counts.ok;
      }
    }
  }));
}

// A handler that returns false changed nothing and showed why itself: no redraw. Once
// the owner has left Fleet nothing is drawn; Fleet reads everything again on return.
async function runProxyAction(button: HTMLButtonElement, handler: (button: HTMLButtonElement) => Promise<void | boolean> | void | boolean) {
  button.disabled = true;
  try {
    if (await handler(button) === false) {
      button.disabled = false;
      return;
    }
    if (activeView === "fleet") render();
  } catch (error) {
    showErrorToast({scope: "proxies", error: String(error)});
    button.disabled = false;
  }
}

async function addFleetDevice() {
  const values = {
    name: valueOf("#fleet-name"),
    kind: valueOf("#fleet-kind"),
    endpoint: valueOf("#fleet-endpoint"),
    services: valueOf("#fleet-services"),
  };
  try {
    await AddFleetDevice(values);
    // Added: the redraw keeps Fleet's form drafts, so empty the form first.
    for (const id of ["#fleet-name", "#fleet-endpoint", "#fleet-services"]) {
      const field = document.querySelector<HTMLInputElement>(id);
      if (field) field.value = "";
    }
    const kind = document.querySelector<HTMLSelectElement>("#fleet-kind");
    if (kind) kind.selectedIndex = 0;
    render();
  } catch (error) {
    showErrorToast({scope: "fleet", error: String(error)});
  }
}

// One command to one copy on a worker (render/workercopies.ts). Only Remove asks first.
async function commandWorkerCopy(button: HTMLButtonElement, fleet: FleetState) {
  const workerId = Number(button.dataset.workerId || 0);
  const slug = button.dataset.slug || "";
  const command = button.dataset.workerCopy || "";
  const instance = Number(button.dataset.instance || 1);
  const worker = fleet.devices.find((device) => device.id === workerId);
  const question = copyCommandQuestion(command, slug, instance, worker?.name || t("main.worker.this"), fleet.workerCommands?.[String(workerId)]?.copies || []);
  if (question && (await ask(question)) !== "yes") return;
  button.disabled = true;
  try {
    showInfoToast({scope: "worker", message: await CommandWorkerCopy(workerId, slug, command, instance)});
    // A removal can take the service out of use: read the state again, so its
    // provider links follow (a failed read leaves them unknown, loadAppState).
    if (command === "remove") await loadAppState().catch(() => {});
    render();
  } catch (error) {
    showErrorToast({scope: "worker", error: String(error)});
    button.disabled = false;
  }
}

async function removeFleetDevice(id: number) {
  if ((await ask(t("main.fleet.removeConfirm"))) !== "yes") return;
  try {
    await RemoveFleetDevice(id);
    // The worker's copies go with it, and with them maybe a service's use.
    await loadAppState().catch(() => {});
    render();
  } catch (error) {
    showErrorToast({scope: "fleet", error: String(error)});
  }
}

function valueOf(selector: string) {
  return document.querySelector<HTMLInputElement | HTMLSelectElement>(selector)?.value || "";
}
