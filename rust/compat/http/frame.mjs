// Compare the common page frame only. A page never earns full body coverage.
import { strict as assert } from "node:assert";

function text(raw) {
  return raw.replace(/<[^>]*>/g, "").replace(/&(#x[\da-f]+|#\d+|amp|lt|gt|quot|apos|nbsp);/gi, (_, name) => {
    if (name.startsWith("#")) return String.fromCodePoint(Number(name.slice(1).replace(/^x/i, "0x")));
    return {amp:"&",lt:"<",gt:">",quot:'"',apos:"'",nbsp:" "}[name];
  }).replace(/\s+/gu, " ").trim();
}

export function frame(html) {
  const result = {documents:[],tabs:[],actions:[],badges:[],import_targets:[],import_headings:[]};
  let topbar = false, topnav = false;
  const source = html.replace(/<!--[\s\S]*?-->|<(script|style)\b[^>]*>[\s\S]*?<\/\1>/gi, "");
  const tokens = /<(\/?)(html|header|nav|a|span|section|h1|h2)\b((?:"[^"]*"|'[^']*'|[^'">])*)>/gi;
  for (const match of source.matchAll(tokens)) {
    const [, end, rawTag, raw] = match;
    const tag = rawTag.toLowerCase();
    const attrs = Object.fromEntries(Array.from(raw.matchAll(/([\w:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/g),
      ([,key,a,b,c]) => [key.toLowerCase(), text(a ?? b ?? c)]));
    const classes = new Set((attrs.class ?? "").split(/\s+/));
    if (tag === "header") topbar = !end && classes.has("topbar");
    if (tag === "nav") topnav = !end && classes.has("topnav");
    if (end) continue;
    if (tag === "html") result.documents.push([attrs.lang,attrs.dir,attrs["data-theme"]]);
    if (tag === "a") {
      const link = [attrs.href,classes.has("active")];
      if (topnav) result.tabs.push(link);
      if (classes.has("topbar-add")) result.actions.push(link);
    }
    if (tag === "span" && topbar && classes.has("badge")) {
      for (const role of ["owner","writer","viewer","reader"]) {
        if (classes.has("badge-" + role)) result.badges.push(role);
      }
    }
    if (tag === "section" && attrs.id === "set-import") result.import_targets.push(attrs["aria-labelledby"]);
    if (tag === "h1" || (tag === "h2" && attrs.id === "h-import")) {
      const start = match.index + match[0].length;
      const stop = source.indexOf("</" + tag + ">",start);
      assert(stop >= start, "missing end of heading");
      const heading = text(source.slice(start,stop));
      if (tag === "h1") result.heading ??= heading;
      else result.import_headings.push(heading);
    }
  }
  assert(result.heading, "missing page heading");
  return result;
}
