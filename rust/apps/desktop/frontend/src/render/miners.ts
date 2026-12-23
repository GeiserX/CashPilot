// Fleet > a device's LAN miners: the latest reading of each miner it reads.
//
// It follows the web UI's fleet page (templates/fleet.html renderMiners), so a
// worker's miners read the same in both. An unknown figure is left out, never
// drawn as zero. There is no running cost here: the figure a miner reports is DC
// power at its board, not what the wall socket draws, and Desktop holds no
// electricity price. The server's fleet economics prices it.
//
// Pure: takes a snapshot, returns HTML, touches no global but the locale.

import type { MinerDevice, MinerSnapshot } from "../wails";
import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht, intlLocale, t } from "./i18n.js";

/** A reading older than this, in seconds, is drawn as stale (miners.StaleAfter). */
export const MINER_STALE_AFTER_S = 180;

// The fixed error words a row may carry (miners.knownErrors), by i18n key.
const DEVICE_ERRORS: Record<string, string> = {
  unreachable: "fleet.miner.error.unreachable",
  "timed out": "fleet.miner.error.timedOut",
  "refused (401)": "fleet.miner.error.refused",
  "not JSON": "fleet.miner.error.notJson",
  "too large": "fleet.miner.error.tooLarge",
  "address not allowed": "fleet.miner.error.notAllowed",
  "no figures": "fleet.miner.error.noFigures",
};

/** A row's error in the window's language. An unknown one is shown as it came. */
export function minerErrorText(error: string | null | undefined): string {
  if (!error) return "";
  const key = DEVICE_ERRORS[error];
  if (key) return t(key);
  const http = /^HTTP ([1-5][0-9]{2})$/.exec(error);
  return http ? t("fleet.miner.error.http", { code: http[1] }) : error;
}

/**
 * A list error, as a worker's heartbeat sends it in English (miners.TargetError),
 * in the window's language. Text in another shape is shown as it came.
 */
export function minerListErrorText(error: string): string {
  let m = /^CASHPILOT_MINERS accepts up to ([0-9]+) entries$/.exec(error);
  if (m) return t("fleet.miner.list.tooMany", { max: m[1] });
  m = /^Miner entry ([0-9]+): expected axeos:\/\/host\[:port\] or cgminer:\/\/host\[:port\]$/.exec(error);
  if (m) return t("fleet.miner.list.entry", { n: m[1] });
  m = /^(.*): address not allowed$/.exec(error);
  if (m) return t("fleet.miner.list.notAllowed", { entry: m[1] });
  return error;
}

function number(value: number): string {
  return new Intl.NumberFormat(intlLocale(), { maximumSignificantDigits: 5 }).format(value);
}

function difficulty(value: number): string {
  const units = ["", "k", "M", "G", "T", "P", "E"];
  const scale = value > 0 ? Math.min(units.length - 1, Math.max(0, Math.floor(Math.log10(value) / 3))) : 0;
  return number(value / 1000 ** scale) + units[scale];
}

function uptime(seconds: number): string {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const rest = seconds % 60;
  return hours ? `${hours} h ${minutes} m` : minutes ? `${minutes} m ${rest} s` : `${rest} s`;
}

function renderDevice(device: MinerDevice, online: boolean, now: number): string {
  const elapsed = (now - Date.parse(device.read_at)) / 1000;
  const known = Number.isFinite(elapsed); // a time this window cannot read has no age
  const ahead = elapsed < 0;
  const stale = !online || ahead || !(elapsed <= MINER_STALE_AFTER_S);
  const dot = stale ? "" : device.ok ? " ok" : " warn";
  const status = stale ? t("fleet.miner.stale") : device.ok ? t("fleet.miner.reading") : t("fleet.miner.readFailed");
  const clock = !known
    ? ""
    : ahead
      ? t("fleet.miner.ahead")
      : stale
        ? t("fleet.miner.lastReadAgo", { s: Math.floor(elapsed) })
        : t("fleet.miner.readAgo", { s: Math.floor(elapsed) });
  const label = [device.target, device.model, device.firmware].filter(Boolean).map((v) => escapeHtml(v)).join(" · ");
  const values: string[] = [];
  if (device.ok) {
    const ths = device.hashrate_ghs == null ? null : device.hashrate_ghs / 1000;
    if (ths != null) values.push(`${escapeHtml(number(ths))} TH/s`);
    if (device.hashrate_avg_ghs != null) values.push(escapeHtml(t("fleet.miner.avg", { rate: number(device.hashrate_avg_ghs / 1000) })));
    if (device.watts != null) {
      const note = device.protocol === "axeos" ? ht("fleet.miner.powerAxeos") : ht("fleet.miner.powerDevice");
      values.push(`<span title="${note}">${escapeHtml(number(device.watts))} W</span>`);
      if (ths != null && ths > 0 && Number.isFinite(device.watts / ths)) values.push(`${escapeHtml(number(device.watts / ths))} J/TH`);
    }
    if (device.temp_c != null) values.push(`${escapeHtml(number(device.temp_c))} °C`);
    if (device.vr_temp_c != null) values.push(escapeHtml(t("fleet.miner.regulator", { temp: number(device.vr_temp_c) })));
    if (device.best_diff != null) values.push(escapeHtml(t("fleet.miner.best", { diff: difficulty(device.best_diff) })));
    const pool = device.pool_url ? device.pool_url.split("://")[1] : "";
    if (pool) values.push(escapeHtml(t("fleet.miner.pool", { pool })));
    if (device.pool_user) values.push(escapeHtml(t("fleet.miner.user", { user: device.pool_user })));
    if (device.uptime_s != null) values.push(escapeHtml(t("fleet.miner.up", { uptime: uptime(device.uptime_s) })));
  } else {
    values.push(escapeHtml(minerErrorText(device.error)));
  }
  if (clock) values.push(`<span title="${escapeHtml(device.read_at)}">${escapeHtml(clock)}</span>`);
  return `<li${stale ? ' class="muted"' : ""}>
      <span class="runtime-dot${dot}" role="img" aria-label="${escapeHtml(status)}"></span> ${label}
      <div class="miner-values">${values.join(" · ")}</div>
    </li>`;
}

// Fleet keeps its miner rows fresh whenever it shows a device: a device's first
// miner report can arrive after the page opened, with no miners in it yet.
export function watchesMiners(fleet: { devices: unknown[] }): boolean {
  return fleet.devices.length > 0;
}

// A fleet as the miner refresh sees it. miners is null when Go could not read the
// stored reports, which is not the same as no device having miners.
export interface MinerFleet {
  devices: { id: number; status: string }[];
  miners?: Record<string, MinerSnapshot> | null;
}

// What a refresh tick draws. next is the fleet read now, or null when the read
// failed: then the last fleet is drawn again, so its ages and stale marks move on.
// A fleet whose reports could not be read keeps the last miners.
export function minerTick<T extends MinerFleet>(last: T | null, next: T | null | undefined): T | null {
  if (!next) return last;
  if (next.miners == null && last) return { ...next, miners: last.miners };
  return next;
}

// The miners a full Fleet draw shows: the ones read now, or the last ones when Go
// could not read the reports, as the refresh does.
export function minersToDraw<T extends MinerFleet>(last: T | null, fleet: T): T["miners"] {
  return (minerTick(last, fleet) ?? fleet).miners;
}

// The miner rows for each holder on the page, by device id. A device the fleet no
// longer has gets "", so the rows of a removed worker go.
export function minerRows(fleet: MinerFleet, ids: string[], now: number = Date.now()): Record<string, string> {
  const rows: Record<string, string> = {};
  for (const id of ids) {
    const device = fleet.devices.find((item) => String(item.id) === id);
    rows[id] = device ? renderMiners(fleet.miners?.[id], device.status === "online", now) : "";
  }
  return rows;
}

// One refresh at a time, and none that started before a newer full draw of Fleet:
// its answer is older than what the page shows.
export function tickGate() {
  let drawn = 0;
  let busy = false;
  return {
    drew() {
      drawn++;
    },
    start(): number | null {
      if (busy) return null;
      busy = true;
      return drawn;
    },
    finish(token: number): boolean {
      busy = false;
      return token === drawn;
    },
  };
}

/**
 * The LAN miners one device reads. Empty when it reads none. online is the
 * device's own status: every reading of a device that went offline is stale.
 * now is injectable so the "read N s ago" wording is testable.
 */
export function renderMiners(snapshot: MinerSnapshot | null | undefined, online: boolean, now: number = Date.now()): string {
  if (!snapshot) return "";
  const warnings = (snapshot.errors || []).map((e) => `<span class="badge warn">${escapeHtml(minerListErrorText(e))}</span>`).join(" ");
  const devices = (snapshot.devices || []).map((d) => renderDevice(d, online, now)).join("");
  const body = devices
    ? `<ul class="miner-list">${devices}</ul>`
    : snapshot.read_at
      ? ""
      : `<p class="muted compact-copy">${ht("fleet.miner.waiting")}</p>`;
  return `
    <div class="fleet-miners">
      <span class="fleet-miners-title">${ht("fleet.miner.title")}</span>
      ${warnings ? `<div class="badge-row">${warnings}</div>` : ""}
      ${body}
    </div>`;
}
