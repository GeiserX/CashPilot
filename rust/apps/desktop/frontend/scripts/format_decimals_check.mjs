#!/usr/bin/env node
// ISO-4217 decimal precision & halfExpand rounding checks for Desktop formatters.
// Fractional JPY/KRW/VND values (1500.45, 12.5, 13.5) fail on the old
// `maximumFractionDigits: 2` code, which emitted "¥1,500.45" and "KWD 1.23".
//
//   node scripts/format_decimals_check.mjs      # against ./.harness-build

import assert from "node:assert/strict";
import {
  formatBalance,
  formatNativeAmount,
  formatNativeBalance,
} from "../.harness-build/render/format.js";
import { setLocale } from "../.harness-build/render/i18n.js";

setLocale("en");

// Converted display amounts use minor units with halfExpand rounding.
// Fractional inputs fail against the old `maximumFractionDigits: 2` implementation.
for (const code of ["JPY", "KRW", "VND"]) {
  const whole = formatBalance(1500.45, code);
  assert.doesNotMatch(whole, /\.45\b/, `${code} display must use 0 decimals, got: ${whole}`);
  assert.match(whole, /1,500$/, `${code} display 1500.45 -> 1,500, got: ${whole}`);

  const tieEven = formatBalance(12.5, code);
  assert.match(tieEven, /13$/, `${code} display 12.5 -> 13 (halfExpand), got: ${tieEven}`);

  const tieOdd = formatBalance(13.5, code);
  assert.match(tieOdd, /14$/, `${code} display 13.5 -> 14 (halfExpand), got: ${tieOdd}`);
}

// 3-decimal currencies (KWD, BHD, OMR) keep all 3 decimals with halfExpand rounding.
for (const code of ["KWD", "BHD", "OMR"]) {
  assert.match(formatBalance(1.2, code), /1\.200/, `${code} 1.2 -> 1.200`);
  assert.match(formatBalance(1.2345, code), /1\.235/, `${code} 1.2345 -> 1.235 (halfExpand)`);
}

// 2-decimal currencies use halfExpand rounding (matching Rust format_fiat_decimal).
assert.equal(formatBalance(1.005, "USD"), "$1.01");
assert.equal(formatBalance(1.125, "USD"), "$1.13");
assert.equal(formatBalance(2.675, "USD"), "$2.68");
assert.match(formatBalance(1.005, "EUR"), /1\.01/);
assert.match(formatBalance(1.125, "EUR"), /1\.13/);
assert.match(formatBalance(12.5, "GBP"), /12\.50/);

// Native amounts preserve real fractional digits up to 2 (shared canonical vector).
assert.match(formatNativeBalance(1500, "JPY"), /1,500$/);
assert.match(formatNativeBalance(12.5, "JPY"), /12\.5$/);
assert.match(formatNativeBalance(12.25, "JPY"), /12\.25$/);
assert.match(formatNativeBalance(12.345, "JPY"), /12\.35$/);
assert.match(formatNativeBalance(12.001, "JPY"), /12$/);

for (const [value, currency, expected] of [
  [1500, "JPY", "1500"],
  [12.5, "JPY", "12.5"],
  [12.25, "JPY", "12.25"],
  [12.345, "JPY", "12.35"],
  [12.001, "JPY", "12"],
  [-0.001, "JPY", "0"],
  [1.2, "KWD", "1.200"],
  [1.2345, "KWD", "1.235"],
  [1.005, "EUR", "1.01"],
  [1.125, "EUR", "1.13"],
  [2.675, "USD", "2.68"],
]) {
  assert.equal(formatNativeAmount(value, currency), expected, `${value} ${currency}`);
}

// Non-ISO reward tokens still fall back cleanly to 2 decimals with halfExpand rounding.
assert.equal(formatBalance(12.5, "MYST"), "12.50 MYST");
assert.equal(formatBalance(1.125, "MYST"), "1.13 MYST");

console.log("format_decimals_check: ok");
