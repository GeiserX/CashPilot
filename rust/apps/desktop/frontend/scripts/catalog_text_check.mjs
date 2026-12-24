#!/usr/bin/env node
// Catalog text to plain text (render/catalog_text.ts, reached through stripHtml).
//
// THE RULES:
//   1. The output is text, never markup: no tag, no comment, no handler, whatever
//      the input, and it is read in linear time even when the input is hostile.
//   2. A link's address shows as "text (https://...)" only when an allowlist says
//      so, matched on the raw href: for a provider without a referral link, a plain
//      https address (host labels, a path of [A-Za-z0-9/_.~-], nothing else) on the
//      EXACT host of one of its declared URLs (website, signup link, dashboard).
//   3. A provider with a referral link shows one address: its signup URL, when the
//      href equals it byte for byte. Nothing else, so no plain link beside it lets a
//      new user sign up without the code.
//   4. Link text is the catalog author's prose and shows as written; only the href
//      decides what address shows. A referral link never vanishes, even with no
//      words. scripts/referral_text_lint.py keeps addresses out of the text.
//
// The catalog part checks every link in the real catalog (the service files and
// every translation in services/_i18n) against an oracle computed here from the
// YAML, not with the renderer's own helpers. A seeded fuzz wraps real catalog
// links in random markup.
//
//   node scripts/catalog_text_check.mjs      # against ./.harness-build

import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { stripHtml, fieldGuidance } from "../.harness-build/render/fields.js";

let failures = 0;
let checks = 0;

// An href's character references, decoded in one pass: "&amp;lt;" is "&lt;", never "<".
const ENTITIES = { "&amp;": "&", "&quot;": '"', "&#39;": "'", "&apos;": "'", "&lt;": "<", "&gt;": ">" };
const decode = (value) => value.replace(/&(?:amp|quot|#39|apos|lt|gt);/g, (entity) => ENTITIES[entity]);

function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

// A provider with a referral link, like Repocket in the catalog.
const repocket = {
  website: "https://repocket.com",
  referral: { signupUrl: "https://link.repocket.com/b1zM", code: "b1zM" },
  cashout: { dashboardUrl: "https://app.repocket.com/dashboard/wallet" },
};
// A provider without one, with a website and a dashboard on another host.
const plain = { website: "https://idlepay.io", referral: { signupUrl: "", code: "" }, cashout: { dashboardUrl: "https://app.idlepay.io/devices" } };
// A provider on a shared host.
const tenant = { website: "https://tenant.github.io/app", referral: { signupUrl: "", code: "" }, cashout: { dashboardUrl: "" } };

function expect(name, input, owner, expected) {
  const out = stripHtml(input, owner);
  check(name, out === expected, `${JSON.stringify(out)} (wanted ${JSON.stringify(expected)})`);
}

// ---------------------------------------------------------------------------
// Rule 3: a provider with a referral link shows that link and no other address.
// ---------------------------------------------------------------------------
expect("the referral link shows unchanged beside its text", 'Sign up with <a href="https://link.repocket.com/b1zM">this link</a>.', repocket, "Sign up with this link (https://link.repocket.com/b1zM).");
expect("the referral link written as its own text shows once", 'Sign up with <a href="https://link.repocket.com/b1zM">link.repocket.com/b1zM</a>', repocket, "Sign up with link.repocket.com/b1zM");
// Words in other scripts stay, marks on their letters included.
for (const [name, text] of [
  ["accented letters", "Café ñandú"],
  ["a decomposed accent", "Cafe\u0301"],
  ["Cyrillic", "Зарегистрироваться"],
  ["Devanagari", "साइन अप करें"],
  ["Arabic", "سجّل الآن"],
  ["Vietnamese", "Đăng ký ngay"],
  ["Japanese", "登録する"],
  ["ASCII digits", "step 2"],
]) expect(`link text in ${name} stays`, `<a href="https://idlepay.io/x">${text}</a>`, plain, `${text} (https://idlepay.io/x)`);
// A referral URL that is not https is never cut as if it were: its label is not
// its address without "https://", so the URL is added after it.
expect("an http referral URL is never cut by https's length", '<a href="http://ref.example/c">ef.example/c</a>',
  { website: "http://ref.example", referral: { signupUrl: "http://ref.example/c", code: "c" }, cashout: { dashboardUrl: "" } }, "ef.example/c (http://ref.example/c)");
// The catalog's referral URL is compared once trimmed, as everywhere else reads it.
expect("a referral URL with spaces around it in the catalog still shows", 'Sign up with <a href="https://link.repocket.com/b1zM">this link</a>.',
  { ...repocket, referral: { ...repocket.referral, signupUrl: " https://link.repocket.com/b1zM \n" } }, "Sign up with this link (https://link.repocket.com/b1zM).");
expect("a referral link with only an image keeps its address", 'Sign up with <a href="https://link.repocket.com/b1zM"><img alt="Sign up" src="logo.png"></a>.', repocket, "Sign up with (https://link.repocket.com/b1zM).");
expect("a referral link with only spaces keeps its address", 'Sign up with <a href="https://link.repocket.com/b1zM"> </a>.', repocket, "Sign up with (https://link.repocket.com/b1zM).");
expect("an empty referral link never runs into the text beside it", 'x<a href="https://link.repocket.com/b1zM"></a>y', repocket, "x(https://link.repocket.com/b1zM)y");
expect("a link with only an image and a refused href draws nothing", 'Sign up with <a href="https://evil.example/x"><img src="x.png"></a>.', repocket, "Sign up with .");
expect("the referral link written with references shows unchanged", '<a href="https://link.repocket.com/b1z&#77;">here</a>', repocket, "here (https://link.repocket.com/b1zM)");
// The equality is the whole referral check: a code in a query, a "%" or a ":" is
// part of the URL the catalog wrote, never a reason to drop the referral link.
const queryReferral = { website: "https://idlepay.io", referral: { signupUrl: "https://idlepay.io/?ref=5896D60E&lt=2", code: "5896D60E" }, cashout: { dashboardUrl: "" } };
expect("a referral URL with a query shows unchanged", '<a href="https://idlepay.io/?ref=5896D60E&amp;lt=2">here</a>', queryReferral, "here (https://idlepay.io/?ref=5896D60E&lt=2)");
expect("&lt= without its ; stays as written (WHATWG)", '<a href="https://idlepay.io/?ref=5896D60E&lt=2">here</a>', queryReferral, "here (https://idlepay.io/?ref=5896D60E&lt=2)");
const ampReferral = { website: "https://x.example", referral: { signupUrl: "https://x.example/s?a=1&amp_id=2", code: "1" }, cashout: { dashboardUrl: "" } };
expect("&amp_id= without its ; stays as written", '<a href="https://x.example/s?a=1&amp_id=2">here</a>', ampReferral, "here (https://x.example/s?a=1&amp_id=2)");
const oddReferral = { website: "https://x.example", referral: { signupUrl: "https://x.example/r%20a:b?c=1#d", code: "a" }, cashout: { dashboardUrl: "" } };
expect("a referral URL with % : ? # shows unchanged", '<a href="https://x.example/r%20a:b?c=1#d">here</a>', oddReferral, "here (https://x.example/r%20a:b?c=1#d)");
const nearReferral = [
  ["the referral URL with a query", "https://link.repocket.com/b1zM?x=1"],
  ["the referral URL with a fragment", "https://link.repocket.com/b1zM#x"],
  ["the referral URL with a final slash", "https://link.repocket.com/b1zM/"],
  ["a longer code", "https://link.repocket.com/b1zMX"],
  ["another code", "https://link.repocket.com/OTHER"],
  ["no code", "https://link.repocket.com/"],
  ["the referral URL in upper case", "https://LINK.repocket.com/b1zM"],
  ["the referral URL with a port", "https://link.repocket.com:443/b1zM"],
  ["the referral URL after a space", " https://link.repocket.com/b1zM"],
  ["the referral URL before a newline", "https://link.repocket.com/b1zM\n"],
  ["the website", "https://repocket.com"],
  ["the provider's root with www", "https://www.repocket.com/"],
  ["the declared dashboard page", "https://app.repocket.com/dashboard/wallet"],
  ["a page beside the dashboard", "https://app.repocket.com/dashboard/share-internet"],
  ["a signup page", "https://app.repocket.com/signup"],
  ["a short referral route /r/", "https://app.repocket.com/r/abc"],
  ["a one-letter route /c", "https://app.repocket.com/c"],
  ["an /invited route", "https://app.repocket.com/invited"],
  ["a translated signup route", "https://app.repocket.com/es/registro"],
];
for (const [name, href] of nearReferral) expect(`referral rule: ${name} is refused`, `<a href="${href}">here</a>`, repocket, "here");
// kryptex-quai: dashboard_url equals its website, a public pool page.
const kryptex = { website: "https://pool.kryptex.com/en/quai-kawpow", referral: { signupUrl: "https://kryptex.com/?ref=CODE", code: "CODE" }, cashout: { dashboardUrl: "https://pool.kryptex.com/en/quai-kawpow" } };
for (const href of ["https://pool.kryptex.com/en", "https://pool.kryptex.com/en/xmr", "https://pool.kryptex.com/en/signup", "https://pool.kryptex.com/en/quai-kawpow"]) {
  expect(`referral rule: kryptex-quai never shows ${href}`, `<a href="${href}">pool</a>`, kryptex, "pool");
}

// ---------------------------------------------------------------------------
// Rule 2: a provider without a referral link shows https addresses on the exact
// hosts it declares.
// ---------------------------------------------------------------------------
expect("an address on the website host shows", '<a href="https://idlepay.io/help/keys">here</a>', plain, "here (https://idlepay.io/help/keys)");
expect("an address on the dashboard host shows", '<a href="https://app.idlepay.io/devices">here</a>', plain, "here (https://app.idlepay.io/devices)");
expect("the root may show", '<a href="https://idlepay.io/">here</a>', plain, "here (https://idlepay.io/)");
expect("without the service it belongs to, no address shows", '<a href="https://idlepay.io/help">here</a>', null, "here");
expect("link text that is the shown address without https:// shows once, as written",
  '<a href="https://idlepay.io/help">idlepay.io/help</a>', plain, "idlepay.io/help");
expect("a query refuses a plain href", '<a href="https://idlepay.io/?ref=5896D60E">idlepay.io/?ref=5896D60E</a>', plain, "idlepay.io/?ref=5896D60E");
expect("single-quoted hrefs and extra attributes are read", "<a href='https://idlepay.io/x' target='_blank'>here</a>", plain, "here (https://idlepay.io/x)");
expect("references in an href are decoded before the match", '<a href="https:&#47;&#x2F;idlepay.io&#47;x">here</a>', plain, "here (https://idlepay.io/x)");
expect("&amp; decodes to a & a plain href refuses", '<a href="https://idlepay.io/k&amp;b">here</a>', plain, "here");
expect("a shared host's own tenant shows", '<a href="https://tenant.github.io/app/x">here</a>', tenant, "here (https://tenant.github.io/app/x)");
const refused = [
  ["javascript:", '<a href="javascript:alert(1)">click</a>', "click"],
  ["javascript: in mixed case", '<a href="JaVaScRiPt:alert(1)">click</a>', "click"],
  ["javascript: after a space", '<a href=" javascript:alert(1)">click</a>', "click"],
  ["javascript: written with character references", '<a href="jav&#x61;script:alert(1)">click</a>', "click"],
  ["data:", '<a href="data:text/html,<script>alert(1)</script>">click</a>', "click"],
  ["http:", '<a href="http://idlepay.io/x">plain</a>', "plain"],
  ["a user name before the host", '<a href="https://idlepay.io@evil.example/x">idlepay</a>', "idlepay"],
  ["a user name and password", '<a href="https://idlepay.io:pw@evil.example/x">idlepay</a>', "idlepay"],
  ["a user name on the provider's own host", '<a href="https://user@idlepay.io/x">idlepay</a>', "idlepay"],
  ["a port", '<a href="https://idlepay.io:8443/x">idlepay</a>', "idlepay"],
  ["a host with a final dot", '<a href="https://idlepay.io./x">idlepay</a>', "idlepay"],
  ["a % in the path", '<a href="https://idlepay.io/%2e%2e/x">idlepay</a>', "idlepay"],
  ["a space in the path, which the parser writes as %20", '<a href="https://idlepay.io/a b">idlepay</a>', "idlepay"],
  ["an IPv4 host", '<a href="https://192.0.2.1/x">box</a>', "box"],
  ["an IPv4 host written as a number", '<a href="https://3221225985/x">box</a>', "box"],
  ["an IPv6 host", '<a href="https://[2001:db8::1]/x">box</a>', "box"],
  ["a backslash then %2e%2e", '<a href="https://idlepay.io\\%2e%2e">idlepay</a>', "idlepay"],
  ["backslashes around %2e%2e", '<a href="https://idlepay.io\\foo\\%2e%2e/bar">idlepay</a>', "idlepay"],
  ["the default port", '<a href="https://idlepay.io:443/x">idlepay</a>', "idlepay"],
  ["a tab in the scheme", '<a href="ht&#9;tps://idlepay.io/x">idlepay</a>', "idlepay"],
  ["a literal tab in the scheme", '<a href="ht\ttps://idlepay.io/x">idlepay</a>', "idlepay"],
  ["a tab in the host", '<a href="https://idle&#9;pay.io/x">idlepay</a>', "idlepay"],
  ["a newline in the host", '<a href="https://idle\npay.io/x">idlepay</a>', "idlepay"],
  ["backslashes for slashes", '<a href="https:\\\\idlepay.io\\x">idlepay</a>', "idlepay"],
  ["no slashes", '<a href="https:idlepay.io">idlepay</a>', "idlepay"],
  ["an empty user and a password", '<a href="https://:pw@idlepay.io/x">idlepay</a>', "idlepay"],
  ["a .. segment", '<a href="https://idlepay.io/a/../x">idlepay</a>', "idlepay"],
  ["a . segment", '<a href="https://idlepay.io/a/./x">idlepay</a>', "idlepay"],
  ["a NUL reference", '<a href="https://idlepay.io/x&#0;">idlepay</a>', "idlepay"],
  ["a lone surrogate reference", '<a href="https://idlepay.io/x&#xD800;">idlepay</a>', "idlepay"],
  ["a reference past Unicode", '<a href="https://idlepay.io/x&#x110000;">idlepay</a>', "idlepay"],
  ["an upper-case host", '<a href="https://IDLEPAY.io/x">idlepay</a>', "idlepay"],
  ["an upper-case scheme", '<a href="HTTPS://idlepay.io/x">idlepay</a>', "idlepay"],
  ["a space before the scheme", '<a href=" https://idlepay.io/x">idlepay</a>', "idlepay"],
  ["another provider's domain", '<a href="https://evil.example/x">here</a>', "here"],
  ["a look-alike domain", '<a href="https://idlepay.io.evil.example/x">here</a>', "here"],
  ["an undeclared host of the provider's domain", '<a href="https://evil.idlepay.io/x">here</a>', "here"],
  ["data-href is not href", '<a data-href="https://evil.example/x" href="https://idlepay.io/x">here</a>', "here (https://idlepay.io/x)"],
  ["href= inside another attribute is not href", '<a title="use href=https://evil.example/x" href="https://idlepay.io/x">here</a>', "here (https://idlepay.io/x)"],
  ["the first href wins, as in a browser", '<a href="https://idlepay.io/x" href="https://evil.example/x">r</a>', "r (https://idlepay.io/x)"],
];
for (const [name, input, expected] of refused) expect(`refused address: ${name}`, input, plain, expected);
// A catalog URL with a final dot declares no host, so the same href is refused too.
expect("a declared host with a final dot declares nothing", '<a href="https://idlepay.io./x">here</a>', { website: "https://idlepay.io.", referral: { signupUrl: "", code: "" }, cashout: { dashboardUrl: "" } }, "here");
expect("a declared host with a port declares nothing", '<a href="https://idlepay.io:443/x">here</a>', { website: "https://idlepay.io:443", referral: { signupUrl: "", code: "" }, cashout: { dashboardUrl: "" } }, "here");
expect("another tenant of a shared host is refused", '<a href="https://other.github.io/app/x">here</a>', tenant, "here");

// ---------------------------------------------------------------------------
// Rule 4: link text shows as written; the href alone decides the address.
// ---------------------------------------------------------------------------
expect("words stay, with the address after them", '<a href="https://idlepay.io/x">l\'écran de Bitping’s co-op 2</a>', plain, "l'écran de Bitping’s co-op 2 (https://idlepay.io/x)");
expect("Korean words stay", '<a href="https://idlepay.io/x">대시보드</a>에서', plain, "대시보드 (https://idlepay.io/x)에서");
expect("words without an address stay", '<a href="javascript:x">open the app</a>', plain, "open the app");
expect("link text the same as the shown address shows once", '(same as <a href="https://nodes.bitping.com">nodes.bitping.com</a>).',
  { website: "https://bitping.com", referral: { signupUrl: "", code: "" }, cashout: { dashboardUrl: "https://nodes.bitping.com" } }, "(same as nodes.bitping.com).");
expect("link text that is the full shown address shows once", '<a href="https://idlepay.io/x">https://idlepay.io/x</a>', plain, "https://idlepay.io/x");
expect("a refused href adds nothing to its text", 'see <a href="https://evil.example/x">the page</a>.', plain, "see the page.");
expect("an empty plain link draws nothing", 'a <a href="https://idlepay.io/x"> </a> b', plain, "a  b");

// ---------------------------------------------------------------------------
// Rule 1: hostile markup becomes text, and only text.
// ---------------------------------------------------------------------------
const markup = [
  ["onclick on the link", '<a href="https://idlepay.io/x" onclick="alert(1)">ok</a>', "ok (https://idlepay.io/x)"],
  ["onclick before href", '<a onclick="alert(1)" href="https://idlepay.io/x">ok</a>', "ok (https://idlepay.io/x)"],
  ["a quote and a tag in the href's query", '<a href="https://idlepay.io/x?q=&quot;><img src=x onerror=alert(1)>">t</a>', "t"],
  ["a quote that ends the href early", '<a href="https://idlepay.io/a"b>c">t</a>', 'c">t (https://idlepay.io/a)'],
  ["> inside a quoted attribute", '<a title="a>b" href="https://idlepay.io/x">t<b onmouseover="alert(1)">bold</b></a>', "tbold (https://idlepay.io/x)"],
  ["a nested link", '<a href="https://idlepay.io/x"><a href="javascript:alert(1)">inner</a></a>', "inner"],
  ["a script body", "<img src=x onerror=alert(1)>text<script>alert(1)</script>", "text"],
  ["a style body", "a<style>body{display:none}</style>b", "ab"],
  ["quotes and references in link text", '<a href="https://idlepay.io/x">a "quoted" <i>text</i> &lt;tag&gt;</a>', 'a "quoted" text &lt;tag&gt; (https://idlepay.io/x)'],
  ["a < kept as text before a tag", "<<b>x", "< x"],
  ["a < kept as text before an end tag", "<</b>/x", "< /x"],
  ["an unclosed tag at the end", "safe <img src=x onerror=alert(1)", "safe "],
  ["an unclosed quoted attribute", 'safe <a href="https://idlepay.io/x>more', "safe "],
  ["a comment holding >", "a<!-- x > <script>alert(1)</script> -->b", "ab"],
  ["a comment closed by --!>", "a<!-- x --!>b", "ab"],
  ["a comment with -- inside", "a<!-- x -- y --->b", "ab"],
  ["--!> before -->", "a<!-- x --!>b-->c", "ab-->c"],
  ["--> before --!>", "a<!-- x -->b--!>c", "ab--!>c"],
  ["an empty comment", "a<!-->b<!--->c", "abc"],
  ["an unclosed comment", "a<!-- <script>alert(1)</script>", "a"],
  ["CDATA holding >: a bogus comment that ends at the first >", "a<![CDATA[ x>y ]]>b", "ay ]]>b"],
  ["a processing instruction", "a<?php echo 1 ?>b", "ab"],
  ["a bogus end tag", "a</ x>b", "ab"],
  ["a split <a", "a<\na href=x>b", "a<\na href=x>b"],
  ["a < that is not a tag", "1 < 2 and 3 <= 4", "1 < 2 and 3 <= 4"],
  ["an upper-case tag", '<A HREF="https://idlepay.io/x">X</A>', "X (https://idlepay.io/x)"],
  ["a tag split by a newline", "a<b\nonclick=x>c", "ac"],
  ["an unclosed script", "a<script>alert(1)", "a"],
  ["</scripts> does not close <script>", "a<script>x</scripts>y</script>z", "az"],
  ["</script/ closes it", "a<script>x</script/>z", "az"],
  // "İ".toLowerCase() is two characters; a lower-cased copy would shift every offset after it.
  ["a character whose lower case is longer", "İstanbul <style>body{}</style> end", "İstanbul  end"],
  ["several of them before a script", "İİİİ<script>x</script>ok", "İİİİok"],
  // A Kelvin sign (U+212A) lower-cases to an ASCII "k" but is not an ASCII letter, so a "<" before it is text.
  ["a Kelvin sign after <", "a<\u212Aelvin>b</\u212Aelvin>c", "a<\u212Aelvin>bc"],
];
for (const [name, input, expected] of markup) {
  const out = stripHtml(input, plain);
  check(`markup "${name}": no tag survives`, !/<[a-zA-Z!/?]/.test(out), out);
  check(`markup "${name}": no handler survives`, !/\bon[a-z]+\s*=/i.test(out), out);
  check(`markup "${name}": no unsafe scheme shows`, !/javascript:|data:|https:\/\/evil/i.test(out), out);
  if (expected !== null) check(`markup "${name}": reads right`, out === expected, JSON.stringify(out));
}

// ---------------------------------------------------------------------------
// Rule 1: linear time, measured as a ratio: ten 20 KB inputs against one 200 KB
// input of the same shape, the shortest of seven tries each. Other work on the
// machine adds time to a try and never takes any away, so the shortest one says
// most about the reader. Linear work keeps the ratio near 1; quadratic work makes
// it about 10. A ratio of 3 or more is measured again, and the check fails when
// three rounds in a row are that high.
// ---------------------------------------------------------------------------
const LIMIT = 3;
const ROUNDS = 3;
/** How much slower one input of 10 units reads than ten inputs of 1 unit. */
function scaling(shape) {
  const small = shape(1);
  const big = shape(10);
  const read = (input) => { stripHtml(input, repocket); fieldGuidance({ key: "K", label: "K", description: input }); };
  read(big); // warm up
  let ratio = Infinity;
  for (let round = 0; round < ROUNDS && !(ratio < LIMIT); round++) {
    let smallTime = Infinity;
    let bigTime = Infinity;
    for (let run = 0; run < 7; run++) {
      let started = performance.now();
      for (let k = 0; k < 10; k++) read(small);
      smallTime = Math.min(smallTime, performance.now() - started);
      started = performance.now();
      read(big);
      bigTime = Math.min(bigTime, performance.now() - started);
    }
    ratio = bigTime / Math.max(smallTime, 0.05);
  }
  return { length: big.length, ratio };
}
const shapes = {
  "<a  repeated": (k) => "<a ".repeat(7000 * k),
  "<a > repeated": (k) => "<a >".repeat(5000 * k),
  "unclosed quotes": (k) => '<a href="'.repeat(2300 * k),
  "comment openers": (k) => "<!--".repeat(5000 * k),
  // Each comment ends with -->, so a search for --!> would read to the end every time.
  "comments ending -->": (k) => "<!--a-->".repeat(2500 * k),
  "comments ending --!>": (k) => "<!--a--!>".repeat(2300 * k),
  "one comment of dashes": (k) => "<!--" + "-".repeat(20000 * k),
  "one comment of --!": (k) => "<!--" + "--!".repeat(7000 * k),
  "bogus openers": (k) => "</ ".repeat(7000 * k),
  "script openers": (k) => "<script>".repeat(2500 * k),
  "nested tags in a link": (k) => '<a href="https://app.repocket.com/dashboard/x">' + "<b>x</b>".repeat(2500 * k) + "</a>",
  "attributes without end": (k) => "<a " + "x=1 ".repeat(5000 * k),
  "references in an href": (k) => '<a href="https://app.repocket.com/' + "&#38;".repeat(4000 * k) + '">t</a>',
  "dotted text": (k) => "a.".repeat(10000 * k),
  "one long word in a link": (k) => "<a href=\"javascript:x\">" + "a".repeat(20000 * k) + "://</a>",
  "dots then a letter in a link": (k) => '<a href="javascript:x">' + ".".repeat(20000 * k) + "x</a>",
  "a long plain href": (k) => '<a href="https://idlepay.io/' + "a/".repeat(10000 * k) + '!">t</a>',
  "many words in a link": (k) => '<a href="https://app.repocket.com/dashboard/x">' + "x ".repeat(10000 * k) + "</a>",
  "many refused links": (k) => '<a href="https://evil.example/">x.y</a> '.repeat(600 * k),
  "words between refused links": (k) => 'word <a href="https://evil.example/">x.y</a> '.repeat(500 * k),
  "letters before a style": (k) => "İ".repeat(20000 * k) + "<style>x</style>",
};
for (const [name, shape] of Object.entries(shapes)) {
  const { length, ratio } = scaling(shape);
  check(`${name}: 10x the input takes under 3x ten small reads`, length >= 19_000 && ratio < LIMIT, `${length} chars, ratio ${ratio.toFixed(2)}`);
}

// ---------------------------------------------------------------------------
// fieldGuidance: a description that names an address is guidance, whatever its
// length, so the address stays on screen while the user types.
// ---------------------------------------------------------------------------
const shortLink = stripHtml('Key from <a href="https://a.co/k">a.co</a>', { website: "https://a.co", referral: { signupUrl: "", code: "" }, cashout: { dashboardUrl: "" } });
check("a short description with an address is help, not a placeholder",
  fieldGuidance({ key: "K", label: "Key", description: shortLink }).help === shortLink, JSON.stringify(fieldGuidance({ key: "K", label: "Key", description: shortLink })));
check("a short description with a URL is help too",
  fieldGuidance({ key: "K", label: "Key", description: "From https://x.io/k" }).placeholder === "");
check("a short description with a dotless local URL is help too",
  fieldGuidance({ key: "K", label: "Key", description: "From http://localhost:4449" }).placeholder === "");
check("a short plain hint stays a placeholder",
  fieldGuidance({ key: "K", label: "Key", description: "Your account email" }).placeholder === "Your account email");

// ---------------------------------------------------------------------------
// The real catalog, against an oracle computed here from the YAML.
// ---------------------------------------------------------------------------
const servicesDir = fileURLToPath(new URL("../../../../../services", import.meta.url));

/** A YAML scalar on one line: a double-quoted string read with its escapes. */
function scalar(raw) {
  const value = raw.trim();
  if (value.startsWith('"')) {
    try { return JSON.parse(value.replace(/\\\//g, "/")); } catch { return value.slice(1, value.lastIndexOf('"')); }
  }
  if (value.startsWith("'")) return value.slice(1, value.lastIndexOf("'")).replaceAll("''", "'");
  return value.replace(/\s#.*$/, "");
}

function yamlFiles(dir) {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return name.startsWith("_") ? [] : yamlFiles(path);
    return name.endsWith(".yml") && !name.startsWith("_") ? [path] : [];
  });
}

/** What decides the addresses: website, referral signup and code, cashout dashboard; plus env descriptions. */
function readService(file) {
  const text = readFileSync(file, "utf8");
  const service = { slug: "", website: "", referral: { signupUrl: "", code: "" }, cashout: { dashboardUrl: "" }, descriptions: [] };
  let block = "";
  for (const line of text.split("\n")) {
    const top = line.match(/^([a-z_]+):(.*)$/);
    if (top) {
      block = top[1];
      if (block === "slug") service.slug = scalar(top[2]);
      if (block === "website") service.website = scalar(top[2]);
      continue;
    }
    const sub = line.match(/^ {2}([a-z_]+):(.*)$/);
    if (sub && block === "referral" && sub[1] === "signup_url") service.referral.signupUrl = scalar(sub[2]);
    if (sub && block === "referral" && sub[1] === "code") service.referral.code = scalar(sub[2]);
    if (sub && block === "cashout" && sub[1] === "dashboard_url") service.cashout.dashboardUrl = scalar(sub[2]);
    // A docker.env or native.env entry's description, or any other one-line text with a link.
    const description = line.match(/^ {6,}description:(.*)$/);
    if (description && (block === "docker" || block === "native")) service.descriptions.push(scalar(description[1]));
    else if (/<a\b/i.test(line)) service.descriptions.push(scalar(line.replace(/^\s*[a-z_]+:/, "")));
  }
  return service;
}

const services = new Map(yamlFiles(servicesDir).map(readService).filter((s) => s.slug).map((s) => [s.slug, s]));
const repocketYaml = services.get("repocket");
check("the catalog was read", services.size >= 50 && repocketYaml?.cashout.dashboardUrl === "https://app.repocket.com/dashboard/wallet",
  `${services.size} services`);

/** Every translated text with a link, with the service its key belongs to. */
const translated = [];
for (const name of readdirSync(join(servicesDir, "_i18n")).filter((file) => file.endsWith(".yml"))) {
  const lines = readFileSync(join(servicesDir, "_i18n", name), "utf8").split("\n");
  let key = "";
  for (const line of lines) {
    const flat = line.match(/^([a-z0-9][a-z0-9_-]*\.[^:\s]+):\s*(.*)$/i);
    if (flat) {
      key = flat[1];
      if (flat[2].trim()) translated.push({ slug: key.split(".")[0], text: scalar(flat[2]), where: `${name} ${key}` });
      continue;
    }
    const nested = line.match(/^\s+text:\s*(.*)$/);
    if (nested && key) translated.push({ slug: key.split(".")[0], text: scalar(nested[1]), where: `${name} ${key}` });
  }
}
const texts = [
  ...[...services.values()].flatMap((service) => service.descriptions.map((text) => ({ slug: service.slug, text, where: `${service.slug} env` }))),
  ...translated.filter((item) => /<a\b/i.test(item.text)),
];
const anchors = (text) => (text.match(/<a\b/gi) || []).length;
const i18nAnchors = translated.reduce((sum, item) => sum + anchors(item.text), 0);
// 180 until 2026-12-14, when the six referral signups left the field help
// (6 fields x 20 languages): field help shows in every state.
check("every translated link was read (60 on 2026-12-14)", i18nAnchors >= 60, `${i18nAnchors} links`);

/** The oracle: the exact hosts the YAML declares for a service, read here with URL. */
function parsed(raw) {
  try { return raw ? new URL(raw) : null; } catch { return null; }
}
function oracle(service) {
  const declared = [service.website, service.referral.signupUrl, service.cashout.dashboardUrl].map(parsed).filter(Boolean);
  return {
    hosts: new Set(declared.map((url) => url.hostname.toLowerCase())),
    referral: Boolean(service.referral.code && service.referral.signupUrl),
    signup: parsed(service.referral.signupUrl),
    dashboard: parsed(service.cashout.dashboardUrl),
  };
}

const bare = (value) => {
  try {
    const url = new URL(/^[a-z]+:\/\//i.test(value) ? value : `https://${value}`);
    return `${url.hostname.replace(/^www\./, "")}${url.pathname.replace(/\/+$/, "")}${url.search}`;
  } catch { return ""; }
};

check("an href decodes in one pass: &amp;lt; is &lt;", decode("&amp;lt;") === "&lt;", decode("&amp;lt;"));
check("an href's references decode", decode("a&amp;b&quot;&#39;&apos;&lt;&gt;") === "a&b\"''<>", decode("a&amp;b&quot;&#39;&apos;&lt;&gt;"));

let plainSeen = 0;
/** The rule invariants on one output, for a service from the catalog. */
function invariants(where, out, service, input) {
  check(`${where}: no tag`, !/<[a-zA-Z!/?]/.test(out), out);
  check(`${where}: no handler`, !/\bon[a-z]+\s*=/i.test(out), out);
  const rule = oracle(service);
  const referral = rule.referral ? service.referral.signupUrl.trim() : "";
  const hrefs = [...input.matchAll(/<a\b[^>]*?\bhref\s*=\s*(?:"([^"]*)"|'([^']*)')/gi)].map((m) => decode(m[1] ?? m[2]));
  // Every link to the exact referral URL keeps it in the output: as "(URL)", or as
  // the link text when that text is the URL without "https://". A reader that drops
  // a referral address loses the referral without a sound.
  if (rule.referral) {
    const expected = hrefs.filter((href) => href === referral).length;
    const schemeless = referral.slice("https://".length);
    const shown = out.split(schemeless).length - 1;
    check(`${where}: every link to the referral URL keeps it`, shown >= expected, `${expected} links, ${shown} shown | ${out}`);
  }
  // Any other provider: every link to a plain https address on a host the YAML declares
  // keeps that address, in brackets or as the link's own text.
  if (!rule.referral) {
    const allowed = hrefs.filter((href) => {
      const url = parsed(href);
      return url && url.protocol === "https:" && rule.hosts.has(url.hostname) && (url.href === href || url.href === `${href}/`)
        && !url.username && !url.password && !url.port && /^[\w/.~-]*$/.test(url.pathname) && !url.search && !url.hash;
    });
    for (const href of new Set(allowed)) {
      const expected = allowed.filter((other) => other === href).length;
      const bareHref = href.slice("https://".length).replace(/[.]/g, "\\.");
      const shown = (out.match(new RegExp(`(?<![\\w.-])${bareHref}(?![\\w/~-]|\\.\\w)`, "g")) || []).length;
      check(`${where}: every link to ${href} keeps it`, shown >= expected, `${expected} links, ${shown} shown | ${out}`);
    }
    plainSeen += allowed.length;
  }
  // The reader adds an address only as " (https://...)" after a link's text.
  for (const [, before, address] of out.matchAll(/(\S*) \((https:\/\/[^\s()]+)\)/g)) {
    if (rule.referral) {
      check(`${where}: beside a referral link, the only address added is the referral URL, unchanged`, address === referral, `${address} | ${out}`);
      continue;
    }
    const url = parsed(address);
    check(`${where}: ${address} parses, https, no user name, no port`, url && url.protocol === "https:" && !url.username && !url.password && !url.port, out);
    if (!url) continue;
    check(`${where}: ${address} is on a host the YAML declares`, rule.hosts.has(url.hostname.toLowerCase()), `${[...rule.hosts]} | ${out}`);
    check(`${where}: ${address} does not repeat the word before it`, bare(before.replace(/[().,;:!?"']+$/, "")) !== bare(address), out);
  }

}

let linksSeen = 0;
let addressesShown = 0;
// Read each text as written, then with every link text replaced by "here", so the
// rules run on every real href and not only where the text is the address.
for (const variant of ["as written", "link text replaced"]) {
  for (const item of texts) {
    const service = services.get(item.slug);
    if (!service) { check(`a translated key names a known service: ${item.where}`, false); continue; }
    const input = variant === "as written" ? item.text : item.text.replace(/(<a\b[^>]*>)[\s\S]*?(<\/a\s*>)/gi, "$1here$2");
    linksSeen += anchors(input);
    const out = stripHtml(input, service);
    addressesShown += (out.match(/ \(https:\/\//g) || []).length;
    invariants(`${variant}: ${item.where}`, out, service, input);
  }
}
check("the catalog loop read every link, twice", linksSeen >= 2 * (60 + 3), `${linksSeen} links`);
check("the catalog has allowed links that are no referral link", plainSeen >= 2, `${plainSeen} links`);

// ---------------------------------------------------------------------------
// Every catalog referral link: the exact URL is the referral link and shows
// unchanged; the same URL with another code or none never shows, so a referral
// link can never fall back to a bare one.
// ---------------------------------------------------------------------------
/** The URL with its code replaced by `code` ("" drops it), wherever the code sits. */
function withCode(signupUrl, code, replacement) {
  if (!signupUrl.includes(code)) return [];
  const replaced = signupUrl.split(code).join(replacement);
  return replacement ? [replaced] : [replaced, replaced.replace(/[?&][a-z_]+=$/i, ""), replaced.replace(/\/+$/, "")];
}
let referralServices = 0;
for (const service of services.values()) {
  const signup = service.referral.signupUrl.trim();
  if (!(service.referral.code && signup)) continue;
  referralServices++;
  const exact = stripHtml(`Sign up with <a href="${signup}">this link</a>.`, service);
  check(`${service.slug}: the exact referral URL shows unchanged`, exact === `Sign up with this link (${signup}).`, exact);
  const asText = stripHtml(`Sign up with <a href="${signup}">${signup}</a>.`, service);
  check(`${service.slug}: a referral link written as its own text shows once, unchanged`, asText === `Sign up with ${signup}.`, asText);
  const variants = [...withCode(signup, service.referral.code, "OTHERCODE"), ...withCode(signup, service.referral.code, "")]
    .filter((variant) => variant !== signup);
  check(`${service.slug}: the code was found in the referral URL`, variants.length > 0, signup);
  for (const variant of variants) {
    const out = stripHtml(`Sign up with <a href="${variant}">this link</a>.`, service);
    check(`${service.slug}: ${variant} (the referral URL without its code) never shows`, out === "Sign up with this link.", out);
  }
}
check("every referral service was walked", referralServices >= 40, `${referralServices} services`);

// ---------------------------------------------------------------------------
// A seeded fuzz: random tag, attribute, entity and comment soup around real
// catalog links. Deterministic, so a failure reproduces.
// ---------------------------------------------------------------------------
function mulberry32(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const random = mulberry32(20261213);
const pick = (list) => list[Math.floor(random() * list.length)];
const realLinks = texts.flatMap((item) => (item.text.match(/<a\b[^>]*>[\s\S]*?<\/a\s*>/gi) || []).map((link) => ({ slug: item.slug, link })));
// Plain words never start with "on", so a handler in the output can only come from a tag.
const words = ["word", "İstanbul", "<", ">", '"', "'", "=", "&", "&#38;", "&lt;", "-->", "--!>", "]]>", " ", "x.y", "-"];
const evilText = () => pick(["https://evil.example/x", "evil.example/x?ref=1", "//evil.example/x", "user@evil.example", "repocket.сom", "app.repocket.com/r/x", "idlepay.io/?ref=OTHER"]);
const tags = [
  () => `<b>`, () => `</i>`, () => `<br/>`, () => `<p class="x">`,
  () => `<img src=x onerror=alert(${Math.floor(random() * 9)})>`,
  () => `<a href="${pick(["javascript:alert(1)", "https://evil.example/", "https://app.repocket.com@evil.example/", "data:text/html,x", "https://192.0.2.1/"])}">`,
  () => `</a>`, () => `<a title='x>y' data-href="https://evil.example/">`,
  () => `<!-- ${pick(["x", "<b>", "-->", "- -"])} -->`, () => `<!-- x --!>`, () => `<!--->`, () => `<!-->`,
  () => `<![CDATA[ a>b ]]>`, () => `<?x y?>`, () => `</ x>`,
  () => `<script>alert(1)</script>`, () => `<style>b{}</style>`, () => `<SCRIPT>x</SCRIPT>`,
  () => `<a href="https://app.repocket.com/dashboard/&#x77;allet">`,
  // Address-like text inside links: closed, unclosed, and behind a quoted ">".
  () => `<a href="${pick(["https://evil.example/", "javascript:x", "https://app.repocket.com/dashboard/wallet"])}">${evilText()}</a>`,
  () => `<a href="https://evil.example/">see ${evilText()}`,
  () => `<a title='x>y'>${evilText()}</a>`,
];
let fuzzCases = 0;
const failuresBeforeFuzz = failures;
for (let round = 0; round < 3000; round++) {
  const { slug, link } = pick(realLinks);
  const service = services.get(slug);
  const parts = [];
  const count = 1 + Math.floor(random() * 12);
  for (let k = 0; k < count; k++) parts.push(random() < 0.4 ? pick(words) : pick(tags)());
  parts.splice(Math.floor(random() * (parts.length + 1)), 0, link);
  // Sometimes end inside a construct: an unclosed tag, quote, comment or script.
  if (random() < 0.2) parts.push(pick(["<img src=x onerror=alert(1)", '<a href="', "<!-- x", "<script>x", "<b"]));
  // Parts are joined with a space, so the oracle can tell an author word from a link word.
  const input = parts.join(" ");
  const out = stripHtml(input, service);
  fuzzCases++;
  invariants(`fuzz ${round}`, out, service, input);
  if (failures - failuresBeforeFuzz > 50) break;
}
check("the fuzz ran every case", fuzzCases === 3000, `${fuzzCases} cases`);
// The fuzz input as a whole, as a soup of words, markup and real links: linear too.
const soupParts = [];
while (soupParts.join("").length < 20_000) soupParts.push(random() < 0.5 ? pick(words) : pick(tags)(), pick(realLinks).link);
const soupUnit = soupParts.join("");
const soup = scaling((k) => soupUnit.repeat(k));
check("fuzz soup: 10x the input takes under 3x ten small reads", soup.ratio < LIMIT, `${soup.length} chars, ratio ${soup.ratio.toFixed(2)}`);

console.log(`catalog links: ${linksSeen} read, ${addressesShown} addresses shown; fuzz: ${fuzzCases} cases, soup ratio ${soup.ratio.toFixed(2)}`);
console.log(`${checks - failures}/${checks} catalog text checks passed`);
if (failures > 0) process.exit(1);
