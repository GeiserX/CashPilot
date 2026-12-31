#!/usr/bin/env node
// Browser-free checks on the LAN isolation rows of "Needs attention".
//
// New installs fence container earners off the LAN; an upgraded install stays on
// Docker's default bridge until the user switches. These checks hold that the
// dashboard names the exposed services with the switch beside them, says when the
// fence is down and deploys are refused, and says nothing when isolation is off.
//
//   node scripts/isolation_render_check.mjs      # against ./.harness-build

import { attentionItems, renderAttention } from "../.harness-build/render/attention.js";
import { renderFenceStatusLine } from "../.harness-build/render/fence_status.js";
import { renderEnvSetting } from "../.harness-build/render/settings.js";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const runtimeOk = { available: true, nativeAvailable: false, message: "" };
const services = [
  { slug: "honeygain", name: "Honeygain" },
  { slug: "repocket", name: "Repocket" },
];
const base = { runtime: runtimeOk, services, deployments: [], earnings: [] };
const fence = (over) => ({ mode: "legacy", setting: "auto", state: "n/a", backend: "", error: "", outside: [], outsideStopped: [], ...over });
const rows = (isolation) => attentionItems({ ...base, isolation });

const legacy = rows(fence({ outside: ["honeygain"], outsideStopped: ["repocket"] }));
const exposed = legacy.find((i) => i.tag === "Exposed");
check("an upgraded install with earners on the bridge gets an Exposed row", !!exposed, JSON.stringify(legacy));
check("the row names the service by its catalog name", exposed?.what === "Honeygain", exposed?.what);
check("the row says what is reachable", !!exposed?.why.includes("can reach your LAN"), exposed?.why);
check("the row offers the switch", !!exposed?.actions.includes('data-isolation-action="enable"'), exposed?.actions);
check("the row names the stopped services apart", !!exposed?.why.includes("Repocket") && exposed.why.includes("left alone"), exposed?.why);

const many = rows(fence({ outside: ["honeygain", "repocket"] })).find((i) => i.tag === "Exposed");
check("several services are counted in the row title", many?.what === "2 services", many?.what);
check("several services are all named", !!many?.why.includes("Honeygain, Repocket"), many?.why);

check("isolation off says nothing", rows(fence({ mode: "off", outside: ["honeygain"] })).length === 0, JSON.stringify(rows(fence({ mode: "off", outside: ["honeygain"] }))));
check("no status yet says nothing", rows(null).length === 0);
check("a fenced machine with nothing outside says nothing", rows(fence({ mode: "on", state: "applied" })).length === 0);

const down = rows(fence({ mode: "on", state: "failed", error: "nft: Operation not permitted" }));
const downRow = down.find((i) => i.tag === "Fence down");
check("a fence that cannot be applied gets a failure row", downRow?.level === "fail", JSON.stringify(down));
check("the failure row carries the reason", !!downRow?.why.includes("Operation not permitted"), downRow?.why);
check("the failure row says deploys are refused and how to opt out", !!downRow?.why.includes("refused") && downRow.why.includes("off in Settings"), downRow?.why);
check("a fence that failed in off mode is not reported as down", !rows(fence({ mode: "off", state: "failed", error: "x" })).some((i) => i.tag === "Fence down"));

const unknown = rows(fence({ mode: "", setting: "on", state: "failed", error: "Cannot connect to the Docker daemon" }));
const unknownRow = unknown.find((i) => i.tag === "Fence unknown");
check("a fence check that failed before any mode is reported", unknownRow?.level === "fail", JSON.stringify(unknown));
check("it says the check failed, not the apply", !!unknownRow?.why.includes("could not check") && !unknownRow.why.includes("could not be applied"), unknownRow?.why);
check("with isolation off a failed check says nothing", rows(fence({ mode: "", setting: "off", state: "failed", error: "x" })).length === 0);

// Without a running Docker no check can work, so a failed one is no fault of the fence. The
// Docker row says what is missing. The engine's reading decides, never the text of the error.
const noFile = "No such file or directory (os error 2)";
for (const [name, reason, words] of [
  ["Docker is not installed", "not-installed", "Docker is not installed"],
  ["Docker does not run", "not-running", "Docker is not running"],
]) {
  const runtime = { available: false, reason, nativeAvailable: false, message: `${words}.` };
  // The mode is the last one that a check settled: none on a first start, "on" when Docker stopped later.
  for (const mode of ["", "on"]) {
    const isolation = fence({ mode, state: "failed", error: noFile });
    const items = attentionItems({ ...base, runtime, isolation });
    check(`${name}, last mode "${mode}": no fence row, only the row about Docker`, items.length === 1 && items[0].why.startsWith(`${words}.`) && items[0].actions.includes("Set up Docker"), JSON.stringify(items));
    const native = attentionItems({ ...base, runtime: { ...runtime, nativeAvailable: true }, isolation });
    check(`${name}, last mode "${mode}": no fence row where native services can still run`, !native.some((i) => i.tag.startsWith("Fence")), JSON.stringify(native));
    const html = renderFenceStatusLine(isolation, runtime);
    check(`${name}, last mode "${mode}": the line says that no container earner runs, and why`, html.includes(`No container earner runs now: ${words}`) && !html.includes("Needs attention"), html);
  }
}
for (const [name, runtime] of [
  ["Docker answers", runtimeOk],
  ["the state of Docker is not known", { available: false, reason: "unreachable", nativeAvailable: false, message: "" }],
]) {
  for (const [mode, tag] of [["", "Fence unknown"], ["on", "Fence down"]]) {
    const items = attentionItems({ ...base, runtime, isolation: fence({ mode, state: "failed", error: noFile }) });
    check(`CONTROL: ${name}, last mode "${mode}": the ${tag} row stays`, items.some((i) => i.tag === tag && i.level === "fail"), JSON.stringify(items));
  }
}

const hostile = rows(fence({ mode: "on", state: "failed", error: "<img src=x onerror=alert(1)>", outside: ["<script>"] }));
const html = renderAttention(hostile, 0, 0);
check("the error and names are escaped", !html.includes("<img src=x") && !html.includes("<script>"), html.slice(0, 300));

const podmanError = "CashPilot Club cannot fence earners off the LAN on Podman yet: its Docker-compatible API does not keep the network settings the fence relies on.";
const podman = rows(fence({ mode: "unsupported", state: "unsupported", error: podmanError, outside: ["honeygain"] }));
const notFenced = podman.find((i) => i.tag === "Not fenced");
check("a runtime the fence cannot work on gets one row", podman.length === 1 && !!notFenced, JSON.stringify(podman));
check("the row says why and what it means", !!notFenced?.why.includes("Podman") && notFenced.why.includes("can reach your LAN"), notFenced?.why);
check("the row offers no switch that cannot work", notFenced?.actions === "" && !podman.some((i) => i.tag === "Exposed"), JSON.stringify(podman));
check("the reason and the consequence read as two sentences", !notFenced?.why.includes(".."), notFenced?.why);
check("with auto it does not claim deploys are refused", !notFenced?.why.includes("refused"), notFenced?.why);
const podmanOn = rows(fence({ mode: "unsupported", setting: "on", state: "unsupported", error: podmanError })).find((i) => i.tag === "Not fenced");
check("with isolation on it says deploys are refused and how to opt out", !!podmanOn?.why.includes("refused") && podmanOn.why.includes("auto or off"), podmanOn?.why);

// A fence-gated earner (Mysterium) that is down and waiting for the fence is not a
// container to start by hand, and the fence-down advice never sends it to isolation off.
const gatedServices = [...services, { slug: "mysterium", name: "MystNodes" }];
const gatedRows = (isolation, status = "exited") =>
  attentionItems({ ...base, services: gatedServices, deployments: [{ slug: "mysterium", name: "cashpilot-mysterium", status }], isolation });
const waitingOn = gatedRows(fence({ mode: "on", state: "applied", waiting: ["mysterium"] }));
const waitRow = waitingOn.find((i) => i.tag === "Waiting");
check("a waiting fence-gated node gets a waiting row, not a Down row", !!waitRow && !waitingOn.some((i) => i.tag === "Down"), JSON.stringify(waitingOn));
check("the waiting row offers no Start", !!waitRow && !waitRow.actions.includes('data-row-action="start"'), waitRow?.actions);
check("the waiting row says CashPilot Club starts it behind the fence", !!waitRow?.why.includes("CashPilot Club starts it itself"), waitRow?.why);
check("the waiting row says it stays down while CashPilot Club is not running", !!waitRow?.why.includes("While CashPilot Club is not running") && waitRow.why.includes("until CashPilot Club starts"), waitRow?.why);
const waitingOff = gatedRows(fence({ mode: "off", setting: "off", state: "n/a", waiting: ["mysterium"] })).find((i) => i.tag === "Waiting");
check("with isolation off the waiting row says isolation must be on", !!waitingOff?.why.includes("isolation is on"), waitingOff?.why);
const refused = gatedRows(fence({ mode: "on", state: "applied", error: "could not start cashpilot-mysterium behind the LAN fence", waiting: ["mysterium"] })).find((i) => i.tag === "Waiting");
check("with the fence applied and an error the waiting row shows the error, not a promise to start", !!refused?.why.includes("could not start cashpilot-mysterium") && !refused.why.includes("as soon as"), refused?.why);
const userStopped = gatedRows(fence({ mode: "on", state: "applied", waiting: [] }));
check("a node the user stopped stays a Down row with Start", userStopped.some((i) => i.tag === "Down" && i.actions.includes('data-row-action="start"')), JSON.stringify(userStopped));

const gatedDown = gatedRows(fence({ mode: "on", state: "failed", error: "nft: Operation not permitted", waiting: ["mysterium"] })).find((i) => i.tag === "Fence down");
check("the fence-down row keeps the isolation-off advice for other earners", !!gatedDown?.why.includes("other earners") && gatedDown.why.includes("off in Settings"), gatedDown?.why);
check("the fence-down row says a fence-gated node would not start with isolation off", !!gatedDown?.why.includes("MystNodes runs only behind the fence") && gatedDown.why.includes("would not start it"), gatedDown?.why);
const plainDown = rows(fence({ mode: "on", state: "failed", error: "x" })).find((i) => i.tag === "Fence down");
check("with no fence-gated node waiting the fence-down row names none", !!plainDown && !plainDown.why.includes("only behind the fence"), plainDown?.why);

// The fence's state in one line, on the dashboard and beside the setting: the
// setting, whether the fence is in place now, and how many running earners are
// behind it.
const ready = { available: true, reason: "running" };
const line = (over, runtime = ready) => renderFenceStatusLine(fence(over), runtime);
check("no Docker runtime: no line", renderFenceStatusLine(null, ready) === "" && renderFenceStatusLine(undefined, ready) === "");
const on3 = line({ mode: "on", state: "applied", inside: ["bitping", "earnapp", "honeygain"] });
check("in place: says so with the setting", on3.includes("setting: auto") && on3.includes("In place: 3 running earners behind it."), on3);
check("in place: nobody outside, no outside note", !on3.includes("outside it"), on3);
const on1 = line({ mode: "on", state: "applied", inside: ["earnapp"], outside: ["honeygain"] });
check("in place with one outside: counts both", on1.includes("1 running earner behind it") && on1.includes("1 running earner is still outside it"), on1);
const empty = line({ mode: "on", state: "applied", inside: [], outside: [] });
check("in place, nothing running: says nothing is behind it", empty.includes("In place. No earner runs yet"), empty);
const noDocker = line({ mode: "", state: "n/a", setting: "auto" }, { available: false, reason: "not-running" });
check("Docker down: no earner runs, set up on the first deploy", noDocker.includes("No container earner runs now") && noDocker.includes("at the latest on the first deploy"), noDocker);
// The status is the last check's: after Docker stops, it still counts who ran then.
const stopped = { available: false, reason: "not-running" };
for (const [name, over] of [
  ["in place", { mode: "on", state: "applied", inside: ["bitping", "earnapp"] }],
  ["in place, one outside", { mode: "on", state: "applied", outside: ["honeygain"] }],
  ["legacy", { mode: "legacy", outside: ["honeygain"] }],
]) {
  const html = line(over, stopped);
  check(`Docker stopped, last check ${name}: no earner is called running`, html.includes("No container earner runs now: Docker is not running") && !/\d+ running earner/.test(html), html);
}
const offStopped = line({ mode: "off", setting: "off", state: "n/a", outside: ["honeygain"] }, stopped);
check("Docker stopped, isolation off: still says it is off", offStopped.includes("Off:"), offStopped);
const unchecked = line({ mode: "", state: "" });
check("not checked yet: says when it is checked", unchecked.includes("Not checked yet"), unchecked);
const fenceDown = line({ mode: "on", state: "failed", error: "x" });
check("fence down: says deploys are refused", fenceDown.includes("Down:") && fenceDown.includes("refused"), fenceDown);
const off = line({ mode: "off", setting: "off", state: "n/a" });
check("off: says earners can reach the LAN", off.includes("setting: off") && off.includes("Off:") && off.includes("can reach your LAN"), off);
const leg = line({ mode: "legacy", outside: ["honeygain", "repocket"] });
check("legacy: not in place, counts the exposed earners", leg.includes("Not in place: 2 running earners can reach your LAN"), leg);
const legNone = line({ mode: "legacy", outside: [] });
check("legacy with none running: says how to fence the next deploy", legNone.includes("Not in place") && legNone.includes("Set LAN isolation to on"), legNone);
const pod = line({ mode: "unsupported", state: "unsupported" });
check("Podman: not fenced", pod.includes("Not fenced"), pod);
const evil = line({ mode: "on", state: "applied", setting: '<img src=x onerror=1>' });
check("the setting is escaped", !evil.includes("<img"), evil);

// Settings › LAN isolation: the line sits in the row, as inline content of its label.
const row = renderEnvSetting({ key: "isolation", label: "LAN isolation", value: "auto", source: "Config", help: "auto (default), on or off.", readOnly: false, secret: false }, renderFenceStatusLine(fence({ mode: "on", state: "applied", inside: ["earnapp"] }), ready, "small"));
check("Settings row: shows the fence now under the help", row.includes("<small class=\"muted compact-copy\" data-fence-status=\"on\">") && row.includes("1 running earner behind it") && row.indexOf("auto (default)") < row.indexOf("LAN fence now"), row);
check("Settings row: no block element inside the label", !/<label[\s\S]*<p[\s>][\s\S]*<\/label>/.test(row), row);

if (failures) {
  console.error(`\n${failures} of ${checks} isolation checks failed`);
  process.exit(1);
}
console.log(`${checks}/${checks} checks passed`);
console.log("isolation render check passed");
