// Run it with: node scripts/run_dom_checks.mjs proxy_run
//
// The "Run a copy through this proxy" form on the Fleet page drew the
// proxy picker 130 px wide, so three proxies named 203.0.113.20:1080,
// 203.0.113.21:1080 and 203.0.113.22:8080 all read "203.0.113.2(" and nobody
// could tell which one a copy would use. This draws the real form with the
// app's built stylesheet in Chromium, at the width the Fleet card has on a
// desktop window, and checks that the chosen proxy's whole name fits.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";
import { renderProxiesSection } from "../.harness-build/render/proxies.js";


const cap = { enabled: false, capBytes: 0, thresholdPct: 90, resetDay: 0, usedBytes: 0, periodStart: "", cappedAt: "", capReason: "" };
const proxy = (id, host, port) => ({
  id, name: `${host}:${port}`, kind: "socks5", host, port, exitNode: "", loginServer: "", rotating: false,
  secrets: { username: true, password: true, auth_key: false },
  cap, lastExitIp: "", lastCountry: "", lastCheckedAt: "", lastTest: null, copies: [],
});
const html = renderProxiesSection({
  proxies: [proxy(1, "203.0.113.20", 1080), proxy(2, "203.0.113.21", 1080), proxy(3, "203.0.113.22", 8080)],
  candidates: [{ slug: "tau-box", name: "tau-box", refusal: "" }],
  tunnelImage: "drumsergio/cashpilot-tunnel:1.66.0", tunnelImageError: "",
}, null);

// Measures, for each proxy picker option, whether its text fits inside the
// select once the select's padding and arrow are taken off.
function measure(width) {
  document.querySelector("#card").style.width = `${width}px`;
  const select = document.querySelector("[data-proxy-run-proxy]");
  const style = getComputedStyle(select);
  const context = document.createElement("canvas").getContext("2d");
  context.font = `${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
  // Chromium draws the arrow inside the select's padding box on the right.
  const arrow = 20;
  const room = select.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight) - arrow;
  const options = [...select.options].map((option) => ({ text: option.text, width: Math.ceil(context.measureText(option.text).width) }));
  document.querySelector("#result").textContent = JSON.stringify({ room, options });
}

// 860 px is the Fleet card on a 1280 px window once the page padding is taken off.
await checkPages("proxy run DOM", { "every proxy name fits": 860 }, async (_, width) => {
  const result = await openPage(measure, width, { size: "1280,900", html: `<div id="card">${html}</div>` });
  assert.equal(result.options?.length, 3, `expected three proxies in the picker, got ${JSON.stringify(result)}`);
  for (const { text, width } of result.options) assert.ok(width <= result.room, `"${text}" needs ${width} px, the picker shows ${result.room} px`);
});
