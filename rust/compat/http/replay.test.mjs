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
