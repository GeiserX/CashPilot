// Keep exact decimal digits, including numbers outside the safe integer range.
import { createHash } from "node:crypto";
import { strict as assert } from "node:assert";

export const digest = value => ({
  sha256: createHash("sha256").update(value).digest("hex"),
  bytes: Buffer.byteLength(value),
});

function decimal(raw, typed) {
  const [mantissa, power = "0"] = raw.toLowerCase().split("e");
  const [whole, fraction = ""] = mantissa.split(".");
  const digits = (whole.replace("-", "") + fraction).replace(/^0+/, "");
  const significant = digits.replace(/0+$/, "");
  const exponent = Number(power) - fraction.length + digits.length - significant.length;
  assert(Number.isSafeInteger(exponent));
  const kind = typed && /[.eE]/.test(raw) ? "float" : "number";
  return [kind, significant ? (raw.startsWith("-") ? "-" : "") + significant : "0",
    significant ? exponent : 0];
}

export function canonical(text, typed = false) {
  let keys = 0;
  // Count every object member before parsing. JSON.parse would otherwise
  // silently discard the first occurrence of a duplicate member.
  for (const token of text.matchAll(/"(?:[^"\\]|\\.)*"\s*:?/gs)) {
    if (token[0].endsWith(":")) keys++;
  }
  const value = JSON.parse(text, (_, part, context) => {
    if (typeof part === "number") return decimal(context.source, typed);
    if (Array.isArray(part)) return ["array", part];
    if (part !== null && typeof part === "object") {
      const names = Object.keys(part).sort();
      keys -= names.length;
      return ["object", names.map(name => [name, part[name]])];
    }
    return part;
  });
  assert.equal(keys, 0, "duplicate JSON member");
  return JSON.stringify(value);
}
