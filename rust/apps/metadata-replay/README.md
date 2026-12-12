# Metadata Tower replay

Each scenario gets a fresh in-process [server application](../../crates/server-application/README.md)
with the `metadata` feature. Its six metadata groups share one router. The
group selects the allowed fixture and request names from the embedded
[public inputs](../../compat/metadata-http/inputs.json). Axum dispatches each
step by method and path. Steps share in-memory changes within a scenario.
The optional role supplies a fresh caller with UID 1 on each request.

The supporter `save` form carries only a boolean intent. The `save-named`,
`replace-unnamed` and `replace-stale` fixtures supply public candidates.
The `refused` fixture leaves the original profile intact on a failed save.

The binary reads scenarios from stdin and returns ordered HTTP response
triples on stdout. It accepts only named forms and opens no listener.
Rebuild after changing the public inputs. Application construction also
requires the shipped service catalog and web messages.

See the [metadata differential](../../compat/metadata-http/README.md) for
the CLI, a replay example, source pin, fixture boundaries and known differences.
