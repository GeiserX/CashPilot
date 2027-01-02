import { strict as assert } from "node:assert";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const read = path => readFileSync(new URL(path,import.meta.url),"utf8").trim();
export const inventory = new Set();
for (const line of read("../http/routes.jsonl").split("\n")) {
  const names=Object.keys(JSON.parse(line));
  assert.equal(names.length,1);
  assert(/^(server|worker) /.test(names[0]) && !inventory.has(names[0]),"invalid or repeated route");
  inventory.add(names[0]);
}

export const required = new Map(read("required.txt").split("\n\n").map(section=>{
  const [header,...names]=section.split("\n");
  assert(header.startsWith("# ") && names.length);
  return [header.slice(2),names];
}));

export function observations(lines,routes,expected) {
  const seen=[], success=new Set(), incomplete=new Set();
  for (const line of lines) {
    const match=/^((?:server|worker) [A-Z]+ \/\S*) success=([01]) full=([01])(?: cases=(\d+)\/(\d+))?$/.exec(line);
    if (!match) continue;
    const [,key,ok,full,n,total]=match;
    assert(routes.has(key),"unknown operation "+key);
    if (n!==undefined) {
      assert(Number(n)>0 && Number(n)<=Number(total),"invalid case count for "+key);
      if (Number(n)!==Number(total)) incomplete.add(key);
    }
    seen.push(key);
    if (ok==="1") success.add(key);
    if (full==="0") incomplete.add(key);
  }
  if (expected) assert.deepEqual(seen.sort(),[...expected].sort(),"missing or repeated operation");
  const complete=new Set([...success].filter(key=>!incomplete.has(key)));
  return [new Set(seen),success,complete];
}

export function markdown(routes,[seen,success,full]) {
  const lines=["## HTTP operation coverage","","| Side | Inventory | Matched path | Compared | Matched 2xx | Full |",
    "| --- | ---: | ---: | ---: | ---: | ---: |"];
  const gaps=[];
  for (const side of ["server","worker"]) {
    const keys=[...routes].filter(key=>key.startsWith(side+" ")).sort();
    const nums=[seen,success,full].map(set=>keys.filter(key=>set.has(key)).length);
    lines.push("| "+[side,keys.length,keys.length,...nums].join(" | ")+" |");
    gaps.push("","### "+side[0].toUpperCase()+side.slice(1)+" operations without full coverage","");
    if (nums[2]===keys.length) gaps.push("None.");
    for (const key of keys) {
      if (full.has(key)) continue;
      const reason=!seen.has(key)?"no comparison result":!success.has(key)?"no matched 2xx":"matched 2xx, incomplete comparison";
      gaps.push("- `"+key+"` — "+reason);
    }
  }
  lines.push("","Matched path counts dispatch checks. Full requires a matched 2xx and every reporting suite to match all recorded cases.");
  return [...lines,...gaps].join("\n");
}

export function report([flag,dir,...extra]) {
  assert(flag==="--inventory-passed" && dir && !extra.length,"run the route inventory before reporting");
  const all=[];
  for (const [suite,names] of required) {
    const lines=readFileSync(join(dir,suite+".txt"),"utf8").split(/\r?\n/);
    observations(lines,inventory,names);
    all.push(...lines);
  }
  return markdown(inventory,observations(all,inventory,[...required.values()].flat()));
}

if (import.meta.main) console.log(report(process.argv.slice(2)));
