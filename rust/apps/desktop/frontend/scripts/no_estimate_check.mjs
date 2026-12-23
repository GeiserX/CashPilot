#!/usr/bin/env node
// A catalog estimate can go stale. Changing its range or unit must not
// change the catalog or the service details, even when the service is running.

import assert from "node:assert/strict";
import { renderCatalogTable } from "../.harness-build/render/catalog.js";
import { serviceFacts } from "../.harness-build/render/details.js";

const service = {
  slug: "sample",
  name: "Sample provider",
  category: "bandwidth",
  platforms: ["docker"],
  cashout: { minAmount: 10, currency: "USD" },
};
const running = [{ slug: service.slug, status: "running" }];
const balance = { amount: 4, currency: "USD" };
const estimates = [
  { monthlyLow: 0, monthlyHigh: 5, currency: "USD", per: "device" },
  { monthlyLow: 12, monthlyHigh: 34, currency: "EUR", per: "node" },
];

function check(view, render, expectedContent) {
  const baseline = render(service);
  assert.ok(baseline.includes(expectedContent), view + " must show the fixture");
  for (const earnings of estimates) {
    assert.equal(render({ ...service, earnings }), baseline, view + " must ignore catalog estimates");
  }
}

check("Available services", (svc) => renderCatalogTable([svc], [], []), service.name);
check("Deployed services", (svc) => renderCatalogTable([svc], running, []), "Manage");
check("Service details", (svc) => serviceFacts(svc, balance), "10 USD");

console.log("Catalog and service details ignore monthly estimates");
