#!/usr/bin/env node
// Browser-free checks on the Secure VM section of the Security page.
//
// The rules these hold:
//   1. Only "connected" with the fence "held" reads as green. Any other state
//      is shown, with the guard's reason.
//   2. An unknown reading is "unknown", never "no"; an unknown drop count is an
//      em dash, never 0.
//   3. A locked earner cannot be put in the VM, and the page says why.
//   4. Undo shows what it removed, what it kept on purpose and what is left;
//      "nothing is left" appears only when the check found nothing.
//   5. Windows: the user brings Windows; earners go in by hand.
//   6. Linux: no screen and no Sign in; administrator commands show with Copy;
//      only the guard's own words (its reason, each cut's reason) and proof
//      lines show as written and marked as its words; Desktop's own reasons
//      do not.
//
//   node scripts/securevm_render_check.mjs      # against ./.harness-build

import { renderSecureVM, renderSecureVMRemoval, secureVMGreen, unreadSecureVM } from "../.harness-build/render/securevm.js";
import { t } from "../.harness-build/render/i18n.js";

let failures = 0;
let checks = 0;
function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const now = Date.parse("2026-11-27T12:00:00Z");
const base = (over = {}) => ({
  platform: "macos", available: true, unavailable: "", installed: true, updateNeeded: false, unfinished: false,
  network: "connected", fence: "held", reason: "", changes: null,
  provedAt: "2026-11-27T11:00:00Z", proving: false, blocked: 12, blockedSince: "2026-11-27T11:30:00Z",
  busy: "", step: "", fraction: -1, lastError: "", startError: "", guestLimit: false,
  freeDisk: 200 * 1024 ** 3, lowDisk: false,
  cost: { memoryGb: 6, cores: 4, diskGb: 80, downloadGb: 19.8 },
  proof: null, apps: [], ...over,
});
const app = (over = {}) => ({
  slug: "grass", name: "Grass", placement: "", canVm: true, locked: "",
  installed: "unknown", running: "unknown", signedIn: "unknown", detail: "", note: "", layers: null, ...over,
});

// 1. Green and not green
check("RULE 1: connected + held is green", secureVMGreen(base()));
for (const [network, fence] of [["disconnected", "cut"], ["connected", "reprove-needed"], ["off", "held"], ["disconnected", "unproven"]]) {
  check(`RULE 1: ${network} + ${fence} is not green`, !secureVMGreen(base({ network, fence })));
}
const green = renderSecureVM(base(), { now });
check("RULE 1: the green state names itself", green.includes('data-securevm-state="connected/held"') && green.includes(t("securevm.network.connected")) && green.includes("Online"), green);
check("RULE 1: the green state has no warning tone", !/class="text-warn" data-securevm-state/.test(green));
const cut = renderSecureVM(base({ network: "disconnected", fence: "cut", reason: "the fence changed, so the Secure VM is cut off the network: rules" }), { now });
check("RULE 1: a cut fence warns", /class="text-warn" data-securevm-state="disconnected\/cut"/.test(cut), cut);
check("RULE 1: a cut fence shows the guard's reason", cut.includes("cut off the network: rules"));
const silent = renderSecureVM(base({ fence: "unknown", reason: "The guard has not checked the fence for 5m0s." }), { now });
check("RULE 1: a silent guard is not green", !secureVMGreen(base({ fence: "unknown" })) && /class="text-warn" data-securevm-state="connected\/unknown"/.test(silent), silent);
check("RULE 1: a silent guard says so", silent.includes(t("securevm.fence.unknown")) && silent.includes("has not checked the fence"), silent);

// 2. Unknowns
const noCount = renderSecureVM(base({ blocked: null }), { now });
check("RULE 2: an unknown drop count is an em dash", noCount.includes("Blocked packets: —") && !/blocked 0 packets/.test(noCount), noCount);
check("RULE 2: a real zero is shown as zero", renderSecureVM(base({ blocked: 0 }), { now }).includes("blocked 0 packets"));
check("one dropped packet reads as one packet", renderSecureVM(base({ blocked: 1 }), { now }).includes("blocked 1 packet since"));
const hostile = renderSecureVM(base({ lastError: '<img src=x onerror=alert(1)>' }), { now });
check("an error from the guest is escaped", hostile.includes("&lt;img") && !hostile.includes("<img"), hostile);
const unknownApp = renderSecureVM(base({ apps: [app({ placement: "vm", installed: "yes", running: "unknown", signedIn: "unknown", layers: ["secure-vm", "vm-fence"] })] }), { now });
check("RULE 2: an unknown sign-in reads unknown, not no", unknownApp.includes("Signed in: unknown") && !unknownApp.includes("Signed in: no"), unknownApp);

// 3. Locks
const locked = renderSecureVM(base({ apps: [app({ slug: "honeygain", name: "Honeygain", canVm: false, locked: "Its terms forbid or warn against VMs, so it runs only on this computer.", placement: "host" })] }), { now });
check("RULE 3: a locked earner's VM choice is disabled", /data-securevm-place="vm" data-slug="honeygain" disabled/.test(locked), locked);
check("RULE 3: a locked earner says why", locked.includes("data-securevm-locked") && locked.includes("Its terms forbid"));
check("RULE 3: a locked earner can still be on this computer", /data-securevm-place="host" data-slug="honeygain"(?! disabled)/.test(locked));
// An earner its terms now lock (UpRock) may still be in a VM from an earlier version.
const lockedInVM = renderSecureVM(base({ apps: [app({ slug: "uprock", name: "UpRock", canVm: false, locked: "Its terms forbid or warn against VMs, so it runs only on this computer.", placement: "vm", installed: "yes", running: "yes", signedIn: "yes", layers: ["secure-vm", "vm-fence"] })] }), { now });
check("RULE 3: a locked earner still in the VM shows there", /data-securevm-app="uprock" data-placement="vm"/.test(lockedInVM) && lockedInVM.includes("data-securevm-locked"), lockedInVM);
check("RULE 3: a locked earner still in the VM can be taken out", /data-securevm-place="host" data-slug="uprock"(?! disabled)/.test(lockedInVM) && /data-securevm-place="vm" data-slug="uprock" disabled/.test(lockedInVM), lockedInVM);
const absentApps = renderSecureVM(base({ installed: false, network: "absent", fence: "unproven", apps: [app()] }), { now });
check("RULE 3: without a VM the VM choice is disabled", /data-securevm-place="vm" data-slug="grass" disabled title="Install the Secure VM first."/.test(absentApps), absentApps);

// Earner in the VM
const inVM = renderSecureVM(base({ apps: [app({ placement: "vm", installed: "yes", running: "yes", signedIn: "no", layers: ["secure-vm", "vm-fence"], detail: "It is not signed in. Press Sign in to open it in the Secure VM." })] }), { now });
check("a signed-out earner offers Sign in", inVM.includes('data-securevm-signin="grass"'), inVM);
check("an earner in the VM lists its layers", inVM.includes("Protection: Secure VM, VM network fence"));
check("an earner in the VM shows its placement", inVM.includes('data-placement="vm"') && /data-securevm-place="vm"[^>]*aria-pressed="true"/.test(inVM));
const signedIn = renderSecureVM(base({ apps: [app({ placement: "vm", installed: "yes", running: "yes", signedIn: "yes", layers: ["secure-vm", "vm-fence"] })] }), { now });
check("a signed-in earner offers no Sign in", !signedIn.includes("data-securevm-signin"));
const onHost = renderSecureVM(base({ apps: [app({ placement: "host" })] }), { now });
check("an earner on this computer shows no VM status", !onHost.includes("Signed in:") && onHost.includes("Protection: none beyond this computer"));

// Install, unavailable, errors, busy
const absent = renderSecureVM(base({ installed: false, network: "absent", fence: "unproven" }), { now });
check("no VM: Install is offered", absent.includes('data-securevm-action="install"') && !absent.includes('data-securevm-action="verify"'), absent);
check("no VM: the cost is shown before Install", absent.includes("6 GB of memory") && absent.includes("4 processor cores") && absent.includes("80 GB") && absent.includes("20 GB download"), absent);
check("no VM: the licence line shows before Install", absent.includes("data-securevm-licence") && absent.includes("personal, non-commercial use"), absent);
const unavailable = renderSecureVM(base({ available: false, installed: false, unavailable: "The Secure VM needs macOS 26 or newer." }), { now });
check("unavailable: the reason is shown and nothing is offered", unavailable.includes("macOS 26 or newer") && !unavailable.includes("data-securevm-action"), unavailable);
const limit = renderSecureVM(base({ network: "off", fence: "held", guestLimit: true, startError: "macOS lets a Mac run at most 2 macOS virtual machines at once. Stop one in the app that runs it, then press Start." }), { now });
check("the two-guest limit is said plainly", limit.includes("data-securevm-start-error") && limit.includes("at most 2 macOS virtual machines"), limit);
check("a stopped VM offers Start, not Stop", limit.includes('data-securevm-action="start"') && !limit.includes('data-securevm-action="stop"'));
const low = renderSecureVM(base({ lowDisk: true, freeDisk: 6 * 1024 ** 3 }), { now });
check("low disk is said with the free space", low.includes("data-securevm-low-disk") && low.includes("6 GB free"), low);
const busy = renderSecureVM(base({ installed: false, network: "absent", busy: "install", step: "Downloading macOS for the VM", fraction: 0.42 }), { now });
check("busy: the step and its percentage show", busy.includes("Downloading macOS for the VM 42%"), busy);
check("busy: Install is disabled while it runs", /data-securevm-action="install" disabled/.test(busy));
const failed = renderSecureVM(base({ lastError: "the administrator prompt was cancelled, so nothing changed on this Mac" }), { now });
check("a failed action says why", failed.includes("data-securevm-last-error") && failed.includes("prompt was cancelled"));

const upd = renderSecureVM(base({ updateNeeded: true }), { now });
check("an update of the app offers to update the VM", upd.includes("data-securevm-update") && upd.includes('data-securevm-action="install"'), upd);
const unf = renderSecureVM(base({ unfinished: true }), { now });
check("an unfinished setup offers to finish it", unf.includes("data-securevm-unfinished") && unf.includes('data-securevm-action="install"'), unf);
check("a finished setup offers no finish", !green.includes("data-securevm-unfinished"));
check("no update needed offers no update", !green.includes("data-securevm-update") && !green.includes('data-securevm-action="install"'));

// A first install that failed half way: its leftovers can be removed.
const left = renderSecureVM(base({ installed: false, network: "absent", fence: "unproven", leftovers: true }), { now });
check("leftovers of a failed first install offer removal", left.includes('data-securevm-action="install"') && left.includes('data-securevm-action="undo-ask"'), left);
check("a clean Mac offers no removal", !absent.includes('data-securevm-action="undo-ask"'), absent);
const leftAsk = renderSecureVM(base({ installed: false, network: "absent", fence: "unproven", leftovers: true }), { now, askUndo: true });
check("removing leftovers asks first", leftAsk.includes("data-securevm-undo-ask"), leftAsk);

// A failed refresh: the last reading must not stay on screen as held.
const stale = unreadSecureVM(base({ apps: [app({ placement: "vm", installed: "yes", running: "yes", signedIn: "yes", layers: ["secure-vm", "vm-fence"] })] }));
const unread = renderSecureVM(stale, { now });
check("a failed refresh drops the held reading", !secureVMGreen(stale) && unread.includes('data-securevm-state="unread"') && !unread.includes(t("securevm.fence.held")) && !unread.includes(t("securevm.network.connected")), unread);
check("a failed refresh shows the apps as unknown", !unread.includes(t("securevm.appState", { installed: t("securevm.tri.yes"), running: t("securevm.tri.yes"), signedIn: t("securevm.tri.yes") })), unread);

// Proof
const proof = { at: "2026-11-27T11:00:00Z", green: false, why: "a host address answered", steps: [
  { id: "red-both-layers-open", kind: "red", outcome: "went-red", detail: "" },
  { id: "green-production", kind: "green", outcome: "leak", detail: "" },
] };
const red = renderSecureVM(base({ network: "disconnected", fence: "cut", proof }), { now });
check("a red proof says the VM stays cut off", red.includes('data-securevm-proof="red"') && red.includes("stays cut off"), red);
check("a leak is shown as LEAKED", /data-proof-outcome="leak"[\s\S]*LEAKED/.test(red));
check("proof steps have plain names", red.includes("A hole opened on purpose") && red.includes("The whole fence"), red);
check("a red step that went red reads as expected", /data-proof-outcome="went-red"[\s\S]*reached, as it should/.test(red));
const winWords = renderSecureVM(base({ proof: { at: "2026-11-27T11:00:00Z", green: true, why: "", steps: [
  { id: "red-tunnel", kind: "red", outcome: "n/a", detail: "" },
  { id: "function", kind: "function", outcome: "held", detail: "" },
] } }), { now });
check("a step that does not apply says so in words", /data-proof-outcome="n\/a"[\s\S]*does not apply on this computer/.test(winWords) && !winWords.includes(">n/a<"), winWords);
check("the earner's path step has a plain kind", /\(the earner(&#039;|')s path\)/.test(winWords) && !winWords.includes("(function)"), winWords);

// 4. Undo
const ask = renderSecureVM(base(), { now, askUndo: true });
check("Undo asks first and says what goes", ask.includes("data-securevm-undo-ask") && ask.includes("administrator password") && ask.includes('data-securevm-action="undo"'), ask);
const clean = renderSecureVMRemoval({ removed: ["the VM CashPilot-VM"], kept: ["/Library/Preferences/x.plist: it was there before"], left: [] });
check("RULE 4: kept items are shown", clean.includes("data-securevm-kept") && clean.includes("it was there before"), clean);
check("RULE 4: nothing left says so", clean.includes("data-securevm-clean"));
const dirty = renderSecureVMRemoval({ removed: [], kept: null, left: ["pf rules in com.apple/cashpilot-vm"] });
check("RULE 4: a leftover is listed and nothing-left is not claimed", dirty.includes("data-securevm-left") && dirty.includes("pf rules") && !dirty.includes("data-securevm-clean"), dirty);

// Escaping
const evil = renderSecureVM(base({ reason: "<img src=x>", network: "disconnected", fence: "cut" }), { now });
check("the reason is escaped", !evil.includes("<img") && evil.includes("&lt;img"));

// 5. Windows: the user brings Windows, earners go in by hand, the guard starts the VM.
const win = (over = {}) => base({ platform: "windows", installed: false, network: "absent", fence: "unproven", needsMedia: true, ...over });
const noMedia = renderSecureVM(win(), { now, media: { iso: "", edition: "pro", key: "" } });
check("RULE 5: a first Windows install asks for the ISO, edition and key", noMedia.includes("data-securevm-media") && noMedia.includes('data-securevm-action="pick-iso"') && noMedia.includes("data-securevm-key") && noMedia.includes("data-securevm-edition"), noMedia);
check("RULE 5: Install waits for the ISO and the key", /data-securevm-action="install" disabled/.test(noMedia), noMedia);
check("RULE 5: the Windows licence and payback replace the macOS ones", noMedia.includes(t("securevm.win.licence").slice(0, 40)) && noMedia.includes("data-securevm-payback") && !noMedia.includes(t("securevm.licence").slice(0, 30)), noMedia);
check("RULE 5: Microsoft's download page opens from a link", noMedia.includes('data-url="https://www.microsoft.com/software-download/windows11"'));
const withMedia = renderSecureVM(win(), { now, media: { iso: "C:\\Users\\me\\Win11.iso", edition: "home", key: '"><img src=x>' } });
check("RULE 5: with an ISO and a key, Install is enabled", !/data-securevm-action="install" disabled/.test(withMedia), withMedia);
check("RULE 5: the chosen ISO and edition are shown", withMedia.includes("Win11.iso") && /value="home" selected/.test(withMedia), withMedia);
check("RULE 5: the typed key is escaped", !withMedia.includes("<img") && withMedia.includes("&lt;img"), withMedia);
const repair = renderSecureVM(win({ needsMedia: false, leftovers: true }), { now });
check("RULE 5: an install that stopped half way needs no media again", !repair.includes("data-securevm-media") && !/data-securevm-action="install" disabled/.test(repair), repair);
for (const network of ["off", "absent"]) {
  const status = win({ installed: true, needsMedia: false, network, fence: "unknown" });
  const stalled = renderSecureVM(status, { now });
  check(`Windows guard ${network}: Verify can repair the installed VM`,
    stalled.includes('data-securevm-action="verify"') && !stalled.includes('data-securevm-action="verify" disabled'), stalled);
  check(`Windows guard ${network}: Verify waits for a busy action`,
    renderSecureVM({ ...status, busy: "install" }, { now }).includes('data-securevm-action="verify" disabled'));
}
const retryStatus = win({ needsMedia: false, mediaEditable: true });
const retry = renderSecureVM(retryStatus, { now, media: { iso: "C:\\retry.iso", edition: "pro", key: "fixture-key" } });
check("cancelled Windows install keeps the media controls editable",
  retry.includes("data-securevm-media") && retry.includes('data-securevm-key value="fixture-key"'), retry);
check("cancelled Windows install waits for a replacement key after clearing the draft",
  renderSecureVM(retryStatus, { now, media: { iso: "C:\\retry.iso", edition: "pro", key: "" } })
    .includes('data-securevm-action="install" disabled'));
const winUp = renderSecureVM(win({ installed: true, needsMedia: false, network: "connected", fence: "held", apps: [app()] }), { now });
check("RULE 5: Windows has no Start or Stop: the guard starts the VM", !winUp.includes('data-securevm-action="start"') && !winUp.includes('data-securevm-action="stop"') && winUp.includes('data-securevm-action="verify"'), winUp);
check("RULE 5: Windows earners go in by hand, with no placement buttons", winUp.includes(t("go.winvm.engine.byHand").slice(0, 30)) && !winUp.includes("data-securevm-place"), winUp);
check("RULE 5: the Windows undo question names the Windows prompt", renderSecureVM(win({ installed: true, needsMedia: false }), { now, askUndo: true }).includes(t("securevm.win.undoAsk").slice(-30)));
check("RULE 5: macOS still has Start or Stop", renderSecureVM(base(), { now }).includes('data-securevm-action="stop"'));

// 6. Linux: no screen, a command to copy instead of a prompt, the guard's own words.
const linux = (over = {}) => base({ platform: "linux", noScreen: true, adminCommand: "", blocked: null, blockedSince: "", ...over });
const linuxCmd = "sudo /usr/local/sbin/cashpilot-vm-desktop start";
const lxInstall = renderSecureVM(linux({ installed: false, network: "absent", fence: "unproven",
  adminCommand: "sudo sh -c 'echo fixture' sh '/home/user/.cache/cashpilot/cashpilot-vm-x' 'x' '1000' 'y'" }), { now });
check("RULE 6: the Linux install block shows the command with Copy",
  lxInstall.includes("data-securevm-admin-command") && lxInstall.includes(t("securevm.linux.commandHead")) &&
  lxInstall.includes(`data-copy-text="sudo sh -c &#039;echo fixture&#039;`) && lxInstall.includes(`>${t("copy.copy")}</button>`), lxInstall);
check("RULE 6: the copied command is escaped, never raw HTML", !lxInstall.includes("'echo fixture'"), lxInstall);
check("RULE 6: the Linux install text replaces the macOS one",
  lxInstall.includes(t("securevm.linux.installOnce").slice(0, 40)) && lxInstall.includes(t("securevm.linux.licence").slice(0, 30)) &&
  !lxInstall.includes(t("securevm.licence").slice(0, 30)) && !lxInstall.includes(t("securevm.installOnce").slice(0, 30)) && !lxInstall.includes("macOS"), lxInstall);
check("RULE 6: the Linux intro does not claim a proof before online", lxInstall.includes(t("securevm.linux.intro").slice(0, 40)) && !lxInstall.includes(t("securevm.intro")), lxInstall);
check("RULE 6: with no command yet, Install is offered and no copy block shows",
  !renderSecureVM(linux({ installed: false, network: "absent", fence: "unproven" }), { now }).includes("data-securevm-admin-command") &&
  renderSecureVM(linux({ installed: false, network: "absent", fence: "unproven" }), { now }).includes('data-securevm-action="install"'));
const lxEarner = app({ placement: "vm", installed: "yes", running: "yes", signedIn: "no", layers: ["secure-vm", "vm-fence"] });
const lxUp = renderSecureVM(linux({ apps: [lxEarner] }), { now });
check("RULE 6: Linux has no screen button", !lxUp.includes('data-securevm-action="screen"'), lxUp);
check("RULE 6: Linux has no Sign in and no signed-in state", !lxUp.includes("data-securevm-signin") && !lxUp.includes("Signed in:") && lxUp.includes("Installed: yes · Running: yes"), lxUp);
check("RULE 6: Linux keeps Stop while online", lxUp.includes('data-securevm-action="stop"') && !lxUp.includes('data-securevm-action="start"'), lxUp);
check("RULE 6: Linux shows no packet count", !lxUp.includes("data-securevm-blocked") && !lxUp.includes("Blocked packets"), lxUp);
const lxOff = renderSecureVM(linux({ network: "off", fence: "cut", reason: "the VM is stopped" }), { now });
check("RULE 6: a stopped Linux VM offers Start, and Verify waits", lxOff.includes('data-securevm-action="start"') && lxOff.includes('data-securevm-action="verify" disabled'), lxOff);
const lxUnknown = renderSecureVM(linux({ network: "unknown", fence: "unknown", reason: "the guard's status is 200 s old" }), { now });
check("RULE 6: an unknown network reads unknown, warns and is not green",
  !secureVMGreen(linux({ network: "unknown", fence: "unknown" })) && lxUnknown.includes(t("securevm.network.unknown")) &&
  /class="text-warn" data-securevm-state="unknown\/unknown"/.test(lxUnknown) && !lxUnknown.includes(t("securevm.network.off")), lxUnknown);
check("RULE 6: with the network unknown both Start and Stop are offered", lxUnknown.includes('data-securevm-action="start"') && lxUnknown.includes('data-securevm-action="stop"'), lxUnknown);
// A cut as Map sends it: Desktop's own reason, and the guard's words apart.
const lxCutReason = "The guard cut the guest off the network.";
const lxCut = renderSecureVM(linux({ network: "disconnected", fence: "cut", reason: lxCutReason, guardWords: "drift; <b>the fence</b> was written back",
  checked: "Checked 12 s ago.", cuts: [{ at: "2026-11-27T14:02:00Z", reason: "drift; the fence was written back and checked exactly" }] }), { now });
check("RULE 6: the guard's words are shown as written and marked as its words",
  /data-securevm-guard-words>[^<]*<q lang="en">drift; &lt;b&gt;the fence&lt;\/b&gt; was written back<\/q>/.test(lxCut) && lxCut.includes(t("securevm.linux.reasonHead")) && !lxCut.includes("Drift;"), lxCut);
check("RULE 6: Desktop's own reason is a plain sentence, not the guard's words",
  lxCut.includes(`<p class="muted compact-copy">${lxCutReason}</p>`) && !lxCut.includes(`<q lang="en">${lxCutReason}`), lxCut);
check("RULE 6: each cut marks only its reason as the guard's words",
  lxCut.includes("data-securevm-changes") && /<li class="muted compact-copy">Cut at [^<]*: <q lang="en">drift; the fence was written back and checked exactly<\/q><\/li>/.test(lxCut) && !lxCut.includes('<ul lang="en">'), lxCut);
check("RULE 6: the checked line is its own line, outside the cuts list",
  lxCut.includes('<p class="muted compact-copy" data-securevm-checked>Checked 12 s ago.</p>') && !/<li[^>]*>Checked/.test(lxCut), lxCut);
for (const [name, over] of [["a stopped VM", { network: "off", fence: "cut", reason: "The VM is stopped." }],
  ["a stale status", { network: "unknown", fence: "unknown", reason: "The guard has not checked the fence for 3m20s. Restart the computer if this stays." }],
  ["an update", { updateNeeded: true, network: "unknown", fence: "unknown", reason: "This app has a newer Secure VM. Undo, then Install. Your earners' settings stay." }]]) {
  const html = renderSecureVM(linux(over), { now });
  check(`RULE 6: ${name} has no guard words`, !html.includes("data-securevm-guard-words") && !html.includes(t("securevm.linux.reasonHead")) && html.includes(over.reason.replaceAll("'", "&#039;")), html);
}
const lxNoCuts = renderSecureVM(linux({ network: "connected", fence: "held", checked: "Checked 12 s ago.", cuts: [] }), { now });
check("RULE 6: with no cuts there is no cut list, only the checked line",
  lxNoCuts.includes("data-securevm-checked") && !lxNoCuts.includes("data-securevm-changes") && !lxNoCuts.includes(t("securevm.linux.changesHead")), lxNoCuts);
const lxHint = renderSecureVM(linux({ network: "disconnected", fence: "cut", reason: lxCutReason, hint: "The last proof found a leak. If the guest stays cut off, Start lifts the hold." }), { now });
check("RULE 6: the hint shows on its own line", lxHint.includes('<p class="muted compact-copy" data-securevm-hint>The last proof found a leak.'), lxHint);
check("RULE 6: a guard cut offers Start, and Stop", lxCut.includes('data-securevm-action="start"') && lxCut.includes('data-securevm-action="stop"'), lxCut);
const lxNet = renderSecureVM(linux({ network: "disconnected", fence: "unproven", reason: "The guard is checking the new fence.", netChecks: [
  { id: "worker", state: "no", detail: "" }, { id: "docker", state: "unknown", detail: "" }, { id: "internet", state: "yes", detail: "" }] }), { now });
check("RULE 6: Network's three facts show on their own lines",
  lxNet.includes(`data-securevm-net-check="worker" data-state="no">${t("securevm.linux.net.worker").replaceAll("'", "&#039;")}: ${t("securevm.tri.no")}</li>`) &&
  lxNet.includes(`data-securevm-net-check="docker" data-state="unknown">${t("securevm.linux.net.docker")}: ${t("securevm.tri.unknown")}</li>`) &&
  lxNet.includes(`data-securevm-net-check="internet" data-state="yes">${t("securevm.linux.net.internet")}: ${t("securevm.tri.yes")}</li>`) &&
  lxNet.includes("The guard is checking the new fence."), lxNet);
for (const platform of ["macos", "windows"]) {
  // A status that does carry net facts: only Linux shows them.
  const html = renderSecureVM(base({ platform, netChecks: [{ id: "worker", state: "no", detail: "" }] }), { now });
  check(`RULE 6: ${platform} shows no net facts`, !html.includes("data-securevm-net-checks"), html);
}
const lxNoDl = renderSecureVM(linux({ installed: false, network: "absent", fence: "unproven", cost: { memoryGb: 2, cores: 2, diskGb: 20, downloadGb: 0 } }), { now });
check("RULE 6: a download not measured reads unknown, never 0 GB",
  !lxNoDl.includes("0 GB download") && lxNoDl.includes(t("securevm.installCostNoDownload", { memory: "2 GB", cores: 2, disk: "20 GB" })), lxNoDl);
check("RULE 6: a measured download keeps its size", absent.includes("20 GB download"), absent);
check("RULE 6: macOS shows no cut list and keeps its sentence form", !cut.includes("data-securevm-changes") && !cut.includes("data-securevm-guard-words") && cut.includes("The fence changed"), cut);
const lxSudo = renderSecureVM(linux({ network: "off", fence: "cut", adminCommand: linuxCmd, lastError: "no password prompt could open" }), { now });
check("RULE 6: a sudo line after Start, Stop or Undo shows with Copy outside the install block",
  lxSudo.includes("data-securevm-admin-command") && lxSudo.includes(`data-copy-text="${linuxCmd}"`) && lxSudo.includes(t("securevm.linux.sudoHead")) && !lxSudo.includes(t("securevm.linux.commandWhy")), lxSudo);
const lxUpd = renderSecureVM(linux({ updateNeeded: true }), { now });
check("RULE 6: a Linux update is Undo, then Install, with no update in place",
  lxUpd.includes(t("securevm.linux.updateWhy").slice(0, 40)) && !lxUpd.includes('data-securevm-action="install"') && lxUpd.includes('data-securevm-action="undo-ask"') && !lxUpd.includes("macOS"), lxUpd);
const lxUnf = renderSecureVM(linux({ installed: false, unfinished: true, network: "absent", fence: "unproven" }), { now });
check("RULE 6: an unfinished Linux setup offers Undo, not Install or Finish",
  lxUnf.includes(t("securevm.linux.unfinishedWhy").slice(0, 40)) && lxUnf.includes('data-securevm-action="undo-ask"') && !lxUnf.includes('data-securevm-action="install"'), lxUnf);
const lxAsk = renderSecureVM(linux(), { now, askUndo: true });
check("RULE 6: the Linux undo question names no macOS", lxAsk.includes(t("securevm.linux.undoAsk").slice(0, 40)) && !lxAsk.includes("macOS"), lxAsk);
const lxProof = { at: "2026-11-27T11:00:00Z", green: true, why: "", steps: [
  { id: "host", kind: "green", outcome: "stayed-green", detail: "ok    host 10.213.0.1:47801" },
  { id: "host-veth", kind: "green", outcome: "stayed-green", detail: "" },
  { id: "namespace-gateway", kind: "green", outcome: "stayed-green", detail: "" },
  { id: "lan-gateway", kind: "green", outcome: "stayed-green", detail: "" },
  { id: "lan-device", kind: "green", outcome: "stayed-green", detail: "" },
  { id: "tailnet-dns", kind: "green", outcome: "unproven", detail: "" },
  { id: "metadata", kind: "green", outcome: "stayed-green", detail: "" },
  { id: "home-public-ip", kind: "green", outcome: "stayed-green", detail: "" },
  { id: "desktop-worker", kind: "check", outcome: "held", detail: "" },
  { id: "internet", kind: "check", outcome: "held", detail: "" },
  { id: "gvisor", kind: "check", outcome: "held", detail: "" },
  { id: "guest-lan-fence", kind: "check", outcome: "n/a", detail: "" },
  { id: "red-prove-red", kind: "red", outcome: "n/a", detail: "" },
] };
const lxGreen = renderSecureVM(linux({ proof: lxProof }), { now });
for (const id of ["host", "hostVeth", "namespaceGateway", "lanGateway", "lanDevice", "tailnetDns", "metadata", "homePublicIp", "desktopWorker", "internet", "gvisor", "guestLanFence"]) {
  check(`RULE 6: the Linux proof step ${id} has a plain name`, lxGreen.includes(t(`securevm.step.${id}`).replaceAll("'", "&#039;")), lxGreen);
}
check("RULE 6: the guest's probe results are labelled as the guest's report",
  /data-proof-step="host"[\s\S]*?the guest reports/.test(lxGreen) && lxGreen.includes("data-securevm-guest-reports") && !/data-proof-step="gvisor"[^\n]*the guest reports/.test(lxGreen), lxGreen);
check("RULE 6: the red step says it runs in CI", /data-proof-step="red-prove-red" data-proof-outcome="n\/a">\s*<span>The red proof[\s\S]*?runs in CI on every change to the fence/.test(lxGreen), lxGreen);
check("RULE 6: the script's proof line shows as written", lxGreen.includes("ok    host 10.213.0.1:47801"), lxGreen);
const lxLeak = renderSecureVM(linux({ network: "disconnected", fence: "reprove-needed", proof: { ...lxProof, green: false, steps: [{ id: "lan-device", kind: "green", outcome: "leak", detail: "FAIL  lan-device 192.0.2.10:80 answered the guest (reached)" }] } }), { now });
check("RULE 6: a Linux leak reads LEAKED and the VM stays cut off until Start", /data-proof-outcome="leak"[\s\S]*LEAKED/.test(lxLeak) && lxLeak.includes(t("securevm.linux.proofRed").slice(0, 40)) && !lxLeak.includes(t("securevm.proofRed")), lxLeak);
check("RULE 6: a leak hold says press Start, so Start is offered", lxLeak.includes('data-securevm-action="start"'), lxLeak);
const lxKept = renderSecureVMRemoval({ removed: ["the VM"], kept: ["packages the install added: qemu-system-x86: sudo apt-get remove qemu-system-x86", "a note with no command"], left: [] }, "linux");
check("RULE 6: a Linux kept item shows its undo command as code with Copy",
  lxKept.includes("packages the install added: qemu-system-x86<div") && lxKept.includes("<code>sudo apt-get remove qemu-system-x86</code>") &&
  lxKept.includes('data-copy-text="sudo apt-get remove qemu-system-x86"') && lxKept.includes("<li>a note with no command</li>"), lxKept);
// The user ran the printed sudo line: the status carries remove's result,
// and the page shows it with each kept item's command, as after pkexec.
const sudoRemoval = { removed: ["the guest"], kept: ["IPv4 forwarding, which the install turned on: sudo sysctl -w net.ipv4.ip_forward=0"], left: [] };
const lxSudoDone = renderSecureVM(linux({ installed: false, network: "absent", fence: "unproven", removal: sudoRemoval }), { now });
check("RULE 4: a removal the status carries shows, kept commands with Copy",
  lxSudoDone.includes("data-securevm-removal") && lxSudoDone.includes("<li>the guest</li>") &&
  lxSudoDone.includes('data-copy-text="sudo sysctl -w net.ipv4.ip_forward=0"') && lxSudoDone.includes("data-securevm-clean"), lxSudoDone);
// The poll redraws the slot every few seconds: each Copy button carries a
// data-securevm-* name, so keyboard focus comes back to the same one.
check("RULE 6: the administrator command's Copy keeps focus across a redraw",
  lxInstall.includes('data-securevm-copy="admin"') && lxSudo.includes('data-securevm-copy="admin"'), lxSudo);
check("RULE 6: a kept item's Copy keeps focus across a redraw",
  lxKept.includes('data-securevm-copy="sudo apt-get remove qemu-system-x86"') &&
  lxSudoDone.includes('data-securevm-copy="sudo sysctl -w net.ipv4.ip_forward=0"'), lxSudoDone);
// A failed refresh on Linux: the freshness line, Network's facts and the
// guard's words of the last reading no longer hold.
const lxStale = unreadSecureVM(linux({ checked: "Checked 12 s ago.", guardWords: "the path check failed", hint: "a hint of the last reading", netChecks: [
  { id: "worker", state: "yes", detail: "" }, { id: "docker", state: "yes", detail: "" }, { id: "internet", state: "yes", detail: "" },
] }));
const lxUnread = renderSecureVM(lxStale, { now });
const actionsOf = (html) => [...html.matchAll(/data-securevm-action="([\w-]+)"( disabled)?/g)].map((m) => m[1] + (m[2] || "")).join(",");
const freshAndUnread = (status) => [status, unreadSecureVM(status)].map((s) => actionsOf(renderSecureVM(s, { now })));
for (const [network, fresh] of [["connected", "verify,stop,undo-ask"], ["off", "verify disabled,start,undo-ask"], ["disconnected", "verify,start,stop,undo-ask"]]) {
  const got = freshAndUnread(linux({ network }));
  check(`RULE 6: Linux, last read ${network}: a failed refresh offers both Start and Stop`, got[0] === fresh && got[1] === "verify,start,stop,undo-ask", got.join(" | "));
}
for (const [network, mac] of [["connected", "verify,stop,screen,undo-ask"], ["off", "verify disabled,start,screen disabled,undo-ask"]]) {
  const got = freshAndUnread(base({ network }));
  check(`a failed refresh keeps the macOS actions (${network})`, got[0] === mac && got[1] === mac, got.join(" | "));
  const onWin = freshAndUnread(win({ installed: true, needsMedia: false, network }));
  const want = network === "connected" ? "verify,screen,undo-ask" : "verify,screen disabled,undo-ask";
  check(`RULE 5: a failed refresh keeps the Windows actions (${network})`, onWin[0] === want && onWin[1] === want, onWin.join(" | "));
}
check("RULE 2: a failed refresh drops the freshness line", !lxUnread.includes("data-securevm-checked") && !lxUnread.includes("Checked 12 s ago."), lxUnread);
check("RULE 2: a failed refresh shows Network's facts as unknown, never yes",
  !/data-securevm-net-check="[^"]*" data-state="yes"/.test(lxUnread) &&
  (lxUnread.match(/data-securevm-net-check="[^"]*" data-state="unknown"/g) || []).length === 3, lxUnread);
check("RULE 2: a failed refresh drops the guard's words and the hint of the last reading",
  !lxUnread.includes("data-securevm-guard-words") && !lxUnread.includes("data-securevm-hint"), lxUnread);
const lxBoth = renderSecureVM(linux({ installed: false, network: "absent", fence: "unproven", removal: sudoRemoval }), { now, removal: { removed: ["Undo's own"], kept: [], left: [] } });
check("RULE 4: Undo's own result wins over the status's", lxBoth.includes("<li>Undo&#039;s own</li>") && !lxBoth.includes("<li>the guest</li>"), lxBoth);
check("RULE 6: macOS kept items stay plain text", !clean.includes("data-copy-text") && clean.includes("<li>/Library/Preferences/x.plist: it was there before</li>"), clean);
check("RULE 6: macOS and Windows keep the screen button", renderSecureVM(base(), { now }).includes('data-securevm-action="screen"') && winUp.includes('data-securevm-action="screen"'));
check("RULE 6: macOS shows no command block", !green.includes("data-securevm-admin-command") && !absent.includes("data-securevm-admin-command"));

// Linux, before the first install: the offer to remove CashPilotClub's own
// copies, and the lines the sweep of host copies left.
const lxCopies = renderSecureVM(linux({ installed: false, network: "absent", fence: "unproven", removeHostCopies: true, lastError: "These earners run on this computer: cashpilot-repocket." }), { now });
check("RULE 6: Linux offers to remove CashPilotClub's own host copies", lxCopies.includes('data-securevm-action="remove-host-copies"') && lxCopies.includes(t("securevm.linux.removeHostCopies")), lxCopies);
check("RULE 6: no offer without host copies", !renderSecureVM(linux({ installed: false, network: "absent", fence: "unproven" }), { now }).includes("remove-host-copies"));
check("RULE 6: no offer while an action runs", !renderSecureVM(linux({ installed: false, removeHostCopies: true, busy: "install" }), { now }).includes("remove-host-copies"));
check("RULE 6: macOS never offers it", !renderSecureVM(base({ installed: false, removeHostCopies: true }), { now }).includes("remove-host-copies"));
const lxSwept = renderSecureVM(linux({ changes: ["When the Secure VM was installed, CashPilotClub removed <b>x</b> from this computer."] }), { now });
check("RULE 6: Linux shows what the sweep did, escaped", lxSwept.includes("data-securevm-sweep") && lxSwept.includes("removed &lt;b&gt;x&lt;/b&gt; from"), lxSwept);
check("RULE 6: macOS keeps its changes off the page", !renderSecureVM(base({ changes: ["a change"] }), { now }).includes("data-securevm-sweep"));

// Linux placement rows: the allowlist line, taking an earner out, a row in
// neither place, Try again for a deploy that may still finish, and each
// row's lock while the gate is closed.
const lxRows = renderSecureVM(linux({ apps: [
  app({ slug: "repocket", name: "Repocket", placement: "vm", record: "placed", installed: "yes", running: "yes", layers: ["secure-vm", "vm-fence"] }),
  app({ slug: "iproyal", name: "IPRoyal", placement: "vm", record: "deploying", detail: "Being put in the VM." }),
  app({ slug: "earnfm", name: "EarnFM", placement: "host" }),
  app({ slug: "proxylite", name: "ProxyLite", placement: "", installed: "no", running: "no" }),
  app({ slug: "proxybase", name: "ProxyBase", placement: "" }),
] }), { now });
const lxRow = (html, slug) => (html.match(new RegExp(`<div class="row" data-securevm-app="${slug}"[\\s\\S]*?</div>\\s*</div>`)) || [""])[0];
check("RULE 6: Linux says why the other earners stay here", lxRows.includes("data-securevm-others-stay") && lxRows.includes(t("securevm.linux.othersStay").slice(0, 40)), lxRows);
check("RULE 6: macOS has no allowlist line", !renderSecureVM(base({ apps: [app()] }), { now }).includes("data-securevm-others-stay"));
check("RULE 6: a Linux VM row's host choice takes it out",
  lxRow(lxRows, "repocket").includes(`data-securevm-place="host" data-slug="repocket">${t("securevm.linux.takeOut")}<`), lxRow(lxRows, "repocket"));
const lxGone = lxRow(renderSecureVM(linux({ apps: [
  app({ slug: "proxylite", name: "ProxyLite", placement: "vm", installed: "yes", running: "yes", canVm: false, locked: t("go.linuxvm.termsUnclear") }),
] }), { now }), "proxylite");
check("RULE 6: a Linux VM row that is no longer on offer says why, and only leaves",
  lxGone.includes("data-securevm-locked") && lxGone.includes("no longer offered for the Secure VM") &&
  lxGone.includes(`data-securevm-place="host" data-slug="proxylite">${t("securevm.linux.takeOut")}<`) &&
  /data-securevm-place="vm" data-slug="proxylite" disabled/.test(lxGone), lxGone);
// The terms of one on offer do not mention virtual machines: its row says so before the start.
const lxClause = { slug: "proxyrack", quote: "Any <b>device</b>.", url: "https://rack.example/terms?a=1&b=2" };
const lxTerms = (over, status = {}) => renderSecureVM(linux({ terms: [lxClause], apps: [app({ slug: "proxyrack", name: "ProxyRack", ...over })], ...status }), { now });
const lxSilent = lxTerms({});
check("RULE 6: a Linux row says that the terms do not mention VMs, with the clause and the link",
  lxSilent.includes("data-securevm-terms") && lxSilent.includes("ProxyRack's terms do not mention virtual machines.") &&
  lxSilent.includes('<q lang="en">Any &lt;b&gt;device&lt;/b&gt;.</q>') && lxSilent.includes('data-url="https://rack.example/terms?a=1&amp;b=2"') &&
  lxSilent.indexOf("data-securevm-terms") < lxSilent.indexOf('data-securevm-place="vm"'), lxSilent);
check("RULE 6: the sentence is there before the install too", lxTerms({}, { installed: false, network: "absent", fence: "unproven" }).includes("data-securevm-terms"));
check("RULE 6: no such sentence in the VM, on a locked row, for another earner or on macOS",
  ![lxTerms({ placement: "vm" }), lxTerms({ canVm: false, locked: "x" }), lxTerms({ slug: "other" }), lxTerms({}, { platform: "macos" })].some((html) => html.includes("data-securevm-terms")));
check("RULE 6: macOS keeps This computer on a VM row",
  renderSecureVM(base({ apps: [app({ placement: "vm" })] }), { now }).includes(`data-securevm-place="host" data-slug="grass">${t("securevm.host")}<`));
check("RULE 6: Linux never starts an earner here from the page",
  /data-securevm-place="host" data-slug="earnfm" disabled/.test(lxRow(lxRows, "earnfm")) && /data-securevm-place="host" data-slug="proxylite" disabled/.test(lxRow(lxRows, "proxylite")), lxRows);
check("RULE 6: a Linux row in neither place says it runs nowhere",
  lxRow(lxRows, "proxylite").includes("data-securevm-nowhere") && lxRow(lxRows, "proxylite").includes(t("securevm.linux.nowhere").slice(0, 20)) &&
  !lxRow(lxRows, "earnfm").includes("data-securevm-nowhere") && !lxRow(lxRows, "repocket").includes("data-securevm-nowhere"), lxRows);
check("RULE 6: a Linux row that the VM did not tell about never says nowhere",
  lxRow(lxRows, "proxybase").includes("ProxyBase") && !lxRow(lxRows, "proxybase").includes("data-securevm-nowhere"), lxRows);
check("RULE 6: before the install no row says nowhere",
  !renderSecureVM(linux({ installed: false, network: "absent", fence: "unproven", apps: [app({ placement: "" })] }), { now }).includes("data-securevm-nowhere"));
check("RULE 6: a deploy that may still finish offers Try again",
  lxRow(lxRows, "iproyal").includes("data-securevm-try-again") && lxRow(lxRows, "iproyal").includes(t("securevm.linux.tryAgain")) &&
  !lxRow(lxRows, "repocket").includes("data-securevm-try-again"), lxRows);
check("RULE 6: Try again is off while an action runs",
  /data-securevm-try-again data-slug="iproyal" disabled/.test(renderSecureVM(linux({ busy: "place", apps: [app({ slug: "iproyal", placement: "vm", record: "deploying" })] }), { now })));
const lxGate = "The Secure VM's setup did not finish, so CashPilotClub runs this earner nowhere.";
const lxClosed = renderSecureVM(linux({ installed: false, unfinished: true, network: "unknown", fence: "unknown",
  apps: [app({ slug: "repocket", canVm: false, locked: lxGate }), app({ slug: "iproyal", canVm: false, locked: lxGate })] }), { now });
check("RULE 6: each row says the gate is closed and offers no VM",
  (lxClosed.match(/data-securevm-locked>The Secure VM&#039;s setup did not finish/g) || []).length === 2 &&
  /data-securevm-place="vm" data-slug="repocket" disabled/.test(lxClosed), lxClosed);

// Linux Undo: its question lists the earners that go and what it keeps.
const lxPlan = { earners: ["Repocket", "<b>IPRoyal</b>"], kept: ["packages the install added: qemu-utils: sudo apt-get remove qemu-utils"] };
const lxAskPlan = renderSecureVM(linux(), { now, askUndo: true, undoPlan: lxPlan });
check("RULE 6: the Linux undo question lists the earners that go",
  lxAskPlan.includes("data-securevm-undo-earners") && lxAskPlan.includes("<li>Repocket</li>") && lxAskPlan.includes("&lt;b&gt;IPRoyal&lt;/b&gt;") &&
  lxAskPlan.includes(t("securevm.linux.undoEarners").slice(0, 30)), lxAskPlan);
check("RULE 6: the Linux undo question lists what it keeps, with Copy",
  lxAskPlan.includes("data-securevm-undo-kept") && lxAskPlan.includes(t("securevm.linux.undoKept").slice(0, 30)) &&
  lxAskPlan.includes('data-copy-text="sudo apt-get remove qemu-utils"'), lxAskPlan);
const lxAskUnread = renderSecureVM(linux(), { now, askUndo: true, undoPlan: { earners: [], earnersUnread: true, kept: [] } });
check("RULE 6: the Linux undo question says when it cannot name the earners",
  lxAskUnread.includes("data-securevm-undo-unread") && lxAskUnread.includes(t("securevm.linux.undoEarnersUnread").slice(0, 30)) &&
  !lxAskPlan.includes("data-securevm-undo-unread"), lxAskUnread);
const lxAskEmpty = renderSecureVM(linux(), { now, askUndo: true, undoPlan: { earners: [], kept: null } });
check("RULE 6: an empty plan lists nothing", !lxAskEmpty.includes("data-securevm-undo-earners") && !lxAskEmpty.includes("data-securevm-undo-kept"), lxAskEmpty);
check("RULE 6: no plan before the undo question", !renderSecureVM(linux(), { now, undoPlan: lxPlan }).includes("data-securevm-undo-earners"));
// Undo cannot be confirmed before its question shows what it deletes: while
// the plan is read, and when it could not be read. Keep it stays.
const undoYes = (html) => (html.match(/<button[^>]*data-securevm-action="undo"[^>]*>/) || [""])[0];
const undoNo = (html) => (html.match(/<button[^>]*data-securevm-action="undo-cancel"[^>]*>/) || [""])[0];
const lxAskLoading = renderSecureVM(linux(), { now, askUndo: true, undoPlan: null });
check("RULE 6: while the plan is read, the question says so and Yes is off",
  lxAskLoading.includes("data-securevm-undo-loading") && lxAskLoading.includes(t("securevm.linux.undoPlanLoading")) &&
  / disabled/.test(undoYes(lxAskLoading)), lxAskLoading);
const lxAskFailed = renderSecureVM(linux(), { now, askUndo: true, undoPlan: null, undoPlanError: "<i>boom</i>" });
check("RULE 6: a plan that could not be read says so, escaped, and Yes is off",
  lxAskFailed.includes("data-securevm-undo-plan-error") && lxAskFailed.includes("&lt;i&gt;boom&lt;/i&gt;") && !lxAskFailed.includes("<i>boom</i>") &&
  / disabled/.test(undoYes(lxAskFailed)) && !lxAskFailed.includes("data-securevm-undo-loading"), lxAskFailed);
check("RULE 6: an empty plan read lets Yes through", undoYes(lxAskEmpty) !== "" && !/ disabled/.test(undoYes(lxAskEmpty)), undoYes(lxAskEmpty));
for (const [name, html] of [["loading", lxAskLoading], ["failed", lxAskFailed], ["read", lxAskEmpty]]) {
  check(`RULE 6: Keep it is never off (${name})`, undoNo(html) !== "" && !/ disabled/.test(undoNo(html)), undoNo(html));
}
// While the Undo question is open, no placement changes the earners it lists.
const lxAskApps = [app({ slug: "repocket", name: "Repocket", placement: "vm", record: "placed" }), app({ slug: "iproyal", name: "IPRoyal" }),
  app({ slug: "earnapp", name: "EarnApp", placement: "vm", record: "deploying" })];
const lxAskRows = renderSecureVM(linux({ apps: lxAskApps }), { now, askUndo: true, undoPlan: lxPlan });
const placeButtons = (html) => html.match(/<button[^>]*data-securevm-place=[^>]*>/g) || [];
check("RULE 6: every placement button is off while the Undo question is open",
  placeButtons(lxAskRows).length >= 4 && placeButtons(lxAskRows).every((b) => / disabled/.test(b)) &&
  placeButtons(lxAskRows).some((b) => b.includes("data-securevm-try-again")), placeButtons(lxAskRows).join("\n"));
const lxRowsOpen = renderSecureVM(linux({ apps: lxAskApps }), { now });
check("RULE 6: the same rows can be placed with no question open",
  placeButtons(lxRowsOpen).some((b) => b.includes('data-securevm-place="vm" data-slug="iproyal"') && !/ disabled/.test(b)) &&
  placeButtons(lxRowsOpen).some((b) => b.includes("data-securevm-try-again") && !/ disabled/.test(b)), placeButtons(lxRowsOpen).join("\n"));

if (failures) {
  console.error(`\n${failures} of ${checks} Secure VM render checks failed`);
  process.exit(1);
}
console.log(`ok   ${checks} Secure VM render checks`);
