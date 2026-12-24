// Run it with: node scripts/run_dom_checks.mjs app_page
//
// THE RULE: a page that breaks the window's policy fails its check, wherever it breaks
// it: in index.html, in the markup of a check, or in the head before the page is there.
// A document that is not the page has its own message, with what the browser wrote.
// A browser that ends by itself after the whole page gave its answer, whatever its exit
// code. A page without its end fails the check, and so does a browser that was stopped.
import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkPages, indexHtml, openPage } from "./app_page.mjs";

const styled = '<p style="color:red">text</p>';
const done = () => { document.querySelector("#result").textContent = "true"; };
const inIndex = (from, to) => {
  assert.ok(indexHtml.includes(from), `index.html has ${from}`);
  return { page: indexHtml.replace(from, to), html: "" };
};
// Stand-ins for the browser: what they write, and how they end.
const folder = mkdtempSync(join(tmpdir(), "cashpilot-browser-"));
process.once("exit", () => rmSync(folder, { recursive: true, force: true }));
const whole = '<!DOCTYPE html><html><body><pre id="result">true</pre><pre id="violations"></pre></body></html>\n';
const browser = (name, output, end) => {
  const file = join(folder, name);
  writeFileSync(file, `#!${process.execPath}\nprocess.stdout.write(${JSON.stringify(output)}, () => { ${end} });\n`);
  chmodSync(file, 0o755);
  return file;
};
const cases = {
  "no violation": [{ html: "<p>text</p>" }, null],
  "an inline style in the markup of a check": [{ html: styled }, /style-src/],
  "an inline style in index.html": [inIndex('<div id="app">', '<div id="app" style="color:red">'), /style-src/],
  "an inline style sheet in the head": [inIndex("</head>", "<style>p { color: red; }</style></head>"), /style-src/],
  "a style sheet that is not there": [inIndex("</head>", '<link rel="stylesheet" href="/no.css"></head>'), /no\.css did not load/],
  // Without its end the page has no place for the result, as a document of the browser's own.
  "a document without the page": [inIndex("</body>", ""), /without the page\nstdout: <!DOCTYPE html>[^]*\nstderr: ./],
  "an inline style in a frame": [{ html: styled, frame: 400 }, /style-src/],
  "a browser that fails after the whole page": [{ browser: browser("late", whole, "process.exit(2)") }, null],
  "a browser that fails within the page": [{ browser: browser("cut", whole.replace("</body></html>", ""), "process.exit(2)") }, /no whole page: ended with 2, \d+ characters\nstdout: .*<\/pre>\n/],
  "a page cut by a browser that ends well": [{ browser: browser("short", whole.slice(0, 40), "") }, /no whole page: ended with 0, 40 characters\nstdout: .*\nstderr: \(empty\)/],
  "a browser that a signal ended": [{ browser: browser("signal", whole, 'process.kill(process.pid, "SIGKILL")') }, /no whole page: ended with SIGKILL/],
  "a browser that had to be stopped": [{ browser: browser("slow", whole, "setInterval(() => {}, 1000)"), limit: 3000 }, /no whole page: stopped after 3000 ms/],
  "a browser that writes another document": [{ browser: browser("other", "<html>nothing here</html>", "console.error('a reason')") }, /without the page\nstdout: <html>nothing here<\/html>\nstderr: a reason/],
};
await checkPages("policy DOM", cases, async (_, [options, wanted]) => {
  if (wanted) assert.equal(await openPage(done, null, { html: "" }), true, "the same page opens without the fault");
  if (wanted) await assert.rejects(openPage(done, null, options), wanted);
  else assert.equal(await openPage(done, null, options), true);
});
