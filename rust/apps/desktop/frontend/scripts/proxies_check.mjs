#!/usr/bin/env node
// Browser-free checks on the Proxies section of the Fleet page.
//
//   1. A PROXY SECRET IS NEVER IN THE HTML. The backend sends only "set: true"; even
//      if a value slipped into the view, neither the card nor the editor prints it.
//      The editor's secret boxes are empty password boxes, and the "remove" box is
//      offered only for a secret that is stored.
//   2. AN EXIT NOBODY HAS SEEN IS AN EM DASH, never an address and never 0.0.0.0.
//   3. A CAPPED PROXY SAYS WHY on its card, and it cannot be picked for a new copy.
//   4. A SERVICE THAT CANNOT RUN BEHIND A PROXY IS DISABLED, with the reason.
//   5. THE FORM'S VALUES: a blank secret is left out (blank keeps the stored one),
//      a typed one is sent as typed, everything else trimmed.
//   6. USER TEXT IS ESCAPED.
//   7. A MISSING TUNNEL IMAGE IS SAID, not hidden.
//   8. A CAPPED PROXY'S COPIES OFFER NO LIVE START.
//   9. THE EDITOR SAYS AN EDIT REACHES A COPY ON ITS NEXT START.
//  10. THE SECTION LINKS TO THE PUBLISHED PROXIES PAGE, not to a repo path.
//  11. A FLEET REDRAW NEVER OVERWRITES ANOTHER VIEW, and keeps the open editor's draft.
//  12. A SERVICE WHOSE TERMS FORBID A PROXY SHOWS ITS OWNER TICK, AND DEPLOY SENDS ONLY
//      THE CHOSEN SERVICE'S CHECKED TICKS.
//  13. AN ISOLATED COPY: EACH TICK SAYS WHAT IT LOWERS, A UDP SERVICE SAYS ONLY A
//      TAILSCALE EXIT NODE CARRIES IT, A COPY ADDED WITH A CAPABILITY OR THE TUN DEVICE
//      IS BADGED "reduced isolation" AND OFFERS WITHDRAW, AND A TRIPPED COPY SAYS ITS
//      WATCHDOG STOPPED IT.
//  14. A PROXY THAT IS GONE STAYS THE ROUTE BOX'S CHOICE, picked or recorded, marked as
//      not available, and a deploy with it runs nothing: never from this computer's own IP.
//
//   node scripts/proxies_check.mjs      # against ./.harness-build

// DI-11 needs a zone that is not UTC, so a time left in UTC shows.
process.env.TZ = "Europe/Madrid";
import { chosenAcks, routeChoice, routeChoiceSection, runRouteDeploy } from "../.harness-build/render/route.js";
import { capText, fleetRedrawIsCurrent, formatGB, keepsLiveProxyEditor, PROXIES_DOCS_URL, proxyValuesFrom, renderProxiesSection, renderProxyCard, renderProxyEditor } from "../.harness-build/render/proxies.js";

let failures = 0;
let checks = 0;
function check(name, condition, detail = "") {
  checks++;
  if (condition) return;
  failures++;
  console.error(`FAIL  ${name}${detail ? `\n      ${detail}` : ""}`);
}

const cap = { enabled: true, capBytes: 10e9, thresholdPct: 90, resetDay: 5, usedBytes: 2.5e9, periodStart: "2026-11-01", cappedAt: "", capReason: "" };
const proxy = {
  id: 3, name: "Gate <b>x</b>", kind: "socks5", host: "gate.example.net", port: 7000, exitNode: "", loginServer: "", rotating: true,
  secrets: { username: true, password: true, auth_key: false },
  cap, lastExitIp: "", lastCountry: "", lastCheckedAt: "", lastTest: null,
  copies: [
    { slug: "earner", name: "Earner", status: "running", tunnelStatus: "running", exitIp: "203.0.113.7", exitCountry: "NL", stoppedByCap: false },
    { slug: "other", name: "Other", status: "exited", tunnelStatus: "exited", exitIp: "", exitCountry: "", stoppedByCap: true },
  ],
  // A value that must never be printed, as if a backend bug sent it.
  password: "LEAKED-PASSWORD", username: "LEAKED-USER",
};

// 1. Secrets.
const card = renderProxyCard(proxy);
const editor = renderProxyEditor(proxy);
for (const [name, html] of [["card", card], ["editor", editor]]) {
  check(`${name} never prints the password`, !html.includes("LEAKED-PASSWORD"));
  check(`${name} never prints the user`, !html.includes("LEAKED-USER"));
}
const pwBox = editor.match(/<input data-proxy-field="password"[^>]*>/)?.[0] || "";
check("the password box is a password box", pwBox.includes('type="password"'), pwBox);
check("the password box is empty", pwBox.includes('value=""'), pwBox);
check("a stored password says blank keeps it", pwBox.includes("leave blank to keep it"), pwBox);
check("a stored password says a new host or port needs it again", pwBox.includes("unless the host or port changes"), pwBox);
check("a stored password can be removed", editor.includes('data-proxy-field="clear_password"'));
check("an auth key that is not stored offers no remove box", !editor.includes('data-proxy-field="clear_auth_key"'));
check("the card says which secrets are stored", card.includes("password stored") && card.includes("username stored"), card);

// 2. Unknown exit.
check("an exit nobody saw is an em dash", card.includes("Exit &mdash;"), card);
check("a copy with no exit is an em dash", card.includes("exit &mdash;"), card);
check("a seen exit shows with its country", card.includes("203.0.113.7 (NL)"));

// 3. Cap.
check("cap text", capText(proxy) === "2.5 GB of 10.0 GB used, stops at 90%, resets on day 5", capText(proxy));
check("no cap", capText({ ...proxy, cap: { ...cap, enabled: false } }) === "No traffic cap");
check("a copy the cap stopped says so", card.includes("stopped by the cap"));
const capped = { ...proxy, cap: { ...cap, cappedAt: "2026-11-04T10:00:00Z", capReason: "Gate reached 90% of its 10 GB cap on 2026-11-04" } };
check("a capped proxy says why", renderProxyCard(capped).includes("Stopped: Gate reached 90% of its 10 GB cap on 2026-11-04."));
const state = {
  proxies: [capped, { ...proxy, id: 4, name: "Open", copies: [] }],
  candidates: [
    { slug: "earner", name: "Earner", refusal: "" },
    { slug: "mysterium", name: "Mysterium", refusal: "Mysterium needs a device on the host, which a proxied copy does not get." },
  ],
  tunnelImage: "drumsergio/cashpilot-tunnel:1.66.0", tunnelImageError: "",
};
const section = renderProxiesSection(state, null);
check("a capped proxy cannot be picked", /<option value="3"[^>]* disabled>/.test(section), section);
check("an open proxy can be picked", /<option value="4"[^>]*>/.test(section) && !/<option value="4"[^>]* disabled>/.test(section), section);
const editedSection = renderProxiesSection({ ...state, proxies: [capped, { ...proxy, id: 4, name: "Open", host: "other.example.net", copies: [] }] }, null);
const sigBefore = section.match(/<option value="4"[^>]*data-draft-sig="([^"]+)"/)?.[1] || "";
const sigAfter = editedSection.match(/<option value="4"[^>]*data-draft-sig="([^"]+)"/)?.[1] || "";
check("editing a proxy's endpoint changes its option route signature", sigBefore !== "" && sigAfter !== "" && sigBefore !== sigAfter, `${sigBefore} vs ${sigAfter}`);

// 4. Refusals.
check("a refused service is disabled", /<option value="mysterium" disabled>/.test(section));
check("with its reason", section.includes("needs a device on the host"));
check("an allowed service is offered", /<option value="earner" >/.test(section));

// 5. Values.
const values = proxyValuesFrom({ name: "  Gate ", password: "", username: " spaced user ", auth_key: "", port: " 7000 ", clear_password: "true" });
check("a blank password is left out", !("password" in values), JSON.stringify(values));
check("a typed secret is sent as typed", values.username === " spaced user ", JSON.stringify(values));
check("other fields are trimmed", values.name === "Gate" && values.port === "7000", JSON.stringify(values));
check("clear flags pass", values.clear_password === "true");

// 6. Escaping.
check("names are escaped", card.includes("Gate &lt;b&gt;x&lt;/b&gt;") && !card.includes("<b>x</b>"));

// 7. Tunnel image.
const noImage = renderProxiesSection({ ...state, tunnelImage: "", tunnelImageError: "This build has no tunnel image pinned yet" }, null);
check("a missing tunnel image is said", noImage.includes("This build has no tunnel image pinned yet"));
check("formatGB", formatGB(150e9) === "150 GB" && formatGB(0) === "0.0 GB");
check("an empty state still renders", renderProxiesSection({ proxies: [], candidates: [], tunnelImage: "", tunnelImageError: "" }, "new").includes("Add a proxy"));

// 8. A capped proxy refuses every start, so its stopped copies offer no live Start.
const cappedCard = renderProxyCard({ ...proxy, cap: { ...cap, cappedAt: "2026-11-05T00:00:00Z", capReason: "Gate reached 90%" } });
check("a capped proxy's copy has no live Start", !cappedCard.includes('data-proxy-copy-start="3"'), cappedCard);
check("its Start is disabled", /<button[^>]*disabled[^>]*>Start<\/button>/.test(cappedCard), cappedCard);
check("an open proxy's stopped copy can be started", card.includes('data-proxy-copy-start="3"'), card);

// 9. An edit says when it reaches copies that exist.
check("the editor of a proxy with copies says edits apply on the next start", editor.includes("next time it starts"), editor);
check("the add form says nothing about copies", !renderProxyEditor(null).includes("next time it starts"));

// 10. The help link.
check("the help link is the published proxies page", PROXIES_DOCS_URL === "https://geiserx.github.io/CashPilot/proxies/", String(PROXIES_DOCS_URL));
const helpSection = renderProxiesSection({ proxies: [], candidates: [], tunnelImage: "x", tunnelImageError: "" }, null);
check("the section opens it through a data-url button", helpSection.includes(`data-url="${PROXIES_DOCS_URL}"`), helpSection);

// 11. Redraws.
check("a redraw still on Fleet and the newest writes the page", fleetRedrawIsCurrent(4, 4, "fleet"));
check("a redraw after the owner opened another view is dropped", !fleetRedrawIsCurrent(4, 4, "catalog"));
check("a redraw a newer one overtook is dropped", !fleetRedrawIsCurrent(3, 4, "fleet"));
const editorId = (html) => (html.match(/data-proxy-editor="([^"]*)"/) || [])[1];
const sectionState = { proxies: [proxy], candidates: [], tunnelImage: "x", tunnelImageError: "" };
const editId = editorId(renderProxiesSection(sectionState, proxy));
const addId = editorId(renderProxiesSection(sectionState, "new"));
const closedId = editorId(renderProxiesSection(sectionState, null));
check("the edit form carries the proxy id", editId === "3", String(editId));
check("the add form carries id 0", addId === "0", String(addId));
check("a redraw of the open Edit form keeps the typed values", keepsLiveProxyEditor(editId, editId));
check("a redraw of the open Add form keeps the typed values", keepsLiveProxyEditor(addId, addId));
check("opening another proxy's editor drops the old draft", !keepsLiveProxyEditor(addId, editId));
check("a closed editor brings nothing back", !keepsLiveProxyEditor(editId, closedId));

for (const status of [{ kind: "busy", text: "Deploying through Gate..." }, { kind: "ok", text: "Honeygain is running through Gate." },
  { kind: "failed", text: "Gate could not start Honeygain." }]) {
  const redrawn = renderProxiesSection(state, null, status);
  check(`a Fleet redraw shows the ${status.kind} deploy result by Run a copy`,
    /data-proxy-run-deploy[\s\S]*data-proxy-deploy-status/.test(redrawn)
      && redrawn.includes(`data-deploy-notice="${status.kind}"`) && redrawn.includes(status.text));
}

// 12. The owner tick.
{
  const risky = renderProxiesSection({ ...state, candidates: [...state.candidates, { slug: "honeygain", name: "Honeygain", refusal: "", needs: ["account_risk"] }] }, null);
  check("RULE 12: the tick is offered", /<input type="checkbox" data-proxy-ack-for="honeygain" name="proxy-ack:honeygain:account_risk" value="account_risk">/.test(risky), risky);
  check("RULE 12: it says the account may be suspended", risky.includes("Your Honeygain account may be suspended"), risky);
  check("RULE 12: a service with no needs gets no tick", !section.includes("data-proxy-ack-for"));
  const ticks = [
    { checked: true, slug: "honeygain", value: "account_risk" },
    { checked: true, slug: "other", value: "account_risk" },
  ];
  check("RULE 12: deploy sends the chosen service's tick", JSON.stringify(chosenAcks(ticks, "honeygain")) === '["account_risk"]');
  check("RULE 12: and no tick of another service", chosenAcks(ticks, "earner").length === 0);
  check("RULE 12: an unchecked tick is not sent", chosenAcks([{ checked: false, slug: "honeygain", value: "account_risk" }], "honeygain").length === 0);
}

// 13. Isolated copies.
{
  const mysterium = { slug: "mysterium", name: "Mysterium", refusal: "", needs: ["net_admin", "tun_device", "no_inbound"], udp: true };
  const bitping = { slug: "bitping", name: "Bitping", refusal: "", needs: ["net_raw"], udp: false };
  const form = renderProxiesSection({ ...state, candidates: [mysterium, bitping] }, null);
  for (const [key, words] of [["net_admin", "It holds NET_ADMIN"], ["tun_device", "this computer&#039;s /dev/net/tun"], ["no_inbound", "nobody can reach it"], ["net_raw", "It holds NET_RAW"]]) {
    const label = form.match(new RegExp(`<label[^>]*><input type="checkbox" data-proxy-ack-for="([a-z]+)" name="proxy-ack:\\1:${key}" value="${key}">[^<]*</label>`))?.[0] || "";
    check(`RULE 13: the ${key} tick is offered in its own words`, label.includes(words), label || form);
  }
  check("RULE 13: no tick shows its bare key", !/value="(net_admin|net_raw|tun_device|no_inbound)"> (net_admin|net_raw|tun_device|no_inbound)</.test(form), form);
  check("RULE 13: a UDP service says only a Tailscale exit node carries it", /data-proxy-udp-for="mysterium">Mysterium: It needs UDP, so only a Tailscale exit node can carry it/.test(form), form);
  check("RULE 13: a service with no UDP says nothing of it", !form.includes('data-proxy-udp-for="bitping"'), form);

  const copy = (extra) => renderProxyCard({ ...proxy, copies: [{ slug: "bitping", name: "Bitping", status: "running", tunnelStatus: "running", exitIp: "203.0.113.7", exitCountry: "NL", stoppedByCap: false, ...extra }] });
  const reduced = copy({ reduced: ["net_raw"] });
  check("RULE 13: a copy with a capability is badged", reduced.includes(">reduced isolation</span>"), reduced);
  check("RULE 13: the badge says what it holds and how to take it back", /title="It holds NET_RAW[^"]*Withdraw removes this copy/.test(reduced), reduced);
  check("RULE 13: its remove button says Withdraw", /data-proxy-copy-remove="3" data-slug="bitping">Withdraw</.test(reduced), reduced);
  const plain = copy({ reduced: [] });
  check("RULE 13: a copy with no such tick has no badge and a Remove button", !plain.includes("reduced isolation") && /data-proxy-copy-remove="3" data-slug="bitping">Remove</.test(plain), plain);
  check("RULE 13: a copy from an older backend (no field) has no badge", !copy({}).includes("reduced isolation"));
  const tripped = copy({ status: "exited", tunnelStatus: "exited", tripped: true });
  check("RULE 13: a tripped copy says its watchdog stopped it", tripped.includes("The watchdog of its tunnel stopped it") && tripped.includes("It stays stopped until you start it."), tripped);
  check("RULE 13: a tripped copy offers Start", tripped.includes('data-proxy-copy-start="3"'), tripped);
  check("RULE 13: a copy that is not tripped says nothing of a watchdog", !plain.includes("watchdog"));
}

// DI-11: a proxy test's time showed as the raw UTC stamp "…T18:07:23Z" while
// the Logs panel shows local time. It now uses the same local clock, with the
// day because the test may be from another day.
{
  const failedCard = renderProxyCard({ ...proxy, lastTest: { ok: false, at: "2025-12-15T18:07:23Z", error: "The tunnel did not reach the proxy" } });
  check("DI-11: a failed test's time is local (Madrid 19:07:23), not the UTC stamp",
    failedCard.includes("Last test failed 2025-12-15 19:07:23: The tunnel did not reach the proxy") && !failedCard.includes("T18:07:23Z"),
    failedCard.match(/Last test[^<]*/)?.[0]);
  const passedCard = renderProxyCard({ ...proxy, lastTest: { ok: true, at: "2025-12-15T18:07:23Z", error: "" } });
  check("DI-11: a passed test's time is local too",
    passedCard.includes("Last test passed 2025-12-15 19:07:23.") && !passedCard.includes("T18:07:23Z"),
    passedCard.match(/Last test[^<]*/)?.[0]);
  // The tunnel's log line quoted in the error carries its own UTC stamp. It is
  // shown on the same local clock, so the two times on the line agree.
  const tunnelCard = renderProxyCard({ ...proxy, lastTest: { ok: false, at: "2025-12-15T18:07:23Z",
    error: "Tunnel log: [2025-12-15T18:06:50Z ERROR tun2proxy] #0 TCP 10.255.255.1:59120 -> 1.1.1.1:53 error \"Connection refused (os error 111)\"" } });
  const tunnelLine = tunnelCard.match(/Last test[^<]*/)?.[0] ?? "";
  check("a failed test's quoted tunnel log shows its time on the same local clock",
    tunnelLine.includes("Last test failed 2025-12-15 19:07:23:") && tunnelLine.includes("[2025-12-15 19:06:50 ERROR tun2proxy]") && !/\d{2}:\d{2}:\d{2}Z/.test(tunnelLine),
    tunnelLine);
  // Only whole, real stamps change: a stamp run into a word, or a date that does
  // not exist (JavaScript rolls February 30 over to March 2), stays as written.
  for (const [label, raw] of [["a stamp run into a word", "2025-12-15T18:06:50Zebra"], ["a date that does not exist", "2025-02-30T18:06:50Z"]]) {
    const card = renderProxyCard({ ...proxy, lastTest: { ok: false, at: "2025-12-15T18:07:23Z", error: `Tunnel log: [${raw}] refused` } });
    const line = card.match(/Last test[^<]*/)?.[0] ?? "";
    check(`a failed test's quoted text keeps ${label} as written`, line.includes(`[${raw}] refused`), line);
  }
  // A whole stamp followed by ordinary punctuation is still a time, and changes.
  for (const [raw, shown] of [["2025-12-15T18:06:50Z: refused", "2025-12-15 19:06:50: refused"], ["2025-12-15T18:06:50Z. Retrying", "2025-12-15 19:06:50. Retrying"]]) {
    const card = renderProxyCard({ ...proxy, lastTest: { ok: false, at: "2025-12-15T18:07:23Z", error: `Tunnel log: ${raw}` } });
    const line = card.match(/Last test[^<]*/)?.[0] ?? "";
    check(`a failed test's quoted "${raw}" shows on the local clock`, line.includes(shown), line);
  }
}

// 14. A proxy that is gone.
{
  const service = { slug: "earner", name: "Earner" };
  const state = (over) => ({ proxies: [{ id: 8, name: "Other", exitIp: "", country: "" }], refusals: {}, recorded: {}, running: {}, proxiedOnly: false, ...over });
  // The value a browser reads from the box: the selected option's, else the first one's.
  const chosen = (html) => (/<option value="([^"]*)" selected>/.exec(html) ?? /<option value="([^"]*)"/.exec(html))?.[1];
  const label = "Proxy 7 is not available on this computer";
  // It never offers the own IP by name, also when only a proxy may be used.
  const refusal = "CashPilotClub can’t use proxy 7, so nothing was deployed. Check your proxies in Fleet or choose another route.";
  const cases = [
    ["picked, another proxy is left", state(), 7],
    ["picked, the list is empty", state({ proxies: [] }), 7],
    ["picked, the list is null", state({ proxies: null }), 7],
    ["recorded, another proxy is left", state({ recorded: { earner: 7 } }), undefined],
    ["recorded, the list is empty", state({ proxies: [], recorded: { earner: 7 } }), undefined],
  ];
  for (const [name, base, draft] of cases) {
    for (const proxiedOnly of [false, true]) {
      const where = `${name}${proxiedOnly ? ", proxied only" : ""}`;
      const route = { ...base, proxiedOnly };
      const html = routeChoiceSection(service, route, draft);
      check(`a gone proxy stays selected and marked: ${where}`, chosen(html) === "7" && html.includes(`>${label}</option>`), html);
      check(`the own-IP choice is offered unless proxied only: ${where}`, html.includes('<option value="">') === !proxiedOnly, html);
      const ran = [];
      const out = await runRouteDeploy("earner", routeChoice(chosen(html)), null, null, route, {
        confirm: () => { ran.push("confirm"); return true; },
        ask: async () => { ran.push("ask"); return "yes"; },
        routed: async (id) => { ran.push(`routed ${id}`); return {}; },
        direct: async () => { ran.push("direct"); return {}; },
      });
      check(`a deploy with a gone proxy runs nothing and says why: ${where}`, out.kind === "refused" && out.message === refusal && ran.length === 0, JSON.stringify([out, ran]));
    }
  }
  const there = routeChoiceSection(service, state(), 8);
  check("a proxy that is there is not marked", chosen(there) === "8" && !there.includes("not available"), there);
  const own = routeChoiceSection(service, state({ recorded: { earner: 7 } }), null);
  check("this computer's own IP, picked by the owner, stays the choice", chosen(own) === "" && !own.includes("not available"), own);
  check("with no proxy, no pick and no route there is no box", routeChoiceSection(service, state({ proxies: [] })) === "");
}

if (failures) {
  console.error(`\n${failures} of ${checks} proxies checks failed`);
  process.exit(1);
}
console.log(`proxies: ${checks} checks passed`);
