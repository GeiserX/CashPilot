// Pure formatting helpers, extracted from main.ts so they can be TESTED.
//
// app/shell.ts grabs `#app` at module scope, and it and main.ts import the Wails
// runtime, so importing either from a Node harness needs a DOM and Wails stubs.
// main.ts also imports style.css, so it needs a CSS loader too. Nothing in this
// file touches the document,
// the network or any global — importing it is free, which is the whole point.
//
// This is the first step CashPilot-Desktop-tft asks for. Behaviour is unchanged:
// both functions are moved verbatim, and main.ts imports them from here.

/** Escape the five characters that matter in an innerHTML sink. */
export function escapeHtml(value: string | undefined | null): string {
  return String(value || "").replace(
    /[&<>"']/g,
    (ch) =>
      ({
        "&": "&amp;",
        "<": "&lt;",
        ">": "&gt;",
        '"': "&quot;",
        "'": "&#039;",
      })[ch] || ch,
  );
}

import { intlLocale, t } from "./i18n.js";

const miningCurrencies = new Map([
  ["BTC", 8],
  ["XMR", 12],
  ["KAS", 8],
  ["ETC", 9],
  // HeroMiners pays Quantus in units of 1e-12.
  ["QTC", 12],
  // Coins unMineable pays in. Its API writes balances with 8 decimals.
  // NANO is its name for Nano (XNO). USDT and USDC are not here: services that are no
  // pool pay in them too, and those balances keep two decimals.
  ["BNB", 8],
  ["DOGE", 8],
  ["ERG", 8],
  ["LTC", 8],
  ["NANO", 8],
  ["PRL", 8],
  ["RVN", 8],
  ["SHIB", 8],
  ["TRX", 8],
  ["XEL", 8],
  // Kryptex Pool pays in this one.
  ["QUAI", 8],
]);

export function miningBalancePrecision(currency: string): number | undefined {
  return miningCurrencies.get(currency.trim().toUpperCase());
}

/**
 * A coin amount with no fixed precision, as the web's formatAmount writes it: at
 * least 8 decimals, more for a small amount so 8 significant digits show, up to
 * 12, with trailing zeros cut. unMineable pays in whichever coin the miner picks,
 * so a pool balance in a coin this file does not list must not round to 0.00.
 */
export function coinAmount(value: number): string {
  const amount = Number.isFinite(value) ? value : 0;
  const places = amount !== 0 ? Math.min(12, Math.max(8, 7 - Math.floor(Math.log10(Math.abs(amount))))) : 8;
  return amount.toFixed(places).replace(/(\.\d\d\d*?)0+$/, "$1");
}

// ISO 4217 minor units matching rust/crates/pricing/src/currencies.rs.
const ZERO_DECIMAL_FIAT = new Set([
  "BIF", "CLP", "DJF", "GNF", "ISK", "JPY", "KMF", "KRW",
  "PYG", "RWF", "UGX", "VND", "VUV", "XAF", "XOF", "XPF",
]);

const THREE_DECIMAL_FIAT = new Set([
  "BHD", "IQD", "JOD", "KWD", "LYD", "OMR", "TND",
]);

export function fiatDecimals(currency: string): number {
  const code = (currency || "USD").trim().toUpperCase();
  if (ZERO_DECIMAL_FIAT.has(code)) return 0;
  if (THREE_DECIMAL_FIAT.has(code)) return 3;
  return 2;
}

/**
 * Plain decimal formatting using Intl.NumberFormat (`halfExpand` decimal
 * rounding), matching Rust's `cashpilot_pricing::format_fiat_decimal`.
 */
function formatFiatDecimal(value: number, minDecimals: number, maxDecimals: number): string {
  const amount = Number.isFinite(value) ? value : 0;
  const maxD = Math.max(minDecimals, maxDecimals);
  const text = new Intl.NumberFormat("en-US", {
    useGrouping: false,
    minimumFractionDigits: minDecimals,
    maximumFractionDigits: maxD,
  }).format(amount);
  return text === "-0" || /^-0\.0+$/.test(text) ? text.slice(1) : text;
}

/**
 * Plain ungrouped native fiat amount (no currency symbol): keeps at least the
 * currency's ISO-4217 minor units and up to 2 real fractional digits so values
 * like `12.5 JPY` never lose precision. Matches `payouts::Rates::format_amount`.
 */
export function formatNativeAmount(value: number, currency: string): string {
  const minor = fiatDecimals(currency);
  return formatFiatDecimal(value, minor, Math.max(minor, 2));
}

function formatMoney(value: number, currency: string, pool: boolean, native: boolean): string {
  const code = (currency || "USD").toUpperCase().replace(/[^A-Z0-9]/g, "");
  const amount = Number.isFinite(value) ? value : 0;
  const precision = miningBalancePrecision(code);
  if (precision !== undefined) {
    const nativeText = new Intl.NumberFormat(intlLocale(), { maximumFractionDigits: precision }).format(amount);
    return `${nativeText} ${code}`;
  }
  // A pool pays in a coin, never in fiat.
  if (pool) return `${coinAmount(amount)} ${code}`;
  const minor = fiatDecimals(code);
  const maxDecimals = native ? Math.max(minor, 2) : minor;
  try {
    return new Intl.NumberFormat(intlLocale(), {
      style: "currency",
      currency: code,
      minimumFractionDigits: minor,
      maximumFractionDigits: maxDecimals,
    }).format(amount);
  } catch {
    return `${formatFiatDecimal(amount, minor, maxDecimals)} ${code}`;
  }
}

/**
 * Format a converted display amount in a currency using its ISO-4217 minor
 * units (`halfExpand` rounding), degrading gracefully for reward tokens.
 *
 * `code` is sanitised to A-Z0-9 because it is interpolated UNESCAPED into a
 * couple of innerHTML sinks (the topbar and the services-table balance cells);
 * stripping everything else closes those injection points and keeps Intl happy.
 *
 * Intl.NumberFormat throws RangeError on non-ISO codes — reward tokens like
 * MYST or GRASS — so those fall back to a plain "1234.00 CODE" string.
 */
export function formatBalance(value: number, currency: string, pool = false): string {
  return formatMoney(value, currency, pool, false);
}

/**
 * Format a native balance in its own currency without dropping real fractional
 * digits (max(minor units, real digits up to 2)), so `12.5 JPY` stays `¥12.5`.
 */
export function formatNativeBalance(value: number, currency: string, pool = false): string {
  return formatMoney(value, currency, pool, true);
}

/**
 * Turn an RFC3339 stamp into "just now" / "12 minutes ago", in the current
 * language.
 *
 * An unparseable value yields "" so the caller can omit the phrase entirely
 * rather than render "Invalid Date".
 */
export function relativeTime(iso: string, now: number = Date.now()): string {
  const then = Date.parse(iso);
  if (Number.isNaN(then)) return "";
  const seconds = Math.max(0, Math.round((now - then) / 1000));
  if (seconds < 60) return t("time.justNow");
  const ago = new Intl.RelativeTimeFormat(intlLocale(), { numeric: "always" });
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return ago.format(-minutes, "minute");
  const hours = Math.round(minutes / 60);
  if (hours < 24) return ago.format(-hours, "hour");
  return ago.format(-Math.round(hours / 24), "day");
}

const pad2 = (n: number) => String(n).padStart(2, "0");

/** A time's day on this computer's calendar, YYYY-MM-DD. */
export function localDay(d: Date): string {
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
}

/** A time on this computer's clock, HH:MM:SS. */
export function localClock(d: Date): string {
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

/**
 * An RFC 3339 time as this computer's clock shows it, the way the Logs panel
 * shows a line: HH:MM:SS today, YYYY-MM-DD HH:MM:SS on another day. Every
 * screen that prints a time uses it, so a heartbeat and the log line next to
 * it read in the same zone. A value that is not a time ("not connected yet")
 * comes back as it is.
 */
export function localStamp(iso: string, now: Date = new Date()): string {
  const at = /^\d{4}-\d{2}-\d{2}T/.test(iso) ? new Date(iso) : null;
  if (!at || Number.isNaN(at.getTime())) return iso;
  return localDay(at) === localDay(now) ? localClock(at) : `${localDay(at)} ${localClock(at)}`;
}

/**
 * Free text, such as a tunnel's log line quoted in an error, with every RFC 3339
 * time in it shown as localStamp shows it. A line that prints the test's local
 * time beside a quoted "…T04:14:38Z" read as an hour apart when they were not.
 */
export function localStampsIn(text: string, now: Date = new Date()): string {
  // Whole stamps only (no letter or digit right after: "…Zebra" is no time, while
  // "…Z: refused" and "…Z." are), and
  // only real dates: JavaScript would roll February 30 over to March 2.
  return text.replace(/\b(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})(?!\w)/g,
    (iso, y, mo, d, h, mi, sec) => {
      const at = new Date(Date.UTC(+y, +mo - 1, +d, +h, +mi, +sec));
      const real = at.getUTCFullYear() === +y && at.getUTCMonth() === +mo - 1 && at.getUTCDate() === +d
        && at.getUTCHours() === +h && at.getUTCMinutes() === +mi && at.getUTCSeconds() === +sec;
      return real ? localStamp(iso, now) : iso;
    });
}
