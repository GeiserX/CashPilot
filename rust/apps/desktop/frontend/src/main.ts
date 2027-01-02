import "./style.css";
import { EventsOn, listenersHang, listening } from "./bridge/runtime";
import {
  CompleteOnboarding,
  GetAppState,
  GetDesktopInfo,
  GetEarningsSummary,
  HostCheck,
  OpenLink,
  OpenMyServer,
  StartAsLead,
  StartDockerDesktop,
  DockerDesktopEngineReady,
  OpenWindowsUpdate,
  RestartToFirmware,
  SetupResume,
  TakeoverStatus,
  TakeSetupResume,
  CancelSetup,
  RunSetupStep,
  RestartNow,
  SignOutNow,
  patiently,
} from "./bridge/app";
import { ht, t } from "./render/i18n";
import { setAppHooks } from "./app/hooks";
import { drawPage, officialLogoMark, pageFoot, pageHead, requestScrollReset, root, send, setStartNote, setVersion, topbar, updateRuntimeChrome, wireShellNav } from "./app/shell";
import { activeView, dockerChanged, setActiveView, setState, state, type View } from "./app/store";
import { showErrorToast, showInfoToast } from "./app/toast";
import { wireCopyText } from "./render/copy";
import { clickedWith, wireOpenLinks } from "./render/open_links";
import { createBoot, startNote } from "./render/boot";
import { firstRunSteps, renderGateSteps, type Mode } from "./render/mode";
import { gatePage } from "./render/chrome";
import { firstRunScreen } from "./render/firstrun";
import { escapeHtml } from "./render/format";
import { runtimeCard } from "./render/onboarding";
import { checkAgainButton, setupFinished } from "./render/dockerguide";
import { DockerGuide, type DockerGuideDeps } from "./render/dockerguide_wire";
import { guidesBesideChecklist, loadRuntimePage, unknownRuntime, unknownRuntimeNotice, withRuntimeReading } from "./render/runtimepage";
import { renderRuntimeSettings, runtimeProviderNote, runtimeState } from "./render/runtime_state";
import { renderFenceStatusLine } from "./render/fence_status";
import { offeredFence } from "./render/not_offered";
import type { AppState, HostCheckResult, InstallGuide, NotificationItem, RuntimeStatus, SetupResumeView } from "./wails";
import { redrawActivity, renderActivity } from "./screens/activity";
import { renderSecurityView } from "./screens/security";
import { redrawFleetProxies, renderFleet } from "./screens/fleet";
import { applyLanguage, readLanguage } from "./app/language";
import { loadImageUpdates, renderSettings } from "./screens/settings";
import { wireJoinForm } from "./app/join";
import { renderCatalog } from "./screens/catalog";
import { renderImport, renderImportIfShown } from "./screens/import";
import { hideRevealedSeed, renderDashboard } from "./screens/dashboard";
import { closeWizardDeployDrafts, dropNewWalletPhrase, hideNewWalletWords, openWizard, redrawWizardLinksAll, renderSetupWizard, resetWizardForNav, syncWizardDeviceLinks, wizardPreflightDraws, wizardSelected, wizardStep, wizardSummaryServices } from "./screens/wizard";
let onboardingStep: "welcome" | "mode" | "join" | "providers" | "runtime" = "welcome";
// The path the first run is on: "lead" (Run everything here), "follower" (Join my
// CashPilot), or "" before the choice. It decides which steps the bar shows.
// Whether the app itself is on show, and not the first run.
const opened = (current: AppState | null | undefined) => Boolean(current?.config.firstRunComplete);
let firstRunPath: Mode = "";
// A first run that chose a mode on an earlier start carries on from the runtime step.
let onboardingResumeChecked = false;
// First run's reading of this PC for the runtime step, once it has landed (or
// failed), and whether "Check again" is reading now.
let firstRunHost: HostCheckResult | null = null;
let firstRunHasChecklist = false;
let firstRunOs = "";
let firstRunHostTried = false;
let firstRunChecking = false;
// A guided setup a restart interrupted (render/dockerguide.ts), and the checklist
// on screen, if any.
let setupResume: SetupResumeView | null = null;
let dockerGuide: DockerGuide | null = null;
// The window can load before the Rust side has finished starting (render/boot.ts):
// wait for it on a calm page, and keep a Try again on the failed page.
const boot = createBoot({
  root,
  // Everything it reads stays here until it draws: an older try that ends late, or an
  // event meanwhile, finds no state, so it can neither draw nor switch the language.
  load: async (beforePage, stillMine, early) => {
    wireBackendEvents();
    await stillMine(listening());
    const { version } = await stillMine(GetDesktopInfo());
    const start = await stillMine(TakeoverStatus());
    // startNote ends this try unless the start is done, and the page it leads to needs a
    // language too.
    if (start.state !== "done") {
      await stillMine(early(async () => {
        const known = await readLanguage();
        return () => { if (known) applyLanguage(known); };
      }));
    }
    const note = startNote(start);
    // Asked after the end of the start, so the answer comes from the started app.
    const language = await stillMine(readLanguage());
    beforePage(() => applyLanguage(language));
    const request = ++runtimeCheckStarted;
    const next = await stillMine(patiently(GetAppState));
    // This try takes every request up to now. A later one sets the note again.
    setupDuringStart = false;
    await stillMine(takeSetupRequest().then(() => {
      // Only a newer try has drawn already. A request that this one took is shown now.
      if (state && setupAsked) void openAskedSetup();
    }));
    const resume = await stillMine(patiently(readSetupResume));
    return () => {
      setVersion(version);
      setStartNote(note);
      publishRead("all", request, next);
      if (resume?.active) setupResume = resume;
      if (resume?.active || setupAsked) landOnSetup();
      setupAsked = false;
      render();
      if (hostReadingPending) void refreshRuntimeSnapshot();
      if (eventDuringStart) void onBackendEvent();
      if (setupDuringStart) void openAskedSetup();
      hostReadingPending = eventDuringStart = setupDuringStart = false;
    };
  },
  // A listener that never answers would hold every new try as well.
  reload: () => {
    if (!listenersHang()) return false;
    window.location.reload();
    return true;
  },
  sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  after: (ms, fn) => void setTimeout(fn, ms),
});

let backendEventsWired = false;

let eventRefreshInFlight = false;
// A read asked for while one is in flight runs after it. It remembers who asked: a
// backend event always runs, a dashboard-only one (live) only if it is still wanted.
let eventRefreshPending = false;
let liveRefreshPending = false;
let lastFullRead = 0;
// The read, a full one or one of the summary alone, that the summary shown came from.
let lastSummaryRead = 0;
let hostReadingPending = false;
// What came before the first screen. It runs right after it.
let eventDuringStart = false;
let setupDuringStart = false;
let runtimeCheckStarted = 0;
let runtimeCheckCompleted = 0;

// A newer check supersedes an older one once it finishes, even if it failed.
function completeRuntimeCheck(request: number) {
  if (request < runtimeCheckCompleted) return false;
  runtimeCheckCompleted = request;
  return true;
}

// The Rust backend emits these after background collection cycles and deployment
// changes. Refresh state so passive earnings appear without the user navigating.
function wireBackendEvents() {
  // Once: a Try again after a failed start runs boot again, and listening() then asks
  // for the listeners that Tauri refused.
  if (backendEventsWired) return;
  backendEventsWired = true;
  EventsOn("earnings:changed", () => void onBackendEvent());
  EventsOn("deployment:changed", () => void onBackendEvent());
  EventsOn("runtime:host-checked", () => {
    if (state) void refreshRuntimeSnapshot();
    else hostReadingPending = true;
  });
  // Background/startup failures the Rust side reports via app:error had no listener,
  // so ~every background error was silently dropped. Surface them to the user.
  // A finished run can change the bell too (an undone or a new build), so the
  // app state is read again on every page.
  EventsOn("imageupdates:changed", () => {
    void onBackendEvent();
    if (activeView === "settings") void loadImageUpdates();
  });
  // The release check found a newer release.
  EventsOn("release:changed", () => void onBackendEvent());
  EventsOn("app:error", (payload) => showErrorToast(payload));
  EventsOn("app:notice", (payload) => showInfoToast(payload));
  // Windows reopened CashPilot after a restart while this window was open.
  EventsOn("setup:resume", () => {
    if (state) void openAskedSetup();
    else setupDuringStart = true;
  });
}

// A setup a restart interrupted, or a start with --resume-setup, lands on the
// Docker checklist, which reads every step again.
function landOnSetup() {
  if (opened(state)) setActiveView("runtime");
  else onboardingStep = "runtime";
}

// Rust says only once that it was asked for, so the answer stays here until a page used it.
let setupAsked = false;
async function takeSetupRequest() {
  if (await TakeSetupResume().catch(() => false)) setupAsked = true;
}

const readSetupResume = () => SetupResume().catch(() => null);

// Rust keeps the request before it sends the event. Without one there is nothing to open,
// and a redraw would take away what the user types.
async function openAskedSetup() {
  // A late answer of an older start has taken it already: Rust has nothing more to say then.
  if (!setupAsked) await takeSetupRequest();
  if (!setupAsked) return;
  setupAsked = false;
  // The page opens before the next read, so a read that hangs does not hold it up.
  if (!dockerGuide) {
    landOnSetup();
    render();
    if (opened(state)) return; // the Runtime page reads the rest itself
  }
  const resume = await readSetupResume();
  if (!resume?.active) return;
  setupResume = resume;
  dockerGuide?.showResume(resume);
}

// Publish every explicit host check to the shared runtime, even when it fails.
// A reading that a newer one replaced while it ran is not returned: its checklist
// rows would contradict the status on screen (a late "ready" after an earnings
// refresh read "stopped"). The newer reading may have had no rows, so read again.
async function hostCheck(): Promise<HostCheckResult> {
  for (let attempt = 1; ; attempt++) {
    const request = ++runtimeCheckStarted;
    const publish = (result: HostCheckResult | null) => {
      if (!state || !completeRuntimeCheck(request)) return false;
      if (!opened(state)) {
        firstRunHost = result;
        if (result) {
          firstRunHasChecklist = !!result.facts?.supported && !!result.steps?.length;
          firstRunOs = result.facts?.os ?? "";
        }
      }
      if (result && setupFinished(result)) setupResume = null;
      setRuntimeReading(result?.runtime ?? unknownRuntime, result ? result.runtimeNotice : unknownRuntimeNotice);
      return true;
    };
    let result: HostCheckResult;
    try {
      result = await HostCheck();
    } catch (error) {
      publish(null);
      throw error;
    }
    if (publish(result) || !state) return result;
    if (attempt === 3) throw new Error(t("main.hostCheck.changed"));
  }
}

// What the checklist needs from Rust. Skip differs per screen.
function guideDeps(skip: DockerGuideDeps["skip"]): DockerGuideDeps {
  return {
    hostCheck,
    currentRuntime: () => state?.runtime ?? unknownRuntime,
    startDocker: StartDockerDesktop,
    dockerEngineReady: DockerDesktopEngineReady,
    openWindowsUpdate: OpenWindowsUpdate,
    restartToFirmware: RestartToFirmware,
    runSetupStep: RunSetupStep,
    restartNow: RestartNow,
    signOutNow: SignOutNow,
    cancelSetup: async () => {
      await CancelSetup();
      setupResume = null;
    },
    openUrl: (url) => {
      if (url) openLink(url);
    },
    failed: (error) => showErrorToast({scope: "runtime", error: String(error)}),
    skip,
  };
}

// App-state reads check Docker too. Apply the result here, so a caller resuming
// after the await cannot replace a runtime reading published in the meantime.
// quiet: the read is the dashboard's own (timer, focus, shown again). It redraws the
// dashboard only when the state differs from the one the dashboard last drew, so an
// open log and a half-typed passphrase survive a read that found nothing new.
async function loadAppState(scope: "all" | "runtime" = "all", quiet = false) {
  const request = ++runtimeCheckStarted;
  let next: AppState;
  try {
    next = await GetAppState();
  } catch (error) {
    if (completeRuntimeCheck(request)) setRuntimeReading(unknownRuntime, unknownRuntimeNotice, quiet);
    // A full read follows a change (a save, a deploy, a removal) or a backend
    // event: whatever was in use before may not be now. Unless a newer full read
    // already landed, every service is unknown until the next read, so no
    // provider link shows; an older read that lands later is dropped below.
    if (scope === "all" && state && request > lastFullRead) {
      lastFullRead = request;
      // The reminder list comes from the same read: it is unknown too ("Could not check").
      const reminders = state.reminders && !state.reminders.joined ? { ...state.reminders, unknown: true, items: [] } : state.reminders;
      const current = { ...state, inUse: [], inUseUnknown: [], inUseAllUnknown: true, reminders };
      setState(current);
      if (opened(current)) updateRuntimeSurfaces(current, quiet);
    }
    if (scope === "all") throw error;
    return;
  }

  // A full read that started before the newest applied one carries nothing newer:
  // its in-use read, reminders and release notice are older than what is shown.
  if (scope === "all" && request < lastFullRead) return;
  publishRead(scope, request, next, quiet);
}

// Makes what GetAppState answered the state of the window, and updates what shows it.
function publishRead(scope: "all" | "runtime", request: number, next: AppState, quiet = false) {
  const previous = state;
  if (scope === "all") {
    if (request > lastSummaryRead) lastSummaryRead = request;
    else if (previous) next = { ...next, summary: previous.summary };
  }
  let current: AppState;
  if (completeRuntimeCheck(request)) {
    current = scope === "runtime" && previous
      ? { ...previous, runtime: next.runtime, notifications: next.notifications }
      : next;
  } else if (scope === "all" && previous) {
    const notice = previous.notifications?.find((item) => item.runtime) ?? null;
    current = { ...next, ...withRuntimeReading(next, previous.runtime, notice) };
  } else {
    return;
  }
  if (scope === "all") lastFullRead = request;
  setState(current);
  syncWizardDeviceLinks(current);
  // The caller draws the first screen and the transition out of onboarding.
  if (previous && (opened(previous) || !opened(current))) updateRuntimeSurfaces(current, quiet);
}

// The summary alone, in one order with the full reads: the one that began last stays.
async function loadSummary() {
  const request = ++runtimeCheckStarted;
  const summary = await GetEarningsSummary().catch(() => null);
  if (!summary || !state || request < lastSummaryRead) return;
  lastSummaryRead = request;
  setState({ ...state, summary });
  if (activeView === "dashboard") render();
}

// See AppHooks.publishState. The published state takes a request number of its
// own: every full read started before it is older and dropped, and the next one
// is newer, so it applies, or marks what it could not read unknown when it fails.
// The runtime checks keep their own order. The screen shown follows at once, as
// after any read (the view that holds the join's outcome is not redrawn).
function publishState(next: AppState) {
  lastFullRead = lastSummaryRead = ++runtimeCheckStarted;
  setState(next);
  if (opened(next)) updateRuntimeSurfaces(next);
}

function onBackendEvent() {
  return queueRead(false);
}

// liveRefresh is the dashboard's own read: on its timer, and when the window is
// shown or focused again. It runs only while it is wanted, and redraws only on a
// change (loadAppState's quiet).
function liveRefresh() {
  return queueRead(true);
}

async function queueRead(live: boolean) {
  if (!state && !live) eventDuringStart = true;
  if (!state || !opened(state)) return;
  if (live && !liveRefreshWanted()) return;
  if (eventRefreshInFlight) {
    if (live) liveRefreshPending = true;
    else eventRefreshPending = true;
    return;
  }
  eventRefreshInFlight = true;
  try {
    let next: "event" | "live" | null = live ? "live" : "event";
    while (next) {
      eventRefreshPending = false;
      liveRefreshPending = false;
      try {
        await loadAppState("all", next === "live");
      } catch {
        // A queued event still needs its own read after a failed refresh.
      }
      // Checked again now: a live read queued while the window was shown is not
      // run once it is hidden, or the dashboard is closed.
      next = eventRefreshPending ? "event" : liveRefreshPending && liveRefreshWanted() ? "live" : null;
    }
  } finally {
    eventRefreshInFlight = false;
  }
}

// While a visible window shows the dashboard, the state is read again in full every
// 30 s, and redrawn only when it changed (see loadAppState's quiet). That full read is what draws a crash loop, or a
// service that recovered, without a Refresh: GetAppState works both out from what the
// runtime says now. The runtime-only read a view change or a host reading does keeps
// the old deployments and verdicts, so it never carries them. A hidden or minimised
// window does no periodic work, and reads again as soon as it is shown or focused.
const LIVE_REFRESH_MS = 30_000;
let liveRefreshTimer: number | undefined;

function liveRefreshWanted(): boolean {
  return !document.hidden && activeView === "dashboard" && Boolean(opened(state));
}

function syncLiveRefresh() {
  if (liveRefreshWanted()) {
    if (liveRefreshTimer === undefined) {
      liveRefreshTimer = window.setInterval(() => {
        void liveRefresh();
      }, LIVE_REFRESH_MS);
    }
  } else if (liveRefreshTimer !== undefined) {
    window.clearInterval(liveRefreshTimer);
    liveRefreshTimer = undefined;
  }
}

function refreshOnReturn() {
  syncLiveRefresh();
  void liveRefresh();
}

// drawnDashboardKey is the state the dashboard was last drawn from, as stateKey
// writes it. The dashboard and its chrome draw from nearly every part of the state
// (Needs attention reads the whole of it for the links in use), so the key is the
// whole read: a part it does not draw that changed costs one redraw, never a stale
// screen.
let drawnDashboardKey = "";

// stateKey writes a value with every object's keys in order, so two reads of the same
// state give the same text whatever order their fields arrived in.
// Numbers are compared exactly: the backend sums in a fixed order, so the same
// balances always come back as the same number.
function stateKey(value: unknown): string {
  return JSON.stringify(value, (_key, item) =>
    item && typeof item === "object" && !Array.isArray(item)
      ? Object.fromEntries(Object.keys(item).sort().map((key) => [key, (item as Record<string, unknown>)[key]]))
      : item);
}
document.addEventListener("visibilitychange", refreshOnReturn);
document.addEventListener("visibilitychange", () => { if (document.hidden) hideNewWalletWords(); });
window.addEventListener("focus", refreshOnReturn);

function render() {
  if (!state) return;
  // Every view change draws through here: start or stop the dashboard's timer.
  syncLiveRefresh();
  drawnUseKey = useKey(state);
  drawnReadersKey = readersKey(state);
  // Whatever was on screen is replaced: a checklist there stops drawing.
  dockerGuide?.dispose();
  dockerGuide = null;
  wizardPreflightDraws.clear();
  // A seed phrase on screen goes with the view it was shown in.
  if (activeView !== "dashboard") hideRevealedSeed();
  if (activeView !== "wizard") dropNewWalletPhrase();
  if (activeView !== "wizard" || wizardStep !== 3) closeWizardDeployDrafts();
  if (!opened(state)) {
    renderOnboarding(state);
    return;
  }
  if (activeView === "wizard") {
    renderSetupWizard(state);
    return;
  }
  if (activeView === "catalog") {
    renderCatalog(state);
    return;
  }
  if (activeView === "settings") {
    void renderSettings(state);
    return;
  }
  if (activeView === "fleet") {
    void renderFleet();
    return;
  }
  if (activeView === "activity") {
    void renderActivity();
    return;
  }
  if (activeView === "import") {
    renderImport(state);
    return;
  }
  if (activeView === "runtime") {
    renderRuntimeView(state);
    return;
  }
  if (activeView === "security") {
    renderSecurityView(state);
    return;
  }
  drawnDashboardKey = stateKey(state);
  renderDashboard(state);
}

// One page of the first run. Each step is another page.
function drawStep(html: string, wire: (page: ParentNode) => void) {
  drawPage(html, wire, `first run ${onboardingStep}`);
}

function renderOnboarding(current: AppState) {
  if (!onboardingResumeChecked) {
    onboardingResumeChecked = true;
    if (current.config.mode === "lead" || current.config.mode === "follower") {
      firstRunPath = current.config.mode;
      onboardingStep = "runtime";
    }
  }
  if (onboardingStep === "welcome") {
    renderWelcome();
    return;
  }
  if (onboardingStep === "mode") {
    renderModeStep();
    return;
  }
  if (onboardingStep === "join") {
    renderJoinStep();
    return;
  }
  if (onboardingStep === "providers") {
    showProvidersStep(current);
    return;
  }
  const runtime = current.runtime;
  // Until the first reading of this PC lands, the card says it is checking: the
  // generic message would tell a PC with virtualization off to open Docker.
  // A version that cannot look at Docker refuses every step of the checklist, so it reads
  // nothing here and offers none.
  const unseen = runtimeState(runtime).kind === "not-available";
  const checking = !unseen && !runtime.available && !firstRunHostTried;
  if (checking) void firstRunHostCheck();
  const checklist = !unseen && firstRunHasChecklist;
  // Onboarding proceeds when Docker answers, or when the native runtime can run at
  // least one catalog app here. Native-only is never called ready: the card says
  // most apps need Docker and points at its guide (render/onboarding.ts).
  const card = runtimeCard(runtime, {checking, os: firstRunOs});
  drawStep(gatePage(gateBar(), `
          ${renderGateSteps(firstRunSteps(firstRunPath), "runtime")}
          <h1 class="gate-title">${ht("main.onboarding.title")}</h1>
          <p class="gate-lede">${ht("main.onboarding.lede")}</p>
          <div id="runtime-card-slot">${card.html}</div>
          <div class="gate-actions">
            <button class="btn btn-primary btn-lg" id="continue-btn" ${card.canContinue ? "" : "disabled"}>${ht("main.onboarding.openDashboard")}</button>
            ${checklist || unseen ? "" : checkAgainButton("refresh-runtime", firstRunChecking || checking)}
          </div>
          <div id="docker-guide"></div>
          <div id="install-guides" class="guide-grid"></div>
  `, {wide: true}), (page) => {
    page.querySelector("#continue-btn")?.addEventListener("click", () => void finishOnboarding());
    page.querySelector("#refresh-runtime")?.addEventListener("click", recheckFirstRun);
  });
  const holder = document.querySelector<HTMLDivElement>("#docker-guide");
  if (checklist && holder) {
    dockerGuide = new DockerGuide(holder, guideDeps(finishOnboarding), {resume: setupResume, result: firstRunHost, checkFailed: !firstRunHost});
  }
  renderGuides(guidesBesideChecklist(current.guides || [], checklist));
}

async function recheckFirstRun() {
  if (firstRunChecking) return;
  // HostCheck reads this PC afresh, so a fix the user just made shows at once.
  // The button is busy and disabled until it answers.
  firstRunChecking = true;
  render();
  try {
    await hostCheck();
  } catch (error) {
    showErrorToast({scope: "runtime", error: String(error)});
  } finally {
    firstRunChecking = false;
    render();
  }
}

const modeFailed = (error: unknown) => showErrorToast({scope: "mode", error: String(error)});

function finishOnboarding() {
  return send("#continue-btn", CompleteOnboarding, async () => {
    // The dashboard opens at its top, however far the runtime step was scrolled.
    requestScrollReset();
    await loadAppState().catch(modeFailed);
    render();
  }, modeFailed, {readAgain: loadAppState});
}

// First run's first reading of this PC. It lands after the first draw, so the
// runtime step draws again with the reason and the checklist it brings.
let firstRunHostPending = false;
async function firstRunHostCheck() {
  if (firstRunHostPending) return;
  firstRunHostPending = true;
  try {
    await hostCheck();
  } catch {
    // hostCheck has already published the unknown status.
  } finally {
    firstRunHostTried = true;
    firstRunHostPending = false;
    if (state && !opened(state) && onboardingStep === "runtime") render();
  }
}

// The runtime page: the runtime card, then on Windows the Docker checklist and
// elsewhere the install guides. The runtime status in the top bar opens it.
function renderRuntimeView(current: AppState) {
  const card = runtimeCard(current.runtime);
  drawPage(`
    <div class="app-layout">
      <div class="main-content">
        ${topbar("runtime", current)}
        <main class="page-content">
          ${pageHead(t("main.runtime.title"))}
          <div id="runtime-card-slot">${card.html}</div>
          <div id="docker-guide"><p class="muted compact-copy">${ht("main.runtime.checking")}</p></div>
          <div id="install-guides" class="guide-grid"></div>
        </main>
        ${pageFoot()}
      </div>
    </div>
  `);
  const holder = document.querySelector<HTMLDivElement>("#docker-guide");
  const guides = current.guides || [];
  if (runtimeState(current.runtime).kind === "not-available") {
    // Rust refuses every step of the checklist then, so none is offered.
    if (holder) holder.innerHTML = `<p class="tip" role="status" data-not-ready>${ht("notReady.dockerSteps")}</p>`;
    renderGuides(guides);
    // A setup that an earlier version left open starts the app at each sign-in. It cannot
    // go on here, but the user can end it.
    void readSetupResume().then((resume) => {
      if (!resume?.active || !holder?.isConnected) return;
      holder.insertAdjacentHTML("beforeend", `<button class="btn btn-ghost btn-sm" data-cancel-setup>${ht("dockerguide.resume.stop")}</button>`);
      holder.querySelector("[data-cancel-setup]")?.addEventListener("click", () => {
        void send("#docker-guide", CancelSetup, () => {
          setupResume = null;
          render();
        }, (error) => showErrorToast({scope: "runtime", error: String(error)}), {readAgain: SetupResume});
      });
    });
    return;
  }
  const runtimeViewCurrent = () => activeView === "runtime" && !!holder?.isConnected;
  // The checklist reads the PC when it opens; outside Windows the reading says so
  // and the install guides stay the whole page (render/runtimepage.ts).
  void loadRuntimePage(hostCheck, guides, {
    current: runtimeViewCurrent,
    showGuides: renderGuides,
    showHolder: (html) => {
      if (!holder) return;
      holder.innerHTML = html;
      holder.querySelector("[data-runtime-recheck]")?.addEventListener("click", () => render());
    },
    readResume: SetupResume,
    showChecklist: (result, resume) => {
      if (!holder || !state) return;
      dockerGuide = new DockerGuide(holder, guideDeps(() => showView("dashboard")), {resume, result});
    },
  });
}

// First run: the same bar as the app, one column, one step at a time.
function gateBar() {
  return `<header class="gate-bar"><span class="topbar-brand">${officialLogoMark()}<span>CashPilot Club</span></span></header>`;
}

// First run, step 2: Run everything here, or Join my CashPilot.
function renderModeStep() {
  drawStep(firstRunScreen("mode", {bar: gateBar(), path: firstRunPath}), (page) => {
    page.querySelectorAll<HTMLButtonElement>("[data-mode-choice]").forEach((button) => {
      button.addEventListener("click", () => {
        if (button.dataset.modeChoice === "follower") {
          firstRunPath = "follower";
          onboardingStep = "join";
          render();
          return;
        }
        const chosen = () => {
          firstRunPath = "lead";
          onboardingStep = "providers";
        };
        // Locked until the state is read again: Rust has stored the choice by then.
        void send(".mode-choice", async () => {
          await StartAsLead();
          await loadAppState().catch(modeFailed);
        }, () => {
          chosen();
          render();
        }, modeFailed, {readAgain: async () => {
          await loadAppState();
          if (state?.config.mode === "lead" && onboardingStep === "mode") chosen();
        }});
      });
    });
  });
}

// First run, the sign-up step: the providers to open accounts with before
// deploying. Skip and Continue both move on to the runtime; nothing is saved, so a
// restart after the mode choice resumes at the runtime and never shows it again.
function showProvidersStep(current: AppState) {
  const next = () => {
    onboardingStep = "runtime";
    requestScrollReset();
    render();
  };
  drawStep(firstRunScreen("providers", {bar: gateBar(), path: firstRunPath, services: current.services, inUse: current}), (page) => {
    page.querySelector("#providers-continue")?.addEventListener("click", next);
    page.querySelector("#providers-skip")?.addEventListener("click", next);
  });
}

// First run, the join step of Join my CashPilot.
function renderJoinStep() {
  drawStep(firstRunScreen("join", {bar: gateBar(), path: firstRunPath}), (page) => wireJoinForm(page, () => {
    firstRunPath = "";
    onboardingStep = "mode";
    render();
  }, async () => {
    await loadAppState();
    onboardingStep = "runtime";
    render();
  }));
}

function renderWelcome() {
  drawStep(firstRunScreen("welcome", {bar: gateBar(), path: firstRunPath}), (page) => {
    page.querySelector("#get-started")?.addEventListener("click", () => {
      onboardingStep = "mode";
      render();
    });
  });
}

function renderGuides(guides: InstallGuide[]) {
  const holder = document.querySelector<HTMLDivElement>("#install-guides");
  if (!holder) return;
  holder.innerHTML = guides.map((guide) => `
    <article class="guide">
      <h3>${escapeHtml(guide.name)}</h3>
      <p>${escapeHtml(guide.description)}</p>
      <button class="guide-link" data-url="${escapeHtml(guide.url)}">${ht("main.guides.open")}</button>
      ${(guide.commands || []).map((cmd) => `<code>${escapeHtml(cmd)}</code>`).join("")}
      ${(guide.notes || []).map((note) => `<small>${escapeHtml(note)}</small>`).join("")}
    </article>
  `).join("");
}


function setRuntimeReading(runtime: RuntimeStatus, notice: NotificationItem | null, quiet = false) {
  if (!state) return;
  const current = { ...state, ...withRuntimeReading(state, runtime, notice) };
  setState(current);
  updateRuntimeSurfaces(current, quiet);
}

// The in-use read the open view last drew its provider links from. A change (a
// removal, a save, an unknown read) redraws every view that draws them.
// render() sets it on every draw, so the first change after start redraws too.
let drawnUseKey = "";
// The balance readers and the joined state the open setup cards were drawn with.
// render() sets it too, so the first background read after start is compared.
let drawnReadersKey = "";
function readersKey(current: AppState): string {
  return JSON.stringify([current.balanceReaders ?? null, Boolean(current.pairing)]);
}

function useKey(current: AppState): string {
  return JSON.stringify([current.inUse ?? null, current.inUseUnknown || [], Boolean(current.inUseAllUnknown)]);
}

function updateRuntimeSurfaces(current: AppState, quiet = false) {
  const linksChanged = drawnUseKey !== useKey(current);
  drawnUseKey = useKey(current);
  // Which balances this Desktop reads decides a setup card's Collect or Save.
  const readersChanged = drawnReadersKey !== readersKey(current);
  drawnReadersKey = readersKey(current);
  const slot = document.querySelector("#runtime-card-slot");
  if (slot) {
    const card = runtimeCard(current.runtime, opened(current) ? {} : {os: firstRunOs});
    slot.innerHTML = card.html;
    const go = document.querySelector<HTMLButtonElement>("#continue-btn");
    if (go) go.disabled = !card.canContinue;
  }
  if (!opened(current)) return;
  if (activeView === "dashboard") {
    // The dashboard's own read found what is already drawn: keep the page, with
    // whatever the user opened or typed on it.
    if (quiet && stateKey(current) === drawnDashboardKey) return;
    render();
    return;
  }
  updateRuntimeChrome(current);
  if (linksChanged) {
    if (activeView === "catalog") render();
    else if (activeView === "import") renderImportIfShown();
    else if (activeView === "wizard") redrawWizardLinksAll(readersChanged);
  } else if (readersChanged && activeView === "wizard") redrawWizardLinksAll(true);
  // Import's Deploy, Fleet's proxied copies and Activity's sampling line follow Docker.
  if (dockerChanged(current.runtime)) {
    if (activeView === "import") renderImportIfShown();
    else if (activeView === "fleet") redrawFleetProxies(current);
    else if (activeView === "activity") redrawActivity();
  }
  if (activeView === "wizard") {
    for (const draw of wizardPreflightDraws.values()) draw();
    const summary = document.querySelector("#wizard-runtime-summary");
    if (summary) summary.innerHTML = wizardSummaryServices((current.services || []).filter((service) => wizardSelected.includes(service.slug)));
  }
  if (activeView === "settings") {
    const card = document.querySelector("#runtime-settings-slot");
    if (card) {
      card.innerHTML = renderRuntimeSettings(current.runtime);
      wireShellNav(card);
    }
    const provider = document.querySelector("[data-runtime-provider-state]");
    if (provider) provider.outerHTML = runtimeProviderNote(current.runtime);
    const fence = document.querySelector("[data-fence-status]");
    if (fence) fence.outerHTML = renderFenceStatusLine(offeredFence(current.isolation, current), current.runtime, "small");
  }
}

// A Windows host reading can finish after GetAppState returned. Update the open
// surfaces without replacing any in-progress form.
async function refreshRuntimeSnapshot() {
  // The checklist already starts its own host check.
  if (!opened(state) || activeView === "runtime") return;
  await loadAppState("runtime");
}

function showView(view: View) {
  setActiveView(view);
  render();
  // These views draw Docker controls from the shared reading. Docker may have
  // started or stopped outside CashPilot since it was read, so read it again. The
  // dashboard reads everything: its rows and their verdicts may be older still.
  if (view === "dashboard") void onBackendEvent();
  else if (view === "import" || view === "fleet" || view === "activity") void refreshRuntimeSnapshot();
}

// Rust opens the address in the system browser. A refusal is shown: a dead button
// would look like a browser that did not start.
function openLink(url: string) {
  OpenLink(url).catch((error) => showErrorToast(String(error)));
}

// Every [data-url] and [data-copy-text] button on any page, whoever drew it and
// however late (a partial redraw included), works through these two listeners.
wireOpenLinks(document, openLink);
// A form never leaves the page. The screens read a form themselves.
document.addEventListener("submit", (event) => event.preventDefault());
document.addEventListener("click", (event) => {
  if (clickedWith(event, "[data-open-server]")) OpenMyServer().catch((error) => showErrorToast(String(error)));
});
wireCopyText(document, (text) => navigator.clipboard.writeText(text), (error) => showErrorToast({scope: "clipboard", error: String(error)}));

// The shell and the screens reach the router through these (app/hooks.ts).
setAppHooks({
  render,
  loadAppState,
  loadSummary,
  publishState,
  refreshRuntimeSnapshot,
  showView,
  openWizard,
  navigate(view) {
    resetWizardForNav(view);
    requestScrollReset();
    showView(view);
  },
});

void boot();
