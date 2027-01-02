import { escapeHtml } from "./format.js"; // .js so the emitted ESM resolves in Node; Vite maps it back to .ts
import { ht } from "./i18n.js";

const ACCOUNTING_BASIS_URL = "https://geiserx.github.io/CashPilot/income-export/#choose-an-accounting-basis";

export interface IncomeExportOptions {
  today: string;
  fiatCurrencies?: string[] | null;
  displayCurrency?: string;
  start?: string;
  end?: string;
  currency?: string;
  pending?: boolean;
  statusText?: string;
  statusClass?: string;
}

/**
 * Available export currencies: USD first, followed by any supported ISO-4217
 * fiat codes in alphabetical order.
 */
export function incomeExportCurrencies(fiatCurrencies?: string[] | null): string[] {
  const seen = new Set<string>();
  for (const raw of fiatCurrencies || []) {
    const code = raw.trim().toUpperCase();
    if (code !== "USD" && /^[A-Z]{3}$/.test(code)) {
      seen.add(code);
    }
  }
  return ["USD", ...[...seen].sort()];
}

/**
 * Pure renderer for the Dashboard "Income for taxes" CSV export section,
 * mirroring the web CashPilot's Payouts export form.
 */
export function renderIncomeExport(opts: IncomeExportOptions): string {
  const today = opts.today || "";
  const codes = incomeExportCurrencies(opts.fiatCurrencies);
  const preferred = (opts.currency || opts.displayCurrency || "USD").toUpperCase();
  const selected = codes.includes(preferred) ? preferred : "USD";
  const options = codes
    .map((code) => `<option value="${escapeHtml(code)}"${code === selected ? " selected" : ""}>${escapeHtml(code)}</option>`)
    .join("");
  const startVal = opts.start || "";
  const endVal = opts.end || "";
  const statusClass = opts.statusClass ? `income-export-status ${escapeHtml(opts.statusClass)}` : "income-export-status";
  const statusText = opts.statusText ? escapeHtml(opts.statusText) : "";

  return `
    <section class="income-export" aria-labelledby="income-export-title">
      <div class="block-head">
        <h2 class="block-title" id="income-export-title">${ht("incomeExport.title")}</h2>
      </div>
      <p class="income-export-note">
        ${ht("incomeExport.basisNote")}
        <button type="button" class="text-link" data-url="${ACCOUNTING_BASIS_URL}">${ht("incomeExport.basisLink")}</button>.
      </p>
      <p class="income-export-note">${ht("incomeExport.historyNote")}</p>
      <form class="income-export-form" id="income-export-form">
        <label class="income-export-field">
          <span class="form-label">${ht("incomeExport.startDate")}</span>
          <input class="form-input" type="date" name="start" value="${escapeHtml(startVal)}" max="${escapeHtml(today)}" />
        </label>
        <label class="income-export-field">
          <span class="form-label">${ht("incomeExport.endDate")}</span>
          <input class="form-input" type="date" name="end" value="${escapeHtml(endVal)}" max="${escapeHtml(today)}" />
        </label>
        <label class="income-export-field">
          <span class="form-label">${ht("incomeExport.currency")}</span>
          <select class="form-input" name="currency" id="income-currency">${options}</select>
        </label>
        <button type="button" class="btn btn-ghost btn-sm" data-income-range="this">${ht("incomeExport.thisYear")}</button>
        <button type="button" class="btn btn-ghost btn-sm" data-income-range="last">${ht("incomeExport.lastYear")}</button>
        <button type="submit" class="btn btn-primary btn-sm" id="income-export-submit"${opts.pending ? " disabled" : ""}>${ht("incomeExport.download")}</button>
      </form>
      <div class="${statusClass}" id="income-export-status" aria-live="polite">${statusText}</div>
    </section>
  `;
}
