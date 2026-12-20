# Security defaults

CashPilotClub runs unattended, holds credentials for services that pay you real money, and talks to a worker that drives Docker on that host. The shipped compose files put a [Docker socket proxy](#docker-socket-proxy) between the worker and the socket; without it the worker holds the socket itself, which is equivalent to root on that host. So it needs a stated position on what you may switch off, what you may not, and above all **what happens when you just follow the quickstart**.

The governing principle:

> You may choose to weaken your own installation, but never by accident and never by default.

If you genuinely want an open bind address, that is your call. It has to be an explicit, documented decision, not the consequence of not knowing there was a decision to make.

A fresh install with no configuration at all is secure. You should not have to read this page to be safe; you should only need it to deliberately change something.

---

## Tier 1: always on, not configurable

These have no off switch. If you need one of them disabled, CashPilotClub is the wrong tool for that job, and we would rather say so than ship a flag that quietly makes everyone less safe.

| Behaviour | Why there is no toggle |
|---|---|
| **Credentials encrypted at rest** | The database holds the keys to accounts with money in them. There is no plaintext mode. See [the encryption key](#backing-up-the-encryption-key) below. |
| **Deployed containers drop all capabilities**, get `no-new-privileges`, and a PID limit | These images are third-party and closed-source. They get the minimum kernel surface. Capabilities are granted per-service from the catalog, never globally. |
| **Privileged containers are refused** | A privileged container is not isolated in any meaningful sense. No service in the catalog needs one. |
| **System volume roots are blocked** | A container that can mount `/etc` or `/var/run` owns the host. Specific paths can be opted in (tier 2), but the blanket block cannot be removed. |
| **Host devices are allowlisted, and per-service** | Passing a host device into a container widens what that container can touch, so it is not something to enable casually. A deploy may request a device only if **its own** catalog entry declares it *and* the device is on a fixed ceiling. Today that ceiling is `/dev/net/tun`, for [Mysterium](guides/mysterium.md). A sensor service whose entry sets `docker.serial_devices`, today [onocoy](guides/onocoy.md), may also map one USB receiver: an exact `/dev/ttyUSB<0-9>` or `/dev/ttyACM<0-9>`, at the same path inside, with explicit `r`/`w` permissions and never `mknod`. One service declaring a device does not let any other request it, and anything outside the ceiling is refused rather than quietly dropped. A GPU comes only through the [GPU grant](gpu.md): the worker gives it to a catalog service whose entry declares `docker.gpu`, never to a custom service or a proxied copy, and never on a request's say-so. Every other container gets `NVIDIA_VISIBLE_DEVICES=void`, so a CUDA image cannot take the GPU through a host whose default runtime is `nvidia`. |
| **No usage telemetry** | CashPilotClub sends no usage reports to its maintainers. The daily release check, a worker's public-IP lookup and exchange rate requests carry no identifier. You can switch off release checks and IP lookups (tier 2). A worker reads only the miners listed in `CASHPILOT_MINERS` and sends the readings to its own UI. See [LAN miner readings](mining-devices.md). |
| **Custom services get the catalog hardening and nothing a catalog entry can grant** | An image you add yourself has not been reviewed. It runs with every rule above, no published ports, no host directories and a memory limit, and the worker refuses it any capability, device or host networking. See [custom services](custom-services.md#what-it-is-allowed-to-do). |
| **Volumes holding irreplaceable state are protected from deletion** | Node identities and generated wallets have no server-side copy. See [what counts as irreplaceable](#irreplaceable-state). |

## Tier 2: configurable, secure by default

You can change all of these. None of them require changing for a normal install.

| Setting | Default | What changing it costs you |
|---|---|---|
| `CASHPILOT_BIND_ADDR` | `127.0.0.1` | The dashboard can command a Docker-socket worker. Exposing it publicly exposes the host. Prefer a VPN or an authenticating reverse proxy. |
| `CASHPILOT_WORKER_BIND_ADDR` | `127.0.0.1` | The worker API is equivalent to root on that machine. Never publish port 8081. |
| `CASHPILOT_METRICS_ENABLED` | off | `/metrics` exposes balances and hostnames. If you enable it, set `CASHPILOT_METRICS_TOKEN` too. |
| `CASHPILOT_PROXY_BIND_MOUNTS` | empty | Host paths the [Docker socket proxy](#docker-socket-proxy) lets containers bind, comma-separated. The worker binds only a path listed here exactly, never a folder under one, so list each path a service binds (for Storj, both `/mnt/user/storj/identity` and `/mnt/user/storj/data`, and not `/mnt/user/storj` beside them: two entries where one is inside the other bind neither). Each entry also counts as a `CASHPILOT_ALLOWED_VOLUME_ROOTS` entry and must pass the same checks (a service folder, never a whole root). Any container the worker creates may then mount it. |
| `CASHPILOT_COMPOSE_DIR` | empty | Your compose folder, which the proxy then lets the in-app update bind. Opt-in: it also lets containers bind that folder, which weakens the proxy (see below). Unset, update with `docker compose pull && docker compose up -d`; the **Update** button tells you the line to add if you want it. |
| `CASHPILOT_ALLOWED_VOLUME_ROOTS` | empty | Opts specific host paths past the volume block. Each entry is a deliberate widening; system paths are still refused. |
| `CASHPILOT_ALLOW_EPHEMERAL_KEY` | off | Lets CashPilotClub start when the encryption key cannot be persisted. Every credential then dies on the next restart. |
| `CASHPILOT_CAPTCHA_PROVIDER` | off | Adds a CAPTCHA to the sign-in page. Sign-in then needs JavaScript, and both the browser and the server must reach the provider. See [Protect the sign-in page with a CAPTCHA](#protect-the-sign-in-page-with-a-captcha). |
| `allow_delete_critical` (per request) | refuses | Permits deleting a volume that holds irreplaceable state. There is no undo. It needs the owner's password, and the worker deletes only with the approval the UI signs after that check, so the fleet API key alone cannot do it. The approval names the critical volumes the owner reviewed in the worker's refusal, each with the time Docker made it. The worker deletes nothing when the critical volumes at the delete differ, when Docker does not say when it made one or made one in the last 2 seconds (it gives the time only to the second, so a volume made again in that second reads the same), or when the approval names no set. Right before each delete it reads the volume again and keeps one whose time (or restore label) changed. Docker deletes a volume by name with no compare-and-delete, so another client with Docker socket access that replaces the volume in the instant between that read and the delete loses its volume; keeping every volume instead would make every approved delete impossible. |
| Alert delivery (ntfy / webhook / Telegram) | inert | Nothing is sent anywhere until you configure a target. |
| `CASHPILOT_UPDATE_CHECK` | on | A few unauthenticated requests a day to GitHub's public releases endpoints, to tell you a newer CashPilotClub exists and whether one fixes a security problem. `off` stops it and the banner never appears. |
| `CASHPILOT_EGRESS_DETECT` (worker) | on | One request an hour to a public IP-echo service, so the fleet can warn when two workers share an IP. `off` stops it; `CASHPILOT_EGRESS_IP` states the address instead. See [Egress IP](fleet.md#egress-ip-and-per-ip-limits). |
| Image tags | mostly unpinned | Only some service images in this catalog carry a version tag; the rest follow the image's default tag, so an upstream push changes what runs on your next deploy. The desktop app pins every service image by digest. In the web app you can pin one yourself under the service's **Advanced** box ([Configuration](configuration.md#a-services-image)). CashPilotClub's own images are pinned to a release series in both compose files. |

## Tier 3: preference, no security dimension

Display currency, collection interval, retention window, theme. Set them to whatever you like.

---

## Irreplaceable state

Some services keep state that cannot be recovered if it is destroyed: there is no server-side copy and no reset link:

- **Storj**: the node identity is proof-of-work bound, takes hours to regenerate, and carries the held payout balance.
- **Mysterium**: the keystore *is* the node identity.
- **Anyone Protocol**: the relay identity key carries the relay's earning history.
- **ProxyBase Markets**: the wallet is generated inside the volume. That volume is the money.
- **Sia (hostd)**: the wallet database and contract state, plus the stored renter data whose loss forfeits the locked collateral.

These are declared as `critical_volumes` in the service catalog. CashPilotClub refuses to delete them, and tells you what would have been lost rather than just saying no.

The same declaration keeps each of them with its own service. The worker checks every deploy, whichever way it arrives (the dashboard, the raw `/api/workers/{id}/command` route, a redeploy that keeps the old container's mounts):

- **Only the owning service mounts it.** Any other container that names the volume (`proxybase-data`, `mysterium-data`, ...) or a host folder a critical service has mounted at a critical path, a folder inside it or a folder above it, is refused with `critical_volume_mount`.
- **Only as the catalog runs it.** The image is the catalog's: the same repository, and the same tag and digest wherever the catalog pins one. The command is the catalog's, filled from the env, and a value cannot add arguments to it. The env sets only keys the catalog declares, so nothing like `LD_PRELOAD` or a wallet-import variable gets in. Each mount lands only where the catalog mounts something, so no volume covers the image's own programs. The catalog's own image with a shell as its command could read the wallet as easily as another image, which is why all four count.
- **Anything else needs the owner's password**, typed again at the deploy. The UI then sends the worker a signed approval for that exact container: the service, the image, and a hash of the command, the env and the mounts. It is valid for five minutes, the worker takes it once, and it is keyed with that worker's own fleet key. So a stolen session, the admin API key or the shared fleet key cannot produce one, and the raw command route drops any approval it is given. A worker that has not finished enrolling accepts none.
- **A UI and a worker on different releases** can disagree on the pinned image or the command after a catalog update. The worker then asks for the password and says to update the worker; confirming the password deploys the UI's version anyway.

Each confirmation counts against two sign-in limits, then answers 429. One is per user: 5 wrong passwords in 5 minutes. The other is per address and shared with sign-in: 30 tries in 5 minutes, and a right password counts here too. Each deploy to a worker asks once, so confirming a custom image on more than about 25 workers in 5 minutes runs into the second limit.

Two limits. A host folder is known to be critical only while a container of its service exists, and only by the path Docker reports: a symlink to it, or a folder left behind by a removed container, is not seen. Proxied copies cannot mount volumes at all, so they never reach the wallet.

### Audit log

Each password confirmation (confirmed, wrong password, or refused because an API key asked), each deploy a worker refused under these rules, each reveal of the fleet key, and each deletion of a critical volume writes one row to the `audit_events` table. `GET /api/audit?limit=100` lists the newest rows, owner only. Rows are kept as long as earnings (400 days). They never hold a secret or an environment value.

## Backing up the encryption key

Your credentials are only as recoverable as `/data/.fernet_key`. Lose it and you re-enter everything, because there is no way to decrypt the stored values without it.

```bash
docker exec cashpilot-ui cat /data/.fernet_key
```

Restoring onto a fresh volume: pass the saved value as `CASHPILOT_ENCRYPTION_KEY`. An existing key file always wins over the environment variable, so setting it on a running instance is safe and changes nothing. A key that decrypts none of the stored credentials stops the start.

The key file sits in the same volume as the database, so a copy of `/data` decrypts everything. To keep the key outside it (a Docker secret, Infisical, Vault, 1Password, Bitwarden), see [Encryption key outside the data folder](encryption-key.md). To keep earner passwords out of `docker inspect`, see [Earner credentials outside Docker](earner-secrets.md).

Note this is a **different key** from `CASHPILOT_SECRET_KEY`, which only signs login sessions.

## Protect the sign-in page with a CAPTCHA

The sign-in page can show a CAPTCHA. It stops bots that guess passwords. It is off by default.

Turn it on when people on the internet can reach your CashPilotClub UI, for example through a reverse proxy or a tunnel. A UI that only your LAN or your VPN can reach does not need it. The rate limit on sign-in is always on, with or without a CAPTCHA.

CashPilotClub supports three providers:

| Provider | `CASHPILOT_CAPTCHA_PROVIDER` |
|---|---|
| Cloudflare Turnstile | `turnstile` |
| hCaptcha | `hcaptcha` |
| Google reCAPTCHA v2, the "I'm not a robot" checkbox | `recaptcha` |

reCAPTCHA v3 is not supported. It gives a score instead of a pass or a fail.

### Get the keys

Each provider gives you two keys: a site key, which is public, and a secret key.

- **Cloudflare Turnstile:** in the Cloudflare dashboard, open **Turnstile** and select **Add widget**. Add the host name you open CashPilotClub at, for example `cashpilot.example.com`. Choose the **Managed** mode. Copy the site key and the secret key. You do not need to host your domain on Cloudflare.
- **hCaptcha:** sign in at https://dashboard.hcaptcha.com, add a site, and add the same host name. The secret key is in your account settings.
- **Google reCAPTCHA:** open https://www.google.com/recaptcha/admin/create, choose **reCAPTCHA v2** and then **"I'm not a robot" Checkbox**, and add the same host name.

### Turn it on

Set the three variables on the UI container, for example in the `.env` file next to `docker-compose.yml`:

```bash
CASHPILOT_CAPTCHA_PROVIDER=turnstile
CASHPILOT_CAPTCHA_SITE_KEY=<your site key>
CASHPILOT_CAPTCHA_SECRET_KEY=<your secret key>
```

`<your site key>` and `<your secret key>` are placeholders. Replace each one, angle brackets included, with the key you copied from the provider. The UI refuses to start while a key still holds a placeholder, because the widget cannot work with it and nobody could sign in.

Then recreate the UI container: `docker compose up -d cashpilot-ui`. The log shows one line that names the provider. Without a provider it shows `Sign-in CAPTCHA is off.`

On Unraid, the three fields are under **Show more settings** in the CashPilotClub template. Apply the template to recreate the container.

If the provider name is unknown, or a key is missing or still a placeholder, the UI refuses to start. The error names the variable to fix. CashPilotClub never runs without the CAPTCHA after you asked for one.

### What changes

- The sign-in page shows the provider's widget above the **Sign In** button.
- CashPilotClub asks the provider to check the answer before it checks the password. A failed check counts as a failed sign-in attempt, the same as a wrong password.
- If CashPilotClub cannot reach the provider, sign-in fails with a message that says so. It does not let you in without the check.
- Only the sign-in page lets the browser load the provider's script and frame. Every other page keeps the normal security policy.
- Workers, the Android app and API keys do not use the sign-in page. The CAPTCHA does not affect them.

The sign-in page now needs JavaScript. Your browser must also reach the provider. A LAN-only install still works, as long as the browser can reach the internet. The CashPilotClub server must reach the provider too, to check each answer.

### If you are locked out

If the sign-in page shows no widget, or every sign-in says "Complete the CAPTCHA check and try again.", look in the UI log for a line that starts with `A sign-in arrived with no`. It means the browser sent no answer: a content blocker may stop the provider's script, the browser may not reach the provider, or the site key may not match the host name. The line names no key, token or user, and it appears at most once every 10 minutes.

To turn the CAPTCHA off, remove the three variables and recreate the UI container (`docker compose up -d cashpilot-ui`). A plain `docker restart` keeps the old variables. The sign-in page is then the same as before, with no CAPTCHA.

---

## How this is kept honest

A stated posture that nobody checks is just prose. `tests/test_secure_defaults.py` asserts the machine-checkable parts of this page: that every collector credential is either encrypted or explicitly listed as public with a reason, that metrics are off until enabled, that alerting is inert until configured, that the volume allowlist starts empty, that the dashboard binds to loopback in every compose file, and that no telemetry-shaped code exists.

That last mechanism matters more than it looks. The at-rest encryption boundary is a **naming convention**: a config key is encrypted when it matches a known secret suffix. An audit of this page found that a collector argument named `cookie`, `seed`, `mnemonic` or `private_key` would have been stored in plaintext, purely because nothing enforced the convention. The suffix list was widened and the test now fails if a new collector adds a credential field that would not be encrypted.

## What is deliberately not encrypted

Account emails, API URLs, and public relay fingerprints are stored as-is. Emails are identifiers shown back to you in the UI, and fingerprints are published by the networks themselves. Each exception is listed explicitly in the test with its reason, so adding another is a conscious decision rather than an oversight.

## Reporting a problem

See [SECURITY.md](https://github.com/GeiserX/CashPilot/blob/main/SECURITY.md). Please do not open a public issue for a vulnerability.

## Docker socket proxy

The worker creates and runs containers, so something on the host has to hold
the Docker socket. Whoever holds it is root on the host: one
`POST /containers/create` with `"Privileged": true` and a bind of `/` takes the
machine. In the shipped compose files that holder is a proxy, not the worker.

The shipped compose files (`docker-compose.yml`,
`docker-compose.worker.yml`, `docker-compose.build.yml`) run
`drumsergio/cashpilot-socket-proxy` as `cashpilot-socket-proxy`, built on
[sockguard](https://github.com/CodesWhat/sockguard) 3.0.0 pinned by digest
(`rust/packaging/docker/Dockerfile.socket-proxy`).
It holds the socket, runs as root with every capability dropped and no network,
and serves a filtered socket in the `cashpilot-docker-api-owned` volume. Its
filtering is the control. The socket is mounted `:ro`, but a read-only bind of a
Unix socket still allows the full Docker API. The worker mounts that volume and
sets `DOCKER_HOST` to it. It has no Docker socket of its own. Its healthcheck
runs `sockguard verify` every 60 s, which asks the host's Docker through the
socket the proxy holds, so a stale or missing host socket shows as an unhealthy `cashpilot-socket-proxy` in `docker ps`.

The proxy reads each request, including its JSON body, so it refuses
dangerous containers, not only dangerous URLs:

- **Only the calls the worker makes.** Every other Docker API call is refused:
  swarm, services, secrets, plugins, builds, commit, export, events, attach,
  container update, prune, image push or load. The allow list is the set of
  calls the live test recorded from the worker, its update helper and Compose.
- **Containers.** No privileged mode, no host PID, IPC or user namespace
  (host networking is allowed, see *What a compromised worker can still do*
  below; the host cgroup namespace is not), `no-new-privileges` required, no unconfined seccomp, AppArmor or
  system paths, and no list of masked or read-only paths at all, since a list
  replaces Docker's own and leaves out the paths it omits. Added capabilities only from `NET_ADMIN`, `NET_RAW`, `SETUID`,
  `SETGID` (what the catalog declares), devices only `/dev/net/tun` and, for
  the [GPU grant](gpu.md), the render nodes `/dev/dri/renderD128` to
  `renderD135` and `/dev/kfd` (exact paths, so never a `card*` display node),
  and the `/dev/ttyUSB` and `/dev/ttyACM` prefixes for a sensor service's USB
  receiver (the worker narrows these to one exact device), device requests only `nvidia` with the `gpu` capability, runtimes
  only `runc` and the gVisor ones (the worker refuses any other runtime itself,
  before the running container is touched). Host folders only from
  `CASHPILOT_PROXY_BIND_MOUNTS` and `CASHPILOT_COMPOSE_DIR`, so a bind of `/`
  or of the socket is refused as long as neither variable lists `/`, the
  socket or a folder above it: the proxy takes both as given. The body is parsed the way Docker parses it, so
  `"privileged": true` in lowercase is refused too.
- **Exec.** Only the exact commands the catalog's readers run (Mysterium's node
  and wallet reads, Anyone Protocol's `anonrc`, the isolation check's firewall
  read, the tunnel sidecar's readiness file). No environment variables at all,
  so `PATH` or `LD_PRELOAD` cannot change what such a command runs.
- **Files into a container** only under `/run/cashpilot-secret` (the tunnel
  sidecar's proxy settings), with no setuid files, device nodes or escaping
  links.

In 4.0, the policy is baked into the dedicated `drumsergio/cashpilot-socket-proxy`
image (separate from the worker image so the worker cannot widen its own policy).
At startup, the proxy verifies that `/etc/sockguard/sockguard.yaml` is byte-equal
to its baked policy, refuses any policy-overriding `SOCKGUARD_*` environment
variable or extra CLI arguments, and writes the 16-hex policy digest to
`/run/cashpilot-docker/policy.digest` in the shared socket volume. The worker
reads that digest file and compares it against the policy its catalog expects;
when they differ, its log, status page, and the dashboard's update card instruct
you to update `cashpilot-socket-proxy` to the matching release tag and recreate
both containers (`docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker`, or with `-f docker-compose.worker.yml` on a worker-only host).
`cashpilot-worker policy render` generates the policy from the catalog, and
`rust/crates/socket-policy` tests fail whenever the catalog and policy drift,
a catalog change adds a reader the policy lacks, or anyone loosens the policy.
`scripts/socket_proxy_live_test.sh` runs the real proxy against a real daemon:
every call the worker makes passes, every refusal above is refused, and the
same refused requests sent to the raw socket succeed, which proves each refusal
is the proxy's.

When the proxy refuses a deploy, the dashboard shows its reason, for example
*The Docker socket proxy refused this: container create denied: bind mount
source "/mnt/user/storj" is not allowlisted.* `docker logs cashpilot-socket-proxy`
has one line per call, refusals included.

**Owner isolation.** The proxy stamps the label `cashpilot.deployed-by=worker`
on every container, volume and network the worker creates, and refuses the
worker everything that does not carry it. The worker cannot inspect, read
files from, stop or remove a container it did not start, cannot mount or delete
a volume it did not create, and cannot join the namespace of a container it
does not own. The UI, the proxy itself, a dashboard or auto-updater that holds
the Docker socket, and every container you started by hand are out of its
reach. The worker also lists only its own containers, so it no longer sees
those. Images carry no owner label, so they are not scoped: a custom service can
still pull any image, and the worker can read one by name. The proxy refuses
the worker an image delete and gives it no list of the host's images, so
CashPilotClub cannot remove old images for you
([cleaning up old images](getting-started.md#cleaning-up-old-images)).

**Not yet a root boundary.** The proxy closes the one-call ways to root: a
privileged container, a bind of `/` or of the socket, an added capability.
Owner isolation closes joining another container's process namespace, which
read a root container's files through `/proc/1/root`. Since sockguard 2.4.10
the proxy binds a host path only when it equals an entry of
`CASHPILOT_COMPOSE_DIR` or `CASHPILOT_PROXY_BIND_MOUNTS` exactly
([GHSA-mf7f-7vq6-9w8f](https://github.com/CodesWhat/sockguard/security/advisories/GHSA-mf7f-7vq6-9w8f)).
Docker follows symlinks when it mounts, so before 2.4.10 a container that
binds an allowed folder could plant `evil -> /` in it, and a second container
that binds `<folder>/evil` got the host's `/` and its socket. Now the proxy
refuses `<folder>/evil`, a folder under an entry, and any spelling with a
trailing slash, `//`, `.` or `..`. It refuses to start when an entry is spelled
that way. One two-step way is left, and only when you list nested paths:

- **A listed path inside another.** If one entry sits inside another, with
  your compose folder counted as an entry (a path inside it, or a path that
  holds it), a container that binds the outer one can
  replace the inner one with `evil -> /`, and a second container that binds
  the inner one gets the host's `/`. Keep every entry apart from the others
  and from your compose folder. With both variables unset, no host folder is
  bindable at all: the stand-ins the compose file uses for them are paths
  under the null device, where Docker cannot create a folder, so nothing can
  be planted there.

What the worker itself enforces on top, for deploys sent through its API:

- It refuses any bind of the compose folder, anything under it, or a folder
  above it (which would reach the compose file and its `.env` too). Only the
  in-app update needs that folder, and the update does not go through a
  deploy. The proxy still allows the folder, so this stops a deploy sent with
  a worker key, not a compromised worker.
- It lets a deploy bind a path only when the path equals an entry of
  `CASHPILOT_PROXY_BIND_MOUNTS` exactly (a trailing slash aside), never a
  folder under one. A deploy that binds `<folder>/evil` is refused with the
  exact line to add, so anyone holding a worker key (the UI, or whoever reads
  the plain-HTTP traffic between the UI and the worker) cannot take the
  symlink route above through a deploy. A path written with `//`, `.` or `..`
  is refused too: the kernel resolves `link/..` through the link, so
  `<folder>/link/..` is not `<folder>`. Two listed paths where one is inside
  the other bind neither, since a container that binds the outer one could put
  a link where the inner one is. A listed path may sit under a blocked
  system folder (`/mnt`, `/home` and the rest), as long as it passes the
  `CASHPILOT_ALLOWED_VOLUME_ROOTS` checks.

CashPilotClub's own rule is exact since the release after 3.0.1. An install that
keeps both variables unset is the one where the proxy stands between the
worker and root. That is the default: the in-app update is opt-in for this
reason.

**What a compromised worker can still do** even once those are closed:

- Stop, remove, inspect and read the logs, files and environment variables of
  the containers it started: every earner on its host.
- Run the allowed reader commands in those containers.
- Delete or mount the volumes it created. The worker refuses to delete the ones
  the catalog marks critical (Mysterium's keystore, Storj's identity), but the
  proxy does not know about them, so a compromised worker can delete them
  directly.
- Start a container on host networking with `NET_ADMIN`, `NET_RAW` and
  `/dev/net/tun`, which can reconfigure the host's network but not reach its
  files.
- Write into your compose folder, through a container that binds it. A change
  there takes effect the next time you run `docker compose up` yourself, which
  uses the raw socket, and the folder's `.env` holds whatever keys you put
  there. Leave `CASHPILOT_COMPOSE_DIR` unset if you update by hand, and the
  folder is not bindable at all.
- Create Docker networks, and attach, detach and delete the ones that carry
  its owner label: the ones it made through the proxy, and the ones
  `app/owner_migrate.py` labelled.
  The LAN fence needs this to build `cashpilot-isolated` and move earners onto
  it, and an isolated proxied copy needs an internal macvlan network with no
  parent between its tunnel and its gate
  ([proxied copies](proxies.md#copies-that-need-net_admin-or-net_raw)).
  sockguard 3.0.0 cannot limit it to those networks. The proxy lets bridge driver options and
  a forced disconnect through, because the fence uses both; custom drivers,
  swarm scope, custom address plans and endpoint settings stay refused, except
  network aliases, which sockguard always lets through. It adds little reach, since the worker
  can already start a container on host networking, but a compromised worker
  can take an earner off the fence.
- Start a container on host networking. The LAN fence's helper and the
  isolation check's control probe need it. The worker itself refuses host
  networking to every earner, and the catalog refuses it to any service with
  `NET_ADMIN`, so only those two use it. The proxy no longer allows the host's
  cgroup namespace: only the Activity reader of a host-network earner needed
  it, and no earner shares the host's network since Mysterium moved onto the
  fenced bridge.
- Pull images from any registry (custom services need it) and set namespaced
  sysctls on its own containers (the tunnel sidecar needs it).

**What that means for the default install.** `docker-compose.yml` runs the UI
and a worker on the same host. Owner isolation keeps a compromised worker out
of the UI: it cannot read the UI's `/data` (`.fernet_key`, the key that
decrypts every service login CashPilotClub stores), mount `cashpilot_data` into a
container, or read `CASHPILOT_SECRET_KEY`, `CASHPILOT_API_KEY` and
`CASHPILOT_ADMIN_API_KEY` from the UI container's environment. Two ways in are
left. With `CASHPILOT_COMPOSE_DIR` set, it can read the `.env` in your compose
folder and change the compose file, which takes effect at your next
`docker compose up`. And the symlink gap above, with either bind variable set,
reaches the host's root. For a boundary that holds without those conditions,
run the UI on a host with no worker and put the earners behind
`docker-compose.worker.yml` on other hosts, as [Fleet](fleet.md) describes.
A worker still receives the logins of the services you deploy to it, so a
compromised worker leaks those, but not the rest. That holds only while
`CASHPILOT_ADMIN_API_KEY` differs from `CASHPILOT_API_KEY`: every worker host
set up with the shared key holds it, and the same value would give it the
owner role. A server added with a one-time token and no `CASHPILOT_API_KEY`
never holds the shared key ([how](fleet.md#add-a-server-with-a-one-time-token)).
Set both, and the server keeps the shared key too. A worker
that has not enrolled yet, that has just enrolled and waits for the UI to
confirm its own key, or that lost its own key, still accepts the shared key,
so until then a compromised worker that can reach it can stop or remove its
services. A worker set up with only a token never accepts the shared key. Commands and heartbeats both travel over plain HTTP unless you give
them `https://` addresses, carrying the worker's key and those logins, so keep
both directions on a LAN you trust or inside a VPN such as Tailscale. Neither
side sends the key over plain HTTP to a public address
([the rule](fleet.md#plain-http-only-on-your-own-network)).

**What owner isolation costs.** On the UI's host, the in-app update updates
the worker only: the UI is not the worker's to recreate, so the dashboard is
updated with `docker compose pull && docker compose up -d`, and the update card
says so. And an earner you started by hand, or from a compose file CashPilotClub
exported, is invisible to the worker, so the dashboard no longer shows it as an
external service.

**Moving an existing install.** Docker cannot add a label to an existing
volume or network. 4.0 compose files no longer run the one-shot
`cashpilot-migrate` service: installs that upgraded through 3.x already use the
labelled `cashpilot_worker_data_owned` and `cashpilot_fleet_owned` volumes. The
4.0 worker image carries the same migration as `cashpilot-worker
migrate-owners`, and its `python -m app.owner_migrate` entry runs it. It reads
and finishes the state a 3.x run left in `cashpilot-migrate-state`. An older
pre-isolation install that runs the 3.7 compose file can therefore use the 4.0
image for the migration step only. First do
[Before you start](upgrading.md#before-you-start) in UPGRADING.md: check that
you run 3.0.0 or later, back up your data and compose files, and stop the old
containers. Also stop every other container that mounts an earner's volume, such
as a backup job: Docker cannot lock a volume, so the migrator checks for other
users right before each copy or removal, and a container that starts writing
after that check is not seen. The migrator stops, with everything kept, when it
cannot show that a volume is the one it left; its error names what to check and
remove. Then:

1. In the 3.7 compose file, change the image of the `cashpilot-migrate`
   service only, to the 4.0 worker image. Leave every other service as it is:
   the dashboard and the socket proxy in that file start only after the
   migrator exits, so a 4.0 tag on them would start 4.0 services in the 3.7
   layout.
2. Run `docker compose up cashpilot-migrate`. It starts the migrator alone.
3. Read the end of `docker logs cashpilot-migrate`. Go on only when it ends
   with *Migration complete*. *Migration done, with N thing(s) left as they
   were* also exits 0: it names what it left, which you move yourself first.
   *Migration incomplete* exits 1: fix what it names and run step 2 again.
4. Then move to the 4.0 compose file with the 4.0 steps in
   [UPGRADING.md](upgrading.md#upgrade-step-by-step).

This shortcut is for that compose install only. The Unraid command in
[App stores](app-stores.md) and the CasaOS steps in [UPGRADING.md](upgrading.md) still go
through the latest 3.x release first, as they describe. A volume another container also uses, or one with a driver or driver
options, is left as it was with a warning; the worker still controls the earner
but refuses to redeploy it on that volume until you move the data yourself.

Two upstream gaps are not exploitable on current Docker: sockguard does not
decode `HostConfig.Capabilities` (Docker 29 drops that field), and a lowercase
HTTP method skips body inspection (Docker's router answers 404 to it).

**Without the proxy.** An install whose compose file predates it, an Unraid
worker installed before the proxy template, the TrueNAS app and a worker
started with `docker run` still mount
`/var/run/docker.sock` into the worker, so the worker is root on the host.
[UPGRADING.md](upgrading.md)
says how to move an existing install, and
[App stores](app-stores.md#unraid-community-applications) has the steps for an
Unraid worker. The worker's status page says which one
it uses: *Docker access: socket proxy* or *direct socket (root on this host)*.

## Container runtimes: gVisor where it works

You choose, per worker and per earner, whether an earner runs under Docker's
own runtime (Standard, `runc`) or under gVisor. The Fleet page shows the runtime
each earner really got. Nothing selects gVisor for you.

gVisor's `runsc` runtime puts a user-space kernel between a container and
yours. That is a real extra layer against a container escaping through a kernel
bug. It does
not address the two risks that actually occur in this category: attribution of
other people's traffic to your IP address, and containers reaching your LAN.
[Protecting your home network](home-network-security.md) covers those first.

Measured on a standard Linux host, it cost about a fifth of peak throughput and
six to nine times the CPU per byte moved. That is minutes of CPU a month for a
typical bandwidth-sharing service, and more for a busy storage node. Plain
`runsc` cannot resolve names on a Docker network you created, so on CashPilotClub's
networks it needs its network passthrough mode. It turns off raw sockets unless
registered with `--net-raw`, gains little for services on host networking, and
cannot run at all on stock Unraid, where a VM is the better boundary. The figures, the install steps and the details are in
[the gVisor section](home-network-security.md#7-gvisor-optional), and every
layer is on [Security layers](security-layers.md).

The worker decides the runtime in this order:

1. A runtime the service's catalog entry requires. Mysterium requires `runc`.
2. A `runtime` named in the deploy spec.
3. `CASHPILOT_CONTAINER_RUNTIME_OVERRIDES` for that service, then
   `CASHPILOT_CONTAINER_RUNTIME`, both for bridge networking only
   ([configuration](configuration.md)).
4. The owner's choice from the Fleet page, sent with the deploy as
   `runtime_choice` (`runc` or `gvisor`).

A choice that an earlier step overrules is refused with the reason, never
swapped for another runtime, so what the Fleet page shows is what the earner
got. A gVisor choice needs a gVisor runtime registered with `--network=host`,
and one with `--net-raw` as well for an earner that declares `NET_RAW`. The
worker reads the list of runtimes from your daemon. So you cannot select
something that the host does not have, which would only fail later with an
error you could not act on.
