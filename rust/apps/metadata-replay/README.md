# Metadata Tower replay

This binary runs six synthetic routers in process. It reads scenario names and
trusted roles from stdin and returns ordered HTTP response triples on stdout.
It embeds the shared [public inputs](../../compat/metadata-http/inputs.json)
at compile time. Rebuild it after changing those inputs.

See the [metadata differential](../../compat/metadata-http/README.md) for
the CLI, a replay example, source pin, fixture boundaries and known differences.
