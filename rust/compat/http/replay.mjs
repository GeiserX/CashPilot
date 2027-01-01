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
// The 4.0.7 earnings and payout drivers parsed both JSON number forms as
// Decimal. Heartbeat and worker compare numeric types too. Preferences and
// notifications reject fractional numbers.
const typed = new Set(["heartbeat","preferences","notifications","worker"]);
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

// Follow the tagged structure produced by canonical(). Report field names
// from the recording only, without echoing bodies or unexpected input.
function difference(expected, actual, path) {
  if (expected === actual) return null;
  if (!Array.isArray(expected) || !Array.isArray(actual) || expected[0] !== actual[0]) return path;
  const [kind, left] = expected;
  const right = actual[1];
  if (kind === "object") {
    const fields = new Map(right);
    for (const [name, value] of left) {
      const field = /^[a-zA-Z_][-a-zA-Z_0-9]*$/.test(name) ? "."+name : "[key]";
      const diff = difference(value, fields.get(name), path+field);
      if (diff) return diff;
    }
    return left.length === right.length ? null : path+" (extra field)";
  }
  if (kind === "array") {
    if (left.length !== right.length) return path+".length";
    for (const [index, value] of left.entries()) {
      const diff = difference(value, right[index], path+"["+index+"]");
      if (diff) return diff;
    }
    return null;
  }
  return left === right && expected[2] === actual[2] ? null : path;
}

function changedField(suite, expected, actual) {
  const tree = value => JSON.parse(canonical(JSON.stringify(value),true));
  if (!Array.isArray(expected) || !Array.isArray(actual)) {
    return difference(tree(expected),tree(actual),"reply");
  }
  const names = suite === "pages" ? ["status","type","location","cache","frame"] :
    ["status","type","body",suite === "heartbeat" ? "receipt" : "headers"];
  for (const [index, value] of expected.entries()) {
    if (index >= actual.length) return names[index] ?? "reply length";
    const other = actual[index];
    if (value === other) continue;
    // JSON bodies were already converted to tagged trees in normalize().
    if (index === 2 && expected[1] === "application/json" && typeof value === "string"
        && typeof other === "string" && value && other && suite !== "pages") {
      try {
        return difference(JSON.parse(value),JSON.parse(other),"body") ?? "body";
      } catch {
        return "body";
      }
    }
    const diff = difference(tree(value),tree(other),names[index] ?? "reply");
    if (diff) return diff;
  }
  return "reply length";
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
  const failures=[];
  for (const [index,reply] of actual.entries()) {
    const request=requests[index];
    const op=route(suite,request);
    const status=Number(JSON.stringify(reply.status ?? reply[0]));
    const want=expected[index];
    const label = suite+" reply "+index+" differs for "+(op ?? "uncredited route");
    if (status !== Number(JSON.stringify(want.status ?? want[0]))) {
      failures.push(label+" at status");
      continue;
    }
    try {
      const a=normalize(suite,request,reply,want);
      const b=normalize(suite,request,want,want);
      if (canonical(JSON.stringify(a),true)!==canonical(JSON.stringify(b),true)) {
        failures.push(label+" at "+changedField(suite,b,a));
        continue;
      }
    } catch (error) {
      // A parser error can include an excerpt of the response.
      failures.push(label+" at body ("+error.name+")");
      continue;
    }
    if (!op) continue;
    const row=stats.get(op) ?? {count:0,success:false};
    row.count++;
    row.success ||= status>=200 && status<300;
    stats.set(op,row);
  }
  if (failures.length) throw new Error(failures.join("\n"));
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
    if (result.status !== 0) {
      const tail = result.stderr.toString("utf8").trim().split("\n").slice(-3).join("\n").slice(-512);
      throw new Error(program+" failed ("+(result.signal ?? result.status)+")\n"+tail);
    }
    return new TextDecoder("utf-8",{fatal:true}).decode(result.stdout);
  } finally { rmSync(dir,{recursive:true,force:true}); }
}

export function lines(stats) {
  return [...stats].sort().map(([key,{count,success}])=>
    key+" success="+Number(success)+" full="+Number(success)+" cases="+count+"/"+count+"\n").join("");
}

export function runSuites(directory, run = execute) {
  const failures = [];
  for (const suite of Object.keys(counts)) {
    const stats = new Map();
    const before = failures.length;
    try {
      for (const [index,batch] of recordings(suite).entries()) {
        try {
          check(suite,batch,run(suite,batch),stats);
        } catch (error) {
          failures.push(suite+" batch "+index+" — "+error.message);
        }
      }
      if (failures.length !== before) continue;
      if (suite!=="pages") writeFileSync(join(directory,suite+"-http.txt"),lines(stats));
      console.log(suite,counts[suite],"responses matched");
    } catch (error) {
      failures.push(suite+" — "+error.message);
    }
  }
  if (failures.length) throw new Error(failures.join("\n"));
}

if (import.meta.main) runSuites(process.argv[2]);
