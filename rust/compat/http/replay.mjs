// Run each Rust replay process against the corresponding 4.0.7 recording.
import { strict as assert } from "node:assert";
import { spawnSync } from "node:child_process";
import { readFileSync, writeFileSync, mkdtempSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { tmpdir } from "node:os";
import { gunzipSync } from "node:zlib";
import { canonical, digest } from "./wire.mjs";
import { frame } from "./frame.mjs";

export const counts = {
  assets:59, control:727, earnings:40, heartbeat:35, income:34, metadata:297,
  notifications:19, pages:49, payout:37, preferences:42, server:102, settings:171,
  "storage-status":23, worker:229,
};

const resource = path => readFileSync(new URL(path,import.meta.url));
const metadata = JSON.parse(resource("../metadata-http/inputs.json"));
const typed = new Set(["heartbeat","preferences","payout","earnings","notifications","worker"]);
const routes = resource("routes.jsonl").toString().trim().split("\n").map(line => {
  const [name] = Object.keys(JSON.parse(line));
  const pattern = name.split(/(\{[^}]+\})/).map(piece => {
    if (piece.startsWith("{")) return piece.includes(":path}") ? ".+" : "[^/]+";
    return piece.replace(/[.*+?^${}()|[\]\\]/g,"\\$&");
  }).join("");
  return {name,pattern:new RegExp("^"+pattern+"$"),params:name.split("{").length};
}).sort((a,b)=>a.params-b.params);

export function recordings(name) {
  const batches = JSON.parse(gunzipSync(resource("recordings/"+name+".json.gz")));
  assert.equal(batches.reduce((n,b)=>n+JSON.parse(b.expected).length,0), counts[name]);
  return batches;
}

function operations(suite,input) {
  if (suite === "settings") return input.flatMap(s=>s.steps);
  if (suite === "metadata") return input.flatMap(s=>s.steps.map(step=>{
    const [method,path] = metadata[s.group].requests[step.request];
    return {method,path};
  }));
  if (suite === "heartbeat") return input.requests.map(()=>({method:"POST",path:"/api/workers/heartbeat"}));
  if (suite === "earnings") return input.requests.map(path=>({path}));
  return input.requests ?? input;
}

function route(suite,request) {
  if (suite === "pages") return null;
  const side = suite === "worker" ? "worker" : "server";
  const key = side+" "+(request.method ?? "GET")+" "+request.path.split("?")[0];
  if (["server GET /docs","server GET /openapi.json","server GET /i18n/unknown.txt","server HEAD /i18n/unknown.txt"].includes(key)) return null;
  const found = routes.find(item=>item.pattern.test(key));
  assert(found,"unknown route "+key);
  return found.name;
}

function asset(reply) {
  const [status,type,body,headers] = reply;
  assert.equal(reply.length,4);
  assert(body.every(n=>Number.isInteger(n)&&n>=0&&n<=255));
  let bytes = Buffer.from(body);
  if (headers["content-encoding"] === "gzip") {
    assert.equal(headers["content-length"],String(bytes.length));
    delete headers["content-length"];
    bytes = gunzipSync(bytes);
  } else if (status === 304) {
    assert.equal(headers["content-length"] ?? "0","0");
    delete headers["content-length"];
  }
  return [status,type,digest(bytes),headers];
}

function normalize(suite,request,reply,recorded) {
  if (suite === "assets") return asset(reply);
  if (suite === "pages") {
    if (reply !== recorded && reply[0] === 200) {
      assert.equal(typeof reply[4],"string");
      reply[4]=frame(reply[4]);
    }
    return reply;
  }
  if (suite === "worker") {
    const title = recorded.body?.requiredTitle;
    if (title && reply !== recorded) {
      assert.equal(typeof reply.body,"string");
      assert(reply.body.includes(title),"missing worker API title");
      reply.body = {requiredTitle:title};
    }
    return reply;
  }
  if (suite === "income") return reply;
  const expected = recorded[2];
  if (reply !== recorded) assert.equal(typeof reply[2],"string");
  if (expected?.sha256) {
    if (typeof reply[2] === "string") reply[2]=digest(reply[2]);
  } else if (expected?.json) {
    if (typeof reply[2] === "string") reply[2]={json:digest(canonical(reply[2]))};
  } else if (reply[1] === "application/json" && reply[2] && !(suite === "control" && request.group === "assets")) {
    if (request.addedReaders && reply !== recorded) {
      const rows=JSON.parse(reply[2]);
      for (const slug of request.addedReaders) assert(rows.some(row=>row.slug===slug),"missing reader "+slug);
      reply[2]=JSON.stringify(rows.filter(row=>!request.addedReaders.includes(row.slug)));
    }
    reply[2]=canonical(reply[2],typed.has(suite));
  }
  return reply;
}

export function check(suite,batch,output,stats) {
  const requests=operations(suite,JSON.parse(batch.input));
  // Worker bodies and heartbeat receipts are nested directly in the wire array.
  // Preserve their integer and decimal forms when passing through JSON.stringify.
  function replies(raw) {
    const preserve = suite==="worker" || suite==="heartbeat";
    if (!preserve) return JSON.parse(raw);
    canonical(raw,true);
    return JSON.parse(raw, (key,v,ctx)=>typeof v==="number" ? JSON.rawJSON(ctx.source) : v);
  }
  const expected=replies(batch.expected);
  const actual=replies(output);
  assert(Array.isArray(actual));
  assert.equal(actual.length,requests.length,suite+" reply count");
  assert.equal(actual.length,expected.length,suite+" recording count");
  for (const [index,reply] of actual.entries()) {
    const request=requests[index];
    const op=route(suite,request);
    const status=Number(JSON.stringify(reply.status ?? reply[0]));
    const want=expected[index];
    assert.equal(status,Number(JSON.stringify(want.status ?? want[0])),suite+" status differs at "+index);
    const a=normalize(suite,request,reply,want);
    const b=normalize(suite,request,want,want);
    // Do not print response bodies (some are entire service catalogs).
    assert(canonical(JSON.stringify(a),true)===canonical(JSON.stringify(b),true),suite+" reply "+index+" differs for "+op);
    if (!op) continue;
    const row=stats.get(op) ?? {count:0,success:false};
    row.count++;
    row.success ||= status>=200 && status<300;
    stats.set(op,row);
  }
}

export function prepare(suite,batch,reference) {
  if (suite!=="control" && suite!=="server") return batch.input;
  const requests=JSON.parse(batch.input, (key,v,ctx)=>typeof v==="number" ? JSON.rawJSON(ctx.source) : v);
  for (const request of requests) {
    delete request.addedReaders;
    const catalogs=request.fixture?.readCatalogs;
    const assets=request.fixture?.readAssets;
    if (catalogs) request.fixture={catalogs:Object.fromEntries(catalogs.map(code=>{
      assert(["en","es","ar","fr"].includes(code));
      return [code,JSON.parse(readFileSync(join(reference,"app/i18n",code+".json")))];
    }))};
    if (assets) request.fixture={assets:Object.fromEntries(assets.map(name=>{
      assert(["favicon.svg","js/i18n.js","js/app.js","css/style.css"].includes(name));
      return [name,readFileSync(join(reference,"app/static",name),"utf8")];
    }))};
  }
  return JSON.stringify(requests);
}

function execute(suite,batch) {
  const binName = ["server","heartbeat","income","notifications","preferences","payout","earnings"].includes(suite) ? suite+"-http" : suite;
  const program = suite==="worker" ? "examples/replay" : "cashpilot-"+binName+"-replay";
  const source = resolve("../reference");
  const args = batch.args.map(name=>{
    switch(name) {
      case "--resources": case "--deployment-services": return name;
      case "ref/app": return join(source,"app");
      case "ref/services": return join(source,"services");
      case "catalog-reference/services": return resolve("../catalog-reference/services");
      default: throw new Error("unexpected replay argument");
    }
  });
  const dir=mkdtempSync(join(tmpdir(),"cashpilot-replay-"));
  try {
    const result=spawnSync(resolve("target/debug",program),args,{
      cwd:dir,env:{HOME:dir,TMPDIR:dir,TZ:"UTC",LC_ALL:"C"},
      timeout:90000,maxBuffer:32*1024*1024,input:prepare(suite,batch,source),
    });
    if (result.error) throw result.error;
    assert.equal(result.status,0,program+" failed");
    return new TextDecoder("utf-8",{fatal:true}).decode(result.stdout);
  } finally { rmSync(dir,{recursive:true,force:true}); }
}

export function lines(stats) {
  return [...stats].sort().map(([key,{count,success}])=>
    key+" success="+Number(success)+" full="+Number(success)+" cases="+count+"/"+count+"\n").join("");
}

if (import.meta.main) {
  for (const suite of Object.keys(counts)) {
    const stats=new Map();
    for (const batch of recordings(suite)) check(suite,batch,execute(suite,batch),stats);
    if (suite!=="pages") writeFileSync(join(process.argv[2],suite+"-http.txt"),lines(stats));
    console.log(suite,counts[suite],"responses matched");
  }
}
