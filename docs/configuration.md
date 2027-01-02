# Configuration reference

Every `CASHPILOT_*` setting, what reads it, and, where a file can also supply
the value, **which one wins**.

That last column is the reason this page exists. Two settings look identical
from the outside (a secret, supplied by an environment variable or by a file
under `/data`) and resolve in *opposite* directions. Each behaviour is
defensible on its own; together they are impossible to guess.

!!! warning "The precedence is not uniform, and the differences are deliberate"

    - **Credential-encryption key**: the **file wins**. Switching keys would make
      every stored credential unreadable, so `CASHPILOT_ENCRYPTION_KEY_FILE` beats `/data/.fernet_key`,
      which beats `CASHPILOT_ENCRYPTION_KEY`, and CashPilotClub logs loudly when they
      differ. A key that decrypts none of the stored credentials stops the start.
    - **Session-signing key**: the **environment wins**. Sessions are cheap to
      invalidate, so `CASHPILOT_SECRET_KEY` takes precedence and the file is only
      a fallback.

    If you set an environment variable and nothing changed, this is why.

## UI

| Variable | Default | What it does | Precedence |
|---|---|---|---|
| `CASHPILOT_SECRET_KEY` | generated | Signs session cookies. | **Env wins**, then `/data/.secret_key`, then a generated key that is persisted. A known-placeholder value is ignored. |
| `CASHPILOT_ENCRYPTION_KEY_FILE` | unset | Path to a file that holds the Fernet key for credentials at rest, kept outside the data folder (a Docker secret or a file a secret manager writes). See [Encryption key outside the data folder](encryption-key.md). | **Wins over everything.** A missing or broken file stops the start; CashPilotClub never falls back. |
| `CASHPILOT_ENCRYPTION_KEY` | generated | Fernet key for credentials at rest. | **File wins.** `CASHPILOT_ENCRYPTION_KEY_FILE`, then an existing `/data/.fernet_key`, beat this. The env key is used only when neither exists, and it is never written into `/data`. |
| `CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS` | `false` | `true` lets the UI start on a key that decrypts none of the stored credentials, for when the old key is really lost. Enter the credentials again, then remove it. | - |
| `CASHPILOT_ALLOW_EPHEMERAL_KEY` | `false` | `true` starts the server when it cannot store its encryption key. This needs a working database with an account and no stored credentials. The server then saves no provider credentials. It does not replace a writable `/data`. | - |
| `CASHPILOT_API_KEY` | from `/fleet` | Shared **enrolment** key. Not an ongoing credential, and it reads nothing: every dashboard API route answers it with 403. Tiles, widgets and scripts use `CASHPILOT_READONLY_API_KEY`. See [Fleet](fleet.md). | Env, else `/fleet/.fleet_key`, else generated there. |
| `CASHPILOT_ADMIN_API_KEY` | unset | Bearer token for API access without a session. Grants **owner**: it can deploy, stop and remove containers and read stored credentials. The server does not start when two of `CASHPILOT_API_KEY`, `CASHPILOT_ADMIN_API_KEY` and `CASHPILOT_READONLY_API_KEY` have the same value. | - |
| `CASHPILOT_READONLY_API_KEY` | unset | Bearer token for **reporting only**. Accepted on a small allowlist of GET endpoints (earnings summary and breakdown, fleet summary, health scores, deployed services) and refused everywhere else, including on endpoints added in the future. Use this for a dashboard tile, a Grafana panel or Home Assistant sensors rather than handing them a key that controls containers. | - |
| `CASHPILOT_DATA_DIR` | `/data` | Where the database and keys live. | - |
| `CASHPILOT_FLEET_DIR` | `/fleet` | Where the shared enrolment key lives. | - |
| `CASHPILOT_FLEET_PORT` | `8443` | The port the UI opens for its TLS [fleet port](fleet.md#the-fleet-port), which serves the two box routes. `off` keeps it closed. In a compose install the fleet port line under `ports:` is commented out, so the port stays unpublished until you uncomment it. `off` in `.env` is safe only while that line stays commented: once it is uncommented, `off` becomes the port mapping `off:off` and `docker compose up` fails. Outside compose, set `off` as a container variable (`docker run -e`, Unraid) or in the environment. The compose files also read it (see below). | - |
| `CASHPILOT_BASE_URL` | unset | The URL you open CashPilotClub at. When it starts with `https`, session cookies get the `Secure` flag (unless `CASHPILOT_SECURE_COOKIE` says otherwise). | - |
| `CASHPILOT_SECURE_COOKIE` | auto | `true` forces the `Secure` cookie flag on, `false` forces it off. Unset, it is on when `CASHPILOT_BASE_URL` is `https` or a trusted proxy reports HTTPS. | - |
| `CASHPILOT_SESSION_EPOCH` | `0` | A Unix timestamp: sessions issued before it are rejected. Set it to the current time to sign everyone out. | - |
| `CASHPILOT_TRUSTED_PROXY` | off | Set to `1` (or `true`) only when the UI sits behind exactly one reverse proxy you control. CashPilotClub then trusts `X-Forwarded-For` for the client address (the last entry of all its lines, which is the one your proxy added; see [below](#dashboard-https-with-caddy-or-nginx)) and `X-Forwarded-Proto` for the `Secure` cookie flag. Whatever this is set to, the proxy must pass the original `Host` header or send `X-Forwarded-Host`: a signed-in browser's changes are refused with 403 when its page address matches neither. | - |
| `CASHPILOT_BASE_PATH_PROXIES` | unset | IP addresses or CIDR ranges, comma-separated, of reverse proxies that serve the dashboard under a path prefix and name it in `X-Ingress-Path` or `X-Forwarded-Prefix` (Home Assistant's ingress proxy is `172.30.32.2`). A request from one of them gets the prefix in every link, redirect and cookie, and may be framed by a page of the same origin. Its session cookie is `cashpilot_session_ingress`, so a sign-in on the dashboard's own address does not count under the prefix. The header from any other client is ignored, and so is a prefix that is also the start of one of the dashboard's own paths, such as `/api`, `/fleet` or `/api/services/honeygain`. A proxy that reaches the dashboard from `127.0.0.1` (a sidecar in its network namespace) and sends `X-Forwarded-For` is not matched, because Uvicorn puts the forwarded client's address in its place: the prefix is then ignored, never trusted for the client. It does not change what `CASHPILOT_TRUSTED_PROXY` trusts. | - |
| `CASHPILOT_COLLECT_INTERVAL` | `60` | Minutes between earnings collections. | - |
| `CASHPILOT_COLLECT_TIMEOUT` | auto | Timeout in seconds for one earnings collection run. An unset or non-positive value uses the smaller of 600 seconds and 80% of the collection interval. A positive value is capped at 90% of the interval. | - |
| `CASHPILOT_HOSTNAME_PREFIX` | `cashpilot` | Starts the `{hostname}` part of a service's device name when a deploy names no host. Each worker adds its own 8-character code, so two boxes never register one name: `cashpilot-{hostname}` becomes `cashpilot-cashpilot-1a2b3c4d`. Only `a-z`, `0-9` and `-` are kept. A service deployed before this keeps its old name until you agree to the new one: its service page offers "Give each box its own device name", and a deploy or redeploy asks first. Container names are `cashpilot-<service>`, with `-2`, `-3` and so on for extra copies on the same box. | - |
| `CASHPILOT_VERSION` | `dev` | Set by the image build. Shown in the sidebar. | - |
| `CASHPILOT_METRICS_ENABLED` | `false` | Serve `/metrics`. | - |
| `CASHPILOT_METRICS_TOKEN` | unset | Require `Authorization: Bearer` on `/metrics`. | - |
| `CASHPILOT_CAPTCHA_PROVIDER` | unset | A CAPTCHA on the sign-in page: `turnstile`, `hcaptcha` or `recaptcha` (v2 checkbox only). Unset or empty means off. An unknown value, or a missing key below, stops the UI from starting. See [Protect the sign-in page with a CAPTCHA](security-defaults.md#protect-the-sign-in-page-with-a-captcha). | - |
| `CASHPILOT_CAPTCHA_SITE_KEY` | unset | The provider's site key. Required when `CASHPILOT_CAPTCHA_PROVIDER` is set. | - |
| `CASHPILOT_CAPTCHA_SECRET_KEY` | unset | The provider's secret key. Required when `CASHPILOT_CAPTCHA_PROVIDER` is set. | - |
| `CASHPILOT_DRIFT_WARNINGS` | `on` | Set to `off` to stop judging containers against the catalog: no "Needs fixing" row for a container that misses a catalog change. Set it on the worker too, which then stops reporting container settings. A single warning can be muted from its row instead (Ignore). Containers you made by hand are never judged. | - |
| `CASHPILOT_UPDATE_CHECK` | `on` | Set to `off` to disable the once-a-day check for a newer release. See below. | - |
| `CASHPILOT_NTFY_URL` | unset | ntfy endpoint for alerts. | - |
| `CASHPILOT_WEBHOOK_URL` | unset | Generic webhook for alerts. | - |
| `CASHPILOT_TELEGRAM_BOT_TOKEN` | unset | Telegram alerts. | - |
| `CASHPILOT_TELEGRAM_CHAT_ID` | unset | Telegram alerts. | - |
| `CASHPILOT_WORKER_ALLOWED_HOSTS` | unset | Worker hosts allowed under the `strict` policy: CIDRs, host names and `*.suffix` patterns, separated by commas. | - |
| `CASHPILOT_WORKER_ALLOW_METADATA` | `false` | Allow proxying to cloud metadata IPs. Leave off. | - |
| `CASHPILOT_WORKER_URL_POLICY` | `permissive` | How worker URLs are validated. `permissive` accepts any address except loopback, link-local and cloud metadata, so LAN, Tailscale and public addresses all pass. `strict` accepts only `CASHPILOT_WORKER_ALLOWED_HOSTS`. In both, a public address must use `https://`: the UI sends no worker key over plain `http://` to a host that is not private ([the rule](fleet.md#plain-http-only-on-your-own-network)). | - |
| `CASHPILOT_ACTIVITY_ASN_URL` | iptoasn.com's `ip2asn-combined.tsv.gz` | Where the [Activity](activity.md) page's network and country table is downloaded from, weekly while a box has Activity on. Empty disables the download; networks and countries then read as unknown unless you place `/data/ipgeo.sqlite` by hand. | - |
| `CASHPILOT_IP_CHECKS` | unset (the Settings choice, `local` by default) | `off`, `local` or `online`: how the UI scores each egress address ([IP quality](ip-quality.md)). Overrides Settings → IP checks. `off` and `local` send no egress address anywhere, not even to `CASHPILOT_IP_REPUTATION_URL`. Only `online` sends addresses, to the services named on that page and to `CASHPILOT_IP_REPUTATION_URL` when it is set. | - |
| `CASHPILOT_IP_REPUTATION_URL` | unset (off) | HTTPS URL template, with `{ip}` where the address goes, that the UI uses to classify egress addresses as residential, hosting/datacenter, mobile, or proxy/VPN. It is used only when IP checks are `online` (`CASHPILOT_IP_CHECKS` or Settings → IP checks). In `off` and `local` mode, or when it is unset or empty, no address is sent to it. When it is set and IP checks are online, the UI looks up an address in the background the first time a worker reports it as its own public IP, the first time a heartbeat reports it as a proxy's exit (rotating proxies excepted), and when you test a proxy. Only the address is sent, to this URL's host, and no redirect is followed. A verdict is kept in memory for 6 hours, a failure for 5 minutes. After an HTTP 429 the UI sends nothing until the service's `Retry-After`, or until the next UTC day. Must use `https://`. ipapi.is gives the datacenter, VPN and proxy flags only with a key since September 2026, for example `https://api.ipapi.is/?q={ip}&key=YOUR_KEY`. | - |
| `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` | unset | Standard outbound proxy variables for collectors, update checks, and IP list downloads (lower-case names take precedence over upper-case, and a bare `host:port` defaults to `http://`). With `socks5://`, the proxy looks up target hostnames, as with `socks5h://`. | - |
| `CASHPILOT_ONCHAIN_URL_<CHAIN>` | Chain's public explorer or RPC | Base URL for a [Payouts lookup](onchain.md). The names are `CASHPILOT_ONCHAIN_URL_BITCOIN`, `_ETHEREUM`, `_ETHEREUM_CLASSIC`, `_POLYGON`, `_SOLANA` and `_KASPA`. Set an empty value in the UI container to turn off the chain. | - |
| `CASHPILOT_ONCHAIN_URL_BITCOIN` | `https://mempool.space/api` | The Esplora or mempool API for Bitcoin payout addresses. A mining pool's network difficulty and block reward come from the same URL, and they need a mempool backend (its `/v1/mining` API). An empty value turns off both. See [Choose where the lookup goes](onchain.md#choose-where-the-lookup-goes). | - |
| `CASHPILOT_ETHERSCAN_API_KEY` | unset | Your own Etherscan API key. With it, [Payouts](onchain.md) checks whether anything ever arrived at an Ethereum or Polygon payout address. Without it, those addresses say "receipts not checked". The key never appears in logs. | - |

### Dashboard HTTPS with Caddy or nginx

These examples run one reverse proxy on the Docker host. Keep the dashboard
on loopback and replace
`pilot.example.com` with your hostname. Use the published UI port if you
changed 8080. The [fleet port](fleet.md#the-fleet-port) uses TCP passthrough
and has its own certificate. Both examples allow private addresses and
loopback. Narrow the ranges to your LAN if other networks can reach the proxy.

For a LAN-only dashboard, use a [DNS challenge](https://caddyserver.com/docs/automatic-https#dns-challenge)
with a domain you control, or use a private certificate authority. The HTTP
challenge needs public access to port 80. To use Caddy's own authority, add
`tls internal` inside the site block and trust its root certificate on each
device you use to open the dashboard.

**Caddy.** Put this in your Caddyfile. Caddy handles HTTPS and forwards
the original host, client address and scheme.

```text
pilot.example.com {
    @outside not remote_ip private_ranges
    respond @outside 403
    reverse_proxy 127.0.0.1:8080
}
```

**nginx.** Use your certificate and key paths in this server block.

```nginx
server {
    listen 443 ssl;
    server_name pilot.example.com;
    ssl_certificate /etc/nginx/pilot.crt;
    ssl_certificate_key /etc/nginx/pilot.key;

    location / {
        allow 192.168.0.0/16;
        allow 10.0.0.0/8;
        allow 172.16.0.0/12;
        allow 127.0.0.1;
        deny all;

        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-Host $http_host;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_buffering off;
    }
}
```

Only if that proxy is the sole route to the UI, add
`- CASHPILOT_TRUSTED_PROXY=1` to the `cashpilot-ui` service's
`environment` list and run `docker compose up -d`. The shipped compose file
does not pass that setting through from `.env` alone. Open
`https://pilot.example.com/` and sign in.

With that setting, the client address is the last entry of `X-Forwarded-For`,
counted over all lines of that header. The defaults of Caddy and Traefik, and
nginx with `$remote_addr` or `$proxy_add_x_forwarded_for`, put the visitor
there. A port or IPv6 brackets around the address are fine. If the last entry
is not an IP address (`unknown`, for example), first-run setup is refused,
because it is open to private networks only. If the proxy sends no
`X-Forwarded-For`, CashPilotClub sees the proxy itself as the client.

If the proxy runs in another container on the UI's Docker network, use
`cashpilot-ui:8080` as the upstream. That network is named `cashpilot-owned`
(fixed since 4.0; 3.x prefixed it with the Compose project name). Attach the
proxy with `docker network connect cashpilot-owned <proxy-container>`. Its own loopback reaches only the proxy.

#### A dashboard under a path prefix

For `https://pilot.example.com/cashpilot/login`, strip `/cashpilot` and
forward `/login` with `X-Forwarded-Prefix: /cashpilot`.

**Caddy.** Use this site block instead. Keep any `tls` setting you added.
`handle_path` strips the prefix before forwarding the request.

```text
pilot.example.com {
    @outside not remote_ip private_ranges
    route {
        respond @outside 403
        handle_path /cashpilot/* {
            reverse_proxy 127.0.0.1:8080 {
                header_up X-Forwarded-Prefix /cashpilot
                header_up -X-Ingress-Path
            }
        }
    }
}
```

**nginx.** In the server block above, change `location /` to `location /cashpilot/`
and use these lines in place of `proxy_pass`. Keep the access rules and other headers. The
trailing slash on the upstream strips the prefix.

```nginx
proxy_pass http://127.0.0.1:8080/;
proxy_set_header X-Forwarded-Prefix /cashpilot;
proxy_set_header X-Ingress-Path "";
```

**Which address to trust.** With nginx or Caddy on the host forwarding to
`127.0.0.1:8080`, the UI sees the Compose network gateway. Find it with
the shipped single-network configuration.

```bash
NETWORK=$(docker inspect -f '{{range $name, $_ := .NetworkSettings.Networks}}{{$name}}{{end}}' cashpilot-ui) &&
docker network inspect -f '{{range .IPAM.Config}}{{println .Gateway}}{{end}}' "$NETWORK"
```

If it prints `172.18.0.1`, add `- CASHPILOT_BASE_PATH_PROXIES=172.18.0.1`
to the same environment list and recreate the UI. Use your actual gateway.
**Do not combine gateway trust with a [LAN bind](#bind-the-dashboard-to-a-lan-address).**
Keep `CASHPILOT_BIND_ADDR=127.0.0.1` so LAN clients cannot reach the
published port directly and supply their own prefix.

For a proxy container connecting directly to `cashpilot-ui:8080`, trust
the proxy container's IP on the shared network instead. Find its name and
address in the `Containers` section of `docker network inspect "$NETWORK"`.
Use the single IP without the subnet suffix and recheck it after recreation.
This setting is independent of `CASHPILOT_TRUSTED_PROXY`. Open
`/cashpilot/` and check that links and redirects keep the prefix.

### The API schema

The UI publishes no schema to anonymous callers: `/docs`, `/redoc` and `/openapi.json` answer 404. The owner gets it in two places instead:

- **`/api/openapi.json`**, the OpenAPI schema of every endpoint, for scripts and agents. It answers an owner session or the `CASHPILOT_ADMIN_API_KEY` bearer. Any other caller gets 401 (no credentials) or 403 (another role or key, including `CASHPILOT_READONLY_API_KEY` and the fleet key).
- **`/api/docs`**, the same schema as a page in the app's theme: each endpoint with its method, parameters and request body. Open it from **Settings → About and updates → API reference**.

The key in the UI container's environment (Compose's `.env` or `environment:`) does not reach the shell you type `curl` in. Without it, `$CASHPILOT_ADMIN_API_KEY` expands to nothing and the request gets 401. Put it in the shell first without writing it to the screen or the shell history, for example with `read -rs`, then paste the key and press Enter:

```sh
read -rs CASHPILOT_ADMIN_API_KEY && export CASHPILOT_ADMIN_API_KEY
curl -H "Authorization: Bearer $CASHPILOT_ADMIN_API_KEY" http://localhost:8080/api/openapi.json
```

A script reads it from a file only its user can read, or from a secret store, never from its own source.

## Worker

| Variable | Default | What it does | Precedence |
|---|---|---|---|
| `CASHPILOT_UI_URL` | - | **Required.** Where to send heartbeats. Plain `http://` works only to a private or Tailscale host; to anything else the worker sends nothing and says why ([the rule](fleet.md#plain-http-only-on-your-own-network)). | - |
| `CASHPILOT_API_KEY` | - | **Required for enrolment only**, unless `CASHPILOT_ENROLL_TOKEN` is set. After enrolling, the worker uses its own key from `/data/.worker_key`. | - |
| `CASHPILOT_ENROLL_TOKEN` | - | A one-time token from **Add a box** on the fleet page, in place of the shared key. It enrols one new server, once, within an hour of being made. The same server may present it again until it confirms its own key, for up to 24 hours ([how](fleet.md#add-a-server-with-a-one-time-token)). After that the worker uses only its own key. | - |
| `CASHPILOT_WORKER_NAME` | hostname | Display name. **Set it.** Inside a container the default is the container ID, which Docker regenerates on every recreate. | - |
| `CASHPILOT_WORKER_URL` | detected | The URL this worker **advertises**. | - |
| `CASHPILOT_PORT` | `8081` | The port this worker **advertises**; see the note below. | - |
| `CASHPILOT_WORKER_NETWORK` | detected | `residential` or `hosting`. | - |
| `CASHPILOT_DRIFT_WARNINGS` | on | `off` stops reporting each container's settings, so the UI judges none of this worker's containers against the catalog. | - |
| `CASHPILOT_EGRESS_DETECT` | on | Hourly public-IP lookup, plus one for each [tunnel address check](proxies.md#the-tunnel-watchdog) while a proxied copy runs. `off` disables both. | - |
| `CASHPILOT_EGRESS_IP` | unset | State the public IP directly. A LAN or tailnet address is rejected. | - |
| `CASHPILOT_EGRESS_IP_URL` | unset | Custom IP-echo endpoint. | - |
| `CASHPILOT_OWN_IP_CHECK_SECONDS` | `600` | Seconds between two checks that no running [proxy tunnel](proxies.md#the-tunnel-watchdog) leaves from this server's own public IP. From `10` to `3600`. Any other value logs a warning and uses the default, so the check cannot be turned off here. Set it in the worker's own environment: in Compose, add `- CASHPILOT_OWN_IP_CHECK_SECONDS=300` under `environment:` of the worker service. On Unraid, add a variable with this name to the worker container. In a Compose file that runs the UI and the worker together, a value in `.env` alone does not reach the worker. | - |
| `CASHPILOT_ALLOWED_VOLUME_ROOTS` | unset | Host paths a deploy may bind-mount. | - |
| `DOCKER_HOST` | set by compose | Where the worker reaches Docker. The shipped compose files point it at the [socket proxy](security-defaults.md#docker-socket-proxy) (`unix:///run/cashpilot-docker/docker.sock`); unset, the worker uses `/var/run/docker.sock`. | - |
| `CASHPILOT_UPGRADE_MODE` | unset | `announce` makes this worker refuse every update the dashboard asks for, whatever the server's mode in **Settings**, **About and updates** says. Unset, empty or `managed` leaves it to that mode. Any other value also locks ([updates from the dashboard](fleet.md#updates-from-the-dashboard)). | Wins over the dashboard. |
| `CASHPILOT_PIDS_LIMIT` | `512` | `pids` limit applied to managed containers. A value that is not a positive integer falls back to the default. | - |
| `CASHPILOT_ISOLATION` | `auto` | `auto`, `on` or `off`. With `auto`, a new install on Docker fences its earners off your LAN, the host, your tailnet and cloud metadata, and an upgraded install whose earners are on Docker's default bridge keeps them there until you turn isolation on from the Fleet page. `on` fences from the start; `off` keeps Docker's default bridge. See [LAN isolation by default](isolation.md#lan-isolation-by-default). | - |
| `CASHPILOT_FENCE_EXITS` | unset | Public IPv4 addresses and host names (a dynamic DNS name) of your other internet lines, separated by commas. The fence drops the earners' traffic to each of them, as it drops this box's own public IP. The public IPs of your other CashPilotClub boxes are dropped with no setting. See [Your other internet lines](isolation.md#your-other-internet-lines). | - |
| `CASHPILOT_PROXIED_ONLY` | `false` | `true` makes the worker refuse to start any earner outside one of its proxy tunnels: a deploy without a route, a redeploy of a direct service, an extra copy and Start or Restart of a direct service all fail, and a direct service already running is stopped at the worker's start and every 30 seconds after. The UI cannot change it. See [A worker that runs only routed services](proxies.md#a-worker-that-runs-only-routed-services). | - |
| `CASHPILOT_SECURE_VM_OF` | - | Set by `cashpilot-vm` inside a Linux Secure VM only (`scripts/cashpilot-vm`): the name of the worker on the host that runs the VM. The worker then reports itself as that host's Secure VM, and `cashpilot-vm remove` can ask the UI to forget it. Do not set it on any other worker. | - |
| `CASHPILOT_EARNER_SECRETS` | unset | `file` creates each catalog earner without its secret values in Docker's container config: they reach it through a file the worker writes before the start. `env` keeps them in the config. Unset, a new install uses `file`; an upgraded install keeps `env` while an earner holds a password in Docker's config, until you switch it in **Settings > Earner credentials**. See [Earner credentials outside Docker](earner-secrets.md). | - |
| `CASHPILOT_SHIM_BINARY` | `/usr/local/lib/cashpilot/cashpilot-env` | Where the worker finds the start program of `CASHPILOT_EARNER_SECRETS=file`. Set by the image; change it only for development. | - |
| `CASHPILOT_MINERS` | empty | Comma-separated AxeOS and cgminer addresses on the worker's network. See [LAN miner readings](mining-devices.md). | - |
| `CASHPILOT_HELPER_IMAGE` | the worker's own image | The image the LAN fence's helper and the isolation, gVisor and activity probes run from when the worker cannot see its own container. The Home Assistant add-on sets it to the worker image pinned by digest, because it hides its own container from the worker on purpose. Without it, the fence helper uses `drumsergio/cashpilot-worker:<worker version>` and the probes report that they have no image. | - |
| `CASHPILOT_FENCE_BACKEND` | `auto` | For testing only: `legacy` makes the fence use `iptables-legacy` on a host that has nf_tables, `nft` forces nf_tables. `auto` picks nf_tables when the kernel has it. | - |
| `CASHPILOT_CONTAINER_NETWORK` | unset | A bridge network you created, which containers that would land on Docker's default bridge join instead, so your own host firewall rules can confine them. Setting it turns off CashPilotClub's own fence on that worker, including its drops of your public IPs. Host-networked services are unaffected. The worker never creates it; create it with `--label cashpilot.deployed-by=worker`, or the socket proxy refuses the worker access to it and a deploy is refused. See [Protecting your home network](home-network-security.md). | - |
| `CASHPILOT_CONTAINER_DNS` | `1.1.1.1,9.9.9.9` | DNS servers, IP addresses separated by commas, for containers on CashPilotClub's isolated network or on `CASHPILOT_CONTAINER_NETWORK`. Other containers and the host keep the Docker daemon's list. Empty means unset, so the isolated containers get `1.1.1.1` and `9.9.9.9`. To use your own resolver, write its address. On CashPilotClub's isolated network the fence drops lookups to a private address, such as a resolver on your LAN: use a public one there, or a bridge of your own with a DNS exception. Applies when a container is next deployed. See [name lookups](home-network-security.md#name-lookups-need-a-resolver-the-rules-allow). | - |
| `CASHPILOT_CONTAINER_RUNTIME` | unset | A Docker runtime, such as a gVisor runtime you registered in `daemon.json`, for containers on bridge networking. Host-networked services are unaffected by it. A deploy is refused while the daemon does not provide it. Wins over the runtime chosen on the Fleet page, which then shows the choice locked. See [gVisor](home-network-security.md#7-gvisor-optional). | - |
| `CASHPILOT_CONTAINER_RUNTIME_OVERRIDES` | unset | Per-service exceptions, `slug=runtime` separated by commas, e.g. `bitping=runsc-hostnet-raw`. `slug=runc` runs that service under `runc`, the runtime Docker ships with, whatever the daemon's default is. Bridge networking only, like `CASHPILOT_CONTAINER_RUNTIME`, and it wins over the Fleet page too. | - |
| `CASHPILOT_TUNNEL_IMAGE` | `drumsergio/cashpilot-tunnel:<worker version>` | The tunnel image for [proxied copies](proxies.md), for a mirror or a test build. Only an exact version tag or a digest is accepted, never `latest`. | - |
| `CASHPILOT_DATA_DIR` | `/data` | The worker's own folder: `.worker_id`, `.worker_key`, `.node-accounts.db` and the state markers. Back up the whole folder, as [Backing up and restoring](backup-restore.md#the-workers-data) shows. | - |

!!! danger "`CASHPILOT_PORT` does not change the port the worker listens on"

    The listen port is fixed at `8081` by the image's `CMD`. `CASHPILOT_PORT`
    only changes the port the worker **advertises** to the UI. Setting it alone
    makes the worker advertise a port nothing is listening on, and the UI's
    container commands then fail with nothing in the logs connecting the two.

    To actually move the port, override the container's `command:` **and** set
    `CASHPILOT_PORT` to match.

## GPU passthrough

Leave the GPU devices on the host. On Linux, the worker reads the host's PCI
and DRM information from sysfs. If it cannot detect the GPU, it reports
**unknown**. To deploy a catalog service with a GPU, follow the
[GPU grant guide](gpu.md).

### NVIDIA in a standalone Compose stack

The [NVIDIA Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html)
is a prerequisite. If you manage a Compose service outside CashPilotClub, add
one GPU request to that service. Choose one of the following forms.

=== "Shorthand"

    ```yaml
    gpus: all
    ```

=== "Explicit reservation"

    ```yaml
    deploy:
      resources:
        reservations:
          devices:
            - driver: nvidia
              count: all
              capabilities: [gpu]
    ```

Both forms were tested with Compose v2.40.3. Use the explicit reservation
with `device_ids` when you need to select particular cards.

!!! warning "These fail on a GPU-less host too"

    Both forms fail on a machine with no NVIDIA card. The explicit
    reservation reports `could not select device driver`.

## Compose-level

These are read by the compose files, not by CashPilotClub itself.

| Variable | Default | What it does |
|---|---|---|
| `CASHPILOT_BIND_ADDR` | `127.0.0.1` | Which host interface publishes the **UI** port and the fleet port. |
| `CASHPILOT_UI_PORT` | `8080` | Which host port publishes the **UI**. Set it when 8080 is already taken on the host. |
| `CASHPILOT_FLEET_PORT` | `8443` | The UI's TLS [fleet port](fleet.md#the-fleet-port), which serves the two box routes. The compose files pass it into the container, and publish it on the same host port only when you uncomment the fleet port line under `ports:`, so the Fleet page names the right one. With that line uncommented, set a number here, never `off`: see the UI table. |
| `CASHPILOT_WORKER_BIND_ADDR` | `127.0.0.1` | Which host interface publishes the **worker** port, in the fleet and worker-only compose files. The worker's API can create containers on the host, so publish it only on an interface the UI needs, never `0.0.0.0`. |
| `CASHPILOT_COMPOSE_DIR` | unset | Your compose folder, as an exact absolute path with no trailing slash (the path `pwd` prints there). The [socket proxy](security-defaults.md#docker-socket-proxy) lets containers bind it, which the in-app update needs. Unset, the **Update** button refuses and prints the line to add. |
| `CASHPILOT_PROXY_BIND_MOUNTS` | unset | Other host paths the socket proxy lets containers bind, comma-separated with no spaces: each folder a service you deploy with a host path binds, such as Storj's two (`/mnt/user/storj/identity,/mnt/user/storj/data`). Write each entry as an exact absolute path, with no trailing slash, `//`, `.` or `..`: the proxy refuses to start on any other spelling. The proxy and the worker bind only a path listed here exactly, never a folder under one, and the worker binds neither of two entries where one is inside the other. Each entry also counts as a `CASHPILOT_ALLOWED_VOLUME_ROOTS` entry, so this one setting opens the path for both the worker and the proxy. Any other bind is refused before anything is touched, with a message that names the exact path to add. |
| `policy.digest` (file in `/run/cashpilot-docker`) | written by `cashpilot-socket-proxy` | In 4.0, `drumsergio/cashpilot-socket-proxy` bakes the sockguard policy into the image and writes its 16-hex digest to `/run/cashpilot-docker/policy.digest` at startup (replacing the 3.x inline policy environment variable). The worker compares this file against the digest its catalog expects and warns if the proxy image is out of date ([how](security-defaults.md#docker-socket-proxy)). |
| `CASHPILOT_MIGRATE_COMPOSE_VOLUMES` | unset (3.x migration only) | Used by the 3.x `owner_migrate` helper to map legacy compose volume names to owner-labelled volumes; unused by 4.0 compose files. |

The UI's web port inside the container is fixed at `8080` (set by the server image's `ENTRYPOINT`). `CASHPILOT_UI_PORT` and `CASHPILOT_BIND_ADDR` choose only the host side: which port and which interface it is published on.

Put these in a `.env` file next to the compose file, not on the command line. The **Update** button in **Settings** reads `.env` but never sees your shell. If the published ports came from the command line, it refuses to update rather than move the dashboard back to `127.0.0.1:8080`.

### Bind the dashboard to a LAN address

For direct access on a trusted LAN, use the server's own LAN address.
For example, if it owns `192.168.1.20`, set this line in `.env` beside
`docker-compose.yml`.

```dotenv
CASHPILOT_BIND_ADDR=192.168.1.20
```

Run `docker compose up -d`, then open `http://192.168.1.20:8080` from
another device. Use your chosen host port if you changed it. This moves the
dashboard off loopback, and also the opt-in fleet port (8443) if you
uncommented it in `docker-compose.yml`. Restrict every published port to
trusted devices. Anyone who controls the dashboard can control the host. For
access over an untrusted network, use a VPN or
[HTTPS through a reverse proxy](#dashboard-https-with-caddy-or-nginx).

## Memory

**The shipped compose files set no memory limit, deliberately.** If you set one,
size it from the numbers below rather than from what the container looks like
when idle, because those two figures are very far apart.

### Measured, not estimated

Read from the kernel's own high-water mark (`memory.peak`) on a live install
after 8 hours of normal operation, which covers roughly 8 hourly collection
cycles:

| Container | Steady state | **Peak** | Database |
|---|---|---|---|
| `cashpilot-ui` | ~72 MiB | **207 MiB** | 54.7 MB |
| `cashpilot-worker` | ~65 MiB | **130 MiB** | - |

*Provenance: `drumsergio/cashpilot:1.14.1`, 15 managed containers, 54.7 MB
SQLite database, collectors running hourly in-process under APScheduler.
Figures are `memory.peak` and `docker stats` from the container's own cgroup.*

### Why the peak is what matters

The UI idles around **72 MiB and peaks near 207 MiB**, close to three times
its resting size. Collection runs every service's collector in-process, and the
transient cost of that dwarfs the steady state.

So a limit chosen by looking at a running container is almost certainly too
low. **128 MiB looks generous against 72 MiB and will be exceeded on the first
collection cycle.**

!!! danger "An OOM here does not look like an OOM"

    The container is killed and restarted mid-collection. The dashboard keeps
    serving the last figures it stored, so nothing on screen says anything is
    wrong. The symptom is "earnings stopped updating", days later, which is
    the hardest kind of failure to notice and the hardest to report.

    That is the reason this page gives you a number instead of a limit.

### If you do set one

Leave real headroom above the measured peak. **256 MiB leaves only 49 MiB above
the 207 MiB observed here**, on one install with one database size. A larger
database, more services, or a slower provider that holds connections longer
will all push it up.

```yaml
services:
  cashpilot-ui:
    mem_limit: 384m     # 177 MiB above the measured peak
  cashpilot-worker:
    mem_limit: 256m     # 126 MiB above the measured peak
```

Re-measure on your own install rather than trusting these:

```bash
docker exec cashpilot-ui cat /sys/fs/cgroup/memory.peak
```

## Running a service more than once on one worker

Open the service and set **Instances** next to a node. Each extra copy is its own container
(`cashpilot-<service>-2`, `-3`, ...) and registers with the provider as its own device: every
device name the catalog derives from the host name gets `-2`, `-3` added.

- Providers count devices per public IP, and copies on one machine share its connection. Extra
  copies add devices, not bandwidth, so they only help where the provider pays per device and
  allows several per IP (Traffmonetizer and Mysterium document that). Where a provider allows one
  device per IP, the box is locked at 1; add workers on other connections instead.
- A service that keeps data in a host directory or publishes a host port runs once per worker,
  because its copies would share the directory and fight over the port. Traffmonetizer is the
  exception for data: each copy gets its own named volume (`traffmonetizer-data`, then
  `traffmonetizer-data-2`, ...), so each copy keeps its own device id. Removing a copy removes its
  volume; removing the service keeps them unless you delete its data.
- The count is saved per worker and kept by every redeploy. Lowering it removes the highest copies
  first; removing the service from a worker removes all of them.
- Each copy has its own Restart, Stop and Logs under **Deployed on** in the service's details and on the dashboard.
- A worker runs more than one copy only once it is on a release that supports it; older workers
  keep the box locked until they are updated. The same goes for copies with their own volume: a
  worker too old to give each copy its own volume is refused more than one copy, never sent copies
  that share one.

## A service's image

Each service runs from the image its catalog entry names. To run it from another one, open the
service, expand **Advanced** and type the image in the **Image** box: a pinned tag of an image the
catalog leaves floating (`honeygain/honeygain:0.8.1`), a registry mirror, or a community build for
an architecture the provider does not publish.

- Blank means the catalog image. Clearing the box and deploying goes back to it.
- The choice is saved per worker with the rest of the deployment, and every redeploy keeps it
  until you clear the box. **Redeploy running instances with this image** applies it to the
  workers that already run the service, keeping their credentials.
- Only the image changes. Capabilities, devices, ports, the entrypoint and the stop timeout still
  come from the worker's catalog entry, so a custom image gets nothing the service does not
  already have. It does receive the service's credentials, so use an image you trust.
- An image that boots systemd (its main process is `/sbin/init`, and its own docs ask for
  `--privileged`) is refused at deploy time with that reason: it needs the host's cgroup tree,
  which CashPilotClub never grants, so it would exit 255 and restart forever with empty logs. Pick
  the image's non-systemd tag instead, usually `lite` (`venatum/earnapp:lite`, never
  `venatum/earnapp`).
- The dashboard marks such an instance **custom image** and judges "update available" against
  the image you chose, not the catalog's.
- A service that keeps a wallet or a node identity (ProxyBase Markets, Mysterium, Storj, Anyone
  Protocol, Sia) asks for your password again before it runs another image, on every deploy and
  redeploy that uses one. The image would run on that volume and could copy or replace what is
  in it. The admin API key cannot confirm with a password, so it cannot do this at all. Mysterium
  runs only its catalog image, password or not. See
  [Irreplaceable state](security-defaults.md#irreplaceable-state).

To run an image the catalog does not list at all, add it as a
[custom service](custom-services.md) instead.

## Update check

CashPilotClub asks GitHub once a day whether a newer release exists, and shows a
dismissible banner if there is one. A fleet running 33 releases behind with no
indication anywhere is the problem this solves.

Three things it deliberately does not do:

- **It never updates anything.** It tells you; you decide. This application
  deploys containers and holds credentials, and nothing about that should happen
  because a version number changed.
- **It never says "up to date".** Offline, firewalled, disabled, or simply not
  run yet all produce *unknown*, and unknown renders nothing at all: no error,
  no spinner, and no reassurance it has not earned.
- **It sends nothing about you.** A few unauthenticated `GET`s a day to the
  public releases endpoints: the newest release, and the list of releases back
  to the one you run, to learn which fix a security problem. No request body, no identifier, and your
  version is not reported upstream. GitHub learns that an IP asked which
  releases exist.

Turn it off entirely and no connection is made:

```yaml
environment:
  - CASHPILOT_UPDATE_CHECK=off
```

Releases can come daily, so the banner cannot be allowed to become wallpaper.
When you dismiss it, it stays hidden for a week, whatever new releases come out
in that week. A version you dismissed stays dismissed.

A release that fixes a security problem is the exception: its banner shows at
once, with a red edge, even inside that week, and it names the security release
even when a newer plain one exists. It also shows for a patch in the series you
run, which a plain patch never does. Dismiss it and it stays hidden until a
newer security release comes out. It shows even when the newest release could
not be read, because the release list already proved the fix. A release counts as a security release when
its notes have a "Security" section, which a `security:` commit gives it (see
[Contributing](#for-contributors-security-releases) below).

### For contributors: security releases

Type a commit that fixes a security problem `security:` (or `security(scope):`).
git-cliff puts it under a `### Security` heading in that release's notes, the
dashboard reads the heading, and every install that runs an older version shows
that release's banner at once. Any other release shows at most once a week after
a dismissal. `fix(security):` does not count: the type, not the scope, decides.

## Notifications

Alerts reach you in two ways: the bell in the top bar, and pushes to the
channels you set with `CASHPILOT_NTFY_URL`, `CASHPILOT_WEBHOOK_URL`, or
`CASHPILOT_TELEGRAM_BOT_TOKEN` with `CASHPILOT_TELEGRAM_CHAT_ID`. With no channel set, the bell is the only
place alerts show. The owner chooses what interrupts the household in
**Settings** > **Notifications**. These choices change only the bell number and
the pushes. The bell list and the Dashboard always show every problem.

- **Start from** has four presets: Everything (how CashPilotClub starts), Only
  money, Only problems and Nothing. A preset ticks the boxes below it. Nothing
  changes until you save.
- **What to tell me about** has one row per kind of alert: Money waiting
  reminders, payout questions, collection problems, earning slowed, earners
  and boxes, and activity alerts. **Bell number** says whether the kind counts
  on the bell. **Push** says whether it goes to your channels. Money waiting
  reminders show on the Dashboard, not in the bell, so they have no bell
  choice.
- **Quiet hours** run from 21:00 to 09:00 every day unless you change them. A
  day means the quiet time that starts on it. Times use the first owner's
  timezone from Settings, then the container's `TZ`, then UTC. Money waiting
  reminders always wait for quiet hours to end. You choose what else still
  pushes in quiet hours: every alert (how CashPilotClub starts), urgent problems
  only, or nothing. Urgent means a login the provider refused, a disabled
  account, a stopped or missing earner, a box that is offline or lost Docker,
  or a copy that lost its proxy. An alert held back in quiet hours is not sent
  later. The bell still lists it.
- **Muted reminders** lists every muted reminder, with **Unmute**.

The choices apply to everyone who uses this CashPilotClub. They are stored in the
UI's database, so they survive an upgrade and a restart.

## Themes

Every signed-in user picks a theme in the avatar menu (top right). It applies straight away and is saved to that account, so it follows you to any browser. A user who never picked one gets Classic night.

![The avatar menu open on a phone, with the theme list: Classic night (default), Dark, Light, Sunrise and Warm, each with a colour swatch](images/screenshots/theme-picker.png)

| Theme | What it looks like |
|---|---|
| Classic night (default) | Blue-black, violet hairlines, rose buttons and a cyan focus ring. |
| Dark | Graphite and white, no accent colour: colour only ever means a status. |
| Light | The dark theme's rules on paper white. |
| Sunrise | Dark, with the logo's sunrise gradient at the edges: a line under the top bar, the active tab, the main buttons, the focus ring and the balance. |
| Warm | Dark, with one sun orange on everything you click and the charts in the logo's colours. The warning amber leans yellow so it is not mistaken for the orange. |

Status colours (green up, amber warning, red down) mean the same thing in every theme, and every text and control meets WCAG AA contrast.

=== "Classic night"
    ![The dashboard in Classic night](images/screenshots/theme-classic.png)
=== "Dark"
    ![The dashboard in Dark](images/screenshots/theme-dark.png)
=== "Light"
    ![The dashboard in Light](images/screenshots/theme-light.png)
=== "Sunrise"
    ![The dashboard in Sunrise](images/screenshots/theme-sunrise.png)
=== "Warm"
    ![The dashboard in Warm](images/screenshots/theme-warm.png)

To add a theme, add one entry to `app/themes.json` and one block plus one swatch rule in `app/static/css/style.css`. The server, the settings check, the menu and the CI checks all read that list.
