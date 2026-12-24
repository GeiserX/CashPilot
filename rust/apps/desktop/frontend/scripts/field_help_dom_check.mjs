// Run it with: node scripts/run_dom_checks.mjs field_help
//
// A field's guidance is text under its input (render/fields.ts fieldGuidance), so
// it stays on screen while the user types. Draw the real wizard in Chromium at the
// app's default and minimum window sizes, type into the field, and
// measure: the guidance is still shown, keeps its links' words with no address,
// stays inside its card, does not overflow, and overlaps neither the input nor the
// secret hint under it. A catalog link in it never becomes an element.
import assert from "node:assert/strict";
import { checkPages, openPage } from "./app_page.mjs";


function scenario() {
  const description = "Your Repocket API key — sign in to Repocket, open Bandwidth sharing, and copy the API key shown under Use this API key with Docker (this is NOT your account password). The key is on <a href=\"https://app.repocket.com/dashboard/bandwidth\" onclick=\"window.clicked=1\">the dashboard</a>; sign up with <a href=\"https://link.repocket.com/r/b1zMxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\">this link</a> <a href=\"javascript:window.clicked=2\">x</a> <script>window.clicked=3<\/script>"; // <\/ keeps the inline <script> it is drawn into open
  const state = {
    config: { firstRunComplete: true, displayCurrency: "USD" }, deployments: [], notifications: [],
    runtime: { available: true, nativeAvailable: false, message: "" },
    services: [{ slug: "repocket", name: "Repocket", category: "bandwidth", status: "active",
      website: "https://repocket.com", referral: { signupUrl: "https://link.repocket.com/r/b1zMxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", code: "b1zMxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx" }, cashout: { dashboardUrl: "https://app.repocket.com/dashboard/wallet" },
      docker: { image: "repocket/repocket:1.2.0", env: [
        { key: "RP_API_KEY", label: "API Key (UUIDv4, not your password)", required: true, secret: true, description },
      ] } }],
  };
  window.answers = new Proxy({
    GetAppState: () => structuredClone(state),
    GetCredentials: () => ({ values: {}, savedSecrets: {} }),
  }, { get: (app, name) => async (...args) => app[name]?.(...args) ?? null });

  const q = (selector) => document.querySelector(selector);
  // Whether text names host or a subdomain of it as a word, wherever it sits.
  const namesHost = (text, host) => String(text).toLowerCase().split(/[^a-z0-9.-]+/)
    .some((word) => word === host || word.endsWith("." + host));
  async function until(predicate, label, tries = 200) {
    for (let i = 0; i < tries; i++) {
      if (predicate()) return;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    throw Error("Waiting for " + label);
  }
  async function exercise() {
    await until(() => q('[data-view="catalog"]'), "the catalog navigation");
    q('[data-view="catalog"]').click();
    await until(() => q("[data-service]"), "a catalog row");
    q("[data-service]").click();
    await until(() => q('[data-wizard-env="RP_API_KEY"]'), "the API key input");
    const input = q('[data-wizard-env="RP_API_KEY"]');
    input.focus();
    input.value = "0b1c2d3e-4f50-4a6b-8c7d-9e0f1a2b3c4d";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    await new Promise((resolve) => setTimeout(resolve, 300));
    const field = q('[data-wizard-env="RP_API_KEY"]');
    const label = field.closest("label");
    const help = label.querySelector(".field-help");
    const secret = label.querySelector("small.muted");
    const card = field.closest(".wizard-setup-card");
    const box = (el) => el.getBoundingClientRect();
    const [i, h, s, c] = [box(field), box(help), box(secret), box(card)];
    return {
      typed: field.value.length > 0,
      placeholderEmpty: field.placeholder === "",
      shown: getComputedStyle(help).display !== "none" && getComputedStyle(help).visibility !== "hidden" && h.height > 0 && h.width > 0,
      // Field help shows in every state, in use too, so no address of the provider
      // shows in it: each link keeps its words only. The referral signup is the signup
      // strip's job, before use only.
      noAddress: help.textContent.includes("sign up with this link") && help.textContent.includes("on the dashboard;")
        && !namesHost(help.textContent, "repocket.com"),
      namesHostControl: namesHost("https://evil.example/?link.repocket.com", "repocket.com"),
      belowInput: h.top >= i.bottom - 0.5,
      aboveSecretHint: h.bottom <= s.top + 0.5,
      insideCard: h.left >= c.left - 0.5 && h.right <= c.right + 0.5,
      noOverflow: help.scrollWidth <= help.clientWidth + 1,
      pageFits: document.documentElement.scrollWidth <= window.innerWidth,
      noLinkOrScript: card.querySelectorAll("a, script").length === 0 && !window.clicked,
      viewport: [window.innerWidth, window.innerHeight],
      help: { width: Math.round(h.width), height: Math.round(h.height) },
    };
  }
  exercise().then(
    (result) => { q("#result").textContent = JSON.stringify(result); },
    (error) => { q("#result").textContent = JSON.stringify({ error: String(error) }); },
  );
}

// The default and the smallest window (tauri.conf.json).
await checkPages("field help DOM", { "1200,800": null, "900,640": null }, async (size) => {
  const { viewport, help, ...flags } = await openPage(scenario, null, { size });
  assert.deepEqual(flags, {
    typed: true, placeholderEmpty: true, shown: true, noAddress: true, belowInput: true,
    aboveSecretHint: true, insideCard: true, noOverflow: true, pageFits: true, noLinkOrScript: true,
    namesHostControl: true,
  }, `viewport ${viewport?.join("x")}, help ${help?.width}x${help?.height}`);
});
