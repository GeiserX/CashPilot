import { strict as assert } from "node:assert";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { readFileSync, mkdtempSync, rmSync } from "node:fs";
import { request } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { canonical } from "../http/wire.mjs";

export const fixture=JSON.parse(readFileSync(new URL("listeners.json",import.meta.url)));
const endpoint="http://127.0.0.1/";

async function ready(stdout) {
  let text="";
  for await (const chunk of stdout.iterator({destroyOnReturn:false})) {
    text+=chunk;
    assert(text.length<=128,"oversized readiness line");
    if (text.includes("\n")) {
      const match=/^http:\/\/127\.0\.0\.1:([1-9]\d{0,4})\/api\/health\n$/.exec(text);
      assert(match && Number(match[1])<=65535,"invalid readiness line");
      return Number(match[1]);
    }
  }
  throw new Error("no readiness line");
}

async function disposable(probe,check) {
  const cwd=mkdtempSync(join(tmpdir(),"cashpilot-listener-"));
  const env={HOME:cwd,TMPDIR:cwd,TZ:"UTC",LC_ALL:"C"};
  const args=["--disposable"];
  if (probe) {
    args.push("--state-json",JSON.stringify(probe.state));
    env.DOCKER_HOST="unix://"+join(cwd,"absent.sock");
    env.CASHPILOT_METRICS_ENABLED=String(probe.metrics);
    env.CASHPILOT_BASE_PATH_PROXIES=probe.metrics?"127.0.0.1":"";
  }
  const start=performance.now();
  const program=resolve("target/debug/cashpilot-"+(probe?.service ?? "server"));
  const child=spawn(program,args,{cwd,env,stdio:["ignore","pipe","ignore"]});
  const exit=once(child,"close");
  let timeout;
  try {
    const deadline=new Promise((_,reject)=>{
      timeout=setTimeout(()=>reject(new Error("listener timed out")),probe?10000:15000);
    });
    await Promise.race([
      ready(child.stdout).then(port=>check(port,start)),
      exit.then(()=>{throw new Error("listener stopped during replay");}),
      deadline,
    ]);
  } finally {
    clearTimeout(timeout);
    child.kill();
    let killed=false;
    const timer=setTimeout(()=>{killed=true;child.kill("SIGKILL");},3000);
    try { await exit; } finally {
      clearTimeout(timer);
      rmSync(cwd,{recursive:true,force:true});
    }
    assert(!killed,"listener ignored shutdown");
  }
}

function get(port,path,probe) {
  const headers=probe ? {Host:"127.0.0.1",...probe.headers} : {"Accept-Language":"en","Accept-Encoding":"identity"};
  return new Promise((accept,reject)=>{
    const req=request({host:"127.0.0.1",port,path,headers,agent:false,method:probe?.method ?? "GET",
      signal:AbortSignal.timeout(3000)},res=>{
      const chunks=[];
      let size=0;
      res.on("error",reject);
      res.on("data",chunk=>{
        size+=chunk.length;
        if (size>65536) res.destroy(new Error("oversized reply"));
        else chunks.push(chunk);
      });
      res.on("end",()=>{
        try {
          assert(res.complete,"incomplete HTTP response");
          if (!probe) assert(!res.headers["set-cookie"],"unexpected demo cookie");
          const body=new TextDecoder("utf-8",{fatal:true}).decode(Buffer.concat(chunks));
          accept([res.statusCode,res.headers,body]);
        } catch(error) { reject(error); }
      });
    });
    req.on("error",reject);
    req.end();
  });
}

export function health(probe,[status,headers,text],elapsed) {
  const selected={};
  for (const name of ["allow","content-type","x-frame-options"]) selected[name]=headers[name] ?? null;
  if (headers.location!==undefined) selected.location=new URL(headers.location,endpoint).href;
  const body=text ? JSON.parse(text) : null;
  const expected=probe.expected;
  assert.equal(expected[0],probe.status);
  for (const key of ["last_success_age","docker_unreachable_for"]) {
    const old=expected[2]?.[key];
    if (old===undefined) continue;
    const age=Number(old.slice(0,-1));
    for (let n=0;n<=Math.floor(elapsed);n++) {
      if (body?.[key]===String(age+n)+"s") body[key]=old;
    }
  }
  assert.deepEqual([status,selected,body,Boolean(text)],expected,probe.name);
}

async function runHealth() {
  const totals=new Map();
  assert.equal(fixture.health.length,30);
  for (const item of fixture.health) {
    assert(["server","worker"].includes(item.service));
    await disposable(item,async(port,start)=>{
      const response=await get(port,item.request.url,item.request);
      health(item,response,(performance.now()-start)/1000);
      if (!item.operation) return;
      const total=totals.get(item.operation) ?? {count:0,ok:false};
      total.count++;
      total.ok ||= response[0]>=200 && response[0]<300;
      totals.set(item.operation,total);
    });
  }
  for (const side of ["server","worker"]) {
    const op=side+" GET /api/health";
    const {ok,count}=totals.get(op);
    assert(ok,"no successful health probe for "+side);
    console.log(op+" success=1 full=1 cases="+count+"/"+count);
  }
}

export function download([status,headers,body]) {
  assert.deepEqual({status,type:headers["content-type"],disposition:headers["content-disposition"] ?? null,
    cache:headers["cache-control"] ?? null,body},fixture.download,"demo CSV response");
}

export function view([status,headers,body],[code,type,text]) {
  assert.equal(status,code);
  assert.equal(headers["content-type"],type);
  assert.equal(canonical(body),canonical(text));
}

async function demo(port) {
  assert.equal(Object.keys(fixture.views).length,4);
  for (const [path,expected] of Object.entries(fixture.views)) {
    view(await get(port,"/_demo"+path),expected);
  }
  download(await get(port,"/_demo"+fixture.path));
  for (const ordinary of ["/api/earnings","/api/earnings/",...Object.keys(fixture.views),fixture.path]) {
    const [status]=await get(port,ordinary);
    assert.equal(status,404,ordinary);
  }
}

if (import.meta.main) {
  if (process.argv[2]==="health") await runHealth();
  else if (process.argv[2]==="demo") await disposable(null,demo);
  else throw new Error("expected health or demo");
}
