# Threat model

This page says what CashPilotClub protects, who it protects it from, and where the boundaries are. Each control links to the code that enforces it. The links point at a fixed commit, so you can read the exact lines. The [security defaults](security-defaults.md) page has the full detail of each control. This page is the map.

## Assets

| Asset | Where it lives | Why it matters |
|---|---|---|
| Provider logins, API keys and tokens | The UI's database, `/data/cashpilot.db`, encrypted | Most of these accounts hold money |
| The encryption key | `/data/.fernet_key`, or a file you name with `CASHPILOT_ENCRYPTION_KEY_FILE` | It decrypts every stored login |
| Wallets and node identities | Earner volumes, such as Mysterium's keystore and Storj's identity | No provider keeps a copy, so a lost one is gone |
| The host | Every machine that runs a worker | The Docker API is root on that machine |
| Your home network | The LAN, the router, your tailnet, cloud metadata | Earners carry strangers' traffic through your IP |
| The owner account | The UI | It can deploy, delete and read every login |
| Your earnings data | The UI's database and `/metrics` | Balances, box names and LAN addresses are private |

## Adversaries

1. A hostile earner image. The images in the catalog are third-party and mostly closed-source. One of them can be malicious, or a provider can push a bad build under the same tag.
2. A buyer of your bandwidth. Bandwidth-sharing services sell your IP to their customers. That traffic must reach the internet and nothing else.
3. Someone who reaches the dashboard or the worker's API. A person on your LAN, or on the internet if you publish a port.
4. A compromised worker. A bug in the worker, or an attacker who holds a worker's key.
5. A compromised UI. A bug in the dashboard, or a stolen session.
6. A dead or hostile proxy. A proxy that you route a copy through can stop, or can try to reach your LAN.

## Trust boundaries

The diagram shows one host that runs the UI and a worker, as the Docker Compose install does. The numbers on the arrows are the boundaries in the table under it.

```mermaid
flowchart TB
  BR["Your browser"]
  subgraph HOST["The host"]
    UI["CashPilotClub UI"]
    DATA[("/data: database, key")]
    W["Worker"]
    P["Socket proxy"]
    MIG["One-shot migration"]
    D["Docker engine (root)"]
    subgraph FENCE["Fenced earner networks"]
      E["Earner containers"]
    end
  end
  NET["Internet"]
  LAN["LAN, host, tailnet, metadata"]
  PX["Your proxy"]
  BR -->|"1: sign-in and actions"| UI
  UI <-->|"encrypted logins"| DATA
  UI -->|"2: commands, worker key"| W
  W -->|"2: heartbeats"| UI
  UI -->|"balance reads"| NET
  W -->|"3: filtered API calls"| P
  P -->|"3: allowed calls only"| D
  MIG -->|"raw socket, at compose up"| D
  D -->|"4: hardened containers"| E
  E -->|"5: earner traffic"| NET
  E -.->|"5: dropped by the fence"| LAN
  E -->|"6: proxied copy, via tunnel"| PX
```

| Boundary | Between | What crosses it |
|---|---|---|
| 1 | Your browser and the UI | Sign-in, every page and every action |
| 2 | The UI and each worker | Deploy, stop and remove commands, and heartbeats |
| 3 | The worker and Docker | Every Docker API call, through the socket proxy |
| 4 | An earner and the host kernel | System calls, capabilities, devices, host folders |
| 5 | An earner and the network | Every packet an earner sends |
| 6 | A proxied copy and its proxy | Every packet of that copy, through a tunnel sidecar, or through a gate for an isolated copy |

## Threats and controls

### 1. Browser to UI

| Threat | Control | Enforced in |
|---|---|---|
| The dashboard is reachable from other machines | The compose file publishes the UI on `127.0.0.1` only. You must set `CASHPILOT_BIND_ADDR` to open it | [docker-compose.yml][compose-bind] |
| The first person to open `/register` takes the owner account | The first account needs a one-time setup token. The UI prints it to its own log, so only someone with access to the host can read it | [app/setup_token.py][setup-token], [app/deps.py][first-run] |
| Password guessing | Passwords are stored as bcrypt hashes. Sign-in stops for 5 minutes after 5 attempts at one account from one IP, or 30 attempts from one IP | [app/auth.py][bcrypt], [app/login_rate_limit.py][rate-limit] |
| Session theft through a script on the page | The session cookie is `HttpOnly` and `SameSite=Lax`. It is `Secure` when `CASHPILOT_BASE_URL` starts with `https`, when a trusted proxy (`CASHPILOT_TRUSTED_PROXY`) sends `X-Forwarded-Proto: https`, or when `CASHPILOT_SECURE_COOKIE` is on | [app/auth.py][cookie] |
| Another site on the same host sends actions with your cookie | The UI refuses a state-changing request whose `Sec-Fetch-Site` or `Origin` is not its own | [app/main.py][same-origin] |
| A stolen session or the admin API key empties a wallet | Actions that cannot be undone, such as deleting a wallet volume or showing a seed, ask for the owner's password again. An API key can never give it | [app/deps.py][step-up] |
| Device IDs leak to people who should not see them | Alerts and logs for anyone but the owner show only the last four characters of an EarnApp or ProxyRack device ID | [app/notify.py][mask] |
| `/metrics` shows balances and box names | Metrics are off by default. With `CASHPILOT_METRICS_TOKEN` set, they need a bearer token | [app/metrics.py][metrics] |

### 2. UI to worker

| Threat | Control | Enforced in |
|---|---|---|
| Anyone with the shared key commands every worker | The shared key only enrolls a worker. The UI then gives each worker its own key, and the worker refuses the shared key once its own key is confirmed | [app/worker_api.py][worker-key] |
| A setup command with a one-time token is copied somewhere it should not be | Only the token's SHA-256 is stored. A token enrols one new client id, once, within an hour, and never an id that already has a worker. The owner can revoke an unused token. The dashboard never sends the shared key to a server a token enrolled, and the shared key cannot fetch that server's key | [app/enrollment.py][enroll], [app/database.py][enroll-claim] |
| The worker's API is reachable from the network | The default compose file does not publish the worker's port. The fleet and worker files publish it on `127.0.0.1` only | [docker-compose.yml][compose-expose], [docker-compose.worker.yml][worker-bind] |
| A worker URL makes the UI call cloud metadata or a loopback service (SSRF) | The UI blocks metadata, loopback and link-local addresses. It resolves the name once, checks the address, and connects to that address | [app/worker_proxy.py][ssrf] |
| A key travels in clear text over the internet | The UI and the worker send a key over plain HTTP only to a private address or a private name. The check reads the URL's host and does no DNS lookup, so a name under `.local`, `.lan`, `.home.arpa`, `.internal` or `.ts.net` passes even if it resolves to a public address | [app/cleartext.py][cleartext] |
| Secrets in request URLs end up in the log | A log filter removes bot tokens, webhook tokens, URL passwords and API keys from every logged URL | [app/log_redaction.py][log-redaction] |

### 3. Worker to Docker

| Threat | Control | Enforced in |
|---|---|---|
| Whoever holds the Docker socket is root on the host | With the shipped compose files the worker has no socket. A proxy, sockguard, pinned by digest, holds the socket, has no network, and serves the worker a filtered socket. The proxy's filtering is the control. Its `:ro` mount is not, because a read-only bind of a Unix socket still allows the full Docker API | [docker-compose.yml][compose-proxy] |
| A compromised worker starts a privileged container or binds `/` | The proxy reads every request body. It refuses privileged mode, host PID, IPC and user namespaces, capabilities and devices outside a short list, and any host folder you did not list | [docker-compose.yml][compose-policy] |
| A compromised worker touches the UI or your other containers | The proxy stamps an owner label on everything the worker creates, and refuses the worker everything without that label | [app/socket_policy.py][owner-label] |
| A compromised worker reads the encryption key | The worker does not mount the UI's `/data`. A test fails if the two volumes are merged | [docker-compose.yml][compose-volumes] |
| An image update widens the proxy's rules | The rules live in your compose file, never in an image. A test fails when a catalog change needs a rule the policy lacks, or when the policy gets looser | [scripts/socket_proxy_policy.py][policy-script], [tests/test_socket_proxy.py][policy-test] |

### 4. Earner to host

| Threat | Control | Enforced in |
|---|---|---|
| An earner uses kernel features it does not need | Every capability is dropped. Only the ones its catalog entry declares come back. `no-new-privileges` and a process limit are always set, and privileged mode is fixed to off | [app/orchestrator.py][hardening] |
| A deploy request asks for privileged mode or a host device | The worker refuses privileged mode. It refuses any device that the service's own catalog entry does not declare | [app/worker_api.py][privileged] |
| A deploy binds `/etc`, `/var/run` or another system folder | System folders are blocked. You can open a specific service folder, never a whole root | [app/worker_api.py][volume-roots] |
| An earner takes the GPU on a host whose default runtime is `nvidia` | Every container without a catalog GPU grant gets `NVIDIA_VISIBLE_DEVICES=void` | [app/gpu.py][gpu-void] |
| A custom image you add gets extra rights | A custom service can carry no ports, capabilities, devices, network mode or privileged mode | [app/custom_services.py][custom] |
| An earner's password shows in `docker inspect` | On a new install, and on an upgraded one once switched in Settings, the worker keeps most catalog passwords out of Docker's container config (`CASHPILOT_EARNER_SECRETS` overrides it) | [app/secret_env.py][secret-env] |
| A deploy or delete destroys a wallet or node identity | The worker refuses to delete a critical volume without an approval the UI signs after the owner's password check | [app/worker_api.py][critical] |
| A provider pushes a broken build under the same tag | The daily image update watches each new container for 2 minutes. If it stops, restarts, turns unhealthy or logs a known failure, the worker starts the old container again, and tells you if that fails too. This does not catch a malicious build that keeps running. Images pinned by digest move only with a CashPilotClub release | [app/image_updates.py][image-updates] |

### 5. Earner to network

| Threat | Control | Enforced in |
|---|---|---|
| An earner, or a customer of the provider, reaches your LAN, router or other devices | New Docker installs put earners on `cashpilot-isolated`, behind a firewall table that drops the private ranges, Tailscale's range, link-local and the host itself | [app/lan_fence.py][fence] |
| The firewall table goes missing after a reboot or a flush | The internet route (the masquerade) lives in the same table as the drops. Without the table the earners go offline, not onto the LAN. Three exceptions apply until the worker writes the table again: the host itself stays reachable, a masquerade rule of the host's own that covers the bridge lets earners out unfiltered, and one-way UDP to a LAN device still leaves ([isolation](isolation.md#lan-isolation-by-default)) | [app/lan_fence.py][fence-closed] |
| An earner reaches cloud metadata on a VPS | `169.254.0.0/16` is one of the dropped ranges | [app/lan_fence.py][fence] |

### 6. Proxied copy to proxy

| Threat | Control | Enforced in |
|---|---|---|
| The proxy dies and the copy earns from your own IP | A copy without `NET_ADMIN`, `NET_RAW` or a device shares the network of a tunnel sidecar whose firewall drops every packet by default. It lets out only the tunnel and the connection to the proxy. If the tunnel stops, traffic stops | [tunnel/cp-tunnel][tunnel-fw] |
| A copy that holds `NET_ADMIN`, `NET_RAW` or a device such as `/dev/net/tun` (Mysterium, Bitping) rewrites its own firewall or sends raw packets past it | That copy never shares a sidecar's namespace. It runs in `cp-inner`, on an internal Docker network whose only route is a gate. The gate is a sidecar that forwards the copy's traffic into the tunnel and nowhere else, from a firewall in its own namespace ([isolated copies](proxies.md#copies-that-need-net_admin-or-net_raw)) | [app/proxy_tunnel.py][tunnel-isolation], [tunnel/cp-tunnel][tunnel-gate], [tunnel/cp-inner][tunnel-inner] |
| Traffic through the tunnel reaches your LAN or tailnet | The sidecar drops private, Tailscale and link-local destinations on the tunnel too | [tunnel/cp-tunnel][tunnel-deny] |
| The tunnel sidecar itself has too many rights | It drops every capability except `NET_ADMIN`, has a read-only root, `no-new-privileges` and a process limit | [app/proxy_tunnel.py][tunnel-container] |
| The proxy password shows in labels or `docker inspect` | The worker writes the proxy settings into a file in the sidecar, under `/run/cashpilot-secret`, never into its environment | [app/proxy_tunnel.py][tunnel-secret] |

## Limits

We list the gaps so that you can decide with all the facts. The details are in [security defaults](security-defaults.md#docker-socket-proxy).

- The socket proxy compares bind paths as text. Since sockguard 2.4.10 it binds a listed host path only as itself, so a symlink planted in a listed folder leads nowhere. With both `CASHPILOT_COMPOSE_DIR` and `CASHPILOT_PROXY_BIND_MOUNTS` unset, no host folder can be bound.

- Nested listed paths are refused at the worker's start. When one listed path sits inside another, counting `CASHPILOT_COMPOSE_DIR` as listed, a compromised worker could replace the inner one with a symlink through a container that binds the outer one, and reach the host's `/`. So a worker behind the proxy does not start with such a list, or with an entry that is `/`, holds the socket, or is a system folder ([app/orchestrator.py][bind-list], `tests/test_bind_list_guard.py`). It checks its own copy of the list, which the shipped compose files share with the proxy; on Unraid the two template fields must match.
- The raw socket still reaches a few places. The one-shot `cashpilot-migrate` holds it as root, with no network and every capability dropped, each time `docker compose up` runs. It starts before the proxy and exits ([docker-compose.yml][compose-migrate]). Once its log ends in *Migration complete*, `CASHPILOT_MIGRATE_ON_UP=0` in `.env` stops Compose starting it ([security defaults](security-defaults.md)). The TrueNAS app and the Cosmos listing do not ship the proxy yet, so there the worker gets the raw socket. So does an Unraid worker installed before the proxy template ([app stores](app-stores.md)).
- A compromised worker controls its own earners. It can stop them, read their logs and environment, and delete their volumes, including the critical ones, through Docker directly.
- A compromised worker can start a container on host networking with `NET_ADMIN`. That container can change the host's network settings and take an earner off the fence. The owner label does not stop it, because the LAN fence's own helper needs the same rights.
- Fixed in v3.5.0: an isolated copy could send DNS lookups from the box's own IP. This happened on Docker engines before 25.0.5 (23.0.11 on the 23 line), when the host's own resolver was a loopback address, such as a Pi-hole on `127.0.0.1`. This is moby [CVE-2024-29018](https://github.com/moby/moby/security/advisories/GHSA-mq39-4gv4-mvpx). The fix ([961bd59](https://github.com/GeiserX/CashPilot/commit/961bd598a69b4d30b2ef0e3c5fea44beb2462d81)) gives the copy's tunnel its own resolver and drops other traffic to Docker's resolver ([proxied copies](proxies.md#copies-that-need-net_admin-or-net_raw)). An isolated copy made before v3.5.0 gets the fix when the worker replaces its tunnel.
- The UI and a worker on one host share that host. For a stronger boundary, run the UI on a machine with no worker ([fleet](fleet.md)).
- The encryption key sits beside the database by default. A leaked database file alone does not reveal the stored logins, but it shows your earnings data. Moving the key out protects copies of the data folder, such as backups. A compromised UI reads the key in both cases, because the UI loads it to decrypt the logins ([encryption key](encryption-key.md)).
- UI to worker traffic is plain HTTP by default. Keep it on your LAN or in a VPN. Neither side sends its key over plain HTTP to a public address, but the check trusts private names such as `.lan` without a DNS lookup.
- Earners share the host kernel. A kernel bug in an earner reaches the host. gVisor or the Secure VM closes this, and both are opt-in ([security layers](security-layers.md)).
- Root on the host reads everything. No control here protects against someone who is already root on a box.
- On a new install, image updates are set to **Update automatically** ([image updates](image-updates.md)). A custom service, or a catalog app whose image you replaced with your own, on a tag such as `latest` then runs the publisher's next build within a day: the daily check installs it, with the same fence and limits, unless it [leaves that app to you](image-updates.md#when-an-app-is-not-updated-by-itself). The form warns you when you add a custom service with no tag or the `latest` tag. A catalog earner on its catalog image is pinned by digest, so a push to the publisher's tag never reaches it: only a CashPilotClub release moves their pins.
- The provider sees your traffic and your IP. CashPilotClub cannot change what a provider does with the connection it rents.

## Tests

- `tests/test_socket_proxy.py` checks the proxy policy against the catalog and fails when it gets looser. `scripts/socket_proxy_live_test.sh` runs the real proxy against a real Docker daemon. Each refused call passes when sent to the raw socket, which proves the refusal is the proxy's.
- `tests/test_lan_fence.py` checks the firewall table. [Test your isolation](isolation-check.md) runs the same probes from the dashboard, on your own box.
- `tests/test_proxy_tunnel.py` and `tests/test_proxy_tunnel_real_docker.py` check the tunnel. `scripts/proxy_leak_test.sh` checks that a dead proxy stops the copy, and `scripts/vpn_leak_test.sh` that a dead WireGuard server does.
- `tests/test_setup_token.py`, `tests/test_cleartext_refusal.py`, `tests/test_custom_services.py`, `tests/test_secret_env.py` and `tests/test_image_updates.py` cover the other rows.
- `tests/test_beads_batch_69.py` fails if the worker's volume and the UI's `/data` are merged.

### Last verified by CI

Each row below reads its date from `/verified.json`. CI writes that file each time it publishes this site from `main` (on every docs change and once a day), after it runs the control's tests. A control counts as verified only when every one of its tests ran and passed. If the file is missing, or a test failed or was skipped, the cell shows `not yet verified`.

| Control | Tests run | Status |
|---|---|---|
| Socket proxy and no privileged mode | `tests/test_socket_proxy.py` (worker has no socket, proxy pinned and read-only, shipped policy, each policy check can fail), `tests/test_worker_api_coverage.py` (`test_privileged_rejected`) | <span data-verified-control="socket_proxy">not yet verified</span> |
| LAN fence on new installs | `tests/test_lan_fence.py` (`TestTheRuleset`, `TestModes`, `TestDeploys`) | <span data-verified-control="lan_fence">not yet verified</span> |
| Minimum capabilities and earner hardening | `tests/test_worker_resources.py` (`TestDeployRawHardening`, `TestCapabilitiesArePerSlug`, `TestPidsLimitParsing`) | <span data-verified-control="min_capabilities">not yet verified</span> |
| Deployable catalogue images pinned by digest | `tests/test_catalog_image_pins.py`, `tests/test_main_deploy_routes.py` (dead and broken entries refused) | <span data-verified-control="digest_pinning">not yet verified</span> |
| Logins encrypted at rest (Fernet) | `tests/test_secure_defaults.py` (`TestConfigCiphertext`), `tests/test_database.py`, `tests/test_deployed_spec.py`, `tests/test_beads_batch_20.py` (stored rows are ciphertext), `tests/test_encryption_key.py` (key handling) | <span data-verified-control="encrypted_logins">not yet verified</span> |

To report a gap, see [SECURITY.md](https://github.com/GeiserX/CashPilot/blob/main/SECURITY.md). Do not open a public issue.

[compose-bind]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L42-L43
[compose-expose]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L209-L210
[worker-bind]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.worker.yml#L136
[compose-proxy]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L139-L179
[compose-migrate]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L97-L128
[compose-policy]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L322-L344
[compose-volumes]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L214-L231
[setup-token]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/setup_token.py#L51
[first-run]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/deps.py#L177-L190
[bcrypt]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/auth.py#L104-L109
[rate-limit]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/login_rate_limit.py#L28-L38
[cookie]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/auth.py#L215-L222
[same-origin]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/main.py#L3568-L3600
[step-up]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/deps.py#L198-L215
[mask]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/notify.py#L67-L95
[metrics]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/metrics.py#L280-L286
[worker-key]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/worker_api.py#L374-L390
[enroll]: https://github.com/GeiserX/CashPilot/blob/main/app/enrollment.py
[enroll-claim]: https://github.com/GeiserX/CashPilot/blob/main/app/database.py
[ssrf]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/worker_proxy.py#L42-L43
[cleartext]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/cleartext.py#L56-L90
[log-redaction]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/log_redaction.py#L188
[owner-label]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/socket_policy.py#L59-L62
[policy-script]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/scripts/socket_proxy_policy.py
[policy-test]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/tests/test_socket_proxy.py
[hardening]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/orchestrator.py#L1713-L1730
[privileged]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/worker_api.py#L2149-L2160
[volume-roots]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/worker_api.py#L1744-L1760
[gpu-void]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/gpu.py#L54
[custom]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/custom_services.py#L9-L15
[bind-list]: https://github.com/GeiserX/CashPilot/blob/main/app/orchestrator.py
[secret-env]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/secret_env.py#L1-L25
[critical]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/worker_api.py#L3304-L3326
[image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[fence]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/lan_fence.py#L106-L116
[fence-closed]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/lan_fence.py#L19-L27
[tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/tunnel/cp-tunnel#L15-L52
[tunnel-deny]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/tunnel/cp-tunnel#L138-L150
[tunnel-isolation]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/proxy_tunnel.py#L916-L919
[tunnel-gate]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/tunnel/cp-tunnel#L202-L226
[tunnel-inner]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/tunnel/cp-inner#L1-L15
[tunnel-container]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/proxy_tunnel.py#L757-L764
[tunnel-secret]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/proxy_tunnel.py#L103
