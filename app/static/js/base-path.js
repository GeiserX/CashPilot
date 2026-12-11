// The path prefix a trusted reverse proxy serves the dashboard under, such as
// Home Assistant's ingress (/api/hassio_ingress/<token>). The server names it
// in <meta name="cp-base"> (app/base_path.py) and writes it into every link it
// renders. This file does the same for the pages' own requests: CP_URL() for a
// path a script builds, and fetch() for every call from the app's root
// ('/api/...'). Empty on the dashboard's own address, where nothing changes.
(function () {
  'use strict';
  const meta = document.querySelector('meta[name="cp-base"]');
  const base = meta ? meta.content : '';

  function url(path) {
    if (!base || typeof path !== 'string') return path;
    // Only a path from the app's root: not a full URL, not a protocol-relative
    // "//host", and not one that already carries the prefix.
    if (!path.startsWith('/') || path.startsWith('//')) return path;
    if (path === base || path.startsWith(base + '/') || path.startsWith(base + '?') || path.startsWith(base + '#')) return path;
    return base + path;
  }

  window.CP_BASE = base;
  window.CP_URL = url;
  if (!base) return;
  const nativeFetch = window.fetch.bind(window);
  window.fetch = function (input, init) {
    return nativeFetch(typeof input === 'string' ? url(input) : input, init);
  };
})();
