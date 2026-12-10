// Populates "last verified <date>" stamps on the threat-model page from the
// CI-written verified.json published at the root of the docs site. Never
// fabricates a date: if the fetch fails or a control did not pass, the static
// fallback ("not yet verified") stays untouched.
(function () {
  function update() {
    var nodes = document.querySelectorAll("[data-verified-control]");
    if (!nodes.length) return;

    // Derive site root: handles /CashPilot/threat-model/ and /CashPilot/<lang>/threat-model/
    var path = window.location.pathname;
    var idx = path.indexOf("/threat-model/");
    var base = idx >= 0 ? path.slice(0, idx) : "";
    // Strip locale segment (/es, /pt-BR, /zh-Hans, etc.) if present.
    base = base.replace(/\/[a-z]{2,3}(?:-[A-Za-z]{2,4})?$/, "");
    var url = base + "/verified.json";

    fetch(url, { credentials: "omit" })
      .then(function (res) {
        if (!res.ok) throw new Error("HTTP " + res.status);
        return res.json();
      })
      .then(function (data) {
        if (!data || typeof data !== "object") return;
        nodes.forEach(function (el) {
          var key = el.getAttribute("data-verified-control");
          var entry = key && data[key];
          if (entry && entry.passed === true && typeof entry.verified_at === "string" && /^\d{4}-\d{2}-\d{2}$/.test(entry.verified_at)) {
            el.textContent = "last verified " + entry.verified_at;
          }
        });
      })
      .catch(function () {
        // Leave the static "not yet verified" text in place.
      });
  }

  // With navigation.instant the page changes without a reload, so this script
  // runs only once; document$ fires on the first page and on each change.
  if (window.document$ && window.document$.subscribe) {
    window.document$.subscribe(update);
  } else if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", update);
  } else {
    update();
  }
})();
