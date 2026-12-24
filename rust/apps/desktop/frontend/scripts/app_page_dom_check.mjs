// Run it with: node scripts/run_dom_checks.mjs app_page
//
// THE RULE: a page that breaks the window's policy fails its check, wherever it breaks
// it: in index.html, in the markup of a check, or in the head before the page is there.
import assert from "node:assert/strict";
import { checkPages, indexHtml, openPage } from "./app_page.mjs";

const styled = '<p style="color:red">text</p>';
const done = () => { document.querySelector("#result").textContent = "true"; };
const inIndex = (from, to) => {
  assert.ok(indexHtml.includes(from), `index.html has ${from}`);
  return { page: indexHtml.replace(from, to), html: "" };
};
const cases = {
  "no violation": [{ html: "<p>text</p>" }, null],
  "an inline style in the markup of a check": [{ html: styled }, /style-src/],
  "an inline style in index.html": [inIndex('<div id="app">', '<div id="app" style="color:red">'), /style-src/],
  "an inline style sheet in the head": [inIndex("</head>", "<style>p { color: red; }</style></head>"), /style-src/],
  "a style sheet that is not there": [inIndex("</head>", '<link rel="stylesheet" href="/no.css"></head>'), /no\.css did not load/],
  "an inline style in a frame": [{ html: styled, frame: 400 }, /style-src/],
};
await checkPages("policy DOM", cases, async (_, [options, wanted]) => {
  if (wanted) await assert.rejects(openPage(done, null, options), wanted);
  else assert.equal(await openPage(done, null, options), true);
});
