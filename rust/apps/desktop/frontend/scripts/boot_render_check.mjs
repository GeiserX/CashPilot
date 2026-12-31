#!/usr/bin/env node
// Browser-free checks on the first draw of the window (src/render/boot.ts).
//
// The window can load before the Rust side has finished starting. Every binding then
// rejects with "app is still starting". These checks hold that:
//
//   1. A SLOW START WAITS. GetAppState rejects with the still-starting error twice,
//      then answers: the starting page shows, then the first screen, and the failed
//      page never shows.
//   2. A REAL ERROR FAILS AT ONCE, with the error text and a Try again button, and
//      Try again runs the boot again, which can then reach the first screen.
//   3. A START STILL NOT DONE AFTER THE WAIT shows the failed page, with a plain
//      message, not a bare "app is still starting".
//   4. THE PAGES KEEP THE WINDOW'S TITLE BAR, so the window can be moved and closed,
//      and escape the error text, which lands in an innerHTML sink.
//   5. A SLOW START THAT ENDS AFTER THE WAIT MOVES ON BY ITSELF. Behind the failed
//      page the boot keeps asking, and draws the first screen when the start
//      finishes, with no click. Try again on that page stops the older boot, so
//      two never ask at once, and a read of the older one that ends late draws nothing.
//   6. A READ THAT NEVER ANSWERS reaches the failed page after the wait, and Try again
//      works there. When it answers after all, it draws.
//
// The boot here is createBoot, the same function main.ts runs: only the bindings,
// the clock and #app are faked.
//
//   node scripts/boot_render_check.mjs      # against ./.harness-build

import {
  BOOT_WAIT_MS,
  STILL_STARTING,
  StartRefused,
  createBoot,
  isStillStarting,
  renderFailed,
  renderStarting,
  startNote,
} from "../.harness-build/render/boot.js";

let failures = 0;
let checks = 0;

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

// A command rejects with an Error whose message is the Rust error's text.
const stillStarting = () => new Error(STILL_STARTING);

// #app: records every page drawn into it and finds its Try again buttons.
function fakeRoot(log) {
  let html = "";
  const root = {
    buttons: [],
    pages: [],
    get innerHTML() { return html; },
    set innerHTML(value) {
      html = value;
      root.buttons = [];
      root.pages.push(value);
      const kind = /data-boot="(\w+)"/.exec(value)?.[1];
      if (kind) log.push(kind);
    },
    // The focus is for the browser checks (not_ready_dom_check.mjs).
    querySelector: () => null,
    querySelectorAll(selector) {
      if (selector !== "[data-boot-retry]") return [];
      const count = html.split("data-boot-retry").length - 1;
      return Array.from({ length: count }, () => {
        const button = {
          disabled: false,
          listeners: [],
          addEventListener(type, fn) { if (type === "click") this.listeners.push(fn); },
          click() { this.listeners.forEach((fn) => fn()); },
        };
        root.buttons.push(button);
        return button;
      });
    },
  };
  return root;
}

// main.ts's boot with the bindings faked: next(call, clock) says what GetAppState
// does on each call ("ok", an error to reject with, or a promise to wait for), and a fake clock moves on
// with every sleep. sleep can be replaced to let a test step the boot by hand.
function makeBoot(next, opts = {}) {
  const log = [];
  const root = fakeRoot(log);
  let clock = 0;
  let calls = 0;
  const alarms = [];
  const pass = (ms) => {
    clock += ms;
    for (const alarm of alarms.filter(({ at }) => at <= clock)) {
      alarms.splice(alarms.indexOf(alarm), 1);
      alarm.fn();
    }
  };
  const boot = createBoot({
    root,
    load: async () => {
      const outcome = next(calls, clock);
      calls++;
      if (outcome instanceof Error) throw outcome;
      const screen = (await outcome) === "ok" ? "FIRST SCREEN" : "OLD SCREEN";
      return () => {
        root.innerHTML = screen;
        log.push("first");
      };
    },
    sleep: opts.sleep ?? (async (ms) => pass(ms)),
    after: (ms, fn) => alarms.push({ at: clock + ms, fn }),
  });
  return { boot, log, root, calls: () => calls, clock: () => clock, tick: pass };
}
const script = (outcomes) => (call) => outcomes[Math.min(call, outcomes.length - 1)];

// ---------------------------------------------------------------------------
// RULE 1: a slow start waits, then shows the first screen.
// ---------------------------------------------------------------------------
{
  const run = makeBoot(script([stillStarting(), stillStarting(), "ok"]));
  const started = await run.boot();
  check("RULE 1: the boot ends on the first screen", started === true && run.root.innerHTML === "FIRST SCREEN", run.root.innerHTML);
  check("RULE 1: the starting page shows once, then the first screen", JSON.stringify(run.log) === JSON.stringify(["starting", "first"]), JSON.stringify(run.log));
  check("RULE 1: the failed page never shows", !run.log.includes("failed"), JSON.stringify(run.log));
  check("RULE 1: GetAppState is asked three times", run.calls() === 3, String(run.calls()));
  check("RULE 1: the still-starting error is recognised", isStillStarting(stillStarting()) && isStillStarting(STILL_STARTING));
  check("RULE 1: another error is not", !isStillStarting(new Error("store: database is locked")) && !isStillStarting(new Error(`x ${STILL_STARTING}`)));
}

// ---------------------------------------------------------------------------
// RULE 2: a real error fails at once, and Try again boots again.
// ---------------------------------------------------------------------------
{
  const run = makeBoot(script([new Error("store: database is locked"), "ok"]));
  const started = await run.boot();
  check("RULE 2: a real error shows the failed page at once", started === false && JSON.stringify(run.log) === JSON.stringify(["failed"]), JSON.stringify(run.log));
  check("RULE 2: no wait before a real error", run.clock() === 0, String(run.clock()));
  check("RULE 2: the failed page names the error", run.root.innerHTML.includes("CashPilot Club failed to start") && run.root.innerHTML.includes("store: database is locked"), run.root.innerHTML);
  check("RULE 2: the failed page has a Try again button", /<button[^>]*data-boot-retry[^>]*>Try again<\/button>/.test(run.root.innerHTML), run.root.innerHTML);
  check("RULE 2: the Try again button is wired", run.root.buttons.length === 1 && run.root.buttons[0].listeners.length === 1, String(run.root.buttons.length));
  const button = run.root.buttons[0];
  button?.click();
  check("RULE 2: Try again disables itself so a double click boots once", button?.disabled === true);
  // Let the second boot finish.
  for (let i = 0; i < 5; i++) await Promise.resolve();
  check("RULE 2: Try again runs the boot again", run.calls() === 2, String(run.calls()));
  check("RULE 2: the second boot reaches the first screen", run.root.innerHTML === "FIRST SCREEN" && run.log.at(-1) === "first", JSON.stringify(run.log));
}

// ---------------------------------------------------------------------------
// RULE 3: a start still not done after the wait shows the failed page.
// ---------------------------------------------------------------------------
{
  // Still starting until 90 s in, then ready.
  const run = makeBoot((_call, clock) => (clock < 90_000 ? stillStarting() : "ok"));
  const started = await run.boot();
  const failedPage = run.root.pages.find((p) => p.includes('data-boot="failed"')) || "";
  const failedAt = run.log.indexOf("failed");
  check("RULE 3: a start past the wait shows the failed page", failedAt > 0, JSON.stringify(run.log));
  check("RULE 3: it shows the starting page first, once", run.log[0] === "starting" && run.log.filter((k) => k === "starting").length === 1, JSON.stringify(run.log));
  check("RULE 3: it asks with a backoff, not in a tight loop", run.calls() < 80, String(run.calls()));
  check("RULE 3: it says the start did not finish, in plain words", failedPage.includes("did not finish starting within 60 seconds") && !failedPage.includes(STILL_STARTING), failedPage);
  check("RULE 3: it says it keeps waiting", failedPage.includes("It keeps waiting"), failedPage);
  check("RULE 3: it keeps the Try again button", failedPage.includes("data-boot-retry"), failedPage);

  // RULE 5: and then moves on by itself.
  check("RULE 5: the boot keeps asking behind the failed page and reaches the first screen", started === true && run.root.innerHTML === "FIRST SCREEN", JSON.stringify(run.log));
  check("RULE 5: the failed page shows once, then the first screen, with no click", JSON.stringify(run.log) === JSON.stringify(["starting", "failed", "first"]), JSON.stringify(run.log));
  check("RULE 5: it reaches the first screen soon after the start finishes", run.clock() >= 90_000 && run.clock() < 90_000 + 5_000, String(run.clock()));
}
{
  // Timing: the failed page comes at the wait, not much later.
  let failedClock = -1;
  const run = makeBoot((_call, clock) => (clock < 70_000 ? stillStarting() : "ok"));
  const realSet = Object.getOwnPropertyDescriptor(run.root, "innerHTML").set;
  Object.defineProperty(run.root, "innerHTML", {
    get: Object.getOwnPropertyDescriptor(run.root, "innerHTML").get,
    set(v) { if (v.includes('data-boot="failed"') && failedClock < 0) failedClock = run.clock(); realSet.call(run.root, v); },
  });
  await run.boot();
  check("RULE 3: it waits the full time before the failed page", failedClock >= BOOT_WAIT_MS, String(failedClock));
  check("RULE 3: it does not wait much longer", failedClock < BOOT_WAIT_MS + 5_000, String(failedClock));
}

// ---------------------------------------------------------------------------
// RULE 5: Try again behind a slow start stops the older boot.
// ---------------------------------------------------------------------------
{
  // Sleep yields to the event loop, so the boot runs in the background as in
  // the window, while the test clicks.
  let ready = false;
  const turn = () => new Promise((resolve) => setImmediate(resolve));
  let run;
  run = makeBoot(() => (ready ? "ok" : stillStarting()), { sleep: async (ms) => { run.tick(ms); await turn(); } });
  const first = run.boot();
  for (let i = 0; i < 200 && !run.log.includes("failed"); i++) await turn();
  check("RULE 5: the failed page shows while the start goes on", run.log.includes("failed"), JSON.stringify(run.log));
  run.root.buttons[0]?.click();
  const callsAfterClick = run.calls();
  for (let i = 0; i < 20; i++) await turn();
  check("RULE 5: the older boot stops after Try again", (await Promise.race([first, turn().then(() => "running")])) === false, "older boot still running");
  ready = true;
  for (let i = 0; i < 20 && run.log.at(-1) !== "first"; i++) await turn();
  check("RULE 5: the newer boot reaches the first screen", run.root.innerHTML === "FIRST SCREEN", JSON.stringify(run.log));
  check("RULE 5: the first screen is drawn once", run.log.filter((k) => k === "first").length === 1, JSON.stringify(run.log));
  check("RULE 5: Try again asked again", run.calls() > callsAfterClick, `${run.calls()} vs ${callsAfterClick}`);
}

{
  // The start takes too long, so the failed page shows, and the next read hangs. Try again
  // starts a boot that draws. The hanging read then ends, with a value or an error.
  for (const late of ["value", "error"]) {
    const turn = () => new Promise((resolve) => setImmediate(resolve));
    let end;
    const hanging = new Promise((resolve, reject) => { end = late === "value" ? () => resolve("old") : () => reject(new Error("too late")); });
    let run;
    run = makeBoot((_call, clock) => (clock < BOOT_WAIT_MS ? stillStarting() : [stillStarting(), hanging][run.asked++] ?? "ok"), { sleep: async (ms) => { run.tick(ms); await turn(); } });
    run.asked = 0;
    const older = run.boot();
    for (let i = 0; i < 400 && !(run.log.includes("failed") && run.asked === 2); i++) await turn();
    check(`RULE 5: a read hangs behind the failed page (${late})`, run.log.at(-1) === "failed" && run.asked === 2, JSON.stringify(run.log));
    run.root.buttons[0]?.click();
    for (let i = 0; i < 20; i++) await turn();
    check(`RULE 5: Try again draws while the older read hangs (${late})`, run.root.innerHTML === "FIRST SCREEN", run.root.innerHTML);
    const pages = run.root.pages.length;
    end();
    check(`RULE 5: the older boot ends without a draw (${late})`, (await older) === false && run.root.pages.length === pages && run.root.innerHTML === "FIRST SCREEN", run.root.innerHTML);
  }
}

// ---------------------------------------------------------------------------
// RULE 6: a read that never answers does not leave the window as it is.
// ---------------------------------------------------------------------------
for (const first of ["the first read", "a later read"]) {
  const turn = () => new Promise((resolve) => setImmediate(resolve));
  let end;
  const hanging = new Promise((resolve) => { end = resolve; });
  const run = makeBoot(script(first === "the first read" ? [hanging, "ok"] : [stillStarting(), hanging, "ok"]));
  const older = run.boot();
  await turn();
  run.tick(BOOT_WAIT_MS - run.clock() - 1);
  check(`RULE 6: no failed page before the wait is over (${first})`, !run.log.includes("failed"), JSON.stringify(run.log));
  run.tick(1);
  check(`RULE 6: the failed page shows (${first})`, run.log.at(-1) === "failed" && run.root.innerHTML.includes("did not finish starting within 60 seconds"), run.root.innerHTML);
  run.root.buttons[0]?.click();
  await turn();
  check(`RULE 6: Try again works there (${first})`, run.log.at(-1) === "first", JSON.stringify(run.log));
  end("old");
  check(`RULE 6: the old read draws nothing (${first})`, (await older) === false && run.root.innerHTML === "FIRST SCREEN", run.root.innerHTML);
  run.tick(BOOT_WAIT_MS * 2);
  check(`RULE 6: no failed page over the first screen (${first})`, run.log.at(-1) === "first", JSON.stringify(run.log));
}
{
  let end;
  const run = makeBoot(script([new Promise((resolve) => { end = resolve; })]));
  const started = run.boot();
  run.tick(BOOT_WAIT_MS);
  end("ok");
  check("RULE 6: a late answer opens the first screen, with no click", (await started) === true && run.log.join() === "failed,first", run.log.join());
}

// ---------------------------------------------------------------------------
// RULE 2: Try again can fail again, as often as it must.
// ---------------------------------------------------------------------------
{
  const run = makeBoot(script([new Error("one"), new Error("two"), "ok"]));
  await run.boot();
  for (const [text, button] of [["two", 0], [null, 0]]) {
    run.root.buttons[button]?.click();
    await new Promise((resolve) => setImmediate(resolve));
    check(`RULE 2: Try again twice in a row (${text ?? "the first screen"})`, text ? run.root.innerHTML.includes(`<pre>${text}</pre>`) && run.root.buttons.length === 1 && !run.root.buttons[0].disabled : run.root.innerHTML === "FIRST SCREEN", run.root.innerHTML);
  }
  check("RULE 2: it asked three times", run.calls() === 3, String(run.calls()));
}

// ---------------------------------------------------------------------------
// RULE 4: the title bar stays, and the error text is escaped.
// ---------------------------------------------------------------------------
{
  check("RULE 4: the starting page says it is starting", renderStarting().includes("Starting CashPilot Club"));
  // It comes at every start, so it may not speak of the first one.
  check("RULE 4: the starting page is right at every start", renderStarting().includes('<p role="status">This can take a minute.</p>'), renderStarting());
  check("RULE 4: the starting page is not a failure", !renderStarting().includes("failed"));
  const failed = renderFailed(new Error(`<img src=x onerror=alert(1)>`));
  check("RULE 4: the error text is escaped", !failed.includes("<img") && failed.includes("&lt;img"), failed);

  // A start that only takes long has not failed: its heading must not say so.
  for (const [name, error, heading] of [
    ["a slow start", stillStarting(), "Starting CashPilot Club…"],
    ["a refused start", new StartRefused("busy"), "CashPilot Club failed to start"],
    ["another error", new Error("store: database is locked"), "CashPilot Club failed to start"],
  ]) {
    const shown = /<h1>(.*?)<\/h1>/.exec(renderFailed(error))?.[1];
    check(`RULE 4: the heading of ${name}`, shown === heading, shown);
  }
  // This version may not replace the earlier one yet: it says so on purpose, and nothing failed.
  const page = (reason) => {
    try { startNote({ state: "refused", reason, detail: "Why: a proxy." }); } catch (error) { return renderFailed(error); }
  };
  for (const reason of ["feature_missing", "feature_unknown"]) {
    const html = page(reason);
    check(`RULE 4: ${reason}: the heading says that this version cannot replace the earlier one`, html.includes("<h1>This version cannot replace your earlier one yet</h1>") && !html.includes("failed to start"), html);
    check(`RULE 4: ${reason}: the reason without the code`, html.includes("<pre>Why: a proxy.</pre>"), html);
    check(`RULE 4: ${reason}: no Try again, which would give the same answer`, !html.includes("data-boot-retry"), html);
  }
  const other = page("data_dir_busy");
  check("RULE 4 CONTROL: another refusal keeps its heading and its code", other.includes("CashPilot Club failed to start") && other.includes("data_dir_busy: Why: a proxy."), other);
}

// ---------------------------------------------------------------------------
// RULE 5: the page says what the start waits for, for as long as it does.
// ---------------------------------------------------------------------------
{
  const says = (start) => { try { return startNote(start); } catch (error) { return error; } };
  const helper = says({ state: "pending", reason: "waits", detail: "The helper <ends>" });
  const plain = says({ state: "pending", reason: "in_progress", detail: "in English" });
  check("RULE 5: a start that waits is still starting", isStillStarting(helper) && isStillStarting(plain));
  // Longer than the wait for a slow start: Rust ends this one itself.
  const run = makeBoot((_, clock) => (clock < 1_000 || (clock > 100_000 && clock < 105_000) ? plain : clock <= 100_000 ? helper : "ok"));
  await run.boot();
  const waits = run.root.pages.filter((page) => page.includes("The helper &lt;ends&gt;"));
  check("RULE 5: the reason is shown once, escaped", waits.length === 1 && run.root.pages[1] === waits[0], run.root.pages.join("\n"));
  check("RULE 5: before and after it the plain page", !run.root.pages.join("").includes("in English") && run.root.pages[0] === renderStarting() && run.root.pages[2] === renderStarting(), run.root.pages.join("\n"));
  check("RULE 5: no failed page", JSON.stringify(run.log) === JSON.stringify(["starting", "starting", "starting", "first"]), JSON.stringify(run.log));

  // RULE 6: the wait is over, and then a read never answers.
  const turn = () => new Promise((resolve) => setImmediate(resolve));
  let end;
  let asked = 0;
  const hanging = new Promise((resolve) => { end = resolve; });
  let hung;
  hung = makeBoot((_, clock) => (clock < 100_000 ? helper : asked++ ? "ok" : hanging), { sleep: async (ms) => { hung.tick(ms); await turn(); } });
  const older = hung.boot();
  for (let i = 0; i < 200 && !asked; i++) await turn();
  check("RULE 6: the wait itself has no limit", asked === 1 && !hung.log.includes("failed"), JSON.stringify(hung.log));
  hung.tick(BOOT_WAIT_MS - 5_000);
  check("RULE 6: the reads after a wait have the whole time", !hung.log.includes("failed"), JSON.stringify(hung.log));
  hung.tick(5_000);
  check("RULE 6: a read that hangs after a wait shows the failed page", hung.log.at(-1) === "failed" && hung.root.buttons.length === 1, JSON.stringify(hung.log));
  hung.root.buttons[0]?.click();
  await turn();
  check("RULE 6: Try again works after a wait", hung.log.at(-1) === "first", JSON.stringify(hung.log));
  end("old");
  check("RULE 6: the old read after a wait draws nothing", (await older) === false && hung.root.innerHTML === "FIRST SCREEN", hung.root.innerHTML);

  // A read hangs during the wait and answers late: the page says again what it waits for, and
  // that page has a limit too.
  let answer;
  const slow = new Promise((_, reject) => { answer = () => reject(helper); });
  let late;
  late = makeBoot((call) => [helper, slow, new Promise(() => {})][call], { sleep: async (ms) => { late.tick(ms); await turn(); } });
  void late.boot();
  for (let i = 0; i < 5; i++) await turn();
  late.tick(BOOT_WAIT_MS);
  check("RULE 6: a read that hangs during the wait shows the failed page", late.log.at(-1) === "failed", JSON.stringify(late.log));
  answer();
  for (let i = 0; i < 5; i++) await turn();
  check("RULE 6: the page says again what the start waits for", late.root.innerHTML === waits[0], late.root.innerHTML);
  late.tick(BOOT_WAIT_MS);
  check("RULE 6: and it still has a way out", late.log.at(-1) === "failed" && late.root.buttons.length === 1, JSON.stringify(late.log));
}

if (failures > 0) {
  console.error(`\n${failures} of ${checks} boot render checks FAILED`);
  process.exit(1);
}
console.log(`boot render checks: ${checks} passed`);
