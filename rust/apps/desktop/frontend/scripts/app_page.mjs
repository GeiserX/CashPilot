// The built screens in a real browser, for the *_dom_check.mjs files.
//
// The page is served with the policy the window will have. A check fails when the page
// breaks that policy, whatever else it finds. Rust is a stand-in: a scenario runs in the
// page before the app and sets
//   window.answers      the answers, under the names the screens use
//   window.onListen     (name, send) for every event the app listens to; a promise holds the answer
//   window.onOpen       (url) for every link that Rust would open
//   window.onQuestion   (text) => true for OK, false for Cancel, null to close it
// and leaves its result as JSON in #result.
//
// scripts/run_dom_checks.mjs builds the screens and runs the checks.
import assert from "node:assert/strict";
import { AsyncLocalStorage } from "node:async_hooks";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, mkdtempSync, openSync, readdirSync, readFileSync, rmSync, writeSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join } from "node:path";
import { TABLE } from "./fake_tauri.mjs";

// Every comparison of a check that passed is counted, for the check and for its case. The
// comparisons of this file come before that and do not count.
let compared = 0;
// The cases that opened a page, compared something and came to their end.
let finished = 0;
const oneCase = new AsyncLocalStorage();
const oneMore = () => {
  compared++;
  const mine = oneCase.getStore();
  if (mine) mine.compared++;
};
const own = { ...assert };
for (const [name, compare] of Object.entries(own)) {
  if (typeof compare !== "function" || !/^(ok|match|doesNotMatch|rejects|throws|.*[eE]qual)$/.test(name)) continue;
  assert[name] = (...values) => {
    const result = compare(...values);
    if (result instanceof Promise) return result.then((value) => { oneMore(); return value; });
    oneMore();
    return result;
  };
}
// Only a check that came to its end reports to run_dom_checks.mjs. process.exit() does not.
process.once("beforeExit", () => writeSync(3, `${compared} ${finished}`));

const [dist] = process.argv.slice(2);
own.ok(dist, "Run it with: node scripts/run_dom_checks.mjs [check...]");
own.ok(process.env.CHROME_BIN, "Set CHROME_BIN to your Chromium executable.");

// The window's policy. The one inline script here is the stand-in for Rust: it has a
// nonce. A style has none, so an inline style is always a violation.
const policy = (nonce) => `default-src 'none'; script-src 'self' 'nonce-${nonce}'; style-src 'self'; img-src 'self'; font-src 'self'; `
  + "connect-src ipc: http://ipc.localhost; base-uri 'none'; form-action 'none'; frame-src 'none'; object-src 'none'";

/** Runs first in the head, so that it sees what the page itself breaks as well. */
function watch() {
  const seen = [];
  const show = () => {
    const place = document.querySelector("#violations");
    if (place) place.textContent += seen.splice(0).map((text) => `${text}\n`).join("");
  };
  const report = (text) => {
    if (parent !== window) return parent.postMessage({ violation: text }, "*");
    seen.push(text);
    show();
  };
  addEventListener("DOMContentLoaded", show);
  document.addEventListener("securitypolicyviolation", (event) => report(`${event.violatedDirective} ${event.blockedURI} ${event.sample} ${event.sourceFile}:${event.lineNumber}`));
  addEventListener("error", ({ target }) => {
    if (target instanceof HTMLScriptElement || target instanceof HTMLLinkElement) report(`${target.src || target.href} did not load`);
  }, true);
}

/** Runs in the page, before the scenario and the app. */
function standIn(table) {
  // The page's clock runs ahead of the browser, which can still be reading the app's
  // script. No timer fires before the app has started (the load event waits for it).
  const later = window.setTimeout.bind(window);
  let started = false;
  addEventListener("load", () => { started = true; });
  const fire = (run, values) => (started ? run(...values) : later(fire, 10, run, values));
  window.setTimeout = (run, ms, ...values) => later(fire, ms, run, values);
  const answered = {
    GetDesktopInfo: () => ({ name: "CashPilotClub Desktop", version: "0.0.0", setupAvailable: false }),
    // The start is over and says nothing, unless a scenario sets window.start.
    TakeoverStatus: () => window.start?.() ?? { state: "done", reason: "ok", detail: "" },
    StartNoteShown: () => window.noteShown?.(),
    TakeSetupResume: () => window.setupAsked?.() ?? false,
    OpenLink: (url) => window.onOpen?.(url),
  };
  const callbacks = [];
  window.__TAURI_INTERNALS__ = {
    transformCallback: (callback) => callbacks.push(callback) - 1,
    async invoke(command, args = {}) {
      if (command === "plugin:event|listen") {
        await window.onListen?.(args.event, (payload) => callbacks[args.handler]({ event: args.event, id: args.handler, payload }));
        return args.handler;
      }
      const { name, args: names } = table[command];
      try {
        return await (answered[name] ?? window.answers[name])(...names.map((key) => args[key]));
      } catch (error) {
        throw error instanceof Error ? error.message : error; // Rust sends its error as a text
      }
    },
  };
  new MutationObserver(() => {
    const question = document.querySelector("dialog.question[open]:not([data-seen])");
    if (!question || !window.onQuestion) return;
    question.dataset.seen = "";
    const answer = window.onQuestion(question.querySelector("p").textContent);
    if (answer === null) question.close();
    else question.querySelector(`[data-answer="${answer ? "yes" : "no"}"]`).click();
  }).observe(document, { childList: true, subtree: true });
}

const table = Object.fromEntries([...TABLE].map(([name, { rust, args }]) => [rust, { name, args }]));
const inline = (nonce, code) => `<script nonce="${nonce}">${code}</script>`;
const TYPES = { ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2" };
const pages = new Map();
const server = createServer((request, response) => {
  const { pathname } = new URL(request.url, "http://localhost");
  const page = pages.get(pathname);
  if (page) return response.writeHead(200, page.headers).end(page.body);
  try {
    // Read first: a file that is not there is a 404.
    const file = pages.get(`bundle:${pathname}`) ?? readFileSync(join(dist, pathname.replaceAll("..", "")));
    response.writeHead(200, { "content-type": TYPES[extname(pathname)] || "application/octet-stream" }).end(file);
  } catch {
    response.writeHead(404).end();
  }
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
server.unref();
const base = `http://127.0.0.1:${server.address().port}`;

/** The app's page and its script as they were built. */
export const indexHtml = readFileSync(join(dist, "index.html"), "utf8");
export const bundle = readFileSync(join(dist, "assets", readdirSync(join(dist, "assets")).find((name) => name.endsWith(".js"))), "utf8");
let count = 0;

/**
 * Runs the browser and returns what it wrote, into files: it can end, also with exit code 0,
 * before a pipe has taken all of its output. On a busy computer it can also write the whole
 * page, hang while it closes and end with an error of its own. So the end of the page
 * decides, when the browser ended by itself.
 */
async function write(browser, args, folder, limit) {
  const files = ["page.out", "page.err"].map((name) => join(folder, name));
  const [out, err] = files.map((file) => openSync(file, "w"));
  let late = false;
  let timer;
  try {
    const [code, signal] = await new Promise((done, failed) => {
      const running = spawn(browser, args, { stdio: ["ignore", out, err] });
      timer = setTimeout(() => { late = true; running.kill("SIGKILL"); }, limit);
      running.once("error", failed).once("exit", (...end) => done(end));
    });
    const [stdout, stderr] = files.map((file) => readFileSync(file, "utf8"));
    const last = (output) => output.trim().slice(-300) || "(empty)";
    own.ok(code !== null && stdout.trimEnd().endsWith("</html>"), `the browser gave back no whole page: ${late ? `stopped after ${limit} ms` : `ended with ${code ?? signal}`}, ${stdout.length} characters\nstdout: ${last(stdout)}\nstderr: ${last(stderr)}`);
    return { stdout, stderr };
  } finally {
    clearTimeout(timer);
    closeSync(out);
    closeSync(err);
  }
}

/**
 * Opens the app with a scenario and returns its result. Options: size "1280,900";
 * frame: the width of a frame the app runs in (a browser window has a smallest width);
 * script: another text for the app's script; html: markup in place of the app;
 * page: another text for index.html; browser: another program than CHROME_BIN;
 * limit: the longest time for the browser, in milliseconds.
 */
export async function openPage(scenario, argument, { size, frame, script, html, page = indexHtml, browser = process.env.CHROME_BIN, limit = 120_000 } = {}) {
  const id = `/page-${++count}`;
  const nonce = randomBytes(16).toString("base64");
  const headers = { "content-type": "text/html; charset=utf-8", "content-security-policy": policy(nonce) };
  const results = `<pre id="result"></pre><pre id="violations"></pre>`;
  const setUp = inline(nonce, `(${standIn})(${JSON.stringify(table)})`);
  const run = inline(nonce, `(${scenario})(${JSON.stringify(argument)})`);
  own.ok(page.includes("<head>"), "index.html has a head");
  let index = page.replace("<head>", () => `<head>${inline(nonce, `(${watch})()`)}`);
  if (html !== undefined) {
    index = index.replace(/<script type="module"[^>]*><\/script>/, "").replace("</body>", () => `${html}${results}${setUp}${run}</body>`);
  } else {
    // The app's script is a module: it runs after the page, with the scenario in place.
    index = index.replace("</body>", () => `${results}${setUp}${run}</body>`);
  }
  if (script !== undefined) {
    index = index.replace(/src="[^"]+\.js"/, `src="${id}.js"`);
    pages.set(`bundle:${id}.js`, script);
  }
  pages.set(id, { headers, body: index });
  let address = id;
  if (frame) {
    address = `${id}-frame`;
    pages.set(address, { headers: { "content-type": "text/html" }, body: `<!doctype html>${results}<script>onmessage = ({ data }) => {
      if (data.violation) document.querySelector("#violations").textContent += data.violation;
      else document.querySelector("#result").textContent = data;
    }</script><iframe width="${frame}" height="844" src="${id}"></iframe>` });
  }
  const profile = mkdtempSync(join(tmpdir(), "cashpilot-page-"));
  try {
    const { stdout, stderr } = await write(browser, [
      "--headless", "--disable-background-networking", "--no-first-run", "--hide-scrollbars", `--user-data-dir=${profile}`,
      ...(size ? [`--window-size=${size}`] : []), "--virtual-time-budget=120000", "--dump-dom", base + address,
    ], profile, limit);
    const read = (name) => (stdout.match(new RegExp(`<pre id="${name}">(.*?)</pre>`, "s"))?.[1] ?? "")
      .replace(/&(amp|lt|gt|nbsp);/g, (_, entity) => ({ amp: "&", lt: "<", gt: ">", nbsp: "\u00a0" })[entity]);
    // Seen on a busy computer: the browser ends well and gives back another document.
    const start = (output) => output.trim().slice(0, 600) || "(empty)";
    own.ok(stdout.includes('<pre id="violations">'), `the browser gave back a document without the page\nstdout: ${start(stdout)}\nstderr: ${start(stderr)}`);
    // A page that breaks the policy was opened as well: some checks want just that.
    const mine = oneCase.getStore();
    if (mine) mine.pages++;
    own.equal(read("violations"), "", "the page loads and keeps to the window's policy");
    const text = read("result");
    own.ok(text, "the page left no result");
    return JSON.parse(text);
  } finally {
    rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
  }
}

/** Runs every case, two pages at a time, and fails the check when one is wrong. */
export async function checkPages(title, cases, run) {
  const left = Object.entries(cases);
  own.ok(left.length > 0, `${title}: there is no case`);
  const worker = async () => {
    for (let next = left.shift(); next; next = left.shift()) {
      const [name, wanted] = next;
      try {
        const mine = { compared: 0, pages: 0 };
        await oneCase.run(mine, () => run(name, wanted));
        own.ok(mine.pages > 0, "no page was opened");
        own.ok(mine.compared > 0, "nothing was compared");
        finished++;
        console.log(`${title}: ${name} passed`);
      } catch (error) {
        process.exitCode = 1;
        console.error(`${title}: ${name} FAILED\n${error.message}`);
      }
    }
  };
  await Promise.all([worker(), worker()]);
}
