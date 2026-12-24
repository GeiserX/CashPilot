#!/usr/bin/env node
// Rendered-HTML check for every pure renderer that draws an account link:
//   - wizard.ts:    renderWizardServiceSetup (cashout.dashboardUrl)
//   - details.ts:   dailyRewardBlock (dailyReward.url) and deviceLinkText (deviceLink.url)
//   - attention.ts: attentionItems + renderAttention (supportUrl)
//   - reminders.ts: renderReminders (item.url)
//
// For a provider with a referral link, each account link may render ONLY when
// inUse === true, never when inUse === false or unknown (null / inUseUnknown /
// inUseAllUnknown / no snapshot). A provider without a referral link keeps its
// account links in every state.
//
//   node scripts/account_links_check.mjs      # against ./.harness-build

import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const BUILD = fileURLToPath(new URL("../.harness-build", import.meta.url));
const at = (name) => import(pathToFileURL(join(BUILD, "render", name)).href);

const [wizard, details, attention, reminders] = await Promise.all(
  ["wizard.js", "details.js", "attention.js", "reminders.js"].map(at),
);

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const referralProvider = {
  slug: "fixture-ref",
  name: "Fixture Ref",
  category: "bandwidth",
  status: "active",
  website: "https://fixture-ref.example.com",
  supportUrl: "https://fixture-ref.example.com/support",
  description: "",
  shortDescription: "",
  referral: {
    signupUrl: "https://fixture-ref.example.com/?ref=CODE123",
    code: "CODE123",
    codeEntry: "",
    program: true,
    bonus: { referrer: "", referee: "" },
    account: null,
  },
  docker: { image: "fixture/ref:1.0.0", env: [], ports: [], volumes: [] },
  requirements: { residentialIp: true },
  cashout: {
    method: "redirect",
    dashboardUrl: "https://fixture-ref.example.com/dashboard",
    minAmount: 5,
    currency: "USD",
    notes: "",
  },
  dailyReward: {
    exists: true,
    what: "Daily bonus",
    window: "day",
    claim: "dashboard",
    url: "https://fixture-ref.example.com/reward",
    site: "example.com",
  },
  deviceLink: {
    idEnv: "DEVICE_ID",
    url: "https://fixture-ref.example.com/device/${DEVICE_ID}",
    steps: "Claim this device.",
  },
  manualOnly: false,
};

const plainProvider = {
  ...referralProvider,
  slug: "fixture-plain",
  name: "Fixture Plain",
  website: "https://fixture-plain.example.com",
  supportUrl: "https://fixture-plain.example.com/support",
  referral: { signupUrl: "", code: "", codeEntry: "", program: false, bonus: { referrer: "", referee: "" }, account: null },
  cashout: { ...referralProvider.cashout, dashboardUrl: "https://fixture-plain.example.com/dashboard" },
  dailyReward: { ...referralProvider.dailyReward, url: "https://fixture-plain.example.com/reward" },
  deviceLink: { ...referralProvider.deviceLink, url: "https://fixture-plain.example.com/device/${DEVICE_ID}" },
};

const runtimeOk = { available: true, nativeAvailable: true, message: "" };

function reminderViewFor(svc) {
  return {
    joined: false,
    serverUrl: "",
    unknown: false,
    muted: [],
    items: [{
      slug: svc.slug,
      name: svc.name,
      rule: "cash-out",
      kind: "cash-out",
      action: "withdraw",
      title: "Cash out",
      loss: "Money can be lost.",
      occurrence: "2026-12-01",
      stage: "ready",
      due: "",
      daysLeft: null,
      censored: false,
      how: "",
      url: svc.cashout.dashboardUrl,
      source: "",
      checked: "",
      canDone: true,
      canSnooze: true,
    }],
  };
}

function renderAll(svc, inUse, snapshot) {
  const setupHtml = wizard.renderWizardServiceSetup(
    svc, {}, "desktop", null, null, null, null, null, null, {}, inUse === true, null, null, undefined, null, inUse,
  );
  const rewardHtml = details.dailyRewardBlock(svc, inUse);
  const deviceText = details.deviceLinkText(svc, { DEVICE_ID: "DEV42" }, "", "", inUse);
  const attnItems = attention.attentionItems({
    runtime: runtimeOk,
    services: [svc],
    deployments: [],
    earnings: [],
    producerStates: { [svc.slug]: { slug: svc.slug, state: "account_disabled", reasons: ["disabled"] } },
    inUse: snapshot,
  });
  const attentionHtml = attention.renderAttention(attnItems, 0, 0);
  const remindersHtml = reminders.renderReminders(reminderViewFor(svc), [svc], snapshot);
  return { setupHtml, rewardHtml, deviceText, attentionHtml, remindersHtml };
}

const states = [
  { label: "in use", inUse: true, snapshot: (slug) => ({ inUse: [slug], inUseUnknown: [], inUseAllUnknown: false }), expectRef: true },
  { label: "not in use", inUse: false, snapshot: () => ({ inUse: [], inUseUnknown: [], inUseAllUnknown: false }), expectRef: false },
  { label: "unknown (slug)", inUse: null, snapshot: (slug) => ({ inUse: [], inUseUnknown: [slug], inUseAllUnknown: false }), expectRef: false },
  { label: "unknown (all)", inUse: null, snapshot: () => ({ inUse: [], inUseUnknown: [], inUseAllUnknown: true }), expectRef: false },
  { label: "unknown (no snapshot)", inUse: null, snapshot: () => undefined, expectRef: false },
];

for (const { label, inUse, snapshot, expectRef } of states) {
  const ref = renderAll(referralProvider, inUse, snapshot(referralProvider.slug));
  // The device link must be exactly the fixture's address: parsed, not matched as text.
  const isRefDeviceUrl = (raw) => {
    const url = new URL(raw);
    return url.protocol === "https:" && url.hostname === "fixture-ref.example.com" && url.pathname === "/device/DEV42" && url.search === "" && url.hash === "";
  };
  check(`referral (${label}) wizard dashboardUrl`, ref.setupHtml.includes(`data-url="${referralProvider.cashout.dashboardUrl}"`) === expectRef, ref.setupHtml.slice(0, 200));
  check(`referral (${label}) dailyReward url`, ref.rewardHtml.includes(`data-url="${referralProvider.dailyReward.url}"`) === expectRef, ref.rewardHtml.slice(0, 200));
  check(`referral (${label}) deviceLink url`, (ref.deviceText.match(/https?:\/\/[^\s"'<>]+/g) ?? []).some(isRefDeviceUrl) === expectRef, ref.deviceText);
  check(`referral (${label}) attention supportUrl`, ref.attentionHtml.includes(`data-url="${referralProvider.supportUrl}"`) === expectRef, ref.attentionHtml.slice(0, 200));
  check(`referral (${label}) reminders item url`, ref.remindersHtml.includes(`data-url="${referralProvider.cashout.dashboardUrl}"`) === expectRef, ref.remindersHtml.slice(0, 200));

  // Non-referral provider keeps every account link in every state (deviceLinkText still gates on inUse === true).
  const plain = renderAll(plainProvider, inUse, snapshot(plainProvider.slug));
  check(`plain (${label}) wizard dashboardUrl`, plain.setupHtml.includes(`data-url="${plainProvider.cashout.dashboardUrl}"`), plain.setupHtml.slice(0, 200));
  check(`plain (${label}) dailyReward url`, plain.rewardHtml.includes(`data-url="${plainProvider.dailyReward.url}"`), plain.rewardHtml.slice(0, 200));
  check(`plain (${label}) attention supportUrl`, plain.attentionHtml.includes(`data-url="${plainProvider.supportUrl}"`), plain.attentionHtml.slice(0, 200));
  check(`plain (${label}) reminders item url`, plain.remindersHtml.includes(`data-url="${plainProvider.cashout.dashboardUrl}"`), plain.remindersHtml.slice(0, 200));
}

console.log(`${checks - failures}/${checks} rendered account link checks passed`);
if (failures) process.exit(1);
