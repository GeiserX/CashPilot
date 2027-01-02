// The setup wizard: pick categories and services, fill each service's form, and
// deploy it here or on a worker. Also the new wallet it can create, and payouts.
import { AcceptSessionRisk, NotReady, lacks, CollectService, DeployAdminStep, DeployService, DeployServiceLeavingRoute, DeployServiceRouted, DeployServiceWallet, DeployServiceWithAdminApproval, DeployToWorker, ExportCompose, GetCredentials, ListPayouts, PreflightService, RecordPayout, RemovePayout, RevealWalletSeed, SaveCredentials, TestServiceCredentials, WalletWordsWritten } from "../bridge/app";
import { ask } from "../app/ask";
import { wireSessionConsent } from "../app/consent";
import { askDeployConsent, isConsentPanelActive } from "../app/deploy_consent";
import { readAcks } from "../app/dom";
import { loadAppState, loadSummary, render, showView } from "../app/hooks";
import { capitalize, closeForm, draw, drawPage, formSaved, pageFoot, pageHead, requestScrollReset, root, send, topbar } from "../app/shell";
import { ReadsByName, setActiveView, state, type View } from "../app/store";
import { showErrorToast, showInfoToast } from "../app/toast";
import { credentialCheckTone, credentialEdits, renderCredentialCheck } from "../render/credential_check";
import { wireWalletCopy } from "../app/wallet_copy";
import { kindLabel, wizardCategoryChoices, wizardCategoryCopy } from "../render/catalog";
import { cancelledText, type DeployAnswer, deployErrorText, type DeployFeedback, type DeployStatus, renderDeployFeedback, runCheckedDeploy } from "../render/deploy_consent";
import { localDeployText } from "../render/custom";
import { composeSelectionExport, deviceLinkText, deviceLinkValues, payoutLedger, renderPayoutFacts } from "../render/details";
import { serviceFormFields } from "../render/fields";
import { escapeHtml, formatBalance } from "../render/format";
import { ht, t } from "../render/i18n";
import { imageChoice } from "../render/image";
import { instancesChoice } from "../render/instances";
import { notReady, notReadyLine } from "../render/not_ready";
import { localDockerGap, renderPreflight } from "../render/preflight";
import { routeChoice, routedDeployText, runRouteDeploy, wizardAfterNav } from "../render/route";
import { thirdPartyAckGiven } from "../render/third_party";
import { REVEAL_MS, type PhrasePanelView, phraseWords, pickPositions, renderPhrasePanel, seedFileVar, walletChoiceRefusal, walletDeployAnswer, wordsMatch } from "../render/wallet";
import { runWorkerDeploy, whereChoice, workerDeployText } from "../render/where";
import { categoryTile, renderWizardServiceSetup, serviceTile, wizardServiceDeployedMark, wizardSummaryStatus } from "../render/wizard";
import type { AdminStep, AppState, CredentialCheckResult, Deployment, Payout, PreflightReport, RouteState, Service, WalletChoice, WalletDeployResult, WorkerTarget } from "../wails";
import { useStateOf } from "../render/domain";
import { hasBalanceReader } from "../render/actions";

export let wizardStep = 1;

let wizardCategories: string[] = [];

export let wizardSelected: string[] = [];

// The Route box's pick per slug (a proxy id, null for this computer's own IP), kept so
// a redraw of the wizard does not put an unsaved proxy choice back to Direct. Cleared
// when the wizard opens or closes, and on a tab or Add service click (wizardAfterNav).
let wizardRouteDrafts: Record<string, number | null> = {};

// The Where box's pick per slug (a worker id, null for this computer), kept and
// cleared as the Route box's picks are (render/where.ts).
let wizardWhereDrafts: Record<string, number | null> = {};

export const wizardPreflightDraws = new Map<string, () => void>();

/** Why this version cannot set a service up, or "". The Setup step then shows what is known
 *  about a service, asks for nothing, and there is no summary after it. */
const closed = () => lacks(SaveCredentials) || lacks(DeployService);

const wizardDeployFeedback: Record<string, DeployFeedback> = {};

// The device step after a local deploy: the values it reads, and whether a state
// read after the deploy said the service is in use. The step is drawn from the
// current state on every draw (wizardFeedback), never kept as text, so a removal
// or an unknown read takes its account link away.
const wizardDeviceLinks: Record<string, { values: Record<string, string>; seenInUse: boolean }> = {};

/**
 * Record when a retained post-deploy entry is later seen in use by any state
 * refresh (even when the wizard card is not open). Unknown reads stay
 * non-destructive.
 */
export function syncWizardDeviceLinks(current: AppState | null) {
  if (!current) return;
  for (const [slug, link] of Object.entries(wizardDeviceLinks)) {
    if (useStateOf(current, slug) === true) link.seenInUse = true;
  }
}

/**
 * The note next to Deploy as the current state allows it. An "ok" answer whose
 * service a later read found in use, and which the current read finds not in use,
 * was removed since: the note and its device step go.
 */
function wizardFeedback(slug: string): DeployFeedback | undefined {
  const feedback = wizardDeployFeedback[slug];
  if (!feedback || feedback.kind !== "ok") return feedback;
  const link = wizardDeviceLinks[slug];
  const inUse = useStateOf(state, slug);
  if (link && inUse === true) link.seenInUse = true;
  if (link?.seenInUse && inUse === false) {
    delete wizardDeployFeedback[slug];
    delete wizardDeviceLinks[slug];
    return undefined;
  }
  if (!link) return feedback;
  const detail = deviceLinkText(state?.services?.find((service) => service.slug === slug), link.values,
    state?.addedDevices?.[slug] || "", state?.retryingDevices?.[slug] || "", inUse);
  return { ...feedback, detail };
}

function wizardCard(service: Service): string {
  return renderWizardServiceSetup(service, state?.collectorFields, state?.hostname, state?.summary?.breakdown, deploymentOf(service.slug)?.customImage, state?.scaling?.[service.slug], deploymentOf(service.slug)?.instances, state?.route, wizardRouteDrafts[service.slug], state?.config?.sessionConsent, Boolean(deploymentOf(service.slug)), state?.workerTargets, wizardWhereDrafts[service.slug], wizardFeedback(service.slug), state?.credentialChecks, useStateOf(state, service.slug), state?.balanceReaders, Boolean(state?.pairing), closed());
}

/**
 * Redraw one open card's provider links from the current state, after a save or a
 * deploy changed what the backend says: the signup strip and referral note, the
 * daily reward and the note next to Deploy. The inputs are not touched, so what the
 * user typed stays.
 */
/**
 * Every open card's provider links, after the in-use read changed (main.ts). With
 * readers, also what follows which balances this Desktop reads (a join, a leave):
 * the tips, a consented app's install line, and the action row's Save and Collect,
 * so a pool's Check pool balance turns into Save.
 */
export function redrawWizardLinksAll(readers = false) {
  for (const card of document.querySelectorAll<HTMLElement>("[data-form-slug]")) {
    const slug = card.dataset.formSlug || "";
    redrawWizardLinks(slug);
    if (readers) {
      redrawWizardParts(slug, [`[data-reader-tips]`, `[data-session-install]`]);
      syncWizardActions(slug);
    }
  }
}

// The action row is never replaced: its buttons carry their click listeners, and
// the preflight holds the Deploy button to enable it. A Save or Collect that is no
// longer offered goes; one that is now offered is added and wired.
function syncWizardActions(slug: string) {
  const row = document.querySelector<HTMLElement>(`[data-wizard-actions="${CSS.escape(slug)}"]`);
  const service = state?.services?.find((item) => item.slug === slug);
  if (!row || !service) return;
  const fresh = document.createElement("div");
  fresh.innerHTML = wizardCard(service);
  const want = fresh.querySelector<HTMLElement>("[data-wizard-actions]");
  if (!want) return;
  const deploy = row.querySelector<HTMLButtonElement>('[data-wizard-action="deploy"]');
  for (const action of ["save", "collect"]) {
    const have = row.querySelector<HTMLButtonElement>(`[data-wizard-action="${action}"]`);
    const next = want.querySelector<HTMLButtonElement>(`[data-wizard-action="${action}"]`);
    if (have && !next) {
      have.remove();
    } else if (!have && next) {
      if (action === "save") {
        if (deploy) deploy.before(next); else row.prepend(next);
      } else if (deploy) deploy.after(next); else row.append(next);
      wireWizardAction(next);
    } else if (have && next) {
      have.textContent = next.textContent;
    }
  }
}

function redrawWizardLinks(slug: string) {
  redrawWizardParts(slug, [`[data-link-parts]`, `[data-daily-reward]`, `[data-deploy-panel]`]);
}

function redrawWizardParts(slug: string, parts: string[]) {
  const card = document.querySelector<HTMLElement>(`[data-form-slug="${CSS.escape(slug)}"]`);
  const service = state?.services?.find((item) => item.slug === slug);
  if (!card || !service) return;
  const fresh = document.createElement("div");
  fresh.innerHTML = wizardCard(service);
  for (const selector of parts) {
    const now = card.querySelector(selector);
    const next = fresh.querySelector(selector);
    if (now && next && !(selector === "[data-deploy-panel]" && isConsentPanelActive(now))) now.replaceWith(next);
  }
}

const wizardDeploying = new Map<string, WizardDeploySettings>();

export function openWizard(input?: string | Event) {
  closeWizardDeployDrafts();
  const slug = typeof input === "string" ? input : "";
  setActiveView("wizard");
  wizardStep = slug ? 3 : 1;
  wizardSelected = slug ? [slug] : [];
  wizardRouteDrafts = {};
  wizardWhereDrafts = {};
  const service = state?.services.find((svc) => svc.slug === slug);
  wizardCategories = service ? [service.category] : wizardCategoryChoices(state?.services || []).slice(0, 1);
  render();
}

export function renderSetupWizard(current: AppState) {
  const services = current.services || [];
  const categories = wizardCategoryChoices(services);
  const filtered = services.filter((svc) => wizardCategories.includes(svc.category));
  const selectedServices = services.filter((svc) => wizardSelected.includes(svc.slug));
  drawPage(`
    <div class="app-layout">
      <div class="main-content">
        ${topbar("wizard", current)}
      <main class="page-content setup-content">
        ${pageHead(t("main.wizard.title"), `<button class="btn btn-ghost btn-sm" id="close-wizard">${ht("main.wizard.backToDashboard")}</button>`)}
        ${closed() ? "" : `<p class="page-lede">${ht("main.wizard.lede")}</p>`}
        ${notReady(current, "services") ? notReadyLine() : `${renderWizardProgress()}
        <section class="panel wizard-panel active">
          ${wizardStep === 1 ? renderWizardCategories(categories) : ""}
          ${wizardStep === 2 ? renderWizardServices(filtered) : ""}
          ${wizardStep === 3 ? renderWizardSetup(selectedServices) : ""}
          ${wizardStep === 4 ? renderWizardSummary(selectedServices) : ""}
        </section>
        <div class="wizard-footer">
          ${wizardStep === 1 ? "<span></span>" : `<button class="secondary" id="wizard-prev">${ht("main.wizard.back")}</button>`}
          ${wizardStep === 3 && closed() ? "" : `<button class="primary" id="wizard-next" aria-describedby="wizard-choose" ${(wizardStep === 1 && !wizardCategories.length) || (wizardStep === 2 && !wizardSelected.length) ? "disabled" : ""}>${wizardStep === 4 ? ht("main.wizard.goToDashboard") : wizardStep === 3 ? ht("main.wizard.toSummary") : ht("main.wizard.next")}</button>`}
        </div>`}
      </main>
        ${pageFoot()}
      </div>
    </div>
  `, (page) => wireWizard(page, services, selectedServices), wizardStep === 3 ? `3 ${wizardSelected.join(" ")}` : String(wizardStep));
  if (closed()) return;
  for (const service of selectedServices) {
    drawWizardCheck(service.slug);
    void hydrateWizardForm(service);
    void hydrateWizardPreflight(service);
    void hydratePayouts(service);
  }
}

function wireWizard(page: ParentNode, services: Service[], selectedServices: Service[]) {
  page.querySelector("#close-wizard")?.addEventListener("click", closeWizard);
  page.querySelector("#wizard-prev")?.addEventListener("click", () => {
    if (wizardStep > 1) {
      wizardStep -= 1;
      render();
    }
  });
  page.querySelector("#wizard-next")?.addEventListener("click", () => {
    if (wizardStep === 1 && wizardCategories.length === 0) return;
    if (wizardStep === 2 && wizardSelected.length === 0) return;
    if (wizardStep === 4) {
      closeWizard();
      return;
    }
    wizardStep += 1;
    render();
  });
  page.querySelectorAll<HTMLButtonElement>("[data-category]").forEach((button) => {
    button.addEventListener("click", () => {
      const category = button.dataset.category || "";
      wizardCategories = wizardCategories.includes(category)
        ? wizardCategories.filter((item) => item !== category)
        : [...wizardCategories, category];
      wizardSelected = wizardSelected.filter((slug) => {
        const service = services.find((svc) => svc.slug === slug);
        return service ? wizardCategories.includes(service.category) : false;
      });
      render();
    });
  });
  page.querySelectorAll<HTMLButtonElement>("[data-wizard-service]").forEach((button) => {
    button.addEventListener("click", () => {
      const slug = button.dataset.wizardService || "";
      wizardSelected = wizardSelected.includes(slug)
        ? wizardSelected.filter((item) => item !== slug)
        : [...wizardSelected, slug];
      render();
    });
  });
  page.querySelectorAll<HTMLSelectElement>("[data-wizard-route]").forEach((select) => {
    select.addEventListener("change", () => {
      wizardRouteDrafts[select.dataset.wizardRoute || ""] = routeChoice(select.value);
      // A tick is consent for the route it was given with.
      select.closest(".route-choice")?.querySelectorAll<HTMLInputElement>("[data-wizard-route-ack]").forEach((tick) => { tick.checked = false; });
    });
  });
  page.querySelectorAll<HTMLSelectElement>("[data-wizard-where]").forEach((select) => {
    select.addEventListener("change", () => {
      select.setCustomValidity("");
      wizardWhereDrafts[select.dataset.wizardWhere || ""] = whereChoice(select.value);
      wizardPreflightDraws.get(select.dataset.wizardWhere || "")?.();
    });
  });
  page.querySelectorAll<HTMLButtonElement>("[data-wizard-action]").forEach(wireWizardAction);
  page.querySelectorAll<HTMLButtonElement>("[data-credential-check]").forEach((button) => {
    const slug = button.dataset.credentialCheck || "";
    button.addEventListener("click", () => void testWizardLogin(slug));
    for (const input of wizardCredentialInputs(slug, page)) input.addEventListener("input", () => invalidateWizardCheck(slug));
  });
  page.querySelectorAll<HTMLButtonElement>("[data-compose-export]").forEach((button) => {
    button.addEventListener("click", () => {
      const slug = button.dataset.composeExport || "";
      const arch = document.querySelector<HTMLSelectElement>(`[data-compose-arch="${slug}"]`)?.value || "";
      void exportCompose([slug], arch, slug);
    });
  });
  page.querySelectorAll<HTMLButtonElement>("[data-compose-export-selection]").forEach((button) => {
    button.addEventListener("click", () => {
      const slugs = (button.dataset.composeExportSelection || "").split(" ").filter(Boolean);
      const arch = document.querySelector<HTMLSelectElement>(`[data-compose-arch="selection"]`)?.value || "";
      void exportCompose(slugs, arch, "compose-selection");
    });
  });
  wireSessionConsent(page);
  // What this version cannot do yet is off, and says so.
  for (const [why, buttons] of [
    [lacks(ExportCompose), "[data-compose-export], [data-compose-export-selection]"],
    [lacks(AcceptSessionRisk), "[data-session-tick], [data-session-accept]"],
  ]) {
    if (why) page.querySelectorAll<HTMLButtonElement | HTMLInputElement>(buttons).forEach((one) => Object.assign(one, { disabled: true, title: why }));
  }
  wireWalletChoices(page);
  fillNewWalletPanel(page);
  for (const service of selectedServices) {
    const box = page.querySelector<HTMLElement>(payoutBox(service.slug));
    const known = payoutsRead.get(service.slug);
    if (box && known !== undefined) {
      box.innerHTML = payoutLedger(service, known, payoutsWhy.get(service.slug));
      wirePayouts(service, box);
    }
    if (service.collector?.accrual !== "pool") continue;
    wizardCredentialInputs(service.slug, page).forEach((input) => {
      input.addEventListener("input", () => {
        // The balance shown, and one that is on its way, is that of another address.
        collectReads.of(service.slug).end();
        showPoolBalance(service);
        sayOutput(service.slug, "");
      });
    });
  }
}

// The payout ledger under a service's card: the list as last read, its record form and its
// Remove buttons. A record or a removal is in the list at once, and refreshes the summary in
// place (not a full render).
const payoutReads = new ReadsByName("wizard");
// null: the list could not be read. The form to record one is there all the same.
const payoutsRead = new Map<string, Payout[] | null>();
// Why it could not, when this version cannot read it yet.
const payoutsWhy = new Map<string, string | undefined>();
const payoutBox = (slug: string) => `[data-payouts-slug="${slug}"]`;

function drawPayouts(service: Service, payouts: Payout[] | null, why?: string) {
  payoutsRead.set(service.slug, payouts);
  payoutsWhy.set(service.slug, why);
  const box = document.querySelector<HTMLElement>(payoutBox(service.slug));
  if (box) draw(box, payoutLedger(service, payouts, why), (list) => wirePayouts(service, list));
}

// Check again. It throws when it fails: only a read that worked frees the form.
async function readPayouts(service: Service) {
  const counts = payoutReads.of(service.slug).begin();
  const payouts = await ListPayouts(service.slug);
  if (counts()) drawPayouts(service, payouts);
}

async function hydratePayouts(service: Service) {
  await payoutReads.of(service.slug).read(() => ListPayouts(service.slug), (payouts) => drawPayouts(service, payouts), (error) => {
    // A list that was read before stays.
    if (payoutsRead.get(service.slug)) payoutFailed(error);
    else drawPayouts(service, null, error instanceof NotReady ? error.message : undefined);
  });
}

const payoutFailed = (error: unknown) => showErrorToast({scope: "cash-out", error: String(error)});

function wirePayouts(service: Service, list: ParentNode) {
  list.querySelector<HTMLButtonElement>("[data-record-payout]")?.addEventListener("click", () => recordPayout(service));
  list.querySelectorAll<HTMLButtonElement>("[data-remove-payout]").forEach((button) => {
    button.addEventListener("click", () => removePayout(service, Number(button.dataset.removePayout)));
  });
}

function recordPayout(service: Service) {
  const form = `${payoutBox(service.slug)} .payout-record`;
  const field = (name: string) => document.querySelector<HTMLInputElement>(`${form} [data-payout-field="${name}"]`)?.value.trim() ?? "";
  const amount = Number(field("amount"));
  if (!(amount > 0)) {
    payoutFailed(t("main.payout.enterAmount"));
    return;
  }
  const [currency, method, date] = [field("currency"), field("method"), field("date")];
  void send(form, () => RecordPayout(service.slug, amount, currency, method, date), (payout) => {
    if (payout.fxRateUsd === null || payout.fxRateUsd === undefined) {
      showInfoToast({scope: "cash-out", message: t("main.payout.noRate")});
    }
    closeForm(form);
    return afterPayoutChange(service, [payout, ...(payoutsRead.get(service.slug) ?? [])]);
  }, payoutFailed, { readAgain: () => readPayouts(service) });
}

async function removePayout(service: Service, id: number) {
  if ((await ask(t("main.payout.removeConfirm"))) !== "yes") return;
  void send(`[data-remove-payout="${id}"]`, () => RemovePayout(id), () =>
    afterPayoutChange(service, (payoutsRead.get(service.slug) ?? []).filter((payout) => payout.id !== id)),
  payoutFailed, { readAgain: () => readPayouts(service) });
}

async function afterPayoutChange(service: Service, payouts: Payout[]) {
  drawPayouts(service, payouts);
  void hydratePayouts(service);
  await loadSummary();
}

function renderWizardProgress() {
  const labels = [ht("main.wizard.step.categories"), ht("main.wizard.step.services"), ht("main.wizard.step.setup"), ...(closed() ? [] : [ht("main.wizard.step.summary")])];
  return `
    <div class="wizard-progress">
      ${labels.map((label, index) => {
        const step = index + 1;
        return `
          <div class="wizard-step ${wizardStep === step ? "active" : step < wizardStep ? "completed" : ""}">
            <span class="wizard-step-number">${step}</span>
            <span class="wizard-step-label">${label}</span>
          </div>
          ${step < labels.length ? `<div class="wizard-step-connector ${step < wizardStep ? "completed" : ""}"></div>` : ""}
        `;
      }).join("")}
    </div>
  `;
}

function renderWizardCategories(categories: string[]) {
  return `
    <h2>${ht("main.wizard.categories.title")}</h2>
    <p class="muted" id="wizard-choose">${ht("main.wizard.categories.lede")}</p>
    <div class="wizard-category-grid">
      ${categories.map((category) => categoryTile(
        wizardCategoryName(category), wizardCategoryCopy(category), category, wizardCategories.includes(category),
      )).join("")}
    </div>
  `;
}

// A category card's title. The wizard has always written DePIN as "Depin"; the
// catalog's kind names (kindLabel) give every other one the same word.
function wizardCategoryName(category: string) {
  return category === "depin" ? capitalize(category) : kindLabel(category) || capitalize(category);
}

function renderWizardServices(services: Service[]) {
  return `
    <h2>${ht("main.wizard.services.title")}</h2>
    <p class="muted" id="wizard-choose">${ht("main.wizard.services.lede")}</p>
    <div class="wizard-service-grid">
      ${services.map((service) => serviceTile(service, wizardSelected.includes(service.slug), wizardServiceDeployedMark(service.slug, state))).join("") || `<p class="muted">${ht("main.wizard.services.none")}</p>`}
    </div>
  `;
}

function renderWizardSetup(services: Service[]) {
  if (services.length === 0) {
    return `<p class="muted">${ht("main.wizard.setup.none")}</p>`;
  }
  return `
    <h2>${ht(closed() ? "main.wizard.step.setup" : "main.wizard.setup.title")}</h2>
    ${closed() ? "" : `<p class="muted">${ht("main.wizard.setup.lede")}</p>
    ${composeSelectionExport(services)}`}
    <div class="wizard-setup-list">
      ${services.map(wizardCard).join("")}
    </div>
  `;
}

function renderWizardSummary(services: Service[]) {
  return `
    <div class="wizard-summary">
      <h2>${ht("main.wizard.summary.title")}</h2>
      <p class="muted">${ht("main.wizard.summary.lede")}</p>
      <div class="earnings-breakdown" id="wizard-runtime-summary">${wizardSummaryServices(services)}</div>
    </div>
  `;
}

export function wizardSummaryServices(services: Service[]) {
  return services.map((service) => {
    const gap = state && wizardWhereDrafts[service.slug] == null && localDockerGap(service, state.runtime);
    const status = wizardSummaryStatus(service, Boolean(gap), state?.balanceReaders, Boolean(state?.pairing));
    return `<div class="earning-chip"><span>${escapeHtml(service.name)}</span><strong>${status}</strong><small>${escapeHtml(service.category)}</small></div>`;
  }).join("");
}

function deploymentOf(slug: string): Deployment | undefined {
  return state?.deployments?.find((deployment) => deployment.slug === slug);
}

// The Image box's answer for a deploy: null keeps the recorded image (also when the
// card has no box at all), "" goes back to the catalog's.
function readWizardImage(slug: string): string | null {
  const input = document.querySelector<HTMLInputElement>(`[data-form-slug="${slug}"] [data-wizard-image]`);
  return input ? imageChoice(input.value, input.dataset.initial || "") : null;
}

// The Instances box's answer for a deploy: null keeps the recorded count (also when
// the card has no box, or the box is locked).
function readWizardInstances(slug: string): number | null {
  const input = document.querySelector<HTMLInputElement>(`[data-form-slug="${slug}"] [data-wizard-instances]`);
  return input ? instancesChoice(input.value, input.dataset.initial || "", input.disabled) : null;
}

// The Route box's answer: a proxy id, or null for this computer's own IP.
function readWizardRoute(slug: string): number | null {
  const select = document.querySelector<HTMLSelectElement>(`[data-form-slug="${slug}"] [data-wizard-route]`);
  return select ? routeChoice(select.value) : null;
}

// The Where box's answer: a worker id, or null for this computer.
function readWizardWhere(slug: string): number | null {
  const select = document.querySelector<HTMLSelectElement>(`[data-form-slug="${slug}"] [data-wizard-where]`);
  return select ? whereChoice(select.value) : null;
}

function missingWizardWorker(workerId: number | null): string {
  if (workerId === null || state?.workerTargets?.some((worker) => worker.id === workerId)) return "";
  return t("main.wizard.workerUnavailable");
}

function closeWizard() {
  dropNewWalletPhrase();
  wizardStep = 1;
  wizardRouteDrafts = {};
  wizardWhereDrafts = {};
  showView("dashboard");
}

// A click on a tab starts the wizard over, at the step wizardAfterNav says.
export function resetWizardForNav(view: View) {
  // Default only on entry. Redrawing after the last deselection must keep it off.
  if (view === "wizard" && !wizardCategories.length) {
    wizardCategories = wizardCategoryChoices(state?.services || []).slice(0, 1);
  }
  ({ step: wizardStep, drafts: wizardRouteDrafts } = wizardAfterNav(view, wizardStep));
  wizardWhereDrafts = {};
}

export function closeWizardDeployDrafts() {
  for (const slug of wizardChecks.keys()) wizardCredentialEdits.edited(slug);
  wizardChecks.clear();
  for (const input of root.querySelectorAll<HTMLInputElement>("[data-wizard-env]")) {
    if (input.type === "password") input.value = "";
  }
  for (const settings of wizardDeploying.values()) {
    settings.open = false;
    clearRequestSecrets(settings.values, settings.secretKeys, settings.wallet);
  }
  for (const feedback of Object.values(wizardDeployFeedback)) delete feedback.retrySecret;
}

function wizardCredentialInputs(slug: string, page: ParentNode = document) {
  return page.querySelectorAll<HTMLInputElement>(`[data-form-slug="${CSS.escape(slug)}"] [data-wizard-env]`);
}

function markWizardSecretsSaved(slug: string, keys: string[]) {
  for (const input of wizardCredentialInputs(slug)) {
    if (input.type === "password" && keys.includes(input.dataset.wizardEnv || "")) {
      input.dataset.savedSecret = "true";
      input.placeholder = t("main.wizard.secretSaved");
    }
  }
}

const credentialReads = new ReadsByName("wizard");

async function hydrateWizardForm(service: Service) {
  // Not while a save runs: what is stored now is older than what is being sent, and the save
  // reads it again when it ends. A deploy does not, so a card that is opened meanwhile reads.
  const saving = document.querySelector(`[data-form-slug="${CSS.escape(service.slug)}"] > .credential-grid[inert]`) && !wizardDeploying.has(service.slug);
  if (saving) return;
  const inputs = wizardCredentialInputs(service.slug);
  const counts = credentialReads.of(service.slug).begin();
  try {
    const { values, savedSecrets } = await GetCredentials(service.slug);
    if (!counts()) return;
    for (const input of inputs) {
      if (!input.isConnected) continue;
      const key = input.dataset.wizardEnv || "";
      if (input.type === "password") {
        if (savedSecrets[key]) {
          input.dataset.savedSecret = "true";
          input.placeholder = t("main.wizard.secretSaved");
        }
      } else if (input.value === input.defaultValue && values[key] && input.value !== values[key]) {
        input.defaultValue = input.value = values[key];
        invalidateWizardCheck(service.slug);
      }
    }
  } catch (error) {
    // The form that asked is gone, or a newer one asked again.
    if (counts() && [...inputs].some((input) => input.isConnected)) showErrorToast({scope: "credentials", error: String(error)});
  }
}

// The pre-deploy check, filled in beside the Deploy button once the backend has
// answered. It runs after the card is on screen because it talks to the container
// runtime for the engine architecture. The shared Docker status drives the local
// Deploy button and setup message while those findings load.
async function hydrateWizardPreflight(service: Service) {
  let report: PreflightReport | null = null;
  let notReady = "";
  const draw = () => {
    const slot = document.querySelector<HTMLDivElement>(`[data-preflight-slug="${service.slug}"]`);
    if (!slot || !state) return;
    const worker = readWizardWhere(service.slug);
    const gap = localDockerGap(service, state.runtime);
    const deploy = document.querySelector<HTMLButtonElement>(`[data-wizard-action="deploy"][data-slug="${service.slug}"]`);
    if (deploy && !service.manualOnly) {
      deploy.disabled = worker === null && !!gap;
      if (deploy.disabled) deploy.setAttribute("aria-describedby", slot.id);
      else deploy.removeAttribute("aria-describedby");
    }
    slot.innerHTML = notReady && worker === null && !gap
      ? `<p class="tip" role="status" data-not-ready>${escapeHtml(notReady)}</p>`
      : renderPreflight(report, worker, gap, service);
    slot.querySelector('[data-view="runtime"]')?.addEventListener("click", () => {
      ({ step: wizardStep, drafts: wizardRouteDrafts } = wizardAfterNav("runtime", wizardStep));
      wizardWhereDrafts = {};
      requestScrollReset();
      showView("runtime");
    });
  };
  wizardPreflightDraws.set(service.slug, draw);
  draw();
  try {
    report = await PreflightService(service.slug);
  } catch (error) {
    // No panel after an error: an empty one would look like an answer.
    if (error instanceof NotReady) notReady = error.message;
  }
  if (wizardPreflightDraws.get(service.slug) === draw) draw();
}

// What a save or a deploy sends. A deploy takes the typed secrets out of their inputs.
function readWizardForm(slug: string, takeSecrets: boolean) {
  invalidateWizardCheck(slug);
  const values: Record<string, string> = {};
  const savedSecrets: Record<string, boolean> = {};
  const secretKeys: string[] = [];
  for (const input of wizardCredentialInputs(slug)) {
    const key = input.dataset.wizardEnv || "";
    values[key] = input.value;
    if (input.type === "password") {
      if (input.dataset.savedSecret) savedSecrets[key] = true;
      secretKeys.push(key);
      if (takeSecrets) input.value = "";
    }
  }
  const typedSecrets = secretKeys.filter((key) => values[key].trim());
  return { values, savedSecrets, secretKeys, typedSecrets };
}

const wizardCredentialEdits = credentialEdits();

// Store only the outcome, never the submitted fields. A redraw replaces the
// button and result line while the request can still be in flight.
const wizardChecks = new Map<string, CredentialCheckResult | "pending">();

function drawWizardCheck(slug: string) {
  const button = root.querySelector<HTMLButtonElement>(`[data-credential-check="${CSS.escape(slug)}"]`);
  if (!button) return;
  const result = wizardChecks.get(slug);
  button.disabled = result === "pending";
  const line = button.parentElement?.querySelector<HTMLElement>("[data-credential-check-result]");
  if (!line) return;
  line.innerHTML = result ? renderCredentialCheck(result, button.dataset.serviceName || slug) : "";
  const tone = result ? credentialCheckTone(result) : "";
  line.className = `credential-check ${tone === "ok" ? "text-success" : tone === "warn" ? "text-warn" : "muted"}`;
}

function invalidateWizardCheck(slug: string) {
  if (!wizardChecks.delete(slug)) return;
  wizardCredentialEdits.edited(slug);
  drawWizardCheck(slug);
}

async function testWizardLogin(slug: string) {
  const values: Record<string, string> = {};
  const secretKeys: string[] = [];
  for (const input of wizardCredentialInputs(slug)) {
    const key = input.dataset.wizardEnv || "";
    values[key] = input.value;
    if (input.type === "password") secretKeys.push(key);
  }
  const unchanged = wizardCredentialEdits.start(slug);
  wizardChecks.set(slug, "pending");
  drawWizardCheck(slug);
  try {
    const request = sendCredentialRequest(values, secretKeys, (fields) => TestServiceCredentials(slug, fields));
    clearRequestSecrets(values, secretKeys);
    const result = await request;
    if (unchanged()) wizardChecks.set(slug, result);
  } catch (error) {
    if (!unchanged()) return;
    wizardChecks.delete(slug);
    showErrorToast({scope: "credentials", error: String(error)});
  } finally {
    clearRequestSecrets(values, secretKeys);
    drawWizardCheck(slug);
  }
}

function clearRequestSecrets(values: Record<string, string>, keys: string[], wallet?: WalletChoice) {
  for (const key of keys) delete values[key];
  if (wallet) wallet.phrase = "";
}

// Tauri serializes the arguments during the call. Drop the secret fields
// before awaiting the reply or refreshing the app.
function sendCredentialRequest<T>(
  values: Record<string, string>, keys: string[], send: (request: Record<string, string>) => Promise<T>,
): Promise<T> {
  const request = { ...values };
  try {
    return send(request);
  } finally {
    clearRequestSecrets(request, keys);
  }
}

// A typed value the catalog constrains (the input carries its pattern) is checked
// in the browser first, so a password pasted where a UUID API key belongs is
// pointed at in the form instead of coming back as a backend error after a save.
// The backend check stays authoritative: this is the early warning, not the gate.
function firstInvalidWizardInput(slug: string): HTMLInputElement | null {
  for (const input of document.querySelectorAll<HTMLInputElement>(`[data-form-slug="${slug}"] [data-wizard-env]`)) {
    if (input.pattern && input.value.trim() && !input.checkValidity()) return input;
  }
  return null;
}

function wireWizardAction(button: HTMLButtonElement) {
  button.addEventListener("click", () => {
    const slug = button.dataset.slug || "";
    const action = button.dataset.wizardAction || "";
    if (action === "deploy") {
      const where = button.closest("[data-form-slug]")?.querySelector<HTMLSelectElement>("[data-wizard-where]");
      const workerId = whereChoice(where?.value);
      const refusal = missingWizardWorker(workerId);
      where?.setCustomValidity(refusal);
      if (refusal) where?.reportValidity();
    }
    runWizardAction(slug, action);
  });
}

// What a save or a deploy locks: every field and button of the card that it sends or that
// starts another one. Its links, its question and its cash-outs stay usable.
const cardArea = (slug: string) => [
  ".actions", ".credential-grid", ".credential-check-row", ".wallet-choice", ".instances-choice", ".where-choice", ".route-choice", ".image-choice", ".third-party-ack",
].map((part) => `[data-form-slug="${slug}"] > ${part}`).join(", ");

function sayOutput(slug: string, text: string) {
  const output = document.querySelector<HTMLPreElement>(`[data-output-slug="${slug}"]`);
  if (!output) return;
  output.textContent = text;
  if (text) output.scrollIntoView({ block: "center" });
}

/** An error under the card, or as a toast when the card is gone. */
function sayFailed(slug: string, error: unknown) {
  if (document.querySelector(`[data-output-slug="${slug}"]`)) sayOutput(slug, String(error));
  else showErrorToast({scope: "credentials", error: String(error)});
}

// The Collect that runs for each service. A login that is sent ends it: its answer is that of the older one.
const collecting = new Map<string, object>();

/** Sends the login of a card, to save it or to deploy with it. */
function sendLogin<T>(slug: string, values: Record<string, string>, secretKeys: string[], send: (request: Record<string, string>) => Promise<T>): Promise<T> {
  collecting.delete(slug);
  return sendCredentialRequest(values, secretKeys, send);
}

// The card that asked for it. Another address in the card ends it: its balance is not shown there.
const collectReads = new ReadsByName("wizard");

function showPoolBalance(pool: Service, balance?: Parameters<typeof renderPayoutFacts>[1]) {
  const facts = document.querySelector<HTMLElement>(`[data-form-slug="${pool.slug}"] [data-payout-facts]`);
  if (facts) facts.innerHTML = renderPayoutFacts(pool, balance);
}

function runWizardAction(slug: string, action: string) {
  const workerId = action === "deploy" ? readWizardWhere(slug) : null;
  const invalid = workerId === null ? firstInvalidWizardInput(slug) : null;
  if (invalid && action === "save") {
    invalid.reportValidity();
    sayOutput(slug, t("main.wizard.badShape", {field: invalid.dataset.wizardEnv ?? ""}));
    return;
  }
  if (action === "deploy") {
    invalid?.reportValidity();
    // The write ends when the deploy did. What follows runs when the card is free again.
    void send(cardArea(slug), async () => {
      try {
        return await wizardDeploy(slug, workerId, invalid ? invalid.dataset.wizardEnv || t("main.wizard.thisField") : undefined);
      } finally {
        const settings = wizardDeploying.get(slug);
        if (settings) clearRequestSecrets(settings.values, settings.secretKeys, settings.wallet);
        wizardDeploying.delete(slug);
      }
    }, (after) => after(), (error) => sayDeploy(slug, "failed", deployErrorText(error)));
    return;
  }
  if (action !== "save" && action !== "collect") return;
  // The backend refuses a Collect for a service it has no balance reader for, and the
  // card hides the button then. A card drawn before the list arrived still only saves.
  const reads = () => action === "collect" && hasBalanceReader(slug, state?.balanceReaders);
  const collect = reads();
  const service = state?.services?.find((item) => item.slug === slug);
  // The stored values that are on their way are older than what is sent now. Read again
  // afterwards, also when the save failed: they fill what the user left alone.
  credentialReads.of(slug).end();
  const readStored = () => { if (service) void hydrateWizardForm(service); };
  const { values, secretKeys, typedSecrets } = readWizardForm(slug, false);
  void send(cardArea(slug), () => {
    const saved = sendLogin(slug, values, secretKeys, (request) => SaveCredentials(slug, request));
    clearRequestSecrets(values, secretKeys);
    return saved;
  }, async () => {
    formSaved(`[data-form-slug="${slug}"] [data-wizard-env]`);
    markWizardSecretsSaved(slug, typedSecrets);
    readStored();
    const feedback = wizardDeployFeedback[slug];
    if (feedback?.retrySecret) {
      delete feedback.retrySecret;
      setWizardDeployFeedback(slug, feedback);
    }
    // The save can outlast a join: the server reads the balances from then on, and
    // the backend refuses a Collect here, so only the save is done.
    if (collect && reads()) {
      collectFromCard(slug);
      return;
    }
    sayOutput(slug, t("main.wizard.credentialsSaved"));
    // A save can put a service in use (an account saved for a node), so the
    // card's links follow the backend's new answer.
    try {
      await loadAppState();
    } catch (error) {
      sayOutput(slug, `${t("main.wizard.credentialsSaved")} ${t("main.deploy.refreshFailed")} ${deployErrorText(error)}`);
    }
    redrawWizardLinks(slug);
  }, (error) => {
    sayFailed(slug, error);
    readStored();
  }, { readAgain: () => GetCredentials(slug) });
}

// Reads the balance after a save. That can take long and changes nothing in the card, so
// only its own button waits.
function collectFromCard(slug: string) {
  const pool = state?.services?.find((service) => service.slug === slug && service.collector?.accrual === "pool");
  const counts = collectReads.of(slug).begin();
  const mine = {};
  collecting.set(slug, mine);
  const newest = () => collecting.get(slug) === mine;
  if (pool) showPoolBalance(pool);
  void send(`[data-wizard-action="collect"][data-slug="${slug}"]`, () => CollectService(slug), async (record) => {
    if (newest() && counts()) {
      if (pool) showPoolBalance(pool, record.error ? null : { amount: record.balance, currency: record.currency });
      sayOutput(slug, record.error || (pool ? t("main.wizard.poolUpdated") : t("main.service.collected", {amount: formatBalance(record.balance, record.currency)})));
    }
    await loadAppState().catch((error) => sayFailed(slug, error));
    redrawWizardLinks(slug);
  }, (error) => { if (newest() && counts()) sayFailed(slug, error); });
}

function setWizardDeployFeedback(slug: string, status: DeployFeedback) {
  wizardDeployFeedback[slug] = status;
  const panel = document.querySelector<HTMLDivElement>(`[data-deploy-panel="${CSS.escape(slug)}"]`);
  if (!panel) return;
  panel.innerHTML = renderDeployFeedback(wizardFeedback(slug));
  panel.scrollIntoView({ block: "nearest" });
}

function sayDeploy(slug: string, kind: DeployStatus["kind"], text: string) {
  setWizardDeployFeedback(slug, { kind, text });
}

interface WizardDeploySettings {
  open: boolean;
  values: Record<string, string>;
  proxyId: number | null;
  image: string | null;
  instances: number | null;
  route: RouteState | null | undefined;
  secretKeys: string[];
  typedSecrets: string[];
  wallet?: WalletChoice;
}

// A deploy from the card: every field marked * is filled, and when Windows will
// show its admin prompt, CashPilot's own screen comes first. Then the deploy, whose
// answer replaces "Deploying..." next to Deploy however it ends.
// Answers with what is left to do then: mark what is missing, or read the state again.
async function wizardDeploy(slug: string, workerId: number | null, invalidField?: string): Promise<() => unknown> {
  const service = state?.services?.find((item) => item.slug === slug);
  const name = service?.name || slug;
  const fields = service && !service.custom ? serviceFormFields(service, state?.collectorFields) : [];
  const { values, secretKeys, typedSecrets, savedSecrets } = readWizardForm(slug, true);
  const settings: WizardDeploySettings = {
    open: true, values, secretKeys, typedSecrets,
    proxyId: readWizardRoute(slug),
    image: readWizardImage(slug),
    instances: readWizardInstances(slug),
    route: state?.route,
    wallet: workerId === null && seedFileVar(service) ? readWalletChoice(slug) : undefined,
  };
  wizardDeploying.set(slug, settings);
  delete wizardDeviceLinks[slug];
  const restoreSecretEdits = () => {
    if (!settings.open) return false;
    let restored = false;
    for (const input of wizardCredentialInputs(slug)) {
      const key = input.dataset.wizardEnv || "";
      if (input.type === "password" && typedSecrets.includes(key) && values[key] && !input.value) {
        input.value = values[key];
        restored = true;
      }
    }
    clearRequestSecrets(values, secretKeys);
    return restored;
  };
  const say = (kind: DeployStatus["kind"], text: string) => {
    if (kind === "partial") {
      markWizardSecretsSaved(slug, typedSecrets);
      clearRequestSecrets(values, secretKeys);
    }
    const retrySecret = (kind === "failed" || kind === "cancelled") && restoreSecretEdits();
    setWizardDeployFeedback(slug, { kind, text, retrySecret, worker: workerId !== null });
  };
  const { proxyId, route } = settings;
  const replacesLocal = proxyId === null
    ? state?.deployments?.some((deployment) => deployment.slug === slug)
    : route?.recorded?.[slug] === proxyId;
  let followUp: DeployAnswer["followUp"];
  const outcome = await runCheckedDeploy(fields, values, proxyId === null, t("main.deploy.deploying", {name}), {
    confirmReplace: ask,
    adminStep: () => DeployAdminStep(slug),
    askConsent: (step) => askDeployConsent(document.querySelector<HTMLDivElement>(`[data-deploy-panel="${CSS.escape(slug)}"]`), name, step),
    say,
    deploy: async (approval, worker) => {
      if (!settings.open) return { kind: "cancelled", text: t("main.deploy.setupClosed") };
      const answer = await deployFromCard(slug, settings, worker, approval);
      if (answer.kind === "ok") clearRequestSecrets(values, secretKeys);
      followUp = answer.followUp;
      return { ...answer, followUp: undefined };
    },
  }, {
    workerId,
    workers: state?.workerTargets,
    workerBusyText: (worker) => t("main.deploy.deployingToWorker", {name, worker: worker.name}),
    invalidField,
    savedSecrets,
    thirdPartyAck: thirdPartyAckGiven(service,
      Boolean(document.querySelector<HTMLInputElement>(`[data-third-party-ack="${CSS.escape(slug)}"]`)?.checked)),
    localReplacement: replacesLocal
      ? proxyId === null ? t("main.deploy.redeployHere", {name}) : t("main.deploy.redeployProxy", {name})
      : undefined,
  }).catch((error) => {
    say("failed", deployErrorText(error));
    return null;
  });
  const form = document.querySelector<HTMLElement>(`[data-form-slug="${slug}"]`);
  form?.querySelectorAll<HTMLInputElement>("[data-wizard-env]").forEach((input) => input.removeAttribute("aria-invalid"));
  if (outcome?.kind === "missing") {
    const keys = new Set(outcome.missing.map((field) => field.key));
    form?.querySelectorAll<HTMLInputElement>("[data-wizard-env]").forEach((input) => {
      if (keys.has(input.dataset.wizardEnv || "")) input.setAttribute("aria-invalid", "true");
    });
    setWizardDeployFeedback(slug, { kind: "missing", missing: outcome.missing, retrySecret: restoreSecretEdits() });
    return () => form?.querySelector<HTMLInputElement>('[aria-invalid="true"]')?.focus();
  }
  if (outcome?.kind === "cancelled") say("cancelled", cancelledText(outcome.stepKind));
  if (outcome?.kind === "blocked") say("failed", outcome.message);
  return async () => {
    if (outcome?.kind !== "done" || !followUp) return;
    await followUp.run().catch((error) => say("ok", `${outcome.answer.text}\n\n${followUp?.failure} ${deployErrorText(error)}`));
  };
}

// The deploy itself, once the card's checks passed: to a worker, with a wallet
// seed (Sia's hostd), or on this computer, directly or through a proxy. Every path
// answers with what the note next to Deploy says.
async function deployFromCard(
  slug: string, settings: WizardDeploySettings, worker: WorkerTarget | undefined, approval: AdminStep | null,
): Promise<DeployAnswer> {
  const { values, proxyId, image, instances, route, secretKeys, typedSecrets, wallet } = settings;
  // A yes counts only while its setup card is still open: closing it empties the secrets.
  const askHere = async (message: string) => (settings.open && (await ask(message)) === "yes" && settings.open ? "yes" : "no");
  if (worker) {
    const outcome = await runWorkerDeploy(slug, worker, proxyId, instances, {
      ask: askHere,
      deploy: (yes) => sendLogin(slug, values, secretKeys, (request) =>
        DeployToWorker(slug, { workerId: worker.id, values: request, image: image || "", ...yes }),
      ),
    });
    if (outcome.kind === "deployed") {
      if (!outcome.result.credentialWarning) markWizardSecretsSaved(slug, typedSecrets);
      return { kind: "ok", text: workerDeployText(outcome.result), followUp: { failure: t("main.deploy.refreshFailed"), run: () => refreshAfterDeploy(slug) } };
    }
    return { kind: "cancelled", text: outcome.kind === "refused" ? outcome.message : t("main.deploy.nothingDeployed") };
  }
  if (wallet) return runWalletDeploy(slug, values, image, instances, wallet, secretKeys, typedSecrets);
  const outcome = await runRouteDeploy(slug, proxyId, image, instances, route, {
    ask: askHere,
    routed: (proxyId) => sendLogin(slug, values, secretKeys, (request) =>
      DeployServiceRouted(slug, request, proxyId, readAcks("data-wizard-route-ack", slug)),
    ),
    direct: (leaves) => sendLogin(slug, values, secretKeys, (request) => {
      if (approval) return DeployServiceWithAdminApproval(slug, request, image, instances, leaves, approval);
      return leaves !== null ? DeployServiceLeavingRoute(slug, request, image, instances, leaves) : DeployService(slug, request, image, instances);
    }),
  });
  if (outcome.kind === "refused" || outcome.kind === "cancelled") {
    return { kind: "cancelled", text: outcome.kind === "refused" ? outcome.message : t("main.deploy.nothingDeployed") };
  }
  markWizardSecretsSaved(slug, typedSecrets);
  const followUp = {
    failure: t("main.deploy.refreshFailed"),
    run: async () => {
      wizardDeviceLinks[slug] = { values: deviceLinkValues(state?.services?.find((service) => service.slug === slug), values), seenInUse: false };
      await refreshAfterDeploy(slug);
    },
  };
  if (outcome.kind === "routed") {
    return { kind: "ok", text: routedDeployText(outcome.result, ""), followUp };
  }
  const deployment = outcome.deployment;
  // The box now holds what runs, so a second Deploy without an edit keeps it.
  const imageInput = document.querySelector<HTMLInputElement>(`[data-form-slug="${slug}"] [data-wizard-image]`);
  if (imageInput) {
    imageInput.defaultValue = imageInput.value = deployment.customImage || "";
    imageInput.dataset.initial = deployment.customImage || "";
  }
  const instancesInput = document.querySelector<HTMLInputElement>(`[data-form-slug="${slug}"] [data-wizard-instances]`);
  if (instancesInput) {
    instancesInput.defaultValue = instancesInput.value = String(deployment.instances || 1);
    instancesInput.dataset.initial = String(deployment.instances || 1);
  }
  const service = state?.services?.find((item) => item.slug === slug);
  return { kind: "ok", text: localDeployText(service), followUp };
}

// After a deploy: read the state again and redraw the card's links from it.
async function refreshAfterDeploy(slug: string) {
  await loadAppState();
  const link = wizardDeviceLinks[slug];
  if (link && useStateOf(state, slug) === true) link.seenInUse = true;
  redrawWizardLinks(slug);
}

// A wallet seed kept in a file (Sia's hostd; render/wallet.ts). The phrase is in this
// file's memory only while a panel shows it. newWallet stays from the deploy that made a
// wallet until its three words are checked back or the owner closes the panel: leaving the
// page takes the words away, and the panel asks again when it is back. Never in storage, a toast, the console or an error.
let newWallet: (PhrasePanelView & { words: string[] }) | null = null;

export function dropNewWalletPhrase() {
  if (!newWallet) return;
  newWallet.words.fill("");
  newWallet = { ...newWallet, words: [], step: "ask", positions: [], error: "" };
}

// They go from the screen as on the dashboard, and when the window is hidden. The owner can
// show them again. While three of them are asked back, none is on the screen.
let hidesAt: ReturnType<typeof setTimeout> | undefined;

export function hideNewWalletWords() {
  // A look can be under way: its answer finds another panel, also when the window is back by then.
  if (newWallet?.step === "ask") newWallet = { ...newWallet };
  if (newWallet?.step !== "show") return;
  dropNewWalletPhrase();
  fillNewWalletPanel();
}

function wordsShown() {
  clearTimeout(hidesAt);
  // The minute is that of these words. It does not end a later look that is under way.
  hidesAt = setTimeout(() => { if (newWallet?.step === "show") hideNewWalletWords(); }, REVEAL_MS);
}

// The owner has the words, or does not want them. From now on a look at them needs the name.
function endNewWallet() {
  if (newWallet) void WalletWordsWritten(newWallet.slug).catch((error) => showErrorToast(String(error)));
  dropNewWalletPhrase();
  newWallet = null;
}

// The deploy card's wallet choice: the phrase box shows only for "Use a wallet I
// already have".
function wireWalletChoices(page: ParentNode) {
  page.querySelectorAll<HTMLFieldSetElement>("[data-wallet-choice]").forEach((box) => {
    const sync = () => {
      const mode = box.querySelector<HTMLInputElement>("[data-wallet-mode]:checked")?.value;
      const phraseBox = box.querySelector<HTMLElement>("[data-wallet-phrase-box]");
      if (phraseBox) phraseBox.hidden = mode !== "import";
    };
    box.querySelectorAll<HTMLInputElement>("[data-wallet-mode]").forEach((radio) => radio.addEventListener("change", sync));
    sync();
  });
}

// The choice in slug's card, with the typed phrase read once and cleared from the box.
function readWalletChoice(slug: string): WalletChoice {
  const box = document.querySelector<HTMLElement>(`[data-wallet-choice="${slug}"]`);
  const mode = (box?.querySelector<HTMLInputElement>("[data-wallet-mode]:checked")?.value || "keep") as WalletChoice["mode"];
  const input = box?.querySelector<HTMLInputElement>("[data-wallet-phrase]");
  const phrase = mode === "import" ? input?.value || "" : "";
  if (input) input.value = "";
  return { mode, phrase };
}

async function runWalletDeploy(
  slug: string, values: Record<string, string>, image: string | null, instances: number | null, choice: WalletChoice,
  secretKeys: string[], typedSecrets: string[],
): Promise<DeployAnswer> {
  const refusal = walletChoiceRefusal(choice);
  if (refusal) return refusal;
  if (choice.mode === "generate") sayDeploy(slug, "busy", t("main.wallet.creating"));
  const result = await sendLogin(slug, values, secretKeys, async (request) => {
    const requestChoice = { ...choice };
    choice.phrase = "";
    let answered: Promise<WalletDeployResult>;
    try {
      answered = DeployServiceWallet(slug, request, image, instances, requestChoice);
    } finally {
      requestChoice.phrase = "";
    }
    const { wallet, error } = await answered;
    // Before a failure is told: that deploy too can leave a wallet with money to come.
    if (wallet && wallet.newWallet !== "no") {
      dropNewWalletPhrase();
      newWallet = { slug, words: [], address: wallet.address, step: "ask", positions: [], error: "" };
      fillNewWalletPanel();
    } else if (wallet?.created) {
      // Another wallet is in its place, and the owner has the words of that one.
      if (newWallet?.slug === slug) {
        dropNewWalletPhrase();
        newWallet = null;
      }
      fillNewWalletPanel();
    }
    if (error) throw error;
    return { wallet };
  });
  markWizardSecretsSaved(slug, typedSecrets);
  return {
    ...walletDeployAnswer(result.wallet),
    followUp: {
      failure: t("main.deploy.refreshFailed"),
      run: async () => { await refreshAfterDeploy(slug); },
    },
  };
}

// Draws the one-time panel in its card, and wires it. Called after every wizard draw.
function fillNewWalletPanel(page: ParentNode = document) {
  page.querySelectorAll<HTMLElement>("[data-wallet-panel]").forEach((slot) => {
    slot.innerHTML = newWallet && newWallet.slug === slot.dataset.walletPanel ? renderPhrasePanel(newWallet) : "";
  });
  if (!newWallet) return;
  const panel = page.querySelector<HTMLElement>(`[data-wallet-panel="${newWallet.slug}"]`);
  if (!panel) return;
  panel.querySelector("[data-wallet-read]")?.addEventListener("click", () => {
    const asked = newWallet;
    if (!asked) return;
    // Without a name: nobody has these words yet. An answer for a panel that is gone is not kept.
    void send(`[data-wallet-panel="${asked.slug}"]`, () => RevealWalletSeed(asked.slug, ""), (phrase) => {
      if (newWallet !== asked) return;
      newWallet = { ...asked, words: phraseWords(phrase), step: "show", error: "" };
      wordsShown();
      fillNewWalletPanel();
    }, (error) => {
      if (newWallet !== asked) return;
      newWallet = { ...asked, error: String(error) };
      fillNewWalletPanel();
    });
  });
  panel.querySelector("[data-wallet-written]")?.addEventListener("click", () => {
    if (!newWallet) return;
    newWallet.step = "check";
    newWallet.positions = pickPositions(newWallet.words.length, 3, Math.random);
    newWallet.error = "";
    fillNewWalletPanel();
  });
  panel.querySelector("[data-wallet-back]")?.addEventListener("click", () => {
    if (!newWallet) return;
    newWallet.step = "show";
    newWallet.error = "";
    wordsShown();
    fillNewWalletPanel();
  });
  panel.querySelector("[data-wallet-dismiss]")?.addEventListener("click", async () => {
    if ((await ask(t("main.wallet.dismissConfirm"))) !== "yes") return;
    endNewWallet();
    fillNewWalletPanel();
  });
  panel.querySelector("[data-wallet-finish]")?.addEventListener("click", () => {
    if (!newWallet) return;
    const inputs = [...panel.querySelectorAll<HTMLInputElement>("[data-wallet-word]")];
    const typed = newWallet.positions.map((position) => inputs.find((input) => input.dataset.walletWord === String(position))?.value || "");
    inputs.forEach((input) => { input.value = ""; });
    if (!wordsMatch(newWallet.words, newWallet.positions, typed)) {
      newWallet.error = t("main.wallet.mismatch");
      fillNewWalletPanel();
      return;
    }
    const { slug, address } = newWallet;
    endNewWallet();
    panel.innerHTML = renderPhrasePanel({ slug, words: [], address, step: "done", positions: [], error: "" });
    wireWalletCopy(panel);
  });
  wireWalletCopy(panel);
}

// Save a compose file for one service. The backend generates it, asks where to put
// it, and answers with the path — or with "" when the save dialog was dismissed,
// which is not an error and must not read like one.
async function exportCompose(slugs: string[], arch: string, outputSlug: string) {
  const output = document.querySelector<HTMLPreElement>(`[data-output-slug="${outputSlug}"]`);
  try {
    const path = await ExportCompose(slugs, arch);
    if (output) output.textContent = path ? t("main.compose.saved", {path}) : "";
  } catch (error) {
    if (output) output.textContent = String(error);
  }
}
