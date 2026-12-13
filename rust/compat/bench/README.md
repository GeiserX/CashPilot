# Isolated server and worker benchmark

This job runs three smoke samples on same-repository PRs that change the benchmark. Manual runs collect 30 samples per variant. It contains no benchmark results. The baseline is
CashPilot `c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` for **both** images.
The runner checks that revision before it builds the unmodified `Dockerfile`
and `Dockerfile.worker`. A successful run measures a new, empty installation
with one monitor-only worker. It does not exercise deployments, managed
containers, production data or live providers.

## Run on GitHub Actions

1. Review the [manual workflow](../../../.github/workflows/compat-bench.yml)
   and the Dockerfiles at the pinned revision before running it.
2. After the workflow is on the default branch, use **Actions → CashPilot
   isolated startup benchmark → Run workflow** on a trusted reviewed ref.
   Use only the disposable GitHub-hosted Ubuntu x64 job in the workflow.
   Fork PRs and self-hosted runners are excluded. Checkout has
   read-only repository access with credential persistence disabled. Configure
   no secrets, registry logins, environments or service containers.
3. Read `bench-report.json` in the job summary or the final step log. The
   runner overwrites its local report atomically as work progresses. The
   last step also prints partial reports after failures. If checkout or
   cancellation prevents reporting, treat the entire run as missing.

For a comparison, append one or both arguments below to the existing
`python3` command in the reviewed workflow. Replace the example paths
with actual reviewed Dockerfiles relative to the reviewed repository root.
The build context is that root. No candidate paths are assumed by default.

```text
--candidate-server rust/Dockerfile --candidate-worker rust/Dockerfile.worker
```

An omitted role uses the pinned baseline image. For example, supplying only
`--candidate-worker` tests both workers against the same server. Both variants
run in the same job with alternating order across three rounds. Use the same
image contents and build profile intended for distribution. Candidates must
start normally, accept the existing CashPilot environment variables, use
writable `/data` owned by UID 1000, and support the HTTP contract below.
The relay requires JSON with a Content-Length of 1 byte to 1 MiB and accepts
responses up to 1 MiB. It does not emulate the server.

## Conditions and bounds

- Public build dependencies and base images require network access during
  builds. Only trusted Dockerfiles belong in this job. No push, release,
  provider setup, deployed services or host Docker socket mounts occur.
- Every repetition gets a new observer with Docker networking disabled.
  Server and worker join its loopback-only network namespace, each with
  separate 64 MiB tmpfs data. There are no host ports, bind mounts or
  shared application state. The pinned server image supplies Python for
  the observer. The observer process is outside the measured containers.
- The synthetic fleet value is a public fixture used only in this namespace.
  Worker IP discovery is off. Server background network checks cannot
  reach external addresses. No accounts, provider credentials or registration
  flow are needed. Application logging is disabled at Docker. The relay
  forwards the response to the worker and records only events, monotonic
  timestamps and HTTP codes.
- Each container gets 1 CPU, 512 MiB RAM with no extra swap and 128 PIDs.
  Each build has 600 s, each other Docker command 10 s. The observer has
  10 s to start. Each role gets a 30 s window, with worker readiness and
  heartbeat sharing that window. The script has a 50 min outer timeout,
  45 s termination grace and a 55 min job limit. On normal exit, errors
  and handled termination it attempts to remove its own containers, anonymous
  volumes and image tags. Forced cancellation and build cache rely on disposal
  of the fresh VM. No host-wide prune runs.

## Reading schema 1

| JSON field | Definition |
| --- | --- |
| `images[variant][role]` | Source commit, Dockerfile, local image ID and Docker image inspect `.Size` in bytes. One reading per build. Excludes registry compression and shared-layer disk savings as comparison metrics. |
| `samples[].server_ready_ms`, `worker_ready_ms` | From immediately before the corresponding `docker start` to first HTTP 200 with JSON `status=ok` from `GET /api/health` on 8080 or 8081. The observer retries after 50 ms with a 500 ms request timeout. |
| `samples[].first_accepted_heartbeat_ms` | From the same worker start to the relay reading the first real server HTTP 200 with JSON `status=ok` and a positive integer `worker_id` for `bench-worker` on `POST /api/workers/heartbeat`. The first enrollment counts. This does not prove later key confirmation or command delivery. |
| `samples[].server_rss_bytes`, `worker_rss_bytes` | Median of five sums of process RSS per container, sampled a second apart after 10 s settling once both endpoints and heartbeat succeed. Host `docker top -eo pid,rss` reports KiB, multiplied by 1024. Shared pages may count more than once. Raw values appear in `rss_readings_bytes`. |
| `summary[variant][metric]` | Observed and missing counts plus median across all repeats. An incomplete metric has a null median. |

Times use the same Linux monotonic clock across the runner and observer.
They include Docker start overhead, probe or relay overhead and scheduling
jitter. They exclude building and container creation. The server must be
ready before worker timing begins. Filesystems start empty but the host page
cache may be warm. Compare paired runs on the same runner and inspect the raw
samples before drawing conclusions. RSS measures early idle memory while
normal startup tasks may still be running.

Only a successful job with report `status=ok` and `repeats` successful samples per
variant is complete. A missing image or measurement is JSON `null`. A
`not_run` or `incomplete` sample cannot count as a success. Look at `error`
and optional `last_rejection_http` (0 for relay I/O or parse failure).
A failed or skipped measurement makes the run fail even if other metrics
are available. No threshold or improvement claim is inferred.
