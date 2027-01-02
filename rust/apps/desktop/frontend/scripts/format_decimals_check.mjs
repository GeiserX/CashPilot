#!/usr/bin/env node
// ISO-4217 decimal precision checks for Desktop formatBalance.
//
//   node scripts/format_decimals_check.mjs      # against ./.harness-build

import assert from "node:assert/strict";
import { formatBalance } from "../.harness-build/render/format.js";
import { setLocale } from "../.harness-build/render/i18n.js";

setLocale("en");

// 0-decimal currencies (JPY, KRW, VND) never render trailing .00.
for (const code of ["JPY", "KRW", "VND"]) {
  const formatted = formatBalance(1500, code);
  assert.doesNotMatch(formatted, /\.00\b/, `${code} should have 0 decimals, got: ${formatted}`);
  assert.match(formatted, /1,500/, `${code} should render 1,500, got: ${formatted}`);
}

// 3-decimal currencies (KWD, BHD, OMR) keep all 3 decimals.
for (const code of ["KWD", "BHD", "OMR"]) {
  const formatted = formatBalance(1.234, code);
  assert.match(formatted, /1\.234/, `${code} should keep 3 decimals, got: ${formatted}`);
}

// 2-decimal currencies (USD, EUR, GBP) keep 2 decimals.
assert.equal(formatBalance(12.5, "USD"), "$12.50");
assert.match(formatBalance(12.5, "EUR"), /12\.50/);
assert.match(formatBalance(12.5, "GBP"), /12\.50/);

// Non-ISO reward tokens still fall back cleanly to 2 decimals.
assert.equal(formatBalance(12.5, "MYST"), "12.50 MYST");

console.log("format_decimals_check: ok");
