# Linux HTTP operation coverage

Run from `rust/` with Node 26. Create a new directory at
`$RUNNER_TEMP/http-results` for each Linux job. In Bash, enable
`set -o pipefail` and pipe each comparison through
`tee "$RUNNER_TEMP/http-results/<suite>.txt"`. Use the section names in
[required.txt](required.txt) and pass `-- --ignored --nocapture` to hosted
Rust tests. The report checks each file independently before combining
results. Shared keys must appear in both suites.

Run these commands after the comparisons succeed on the same revision.

```bash
set -e
node --test compat/http/replay.test.mjs compat/coverage/report.test.mjs
node compat/http/replay.mjs "$RUNNER_TEMP/http-results"
cargo test --locked -p cashpilot-application-replay --test inventory
node compat/coverage/report.mjs --inventory-passed "$RUNNER_TEMP/http-results" >> "$GITHUB_STEP_SUMMARY"
```

Keys use the side, method and literal template from [routes.jsonl](../http/routes.jsonl).
The report ignores unrelated output, timestamped logs and partial DOM summaries.
An unknown result key or missing required result fails the command before
it prints Markdown. Keep one entry per suite and operation in `required.txt`,
including denial-only comparisons. Four asset operations and worker health
each require two lines.

The table counts each operation once. Matched path means the router dispatched
the inventory probe. Compared means at least one result was recorded.
A matched 2xx requires `success=1` in any suite. Full also requires `full=1`
in every reporting suite and complete case counts where supplied. The lists
below the table explain every operation missing full coverage on each side.
