// The docs site publishes the last complete report at its root. Never turn
// missing data into a zero or count an image that had no checkable packages.
(function () {
  const levels = ["CRITICAL", "HIGH", "MEDIUM", "LOW", "UNKNOWN"];

  function summarize(report) {
    if (report?.schema !== 1 || !Array.isArray(report.images) ||
        !report.images.length || report.image_count !== report.images.length ||
        !/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$/.test(report.scanned_at)) return;

    const totals = levels.map(() => 0);
    let checked = 0;
    for (const image of report.images) {
      if (image.error || typeof image.packages_found !== "boolean") return;
      if (!image.packages_found) continue;
      checked++;
      for (const [index, level] of levels.entries()) {
        const count = image.counts?.[level];
        if (!Number.isSafeInteger(count) || count < 0) return;
        totals[index] += count;
      }
    }
    const date = report.scanned_at.slice(0, 10);
    if (!checked) return date + " — No packages could be checked in any image.";
    const values = levels.map((level, i) => totals[i] + " " + level.toLowerCase());
    return date + " — Trivy checked packages in " + checked + " of " + report.image_count +
      " images. Findings by severity included " + values.join(", ") + ".";
  }

  async function update() {
    const node = document.getElementById("earner-image-summary");
    if (!node) return;
    const root = window.location.pathname.replace(/\/(?:[a-z]{2,3}(?:-[A-Za-z]{2,4})?\/)?ratings\/(?:index\.html)?$/, "");
    try {
      const response = await fetch(root + "/earner-image-scan.json", { credentials: "omit" });
      if (!response.ok) return;
      const text = summarize(await response.json());
      if (text) node.textContent = text;
    } catch {
      // The static message stays visible until a complete report is available.
    }
  }

  if (window.document$?.subscribe) window.document$.subscribe(update);
  else if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", update);
  else update();
})();
