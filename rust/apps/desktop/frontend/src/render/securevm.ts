// The Secure VM section of the Security page.
//
// The Secure VM is an opt-in layer: one virtual machine per computer, fenced
// off this computer and the LAN, that holds the desktop-only earners a user
// places in it. The page has three actions (Install, Verify, Undo) and, per
// earner, a choice between "This computer" and "Secure VM". A locked choice
// says why. Each earner lists the protection layers it really got.
//
// The words are the guard's own (internal/securevm): Network is connected,
// disconnected, off or absent; Fence is held, cut, reprove-needed or unproven.
// Only held and connected is green. An unknown reading shows as unknown, never
// as "no", and an unknown drop count shows as an em dash, never 0.
//
// Pure: takes the SecureVMStatus the backend sent, returns HTML. Every string
// the user reads is a securevm.* message in locales/en.json.

import type { SecureVMApp, SecureVMProof, SecureVMRemoveResult, SecureVMStatus, SecureVMUndoPlan } from "../wails";
import { escapeHtml, relativeTime } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht, intlLocale, t } from "./i18n.js";

function networkLabel(n: string): string {
  switch (n) {
    case "connected": return t("securevm.network.connected");
    case "disconnected": return t("securevm.network.disconnected");
    case "off": return t("securevm.network.off");
    case "absent": return t("securevm.network.absent");
    // Linux only: the status could not be read fresh, so the network may or
    // may not be up. Never shown as a no.
    case "unknown": return t("securevm.network.unknown");
  }
  return n;
}

function fenceLabel(f: string): string {
  switch (f) {
    case "held": return t("securevm.fence.held");
    case "cut": return t("securevm.fence.cut");
    case "reprove-needed": return t("securevm.fence.reprove");
    case "unproven": return t("securevm.fence.unproven");
    case "unknown": return t("securevm.fence.unknown");
  }
  return f;
}

function stepLabel(id: string): string {
  switch (id) {
    case "canary": return t("securevm.step.canary");
    case "red-both-layers-open": return t("securevm.step.redBothLayersOpen");
    case "l2-pf-alone": return t("securevm.step.pfAlone");
    case "l1-softnet-alone": return t("securevm.step.softnetAlone");
    case "green-production": return t("securevm.step.greenProduction");
    case "bonjour": return t("securevm.step.bonjour");
    case "function": return t("securevm.step.function");
    case "devices": return t("securevm.step.devices");
    // Linux: the proof's target ids (each one must stay blocked) and its checks.
    case "host": return t("securevm.step.host");
    case "host-veth": return t("securevm.step.hostVeth");
    case "namespace-gateway": return t("securevm.step.namespaceGateway");
    case "lan-gateway": return t("securevm.step.lanGateway");
    case "lan-device": return t("securevm.step.lanDevice");
    case "tailnet-dns": return t("securevm.step.tailnetDns");
    case "metadata": return t("securevm.step.metadata");
    case "home-public-ip": return t("securevm.step.homePublicIp");
    case "desktop-worker": return t("securevm.step.desktopWorker");
    case "internet": return t("securevm.step.internet");
    case "gvisor": return t("securevm.step.gvisor");
    case "guest-lan-fence": return t("securevm.step.guestLanFence");
    case "proof": return t("securevm.step.proof");
  }
  return id;
}

function kindLabel(k: string): string {
  switch (k) {
    case "red": return t("securevm.kind.red");
    case "green": return t("securevm.kind.green");
    case "check": return t("securevm.kind.check");
    case "function": return t("securevm.kind.function");
  }
  return k;
}

function outcomeLabel(o: string): string {
  switch (o) {
    case "went-red": return t("securevm.outcome.wentRed");
    case "stayed-green": return t("securevm.outcome.stayedGreen");
    case "held": return t("securevm.outcome.held");
    case "broken": return t("securevm.outcome.broken");
    case "leak": return t("securevm.outcome.leak");
    case "unproven": return t("securevm.outcome.unproven");
    case "n/a": return t("securevm.outcome.notApplicable");
  }
  return o;
}

function netCheckLabel(id: string): string {
  switch (id) {
    case "worker": return t("securevm.linux.net.worker");
    case "docker": return t("securevm.linux.net.docker");
    case "internet": return t("securevm.linux.net.internet");
  }
  return id;
}

function triLabel(v: string): string {
  switch (v) {
    case "yes": return t("securevm.tri.yes");
    case "no": return t("securevm.tri.no");
    case "unknown": return t("securevm.tri.unknown");
  }
  return v;
}

function layerLabel(l: string): string {
  switch (l) {
    case "lan-fence": return t("securevm.layer.lanFence");
    case "secure-vm": return t("securevm.layer.secureVm");
    case "vm-fence": return t("securevm.layer.vmFence");
  }
  return l;
}

function gb(n: number): string {
  return `${Math.round(n)} GB`;
}

function bytesGB(n: number): string {
  return `${(n / 1024 ** 3).toFixed(0)} GB`;
}

/** Whether the VM is online with its proven fence: the only green state. */
/**
 * unreadSecureVM is the reading to show after a refresh failed: the last
 * status no longer says how the VM is now, so nothing on it reads as held.
 * The freshness line ("checked N s ago") goes, Network's facts read unknown,
 * and the guard's words and the hint go with the reason they stood behind.
 * The cuts and the last proof stay: they are past events with their own time.
 */
export function unreadSecureVM(s: SecureVMStatus): SecureVMStatus {
  const unknown = { installed: "unknown", running: "unknown", signedIn: "unknown" } as const;
  return {
    ...s, fence: "unread", reason: "", guardWords: "", hint: "", checked: "",
    netChecks: s.netChecks ? s.netChecks.map((c) => ({ ...c, state: "unknown" as const, detail: "" })) : s.netChecks,
    apps: (s.apps || []).map((a) => ({ ...a, ...unknown, detail: "" })),
  };
}

export function secureVMGreen(s: SecureVMStatus): boolean {
  return s.network === "connected" && s.fence === "held";
}

/** The guard writes its reasons in lower case, as a clause; the page shows a sentence. */
function sentence(s: string): string {
  const t = s.trim();
  if (!t) return t;
  return t[0].toUpperCase() + t.slice(1) + (/[.!?]$/.test(t) ? "" : ".");
}

function stateLine(s: SecureVMStatus): string {
  if (s.fence === "unread") {
    return `<p class="text-warn" data-securevm-state="unread"><strong>${ht("securevm.unread")}</strong></p>`;
  }
  const tone = secureVMGreen(s) ? "" : s.network === "off" ? "muted" : "text-warn";
  const net = networkLabel(s.network);
  const fence = fenceLabel(s.fence);
  return `<p class="${tone}" data-securevm-state="${escapeHtml(s.network)}/${escapeHtml(s.fence)}"><strong>${escapeHtml(net)}</strong> · ${escapeHtml(fence)}</p>`;
}

function progressLine(s: SecureVMStatus): string {
  if (!s.busy) return "";
  const pct = s.fraction >= 0 ? ` ${Math.round(s.fraction * 100)}%` : "";
  const bar = s.fraction >= 0
    ? `<progress class="payout-progress wide" max="100" value="${Math.round(s.fraction * 100)}"></progress>`
    : "";
  return `<div data-securevm-busy="${escapeHtml(s.busy)}"><p class="muted">${escapeHtml(s.step || "…")}${pct}</p>${bar}</div>`;
}

function errorLines(s: SecureVMStatus, now: number): string {
  const out: string[] = [];
  const linux = s.platform === "linux";
  if (s.reason && !secureVMGreen(s)) out.push(`<p class="muted compact-copy">${escapeHtml(sentence(s.reason))}</p>`);
  // Only the guard script's own text (guard.reason, a cut's reason) is its
  // words: English with no stable codes, shown as written and marked so.
  // Desktop's own reasons above are translated and never marked.
  if (s.guardWords && !secureVMGreen(s)) {
    out.push(`<p class="muted compact-copy" data-securevm-guard-words>${ht("securevm.linux.reasonHead")} <q lang="en">${escapeHtml(s.guardWords)}</q></p>`);
  }
  if (s.hint) out.push(`<p class="muted compact-copy" data-securevm-hint>${escapeHtml(s.hint)}</p>`);
  // Linux: Network's three facts, each on its own line.
  if (linux && s.netChecks && s.netChecks.length) {
    out.push(`<ul class="compact-copy" data-securevm-net-checks>${s.netChecks.map((c) =>
      `<li class="${c.state === "yes" ? "muted" : "text-warn"}" data-securevm-net-check="${escapeHtml(c.id)}" data-state="${escapeHtml(c.state)}">${escapeHtml(netCheckLabel(c.id))}: ${escapeHtml(triLabel(c.state))}${c.detail ? ` ${escapeHtml(c.detail)}` : ""}</li>`).join("")}</ul>`);
  }
  if (s.startError) out.push(`<p class="text-warn" data-securevm-start-error>${escapeHtml(s.startError)}</p>`);
  if (s.lowDisk) out.push(`<p class="text-warn" data-securevm-low-disk>${ht("securevm.lowDisk", { free: bytesGB(s.freeDisk) })}</p>`);
  if (s.lastError && !s.busy) out.push(`<p class="text-warn" data-securevm-last-error>${ht("securevm.lastError", { error: s.lastError })}</p>`);
  // Linux: Install found copies CashPilot made on this computer. Their
  // settings stay when they go.
  if (linux && s.removeHostCopies && !s.busy) {
    out.push(`<p><button type="button" class="secondary compact-btn" data-securevm-action="remove-host-copies">${ht("securevm.linux.removeHostCopies")}</button></p>`);
  }
  // Linux: what the sweep of host copies did when the VM was installed.
  if (linux && s.changes && s.changes.length) {
    out.push(`<ul class="compact-copy" data-securevm-sweep>${s.changes.map((c) => `<li class="muted">${escapeHtml(c)}</li>`).join("")}</ul>`);
  }
  // On Linux the guest is not cut off while the guard proves the fence.
  if (s.proving) out.push(`<p class="muted">${ht(linux ? "securevm.linux.proving" : "securevm.proving")}</p>`);
  if (s.installed) {
    if (s.provedAt && !s.provedAt.startsWith("0001")) out.push(`<p class="muted compact-copy">${ht("securevm.provedAt", { when: relativeTime(s.provedAt, now) })}</p>`);
    else if (!s.reason) out.push(`<p class="muted compact-copy">${ht("securevm.neverProved")}</p>`);
    // Linux reads no packet count, so it shows none rather than a dash forever.
    if (!linux) {
      const since = s.blockedSince && !s.blockedSince.startsWith("0001") ? relativeTime(s.blockedSince, now) : "";
      out.push(`<p class="muted compact-copy" data-securevm-blocked>${s.blocked == null ? ht("securevm.blockedUnknown") : since ? ht("securevm.blockedSince", { n: s.blocked, since }) : ht("securevm.blocked", { n: s.blocked })}</p>`);
    }
  }
  // When the guard last checked, in Desktop's words: not a cut.
  if (linux && s.checked) out.push(`<p class="muted compact-copy" data-securevm-checked>${escapeHtml(s.checked)}</p>`);
  // The guard's last cuts, only when there are some. The time is Desktop's;
  // only each reason is the guard's own words.
  if (linux && s.cuts && s.cuts.length) {
    out.push(`<div data-securevm-changes><p class="muted compact-copy">${ht("securevm.linux.changesHead")}</p><ul>${s.cuts.map((c) =>
      `<li class="muted compact-copy">${ht("securevm.linux.cutAt", { time: new Date(c.at).toLocaleTimeString(intlLocale(), { hour: "2-digit", minute: "2-digit" }) })} <q lang="en">${escapeHtml(c.reason)}</q></li>`).join("")}</ul></div>`);
  }
  return out.join("");
}

/**
 * A command the user runs as administrator, with a Copy button: the first
 * install on Linux, or the sudo line when no password prompt could open for
 * Start, Stop or Undo. Desktop never runs it itself.
 */
function adminCommand(s: SecureVMStatus): string {
  if (!s.adminCommand) return "";
  const install = !s.installed && !s.leftovers && !s.unfinished;
  return `<div class="detail-block" data-securevm-admin-command>
    <div class="snippet-header"><strong>${ht(install ? "securevm.linux.commandHead" : "securevm.linux.sudoHead")}</strong><button type="button" class="secondary compact-btn" data-securevm-copy="admin" data-copy-text="${escapeHtml(s.adminCommand)}">${ht("copy.copy")}</button></div>
    <code>${escapeHtml(s.adminCommand)}</code>
    ${install ? `<p class="muted compact-copy">${ht("securevm.linux.commandWhy")}</p>` : ""}
  </div>`;
}

function actions(s: SecureVMStatus, askUndo: boolean, media: SecureVMMedia, plan: SecureVMUndoPlan | null, planError = ""): string {
  const busy = !!s.busy;
  const dis = busy ? " disabled" : "";
  const win = s.platform === "windows";
  const linux = s.platform === "linux";
  if (linux) return linuxActions(s, askUndo, plan, planError);
  if (askUndo) {
    return `<div data-securevm-undo-ask><p>${ht(win ? "securevm.win.undoAsk" : "securevm.undoAsk")}</p><div class="header-actions">
      <button class="btn btn-primary" data-securevm-action="undo"${dis}>${ht("securevm.undoYes")}</button>
      <button class="btn btn-ghost" data-securevm-action="undo-cancel">${ht("securevm.undoNo")}</button></div></div>`;
  }
  if (!s.installed) {
    // A first install that failed half way can leave files and a VM: they
    // can go without a second try.
    const undo = s.leftovers ? `<button class="btn btn-ghost" data-securevm-action="undo-ask"${dis}>${ht("securevm.undo")}</button>` : "";
    // Windows installs the Windows the user brings: the ISO and its key come first.
    const ready = secureVMInstallReady(s, media);
    return `<div class="header-actions"><button class="btn btn-primary" data-securevm-action="install"${dis || (ready ? "" : " disabled")}>${ht("securevm.install")}</button>${undo}</div>`;
  }
  const running = s.network === "connected" || s.network === "disconnected";
  const update = s.updateNeeded
    ? `<p class="text-warn" data-securevm-update>${ht(win ? "securevm.win.updateWhy" : "securevm.updateWhy")}</p><div class="header-actions"><button class="btn btn-primary" data-securevm-action="install"${dis}>${ht("securevm.update")}</button></div>`
    : s.unfinished
      ? `<p class="text-warn" data-securevm-unfinished>${ht("securevm.finishWhy")}</p><div class="header-actions"><button class="btn btn-primary" data-securevm-action="install"${dis}>${ht("securevm.finish")}</button></div>`
      : "";
  return `${update}<div class="header-actions">
    <button class="btn btn-ghost" data-securevm-action="verify"${dis || (!win && !running ? " disabled" : "")}>${ht("securevm.verify")}</button>
    ${win ? "" : running
      ? `<button class="btn btn-ghost" data-securevm-action="stop"${dis}>${ht("securevm.stop")}</button>`
      : `<button class="btn btn-ghost" data-securevm-action="start"${dis}>${ht("securevm.start")}</button>`}
    ${s.noScreen ? "" : `<button class="btn btn-ghost" data-securevm-action="screen"${!running ? " disabled" : ""}>${ht("securevm.screen")}</button>`}
    <button class="btn btn-ghost" data-securevm-action="undo-ask"${dis}>${ht("securevm.undo")}</button>
  </div>`;
}

/**
 * The Linux actions. Linux keeps Start and Stop, like macOS, but has no
 * screen and no update in place: a new pinned script means Undo, then
 * Install, and an install or removal that stopped half way is removed the
 * same way. Start is offered whenever the network is not connected: a stopped
 * VM, a leak hold or a guard cut (Start lifts the hold and runs a guard
 * pass), or a status that cannot be read fresh. Stop stays while the VM is
 * not off, and Verify can wait for the next proof. After a failed refresh the
 * network on s is the last one read, not the one now, so both are offered.
 */
function linuxActions(s: SecureVMStatus, askUndo: boolean, plan: SecureVMUndoPlan | null, planError = ""): string {
  const dis = s.busy ? " disabled" : "";
  const undo = `<button class="btn btn-ghost" data-securevm-action="undo-ask"${dis}>${ht("securevm.undo")}</button>`;
  if (askUndo) {
    // Yes waits for the plan: the question must show what Undo deletes
    // before it can be confirmed. A plan that could not be read keeps Yes
    // off; Keep it closes the question, and asking again reads it again.
    const noPlan = !plan;
    const reading = noPlan
      ? planError
        ? `<p class="text-warn" data-securevm-undo-plan-error>${ht("securevm.linux.undoPlanFailed")} ${escapeHtml(planError)}</p>`
        : `<p class="muted" data-securevm-undo-loading>${ht("securevm.linux.undoPlanLoading")}</p>`
      : undoPlan(plan);
    return `<div data-securevm-undo-ask><p>${ht("securevm.linux.undoAsk")}</p>${reading}<div class="header-actions">
      <button class="btn btn-primary" data-securevm-action="undo"${dis || (noPlan ? " disabled" : "")}>${ht("securevm.undoYes")}</button>
      <button class="btn btn-ghost" data-securevm-action="undo-cancel">${ht("securevm.undoNo")}</button></div></div>`;
  }
  const why = s.updateNeeded
    ? `<p class="text-warn" data-securevm-update>${ht("securevm.linux.updateWhy")}</p>`
    : s.unfinished
      ? `<p class="text-warn" data-securevm-unfinished>${ht("securevm.linux.unfinishedWhy")}</p>`
      : "";
  if (!s.installed) {
    // Install shows the command; it is pointless while leftovers or a stopped
    // setup are still there, because the script refuses a second install.
    const install = s.leftovers || s.unfinished ? "" : `<button class="btn btn-primary" data-securevm-action="install"${dis}>${ht("securevm.install")}</button>`;
    return `${why}<div class="header-actions">${install}${s.leftovers || s.unfinished ? undo : ""}</div>`;
  }
  const network = s.fence === "unread" ? "unknown" : s.network;
  const off = network === "off" || network === "absent";
  const start = `<button class="btn btn-ghost" data-securevm-action="start"${dis}>${ht("securevm.start")}</button>`;
  const stop = `<button class="btn btn-ghost" data-securevm-action="stop"${dis}>${ht("securevm.stop")}</button>`;
  return `${why}<div class="header-actions">
    <button class="btn btn-ghost" data-securevm-action="verify"${dis || (off ? " disabled" : "")}>${ht("securevm.verify")}</button>
    ${off ? start : network === "connected" ? stop : start + stop}
    ${undo}
  </div>`;
}

/**
 * What Undo will delete and keep, read before it runs (Linux): the earners
 * in the VM go with it, and their settings stay; what remove keeps on this
 * computer is a preview, each with the command that undoes it by hand.
 */
function undoPlan(plan: SecureVMUndoPlan | null): string {
  if (!plan) return "";
  const earners = plan.earners && plan.earners.length
    ? `<p>${ht("securevm.linux.undoEarners")}</p><ul data-securevm-undo-earners>${plan.earners.map((e) => `<li>${escapeHtml(e)}</li>`).join("")}</ul>`
    : "";
  const kept = plan.kept && plan.kept.length
    ? `<p>${ht("securevm.linux.undoKept")}</p><ul data-securevm-undo-kept>${plan.kept.map((k) => `<li>${linuxKept(k)}</li>`).join("")}</ul>`
    : "";
  const unread = plan.earnersUnread ? `<p class="text-warn" data-securevm-undo-unread>${ht("securevm.linux.undoEarnersUnread")}</p>` : "";
  return earners + unread + kept;
}

/** The last proof, step by step. */
export function renderSecureVMProof(p: SecureVMProof | null | undefined, platform = ""): string {
  if (!p) return "";
  if (platform === "linux") return linuxProof(p);
  const rows = (p.steps || []).map((st) => {
    const bad = st.outcome === "leak" || st.outcome === "broken" || st.outcome === "unproven";
    return `<div class="row" data-proof-step="${escapeHtml(st.id)}" data-proof-outcome="${escapeHtml(st.outcome)}">
      <span>${escapeHtml(stepLabel(st.id))} <span class="muted">(${escapeHtml(kindLabel(st.kind))})</span></span>
      <span class="${bad ? "text-warn" : ""}">${escapeHtml(outcomeLabel(st.outcome))}</span></div>`;
  }).join("");
  return `<section data-securevm-proof="${p.green ? "green" : "red"}">
    <div class="block-head"><span class="block-title">${ht("securevm.proofHead")}</span></div>
    <p class="${p.green ? "" : "text-warn"}">${p.green ? ht("securevm.proofGreen") : ht("securevm.proofRed")}</p>
    ${p.at && !p.at.startsWith("0001") ? `<p class="muted compact-copy">${escapeHtml(new Date(p.at).toLocaleString(intlLocale()))}</p>` : ""}
    ${rows}</section>`;
}

/**
 * The Linux proof. Its probes run inside the guest, so the target rows say
 * "the guest reports": they prove the rules on a guest that is not
 * compromised, while the guard reads the rules themselves on every pass. The
 * red proof opens the fence on purpose, so it runs only in CI; its step is
 * n/a here and says where it runs. Each step's detail is the script's own
 * proof line, shown as written.
 */
function linuxProof(p: SecureVMProof): string {
  const rows = (p.steps || []).map((st) => {
    const bad = st.outcome === "leak" || st.outcome === "broken" || st.outcome === "unproven";
    const red = st.kind === "red";
    // The script's red test has no step id of its own: any red step is it.
    const label = red ? t("securevm.linux.redStep") : stepLabel(st.id);
    const kind = st.kind === "green" ? `${kindLabel(st.kind)} · ${t("securevm.linux.guestReports")}` : kindLabel(st.kind);
    const outcome = red && st.outcome === "n/a" ? t("securevm.linux.redInCI") : outcomeLabel(st.outcome);
    return `<div class="row" data-proof-step="${escapeHtml(st.id)}" data-proof-outcome="${escapeHtml(st.outcome)}">
      <span>${escapeHtml(label)} <span class="muted">(${escapeHtml(kind)})</span>${st.detail ? `<br><span class="muted compact-copy" lang="en">${escapeHtml(st.detail)}</span>` : ""}</span>
      <span class="${bad ? "text-warn" : ""}">${escapeHtml(outcome)}</span></div>`;
  }).join("");
  return `<section data-securevm-proof="${p.green ? "green" : "red"}">
    <div class="block-head"><span class="block-title">${ht("securevm.proofHead")}</span></div>
    <p class="${p.green ? "" : "text-warn"}">${p.green ? ht("securevm.proofGreen") : ht("securevm.linux.proofRed")}</p>
    ${p.at && !p.at.startsWith("0001") ? `<p class="muted compact-copy">${escapeHtml(new Date(p.at).toLocaleString(intlLocale()))}</p>` : ""}
    <p class="muted compact-copy" data-securevm-guest-reports>${ht("securevm.linux.guestReportsWhy")}</p>
    ${rows}</section>`;
}

function layerList(a: SecureVMApp): string {
  const names = (a.layers || []).map(layerLabel);
  return names.length ? t("securevm.layers", { layers: names.join(", ") }) : t("securevm.noLayers");
}

function appRow(a: SecureVMApp, s: SecureVMStatus, asking = false): string {
  // The Undo question lists the VM's earners, so no placement may change
  // them while it is open: its placement buttons are off as while busy.
  const busy = !!s.busy || asking;
  const linux = s.platform === "linux";
  const inVM = a.placement === "vm";
  const vmLocked = !a.canVm;
  const vmTitle = vmLocked ? a.locked : !s.installed ? t("securevm.needsVM") : "";
  const choice = (where: "host" | "vm", label: string, disabled: boolean, title: string) =>
    `<button class="btn btn-sm ${a.placement === where ? "btn-primary" : "btn-ghost"}" data-securevm-place="${where}" data-slug="${escapeHtml(a.slug)}"${disabled || busy ? " disabled" : ""}${title ? ` title="${escapeHtml(title)}"` : ""}${a.placement === where ? ' aria-pressed="true"' : ""}>${escapeHtml(label)}</button>`;
  // Without a screen there is no Sign in, so the sign-in state is not shown.
  const status = !inVM ? "" : s.noScreen
    ? `<p class="muted compact-copy">${ht("securevm.appStateNoSignIn", { installed: triLabel(a.installed), running: triLabel(a.running) })}</p>`
    : `<p class="muted compact-copy">${ht("securevm.appState", { installed: triLabel(a.installed), running: triLabel(a.running), signedIn: triLabel(a.signedIn) })}</p>`;
  const signIn = inVM && !s.noScreen && a.signedIn !== "yes"
    ? `<button class="btn btn-sm btn-ghost" data-securevm-signin="${escapeHtml(a.slug)}"${busy ? " disabled" : ""}>${ht("securevm.signIn")}</button>`
    : "";
  // Linux: a deploy that may still finish is settled by sending it again,
  // which first checks whether its container is there.
  const tryAgain = linux && a.record === "deploying"
    ? `<button class="btn btn-sm btn-ghost" data-securevm-place="vm" data-securevm-try-again data-slug="${escapeHtml(a.slug)}"${busy ? " disabled" : ""}>${ht("securevm.linux.tryAgain")}</button>`
    : "";
  // Linux: out of the VM, an earner runs nowhere until Undo. While the VM gives no
  // list, nobody knows that it is out.
  const nowhere = linux && s.installed && !a.placement && a.installed !== "unknown"
    ? `<p class="muted compact-copy" data-securevm-nowhere>${ht("securevm.linux.nowhere")}</p>`
    : "";
  // Linux: what to know before the start, when the terms do not mention VMs.
  const terms = linux && !inVM && !vmLocked ? (s.terms || []).find((entry) => entry.slug === a.slug) : undefined;
  const termsNote = terms
    ? `<div data-securevm-terms>
        <p class="compact-copy">${ht("securevm.linux.termsSilent", { name: a.name })}</p>
        <p class="muted compact-copy"><q lang="en">${escapeHtml(terms.quote)}</q> <button class="guide-link" data-url="${escapeHtml(terms.url)}">${ht("securevm.linux.readTerms")}</button></p>
      </div>`
    : "";
  // Linux never starts an earner here from this page: the host choice only
  // takes an earner out of the VM.
  const host = linux && inVM ? t("securevm.linux.takeOut") : t("securevm.host");
  return `<div class="row" data-securevm-app="${escapeHtml(a.slug)}" data-placement="${escapeHtml(a.placement || "")}">
    <div>
      <strong>${escapeHtml(a.name)}</strong>
      ${status}
      ${a.detail ? `<p class="text-warn compact-copy">${escapeHtml(a.detail)}</p>` : ""}
      ${nowhere}
      ${termsNote}
      ${vmLocked ? `<p class="muted compact-copy" data-securevm-locked>${escapeHtml(a.locked)}</p>` : ""}
      ${a.note ? `<p class="muted compact-copy">${escapeHtml(a.note)}</p>` : ""}
      <p class="muted compact-copy">${escapeHtml(layerList(a))}</p>
    </div>
    <div class="header-actions">
      ${choice("host", host, linux && !inVM, "")}
      ${choice("vm", t("securevm.vm"), vmLocked || !s.installed, vmTitle)}
      ${tryAgain}
      ${signIn}
    </div>
  </div>`;
}

/** What Undo removed, kept on purpose and left behind. */
export function renderSecureVMRemoval(r: SecureVMRemoveResult | null | undefined, platform = ""): string {
  if (!r) return "";
  const list = (head: string, items: string[] | null, tag: string, item: (i: string) => string = escapeHtml) =>
    items && items.length ? `<p><strong>${escapeHtml(head)}</strong></p><ul data-securevm-${tag}>${items.map((i) => `<li>${item(i)}</li>`).join("")}</ul>` : "";
  const left = r.left && r.left.length ? list(t("securevm.leftHead"), r.left, "left") : `<p data-securevm-clean>${ht("securevm.nothingLeft")}</p>`;
  return `<section data-securevm-removal>${list(t("securevm.removedHead"), r.removed, "removed")}${list(t("securevm.keptHead"), r.kept, "kept", platform === "linux" ? linuxKept : escapeHtml)}${left}</section>`;
}

/**
 * A Linux kept item is "<what>: <undo>", where undo is the sudo command that
 * undoes it by hand. The what can hold ": " itself ("packages the install
 * added: ..."), so the split is at the last ": sudo ". The command shows as
 * code with Copy; an item without one shows as it is.
 */
function linuxKept(item: string): string {
  const m = /^(.*): (sudo .+)$/s.exec(item);
  if (!m) return escapeHtml(item);
  return `${escapeHtml(m[1])}<div class="detail-block"><div class="snippet-header"><code>${escapeHtml(m[2])}</code><button type="button" class="secondary compact-btn" data-securevm-copy="${escapeHtml(m[2])}" data-copy-text="${escapeHtml(m[2])}">${ht("copy.copy")}</button></div></div>`;
}

/** The Windows the VM installs, as the user picks it before a first install on Windows. */
export interface SecureVMMedia {
  iso: string;
  edition: "home" | "pro";
  key: string;
}

export const microsoftWindows11Download = "https://www.microsoft.com/software-download/windows11";

export interface SecureVMView {
  askUndo?: boolean;
  /** Linux: what Undo will delete and keep, shown in its question. */
  undoPlan?: SecureVMUndoPlan | null;
  /** Linux: why that plan could not be read; "" while it is read. */
  undoPlanError?: string;
  removal?: SecureVMRemoveResult | null;
  now?: number;
  media?: SecureVMMedia;
}

export function canEditSecureVMMedia(s: SecureVMStatus): boolean {
  return s.platform === "windows" && !s.installed && !!(s.mediaEditable || s.needsMedia);
}

export function hasSecureVMMedia(media: SecureVMMedia): boolean {
  return media.iso !== "" && media.key.trim() !== "";
}

export function secureVMInstallReady(s: SecureVMStatus, media: SecureVMMedia): boolean {
  return !canEditSecureVMMedia(s) || hasSecureVMMedia(media)
    || (!s.needsMedia && !media.iso && !media.key.trim());
}

/** The ISO, edition and key fields of a first install on Windows. */
function mediaForm(s: SecureVMStatus, m: SecureVMMedia): string {
  if (!canEditSecureVMMedia(s)) return "";
  const dis = s.busy ? " disabled" : "";
  const option = (v: "home" | "pro", label: string) => `<option value="${v}"${m.edition === v ? " selected" : ""}>${escapeHtml(label)}</option>`;
  return `<div data-securevm-media>
    <p><strong>${ht("securevm.win.mediaHead")}</strong></p>
    <div class="header-actions">
      <button class="btn btn-ghost" data-securevm-action="pick-iso"${dis}>${ht("securevm.win.pickISO")}</button>
      <button class="btn btn-ghost" data-securevm-link="get-iso" data-url="${microsoftWindows11Download}">${ht("securevm.win.getISO")}</button>
    </div>
    <p class="muted compact-copy" data-securevm-iso>${m.iso ? escapeHtml(m.iso) : ht("securevm.win.noISO")}</p>
    <label class="setting-row"><span><strong>${ht("securevm.win.edition")}</strong></span>
      <select data-securevm-edition${dis}>${option("pro", t("securevm.win.pro"))}${option("home", t("securevm.win.home"))}</select></label>
    <label class="setting-row"><span><strong>${ht("securevm.win.key")}</strong></span>
      <input type="text" autocomplete="off" spellcheck="false" placeholder="XXXXX-XXXXX-XXXXX-XXXXX-XXXXX" data-securevm-key value="${escapeHtml(m.key)}"${dis}></label>
  </div>`;
}

/** The whole Secure VM section. */
export function renderSecureVM(s: SecureVMStatus | null | undefined, view: SecureVMView = {}): string {
  const now = view.now ?? Date.now();
  if (!s) return `<section data-securevm="loading"><p class="muted">…</p></section>`;
  const linux = s.platform === "linux";
  // Undo's own result first; else one that came after it returned (the sudo
  // line on Linux), which the status carries.
  const removal = view.removal ?? s.removal;
  // On Linux the guard connects the VM after each good pass and proves the
  // fence from inside it afterwards, so the macOS "proves before online" line
  // does not hold there.
  const head = `<div class="block-head"><span class="block-title">${ht("securevm.title")}</span></div><p class="muted compact-copy">${ht(linux ? "securevm.linux.intro" : "securevm.intro")}</p>`;
  if (!s.available) {
    return `<section data-securevm="unavailable">${head}<p class="muted">${s.unavailable ? escapeHtml(s.unavailable) : ht("securevm.unavailable")}</p>${renderSecureVMRemoval(removal, s.platform)}</section>`;
  }
  const win = s.platform === "windows";
  const media = view.media ?? { iso: "", edition: "pro", key: "" };
  const cost = !s.installed
    ? `<p><strong>${ht("securevm.installHead")}</strong></p>
       <p class="muted compact-copy" data-securevm-cost>${s.cost.downloadGb > 0
         ? ht("securevm.installCost", { memory: gb(s.cost.memoryGb), cores: s.cost.cores, disk: gb(s.cost.diskGb), download: gb(s.cost.downloadGb) })
         // Not measured yet (Linux): a download of unknown size, never "0 GB".
         : ht("securevm.installCostNoDownload", { memory: gb(s.cost.memoryGb), cores: s.cost.cores, disk: gb(s.cost.diskGb) })}</p>
       ${win
         ? `<p class="muted compact-copy">${ht("securevm.win.installOnce")}</p>
            <p class="muted compact-copy">${ht("securevm.win.network")}</p>
            <p class="muted compact-copy" data-securevm-licence>${ht("securevm.win.licence")}</p>
            <p class="muted compact-copy" data-securevm-payback>${ht("securevm.win.payback")}</p>`
         : linux
           ? `<p class="muted compact-copy">${ht("securevm.linux.installOnce")}</p>
            <p class="muted compact-copy" data-securevm-licence>${ht("securevm.linux.licence")}</p>`
         : `<p class="muted compact-copy">${ht("securevm.installOnce")}</p>
            <p class="muted compact-copy" data-securevm-licence>${ht("securevm.licence")}</p>`}`
    : "";
  const apps = s.apps || [];
  // On Windows the earners go in by hand in the VM window (no placement yet).
  const appsHtml = `<section data-securevm-apps>
    <div class="block-head"><span class="block-title">${ht("securevm.appsHead")}</span></div>
    ${linux ? `<p class="muted compact-copy" data-securevm-others-stay>${ht("securevm.linux.othersStay")}</p>` : ""}
    ${win ? `<p class="block-empty">${ht("go.winvm.engine.byHand")}</p>` : apps.length ? apps.map((a) => appRow(a, s, linux && !!view.askUndo)).join("") : `<p class="block-empty">${ht("securevm.appsEmpty")}</p>`}
  </section>`;
  return `<section data-securevm="${s.installed ? "installed" : "absent"}">
    ${head}
    ${s.installed ? stateLine(s) : ""}
    ${cost}
    ${mediaForm(s, media)}
    ${progressLine(s)}
    ${errorLines(s, now)}${adminCommand(s)}
    ${actions(s, !!view.askUndo, media, view.undoPlan ?? null, view.undoPlanError ?? "")}
  </section>
  ${renderSecureVMRemoval(removal, s.platform)}
  ${s.installed ? renderSecureVMProof(s.proof, s.platform) : ""}
  ${appsHtml}`;
}
