import { test } from "node:test";
import { strict as assert } from "node:assert";
import { fixture,health,view,download } from "./listeners.mjs";

test("each health case rejects a changed status",()=>{
  assert.equal(fixture.health.length,30);
  for (const item of fixture.health) {
    const [status,headers,body,present]=item.expected;
    const response=[status,headers,present?JSON.stringify(body):""];
    health(item,response,0);
    assert.throws(()=>health(item,[599,...response.slice(1)],0),assert.AssertionError);
  }
});

test("a snapshot can age only by elapsed whole seconds",()=>{
  const item=fixture.health.find(x=>x.name==="worker/misses");
  const [status,headers,body]=item.expected;
  const response=[status,headers,JSON.stringify({...body,last_success_age:"661s"})];
  health(item,response,1);
  assert.throws(()=>health(item,response,0.99),assert.AssertionError);
});

test("demo replies compare the complete JSON and exact CSV bytes",()=>{
  for (const expected of Object.values(fixture.views)) {
    const [status,type,text]=expected;
    const headers={"content-type":type};
    view([status,headers,text],expected);
    assert.throws(()=>view([status,headers,"null"],expected),assert.AssertionError);
  }
  const {status,type,disposition,cache,body}=fixture.download;
  const headers={"content-type":type,"content-disposition":disposition,"cache-control":cache};
  download([status,headers,body]);
  assert.throws(()=>download([status,headers,body.slice(1)]),assert.AssertionError);
});
