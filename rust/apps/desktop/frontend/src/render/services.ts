// The dashboard's Services table, moved out of main.ts so it can be tested.
//
// The web console's columns: service and image, status, health, balance, CPU,
// memory, how far to the cash-out minimum, then the row actions. A platform
// CashPilot reads a balance for but does not run here (a native app, a browser
// extension, another machine) still gets a row, marked as not running here, so
// no balance disappears from the table.
//
// The rule from the earning chip holds here too: a balance with no reading is an
// em dash, never 0.00, and a figure is shown in the display currency only when a
// live rate converted it.
//
// Pure: takes plain state, returns HTML.

import type { AppState, Deployment, EarningsRecord, HealthScore, ProducerReport, Service, ServiceCopy, ServiceEarning } from "../wails";
import { escapeHtml, formatBalance } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht, t } from "./i18n.js";
import { renderHealthBadge, renderLoopBadge, renderProducerBadge } from "./health.js";
import { customImageBadge } from "./image.js";
import { copyRows, firstCopyLabel } from "./instances.js";
import { renderMystNodes } from "./myst.js";
import { hasBalanceReader, rowButton } from "./actions.js";
import { containerState } from "./attention.js";
import { discontinuedSlugs, lastKnownDate, serviceName } from "./not_offered.js";
import { customBadge } from "./custom.js";
import { outdatedBadge } from "./catalog.js";
import { walletDetail } from "./wallet.js";
import { dockerBlocked, dockerBlockedNote, runtimeState, type RuntimeInput } from "./runtime_state.js";

export const SERVICE_COLUMNS = 8;

export interface ServicesTableInput {
  services: Service[];
  deployments: Deployment[];
  earnings: EarningsRecord[];
  breakdown?: ServiceEarning[] | null;
  health?: Record<string, HealthScore> | null;
  serviceDetails?: Record<string, string> | null;
  outdated?: string[] | null;
  /** Per slug, how its container differs from what a redeploy would build. */
  drift?: Record<string, string[]> | null;
  producerStates?: Record<string, ProducerReport> | null;
  copies?: Record<string, ServiceCopy[]> | null;
  displayCurrency: string;
  /** The shared Docker status: Start on a container waits for Docker. */
  runtime?: Pick<RuntimeInput, "available" | "reason">;
  /**
   * AppState.balanceReaders: a row whose balance the backend cannot read has no
   * Collect, which the backend would refuse. No list keeps every Collect.
   */
  balanceReaders?: string[] | null;
  /** The services here that the catalog does not offer any more (AppState.notOffered). */
  notOffered?: AppState["notOffered"];
  /** Why this version cannot show a log, or "". */
  noLogs?: string;
  /** Why this version cannot remove a service, or "". */
  noRemove?: string;
}

/** Status as a square and a word, the web console's form. */
export function statusCell(status: string, extra = ""): string {
  const st = containerState(status);
  const cls = st === "ok" ? "running" : st === "fail" ? "stopped" : "unknown";
  return `<span class="badge badge-${cls}"><span class="status-dot ${cls}"></span>${escapeHtml(status || t("services.statusUnknown"))}</span>${extra}`;
}

/**
 * The balance cell. `item` is the summary's view of the platform (converted
 * figure and cash-out progress); `record` is the raw reading. An error, or no
 * reading at all, is an em dash.
 */
export function balanceCell(
  item: ServiceEarning | undefined,
  record: { balance: number; currency: string; error?: string } | undefined,
  displayCurrency: string,
  pool = false,
): string {
  const error = item?.error || record?.error;
  if (error) {
    return `<span title="${escapeHtml(error)}">&mdash;</span><div class="cell-sub cell-sub-warn">${ht("services.noReading")}</div>`;
  }
  if (item) {
    const native = formatBalance(item.balance, item.currency, pool);
    // balanceDisplay of 0 on a convertible platform is a missing rate, not a
    // zero balance: fall back to the native figure and name its currency.
    if (item.convertible && item.balanceDisplay !== 0) {
      const sameUnit = item.currency.toUpperCase() === displayCurrency.toUpperCase();
      return `${escapeHtml(formatBalance(item.balanceDisplay, displayCurrency))}${sameUnit ? "" : `<div class="cell-sub">${escapeHtml(native)}</div>`}`;
    }
    // A balance that is really zero is zero in any currency: no note.
    if (item.convertible && item.balance === 0) return escapeHtml(native);
    return `${escapeHtml(native)}<div class="cell-sub">${item.convertible ? ht("services.noRate") : ht("services.notConverted")}</div>`;
  }
  if (record) return escapeHtml(formatBalance(record.balance, record.currency, pool));
  return `<span class="muted">&mdash;</span>`;
}

/** The badge of a service that its provider ended. */
function discontinuedBadge(): string {
  return `<span class="badge tone-fail" data-discontinued title="${ht("app.row.discontinued_title")}">${ht("app.row.discontinued")}</span>`;
}

/** The balance of a service that ended: the last good reading with its day, never a current one. */
function lastKnownCell(item: ServiceEarning | undefined, record: EarningsRecord | undefined, displayCurrency: string): string {
  const date = lastKnownDate(record);
  if (!date) return `<span class="muted">&mdash;</span><div class="cell-sub">${ht("services.noneKnown")}</div>`;
  return `${balanceCell(item, record, displayCurrency)}<div class="cell-sub">${ht("services.lastKnown", { date })}</div>`;
}

/** How far the balance is to the cash-out minimum, or a dash when that cannot be said. */
export function payoutCell(item: ServiceEarning | undefined): string {
  const cashout = item?.cashout;
  if (!item || item.error || !cashout || !cashout.comparable || !(cashout.minAmount > 0)) {
    return `<span class="muted">&mdash;</span>`;
  }
  const pct = Math.max(0, Math.min(100, cashout.percent || 0));
  const min = (cashout.minExclusive ? "> " : "") + formatBalance(cashout.minAmount, cashout.currency);
  return `
    <progress class="payout-progress${cashout.eligible ? " eligible" : ""}" max="100" value="${pct.toFixed(1)}" title="${ht("services.payoutTitle", { pct: pct.toFixed(0), min })}"></progress>
    <span class="payout-label">${cashout.eligible ? ht("services.ready") : `${pct.toFixed(0)}%`}</span>
  `;
}

export function renderServicesTable(input: ServicesTableInput): string {
  const { services, deployments, displayCurrency } = input;
  const recordBy = new Map(input.earnings.map((record) => [record.platform, record]));
  const itemBy = new Map((input.breakdown || []).map((item) => [item.platform, item]));
  const deployed = new Set(deployments.map((dep) => dep.slug));
  const elsewhere = [...new Set([...itemBy.keys(), ...recordBy.keys()])].filter((slug) => !deployed.has(slug));

  if (deployments.length === 0 && elsewhere.length === 0) {
    return `
      <div class="empty-state">
        <p class="empty-state-title">${ht("services.empty.title")}</p>
        <p class="empty-state-text">${ht("services.empty.text")}</p>
        <button class="btn btn-primary" id="open-wizard-empty">${ht("services.empty.add")}</button>
      </div>
    `;
  }
  const outdatedSet = new Set(input.outdated || []);
  const blocked = input.runtime ? dockerBlocked(input.runtime) : "";
  // Nobody can look at the containers: the stored status and figures are the last ones
  // that somebody saw, and no action may run on them.
  const unseen = input.runtime !== undefined && runtimeState(input.runtime).kind === "not-available";
  const nameOf = (slug: string) => {
    const name = serviceName(input, slug);
    return name === slug ? itemBy.get(slug)?.name || slug : name;
  };
  const ended = discontinuedSlugs(input);

  const rows = deployments.map((deployment) => {
    const slug = deployment.slug;
    const name = nameOf(slug);
    const service = services.find((svc) => svc.slug === slug);
    const custom = Boolean(service?.custom);
    const copies = input.copies?.[slug];
    const dash = `<span class="muted">&mdash;</span>`;
    // Nobody measures a program that runs without Docker.
    const unmeasured = unseen || deployment.runtime === "native";
    const off = unseen ? blocked : "";
    const running = deployment.status === "running";
    // The provider ended the service or refuses the client: starting it again cannot help.
    const over = ended.has(slug);
    const noStart = over || input.producerStates?.[slug]?.state === "account_disabled";
    // A confirmed loop replaces the health pill, which counts none of its restarts.
    const loop = input.producerStates?.[slug];
    const nodeDetail = slug === "mysterium" ? renderMystNodes(input.serviceDetails?.["mysterium"]) : walletDetail(service, deployment);
    const tags = [
      over ? discontinuedBadge() : "",
      unseen || over ? "" : renderProducerBadge(input.producerStates?.[slug], deployment.status),
      customBadge(service),
      customImageBadge(deployment.customImage),
      outdatedSet.has(slug) && !over ? outdatedBadge(service) : "",
      input.drift?.[slug]?.length && !over ? `<span class="badge warn" title="${ht("services.drift.title", { diffs: input.drift[slug].join("; ") })}">${ht("services.drift.badge")}</span>` : "",
    ].filter(Boolean).join(" ");
    const instances = copies && copies.length ? ` <span class="badge-instances">${copies.length + 1}x</span>` : "";
    return `
      <tr class="breakdown-row">
        <td class="c-name">
          <span class="svc-name">${escapeHtml(name)}${firstCopyLabel(copies)}</span>
          <div class="cell-sub cell-mono c-name-image" title="${escapeHtml(deployment.image)}">${escapeHtml(deployment.image)}</div>
        </td>
        <td>${statusCell(unseen ? t("runtime_state.attention.tag.unknown") : deployment.status, instances)}${tags ? `<div class="cell-tags">${tags}</div>` : ""}</td>
        <td class="c-num">${loop?.looping ? renderLoopBadge(loop) : renderHealthBadge(input.health?.[slug]) || `<span class="muted">&mdash;</span>`}</td>
        <td class="c-num c-bal">${custom ? `<span class="muted" title="${ht("services.custom.title")}">&mdash;</span><div class="cell-sub">${ht("services.custom.noCollector")}</div>` : over ? lastKnownCell(itemBy.get(slug), recordBy.get(slug), displayCurrency) : balanceCell(itemBy.get(slug), recordBy.get(slug), displayCurrency, service?.collector?.accrual === "pool")}</td>
        <td class="c-num">${unmeasured ? dash : `${deployment.cpuPercent.toFixed(1)}%`}</td>
        <td class="c-num">${unmeasured ? dash : `${deployment.memoryMb.toFixed(0)} MB`}</td>
        <td class="c-pay">${payoutCell(itemBy.get(slug))}</td>
        <td class="c-act">
          <div class="action-btns">
            ${custom || over || !hasBalanceReader(slug, input.balanceReaders) ? "" : rowButton("collect", slug, t("services.action.collect"))}
            ${rowButton("logs", slug, t("services.action.logs"), 1, input.noLogs)}
            ${unseen ? rowButton("start", slug, t("services.action.start"), 1, off) + rowButton("stop", slug, t("services.action.stop"), 1, off)
              : running ? rowButton("stop", slug, t("services.action.stop")) : noStart ? "" : rowButton("start", slug, t("services.action.start"), 1, deployment.runtime === "native" ? "" : blocked)}
            ${rowButton("remove", slug, t("services.action.remove"), 1, off || input.noRemove)}
          </div>
        </td>
      </tr>
      ${copyRows(name, copies, noStart, blocked)}
      ${nodeDetail ? `<tr class="detail-row"><td colspan="${SERVICE_COLUMNS}">${nodeDetail}</td></tr>` : ""}
    `;
  });

  for (const slug of elsewhere) {
    const over = ended.has(slug);
    rows.push(`
      <tr class="breakdown-row">
        <td class="c-name"><span class="svc-name">${escapeHtml(nameOf(slug))}</span><div class="cell-sub">${ht("services.elsewhere.sub")}</div></td>
        <td><span class="badge badge-external"><span class="status-dot external"></span>${ht("services.elsewhere.badge")}</span>${over ? `<div class="cell-tags">${discontinuedBadge()}</div>` : ""}</td>
        <td class="c-num"><span class="muted">&mdash;</span></td>
        <td class="c-num c-bal">${over ? lastKnownCell(itemBy.get(slug), recordBy.get(slug), displayCurrency) : balanceCell(itemBy.get(slug), recordBy.get(slug), displayCurrency, services.find((svc) => svc.slug === slug)?.collector?.accrual === "pool")}</td>
        <td class="c-num"><span class="muted">&mdash;</span></td>
        <td class="c-num"><span class="muted">&mdash;</span></td>
        <td class="c-pay">${payoutCell(itemBy.get(slug))}</td>
        <td class="c-act"><div class="action-btns">${!over && hasBalanceReader(slug, input.balanceReaders) ? rowButton("collect", slug, t("services.action.collect")) : ""}</div></td>
      </tr>
    `);
  }

  return `
    <table class="breakdown-table services-table">
      <thead>
        <tr>
          <th>${ht("services.col.service")}</th>
          <th>${ht("services.col.status")}</th>
          <th class="c-num">${ht("services.col.health")}</th>
          <th class="c-num">${ht("services.col.balance")}</th>
          <th class="c-num">${ht("services.col.cpu")}</th>
          <th class="c-num">${ht("services.col.memory")}</th>
          <th class="c-pay">${ht("services.col.payout")}</th>
          <th class="c-act">${ht("services.col.actions")}</th>
        </tr>
      </thead>
      <tbody>${rows.join("")}</tbody>
    </table>
    ${unseen && deployments.length ? dockerBlockedNote(input.runtime!) : ""}
  `;
}
