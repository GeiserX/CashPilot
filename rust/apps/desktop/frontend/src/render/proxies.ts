// The Proxies section of the Fleet page: proxies the owner runs copies of services
// through, so this machine earns on more than one exit IP. It mirrors the Proxies
// section of the web console's fleet page, documented at PROXIES_DOCS_URL; the
// Desktop differences are in this repo's docs/proxies.md.
//
// Pure: takes the state the backend sent, returns HTML, touches no global.
//
// Two rules this file exists to keep:
//   - a proxy's user, password or auth key is never printed. The backend never sends
//     them (only "set: true"), and the editor's boxes for them are always empty;
//   - an exit IP nobody has seen yet renders as an em dash, never as an address,
//     and gets no IP checks badge.

import type { IPScore, ProxiesState, ProxyCopyView, ProxyImportLine, ProxyImportResult, ProxyView } from "../wails";
import { deployNotice, type DeployStatus } from "./deploy_consent.js";
import { escapeHtml, localStamp, localStampsIn } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht, raw, t } from "./i18n.js";
import { ipBadge } from "./ipquality.js";
import { ackText } from "./route.js";
import { dockerBlocked, dockerBlockedNote, type RuntimeInput } from "./runtime_state.js";

const GB = 1_000_000_000;

/** The published page on proxied copies, opened from the section's help link. */
export const PROXIES_DOCS_URL = "https://geiserx.github.io/CashPilot/proxies/";

/** Bytes in the decimal GB providers sell, one decimal under 100 GB. */
export function formatGB(bytes: number): string {
  const gb = (Number.isFinite(bytes) ? bytes : 0) / GB;
  return `${gb < 100 ? gb.toFixed(1) : Math.round(gb)} GB`;
}

function kindLabel(kind: string): string {
  switch (kind) {
    case "socks5": return "SOCKS5";
    case "http": return "HTTP CONNECT";
    case "tailscale": return t("proxies.kind.tailscale");
    default: return kind;
  }
}

function secretName(name: string): string {
  switch (name) {
    case "username": return t("proxies.secret.username");
    case "password": return t("proxies.secret.password");
    case "auth_key": return t("proxies.secret.authKey");
    default: return name.replace("_", " ");
  }
}

function target(p: ProxyView): string {
  if (p.kind === "tailscale") return ht("proxies.exitNode", { node: p.exitNode ?? "" });
  return `${escapeHtml(p.host)}:${escapeHtml(String(p.port))}`;
}

function exitText(ip: string, country: string, score?: IPScore | null): string {
  if (!ip) return "&mdash;";
  const badge = ipBadge(score);
  return `${escapeHtml(ip)}${country ? ` (${escapeHtml(country)})` : ""}${badge ? ` ${badge}` : ""}`;
}

/** The cap line: off, or used of cap, where it stops, and when it resets. */
export function capText(p: ProxyView): string {
  const cap = p.cap;
  if (!cap.enabled) return t("proxies.noCap");
  const used = formatGB(cap.usedBytes);
  const total = formatGB(cap.capBytes);
  return cap.resetDay
    ? t("proxies.cap.resetDay", { used, total, pct: String(cap.thresholdPct), day: String(cap.resetDay) })
    : t("proxies.cap.resetByHand", { used, total, pct: String(cap.thresholdPct) });
}

function copyRow(proxyId: number, c: ProxyCopyView, capped: boolean, blocked: string): string {
  const running = c.status === "running";
  const status = c.stoppedByCap ? t("proxies.stoppedByCap") : c.status;
  // What its owner ticked that lowers its isolation (a capability, the tun device),
  // and how to take it back: Withdraw removes the copy and keeps its volumes. The
  // account risk and the no-inbound tick lower no isolation, so they get no badge.
  const reduced = c.reduced || [];
  const badge = reduced.length
    ? ` <span class="badge" title="${escapeHtml([...reduced.map(ackText), t("proxies.withdrawHint")].join(" "))}">${ht("proxies.reduced")}</span>`
    : "";
  return `
    <li class="proxy-copy" data-proxy-copy="${escapeHtml(c.slug)}">
      <span><strong>${escapeHtml(c.name || c.slug)}</strong> &middot; ${escapeHtml(status)} &middot; ${ht("proxies.copyExit", { ip: raw(exitText(c.exitIp, c.exitCountry, c.exitScore)) })}${badge}</span>
      <span class="device-actions">
        ${running
          ? `<button class="secondary compact-btn" data-proxy-copy-stop="${proxyId}" data-slug="${escapeHtml(c.slug)}">${ht("proxies.stop")}</button>`
          : capped
            // A capped proxy refuses every start until its usage is reset or the cap changes.
            ? `<button class="secondary compact-btn" disabled title="${ht("proxies.cappedStartTitle")}">${ht("proxies.start")}</button>`
            // A proxied copy is a container on this computer: Start waits for Docker.
            : `<button class="secondary compact-btn" data-proxy-copy-start="${proxyId}" data-slug="${escapeHtml(c.slug)}"${blocked ? ` disabled title="${escapeHtml(blocked)}"` : ""}>${ht("proxies.start")}</button>`}
        <button class="danger compact-btn" data-proxy-copy-remove="${proxyId}" data-slug="${escapeHtml(c.slug)}">${reduced.length ? ht("proxies.withdraw") : ht("proxies.remove")}</button>
      </span>
      ${c.tripped ? `<p class="tip">${ht("proxies.tripped")}</p>` : ""}
    </li>`;
}

/** One proxy's card. `blocked` is why Docker cannot start its copies now, or "". */
export function renderProxyCard(p: ProxyView, blocked = ""): string {
  const secrets = Object.entries(p.secrets || {})
    .filter(([, set]) => set)
    .map(([name]) => `<span class="badge">${ht("proxies.stored", { name: secretName(name) })}</span>`)
    .join("");
  const test = p.lastTest
    ? p.lastTest.ok
      ? `<p class="muted compact-copy">${ht("proxies.testPassed", { at: localStamp(p.lastTest.at ?? "") })}</p>`
      : `<p class="tip">${ht("proxies.testFailed", { at: localStamp(p.lastTest.at ?? ""), error: localStampsIn(p.lastTest.error ?? "") })}</p>`
    : "";
  const capped = p.cap.cappedAt ? `<p class="tip">${p.cap.capReason ? ht("proxies.stoppedReason", { reason: p.cap.capReason }) : ht("proxies.stoppedCap")}</p>` : "";
  return `
    <article class="fleet-device proxy-card" data-proxy="${p.id}">
      <div class="split">
        <div>
          <strong>${escapeHtml(p.name)}</strong>
          <p class="muted compact-copy">${escapeHtml(kindLabel(p.kind))} &middot; ${target(p)}${p.rotating ? ` &middot; ${ht("proxies.rotating")}` : ""}</p>
          <p class="muted compact-copy">${ht("proxies.exit", { ip: raw(exitText(p.lastExitIp, p.lastCountry, p.lastExitScore)) })} &middot; ${escapeHtml(capText(p))}</p>
        </div>
        <div class="device-actions">
          <button class="secondary compact-btn" data-proxy-test="${p.id}">${ht("proxies.test")}</button>
          <button class="secondary compact-btn" data-proxy-edit="${p.id}">${ht("proxies.edit")}</button>
          ${p.cap.enabled ? `<button class="secondary compact-btn" data-proxy-reset="${p.id}">${ht("proxies.resetUsage")}</button>` : ""}
          <button class="danger compact-btn" data-proxy-delete="${p.id}">${ht("proxies.delete")}</button>
        </div>
      </div>
      ${secrets ? `<div class="badge-row">${secrets}</div>` : ""}
      ${capped}
      ${test}
      ${(p.copies || []).length ? `<ul class="proxy-copies">${p.copies.map((c) => copyRow(p.id, c, !!p.cap.cappedAt, blocked)).join("")}</ul>` : `<p class="muted compact-copy">${ht("proxies.noCopies")}</p>`}
    </article>`;
}

/**
 * The add or edit form. A secret box is always empty: on an edit, blank keeps what
 * is stored while the proxy points at the same server, and the "Remove the stored
 * ..." box drops it. A new host, port or login server needs the secret typed again.
 */
export function renderProxyEditor(p: ProxyView | null): string {
  const v = p || {
    id: 0, name: "", kind: "socks5", host: "", port: 0, exitNode: "", loginServer: "", rotating: false,
    secrets: { username: false, password: false, auth_key: false },
    cap: { enabled: false, capBytes: 0, thresholdPct: 90, resetDay: 0, usedBytes: 0, periodStart: "", cappedAt: "", capReason: "" },
    lastExitIp: "", lastCountry: "", lastCheckedAt: "", lastTest: null, copies: [],
  };
  const text = (name: string, label: string, value: string, placeholder = "", help = "") => `
    <label>
      <span>${escapeHtml(label)}</span>
      <input data-proxy-field="${name}" type="text" spellcheck="false" autocomplete="off" placeholder="${escapeHtml(placeholder)}" value="${escapeHtml(value)}" />
      ${help ? `<small class="muted">${escapeHtml(help)}</small>` : ""}
    </label>`;
  const secret = (name: string, label: string, clearLabel: string) => {
    const stored = !!(v.secrets as Record<string, boolean>)[name];
    return `
    <label>
      <span>${escapeHtml(label)}</span>
      <input data-proxy-field="${name}" type="password" autocomplete="new-password" value="" placeholder="${stored ? (name === "auth_key" ? ht("proxies.storedKeepLogin") : ht("proxies.storedKeepHost")) : ""}" />
      ${stored ? `<small><input type="checkbox" data-proxy-field="clear_${name}" /> ${escapeHtml(clearLabel)}</small>` : ""}
    </label>`;
  };
  const kind = (value: string, label: string) => `<option value="${value}" ${v.kind === value ? "selected" : ""}>${escapeHtml(label)}</option>`;
  const capGB = v.cap.enabled ? String(v.cap.capBytes / GB) : "";
  return `
    <form class="custom-editor panel" data-proxy-editor="${v.id}" onsubmit="return false">
      <h3>${p ? ht("proxies.editTitle", { name: p.name }) : ht("proxies.addTitle")}</h3>
      <p class="muted compact-copy">${ht("proxies.editorIntro")}</p>
      ${p && (p.copies || []).length ? `<p class="muted compact-copy">${ht("proxies.applyChange")}</p>` : ""}
      <div class="credential-grid">
        ${text("name", t("proxies.name"), v.name, t("proxies.namePlaceholder"))}
        <label><span>${ht("proxies.type")}</span><select data-proxy-field="kind">${kind("socks5", kindLabel("socks5"))}${kind("http", kindLabel("http"))}${kind("tailscale", kindLabel("tailscale"))}</select></label>
        ${text("host", t("proxies.host"), v.host, "gate.example.net", t("proxies.hostHelp"))}
        ${text("port", t("proxies.port"), v.port ? String(v.port) : "", "7000")}
        ${secret("username", t("proxies.user"), t("proxies.clear.username"))}
        ${secret("password", t("proxies.password"), t("proxies.clear.password"))}
        ${secret("auth_key", t("proxies.authKey"), t("proxies.clear.authKey"))}
        ${text("exit_node", t("proxies.exitNodeLabel"), v.exitNode, t("proxies.exitNodePlaceholder"), t("proxies.tailscaleOnly"))}
        ${text("login_server", t("proxies.loginServer"), v.loginServer, "https://headscale.example.net", t("proxies.loginServerHelp"))}
        ${text("cap_gb", t("proxies.capGb"), capGB, "10", t("proxies.capGbHelp"))}
        ${text("cap_threshold_pct", t("proxies.stopAt"), String(v.cap.thresholdPct || 90), "90")}
        ${text("reset_day", t("proxies.resetDay"), v.cap.resetDay ? String(v.cap.resetDay) : "", "1", t("proxies.resetDayHelp"))}
        <label><span>${ht("proxies.rotatingLabel")}</span><input type="checkbox" data-proxy-field="rotating" ${v.rotating ? "checked" : ""} /></label>
      </div>
      <div class="actions left">
        <button class="primary" data-proxy-save type="button">${p ? ht("proxies.saveChanges") : ht("proxies.addProxy")}</button>
        <button class="secondary" data-proxy-cancel type="button">${ht("proxies.cancel")}</button>
      </div>
    </form>`;
}

/**
 * The values to send from the editor's fields. Checkboxes arrive as "true"/"false";
 * a blank secret is left out, so the stored one is kept.
 */
export function proxyValuesFrom(fields: Record<string, string>): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [key, raw] of Object.entries(fields)) {
    const value = String(raw ?? "");
    if ((key === "username" || key === "password" || key === "auth_key") && value === "") continue;
    out[key] = key === "username" || key === "password" || key === "auth_key" ? value : value.trim();
  }
  return out;
}

/** The most characters one pasted list may hold: internal/proxies.ImportMaxChars. */
export const PROXY_LIST_MAX_CHARS = 100_000;

/** The fields of the paste box the backend reads besides the text. */
const PROXY_LIST_FIELDS = ["default_kind", "name_prefix", "cap_gb", "cap_threshold_pct", "reset_day", "rotating"];

/**
 * The values to send with a pasted list: the paste box's own fields, trimmed, and
 * nothing else. The list itself is sent as typed, apart from this.
 */
export function proxyListValuesFrom(fields: Record<string, string>): Record<string, string> {
  const out: Record<string, string> = {};
  for (const key of PROXY_LIST_FIELDS) {
    if (key in fields) out[key] = String(fields[key] ?? "").trim();
  }
  return out;
}

/**
 * Why a file picked for the paste box is not read, or "". A file that cannot fit the
 * limit even at one byte a character is refused before it is loaded.
 */
export function proxyListFileRefusal(bytes: number): string {
  return bytes > PROXY_LIST_MAX_CHARS * 4 ? t("go.proxies.import.tooLong", { n: PROXY_LIST_MAX_CHARS }) : "";
}

/** A pasted list and its box's settings, as Check and Add send them. */
export interface ProxyListInput {
  text: string;
  values: Record<string, string>;
}

/**
 * The open Add many proxies box: its last Check the list, the exact list and settings
 * that check was sent (Add sends these, never the form read again), and whether an
 * Add runs now.
 */
export interface ProxyPasting {
  result: ProxyImportResult | null;
  checked: ProxyListInput | null;
  adding: boolean;
  /** The Check that started last in this box; kept through edits. */
  checkRun?: number;
  /** Which Add runs now (proxyListAddStarted); kept through edits made while it runs. */
  addRun?: number;
  /** The check no longer holds, but its Add still runs: the form went away or a newer Check failed. */
  formLost?: boolean;
}

/** A box just opened: nothing checked, nothing running. */
export function openProxyPasting(): ProxyPasting {
  return { result: null, checked: null, adding: false };
}

/** Whether two inputs are the same list with the same settings. */
export function sameProxyListInput(a: ProxyListInput, b: ProxyListInput): boolean {
  if (a.text !== b.text) return false;
  const keys = [...new Set([...Object.keys(a.values), ...Object.keys(b.values)])];
  return keys.every((k) => a.values[k] === b.values[k]);
}

/** The box as Check number run starts: from now on only its answer counts. */
export function proxyListCheckStarted(pasting: ProxyPasting | null, run: number): ProxyPasting | null {
  return pasting && { ...pasting, checkRun: run };
}

/** Whether Check number run is the one that started last in this box. */
export function proxyListCheckIsLatest(pasting: ProxyPasting | null, run: number): boolean {
  return pasting?.checkRun === run;
}

/**
 * The box once its last Check failed: a result from before it says nothing about the
 * list now. A running Add still needs that check to know its box when it ends, so
 * proxyListAddDone drops it then.
 */
export function proxyListCheckFailed(pasting: ProxyPasting | null, run: number): ProxyPasting | null {
  if (!pasting || !proxyListCheckIsLatest(pasting, run)) return pasting;
  return pasting.adding ? { ...pasting, formLost: true } : proxyListEdited(pasting);
}

/**
 * The box once a Check comes back. sent is what the check was sent and now what the
 * form holds as it returns: when the owner changed the list or a setting meanwhile,
 * the result describes a list that is no longer there, so it is dropped. The box is
 * left as it is: the edit already dropped the check it had, and a newer Check of the
 * list now in the form may have come back first. For the same reason only the Check
 * that started last in this box counts, whether a newer one worked, failed or runs.
 */
export function proxyListCheckDone(pasting: ProxyPasting | null, sent: ProxyListInput, now: ProxyListInput, result: ProxyImportResult, run: number): ProxyPasting | null {
  if (!pasting || !proxyListCheckIsLatest(pasting, run)) return pasting;
  if (!sameProxyListInput(sent, now)) return pasting;
  return { ...pasting, result, checked: { text: sent.text, values: { ...sent.values } }, formLost: false };
}

/**
 * What Add sends: the list and settings the shown check was sent, or null when there
 * is no check to add or an Add already runs (a double click adds once).
 */
export function proxyListAddInput(pasting: ProxyPasting | null): ProxyListInput | null {
  if (!pasting || pasting.adding || !pasting.result || !pasting.checked) return null;
  return pasting.checked;
}

/** The box as Add number run starts: a second Add waits for this one to end. */
export function proxyListAddStarted(pasting: ProxyPasting, run: number): ProxyPasting {
  return { ...pasting, adding: true, addRun: run };
}

/**
 * The box once Add number run ends. sent is what it added. Only a box this Add
 * started from is changed: one the owner closed, or closed and opened again for
 * another list, is left alone. An added list closes its box only if the box still
 * holds that list; one edited meanwhile stays open with the new text. A failed Add
 * leaves the checked list in place, ready to try again, unless its form went away
 * meanwhile: the box then holds an empty form, and the check goes too.
 */
export function proxyListAddDone(pasting: ProxyPasting | null, run: number, sent: ProxyListInput, added: boolean): ProxyPasting | null {
  if (!pasting || pasting.addRun !== run) return pasting;
  if (added && pasting.checked && sameProxyListInput(pasting.checked, sent)) return null;
  const ended = { ...pasting, adding: false, addRun: undefined, formLost: false };
  return pasting.formLost ? proxyListEdited(ended) : ended;
}

/** The box once its list or a setting changed: the last check no longer holds. */
export function proxyListEdited(pasting: ProxyPasting | null): ProxyPasting | null {
  return pasting && { ...pasting, result: null, checked: null };
}

/**
 * The box as a redraw finds it. With no live form to carry over (the owner left
 * Fleet and came back), the fresh form is empty, so a check of the list it held is
 * dropped: a preview is only ever drawn beside the list it describes. A running Add
 * still needs its check to know its box when it ends, so proxyListAddDone drops it.
 */
export function proxyPastingForRedraw(pasting: ProxyPasting | null, hasLiveForm: boolean): ProxyPasting | null {
  if (!pasting || hasLiveForm) return pasting;
  return pasting.adding ? { ...pasting, formLost: true } : proxyListEdited(pasting);
}

/** A line's check: why it is refused, which line or proxy it repeats, or ready. */
function proxyListCheck(line: ProxyImportLine, proxies: ProxyView[]): string {
  if (line.error) return `<span class="badge tone-fail">${escapeHtml(line.error)}</span>`;
  if (line.duplicateOfLine) return `<span class="badge warn">${ht("proxies.import.dupLine", { line: line.duplicateOfLine })}</span>`;
  if (line.duplicateOfProxy) {
    const stored = proxies.find((p) => p.id === line.duplicateOfProxy);
    return `<span class="badge warn">${ht("proxies.import.dupProxy", { name: stored ? stored.name : `#${line.duplicateOfProxy}` })}</span>`;
  }
  return `<span class="badge tone-ok">${ht("proxies.import.ready")}</span>`;
}

/**
 * What Check the list found: one row per line with its type, host, port, whether it
 * has a user and a password (never their values, which the backend never sends), and
 * its check; then Add for the ready lines. proxies are the stored ones, to name the
 * proxy a line repeats.
 */
export function renderProxyListPreview(result: ProxyImportResult, proxies: ProxyView[], adding = false): string {
  const set = (on: boolean) => (on ? ht("proxies.import.set") : ht("proxies.import.none"));
  const rows = (result.lines || []).map((x) => `
        <tr data-proxy-list-line="${x.line}">
          <td>${x.line}</td>
          <td>${x.kind ? escapeHtml(kindLabel(x.kind)) : ""}</td>
          <td><code>${x.error ? "" : escapeHtml(x.host)}</code></td>
          <td>${x.port && !x.error ? x.port : ""}</td>
          <td>${set(x.hasUser)}</td>
          <td>${set(x.hasPassword)}</td>
          <td>${proxyListCheck(x, proxies)}</td>
        </tr>`).join("");
  const c = result.counts;
  return `
      <p class="muted compact-copy" data-proxy-list-summary>${ht("proxies.import.summary", { ok: c.ok, dup: c.duplicate, bad: c.error })}</p>
      <div class="table-scroll"><table class="breakdown-table proxy-list-table">
        <thead><tr><th scope="col">#</th><th scope="col">${ht("proxies.import.col.type")}</th><th scope="col">${ht("proxies.host")}</th><th scope="col">${ht("proxies.port")}</th><th scope="col">${ht("proxies.user")}</th><th scope="col">${ht("proxies.password")}</th><th scope="col">${ht("proxies.import.col.check")}</th></tr></thead>
        <tbody>${rows}</tbody>
      </table></div>
      <p class="muted compact-copy">${ht("proxies.import.secretsNote")} ${ht("proxies.import.termsNote")}</p>
      <div class="actions left">
        <button class="primary" data-proxy-list-add type="button"${c.ok && !adding ? "" : " disabled"}>${c.ok ? ht("proxies.import.add", { n: c.ok }) : ht("proxies.import.nothing")}</button>
      </div>`;
}

/**
 * The Add many proxies box. Its boxes are drawn empty: across a redraw the screen
 * keeps the live form, as it keeps the proxy editor, so a pasted list is not lost.
 * result is the last Check the list, or null; adding is whether its Add runs now.
 */
export function renderProxyList(result: ProxyImportResult | null, proxies: ProxyView[], adding = false): string {
  const field = (name: string, label: string, attrs: string, help = "") => `
          <label>
            <span>${escapeHtml(label)}</span>
            <input data-proxy-list-field="${name}" ${attrs} />
            ${help ? `<small class="muted">${escapeHtml(help)}</small>` : ""}
          </label>`;
  return `
    <div class="custom-editor panel proxy-list" data-proxy-list>
      <form data-proxy-list-form onsubmit="return false" autocomplete="off">
        <h3>${ht("proxies.import.title")}</h3>
        <p class="muted compact-copy">${ht("proxies.import.lead")}</p>
        <label class="proxy-list-text">
          <span>${ht("proxies.import.text")}</span>
          <textarea data-proxy-list-field="text" rows="8" spellcheck="false" autocomplete="off" placeholder="socks5://user:password@gate.example.net:7000&#10;203.0.113.20:8080:user:password"></textarea>
          <small class="muted">${ht("proxies.import.help")}</small>
        </label>
        <div class="credential-grid">
          <label><span>${ht("proxies.import.file")}</span><input type="file" data-proxy-list-file accept=".txt,.csv,text/plain" /></label>
          <label><span>${ht("proxies.import.defaultKind")}</span><select data-proxy-list-field="default_kind"><option value="socks5">${escapeHtml(kindLabel("socks5"))}</option><option value="http">${escapeHtml(kindLabel("http"))}</option></select></label>
          ${field("name_prefix", t("proxies.import.prefix"), 'type="text" maxlength="60" spellcheck="false" placeholder="isp"', t("proxies.import.prefixHint"))}
        </div>
        <p class="compact-copy"><strong>${ht("proxies.import.shared")}</strong></p>
        <div class="credential-grid">
          ${field("cap_gb", t("proxies.capGb"), 'type="text" placeholder="10"', t("proxies.capGbHelp"))}
          ${field("cap_threshold_pct", t("proxies.stopAt"), 'type="text" value="90" placeholder="90"')}
          ${field("reset_day", t("proxies.resetDay"), 'type="text" placeholder="1"', t("proxies.resetDayHelp"))}
          <label><span>${ht("proxies.rotatingLabel")}</span><input type="checkbox" data-proxy-list-field="rotating" /></label>
        </div>
        <div class="actions left">
          <button class="secondary" data-proxy-list-check type="button">${ht("proxies.import.check")}</button>
          <button class="secondary" data-proxy-list-cancel type="button">${ht("proxies.cancel")}</button>
        </div>
      </form>
      <div data-proxy-list-preview aria-live="polite">${result ? renderProxyListPreview(result, proxies, adding) : ""}</div>
    </div>`;
}

/**
 * Whether a Fleet redraw that started as `request` may still write the page. The
 * page reads the backend twice before it draws, so the owner may have opened another
 * view, or a newer redraw may have started, in the meantime; then this one is dropped.
 */
export function fleetRedrawIsCurrent(request: number, latest: number, activeView: string): boolean {
  return request === latest && activeView === "fleet";
}

/**
 * Whether the open proxy editor in the DOM is carried over a redraw. Its typed values
 * (a new password included) live only in the DOM until Save, so a redraw caused by an
 * action on another card keeps it when the redraw opens the same proxy's editor ("0"
 * for the Add form). Another proxy's editor, or none, is drawn fresh.
 */
export function keepsLiveProxyEditor(liveId: string | null | undefined, freshId: string | null | undefined): boolean {
  return liveId != null && freshId != null && liveId === freshId;
}

/**
 * The whole section. editing is the proxy open in the editor, "new", or null.
 * runtime is the shared Docker status: a copy runs in Docker on this computer, so
 * Run a copy and Start wait for it, with the way to Runtime beside them. pasting is
 * the open Add many proxies box with its last check, or null when it is closed.
 */
export function renderProxiesSection(state: ProxiesState, editing: ProxyView | "new" | null, deployStatus?: DeployStatus, runtime?: Pick<RuntimeInput, "available" | "reason">, pasting: { result: ProxyImportResult | null; adding?: boolean } | null = null): string {
  const proxies = state.proxies || [];
  const blocked = runtime ? dockerBlocked(runtime) : "";
  const blockedNote = runtime ? dockerBlockedNote(runtime) : "";
  const candidates = state.candidates || [];
  const editor = editing === "new" ? renderProxyEditor(null) : editing ? renderProxyEditor(editing) : "";
  const options = candidates
    .map((c) => `<option value="${escapeHtml(c.slug)}" ${c.refusal ? "disabled" : ""}>${c.refusal ? ht("proxies.candidateRefused", { name: c.name, refusal: c.refusal }) : escapeHtml(c.name)}</option>`)
    .join("");
  // The ticks a service needs behind a proxy (Honeygain's account risk, a capability
  // that lowers its isolation, inbound ports nobody reaches); Deploy sends only the
  // chosen service's ticks, and the backend refuses the copy without them. A service
  // that needs UDP says that only a Tailscale exit node carries it.
  const acks = candidates
    .filter((c) => !c.refusal)
    .flatMap((c) => [
      ...(c.udp ? [`<p class="muted compact-copy" data-proxy-udp-for="${escapeHtml(c.slug)}">${escapeHtml(c.name)}: ${ht("proxies.udpHint")}</p>`] : []),
      ...(c.needs || []).map((key) => `<label class="muted compact-copy"><input type="checkbox" data-proxy-ack-for="${escapeHtml(c.slug)}" name="proxy-ack:${escapeHtml(c.slug)}:${escapeHtml(key)}" value="${escapeHtml(key)}"> ${escapeHtml(ackText(key))}</label>`),
    ])
    .join("");
  // Route signature on each proxy option: editing a proxy keeps its ID, so a redraw
  // that changed its endpoint invalidates any preserved consent ticks (form_drafts.ts).
  const routeSig = (p: ProxyView) => JSON.stringify([p.kind, p.host, p.port, p.exitNode, p.loginServer, Boolean(p.rotating)]);
  const proxyOptions = proxies.map((p) => `<option value="${p.id}" data-draft-sig="${escapeHtml(routeSig(p))}" ${p.cap.cappedAt ? "disabled" : ""}>${p.cap.cappedAt ? ht("proxies.proxyCapped", { name: p.name }) : escapeHtml(p.name)}</option>`).join("");
  const runForm = proxies.length && candidates.some((c) => !c.refusal)
    ? `
      <div class="fleet-form proxy-run-form" data-proxy-run>
        <select data-proxy-run-service name="proxy-run-service">${options}</select>
        <select data-proxy-run-proxy name="proxy-run-proxy">${proxyOptions}</select>
        <button class="primary compact-btn" data-proxy-run-deploy${deployStatus?.kind === "busy" || blocked ? " disabled" : ""}>${ht("proxies.runCopy")}</button>
      </div>${acks}`
    : `<p class="muted compact-copy">${proxies.length ? ht("proxies.deployFirst") : ht("proxies.addFirst")}</p>`;
  return `
    <section class="card proxies-panel">
      <div class="card-header">
        <span class="card-title">${ht("proxies.title")}</span>
        <div class="device-actions">
          ${pasting ? "" : `<button class="secondary compact-btn" data-proxy-list-open>${ht("proxies.import.button")}</button>`}
          ${editing ? "" : `<button class="secondary compact-btn" data-proxy-new>${ht("proxies.addProxy")}</button>`}
        </div>
      </div>
      <p class="muted">${ht("proxies.intro")} <button class="text-link" data-url="${PROXIES_DOCS_URL}">${ht("proxies.howItWorks")}</button></p>
      ${state.tunnelImageError ? `<p class="tip">${escapeHtml(state.tunnelImageError)}</p>` : ""}
      ${editor}
      ${pasting ? renderProxyList(pasting.result, proxies, pasting.adding ?? false) : ""}
      ${runForm}
      ${proxies.length ? blockedNote : ""}
      <div class="deploy-panel" data-proxy-deploy-status aria-live="polite">${deployStatus ? deployNotice(deployStatus.kind, deployStatus.text) : ""}</div>
      <div class="fleet-list">${proxies.map((p) => renderProxyCard(p, blocked)).join("")}</div>
    </section>`;
}
