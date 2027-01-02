import { strict as assert } from "node:assert";
import { test } from "node:test";
import { mkdtempSync, writeFileSync, rmSync, copyFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { inventory, required, observations, markdown, report } from "./report.mjs";

const names=[...required.values()].flat();
const result=name=>name+" success=1 full=1";
test("route manifest includes exactly five overlaps",()=>{
  assert.equal(inventory.size,222);
  assert.equal(names.length,200);
  assert.equal(new Set(names).size,195);
  assert(names.every(key=>inventory.has(key)));
  assert.deepEqual(new Set(names.filter((key,i)=>names.indexOf(key)!==i)),new Set([
    "server GET /static/{path:path}","server HEAD /static/{path:path}",
    "server GET /i18n/{locale}.js","server HEAD /i18n/{locale}.js","worker GET /api/health",
  ]));
});

test("dispatch, denials and partial HTML do not imply success",()=>{
  const routes=new Set(["server GET /","server GET /api/docs","worker GET /"]);
  const data=observations(["pages partial DOM checks","log server GET / success=1 full=1",
    "server GET / success=1 full=1 partial DOM","server GET /api/docs success=0 full=0 cases=4/4",
    "worker GET / success=1 full=1"],routes);
  const text=markdown(routes,data);
  assert(text.includes("| server | 2 | 2 | 1 | 0 | 0 |"));
  assert(text.includes("| worker | 1 | 1 | 1 | 1 | 1 |"));
  assert(text.includes("`server GET /` — no comparison result"));
  assert(text.includes("`server GET /api/docs` — no matched 2xx"));
  assert(!text.includes("`worker GET /`"));
});

test("both suites and every case must match for full credit",()=>{
  const key="worker GET /api/health";
  const ok=result(key)+" cases=1/1", denial=key+" success=0 full=0";
  for (const lines of [[ok,denial],[denial,ok],[result(key)+" cases=8/9"]]) {
    const data=observations(lines,inventory,lines.map(()=>key));
    assert.deepEqual(data,[new Set([key]),new Set([key]),new Set()]);
    assert(markdown(new Set([key]),data).includes("matched 2xx, incomplete"));
  }
});

test("invalid counts, unknown routes and replaced results fail",()=>{
  for (const line of ["server GET / success=1 full=1 cases=0/0","worker GET /unknown success=1 full=1",
    "server GET / success=1 full=1 cases=3/2"]) assert.throws(()=>observations([line],inventory));
  for (const key of ["server GET /api/docs","server GET /metrics","worker GET /api/health","server HEAD /static/{path:path}"]) {
    const copy=[...names];
    assert(copy.includes(key));
    copy[copy.indexOf(key)]="server GET /api/status";
    assert.throws(()=>observations(copy.map(result),inventory,names),/missing or repeated/);
  }
});

test("summary requires inventory confirmation and every suite's own file",()=>{
  const dir=mkdtempSync(join(tmpdir(),"route-report-"));
  const args=["--inventory-passed",dir];
  try {
    assert.throws(()=>report(args));
    for (const [suite,keys] of required) writeFileSync(join(dir,suite+".txt"),keys.map(result).join("\n"));
    assert.throws(()=>report([dir]));
    const text=report(args);
    assert(text.includes("| server | 177 | 177 | 150 | 150 | 150 |"));
    assert(text.includes("| worker | 45 | 45 | 45 | 45 | 45 |"));
    copyFileSync(join(dir,"control-http.txt"),join(dir,"assets-http.txt"));
    assert.throws(()=>report(args));
  } finally { rmSync(dir,{recursive:true,force:true}); }
});
