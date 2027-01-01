import assert from "node:assert/strict";
import { renderIncomeExport, incomeExportCurrencies } from "../.harness-build/render/income_export.js";
import { setLocale } from "../.harness-build/render/i18n.js";

setLocale("en");

// Currencies always include USD, stay sorted, and deduplicate.
{
  const list = incomeExportCurrencies(["GBP", "EUR", "USD", "EUR"]);
  assert.deepEqual(list, ["USD", "EUR", "GBP"]);
}

// Renders form controls, accounting-basis note, history note, and preset buttons.
{
  const html = renderIncomeExport({
    today: "2026-03-10",
    fiatCurrencies: ["EUR", "USD"],
    displayCurrency: "EUR",
  });
  assert.match(html, /class="income-export"/);
  assert.match(html, /data-income-range="this"/);
  assert.match(html, /data-income-range="last"/);
  assert.match(html, /name="start"/);
  assert.match(html, /name="end"/);
  assert.match(html, /max="2026-03-10"/);
  assert.match(html, /<option value="EUR" selected>EUR<\/option>/);
  assert.match(html, /<option value="USD">USD<\/option>/);
  assert.match(html, />Read the guide to choosing what to count<\/button>/);
  assert.doesNotMatch(html, /Count one or the other/);
  assert.match(html, /The export includes only data recorded for the selected dates\. A past year may be incomplete\./);
  assert.match(html, /data-url="https:\/\/geiserx\.github\.io\/CashPilot\/income-export\/#choose-an-accounting-basis"/);
}

// Falls back to USD when display currency is not in the fiat list.
{
  const html = renderIncomeExport({
    today: "2026-03-10",
    fiatCurrencies: ["EUR"],
    displayCurrency: "BTC",
  });
  assert.match(html, /<option value="USD" selected>USD<\/option>/);
}

// Preserves draft dates, selected currency, pending disabled state, and status across redraws.
{
  const html = renderIncomeExport({
    today: "2026-03-10",
    fiatCurrencies: ["EUR", "GBP"],
    displayCurrency: "EUR",
    start: "2026-01-01",
    end: "2026-03-10",
    currency: "GBP",
    pending: true,
    statusText: "Saved to /tmp/out.csv",
    statusClass: "text-ok",
  });
  assert.match(html, /name="start" value="2026-01-01"/);
  assert.match(html, /name="end" value="2026-03-10"/);
  assert.match(html, /<option value="GBP" selected>GBP<\/option>/);
  assert.match(html, /id="income-export-submit" disabled>/);
  assert.match(html, /class="income-export-status text-ok" id="income-export-status"[^>]*>Saved to \/tmp\/out\.csv<\/div>/);
}

console.log("income_export_check: ok");
