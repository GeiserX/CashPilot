# Offline listener checks

The 4.0.7 compatibility drivers at `93dda27bb` recorded the results in
[listeners.json](listeners.json) from the pinned `c3c833f4` ASGI application.
Both metrics settings matched the 177 server routes, 45 worker routes and
41 models in the HTTP inventory before recording.

Linux runs 30 probes against disposable Rust server and worker processes.
They cover healthy and degraded responses, trusted and untrusted ingress,
method restrictions and redirects. Worker snapshot ages may advance by
the number of whole seconds elapsed since process start.

The demo build serves four earnings views and an income CSV on loopback.
Seven ordinary paths must stay unavailable. The CSV comparison includes
the headers, ordering and original line endings.

Run from the Rust workspace with Node 26 on Linux.

```sh
node --test compat/runtime/listeners.test.mjs
cargo build --locked -p cashpilot-server -p cashpilot-worker
node compat/runtime/listeners.mjs health
cargo build --locked -p cashpilot-server --features demo
node compat/runtime/listeners.mjs demo
```
