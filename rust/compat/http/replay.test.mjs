import { strict as assert } from "node:assert";
import { test } from "node:test";
import { canonical } from "./wire.mjs";
import { check, counts, recordings } from "./replay.mjs";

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
