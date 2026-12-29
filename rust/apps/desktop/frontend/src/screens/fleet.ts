// The Fleet page: the workers and phones that report here, how they reach this
// computer, and the proxies.
import { AddFleetDevice, AddProxyList, CheckProxyList, CommandWorkerCopy, ContainerCLI, DeleteProxy, DeployProxiedCopy, GetFleetState, GetProxiesState, RemoveFleetDevice, RemoveProxiedCopy, ResetProxyUsage, SaveProxy, StartProxiedCopy, StopProxiedCopy, TestProxy, orWithout } from "../bridge/app";
import { ask } from "../app/ask";
import { readAcks } from "../app/dom";
import { loadAppState, render } from "../app/hooks";
import { copySecret } from "../app/secret_copy";
import { capitalize, closeForm, draw, drawPage, pageFoot, pageHead, renderPageError, sayMeanwhile, send, type Sending, topbar, wireShellNav } from "../app/shell";
import { activeView, drewDocker, Reads, state, visit } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { deployNotice, type DeployStatus, runDeployWithStatus } from "../render/deploy_consent";
import { fleetDeviceMeta } from "../render/fleet";
import { renderFleetConnect } from "../render/fleet_reach";
import { renderFleetSnippets } from "../render/fleet_snippets";
import { escapeHtml } from "../render/format";
import { ht, t } from "../render/i18n";
import { renderThisLine, thisLineHolder } from "../render/ipquality";
import { minerRows, minersToDraw, minerTick, renderMiners, tickGate, watchesMiners } from "../render/miners";
import { openProxyPasting, proxyListAddInput, proxyListCheckDone, proxyListEdited, type ProxyListInput, proxyListFileRefusal, proxyListValuesFrom, type ProxyPasting, proxyValuesFrom, proxyRoute, renderProxiesSection, renderProxyListPreview } from "../render/proxies";
import { proxiedCopyPlan, removeConfirmText, removedText } from "../render/removal";
import { dockerBlocked } from "../render/runtime_state";
import { copiesOfCommand, copyCommandQuestion, workerCopiesSection } from "../render/workercopies";
import type { AppState, FleetState, MinerSnapshot, ProxiesState, ProxyView } from "../wails";

let proxyDeployStatus: DeployStatus | undefined;

// The proxy open in the Fleet page's editor ("new" for the add form), and the last
// proxies state, kept so the editor can find the proxy it edits.
let proxyEditing: ProxyView | "new" | null = null;

let proxiesState: ProxiesState | null = null;

// The open Add many proxies box, its last Check the list and what that check was sent,
// or null when it is closed. The pasted text lives in the box's form and in the check it
// was sent with.
let proxyPasting: ProxyPasting | null = null;
// Raised on every change to the paste box (an edit, a picked file, the box opened or
// closed), so a file read that a later change overtook is dropped.
let pasteRevision = 0;
// The Check of the open box. A change to its list or settings ends it, and closing it.
const checkReads = new Reads("fleet");
// The visit the open editor and the paste box belong to. Their typed values live only in
// the page, so opening it again starts with both closed.
let formsOf = visit;

function metricCard(label: string, value: string, caption: string) {
  return `
    <div class="stat-card">
      <div class="stat-label">${escapeHtml(label)}</div>
      <div class="stat-value">${escapeHtml(value)}</div>
      <div class="stat-note">${escapeHtml(caption)}</div>
    </div>
  `;
}

// The devices and the proxies are read apart: a refresh after an action reads only the
// proxies, and must not hold back the devices of a page draw.
const fleetReads = new Reads("fleet");
const proxyReads = new Reads("fleet");

function takeProxies(proxies: ProxiesState) {
  proxiesState = proxies && { ...proxies, proxies: proxies.proxies ?? [] };
  // The proxy of the open editor is gone, and its editor with it.
  const edited = proxyEditing;
  if (edited && edited !== "new" && !proxiesState?.proxies.some((proxy) => proxy.id === edited.id)) proxyEditing = null;
}

export async function renderFleet() {
  if (formsOf !== visit) {
    formsOf = visit;
    proxyEditing = null;
    closePasteBox();
  }
  const counts = fleetReads.begin();
  const asked = ++fleetAsked;
  let fleet: FleetState;
  try {
    fleet = await GetFleetState();
  } catch (error) {
    if (counts()) renderPageError("fleet", t("main.fleet.title"), error);
    return;
  }
  if (!counts()) return;
  // When a newer read of the proxies took over, the page is drawn with what is known: that
  // read draws the section itself. A read that fails keeps the last list.
  await proxyReads.read(GetProxiesState, (proxies) => { if (counts()) takeProxies(proxies); }, (error) => {
    if (counts()) showErrorToast({scope: "proxies", error: String(error)});
  });
  if (!state || !counts()) return;
  // A refresh that began after this read and has answered already knows more.
  if (asked < fleetRefreshed && fleetMinersLast) fleet = fleetMinersLast;
  const { runtime } = state;
  drewDocker(runtime);
  const shownMiners = minersToDraw(fleetMinersLast, fleet);
  const html = `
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
            <div class="fleet-form" data-device-form>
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

          <div id="proxies-slot">${proxiesHtml(runtime)}</div>
        </main>
        ${pageFoot()}
      </div>
    </div>
  `;
  drawProxies(() => drawPage(html, (page) => wireFleet(page, fleet)));
  if (watchesMiners(fleet)) keepFleetMinersFresh(fleet);
}

function wireFleet(page: ParentNode, fleet: FleetState) {
  page.querySelector("#add-fleet-device")?.addEventListener("click", addFleetDevice);
  page.querySelectorAll<HTMLButtonElement>("[data-remove-device]").forEach((button) => {
    button.addEventListener("click", () => removeFleetDevice(Number(button.dataset.removeDevice || 0)));
  });
  page.querySelectorAll<HTMLButtonElement>("[data-worker-copy]").forEach((button) => {
    button.addEventListener("click", () => commandWorkerCopy(button, fleet));
  });
  wireProxies(page);
  // Rust copies the snippet with the real key; the page has only the masked one.
  page.querySelectorAll<HTMLButtonElement>("[data-fleet-copy]").forEach((button) => {
    button.addEventListener("click", () => void copySecret(button.dataset.fleetCopy === "mobile" ? "fleet-mobile-snippet" : "fleet-worker-snippet", button));
  });
}

// While Fleet is open, a miner's "read N s ago" and its stale mark age, and a new
// reading arrives without a redraw: read the fleet again every 15 s and redraw only
// the miner rows, so the forms on the page keep what the user typed. A failed read
// draws the last one again, so it still turns stale.
let fleetMinersTimer: number | undefined;
let fleetMinersLast: FleetState | null = null;
// The reads of the fleet in the order they began, and the last one that a refresh drew.
let fleetAsked = 0;
let fleetRefreshed = 0;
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
    const asked = ++fleetAsked;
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
    if (next) fleetRefreshed = asked;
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
    <article class="fleet-device ${device.kind}" data-device="${device.id}">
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

// A Docker change on Fleet touches only the Proxies section, so only that is drawn.
export function redrawFleetProxies(current: AppState) {
  drewDocker(current.runtime);
  const slot = document.querySelector<HTMLElement>("#proxies-slot");
  if (!slot) return;
  drawProxies(() => draw(slot, proxiesHtml(current.runtime), (section) => {
    wireShellNav(section);
    wireProxies(section);
  }));
}

function proxiesHtml(runtime: AppState["runtime"]) {
  return proxiesState ? renderProxiesSection(proxiesState, proxyEditing, proxyDeployStatus, runtime, proxyPasting) : "";
}

// Run a copy is a form with one more rule: a tick is consent for the proxy it was given with.
// When that proxy went away, was changed or is capped, or when the copy runs now (`sent`), the
// form is drawn again without ticks, also when it is in use. The chosen service stays.
function drawProxies(drawIt: () => void, sent = false) {
  const chosen = document.querySelector<HTMLSelectElement>("[data-proxy-run-proxy]")?.selectedOptions[0];
  const proxy = proxiesState?.proxies.find((item) => String(item.id) === chosen?.value);
  const again = sent || (chosen && (!proxy || Boolean(proxy.cap.cappedAt) || proxyRoute(proxy) !== chosen.dataset.draftSig));
  const service = valueOf("[data-proxy-run-service]");
  if (again) closeForm("[data-proxy-copy-form]");
  drawIt();
  const services = document.querySelector<HTMLSelectElement>("[data-proxy-run-service]");
  if (again && services && [...services.options].some((option) => option.value === service && !option.disabled)) services.value = service;
  // The button follows Docker, also in a form that stays.
  const run = document.querySelector<HTMLButtonElement>("[data-proxy-run-deploy]");
  if (run && state) run.disabled = Boolean(dockerBlocked(state.runtime));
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

// Another Check can start again.
function endCheck() {
  checkReads.end();
  const check = document.querySelector<HTMLButtonElement>("[data-proxy-list-check]");
  if (check) check.disabled = false;
}

// A change to the list or its settings drops the last check, so Add only ever adds a
// list the owner checked as it stands; a picked file fills the list, read here and
// never uploaded.
function wirePaste(section: ParentNode) {
  const form = section.querySelector<HTMLFormElement>("[data-proxy-list-form]");
  if (!form) return;
  const stale = () => {
    pasteRevision += 1;
    endCheck();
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

function closePasteBox() {
  pasteRevision += 1;
  checkReads.end();
  proxyPasting = null;
}

// After a change: what is known here at once, a closed form for one, and then what Fleet
// reads. Once the owner has left Fleet nothing is drawn.
function refreshFleet() {
  if (!state || activeView !== "fleet") return;
  redrawFleetProxies(state);
  render();
}

const proxyFailed = (error: unknown) => showErrorToast({scope: "proxies", error: String(error)});
/** Sends one change of the Proxies section, and shows what came of it. */
const sendProxy = <T>(area: string, write: () => Promise<T>, use: (value: T) => void = () => {}, how?: Sending<ProxiesState>) =>
  void send(area, write, (value) => {
    use(value);
    refreshFleet();
  }, proxyFailed, how);
const QUICK: Sending<ProxiesState> = { readAgain: GetProxiesState, stored: (proxies) => {
  // Shown at once: the draw that follows shows nothing when the fleet cannot be read.
  proxyReads.end();
  takeProxies(proxies);
  if (state && activeView === "fleet") redrawFleetProxies(state);
} };

function wireProxies(section: ParentNode) {
  const on = (selector: string, handler: (button: HTMLButtonElement) => void) => {
    section.querySelectorAll<HTMLButtonElement>(selector).forEach((button) => button.addEventListener("click", () => handler(button)));
  };
  const proxyById = (id: number) => proxiesState?.proxies.find((p) => p.id === id) || null;
  // Opening and closing a form reads nothing, so it waits for nothing. An editor that is
  // being saved stays until that is done.
  const form = (selector: string, closes: string, change: (button: HTMLButtonElement) => void) => on(selector, (button) => {
    if (document.querySelector(`${closes}[inert]`)) return;
    closeForm(closes);
    change(button);
    if (state) redrawFleetProxies(state);
  });
  form("[data-proxy-new]", "[data-proxy-editor]", () => { proxyEditing = "new"; });
  form("[data-proxy-edit]", "[data-proxy-editor]", (b) => { proxyEditing = proxyById(Number(b.dataset.proxyEdit)); });
  form("[data-proxy-cancel]", "[data-proxy-editor]", () => { proxyEditing = null; });
  form("[data-proxy-list-open]", "[data-proxy-list]", () => { closePasteBox(); proxyPasting = openProxyPasting(); });
  form("[data-proxy-list-cancel]", "[data-proxy-list]", closePasteBox);
  wirePaste(section);
  on("[data-proxy-list-check]", checkPastedList);
  wireProxyListAdd(section);
  on("[data-proxy-save]", (button) => {
    const editor = button.closest<HTMLFormElement>("[data-proxy-editor]")!;
    const values = Object.fromEntries([...editor.querySelectorAll<HTMLInputElement | HTMLSelectElement>("[data-proxy-field]")]
      .map((el) => [el.dataset.proxyField || "", el instanceof HTMLInputElement && el.type === "checkbox" ? String(el.checked) : el.value]));
    const id = Number(editor.dataset.proxyEditor || 0);
    sendProxy(`[data-proxy-editor="${id}"]`, () => SaveProxy(id, proxyValuesFrom(values)), (saved) => {
      // In the list at once: the editor can be opened again before the list is read.
      if (proxiesState) {
        const known = proxyById(saved.id);
        const row = { ...known, ...saved };
        proxiesState = { ...proxiesState, proxies: known ? proxiesState.proxies.map((p) => (p === known ? row : p)) : [...proxiesState.proxies, row] };
      }
      // After the page was left and opened again, another editor can be open.
      if ((proxyEditing === "new" ? 0 : proxyEditing?.id) !== id) return;
      proxyEditing = null;
      closeForm("[data-proxy-editor]");
    }, QUICK);
  });
  // Pass or fail, the backend records the test's result on the proxy, and the Fleet draw
  // after it draws the card from that record, as a reload does. So a failure draws too.
  on("[data-proxy-test]", (b) => void send(`[data-proxy-test="${b.dataset.proxyTest}"]`, () => TestProxy(Number(b.dataset.proxyTest)), (result) => {
    showInfoToast({scope: "proxy test", message: result.country
      ? t("main.proxy.testResultCountry", {ip: result.exitIp ?? "", country: result.country, ms: result.ms ?? ""})
      : t("main.proxy.testResult", {ip: result.exitIp ?? "", ms: result.ms ?? ""})});
    refreshFleet();
  }, (error) => {
    showErrorToast({scope: "proxy test", error: String(error)});
    refreshFleet();
  }));
  // The rest locks the card of its proxy.
  const card = (id?: string) => `[data-proxy="${id}"]`;
  on("[data-proxy-delete]", async (b) => {
    // Its Test would go with it.
    if (document.querySelector(`[data-proxy-test="${b.dataset.proxyDelete}"][inert]`)) showErrorToast(capitalize(t("go.app.setup.busy")));
    else if ((await ask(t("main.proxy.deleteConfirm"))) === "yes") sendProxy(card(b.dataset.proxyDelete), () => DeleteProxy(Number(b.dataset.proxyDelete)));
  });
  on("[data-proxy-reset]", (b) => sendProxy(card(b.dataset.proxyReset), () => ResetProxyUsage(Number(b.dataset.proxyReset)), (started) => {
    showInfoToast({scope: "proxy", message: started.length ? t("main.proxy.periodStartedWith", {started: started.join(", ")}) : t("main.proxy.periodStarted")});
  }, QUICK));
  on("[data-proxy-copy-stop]", (b) => sendProxy(card(b.dataset.proxyCopyStop), () => StopProxiedCopy(b.dataset.slug || "", Number(b.dataset.proxyCopyStop))));
  on("[data-proxy-copy-start]", (b) => sendProxy(card(b.dataset.proxyCopyStart), () => StartProxiedCopy(b.dataset.slug || "", Number(b.dataset.proxyCopyStart))));
  on("[data-proxy-copy-remove]", (b) => sendProxy(card(b.dataset.proxyCopyRemove), async () => {
    const slug = b.dataset.slug || "";
    const id = Number(b.dataset.proxyCopyRemove);
    // A routed service is removed here: the same question and message as a removal
    // on the dashboard, which say its volumes stay.
    const plan = proxiedCopyPlan(slug, state?.deployments);
    const name = proxyById(id)?.copies.find((c) => c.slug === slug)?.name || slug;
    const askedIn = visit;
    const cli = plan ? await ContainerCLI(slug).catch(orWithout("")) : "";
    sayMeanwhile(card(b.dataset.proxyCopyRemove));
    // An answer that comes after the user left the page opens no question.
    if (visit !== askedIn || (await ask(plan ? removeConfirmText(name, plan, cli) : t("main.proxy.removeCopyConfirm"))) !== "yes") return;
    sayMeanwhile(card(b.dataset.proxyCopyRemove), t("removal.removing"));
    await RemoveProxiedCopy(slug, id);
    // Asked again: the runtime may not have answered before the removal.
    if (plan) showInfoToast({scope: "proxy", message: removedText(slug, plan, false, null, cli || await ContainerCLI(slug).catch(() => ""))});
  }, undefined, { say: t("dockerguide.checking") }));
  // A tick is consent for the proxy it was given with, so another proxy starts without.
  section.querySelector("[data-proxy-run-proxy]")?.addEventListener("change", () => {
    document.querySelectorAll<HTMLInputElement>("[data-proxy-ack-for]").forEach((tick) => { tick.checked = false; });
  });
  on("[data-proxy-run-deploy]", () => {
    const slug = valueOf("[data-proxy-run-service]");
    const id = Number(valueOf("[data-proxy-run-proxy]"));
    const say = (kind: DeployStatus["kind"], text: string) => {
      proxyDeployStatus = { kind, text };
      const slot = document.querySelector<HTMLElement>("[data-proxy-deploy-status]");
      if (slot) slot.innerHTML = deployNotice(kind, text);
    };
    if (!slug || !id) {
      say("cancelled", t("main.proxy.chooseFirst"));
      return;
    }
    const service = proxiesState?.candidates.find((item) => item.slug === slug)?.name || slug;
    const proxy = proxyById(id)?.name || t("main.proxy.selected");
    const acks = readAcks("data-proxy-ack-for", slug);
    void send("[data-proxy-copy-form]", () => runDeployWithStatus(t("main.proxy.deploying", {service, proxy}), say, async () => {
      const result = await DeployProxiedCopy(slug, id, acks);
      return {
        kind: "ok",
        text: `${result.exitIp ? t("main.proxy.running", {service, proxy, ip: result.exitIp}) : t("main.proxy.runningNoIp", {service, proxy})}${result.warning ? ` ${result.warning}` : ""}`,
      };
    }), async (answer) => {
      if (answer.kind === "ok") {
        drawProxies(refreshFleet, true);
        return;
      }
      // A failed redeploy can remove the old running pair before replacement create
      // fails, so the proxies are read before their section is drawn.
      const show = () => { if (state) redrawFleetProxies(state); };
      await proxyReads.read(GetProxiesState, (proxies) => {
        takeProxies(proxies);
        show();
      }, (error) => {
        proxyFailed(error);
        show();
      });
    }, proxyFailed);
  });
}

// Check adds nothing. Its table and its button are set in place, so they wait for no
// read of the page.
function checkPastedList(button: HTMLButtonElement) {
  const sent = pasteValues();
  button.disabled = true;
  const show = () => {
    button.disabled = false;
    const preview = document.querySelector<HTMLElement>("[data-proxy-list-preview]");
    if (!preview) return;
    preview.innerHTML = proxyPasting?.result ? renderProxyListPreview(proxyPasting.result, proxiesState?.proxies ?? []) : "";
    wireProxyListAdd(preview);
  };
  void checkReads.read(() => CheckProxyList(sent.text, sent.values), (result) => {
    proxyPasting = proxyListCheckDone(proxyPasting, sent, result);
    show();
  }, (error) => {
    proxyPasting = proxyListEdited(proxyPasting);
    showErrorToast({scope: "proxies", error: String(error)});
    show();
  });
}

function wireProxyListAdd(section: ParentNode) {
  // Add sends the list and settings that were checked, never the form read again.
  section.querySelector<HTMLButtonElement>("[data-proxy-list-add]")?.addEventListener("click", () => {
    const input = proxyListAddInput(proxyPasting);
    if (!input) return;
    endCheck();
    sendProxy("[data-proxy-list]", () => AddProxyList(input.text, input.values), (result) => {
      showInfoToast({scope: "proxies", message: t("proxies.import.added", {n: result.counts.added})});
      // After the page was left and opened again, the box can hold another list.
      if (proxyPasting?.checked !== input) return;
      closePasteBox();
      closeForm("[data-proxy-list]");
    }, QUICK);
  });
}

function addFleetDevice() {
  const values = {
    name: valueOf("#fleet-name"),
    kind: valueOf("#fleet-kind"),
    endpoint: valueOf("#fleet-endpoint"),
    services: valueOf("#fleet-services"),
  };
  void send("[data-device-form]", () => AddFleetDevice(values), () => {
    // It is always on the page, so it is emptied and stays, also when Fleet cannot be read.
    document.querySelectorAll<HTMLInputElement>("[data-device-form] input").forEach((field) => { field.value = ""; });
    const kind = document.querySelector<HTMLSelectElement>("#fleet-kind");
    if (kind) kind.selectedIndex = 0;
    if (activeView === "fleet") render();
  }, fleetFailed, { readAgain: GetFleetState });
}

const fleetFailed = (error: unknown) => showErrorToast({scope: "fleet", error: String(error)});
/** A device's card and the copies under it. */
const deviceArea = (id: number) => `[data-device="${id}"], [data-worker-copy][data-worker-id="${id}"]`;

// One command to one copy on a worker (render/workercopies.ts). Only Remove asks first.
async function commandWorkerCopy(button: HTMLButtonElement, fleet: FleetState) {
  const workerId = Number(button.dataset.workerId || 0);
  const slug = button.dataset.slug || "";
  const command = button.dataset.workerCopy || "";
  const instance = Number(button.dataset.instance || 1);
  const worker = fleet.devices.find((device) => device.id === workerId);
  const copies = fleet.workerCommands?.[String(workerId)]?.copies || [];
  const question = copyCommandQuestion(command, slug, instance, worker?.name || t("main.worker.this"), copies);
  // What the user says yes to, also when the worker reports another copy meanwhile.
  const named = copiesOfCommand(slug, instance, copies);
  if (question && (await ask(question)) !== "yes") return;
  void send(deviceArea(workerId), () => CommandWorkerCopy(workerId, slug, command, instance, named), async (message) => {
    showInfoToast({scope: "worker", message});
    // A removal can take the service out of use: read the state again, so its
    // provider links follow (a failed read leaves them unknown, loadAppState).
    if (command === "remove") await loadAppState().catch(() => {});
    if (activeView === "fleet") render();
  }, (error) => showErrorToast({scope: "worker", error: String(error)}));
}

async function removeFleetDevice(id: number) {
  if ((await ask(t("main.fleet.removeConfirm"))) !== "yes") return;
  void send(deviceArea(id), () => RemoveFleetDevice(id), async () => {
    // The worker's copies go with it, and with them maybe a service's use.
    await loadAppState().catch(() => {});
    if (activeView === "fleet") render();
  }, fleetFailed, { readAgain: GetFleetState });
}

function valueOf(selector: string) {
  return document.querySelector<HTMLInputElement | HTMLSelectElement>(selector)?.value || "";
}
