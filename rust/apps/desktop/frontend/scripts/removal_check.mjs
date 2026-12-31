#!/usr/bin/env node
// Browser-free checks on the questions asked before a service is removed.
//
// THE RULE: removing a service never destroys unrecoverable data as a side effect, and
// the question that CAN destroy it says what is lost, by name.
//
// The old dialog said "this deletes the managed container and its Docker volumes" and
// then deleted them. For Mysterium that volume is the node keystore; for Storj it is an
// identity that takes hours of proof-of-work to regenerate and whose loss forfeits the
// held payout balance. One confirm, no backup, gone.
//
//   node scripts/removal_check.mjs      # against ./.harness-build

import { deletableVolumes, deleteDataConfirmText, planHasCritical, removalChoice, removeConfirmText, removedText, volumesToCheck } from "../.harness-build/render/removal.js";
import { setLocale, t } from "../.harness-build/render/i18n.js";
import { readdirSync, readFileSync } from "node:fs";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

// A plan as the backend sends it. leftWhenKept and leftWhenDeleted are what the
// backend says the removal leaves; by default the service's own volumes stay when the
// data is kept and all go when it is deleted, as for a single-copy service.
function plan(overrides = {}) {
  const sources = (overrides.volumes ?? []).map((volume) => volume.source);
  return {slug: "mysterium", name: "cashpilot-mysterium", volumes: null, binds: null, catalogKnown: true, leftWhenKept: sources, leftWhenDeleted: [], ...overrides};
}

// No text may tell the owner to set the service up again to delete its data: a
// service that left the catalog cannot be set up again, and one whose entry renamed a
// volume would mount the new name and leave the old one behind.
const redeployAdvice = /up again|redeploy|deploy it again|same number of copies/i;

const keystore = {
  target: "/var/lib/mysterium-node",
  source: "mysterium-data",
  volume: true,
  critical: true,
  holds: "Node identity keystore. Destroying it creates a brand-new identity.",
};

const scratch = {target: "/cache", source: "scratch-data", volume: true, critical: false, holds: ""};

const bigDisk = {target: "/app/config", source: "/Volumes/Storj", volume: false, critical: false, holds: ""};

// --- The first question never promises to delete the data --------------------------

const withData = plan({volumes: [keystore]});
const firstQuestion = removeConfirmText("Mysterium", withData, "docker");
check(
  "the remove question says the data stays",
  /stays on this computer/i.test(firstQuestion),
  firstQuestion,
);
check(
  "the remove question does not claim to delete volumes",
  !/delete[^.]*volume/i.test(firstQuestion),
  firstQuestion,
);

// The question says the data stays and that a second question follows, and gives no
// way to delete it later that could be false.
check("the remove question says it asks next", /asked next whether to delete it too/i.test(firstQuestion), firstQuestion);
check("the remove question gives no redeploy advice", !redeployAdvice.test(firstQuestion), firstQuestion);

// --- What is left is the backend's list, never a guess -------------------------------

const tmData = {target: "/var/lib/tm", source: "traffmonetizer-data", volume: true, critical: false, holds: ""};
// Each case is a plan the backend could send. The text after a removal names exactly
// the list for the answer given, and nothing else.
const cases = {
  "single copy": plan({slug: "traffmonetizer", volumes: [tmData]}),
  "two copies": plan({slug: "traffmonetizer", volumes: [tmData], leftWhenKept: ["traffmonetizer-data", "traffmonetizer-data-2"], leftWhenDeleted: []}),
  "left the catalog": plan({slug: "traffmonetizer", volumes: [tmData], catalogKnown: false, leftWhenKept: ["traffmonetizer-data", "traffmonetizer-data-2"], leftWhenDeleted: ["traffmonetizer-data-2"]}),
  "renamed single copy": plan({slug: "traffmonetizer", volumes: [tmData], leftWhenKept: ["traffmonetizer-data"], leftWhenDeleted: []}),
  "with a proxied copy": plan({slug: "urnetwork", volumes: [{...tmData, source: "urnetwork-data"}], leftWhenKept: ["urnetwork-data", "urnetwork-data-p3"], leftWhenDeleted: ["urnetwork-data-p3"]}),
  "set aside": plan({slug: "traffmonetizer", volumes: [tmData], leftWhenKept: ["tm-old-data", "traffmonetizer-data"], leftWhenDeleted: ["tm-old-data"]}),
};
const testEngine = "default (unix:///var/run/docker.sock)";
for (const [label, p] of Object.entries(cases)) {
  for (const deleteData of [false, true]) {
    const left = deleteData ? p.leftWhenDeleted : p.leftWhenKept;
    const banner = removedText(p.slug, p, deleteData, left, "docker", testEngine);
    const answer = deleteData ? "deleting" : "keeping";
    if (left.length > 0) {
      check(`${label}, ${answer}: the banner names what is left and how to delete it`, banner.includes(`still on this computer: ${left.join(" ")}`) && banner.includes(`docker volume rm ${left.join(" ")}`) && banner.includes(`Engine: ${testEngine}`), banner);
      check(`${label}, ${answer}: the banner never says all the data went`, !/saved data removed|was deleted/i.test(banner), banner);
    } else {
      check(`${label}, ${answer}: the banner says the data went`, deleteData ? banner === `${p.slug} removed, and the saved data the question listed was deleted.\n${t("removal.loginStays")}` : !/docker volume/i.test(banner), banner);
    }
    for (const name of ["traffmonetizer-data", "traffmonetizer-data-2", "urnetwork-data", "urnetwork-data-p3", "tm-old-data"]) {
      if (!left.includes(name)) check(`${label}, ${answer}: the banner does not name ${name}, which is gone`, !banner.split(/[\s:]+/).includes(name), banner);
    }
    check(`${label}, ${answer}: the banner gives no redeploy advice`, !redeployAdvice.test(banner), banner);
  }
  const question = removeConfirmText(p.slug, p, "docker");
  check(`${label}: the remove question gives no redeploy advice`, !redeployAdvice.test(question), question);
  // The second question lists what deleting takes: what keeping leaves and deleting does not.
  const data = deleteDataConfirmText(p.slug, p);
  for (const name of p.leftWhenKept) {
    const goes = !p.leftWhenDeleted.includes(name);
    check(`${label}: the delete question ${goes ? "lists" : "does not list"} ${name}`, (data ?? "").split(/\s+/).includes(name) === goes, data);
  }
  check(`${label}: the delete question gives no redeploy advice`, !redeployAdvice.test(data ?? ""), data);
}

// Nothing a delete would take: no second question, and the first does not promise one.
const onlyProxied = plan({slug: "urnetwork", leftWhenKept: ["urnetwork-data-p3"], leftWhenDeleted: ["urnetwork-data-p3"]});
check("nothing a delete takes means no second question", deleteDataConfirmText("URnetwork", onlyProxied) === null);
const onlyProxiedQuestion = removeConfirmText("URnetwork", onlyProxied, "docker");
check("nothing a delete takes means the first question promises no second", !/asked next/i.test(onlyProxiedQuestion) && /stays on this computer/i.test(onlyProxiedQuestion), onlyProxiedQuestion);

// Host folders stay whatever is answered: after deleting the volumes, the banner says so.
const deletedWithFolder = removedText("storj", plan({slug: "storj", volumes: [keystore], binds: [bigDisk]}), true, [], "docker");
check("deleting the data of a service with a folder says the folder was not touched", /saved data the question listed was deleted/i.test(deletedWithFolder) && /folders it used/i.test(deletedWithFolder), deletedWithFolder);

// A routed service has no container of its own, and its removal keeps its volumes
// whatever is answered (docs/proxies.md): no redeploy advice, since that cannot delete
// them, and no promise that something was deleted.
const routed = plan({slug: "urnetwork", routed: true});
const routedQuestion = removeConfirmText("URnetwork", routed, "docker");
const routedBanner = removedText("urnetwork", routed, false, null, "docker");
check("the remove question of a routed service says its volumes stay", /never deletes its volumes/i.test(routedQuestion), routedQuestion);
check("the remove question of a routed service gives no redeploy advice", !redeployAdvice.test(routedQuestion), routedQuestion);
check("a routed service is not told nothing is stored", !/nothing else is stored/i.test(routedQuestion), routedQuestion);
check("a routed service gets no second question", deleteDataConfirmText("URnetwork", routed) === null);
check("the banner of a routed service says its volumes stay", /never deletes its volumes/i.test(routedBanner) && routedBanner.includes("docker volume ls"), routedBanner);
check("the banner of a routed service gives no redeploy advice", !redeployAdvice.test(routedBanner), routedBanner);

// A routed service has no dashboard row, so its removal is Remove on its copy in Fleet
// (RemoveProxiedCopy). That copy's question and message are the same ones.
const removal = await import("../.harness-build/render/removal.js");
const copyPlan = typeof removal.proxiedCopyPlan === "function" ? removal.proxiedCopyPlan("urnetwork", [{slug: "earnapp"}]) : null;
check("a routed service's proxied copy has a removal plan", copyPlan !== null);
// A service that also has its own row is not removed by removing one of its copies:
// "urnetwork removed" would be false there, so that copy keeps its own short question.
check(
  "a proxied copy of a service with its own row gets no removal plan",
  typeof removal.proxiedCopyPlan === "function" && removal.proxiedCopyPlan("urnetwork", [{slug: "urnetwork"}]) === null,
);
if (copyPlan) {
  const copyQuestion = removeConfirmText("URnetwork", copyPlan, "docker");
  const copyBanner = removedText("urnetwork", copyPlan, false, null, "docker");
  check("removing a proxied copy says its volumes stay", /never deletes its volumes/i.test(copyQuestion) && copyQuestion.includes("docker volume ls"), copyQuestion);
  check("removing a proxied copy gives no redeploy advice", !redeployAdvice.test(copyQuestion), copyQuestion);
  check("the message after removing a proxied copy says its volumes stay", /never deletes its volumes/i.test(copyBanner) && copyBanner.includes("docker volume ls"), copyBanner);
  check("removing a proxied copy asks nothing more", deleteDataConfirmText("URnetwork", copyPlan) === null);
}

// A proxied copy of a service with its own row is removed in Fleet with Fleet's own
// question. Its volumes stay whatever is answered, and the question says so.
check("removing a proxied copy in Fleet says its saved data stays", /saved data stays on this computer/i.test(t("main.proxy.removeCopyConfirm")), t("main.proxy.removeCopyConfirm"));

// Host folders only: nothing to delete, and nothing to run.
const bindBanner = removedText("storj", plan({slug: "storj", binds: [bigDisk]}), false, [], "docker");
check("the banner of a bind-only service says its folders were not touched", /folders it used/i.test(bindBanner), bindBanner);
check("the banner of a bind-only service gives no command", !/docker volume/i.test(bindBanner), bindBanner);

// No volume stored: the banner says so and gives no command. It never says nothing
// else was stored: the removal keeps a saved login, and the earnings read for it.
const emptyBanner = removedText("earnfm", plan({slug: "earnfm"}), false, [], "docker");
check("the banner of a service with no volume says none is left", /no data volumes on this computer/i.test(emptyBanner), emptyBanner);
check("the banner of a service with no volume gives no command", !/docker volume/i.test(emptyBanner), emptyBanner);
check("the banner of a service with no volume never says nothing else was stored", !/nothing else/i.test(emptyBanner), emptyBanner);

// Any saved login stays whatever is answered (services.Manager.remove), so
// every removal text says so, in every language, and none says nothing else stays.
// The sentence says "any": it is true whether or not something was saved, so no
// guess about what is saved can make it false.
const loginTexts = () => ({
  "the remove question with no volume": removeConfirmText("Honeygain", plan({slug: "honeygain"}), "docker"),
  "the remove question with a volume": removeConfirmText("Mysterium", plan({volumes: [keystore]}), "docker"),
  "the remove question of a routed service": removeConfirmText("URnetwork", routed, "docker"),
  "the banner with no volume": removedText("honeygain", plan({slug: "honeygain"}), false, [], "docker"),
  "the banner after deleting the data": removedText("mysterium", plan({volumes: [keystore]}), true, [], "docker"),
  "the banner of kept data": removedText("mysterium", plan({volumes: [keystore]}), false, ["mysterium-data"], "docker", testEngine),
  "the banner when the check failed": removedText("mysterium", plan({volumes: [keystore]}), false, null, "docker"),
  "the banner of a routed service": removedText("urnetwork", routed, false, null, "docker"),
  "the banner when no plan was read": removedText("urnetwork", null, false, null, "docker"),
});
// A banner that ends in a command keeps the command alone on its line: the login
// sentence is never glued to it, where a copy would paste it into the shell.
for (const [label, text] of Object.entries(loginTexts())) {
  for (const line of text.split("\n")) {
    if (/volume (rm|ls)/.test(line)) check(`${label}: the command line carries no other sentence`, !line.includes(t("removal.loginStays")) && /volume (rm|ls)( [^ ]+)*$/.test(line.trim()), line);
  }
}
const englishStays = t("removal.loginStays");
const loginLocales = new URL("../src/locales/", import.meta.url);
for (const file of readdirSync(loginLocales).filter((name) => name.endsWith(".json"))) {
  const code = file.replace(/\.json$/, "");
  setLocale(code, JSON.parse(readFileSync(new URL(file, loginLocales), "utf8")));
  const stays = t("removal.loginStays");
  check(`in ${code} the saved-login sentence is translated`, code === "en" || stays !== englishStays, stays);
  for (const [label, text] of Object.entries(loginTexts())) {
    check(`in ${code}, ${label} says the saved login stays`, text.includes(stays), text);
  }
}
setLocale("en");
check("the saved-login sentence names any login and CashPilot Club", /any login/i.test(t("removal.loginStays")) && t("removal.loginStays").includes("CashPilot Club"), t("removal.loginStays"));
// Only the login stays: the removal deletes the deployment's other settings (an image
// override, the number of copies), so the sentence never promises settings stay.
check("the saved-login sentence promises no other settings", !/setting/i.test(t("removal.loginStays")), t("removal.loginStays"));
for (const [label, text] of Object.entries(loginTexts())) {
  check(`${label} of a service with a saved login never says nothing else is stored`, !/nothing else/i.test(text), text);
}

// No plan could be read: the names are unknown, and the banner says so plainly
// instead of printing a command with no volume in it.
const unknownBanner = removedText("mysterium", null, false, null, "docker");
check("the banner without a plan says the volumes could not be read", /could not read which volumes/i.test(unknownBanner) && unknownBanner.includes("docker volume ls"), unknownBanner);
check("the banner without a plan gives no redeploy advice", !redeployAdvice.test(unknownBanner), unknownBanner);
// Something outside the app may have deleted them since, so it says only what the
// app did: it deleted none of them.
check("the banner without a plan says the app deleted none of them", /deleted none of them/i.test(unknownBanner), unknownBanner);
check("the banner without a plan never claims the data is still here", !/is still on this computer|stays on this computer/i.test(unknownBanner), unknownBanner);
// The app does not know which volumes were this service's when it read no plan, nor
// for a copy that ran through a proxy (a routed plan names none). So none of those
// texts tells the user to delete any: what volume ls lists can belong to anything
// else on the computer. Every language, every runtime answer.
const localeDir = new URL("../src/locales/", import.meta.url);
const unnamedTexts = (cli) => ({
  "the banner without a plan": removedText("traffmonetizer", null, false, null, cli),
  "the banner of a routed service": removedText("urnetwork", routed, false, null, cli),
  "the remove question of a routed service": removeConfirmText("URnetwork", routed, cli),
});
const englishUnnamed = unnamedTexts("docker");
for (const file of readdirSync(localeDir).filter((name) => name.endsWith(".json"))) {
  const code = file.replace(/\.json$/, "");
  setLocale(code, JSON.parse(readFileSync(new URL(file, localeDir), "utf8")));
  // A language that silently fell back to English would pass the check below untested.
  if (code !== "en") {
    for (const [label, text] of Object.entries(unnamedTexts("docker"))) check(`${label} is drawn in ${code}`, text !== englishUnnamed[label], text);
  }
  for (const cli of ["docker", "podman", ""]) {
    for (const [label, text] of Object.entries(unnamedTexts(cli))) {
      check(`in ${code} with the runtime "${cli}", ${label} lists the volumes and never says volume rm`, text.includes(" volume ls") && !text.includes("volume rm"), text);
    }
  }
}
setLocale("en");

// A service with nothing stored gets the short version rather than a promise about
// data it does not have.
const bare = removeConfirmText("EarnFM", plan(), "docker");
check("a service with no stored data is not told its data survives", !/stays on this computer/i.test(bare), bare);
check("a service with no volume is told none stays, never that nothing else is stored", /no data volumes on this computer/i.test(bare) && !/nothing else/i.test(bare), bare);

// A host folder is named, so a user who pointed Storj at a 12 TB disk can see it is
// not in scope.
const withBind = removeConfirmText("Storj", plan({volumes: [keystore], binds: [bigDisk]}), "docker");
check("host folders are named in the remove question", withBind.includes("/Volumes/Storj"), withBind);

// A service can have several containers, and all of them go.
for (const question of [bare, firstQuestion]) {
  check("the remove question names every container", question.includes("This stops and deletes every container it has on this computer."), question);
}

// --- The second question is separate, and names what is lost ------------------------

const dataQuestion = deleteDataConfirmText("Mysterium", withData);
check("a service with a named volume gets a second question", dataQuestion !== null);
check("the second question names the volume", dataQuestion.includes("mysterium-data"), dataQuestion);
check("the second question names the container path", dataQuestion.includes("/var/lib/mysterium-node"), dataQuestion);
check(
  "the second question repeats what the catalog says is lost",
  dataQuestion.includes("Node identity keystore"),
  dataQuestion,
);
check("the second question says it cannot be recovered", /cannot be recovered/i.test(dataQuestion), dataQuestion);
check("the second question says Cancel keeps the data", /cancel to keep it/i.test(dataQuestion), dataQuestion);

// A service whose data is merely re-downloadable must not be dressed up as
// irreversible: a warning that cries wolf on a cache is a warning nobody reads on a
// keystore.
const scratchQuestion = deleteDataConfirmText("Some Service", plan({volumes: [scratch]}));
check(
  "a non-critical volume is not called unrecoverable",
  !/cannot be recovered/i.test(scratchQuestion),
  scratchQuestion,
);
check("a non-critical volume still names itself", scratchQuestion.includes("scratch-data"), scratchQuestion);

// Nothing deletable means no second question at all: a dialog whose answer changes
// nothing teaches people to click through dialogs.
check("no named volume means no second question", deleteDataConfirmText("EarnFM", plan()) === null);
check(
  "a bind-only service gets no second question",
  deleteDataConfirmText("Storj", plan({binds: [bigDisk]})) === null,
);

// --- planHasCritical drives the extra yes the backend demands -----------------------

check("a critical volume is reported as critical", planHasCritical(withData));
check("a plain volume is not", !planHasCritical(plan({volumes: [scratch]})));
check("a mixed plan is critical", planHasCritical(plan({volumes: [scratch, keystore]})));
check("an empty plan is not critical", !planHasCritical(plan()));

// --- A null slice from Go must not be read as a missing field -----------------------

check("null volumes read as none", deletableVolumes(plan()).length === 0);
check("null binds do not throw", removeConfirmText("EarnFM", plan({volumes: [scratch]}), "docker").length > 0);

// --- Keeping the data must not be a dead end -----------------------------------------

// A user who keeps the data has no button anywhere in the app to delete it later: the
// plan and the delete both start from the live container, and it is gone. So the text
// after the removal gives the command, with the names, and the remove question never
// offers a redeploy, which cannot always delete it.
const keptBanner = removedText("mysterium", plan({volumes: [keystore, scratch]}), false, ["mysterium-data", "scratch-data"], "docker", testEngine);
check("the banner after keeping the data gives docker volume rm with every volume and names the engine", keptBanner.includes("docker volume rm mysterium-data scratch-data") && keptBanner.includes(`Engine: ${testEngine}`), keptBanner);
const noEngineKept = removedText("mysterium", plan({volumes: [keystore]}), false, ["mysterium-data"], "docker", "");
check("without an identified engine, the kept-data banner names the volumes without an unqualified volume rm command", noEngineKept.includes("mysterium-data") && !noEngineKept.includes("volume rm"), noEngineKept);
check("the remove question gives no redeploy advice", !redeployAdvice.test(removeConfirmText("Mysterium", plan({volumes: [keystore, scratch]}), "docker")));
check("a service with nothing stored is not told about deleting data later", !/docker volume|asked next/i.test(bare), bare);

// --- The two answers, turned into what the backend may do ----------------------------

// THE RULE: the extra yes the runtime demands before destroying unrecoverable data is
// only ever given when the user said yes to the question that named that data.

check(
  "keeping the data gives no permission at all",
  removalChoice(withData, false).deleteData === false && removalChoice(withData, false).allowCritical === false,
);
check(
  "deleting unrecoverable data carries the extra yes",
  removalChoice(withData, true).deleteData === true && removalChoice(withData, true).allowCritical === true,
);
// A plan with nothing irreplaceable in it must NOT hand over the critical permission:
// it is the flag that turns off the runtime's last guard, and a delete that never
// needed it would be carrying an unlocked door around.
check(
  "an ordinary volume does not unlock the critical guard",
  removalChoice(plan({volumes: [scratch]}), true).allowCritical === false,
);
check(
  "a plan with no volumes at all does not unlock it either",
  removalChoice(plan(), true).allowCritical === false,
);

// --- A critical volume only what a deploy set aside mounts ---------------------------

// The backend names every volume the delete takes on any container the removal takes,
// so an identity only the set-aside container mounts is in the plan's volumes, marked
// critical. The second question says it cannot be recovered, never "from scratch",
// and the yes to it carries the extra permission.
const asideIdentity = {target: "/var/lib/tm", source: "0".repeat(60) + "a014", volume: true, critical: true, holds: "This service is no longer in the catalog, so CashPilot Club cannot tell what this volume holds. It may be irreplaceable."};
const asidePlan = plan({slug: "traffmonetizer", volumes: [asideIdentity], leftWhenKept: [asideIdentity.source], leftWhenDeleted: []});
const asideQuestion = deleteDataConfirmText("Traffmonetizer", asidePlan) ?? "";
check("a set-aside critical volume is called unrecoverable", /cannot be recovered/i.test(asideQuestion) && !/from scratch/i.test(asideQuestion), asideQuestion);
check("a set-aside critical volume is named with what it holds", asideQuestion.includes(asideIdentity.source) && asideQuestion.includes("no longer in the catalog"), asideQuestion);
check("deleting a set-aside critical volume carries the extra yes", removalChoice(asidePlan, true).allowCritical === true);

// --- A volume the removal may or may not delete -------------------------------------

// Docker deletes an unnamed volume with its container, unless another container still
// uses it or it was mounted again by name; a named volume that only looks unnamed
// stays. So nothing before the removal calls such a volume deleted: the backend lists
// it as left for both answers, and the second question names it under one honest
// sentence instead of under what would be deleted.
const unsure = "ab".repeat(32);
const unsureVolume = {target: "/cache", source: unsure, volume: true, critical: false, holds: "", uncertain: true};
const unsurePlan = plan({slug: "traffmonetizer", volumes: [tmData, unsureVolume], leftWhenKept: ["traffmonetizer-data", unsure], leftWhenDeleted: [unsure]});
const unsureQuestion = deleteDataConfirmText("Traffmonetizer", unsurePlan) ?? "";
const deletedPart = unsureQuestion.split(t("removal.data.maybe"))[0];
check("the second question lists the named volume as deleted", deletedPart.includes("traffmonetizer-data"), unsureQuestion);
check("the second question never lists an unnamed volume as deleted", !deletedPart.includes(unsure), unsureQuestion);
check("the second question names the unnamed volume under the honest sentence", unsureQuestion.includes(t("removal.data.maybe")) && unsureQuestion.split(t("removal.data.maybe"))[1].includes(unsure), unsureQuestion);
check("the honest sentence says another container may keep it", /unless another container still uses/i.test(t("removal.data.maybe")), t("removal.data.maybe"));
check("the check after the removal asks about every volume the plan knows", JSON.stringify(volumesToCheck(unsurePlan)) === JSON.stringify(["traffmonetizer-data", unsure]), JSON.stringify(volumesToCheck(unsurePlan)));
// Only an unnamed volume: the second question is still asked, and promised.
const onlyUnsure = plan({slug: "traffmonetizer", volumes: [unsureVolume], leftWhenKept: [unsure], leftWhenDeleted: [unsure]});
check("a volume the delete may take still gets the second question", (deleteDataConfirmText("Traffmonetizer", onlyUnsure) ?? "").includes(unsure));
check("a volume the delete may take is not promised to start the service from scratch", !/from scratch/i.test(deleteDataConfirmText("Traffmonetizer", onlyUnsure) ?? ""));
check("a volume the delete may take is promised in the first question", /asked next/i.test(removeConfirmText("Traffmonetizer", onlyUnsure, "docker")));

// --- The banner says only what the check after the removal found ---------------------

const goneBanner = removedText("traffmonetizer", unsurePlan, true, [], "docker");
check("when the check finds nothing left, the banner says the data went", goneBanner === `traffmonetizer removed, and the saved data the question listed was deleted.\n${t("removal.loginStays")}`, goneBanner);
const stayedBanner = removedText("traffmonetizer", unsurePlan, true, [unsure], "docker", testEngine);
check("when the check finds a volume, the banner names it as still here", stayedBanner.includes(`still on this computer: ${unsure}`), stayedBanner);
// A volume the plan expected the delete to take, found still here.
const refusedBanner = removedText("traffmonetizer", plan({slug: "traffmonetizer", volumes: [tmData], leftWhenKept: ["traffmonetizer-data"], leftWhenDeleted: []}), true, ["traffmonetizer-data"], "docker", testEngine);
check("the banner follows the check, not the plan, when they differ", refusedBanner.includes("still on this computer: traffmonetizer-data"), refusedBanner);
// The check could not be read: the banner says so and how to look, and never that
// anything was deleted, even where the plan expected every volume to go.
for (const [label, p] of [["named only", cases["single copy"]], ["with an unnamed volume", unsurePlan]]) {
  for (const deleteData of [false, true]) {
    const unchecked = removedText(p.slug, p, deleteData, null, "docker");
    check(`check failed, ${label}, deleteData=${deleteData}: the banner says it could not check`, /could not check/i.test(unchecked) && unchecked.includes("docker volume ls"), unchecked);
    check(`check failed, ${label}, deleteData=${deleteData}: the banner never says the data went`, !/saved data removed|was deleted|nothing else was stored/i.test(unchecked), unchecked);
  }
}

// --- The commands name the runtime in use -------------------------------------------

const onPodman = {
  "the banner of kept data": removedText("traffmonetizer", cases["single copy"], false, ["traffmonetizer-data"], "podman", "unix:///run/podman/podman.sock"),
  "the banner when the check failed": removedText("traffmonetizer", cases["single copy"], true, null, "podman"),
  "the banner without a plan": removedText("traffmonetizer", null, false, null, "podman"),
  "the banner of a routed service": removedText("urnetwork", routed, false, null, "podman"),
  "the remove question of a routed service": removeConfirmText("URnetwork", routed, "podman"),
};
for (const [label, text] of Object.entries(onPodman)) {
  check(`on Podman, ${label} gives podman commands`, text.includes("podman volume") && !/docker/i.test(text), text);
}
// The runtime did not say which it is (ContainerCLI ""): the commands say docker,
// and one more sentence says Podman takes podman.
const unknownCli = {
  "the banner of kept data": removedText("traffmonetizer", cases["single copy"], false, ["traffmonetizer-data"], "", testEngine),
  "the banner when the check failed": removedText("traffmonetizer", cases["single copy"], true, null, ""),
  "the banner without a plan": removedText("traffmonetizer", null, false, null, ""),
  "the banner of a routed service": removedText("urnetwork", routed, false, null, ""),
  "the remove question of a routed service": removeConfirmText("URnetwork", routed, ""),
};
for (const [label, text] of Object.entries(unknownCli)) {
  check(`with the runtime unknown, ${label} gives docker commands and the Podman hint`, text.includes("docker volume") && text.includes(t("main.service.cliMaybePodman")) && !text.includes("{cli}"), text);
  // The hint never follows a command on its line: a copy of the line would run it.
  for (const line of text.split("\n")) {
    if (/volume (rm|ls)/.test(line)) check(`with the runtime unknown, ${label}: the command line carries no other sentence`, /volume (rm|ls)( [^ ]+)*$/.test(line.trim()) && !line.includes(t("main.service.cliMaybePodman")), line);
  }
}
check("with the runtime known, no text gives the Podman hint", ![...Object.values(onPodman), removedText("traffmonetizer", cases["single copy"], false, ["traffmonetizer-data"], "docker")].some((text) => text.includes(t("main.service.cliMaybePodman"))));
check("the Podman hint names podman and docker", /podman/.test(t("main.service.cliMaybePodman")) && /docker/.test(t("main.service.cliMaybePodman")), t("main.service.cliMaybePodman"));
check("on Podman the kept-data banner gives podman volume rm with the names", onPodman["the banner of kept data"].includes("podman volume rm traffmonetizer-data"), onPodman["the banner of kept data"]);

if (failures > 0) {
  console.error(`\n${failures} of ${checks} removal checks FAILED`);
  process.exit(1);
}
console.log(`removal_check: ${checks} checks passed`);
