# App store packages

The packages we submit to home-server app stores live here, so they are
versioned with the app they install. Nothing here is used at runtime, and
nothing here triggers a release.

| Folder | Store | Where it goes upstream |
|---|---|---|
| `casaos/CashPilot/` | CasaOS app store | `Apps/CashPilot/` in https://github.com/IceWhaleTech/CasaOS-AppStore |
| `runtipi/cashpilot/` | Runtipi app store | `apps/cashpilot/` in https://github.com/runtipi/runtipi-appstore |

Unraid Community Applications, the TrueNAS community train and Umbrel are not
here: the Unraid templates live in `unraid/` and, byte for byte, in
GeiserX/docker-templates under `drumsergio/`, the
TrueNAS app is maintained in https://github.com/truenas/apps under
`ix-dev/community/cashpilot`, and the Umbrel app lives in our community app
store, https://github.com/GeiserX/umbrel-app-store.

## Packages with local workers

- Pin an exact release tag, such as `1.72.1`, never `latest`. The stores'
  own update bots bump an exact tag; a floating tag leaves users unable to tell
  what they run.
- The UI and the worker carry the same tag. A UI and a worker on different
  versions is a support problem.
- `cashpilot-socket-proxy` mounts `/var/run/docker.sock` read-only. The worker
  reaches Docker through the proxy's filtered socket (`DOCKER_HOST`).
  `cashpilot-migrate` mounts the host socket read-write to move volumes and
  recreate containers before the proxy starts. In CasaOS, it then exits. In
  Runtipi, it sleeps with the socket still mounted because Runtipi treats an
  exited service as a stopped app. It runs with no network or added
  capabilities. Runtipi's copy carries `scale: ${CASHPILOT_MIGRATE_ON_UP:-1}`
  like the shipped compose files, so `CASHPILOT_MIGRATE_ON_UP=0` in the app's
  user config stops it once it has run. CasaOS's copy cannot: CasaOS would
  read the variable as empty. `scripts/socket_proxy_policy.py` writes the proxy's policy
  into these files along with the shipped compose files.
- The policy stays inline here (`configs.content`), while the shipped compose
  files read it from `cashpilot-socket-policy.yaml`. A CasaOS import takes the
  compose file alone, so it has nowhere to put a second file. Neither store
  needs the file form: both run their own Compose, never the host's (CasaOS
  0.4.5 and later build on Compose 2.23, and Runtipi's image ships a current
  one), and both read inline content. One file per app also keeps each store
  package to the files its store expects.
- CasaOS interpolates its file twice (on import, then again when Compose loads
  what it saved). So the CasaOS file writes each `$` in the policy as `$$$$`,
  and uses no `${VAR:-default}`: CasaOS turns an unset variable into an empty
  string, never the default.
- The worker's `/data` stays
  apart from the UI's `/data`, which holds the credential store and its key.
  `/fleet` is shared, because it holds only the enrolment key both sides need.

`tests/test_app_store_templates.py` checks these rules on every compose file
under this folder, and simulates the CasaOS install. `tests/test_socket_proxy.py`
holds the Runtipi file to the same proxy rules as the shipped compose files.

## Refreshing a package before a submission

1. Set both image tags to the newest release (https://github.com/GeiserX/CashPilot/releases).
2. CasaOS: update `version`, `update_at` and `release_notes` in the `x-casaos`
   block at the end of the file.
3. Runtipi: update `version` and `updated_at` (milliseconds since the epoch) in
   `config.json`, and add 1 to `tipi_version`, so existing installs see the update.
4. Run `uv run python scripts/socket_proxy_policy.py --check`, then
   `uv run pytest tests/test_app_store_templates.py tests/test_socket_proxy.py`.
5. Copy the folder into your fork of the store and open the pull request there.
