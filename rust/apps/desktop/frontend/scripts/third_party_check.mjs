#!/usr/bin/env node
// Browser-free checks on the "Third-party image" badge, its deploy tick, and the
// Sensors kind the onocoy entry brought.
//
//   1. ONLY docker.official: false MARKS AN IMAGE THIRD-PARTY. Unset means the
//      provider's or CashPilotClub's own, as on the web.
//   2. THE TICK IS ASKED ONLY WHEN THE IMAGE GETS A SECRET OR A PASSWORD. A
//      third-party image with nothing secret to receive gets the badge, no tick.
//   3. AN UNTICKED DEPLOY STOPS BEFORE ANY CALL, HERE OR ON A WORKER, AND SAYS WHY.
//      Ticked, it goes ahead as before.
//   4. THE CARD AND THE CATALOG ROW SHOW THE BADGE, AND THE CARD THE TICK.
//   5. SENSORS IS A KIND OF ITS OWN, WITH A TAB AND A WIZARD CARD ONLY WHEN A
//      SENSOR SERVICE EXISTS.
//
//   node scripts/third_party_check.mjs      # against ./.harness-build

import { catalogFilterTabs, catalogRow, kindLabel, wizardCategoryChoices, wizardCategoryCopy } from "../.harness-build/render/catalog.js";
import { runCheckedDeploy } from "../.harness-build/render/deploy_consent.js";
import { renderImportSaved } from "../.harness-build/render/importer.js";
import { isThirdPartyImage, requiresThirdPartySecretAck, thirdPartyAckGiven, thirdPartyAckSection, thirdPartyBadge } from "../.harness-build/render/third_party.js";
import { renderWizardServiceSetup } from "../.harness-build/render/wizard.js";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const onocoy = {
  name: "onocoy",
  slug: "onocoy",
  category: "sensors",
  description: "GNSS reference station",
  shortDescription: "GNSS reference station sensor",
  platforms: ["linux/amd64"],
  docker: {
    image: "example/rtk:1@sha256:" + "a".repeat(64),
    official: false,
    serialDevices: true,
    env: [
      { key: "SERIAL_DEVICE", label: "GNSS Receiver Serial Device", required: true, secret: false, default: "/dev/ttyACM0" },
      { key: "ONOCOY_USERNAME", label: "Mountpoint username", required: true, secret: false },
      { key: "ONOCOY_PASSWORD", label: "Mountpoint password", required: true, secret: true },
    ],
  },
};
const official = { ...onocoy, slug: "own", name: "Own", category: "bandwidth", docker: { ...onocoy.docker, official: undefined } };
const officialTrue = { ...official, docker: { ...official.docker, official: true } };
// A community image that receives nothing secret: a device code, say.
const noSecret = { ...onocoy, slug: "code-only", docker: { ...onocoy.docker, env: [{ key: "CODE", label: "Device code", required: true }] } };
// A password the entry forgot to mark secret still counts.
const passwordKey = { ...noSecret, slug: "pw", docker: { ...noSecret.docker, env: [{ key: "NODE_PASSWORD", label: "Node password" }] } };

// RULE 1
check("RULE 1: official: false is a third-party image", isThirdPartyImage(onocoy));
check("RULE 1: official unset is not", !isThirdPartyImage(official));
check("RULE 1: official: true is not", !isThirdPartyImage(officialTrue));
check("RULE 1: no image is not, even with official: false", !isThirdPartyImage({ slug: "m", docker: { image: "", official: false, env: [] } }));
check("RULE 1: no entry is not", !isThirdPartyImage(undefined));

// RULE 2
check("RULE 2: a secret to a third-party image needs the tick", requiresThirdPartySecretAck(onocoy));
check("RULE 2: a key named like a password needs it too", requiresThirdPartySecretAck(passwordKey));
check("RULE 2: nothing secret needs no tick", !requiresThirdPartySecretAck(noSecret));
check("RULE 2: an official image never needs it", !requiresThirdPartySecretAck(official));
check("RULE 2: no tick asked means the deploy may go", thirdPartyAckGiven(noSecret, false) && thirdPartyAckGiven(official, false));
check("RULE 2: an asked tick, off, stops it", !thirdPartyAckGiven(onocoy, false));
check("RULE 2: an asked tick, on, lets it go", thirdPartyAckGiven(onocoy, true));

// RULE 3
const DEPLOYED = { kind: "ok", text: "Deployed." };
function calls() {
  const log = [];
  const said = [];
  return {
    log, said,
    adminStep: async () => { log.push("adminStep"); return { needed: false }; },
    askConsent: async () => { log.push("askConsent"); return true; },
    say: (kind, text) => { log.push(`say:${kind}`); said.push({ kind, text }); },
    deploy: async (_approval, worker) => { log.push(worker ? `deploy:${worker.id}` : "deploy"); return DEPLOYED; },
  };
}
const values = { SERIAL_DEVICE: "/dev/ttyACM0", ONOCOY_USERNAME: "station", ONOCOY_PASSWORD: "pw" };
{
  const c = calls();
  const outcome = await runCheckedDeploy([], values, true, "Deploying onocoy...", c, { thirdPartyAck: false });
  check("RULE 3: unticked, nothing is called but the note", c.log.join(",") === "say:failed", c.log.join(","));
  check("RULE 3: the note says to confirm the warning", outcome.kind === "done" && /Confirm the third-party image/.test(c.said[0]?.text || ""), JSON.stringify(c.said));
}
{
  const c = calls();
  const workers = [{ id: 7, name: "box" }];
  await runCheckedDeploy([], values, true, "Deploying onocoy...", c, { thirdPartyAck: false, workerId: 7, workers });
  check("RULE 3: a worker deploy stops the same way", c.log.join(",") === "say:failed", c.log.join(","));
}
{
  const c = calls();
  const outcome = await runCheckedDeploy([], values, true, "Deploying onocoy...", c, { thirdPartyAck: true });
  check("CONTROL: ticked, the deploy runs", outcome.kind === "done" && c.log.join(",") === "adminStep,say:busy,deploy,say:ok", c.log.join(","));
}
{
  const c = calls();
  await runCheckedDeploy([], values, true, "Deploying...", c, {});
  check("CONTROL: a service that asks no tick deploys as before", c.log.join(",") === "adminStep,say:busy,deploy,say:ok", c.log.join(","));
}

// RULE 4
const card = renderWizardServiceSetup(onocoy, {}, "devbox");
check("RULE 4: the setup card shows the badge", card.includes("badge-third-party") && card.includes("Third-party image"), card);
check("RULE 4: the setup card shows the tick, off", /<input type="checkbox" data-third-party-ack="onocoy" \/>/.test(card), card);
check("RULE 4: the tick comes before the Deploy button", card.indexOf("data-third-party-ack") < card.indexOf('data-wizard-action="deploy"'));
const plain = renderWizardServiceSetup(official, {}, "devbox");
check("CONTROL: an official image's card has neither", !plain.includes("badge-third-party") && !plain.includes("data-third-party-ack"));
const codeOnly = renderWizardServiceSetup(noSecret, {}, "devbox");
check("RULE 4: no secret, the badge but no tick", codeOnly.includes("badge-third-party") && !codeOnly.includes("data-third-party-ack"));
check("RULE 4: the catalog row shows the badge", catalogRow(onocoy, undefined, false).includes("badge-third-party"));
check("CONTROL: an official row does not", !catalogRow(official, undefined, false).includes("badge-third-party"));
check("RULE 4: the slug is escaped in the tick", thirdPartyAckSection({ ...onocoy, slug: '"x' }).includes('data-third-party-ack="&quot;x"'));
check("RULE 4: the badge has a title saying who maintains it", /title="Community-maintained/.test(thirdPartyBadge(onocoy)), thirdPartyBadge(onocoy));
const imported = renderImportSaved({ saved: ["onocoy", "own"] }, null, [], {}, {}, {}, [onocoy, official]);
check("RULE 4: import deploy row shows the tick for a third-party secret image", /<input type="checkbox" data-third-party-ack="onocoy" \/>/.test(imported), imported);
check("CONTROL: import deploy row omits the tick for an official image", !imported.includes('data-third-party-ack="own"'), imported);
const importedDone = renderImportSaved({ saved: ["onocoy"] }, null, ["onocoy"], {}, {}, {}, [onocoy]);
check("CONTROL: import deploy row omits the tick once deployed", !importedDone.includes('data-third-party-ack="onocoy"'), importedDone);

// RULE 5
const bw = { ...official };
check("RULE 5: a sensors row's kind reads Sensors", kindLabel("sensors") === "Sensors");
check("RULE 5: a catalog with a sensor has a Sensors tab",
  JSON.stringify(catalogFilterTabs([bw, onocoy])) === JSON.stringify(["all", "bandwidth", "depin", "storage", "compute", "sensors"]),
  JSON.stringify(catalogFilterTabs([bw, onocoy])));
check("CONTROL: none means no empty Sensors tab", !catalogFilterTabs([bw]).includes("sensors"));
check("RULE 5: Sensors comes after Mining and before Custom",
  JSON.stringify(catalogFilterTabs([onocoy, { category: "mining" }, { category: "custom", custom: true }]).slice(-3)) === JSON.stringify(["mining", "sensors", "custom"]),
  JSON.stringify(catalogFilterTabs([onocoy, { category: "mining" }, { category: "custom", custom: true }])));
check("RULE 5: the wizard offers Sensors when a sensor exists",
  JSON.stringify(wizardCategoryChoices([bw, onocoy])) === JSON.stringify(["bandwidth", "sensors"]),
  JSON.stringify(wizardCategoryChoices([bw, onocoy])));
check("RULE 5: the Sensors wizard card says what it means", wizardCategoryCopy("sensors") === "Stream data from your own receiver", wizardCategoryCopy("sensors"));

console.log(`${checks - failures}/${checks} third-party and sensors checks passed`);
if (failures) process.exit(1);
