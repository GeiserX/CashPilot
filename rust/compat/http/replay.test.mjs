import { strict as assert } from "node:assert";
import { test } from "node:test";
import { canonical } from "./wire.mjs";
import { check, counts, recordings, runSuites } from "./replay.mjs";

test("decimal precision, numeric types, duplicate keys and array order",()=>{
  for (const [a,b] of [["1.23460000000000001","1.2346"],["1.0","1"],["1","true"],["1e1","10"],
    ["[1,2]","[2,1]"],["9007199254740992","9007199254740993"]]) {
    assert.notEqual(canonical(a,true),canonical(b,true));
  }
  assert.equal(canonical("1.23460",true),canonical("1.2346",true));
  assert.equal(canonical("1"),canonical("1.0"));
  assert.throws(()=>canonical('{"a":1,"a":2}'),/duplicate/);
});

for (const name of Object.keys(counts)) {
  test(name+" rejects a changed HTTP status and a missing reply",()=>{
    const [batch]=recordings(name);
    const replies=JSON.parse(batch.expected);
    const first=replies[0];
    if (Array.isArray(first)) first[0]=599;
    else first.status=599;
    assert.throws(()=>check(name,batch,JSON.stringify(replies),new Map()),/differs/);
    assert.throws(()=>check(name,batch,"[]",new Map()),/reply count/);
  });
}

// Choose a reply with its literal wire body, so the positive control can pass
// without rebuilding compressed assets, rendering HTML or loading a catalog.
function sample(name) {
  const [batch] = recordings(name);
  const replies = JSON.parse(batch.expected);
  const input = JSON.parse(batch.input);
  let index = 0;
  if (name === "worker") index = replies.findIndex(r => !r.body?.requiredTitle);
  if (name === "pages") index = replies.findIndex(r => r[2] && r[3]);
  if (name === "server") index = replies.findIndex((r,i) => typeof r[2] === "string" && !input[i].addedReaders);
  assert(index >= 0);
  let request;
  if (name === "metadata" || name === "settings") {
    request = [{...input[0], steps:input[0].steps.slice(0,1)}];
  } else if (Array.isArray(input)) {
    request = [input[index]];
  } else {
    request = {...input,requests:[input.requests[index]]};
  }
  const reply = replies[index];
  const one = {input:JSON.stringify(request),expected:JSON.stringify([reply])};
  const verify = r => check(name,one,JSON.stringify([r]),new Map());
  verify(reply);
  return {reply,verify};
}

for (const name of Object.keys(counts)) {
  test(name+" rejects a changed body and Content-Type independently",()=>{
    const {reply,verify} = sample(name);
    const body = Array.isArray(reply) ? (name === "pages" ? 4 : 2) : "body";
    const type = Array.isArray(reply) ? 1 : (name === "income" ? "type" : "content_type");
    const changed = structuredClone(reply);
    if (name === "assets") changed[body].push(0);
    else changed[body] = '{"unexpected":true}';
    assert.throws(()=>verify(changed),/differs/);
    reply[type] = "application/x-wrong";
    assert.throws(()=>verify(reply),/differs/);
  });
}

test("redirect destination, caching and download disposition are independent",()=>{
  for (const [name,field] of [["pages",2],["pages",3],["income","cache"],["income","disposition"]]) {
    const {reply,verify} = sample(name);
    reply[field] = "unexpected";
    assert.throws(()=>verify(reply),/differs/);
  }
});

test("a changed asset validator fails even with identical body bytes",()=>{
  const {reply,verify} = sample("assets");
  reply[3].etag = "unexpected";
  assert.throws(()=>verify(reply),/differs/);
});

test("earnings totals and month use exact decimal values, including an empty month", () => {
  const {reply,verify} = sample("earnings");
  const original = reply[2];
  assert.match(original, /"total":0,/);
  assert.match(original, /"month":0,/);
  for (const zero of ["0.0","-0.0"]) {
    reply[2] = original.replace('"total":0,','"total":'+zero+',').replace('"month":0,','"month":'+zero+',');
    verify(reply);
  }
  for (const value of ["false","null","1e-80"]) {
    reply[2] = original.replace('"month":0,','"month":'+value+',');
    assert.throws(() => verify(reply), /differs .*body\.month/);
  }
});

test("payout and earnings accept equivalent decimals but reject lost precision", () => {
  for (const name of ["earnings","payout"]) {
    const input = JSON.parse(recordings(name)[0].input);
    input.requests = input.requests.slice(0,1);
    const response = amount => JSON.stringify([[200,"application/json",'{"rows":[{"amount":'+amount+'}]}']]);
    const batch = {input:JSON.stringify(input),expected:response("1.2346")};
    const compare = value => check(name,batch,response(value),new Map());
    compare("1.234600");
    compare("12346e-4");
    assert.throws(() => compare("1.23460000000000001"), /differs .*body\.rows\[0\]\.amount/);
  }
});

test("one broken batch does not hide failures in later batches or suites", () => {
  const seen = [];
  const fail = name => {
    seen.push(name);
    throw new Error("broken batch");
  };
  assert.throws(() => runSuites(null,fail), /assets batch 0.*broken batch[\s\S]*worker batch 0.*broken batch/);
  assert.deepEqual(seen,Object.keys(counts).flatMap(name=>recordings(name).map(()=>name)));
});

test("two wrong replies identify both fields without printing their values", () => {
  const [batch] = recordings("earnings");
  const replies = JSON.parse(batch.expected);
  const summary = JSON.parse(replies[0][2]);
  summary.month = "unexpected text";
  replies[0][2] = JSON.stringify(summary);
  replies[1][1] = "unexpected MIME";
  const stats = new Map();
  assert.throws(() => check("earnings",batch,JSON.stringify(replies),stats), error => {
    assert.match(error.message, /reply 0 differs .*summary at body\.month/);
    assert.match(error.message, /reply 1 differs .*daily at type/);
    assert.doesNotMatch(error.message, /unexpected/);
    return true;
  });
  assert(!stats.has("server GET /api/earnings/summary"));
  assert(!stats.has("server GET /api/earnings/daily"));
});

test("heartbeat still distinguishes integer and decimal fields", () => {
  const [batch] = recordings("heartbeat");
  const input = JSON.parse(batch.input);
  input.requests = input.requests.slice(0,1);
  const reply = value => JSON.stringify([[200,"application/json",'{"amount":'+value+'}',null]]);
  const one = {input:JSON.stringify(input),expected:reply("0")};
  check("heartbeat",one,reply("0"),new Map());
  assert.throws(() => check("heartbeat",one,reply("0.0"),new Map()), /differs .*body\.amount/);
});

test("auto-claim checks both the refusal and the disable acknowledgement", () => {
  const [batch] = recordings("control");
  const input = JSON.parse(batch.input);
  const replies = JSON.parse(batch.expected);
  const indexes = input.flatMap((r,i) => r.method==="PUT" && r.path==="/api/claims/sample/auto" ? [i] : []);
  assert.equal(indexes.length,2);
  for (const index of indexes) {
    const request = input[index];
    const reply = replies[index];
    const enabled = JSON.parse(request.body).enabled;
    const one = {input:JSON.stringify([request]),expected:JSON.stringify([reply])};
    const verify = () => check("control",one,JSON.stringify([reply]),new Map());
    verify();
    const body = JSON.parse(reply[2]);
    if (enabled) {
      assert.equal(reply[0],409);
      body.detail += " changed";
    } else {
      assert.equal(reply[0],200);
      assert.deepEqual(body,{slug:"sample",auto:{enabled:false}});
      body.auto.enabled=true;
    }
    reply[2]=JSON.stringify(body);
    assert.throws(verify,enabled ? /body\.detail/ : /body\.auto\.enabled/);
  }
});
