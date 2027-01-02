# Security defaults

The Quick Start keeps the dashboard on loopback and the worker API inside
Docker. The [socket proxy](#docker-socket-proxy) filters Docker requests.
On a new Docker install, the worker also [fences earners off the LAN](isolation.md#lan-isolation-by-default).

Open **Fleet** to check each worker and run [Check isolation](isolation.md#check-it-from-the-dashboard).
On an existing install, review the [isolation mode](isolation.md#modes) before
changing any settings.

## Tier 1: always on, not configurable

The worker enforces the container rules when it creates an earner. An image
update alone leaves existing container settings unchanged.

| Protection | How it works |
|---|---|
| **Credentials encrypted at rest** | The UI encrypts service credentials with Fernet. Back up [the encryption key](#backing-up-the-encryption-key) separately. |
| **Container permissions and process limits** | The worker sets `cap_drop: ALL` and restores only capabilities the catalog approves for that service. It sets `no-new-privileges` and a positive PID limit. |
| **Privileged containers are refused** | A privileged container is not isolated in any meaningful sense. No service in the catalog needs one. |
| **System volume roots are blocked** | A container that can mount `/etc` or `/var/run` owns the host. Specific paths can be opted in (tier 2), but the blanket block cannot be removed. |
| **Host devices require a catalog grant** | [Mysterium](guides/mysterium.md) can use `/dev/net/tun`. A service with `docker.serial_devices`, such as [onocoy](guides/onocoy.md), can map one USB receiver. The worker checks the exact `/dev/ttyUSB<0-9>` or `/dev/ttyACM<0-9>` path on both sides. It permits read and write access only, never `mknod`. |
| **GPU access requires a separate grant** | Only a catalog service with `docker.gpu` can get a [GPU grant](gpu.md). Custom services and proxied copies cannot. Other containers get `NVIDIA_VISIBLE_DEVICES=void` even when the host defaults to the `nvidia` runtime. |
| **No usage telemetry** | CashPilotClub sends no usage reports to its maintainers. The daily release check, a worker's public-IP lookup and exchange rate requests carry no identifier. You can switch off release checks and IP lookups (tier 2). A worker reads only the miners listed in `CASHPILOT_MINERS` and sends the readings to its own UI. See [LAN miner readings](mining-devices.md). |
| **Custom services get the catalog hardening** | The worker sets a memory limit and refuses published ports, host directories, extra capabilities, devices and host networking. See [custom services](custom-services.md#what-it-is-allowed-to-do). |
| **Volumes holding irreplaceable state are protected from deletion** | Node identities and generated wallets have no server-side copy. See [what counts as irreplaceable](#irreplaceable-state). |

## Tier 2: configurable, secure by default

The shipped Compose files use these settings. Check app-store templates
and older installs separately.

| Setting | Default | When to change it |
|---|---|---|
| `CASHPILOT_BIND_ADDR` | `127.0.0.1` | Keep the dashboard on loopback for [SSH access](home-network-security.md#3-keep-cashpilots-control-plane-private). To serve trusted VPN peers, bind only the VPN address. |
| `CASHPILOT_WORKER_BIND_ADDR` | Worker-only file uses `127.0.0.1`. Quick Start does not publish the API. | Never publish port 8081 to the internet. For a remote UI, limit the worker listener to a private address and allow only the UI. |
| `CASHPILOT_FLEET_PORT` | `8443`, unpublished | The [TLS fleet port](fleet.md#the-fleet-port) accepts heartbeats and earnings imports. Publish it only for clients that need it on a private network. |
| `CASHPILOT_ISOLATION` | `auto` | New Docker installs enable the fence. Check [legacy installs and Podman](isolation.md#modes). Setting `CASHPILOT_CONTAINER_NETWORK` replaces the managed drops with your rules. |
| `CASHPILOT_PIDS_LIMIT` | `512` | Size this for each worker's workload. Review [memory, CPU and log limits](home-network-security.md#limit-resource-use-and-disk-writes) too. |
| `CASHPILOT_METRICS_ENABLED` | off | `/metrics` exposes balances and hostnames. If you enable it, set `CASHPILOT_METRICS_TOKEN` too. |
| `CASHPILOT_PROXY_BIND_MOUNTS` | empty | List exact host paths separated by commas. The [Docker socket proxy](#docker-socket-proxy) lets worker containers bind those paths. For Storj, list `/mnt/user/storj/identity` and `/mnt/user/storj/data` separately. Never include their parent. The worker applies `CASHPILOT_ALLOWED_VOLUME_ROOTS` checks to each entry. |
| `CASHPILOT_COMPOSE_DIR` | empty | Enables the in-app update to mount the Compose folder. This exposes the folder to worker containers. Leave it unset if you use `docker compose pull && docker compose up -d`. |
| `CASHPILOT_ALLOWED_VOLUME_ROOTS` | empty | Allows specific service folders past the volume block. System paths stay blocked. |
| `CASHPILOT_ALLOW_EPHEMERAL_KEY` | off | In 4.0, allows startup without storing the encryption key, if the database works, an account exists and no credentials are stored. The server then refuses to save provider credentials. In 3.x any install without stored credentials starts, and the server still saves new ones. After the next restart they are unreadable, and the server refuses to start. |
| `CASHPILOT_CAPTCHA_PROVIDER` | off | Adds a CAPTCHA to the sign-in page. Sign-in then needs JavaScript, and both the browser and the server must reach the provider. See [Protect the sign-in page with a CAPTCHA](#protect-the-sign-in-page-with-a-captcha). |
| `allow_delete_critical` (per request) | refuses | Requires the owner's password and signed approval for the exact [critical volumes](#irreplaceable-state). Deletion is permanent. |
| Alert delivery (ntfy / webhook / Telegram) | inert | Nothing is sent anywhere until you configure a target. |
| `CASHPILOT_UPDATE_CHECK` | on | A few unauthenticated requests a day to GitHub's public releases endpoints, to tell you a newer CashPilotClub exists and whether one fixes a security problem. `off` stops it and the banner never appears. |
| `CASHPILOT_EGRESS_DETECT` (worker) | on | One request an hour to a public IP-echo service, so the fleet can warn when two workers share an IP. While a proxied copy runs, also one request for each [tunnel address check](proxies.md#the-tunnel-watchdog), every 10 minutes by default. With `off`, the worker cannot refresh its own [public IP firewall rule](isolation.md#lan-isolation-by-default), even with `CASHPILOT_EGRESS_IP` set. See [Egress IP](fleet.md#egress-ip-and-per-ip-limits). |
| Image selection | Digest pins for active and beta catalog images | Every catalog image the worker can deploy (<!-- n:digest_pinned -->31<!-- /n --> of <!-- n:docker -->31<!-- /n -->) is pinned by digest, checked by `tests/test_catalog_image_pins.py`, so an upstream push under the same tag does not change what runs. A CashPilotClub release moves the pins. A [custom service](custom-services.md) can follow a moving tag; pin its digest in [Advanced](configuration.md#a-services-image). The shipped Compose files use release series tags for CashPilotClub itself. |

### Additional operator controls

| Boundary | Add this protection |
|---|---|
| The container firewall covers the managed bridge. Other programs on the host have their own routes. | [Set up an earner VLAN](home-network-security.md#1-give-it-its-own-network-segment), [test the router](home-network-security.md#test-the-vlan) and [filter DNS](home-network-security.md#filter-dns). |
| Standard containers share the host kernel. | Choose [gVisor](#container-runtimes-gvisor-where-it-works) for compatible earners or put the worker in a [Secure VM](secure-vm.md). |
| Bandwidth sharing uses the connection's public IP. | Where the provider permits it, [route the service through a separate proxy and set a monthly cap](home-network-security.md#choose-an-exit-ip-and-traffic-cap). |
| A database backup can include the decryption key. Upgraded installs can still hold earner credentials in container settings. | Move the key with [`CASHPILOT_ENCRYPTION_KEY_FILE`](encryption-key.md). New installs keep passwords for supported earners in a file automatically; switch upgraded boxes in Settings or set [`CASHPILOT_EARNER_SECRETS=file`](earner-secrets.md). |
| A digest identifies image contents. | For CashPilotClub releases, [verify the Cosign signature and build provenance](https://github.com/GeiserX/CashPilot/blob/main/SECURITY.md#verify-an-image) and inspect the software bill of materials (SBOM). |

## Tier 3: preference, no security dimension

Display currency, collection interval, retention window, theme. Set them to whatever you like.

---

## Irreplaceable state

Back up [node identities](backup.md) before changing storage or recreating
a node. Providers cannot restore this state.

| Service | State at risk |
|---|---|
| Storj | The proof-of-work identity takes hours to generate and carries the held balance. |
| Mysterium | The keystore holds the node identity. |
| Anyone Protocol | The relay identity key carries the earning history. |
| ProxyBase Markets | The volume contains the generated wallet. |
| Sia (hostd) | Losing the wallet database, contract state or renter data can cost the locked collateral. |

The UI signs a deletion approval only after the owner confirms the password.
A fleet API key alone cannot authorize deletion. The approval lists each
reviewed volume and its Docker creation time. The worker refuses an empty
or changed set, a missing timestamp or a volume created within two seconds.
Docker timestamps have one-second resolution.

The worker checks the creation time and restore label again immediately
before deletion. Keep other Docker clients from replacing volumes during
this operation. Docker deletes by name, so it cannot detect a replacement
between the final check and deletion.

The catalog declares these volumes as `critical_volumes`. By default, CashPilotClub refuses deletion and lists the data at risk.

The worker checks deployments from the dashboard and the raw
`/api/workers/{id}/command` route. It also checks redeploys that keep
existing mounts.

- Only the owning service can mount a protected volume. The worker refuses
  other services with `critical_volume_mount`. The check covers known host
  folders at protected mount points, their parents and their subfolders.
- The worker checks the catalog image repository and any pinned tag or
  digest. It checks the command after substitution, refuses extra arguments
  and accepts only declared environment variables and mount destinations.
- An override requires the owner's password at deploy time. The UI signs
  the service and image plus a hash of the command, environment and mounts.
  The approval uses the worker's own fleet key, expires after five minutes
  and works once. The raw command route discards approvals. Workers still
  enrolling accept none.
- If the UI and worker have different catalogs, update the worker first.
  Confirming the override with your password deploys the UI's version.

Each confirmation counts toward the sign-in limits. The per-user limit
is five incorrect passwords in five minutes. The per-address limit includes
successful attempts and allows 30 tries in five minutes. Each worker
requires a separate confirmation. HTTP 429 means you reached a limit.

The worker recognizes a critical host directory only while the service
container exists. Docker reports a path, so a symlink to that directory
can escape this check. Proxied copies can use [their own volumes](proxies.md#volumes-of-its-own).
They cannot mount another service's wallet.

### Audit log

Owners can review recent events with `GET /api/audit?limit=100`. The
`audit_events` table records password confirmations, including failed
attempts and refused API keys. It also records refused deploys under
these rules, fleet key reveals and critical volume deletions.
Entries follow the earnings retention period (400 days by default).
They contain no secrets or environment values.

## Backing up the encryption key

Back up the credential encryption key separately from the database.
CashPilotClub cannot recover lost keys. The default file is `/data/.fernet_key`.
To save a copy on a trusted machine, use a private directory outside the
data folder. The following command refuses to overwrite an existing backup.

```bash
(umask 077 && set -C && docker exec cashpilot-ui cat /data/.fernet_key > cashpilot-key.backup)
```

Check that the command succeeded and the file is nonempty. Store the copy
in a secret manager. If you already use an external key, back it up at its
source. Protect [pre-4.0.0 snapshots](encryption-key.md) too. They can hold
old keys or plaintext credentials.

On restore, `CASHPILOT_ENCRYPTION_KEY_FILE` takes precedence over
`/data/.fernet_key`, then `CASHPILOT_ENCRYPTION_KEY`. A key that decrypts
none of the stored credentials stops startup. `CASHPILOT_SECRET_KEY` signs
login sessions and cannot decrypt credentials. See [Encryption key outside
the data folder](encryption-key.md) and [Earner credentials outside Docker](earner-secrets.md).

## Protect the sign-in page with a CAPTCHA

A CAPTCHA adds a challenge to automated sign-in attempts. It is off by default.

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

`tests/test_secure_defaults.py` checks the credential fields, loopback
binding and volume permissions. It also checks that metrics and alerts
require configuration and guards against usage telemetry.

The tests require each collector credential to match a secret suffix or
have an explicit public exception. This catches fields such as `cookie`,
`seed`, `mnemonic` and `private_key` before they reach a release.
`tests/test_catalog_image_pins.py` checks the active and beta image digests.

## What is deliberately not encrypted

Account emails, API URLs, and public relay fingerprints are stored as-is. Emails are identifiers shown back to you in the UI, and fingerprints are published by the networks themselves. Each exception is listed explicitly in the test with its reason, so adding another is a conscious decision rather than an oversight.

## Reporting a problem

See [SECURITY.md](https://github.com/GeiserX/CashPilot/blob/main/SECURITY.md). Please do not open a public issue for a vulnerability.

## Docker socket proxy

The shipped Compose files run `drumsergio/cashpilot-socket-proxy` between
the worker and Docker. In 4.0 the Rust proxy launcher checks its built-in
policy and starts [sockguard](https://github.com/CodesWhat/sockguard) 3.6.3,
pinned by digest in `rust/packaging/docker/Dockerfile.socket-proxy`.

Only the proxy mounts the host socket. A read-only socket mount still
permits Docker API calls, so the proxy checks each request. The proxy runs
as root without networking. Compose drops all capabilities and adds back
`WAKE_ALARM`. The worker uses `DOCKER_HOST` to reach the filtered socket in
the shared volume. Every 60 seconds the health check tests access to Docker.
Check `docker ps` for an unhealthy `cashpilot-socket-proxy`.

The policy checks the API endpoint and JSON request body. The allowlist
covers calls from the worker, its update helper and Compose.

| Request | Limits |
|---|---|
| Docker API | Blocks swarm, services, secrets, plugins, builds, commit, export, events, attach, container updates, prune, image pushes and loads. |
| Container creation | Requires `no-new-privileges`. Rejects privileged mode, host PID, IPC, user and cgroup namespaces, unconfined security profiles and replacement lists of masked or read-only paths. Host networking remains available to the firewall helper and control probe. |
| Capabilities and runtimes | Allows only `NET_ADMIN`, `NET_RAW`, `SETUID` and `SETGID` additions, and only `runc` or the supported gVisor runtimes. The worker checks each service's grants before deployment. |
| Devices | Allows `/dev/net/tun`, `/dev/ttyUSB0` through `/dev/ttyUSB9` and `/dev/ttyACM0` through `/dev/ttyACM9`. The worker restricts serial access to one exact device. The [GPU grant](gpu.md) covers `/dev/dri/renderD128` through `renderD135` and `/dev/kfd`. GPU device requests require `nvidia` and `gpu`. |
| Host mounts | Accepts only explicitly listed paths. Never allow the root directory, the socket or a directory containing it. |
| Command execution | Allows exact reader commands only, with no environment overrides. Examples include Mysterium wallet reads, Anyone Protocol's `anonrc`, firewall checks and tunnel readiness. |
| File uploads | Restricts writes to `/run/cashpilot-secret`. Rejects setuid files, device nodes and links outside that path. |

The 4.0 proxy compares `/etc/sockguard/sockguard.yaml` with the embedded
policy and refuses policy overrides through `SOCKGUARD_*` or unexpected command arguments.
It writes a 16-character hexadecimal digest to `/run/cashpilot-docker/policy.digest`.
The worker compares that digest with its catalog's expected policy.
A mismatch appears in the log, status page and dashboard update card.

If the policies differ, select the matching socket proxy release and
recreate the proxy and worker. On the main server, run
`docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker`.
On a worker-only host, run
`docker compose -f docker-compose.worker.yml up -d --force-recreate cashpilot-socket-proxy cashpilot-worker`.

In the worker container, `cashpilot policy render` generates the policy from the catalog.
Tests in `rust/crates/socket-policy` check policy drift and reader coverage.
`scripts/socket_proxy_live_test.sh` compares the same calls against the
proxy and the raw Docker API to check which requests the proxy rejects.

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

**What the proxy cannot tie to one container.** A [browser](browser-desktops.md)
needs a wider system call filter and a command for its screen. The proxy allows
both for every container that this worker creates, because its rules cannot name one
container or image. The worker is what keeps them from the other containers.

**Keep allowed host paths separate.** The proxy refuses privileged containers,
mounts of `/` or the socket and capabilities outside the allowlist.
Owner labels prevent the worker from joining an unrelated container's
process namespace. Since [sockguard 2.4.10](https://github.com/CodesWhat/sockguard/security/advisories/GHSA-mf7f-7vq6-9w8f),
the proxy requires an exact path match for `CASHPILOT_COMPOSE_DIR` and
`CASHPILOT_PROXY_BIND_MOUNTS`. It refuses unlisted subdirectories and
paths containing `//`, `.`, `..` or a trailing slash. Invalid entries
prevent startup.

Docker follows symlinks when mounting a path. If an allowed folder contains
another allowed folder, a container with write access to the parent can
redirect the child to host files. Never nest entries, including the
Compose folder. Leave both variables unset to prevent host folder mounts.

The worker applies additional checks to deploy requests. It refuses the
Compose directory, its parents and its descendants. Only the separate
in-app update needs that directory. The proxy still accepts the directory
if you opt in, so the restriction depends on the worker.

For service data, the worker accepts only exact listed paths, ignoring a
trailing slash. It refuses both paths in a nested pair and rejects `//`,
`.` and `..`. Service folders under `/mnt` or `/home` must pass
`CASHPILOT_ALLOWED_VOLUME_ROOTS` checks. The worker has required exact
matches since the release after 3.0.1.

### What a compromised worker can still do

The proxy limits the Docker API. The worker still manages the earners on
its host. Protect the remaining access separately.

| Worker access | Operator control |
|---|---|
| Read earner environments, files and logs, run approved readers, stop or remove earners, mount or delete owned volumes | Keep [independent backups](backup.md). The worker checks critical volumes, but the proxy cannot enforce those checks if the worker itself is compromised. |
| Launch helpers with host networking, `NET_ADMIN`, `NET_RAW` and `/dev/net/tun` | A helper can change host routing. Use [a router firewall](home-network-security.md#router-firewall-rules) to enforce the LAN boundary outside the host. |
| Create networks and change membership on networks with its owner label | A compromised worker can move an earner off the fence. [Test the VLAN](home-network-security.md#test-the-vlan) separately and check each earner in Fleet. |
| Read and edit a mounted Compose directory, including `.env` | Leave `CASHPILOT_COMPOSE_DIR` unset for manual updates. A modified Compose file takes effect on your next `docker compose up`. |
| Pull images from any registry and set namespaced sysctls on owned containers | Custom services need image pulls. The tunnel needs namespace settings. Review image overrides and limit access to deployment credentials. |

The firewall helper and control probe need host networking. The worker
refuses it for earners. The proxy blocks the host cgroup namespace.
Network permissions cover the bridge settings and forced disconnects
needed to move earners, including networks labeled during migration.
[Proxied copies](proxies.md#copies-that-need-net_admin-or-net_raw) also use
a private macvlan network without a parent. Sockguard 3.6.3 cannot restrict
network creation to these cases. It permits aliases but blocks custom
drivers, swarm scope, custom address plans and other endpoint settings.

### Separate the dashboard from the worker

On the default host, owner isolation prevents direct access through the
proxy to the UI's `cashpilot_data` volume and environment. That protects
`/data/.fernet_key` and UI secrets such as `CASHPILOT_SECRET_KEY` and
`CASHPILOT_ADMIN_API_KEY`. A mounted Compose folder or nested allowed
paths weaken that boundary.

For stronger separation, run the UI on a machine without a worker.
Use [Fleet](fleet.md) and `docker-compose.worker.yml` on the earner machines.
Each worker receives the logins for the services you deploy to it.
Keep `CASHPILOT_ADMIN_API_KEY` different from `CASHPILOT_API_KEY` so a
worker with the enrollment key cannot use it as an owner credential.

Use [one-time enrollment](fleet.md#add-a-server-with-a-one-time-token)
without `CASHPILOT_API_KEY` to keep the shared key off the worker.
Setting both retains the shared key.
A worker accepts the shared fleet key for enrollment only.
Protect both heartbeats and commands with TLS or a private VPN. See the
[plain HTTP rules](fleet.md#plain-http-only-on-your-own-network).

The in-app update can recreate the worker, but the UI belongs to a
different owner. Update the dashboard with `docker compose pull && docker compose up -d`.
The worker cannot list earners you started by hand or from an exported
Compose file, so they stay outside the dashboard.

**Moving an existing install.** Docker cannot add a label to an existing
volume or network. 4.0 compose files no longer run the one-shot
`cashpilot-migrate` service: installs that upgraded through 3.x already use the
labelled `cashpilot_worker_data_owned` and `cashpilot_fleet_owned` volumes. The
4.0 worker image carries the same migration as `cashpilot migrate-owners`, and its `python -m app.owner_migrate` entry runs it. It reads
and finishes the state a 3.x run left in `cashpilot-migrate-state`. An older
pre-isolation install that runs the 3.7 compose file can therefore use the 4.0
image for the migration step only. First follow the
[backup steps](upgrading.md#back-up-before-changing-anything) for the 3.7
install and stop the old containers. Also stop every other container that mounts an earner's volume, such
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
   [UPGRADING.md](upgrading.md#upgrade-the-server).

This shortcut is for that compose install only. The Unraid command in
[App stores](app-stores.md) and the CasaOS steps in [UPGRADING.md](upgrading.md) still go
through the latest 3.x release first, as they describe. A volume another container also uses, or one with a driver or driver
options, is left as it was with a warning; the worker still controls the earner
but refuses to redeploy it on that volume until you move the data yourself.

One upstream gap is not exploitable on current Docker: sockguard does not
check `HostConfig.Capabilities`, a field that Docker 29 drops.

**Without the proxy.** An install whose compose file predates it, an Unraid
worker installed before the proxy template, the TrueNAS app, the Cosmos
listing and a worker started with `docker run` still mount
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

gVisor's `runsc` runtime handles system calls in a user-space kernel.
It reduces direct access to the host kernel. Keep [network isolation and
exit IP controls](home-network-security.md) in place for LAN access and
traffic attribution.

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
