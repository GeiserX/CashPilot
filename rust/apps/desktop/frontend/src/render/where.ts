// The Where box on a service's setup card.
//
// A lead Desktop that accepts workers deploys to this computer or to one of the
// CashPilot Docker workers that report to it, as the web UI does. The box lists the
// workers that can take a deploy now; a worker sent a deploy gets the values on the
// card with it and keeps none of them.
//
// Pure: takes the catalog entry and the workers, returns HTML strings or values.

import type { Answer } from "../app/ask";
import type { Service, WorkerDeployResult, WorkerTarget } from "../wails";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht, t } from "./i18n.js";
import { seedFileVar } from "./wallet.js";

/**
 * Render the Where box for one service, or "" when there is nothing to choose: no
 * workers report here, or this service cannot run on a worker. A service that keeps
 * its wallet seed in a file gets a note that it runs on this computer, and no pick.
 *
 * `draft` is the owner's pick from before a redraw (a worker id, null for this
 * computer, undefined for none). A redraw must keep it, or a worker picked for the
 * deploy would fall back to this computer unasked.
 */
export function whereChoiceSection(service: Service, targets: WorkerTarget[] | null | undefined, draft?: number | null): string {
  if (service.manualOnly || service.custom || (!draft && !targets?.length)) return "";
  const slug = escapeHtml(service.slug);
  if (seedFileVar(service)) {
    // The seed phrase is the wallet, and it never travels to a worker (workerapi.BuildDeploySpec):
    // the node runs where its wallet file is made, so the card's wallet choice applies here.
    return `<p class="muted compact-copy where-hint" data-where-local="${slug}">${ht("where.local", { name: service.name })}</p>`;
  }
  const workers = targets || [];
  const ready = workers.filter((t) => t.online && !t.reason);
  const unavailable = draft != null && !ready.some((t) => t.id === draft);
  const picked = unavailable ? workers.find((t) => t.id === draft) : undefined;
  if (ready.length === 0 && !unavailable) {
    return `<p class="muted compact-copy where-hint" data-where-none="${slug}">${ht("where.none")}</p>`;
  }
  const options = [
    `<option value="">${ht("where.thisComputer")}</option>`,
    unavailable ? `<option value="${draft}" selected disabled>${picked ? ht("where.workerUnavailable", { name: picked.name }) : ht("where.selectedUnavailable")}</option>` : "",
    ...ready.map((t) => {
      const label = (t.services || []).includes(service.slug) ? ht("where.workerRuns", { name: t.name }) : ht("where.worker", { name: t.name });
      return `<option value="${t.id}"${draft === t.id ? " selected" : ""}>${label}</option>`;
    }),
  ].join("");
  const waiting = workers.filter((t) => t.online && t.reason);
  return `
    <div class="where-choice">
      <label>
        <span>${ht("where.label")}</span>
        <select data-wizard-where="${slug}">${options}</select>
      </label>
      <p class="muted compact-copy where-hint">${ht("where.hint")}</p>
      ${unavailable ? `<p class="muted compact-copy where-hint">${escapeHtml(picked?.reason || t("where.unavailable"))} ${ht("where.chooseTarget")}</p>` : ""}
      ${waiting.map((t) => `<p class="muted compact-copy where-hint">${escapeHtml(t.reason)}</p>`).join("")}
    </div>
  `;
}

/** The worker id to deploy to, or null for this computer. */
export function whereChoice(value: string | null | undefined): number | null {
  const id = Number.parseInt(String(value ?? ""), 10);
  return Number.isInteger(id) && id > 0 ? id : null;
}

/** What a deploy to a worker did, or why it did nothing. */
export type WorkerDeployOutcome =
  | { kind: "refused"; message: string }
  | { kind: "cancelled" }
  | { kind: "deployed"; result: WorkerDeployResult };

/** The calls a deploy to a worker makes; main.ts passes the commands and the question of app/ask.ts. */
export interface WorkerDeployCalls {
  ask(message: string): Promise<Answer>;
  /** One deploy, with the owner's yes so far. */
  deploy(yes: WorkerDeployYes): Promise<WorkerDeployResult>;
}

/**
 * The owner's yes so far. expectedContainer is the container a replacement yes was
 * for: the full Docker ID its question named, "" when the worker names none.
 * workerIdentity is the worker the questions were about (its client ID and address,
 * from WorkerDeployResult.workerIdentity): every yes counts only for that worker.
 */
export interface WorkerDeployYes {
  confirmed: boolean;
  allowSharedIdentity: boolean;
  replaceExisting: boolean;
  expectedContainer: string;
  workerIdentity: string;
}

/** How many deploy calls one Deploy click makes at most. */
const MAX_ROUNDS = 8;

/**
 * Deploy from the setup card to a worker. The worker runs one copy from its own IP,
 * so a route through a proxy or more than one copy is refused, not dropped. A
 * question the backend asks first (a device id that runs on another box, another
 * image on a service that keeps a wallet or identity) is put to the owner with the
 * web UI's wording, and only a yes sends the deploy again. A declined deploy sends
 * nothing and saves nothing.
 */
export async function runWorkerDeploy(
  slug: string,
  worker: WorkerTarget,
  proxyId: number | null,
  instances: number | null,
  calls: WorkerDeployCalls,
): Promise<WorkerDeployOutcome> {
  if (!worker.online || worker.reason) {
    return { kind: "refused", message: `${worker.reason || t("where.unavailable")} ${t("where.chooseTarget")}` };
  }
  if (proxyId !== null || (instances !== null && instances > 1)) {
    return {
      kind: "refused",
      message: t("where.refused"),
    };
  }
  const yes: WorkerDeployYes = { confirmed: false, allowSharedIdentity: false, replaceExisting: false, expectedContainer: "", workerIdentity: "" };
  // Each question is asked at most once, except a replacement: a yes covers only the
  // container its question named ("" for an older worker that names none), so a
  // question about another one, or about none after a named one, is asked again.
  // And every yes covers only the worker that asked: when another worker reports
  // under the selected worker's name, each yes so far is dropped and that worker's
  // own questions are asked.
  for (let round = 0; round < MAX_ROUNDS; round++) {
    const result = await calls.deploy({ ...yes });
    // The last round has no call left to send a yes with, so it shows no question.
    const last = round === MAX_ROUNDS - 1;
    const container = result.expectedContainer || "";
    const asker = result.workerIdentity || "";
    if (result.ask === "worker_changed" && asker !== yes.workerIdentity) {
      if (last) break;
      const message = result.message || t("where.workerChanged", { worker: worker.name, slug });
      if ((await calls.ask(message)) !== "yes") return { kind: "cancelled" };
      Object.assign(yes, { confirmed: false, allowSharedIdentity: false, replaceExisting: false, expectedContainer: "", workerIdentity: asker });
      continue;
    }
    if (result.ask === "replace_existing" && (!yes.replaceExisting || container !== yes.expectedContainer)) {
      if (last) break;
      yes.replaceExisting = false;
      yes.expectedContainer = "";
      const message = result.message || t("where.replace", { slug, worker: worker.name });
      if ((await calls.ask(message)) !== "yes") return { kind: "cancelled" };
      yes.replaceExisting = true;
      yes.expectedContainer = container;
      yes.workerIdentity = asker;
      continue;
    }
    if (result.ask === "identity_in_use" && !yes.allowSharedIdentity) {
      if (last) break;
      if ((await calls.ask(`${result.message}\n\n${t("where.deployAnyway")}`)) !== "yes") return { kind: "cancelled" };
      yes.allowSharedIdentity = true;
      yes.workerIdentity = asker;
      continue;
    }
    if (result.ask === "step_up_required" && !yes.confirmed) {
      if (last) break;
      if ((await calls.ask(`${result.message}\n\n${t("where.deployItAnyway")}`)) !== "yes") return { kind: "cancelled" };
      yes.confirmed = true;
      yes.workerIdentity = asker;
      continue;
    }
    if (result.ask) return { kind: "refused", message: `${result.message} ${t("where.nothingDeployed")}` };
    return { kind: "deployed", result };
  }
  return { kind: "refused", message: t("where.keptAsking") };
}

/** What the setup card says after a deploy to a worker. */
export function workerDeployText(result: Partial<WorkerDeployResult>): string {
  const notes = (result.notes || []).map((n) => t("where.kept", { note: n }));
  const deployed = result.worker ? t("where.deployedTo", { worker: result.worker }) : t("where.deployedToWorker");
  return [deployed, ...notes, result.credentialWarning].filter(Boolean).join("\n\n");
}
