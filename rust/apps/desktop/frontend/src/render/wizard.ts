// One service's card in the wizard's "Configure and deploy" step, extracted from
// main.ts so it can be TESTED.
//
// render/fields.ts already decides WHICH credentials a service needs. This file is
// the other half: turning that list into the actual inputs, and that half carries
// its own failure modes, none of which a test on the field list can see.
//
//   - a dropped input means a credential the user can never enter, and the deploy
//     or the collect then fails on a value nobody was asked for;
//   - `type="text"` on a secret writes the password on screen in plain sight;
//   - a missing data-wizard-env attribute makes the input invisible to
//     readWizardForm(), so the value is typed, looks saved, and is silently discarded;
//   - an unexpanded "{hostname}" default ships the literal token to the provider as
//     the device name.
//
// Pure: takes the service plus the pieces of app state the card reads (the
// backend's collector-field map, this machine's hostname and the earnings
// breakdown the facts strip shows a balance from) and returns HTML.

import { credentialCheckControl } from "./credential_check.js";
import type { CollectorField, Deployment, RouteState, ScalingLimit, Service, ServiceEarning, SessionConsent, WorkerTarget } from "../wails";
import { accountLink, type InUse, signupLink } from "./domain.js";
import { hasBalanceReader, tracksBalance } from "./actions.js";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht } from "./i18n.js";
import { fieldGuidance, fieldMark, serviceFormFields } from "./fields.js";
import { composeExportControl, credentialHint, hasReferralLink, referralNote, serviceFacts, signupButton } from "./details.js";
import { ratingBlock } from "./rating.js";
import { imageChoiceSection } from "./image.js";
import { instancesSection } from "./instances.js";
import { routeChoiceSection } from "./route.js";
import { whereChoiceSection } from "./where.js";
import { renderDeployPanel, type DeployFeedback } from "./deploy_consent.js";
import { renderCustomServiceCard } from "./custom.js";
import { isExternalMiner, isGpuHosting, needsSessionConsent, renderSessionSlot } from "./session.js";
import { walletChoiceSection } from "./wallet.js";
import { minerFee } from "./preflight.js";
import { lacksLine } from "./not_ready.js";
import { thisComputerTips } from "./this_computer.js";
import { thirdPartyAckSection, thirdPartyBadge } from "./third_party.js";

/**
 * The short metadata line under each service card in the wizard's "Select services" step.
 *
 * A service that declares both residentialIp and vpsIp (such as IdlePay or Earn.fm)
 * earns on a VPS too, so calling it "Residential IP" would turn VPS users away; show
 * "Residential IP preferred" instead, matching CashPilot's catalog/wizard and Desktop's
 * preflight.
 */
export function wizardServiceMeta(service: Service): string {
  const mode = service.manualOnly ? ht("main.wizard.services.manual") : ht("main.wizard.services.docker");
  if (!service.requirements?.residentialIp) return mode;
  const ip = service.requirements.vpsIp
    ? ht("main.wizard.services.residentialIpPreferred")
    : ht("main.wizard.services.residentialIp");
  return `${mode} / ${ip}`;
}

function selectionMark(selected: boolean): string {
  return `<span class="wizard-check" aria-hidden="true">${selected ? "✓" : ""}</span>`;
}

export function categoryTile(name: string, copy: string, category: string, selected: boolean): string {
  return `
    <button class="wizard-category" aria-pressed="${selected}" data-category="${escapeHtml(category)}">
      <strong>${selectionMark(selected)}${escapeHtml(name)}</strong>
      <span>${escapeHtml(copy)}</span>
    </button>`;
}

export function serviceTile(service: Service, selected: boolean, deployedMark = ""): string {
  return `
    <button class="wizard-service" aria-pressed="${selected}" data-wizard-service="${escapeHtml(service.slug)}">
      <strong>${selectionMark(selected)}${escapeHtml(service.name)}</strong>
      <span>${escapeHtml(service.shortDescription || service.category)}</span>
      <small>${wizardServiceMeta(service)}</small>
      ${deployedMark}
    </button>`;
}

/** What says a service runs on this computer: the app state's local parts. */
export interface DeployedHereState {
  deployments?: readonly Pick<Deployment, "slug">[] | null;
  copies?: Record<string, readonly unknown[] | null> | null;
  route?: Pick<RouteState, "proxied"> | null;
}

/**
 * Whether this computer deploys slug, running or stopped: its primary
 * deployment, a numbered copy (which can outlive the primary), or a proxied copy
 * whose container the runtime last saw (route.proxied). That last one covers a
 * routed service too, which has no deployment row by design. route.running is not
 * read: it comes from the stored copy records, which a failed replacement keeps.
 * A remembered route with no copy is not a deployment, and other machines'
 * services are never read here.
 */
export function deployedHere(slug: string, here: DeployedHereState | null | undefined): boolean {
  if (!here) return false;
  return Boolean(
    here.deployments?.some((deployment) => deployment.slug === slug) ||
      (here.copies?.[slug]?.length ?? 0) > 0 ||
      here.route?.proxied?.[slug],
  );
}

/**
 * The mark on a "Select services" tile for a service this computer already
 * deploys (deployedHere). It is words, not colour only, so a second deploy of
 * the same service is a choice and not an accident. Empty for a service that
 * is not deployed here.
 */
export function wizardServiceDeployedMark(slug: string, here: DeployedHereState | null | undefined): string {
  if (!deployedHere(slug, here)) return "";
  return `<small class="wizard-service-deployed">${ht("main.wizard.services.deployedHere")}</small>`;
}

/**
 * Render the setup card for one service.
 *
 * `hostname` is this machine's name, substituted into a `{hostname}` catalog default
 * so the field shows the value the deploy path will actually send. It falls back to
 * "desktop", which is what the backend substitutes when it does not know either.
 *
 * `customImage` is the image this service's deployment records instead of the
 * catalog's, which the Advanced section's Image box starts with.
 *
 * `scaling` is how many copies this machine may run (the Instances box; absent, no
 * box) and `instances` how many the deployment runs now.
 *
 * `route` is the Route box's state: the proxies the service can run through from its
 * first start (absent: no box). `routeDraft` is the owner's pick in that box from
 * before this redraw (undefined: none, the recorded route shows).
 *
 * `sessionConsent` is the desktop-app risk disclosures the user accepted, per slug
 * (render/session.ts). A manual-only desktop app shows the disclosure in place of
 * its install tip and setup guide until the user accepts the current text.
 *
 * `deployed` says whether this machine runs the service now. A service that keeps
 * its wallet seed in a file (render/wallet.ts) then defaults to keeping its wallet.
 *
 * `workerTargets` are the Docker workers a lead can deploy to (the Where box;
 * absent or empty, no box) and `whereDraft` the owner's pick from before a redraw.
 *
 * `closed` says why this version cannot save a login or deploy. The card then shows the
 * facts, the links and the code, and this line in the place of everything the user could
 * fill in or start.
 */
export function renderWizardServiceSetup(
  service: Service,
  collectorFields: Record<string, CollectorField[]> | null | undefined,
  hostname: string | null | undefined,
  breakdown?: ServiceEarning[] | null,
  customImage?: string | null,
  scaling?: ScalingLimit | null,
  instances?: number | null,
  route?: RouteState | null,
  routeDraft?: number | null,
  sessionConsent?: Record<string, SessionConsent> | null,
  deployed?: boolean,
  workerTargets?: WorkerTarget[] | null,
  whereDraft?: number | null,
  deployFeedback?: DeployFeedback,
  credentialChecks?: string[] | null,
  inUse?: InUse,
  balanceReaders?: string[] | null,
  joined?: boolean,
  closed = "",
): string {
  // A custom service runs its saved definition: no credentials, no Image box.
  if (service.custom && !closed) return renderCustomServiceCard(service, scaling, instances, deployFeedback);
  // A referral provider shows its signup only before use and its account links
  // only after (signupLink, accountLink); inUse is the backend's one decision
  // (AppState.inUse). The dashboard never repeats the page Create account opens.
  const earning = breakdown?.find((item) => item.platform === service.slug);
  const balance = earning && !earning.error ? {amount: earning.balance, currency: earning.currency} : null;
  // Absent (a caller with no read) is unknown, as null is: no provider link.
  const used: InUse = inUse ?? null;
  const signupUrl = signupLink(service, used);
  // The website is no account page: a referral provider without a dashboard URL
  // gets no second button, in use or not.
  const dashboard = (service.cashout?.dashboardUrl || (hasReferralLink(service) ? "" : service.website) || "").trim();
  const dashboardUrl = dashboard === signupUrl ? "" : accountLink(service, dashboard, used);
  const fields = serviceFormFields(service, collectorFields);
  const pool = service.collector?.accrual === "pool";
  const externalMiner = isExternalMiner(service);
  const gpuHosting = isGpuHosting(service);
  const gated = needsSessionConsent(service);
  const consent = sessionConsent?.[service.slug];
  // A service whose balance cannot be read gets no promise to track it: its install
  // tip says only to install the app, and noBalanceReaderNote says what is true.
  const tracked = tracksBalance(service.slug, balanceReaders, joined);
  // Collect (a pool's Check pool balance) is offered only where this Desktop can
  // read the balance. Where it cannot (joined, or no reader), Save takes its place,
  // so a pool's address is still saved: Check pool balance used to save it first.
  const canCollect = hasBalanceReader(service.slug, balanceReaders);
  // A gated app's setup guide is its install steps, so it leaves the signup strip and
  // shows inside the session slot once the user accepts (render/session.ts).
  return `
    <article class="wizard-setup-card" data-form-slug="${escapeHtml(service.slug)}">
      <div class="split">
        <div>
          <h3>${escapeHtml(service.name)}</h3>
          <p class="muted">${escapeHtml(service.shortDescription || service.description)}</p>
        </div>
        <span class="pill">${service.manualOnly ? ht("wizard.pill.manual") : ht("wizard.pill.docker")}</span>
      </div>
      ${thirdPartyBadge(service)}
      <div data-link-parts="${escapeHtml(service.slug)}">
      <div class="signup-strip">
        ${signupButton(service, used)}
        ${dashboardUrl ? `<button class="secondary" data-url="${escapeHtml(dashboardUrl)}">${ht("wizard.providerDashboard")}</button>` : ""}
        ${gated ? "" : `<button class="secondary" data-url="https://geiserx.github.io/CashPilot/guides/${escapeHtml(service.slug)}/">${pool ? ht("wizard.webGuide") : ht("wizard.guide")}</button>`}
      </div>
      ${referralNote(service, used)}
      </div>
      ${ratingBlock(service)}
      ${thisComputerTips(service)}
      ${closed ? `${lacksLine(closed)}
      ${minerFee(service)}
      ${serviceFacts(service, balance, used, closed)}
    </article>` : `${gated ? `<div data-session-slot="${escapeHtml(service.slug)}" id="setup-how-${escapeHtml(service.slug)}">${renderSessionSlot(service, consent, false, tracked)}</div>` : ""}
      <div data-reader-tips="${escapeHtml(service.slug)}"${gated ? "" : ` id="setup-how-${escapeHtml(service.slug)}"`}>
      ${gated ? ""
        : pool ? `<p class="tip">${ht(canCollect ? "wizard.poolTip" : joined ? "wizard.poolTipJoined" : "wizard.poolTipSaveOnly")}</p>`
        : service.manualOnly && !externalMiner && !gpuHosting ? `<p class="tip">${ht(tracked ? "wizard.manualTip" : "wizard.manualTipNoReader")}</p>` : ""}
      ${credentialHint(service)}
      ${tracked ? "" : noBalanceReaderNote(service)}
      </div>
      <div class="credential-grid">
        ${fields.map((item) => {
          // Guidance stays on screen under the input; only a short hint is a placeholder.
          const guidance = fieldGuidance(item);
          return `
          <label>
            <span>${escapeHtml(item.label)}${escapeHtml(fieldMark(item))}</span>
            <input data-wizard-env="${escapeHtml(item.key)}" type="${item.secret ? "password" : "text"}"${item.secret ? ' autocomplete="new-password"' : ""}${item.pattern ? ` pattern="${escapeHtml(item.pattern)}"` : ""} placeholder="${escapeHtml(guidance.placeholder)}" value="${item.secret ? "" : escapeHtml((item.default || "").replaceAll("{hostname}", hostname || "desktop"))}" />
            ${guidance.help ? `<small class="field-help">${escapeHtml(guidance.help)}</small>` : ""}
            ${item.secret ? `<small class="muted">${ht("wizard.secretHint")}</small>` : ""}
          </label>
        `;
        }).join("") || `<p class="muted">${ht("wizard.noCredentials")}</p>`}
      </div>
      ${fields.length ? credentialCheckControl(service.slug, service.name, credentialChecks) : ""}
      ${walletChoiceSection(service, Boolean(deployed))}
      ${instancesSection(service, scaling, instances)}
      ${whereChoiceSection(service, workerTargets, whereDraft)}
      ${routeChoiceSection(service, route, routeDraft)}
      ${imageChoiceSection(service, customImage)}
      ${minerFee(service)}
      <div data-preflight-slug="${escapeHtml(service.slug)}" id="preflight-${escapeHtml(service.slug)}"></div>
      ${thirdPartyAckSection(service)}
      ${externalMiner || (gpuHosting && !fields.length && !canCollect) ? "" : `<div class="actions left" data-wizard-actions="${escapeHtml(service.slug)}">
        ${pool && canCollect ? "" : `<button class="secondary" data-wizard-action="save" data-slug="${escapeHtml(service.slug)}">${ht("wizard.save")}</button>`}
        ${gpuHosting ? "" : `<button class="primary" data-wizard-action="deploy" data-slug="${escapeHtml(service.slug)}" ${service.manualOnly ? `disabled aria-describedby="setup-how-${escapeHtml(service.slug)}"` : ""}>${ht("wizard.deploy")}</button>`}
        ${canCollect ? `<button class="secondary" data-wizard-action="collect" data-slug="${escapeHtml(service.slug)}">${pool ? ht("wizard.checkPool") : ht("wizard.collect")}</button>` : ""}
      </div>`}
      ${renderDeployPanel(service.slug, deployFeedback)}
      ${composeExportControl(service)}
      ${serviceFacts(service, balance, used)}
      <pre class="output wizard-output" data-output-slug="${escapeHtml(service.slug)}"></pre>
      <div data-wallet-panel="${escapeHtml(service.slug)}"></div>
    </article>`}
  `;
}

// The balance of a service the backend has no reader for is never read, so the
// dashboard will not show what it earns: said before the deploy, not after a Collect
// that cannot work. No list (an older backend), or a joined Desktop, whose server
// reads the balances, is unknown and says nothing (tracksBalance). The reader list
// alone hides the card's Collect, which the backend would refuse.
function noBalanceReaderNote(service: Service): string {
  return `<p class="tip" data-no-balance-reader>${ht("wizard.noBalanceReader", { name: service.name })}</p>`;
}

/**
 * The setup summary's word for a service. A manual app (a pool too) is read by the
 * server a joined Desktop reports to, and here only when this app has its reader;
 * a Docker service waits for Docker or is ready.
 */
export function wizardSummaryStatus(service: Service, dockerGap: boolean, readers?: string[] | null, joined = false): string {
  if (service.manualOnly) {
    if (joined) return ht("main.wizard.summary.byServer");
    return ht(hasBalanceReader(service.slug, readers) ? "main.wizard.summary.tracking" : "main.wizard.summary.notTracked");
  }
  return ht(dockerGap ? "main.wizard.summary.checkDocker" : "main.wizard.summary.ready");
}
