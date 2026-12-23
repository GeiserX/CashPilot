#!/usr/bin/env node
// Browser-free checks on the Add many proxies box of the Fleet page (a pasted list of
// proxies, internal/proxies/import.go; the web app's GeiserX/CashPilot#1210).
//
//   1. A PROXY SECRET IS NEVER IN THE HTML. The backend sends only hasUser and
//      hasPassword; even if a value slipped into the result, the table prints "set"
//      or "none", never the value.
//   2. EACH LINE SAYS ITS CHECK: why it is refused, the earlier line or the stored
//      proxy (by name) it repeats, or ready.
//   3. ADD COUNTS THE READY LINES, and with none it is disabled and says so.
//   4. THE SUMMARY AND THE NOTES: ready, already there and to fix; secrets stored
//      encrypted; services whose terms forbid a proxy.
//   5. USER TEXT IS ESCAPED: a host, an error from the backend, a proxy's name.
//   6. THE BOX: its fields are drawn empty, the type offers only SOCKS5 and HTTP, and
//      the section offers "Paste a list" only while the box is closed.
//   7. THE VALUES SENT: only the box's own fields, trimmed; the list is not among them.
//   8. A FILE TOO BIG FOR THE LIMIT IS REFUSED BEFORE IT IS READ.
//   9. ANOTHER LANGUAGE: the box and its plural are drawn in it.
//  10. ADD SENDS WHAT WAS CHECKED, ONCE: a check that returns after the list or a
//      setting changed is dropped; Add sends the checked list and settings, not the
//      form; while an Add runs a second one sends nothing and the button is disabled;
//      an edit drops the check.
//  11. A PREVIEW IS ONLY DRAWN BESIDE ITS LIST: a redraw with no live form to carry
//      over (the owner left Fleet and came back) drops the check, or the end of the Add
//      that still needed it does.
//  12. A REFUSED LINE SHOWS NOTHING IT READ, even if a host or port came with it.
//
//   node scripts/proxy_list_check.mjs      # against ./.harness-build

import { setLocale } from "../.harness-build/render/i18n.js";
import { openProxyPasting, PROXY_LIST_MAX_CHARS, proxyListAddDone, proxyListAddInput, proxyListAddStarted, proxyListCheckDone, proxyListCheckFailed, proxyListCheckStarted, proxyListEdited, proxyListFileRefusal, proxyListValuesFrom, proxyPastingForRedraw, renderProxiesSection, renderProxyList, renderProxyListPreview, sameProxyListInput } from "../.harness-build/render/proxies.js";
import { readFileSync } from "node:fs";

let failures = 0;
let checks = 0;
function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const cap = { enabled: false, capBytes: 0, thresholdPct: 90, resetDay: 0, usedBytes: 0, periodStart: "", cappedAt: "", capReason: "" };
const stored = {
  id: 4, name: "isp-west <1>", kind: "socks5", host: "gate.example.net", port: 7000, exitNode: "", loginServer: "", rotating: false,
  secrets: { username: true, password: true, auth_key: false }, cap, lastExitIp: "", lastCountry: "", lastCheckedAt: "", lastTest: null, copies: [],
};
const line = (extra) => ({ line: 1, ok: true, kind: "socks5", host: "gate.example.net", port: 7000, hasUser: false, hasPassword: false, error: "", duplicateOfLine: 0, duplicateOfProxy: 0, ...extra });
const result = {
  lines: [
    // A value that must never be printed, as if a backend bug sent it.
    line({ line: 1, hasUser: true, hasPassword: true, username: "LEAKED-USER", password: "LEAKED-PASSWORD" }),
    line({ line: 2, ok: false, host: "gate.example.net", hasUser: true, hasPassword: true, duplicateOfLine: 1 }),
    line({ line: 3, ok: false, kind: "", host: "", port: 0, error: "An https:// proxy is not supported. <Use> the provider's SOCKS5 or HTTP address." }),
    line({ line: 5, kind: "http", host: "203.0.113.20", port: 8080 }),
    line({ line: 6, ok: false, host: "gate.example.net", hasUser: true, hasPassword: true, duplicateOfProxy: 4 }),
    line({ line: 7, ok: false, host: "other.example.net", duplicateOfProxy: 9 }),
  ],
  added: [],
  counts: { ok: 2, duplicate: 3, error: 1, added: 0 },
};
const preview = renderProxyListPreview(result, [stored]);
const row = (n) => preview.match(new RegExp(`<tr data-proxy-list-line="${n}">[\\s\\S]*?</tr>`))?.[0] || "";

// 1. Secrets.
check("the preview never prints the password", !preview.includes("LEAKED-PASSWORD"));
check("the preview never prints the user", !preview.includes("LEAKED-USER"));
check("a line with a user and a password says set twice", (row(1).match(/<td>set<\/td>/g) || []).length === 2, row(1));
check("a line with neither says none twice", (row(5).match(/<td>none<\/td>/g) || []).length === 2, row(5));
check("the columns name the user and the password", preview.includes(">User</th>") && preview.includes(">Password</th>"), preview);

// 2. Checks.
check("a ready line says Ready", row(1).includes(">Ready</span>"), row(1));
check("a repeat of an earlier line names it", row(2).includes("Same as line 1"), row(2));
check("a refused line says why", row(3).includes("An https:// proxy is not supported."), row(3));
check("a refused line shows no type, host or port", /<td>\d+<\/td>\s*<td><\/td>\s*<td><code><\/code><\/td>\s*<td><\/td>/.test(row(3)), row(3));
check("a repeat of a stored proxy names it", row(6).includes("Already added as isp-west &lt;1&gt;"), row(6));
check("a stored proxy the window does not know is named by its id", row(7).includes("Already added as #9"), row(7));
check("each kind is named as the editor names it", row(1).includes(">SOCKS5<") && row(5).includes(">HTTP CONNECT<"), row(5));
check("the line number is the pasted one", row(5).includes("<td>5</td>"), row(5));

// 3. Add.
check("Add counts the ready lines", /<button class="primary" data-proxy-list-add type="button">Add 2 proxies<\/button>/.test(preview), preview);
const one = renderProxyListPreview({ ...result, counts: { ok: 1, duplicate: 0, error: 0, added: 0 } }, []);
check("one ready line says one proxy", one.includes(">Add 1 proxy</button>"), one);
const none = renderProxyListPreview({ lines: [result.lines[2]], added: [], counts: { ok: 0, duplicate: 0, error: 1, added: 0 } }, []);
check("with none ready Add is disabled", /data-proxy-list-add type="button" disabled>Nothing to add</.test(none), none);

// 4. Summary and notes.
check("the summary counts each kind", preview.includes("2 ready, 3 already there, 1 to fix."), preview);
check("the secrets note is said", preview.includes("Users and passwords are stored encrypted and never shown again."));
check("the terms note is said", preview.includes("Some services forbid proxies and VPNs in their terms."));

// 5. Escaping.
check("a backend error is escaped", row(3).includes("&lt;Use&gt;") && !row(3).includes("<Use>"), row(3));
const odd = renderProxyListPreview({ ...result, lines: [line({ host: "<img src=x>" })] }, []);
check("a host is escaped", odd.includes("&lt;img src=x&gt;") && !odd.includes("<img"), odd);

// 6. The box.
const box = renderProxyList(null, []);
check("the box has its title and lead", box.includes("Add many proxies") && box.includes("adds nothing until you confirm"), box);
check("the list box is empty", /<textarea data-proxy-list-field="text"[^>]*><\/textarea>/.test(box), box);
// Each example line's host, read the way the import reads it: a URL's host
// name, and the first field of host:port:user:password.
const examples = (/<textarea data-proxy-list-field="text"[^>]*\splaceholder="([^"]*)"/.exec(box)?.[1] || "").split("&#10;");
const exampleHosts = [URL.canParse(examples[0]) ? new URL(examples[0]).hostname : "", (examples[1] || "").split(":")[0]];
check("its placeholder uses invented addresses", examples.length === 2 && exampleHosts[0] === "gate.example.net" && exampleHosts[1] === "203.0.113.20", exampleHosts);
const kinds = [...box.matchAll(/<select data-proxy-list-field="default_kind">([\s\S]*?)<\/select>/g)][0]?.[1] || "";
check("the type offers SOCKS5 and HTTP only", /value="socks5"/.test(kinds) && /value="http"/.test(kinds) && !kinds.includes("tailscale"), kinds);
check("the stop percentage starts at 90", /data-proxy-list-field="cap_threshold_pct" [^>]*value="90"/.test(box), box);
check("a closed box shows no preview", /<div data-proxy-list-preview aria-live="polite"><\/div>/.test(box), box);
check("an open box with a check shows its table", renderProxyList(result, [stored]).includes("Same as line 1"));
const state = { proxies: [stored], candidates: [], tunnelImage: "x", tunnelImageError: "" };
const closed = renderProxiesSection(state, null);
const open = renderProxiesSection(state, null, undefined, undefined, { result: null });
check("a closed box is offered as Paste a list", closed.includes("data-proxy-list-open") && closed.includes(">Paste a list</button>") && !closed.includes("data-proxy-list-form"), closed);
check("an open box is drawn and not offered again", open.includes("data-proxy-list-form") && !open.includes("data-proxy-list-open"), open);
check("an open box keeps Add proxy", open.includes("data-proxy-new"), open);

// 7. Values.
const values = proxyListValuesFrom({ text: " socks5://u:p@gate.example.net:7000 ", default_kind: " http ", name_prefix: "  isp ", cap_gb: " 5 ", cap_threshold_pct: "90", reset_day: "", rotating: "true", stray: "x" });
check("the list is not a value", !("text" in values), JSON.stringify(values));
check("the box's fields are trimmed", values.default_kind === "http" && values.name_prefix === "isp" && values.cap_gb === "5", JSON.stringify(values));
check("an empty field is sent empty", values.reset_day === "" && values.rotating === "true", JSON.stringify(values));
check("a field the box does not have is dropped", !("stray" in values), JSON.stringify(values));

// 8. File size.
check("a file that fits is read", proxyListFileRefusal(PROXY_LIST_MAX_CHARS) === "");
check("a file far over the limit is refused with the limit", proxyListFileRefusal(PROXY_LIST_MAX_CHARS * 4 + 1).includes("100000") || proxyListFileRefusal(PROXY_LIST_MAX_CHARS * 4 + 1).includes("100,000"), proxyListFileRefusal(PROXY_LIST_MAX_CHARS * 4 + 1));

// 9. Another language.
{
  const de = JSON.parse(readFileSync(new URL("../src/locales/de.json", import.meta.url), "utf8"));
  setLocale("de", de);
  const html = renderProxyListPreview(result, [stored]);
  check("German draws the box's title", renderProxyList(null, []).includes("Viele Proxys hinzufügen"));
  check("German draws the plural", html.includes("2 Proxys hinzufügen"), html);
  setLocale("en");
}

// 10. Check, then Add.
{
  const sent = { text: "gate.example.net:7000:u:p", values: { default_kind: "socks5", cap_gb: "5" } };
  const same = { text: "gate.example.net:7000:u:p", values: { cap_gb: "5", default_kind: "socks5" } };
  const edited = { text: "gate.example.net:7000:u:p\nother.example.net:1", values: { default_kind: "socks5", cap_gb: "5" } };
  const resetting = { text: sent.text, values: { default_kind: "socks5", cap_gb: "6" } };
  check("the same list and settings in another order are the same input", sameProxyListInput(sent, same));
  check("another list is another input", !sameProxyListInput(sent, edited));
  check("another setting is another input", !sameProxyListInput(sent, resetting));
  check("a setting only one side has is another input", !sameProxyListInput(sent, { text: sent.text, values: { default_kind: "socks5" } }));

  const fresh = openProxyPasting();
  const opened = proxyListCheckStarted(fresh, 1);
  check("a box just opened has nothing to add", proxyListAddInput(opened) === null && opened.result === null && !opened.adding);
  const landed = proxyListCheckDone(opened, sent, same, result, 1);
  check("a check of the list still in the form is kept", landed?.result === result, JSON.stringify(landed));
  const toAdd = proxyListAddInput(landed);
  check("Add sends the checked list and settings", toAdd !== null && sameProxyListInput(toAdd, sent), JSON.stringify(toAdd));
  sent.values.cap_gb = "99";
  check("what Add sends is a copy the form cannot change", proxyListAddInput(landed)?.values.cap_gb === "5", JSON.stringify(proxyListAddInput(landed)));
  sent.values.cap_gb = "5";
  const late = proxyListCheckDone(opened, sent, edited, result, 1);
  check("a check that returns after the list changed is dropped", late !== null && late.result === null && proxyListAddInput(late) === null, JSON.stringify(late));
  const lateSetting = proxyListCheckDone(opened, sent, resetting, result, 1);
  check("a check that returns after a setting changed is dropped", lateSetting?.result === null, JSON.stringify(lateSetting));
  check("a check that returns after the box closed opens nothing", proxyListCheckDone(null, sent, sent, result, 1) === null);
  const running = { ...landed, adding: true };
  check("a second Add while one runs sends nothing", proxyListAddInput(running) === null);
  const runningHtml = renderProxiesSection({ proxies: [stored], candidates: [], tunnelImage: "x", tunnelImageError: "" }, null, undefined, undefined, running);
  check("while an Add runs its button is disabled", /data-proxy-list-add type="button" disabled>Add 2 proxies</.test(runningHtml), runningHtml);
  const idleHtml = renderProxiesSection({ proxies: [stored], candidates: [], tunnelImage: "x", tunnelImageError: "" }, null, undefined, undefined, landed);
  check("with no Add running its button is enabled", /data-proxy-list-add type="button">Add 2 proxies</.test(idleHtml), idleHtml);
  const typed = proxyListEdited(landed);
  check("an edit drops the check", typed?.result === null && proxyListAddInput(typed) === null, JSON.stringify(typed));
  check("an edit keeps the box open", typed !== null && proxyListEdited(null) === null);

  // A Check of the old list that comes back after a Check of the new one.
  const newer = proxyListCheckDone(proxyListCheckStarted(typed, 2), edited, edited, result, 2);
  check("an old check that returns late leaves a newer one in place", proxyListCheckDone(newer, sent, edited, result, 1) === newer && newer?.checked?.text === edited.text, JSON.stringify(newer));

  // Check runs twice on the same list, and the answers come back the other way round.
  const other = { ...result, counts: { ...result.counts } };
  const secondRuns = proxyListCheckStarted(opened, 2);
  check("an older Check is dropped while a newer one runs", proxyListCheckDone(secondRuns, sent, sent, result, 1) === secondRuns);
  const second = proxyListCheckDone(secondRuns, sent, sent, other, 2);
  check("an older Check of the same list does not replace a newer one", second?.result === other && proxyListCheckDone(second, sent, sent, result, 1) === second, JSON.stringify(second));
  check("a newer Check replaces an older one", proxyListCheckDone(proxyListCheckStarted(second, 3), sent, sent, result, 3)?.result === result);
  const editedSince = proxyListEdited(second);
  check("an edit forgets no number", proxyListCheckDone(editedSince, sent, sent, result, 1) === editedSince, JSON.stringify(editedSince));
  check("a check of a box that was closed does not land in the next one", proxyListCheckDone(fresh, sent, sent, result, 1) === fresh);

  // A Check that fails leaves nothing to add, and an older answer does not bring it back.
  const failedCheck = proxyListCheckFailed(proxyListCheckStarted(second, 3), 3);
  check("a failed Check drops the result before it", failedCheck?.result === null && proxyListAddInput(failedCheck) === null, JSON.stringify(failedCheck));
  check("an older success after a failed Check adds nothing", proxyListCheckDone(failedCheck, sent, sent, result, 2) === failedCheck);
  check("an older failure leaves a newer result alone", proxyListCheckFailed(second, 1) === second);
  const failedWhileAdding = proxyListCheckFailed(proxyListCheckStarted(proxyListAddStarted(second, 9), 3), 3);
  check("an Add that works closes its box after a failed Check", proxyListAddDone(failedWhileAdding, 9, sent, true) === null);
  check("an Add that fails after a failed Check leaves nothing to add", proxyListAddInput(proxyListAddDone(failedWhileAdding, 9, sent, false)) === null);

  // An Add changes only the box it started from.
  const started = proxyListAddStarted(landed, 7);
  check("an Add that starts runs once", started.adding && proxyListAddInput(started) === null);
  check("an added list closes its box", proxyListAddDone(started, 7, sent, true) === null);
  const failed = proxyListAddDone(started, 7, sent, false);
  check("a failed Add keeps the checked list ready to try again", failed !== null && !failed.adding && failed.addRun === undefined && proxyListAddInput(failed) !== null, JSON.stringify(failed));
  const editedWhileAdding = proxyListEdited(started);
  check("an edit while Add runs keeps the Add running", editedWhileAdding?.adding === true && editedWhileAdding.addRun === 7);
  const kept = proxyListAddDone(editedWhileAdding, 7, sent, true);
  check("a list edited while it was added keeps its box open", kept !== null && !kept.adding && kept.result === null, JSON.stringify(kept));
  const reopened = proxyListAddStarted(openProxyPasting(), 8);
  check("an Add that ends leaves another box alone", proxyListAddDone(reopened, 7, sent, true) === reopened && proxyListAddDone(openProxyPasting(), 7, sent, false)?.adding === false);
  check("an Add that ends after its box closed opens nothing", proxyListAddDone(null, 7, sent, true) === null);

  // 11. Leaving Fleet and coming back.
  const back = proxyPastingForRedraw(landed, false);
  check("a redraw with no live form drops the check", back?.result === null && proxyListAddInput(back) === null, JSON.stringify(back));
  const backHtml = renderProxiesSection({ proxies: [stored], candidates: [], tunnelImage: "x", tunnelImageError: "" }, null, undefined, undefined, back);
  check("so the empty form is drawn with no preview", backHtml.includes("data-proxy-list-form") && !backHtml.includes("data-proxy-list-add"), backHtml);
  check("a redraw that carries the live form keeps the check", proxyPastingForRedraw(landed, true) === landed);
  const away = proxyPastingForRedraw(started, false);
  check("a redraw while an Add runs keeps its check", away?.adding === true && away.result === result && away.checked === started.checked, JSON.stringify(away));
  check("a list added while its form was gone closes the box", proxyListAddDone(away, 7, sent, true) === null);
  const lost = proxyListAddDone(proxyPastingForRedraw(away, true), 7, sent, false);
  check("a failed Add whose form went away drops the check, so nothing is added from an empty form", lost !== null && !lost.adding && lost.result === null && proxyListAddInput(lost) === null, JSON.stringify(lost));
  const again = proxyListAddDone(proxyListCheckDone(proxyListCheckStarted(away, 9), edited, edited, result, 9), 7, sent, false);
  check("a list checked in the new form meanwhile keeps its check", proxyListAddInput(again)?.text === edited.text, JSON.stringify(again));
  check("a redraw of a closed box keeps it closed", proxyPastingForRedraw(null, false) === null);
}

// 12. A refused line, even one a backend sent a host and port with.
{
  const leaked = renderProxyListPreview({ lines: [line({ ok: false, host: "alice:s3cret:gate.example.net", port: 7000, error: "IPv6 addresses are not supported." })], added: [], counts: { ok: 0, duplicate: 0, error: 1, added: 0 } }, []);
  check("a refused line's host and port are not drawn", !leaked.includes("alice") && !leaked.includes("s3cret") && !leaked.includes("7000"), leaked);
}

if (failures) {
  console.error(`\n${failures} of ${checks} proxy list checks failed`);
  process.exit(1);
}
console.log(`proxy list: ${checks} checks passed`);
