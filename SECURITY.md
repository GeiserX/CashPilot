# Security Policy

CashPilotClub takes security seriously. This document describes how to report vulnerabilities, what versions are supported, and the security assumptions of the project.

## Supported Versions

| Version | Supported |
|---------|:---------:|
| Latest release | Yes |
| Older releases | No |

Only the most recent release line receives security patches. There are no LTS branches.

The example compose files pin the **major.minor** tag (e.g. `drumsergio/cashpilot:1.57`), so a `docker compose pull` picks up patch fixes automatically but never moves you to a new minor or major without an explicit edit. `:latest` is published but deliberately not used in the quickstart: it makes what you are running unknowable and can carry a breaking change into a routine pull.

## Reporting a Vulnerability

**Do NOT open a public GitHub issue for security vulnerabilities.**

Instead, use one of these channels:

1. **GitHub Security Advisories** (preferred): Go to [Security > Advisories](https://github.com/GeiserX/CashPilot/security/advisories) and click "Report a vulnerability".
2. **Email**: Write to [info@cashpilot.club](mailto:info@cashpilot.club).

### What to Include

- CashPilotClub version or Docker image digest
- Steps to reproduce the vulnerability
- Affected component (UI, Worker, API, Docker configuration)
- Impact assessment (what an attacker could achieve)
- Proof-of-concept if available (keep it minimal)

### What to Expect

| Step | Timeline |
|------|----------|
| Acknowledgment of your report | Within 72 hours |
| Initial triage and severity assessment | Within 1 week |
| Fix developed and tested | Depends on severity |
| Patched release published | As soon as fix is verified |
| Public disclosure | After patch is available |

If you do not receive acknowledgment within 72 hours, please follow up.

## Vulnerability Lifecycle

1. **Report** received via Security Advisory or email
2. **Acknowledge** within 72 hours
3. **Triage**: assess severity using CVSS, identify affected components
4. **Fix**: develop and test a patch, and type its commit `security:` (or `security(scope):`). The release notes then get a "Security" section, and every dashboard on an older version shows that release's update banner at once
5. **Release**: publish patched Docker images
6. **Disclose**: publish advisory with credit to reporter (if desired)

An embargo period applies between fix and disclosure. The reporter will be notified before any public disclosure.

## Scope

### In Scope

- Authentication and authorization bypass (session tokens, API keys)
- Injection vulnerabilities (SQL injection, command injection, XSS)
- Privilege escalation (viewer gaining writer/owner access)
- Information disclosure (credentials, API keys, sensitive data leaks)
- Container escape or unexpected Docker API abuse
- Worker-to-UI communication security (API key auth bypass)
- Dependency vulnerabilities in shipped Docker images, including the tunnel image (`drumsergio/cashpilot-tunnel`) that proxied copies run behind
- A proxied copy reaching anything except its proxy, or a proxy credential showing up in labels, logs, API responses or `docker inspect` (see [docs/proxies.md](docs/proxies.md))

### Out of Scope

- Vulnerabilities in the Docker daemon or host OS (report upstream)
- Misconfiguration by the deployer (exposed ports, weak passwords, missing TLS)
- Physical access attacks
- Denial of service via resource exhaustion (CashPilotClub is designed for trusted networks)
- Social engineering
- Vulnerabilities in third-party services that CashPilotClub connects to (bandwidth-sharing platforms, etc.)

## Security Architecture

### Docker Socket Access

The CashPilotClub worker (`drumsergio/cashpilot-worker`) creates and manages containers, so it needs the Docker API. Raw access to the Docker socket (`/var/run/docker.sock`) is root on the host. The UI never touches Docker; it commands workers over their authenticated API.

**The shipped compose files do not give the worker the socket.** A Docker socket proxy, [sockguard](https://github.com/CodesWhat/sockguard) `codeswhat/sockguard:3.0.0` pinned by digest, holds it and serves the worker a filtered socket. It refuses every Docker API call the worker does not make, and it reads request bodies, so it refuses privileged containers, binds of `/` or of the socket, capabilities and devices outside the catalog's, host PID, IPC and user namespaces (it allows host networking, which the LAN fence helper and the isolation check's probe need), a container without `no-new-privileges`, and exec of anything but the catalog's reader commands. [Security defaults: Docker socket proxy](docs/security-defaults.md#docker-socket-proxy) has the full policy, how it is tested, and what a compromised worker can still do through it. Since sockguard 2.4.10 the proxy binds a host path only when it equals a listed one exactly, so a symlink planted inside a listed folder no longer reaches the host ([GHSA-mf7f-7vq6-9w8f](https://github.com/CodesWhat/sockguard/security/advisories/GHSA-mf7f-7vq6-9w8f)). 
Nested listed paths were the last way through: when one listed host path sits inside another, counting your compose folder as listed, a container that binds the outer one can replace the inner one with a symlink to `/`, and a second container that binds the inner one gets the host's root. The worker now refuses to start behind the proxy with such a list, or with an entry that is `/`, holds the socket, or is a system folder ([details](docs/security-defaults.md#docker-socket-proxy)). It checks the list in its own `CASHPILOT_COMPOSE_DIR` and `CASHPILOT_PROXY_BIND_MOUNTS`. The shipped compose files give the proxy that same list; on Unraid, keep the worker's *Proxy bind mounts* equal to the proxy's *Allowed bind mounts*.

Other mitigations:

- The worker runs as a non-root user (`cashpilot`, UID 1000) inside the container
- The entrypoint grants only the minimum group membership needed for socket access, when a socket is mounted
- `--security-opt no-new-privileges:true` prevents privilege escalation inside the container
- Container management is gated behind authenticated API endpoints (writer or owner role; deploying needs owner)
- The shipped compose files do not publish the worker's port (`docker-compose.yml`) or publish it on loopback only (`docker-compose.fleet.yml`, `docker-compose.worker.yml`)

A worker started from an older compose file, from an Unraid template older than the proxy template, from the TrueNAS app, from the Cosmos listing or with `docker run` still mounts the raw socket; its status page says *Docker access: direct socket (root on this host)*. [UPGRADING.md](UPGRADING.md) says how to move it behind the proxy, and an Unraid worker moves with the steps in [App stores](docs/app-stores.md#unraid-community-applications).

**User responsibility**: Do not expose the Docker socket or the worker's API to untrusted networks. CashPilotClub is designed for trusted, private networks.

### Authentication

- **UI users**: Session-based authentication with bcrypt-hashed passwords. Sessions are signed tokens stored in HTTP-only cookies.
- **Worker-to-UI**: Per-worker fleet keys (since v1.0.0). `CASHPILOT_API_KEY` is only a shared enrollment/bootstrap credential -- on a worker's first heartbeat the UI issues it a unique key (stored encrypted, returned once), and every subsequent request in *either* direction (worker heartbeat, UI command) authenticates with that worker's own key. The shared key is rejected once a worker is enrolled, so a leaked worker key only affects that one worker.
- **Password recovery**: No in-app password recovery; a reset requires access to the server, by design. The owner runs `python -m app.users reset-password` in the UI container ([FAQ](docs/faq.md#forgot-password)). After a suspected compromise, `python -m app.users rotate-session-key` replaces the session signing key, so every cookie signed with the old key fails after the UI restarts. A password reset alone does not end such cookies.
- **Role-based access**: Three roles (viewer, writer, owner) with escalating permissions, plus an implicit `fleet` role for authenticated worker requests. `CASHPILOT_ADMIN_API_KEY` grants owner access, and `CASHPILOT_READONLY_API_KEY` a read-only role limited to reporting GETs. Container management requires writer or owner role.
- **Device IDs in alerts**: An EarnApp or ProxyRack device that is not on your account can be added by anyone who has its ID. So alert text names such a device only by its last four characters, with no link, in the log, the alerts table, every role's bell and the ntfy, Telegram and webhook pushes. Container logs served to anyone but the owner mask the same IDs and links. Only the owner's bell shows the full ID and the link that adds it. A writer who deploys such a service still gets the new device's link step in that response, so they can add the device they made. Per-node earnings (node identities and LAN addresses) are owner only.

### Data Storage

- SQLite database stored in a Docker volume (`/data/cashpilot.db`)
- Service credentials are encrypted at rest using Fernet symmetric encryption. The key is generated on first run and stored at `/data/.fernet_key`; it can be kept outside the data folder with `CASHPILOT_ENCRYPTION_KEY_FILE` (a Docker secret or a file a secret manager writes, which wins over the data folder's file) or supplied via `CASHPILOT_ENCRYPTION_KEY` to restore a backup. A key that decrypts none of the stored credentials stops the start. New installs keep catalog earners' credentials out of Docker's container config, except for custom services, earners whose catalog entry opts out and earners that cannot start from a file; an upgraded worker keeps them there until you switch it in Settings or set `CASHPILOT_EARNER_SECRETS=file` ([earner credentials](docs/earner-secrets.md)); root on the host can still read them from the running process (`/proc/<pid>/environ`). This is **not** `CASHPILOT_SECRET_KEY`, which signs login sessions and lives at `/data/.secret_key`. These are two separate keys with separate jobs
- If the encryption key cannot be persisted, CashPilotClub refuses to start rather than continuing with a key that dies with the process (override with `CASHPILOT_ALLOW_EPHEMERAL_KEY`)
- Database is not network-accessible (local file only)
- 400-day data retention with automatic purging
- Device ids (Settings, Device ids): CashPilotClub keeps the device names and ids it deployed each service with, and keeps them after the service is removed, until the owner forgets one. Only the values the catalog marks `per_device` or `identifier` are kept, never a password, key, token or wallet seed, and only from what CashPilotClub itself sent to the worker, never from a container's logs or files. A node identity a worker reads from its node is kept as "reported by the node" and is never offered for reuse. The list is for a signed-in owner only: no other role and no API key reads it, and the admin API key cannot make an account an owner or set an owner's password, so it cannot turn itself into an owner session either. The deploy answer's link step, the bell's unlinked devices and the container logs give an API key only the masked id, and a redeploy that would send a recorded device id to an image other than the catalog's or the one the deployment already runs needs the owner's password, which an API key cannot give. A node identity is kept once per copy, and a node that keeps changing it leaves at most a few old ones. Deleting a worker retires its ids, so the replacement box can reuse them. Each value is masked until the owner shows or copies it, and every show writes an audit row first. The values are Fernet-encrypted like credentials, which protects a leaked database file but not a compromised UI, because the key sits in the same `/data` volume
- A deploy that would run an EarnApp-style device id (`per_device`) that already runs on another box asks the owner first: the provider sees one device on two connections, and may merge or ban it

### Network Assumptions

CashPilotClub is designed to run on **private, trusted networks** (home lab, VPN, LAN). It does not implement TLS natively. If exposing CashPilotClub to the internet:

- Place it behind a reverse proxy with TLS termination (e.g., Caddy, Traefik, nginx)
- Restrict access via firewall rules or VPN
- Optionally, add a CAPTCHA to the sign-in page with `CASHPILOT_CAPTCHA_PROVIDER` (Cloudflare Turnstile, hCaptcha or reCAPTCHA v2). See [Protect the sign-in page with a CAPTCHA](docs/security-defaults.md#protect-the-sign-in-page-with-a-captcha)
- Use a strong `CASHPILOT_SECRET_KEY` and `CASHPILOT_API_KEY`, and back up `/data/.fernet_key`
- Set the reverse-proxy-aware environment variables below so cookies, client-IP logging, and session invalidation behave correctly behind TLS termination

These variables only matter when CashPilotClub sits behind a reverse proxy; a direct/private-network deployment can leave them unset:

| Variable | Default | Description |
|----------|---------|-------------|
| `CASHPILOT_TRUSTED_PROXY` | unset (off) | Opt-in. When set (`1`/`true`/`yes`/`on`), trusts the right-most `X-Forwarded-For` entry as the real client IP. Only enable this behind exactly one reverse proxy you control -- the header is otherwise attacker-controlled |
| `CASHPILOT_BASE_URL` | -- | The externally-visible base URL (e.g. `https://cashpilot.example.com`). Used by `CASHPILOT_SECURE_COOKIE=auto` to detect HTTPS |
| `CASHPILOT_SECURE_COOKIE` | `auto` | Controls the session cookie's `Secure` flag. `auto` sets it when `CASHPILOT_BASE_URL` starts with `https`; override with a truthy (`true`/`1`/`yes`/`on`) or falsy (`false`/`0`/`no`/`off`) value |
| `CASHPILOT_SESSION_EPOCH` | `0` | Unix timestamp. Bump it to mass-invalidate every existing session (e.g. after a credential leak) -- any session token issued before this timestamp is rejected |

### Worker URL Validation (SSRF)

Worker URLs arrive in the fleet-key-authenticated heartbeat and are later fetched with the fleet bearer token attached, so the UI validates every worker URL before contacting it:

- **Cloud-metadata addresses** (IPv4 `169.254.169.254`, IPv6 `fd00:ec2::254`) and loopback/link-local ranges are **always blocked**, regardless of policy.
- **DNS-rebinding guard**: hostnames are resolved and the resolved IP is re-validated before each request, so a name that points at a metadata or loopback address is rejected. The request then goes to that checked IP, so the name is not resolved a second time. A name that does not resolve gets no request at all, in every policy. IPv4-mapped IPv6 bypasses are normalized and caught.
- **Default policy is permissive**: LAN (RFC1918) and Tailscale (CGNAT `100.64.0.0/10`) workers keep working out of the box with no configuration.
- **No key over plain HTTP to a public host**: the UI sends no command to a worker URL that is `http://` to a host that is not private, and the worker sends no heartbeat to such a `CASHPILOT_UI_URL`. The private hosts are the same as in CashPilotClub Desktop and the Android app: loopback, RFC1918, link-local, Tailscale `100.64.0.0/10`, IPv6 ULA and link-local, single-label names, and names under `.local`, `.lan`, `.home.arpa`, `.internal` and `.ts.net`. `https://` works with any host. See [Plain HTTP only on your own network](docs/fleet.md#plain-http-only-on-your-own-network).
- **Opt-in `strict` mode** restricts workers to an explicit allowlist of CIDRs and hostname suffixes. See [Fleet Management](docs/fleet.md) for `CASHPILOT_WORKER_URL_POLICY`, `CASHPILOT_WORKER_ALLOWED_HOSTS`, and `CASHPILOT_WORKER_ALLOW_METADATA`.

<a id="what-cashpilot-will-never-do"></a>

## What CashPilotClub will never do

Three constraints are deliberate design decisions, not gaps waiting to be filled. They are recorded here because this is the file someone reads just before proposing to cross one of them.

**We will never hold your keys on a server we control.** Software that runs on your own machine, where key material never leaves it and the maintainers cannot read it, is a fundamentally different thing from a service that holds other people's secrets. The second is a regulated activity carrying licensing, capital and anti-money-laundering obligations. Staying on the self-hosted side of that line is a constraint we design around, not an oversight.

**We will never offer key recovery.** If you lose your encryption key or your passphrase, the data encrypted under it is gone. There is no reset link and no support route, because a recovery path we could operate would mean we could decrypt your data, which is the thing we just said we will not do. Saying this plainly is more honest than implying a safety net that does not exist. Back up `/data/.fernet_key`.

**We will never ship tooling that eases multi-account evasion.** Several providers forbid more than one account per household. Making evasion easy would put users at risk of forfeited balances for the sake of a feature we cannot make safe.

### For contributors

A pull request that adds any of the following will be declined with a link to this section:

- a server-held key, passphrase, or seed, including "remember it for convenience"
- a cloud sync or hosted-backup path for credentials or wallet material
- an automatic off-machine backup timer
- anything whose purpose is to make one household look like several accounts

The tempting version of the first one is real and will come up: once encrypted backup and restore exists, "just let the server remember the passphrase so restore is easier" is the obvious next request. The answer is no, for the reason above. Convenience that requires us to be able to decrypt your data is the exact thing this boundary exists to prevent.

The reasoning in full is in [Direction and Roadmap](https://geiserx.github.io/CashPilot/roadmap/).

## Verify an image

The images in the table below are signed with Sigstore. No key exists: a short-lived certificate names the GitHub workflow that built the image. Each signed image also carries a build provenance attestation, and the CashPilotClub images also carry an SBOM (a list of the packages in the image). Check an image before you run it.

Signing starts with the first CashPilotClub release after v3.3.0 for `drumsergio/cashpilot`, `drumsergio/cashpilot-worker` and `drumsergio/cashpilot-tunnel`. The other images in the table are signed from their first revision tag (`<version>-r<N>`) published after that. A tag published before signing started has no signature or attestation. For `drumsergio/cashpilot-teneo-beacon`, signing starts with `0.6.0-r2`.

Resolve the tag to its digest once, then check that one digest with both tools. A tag can move between two commands; a digest cannot.

```sh
digest=$(docker buildx imagetools inspect drumsergio/cashpilot:3 --format '{{.Manifest.Digest}}')
```

Check the signature with [cosign](https://docs.sigstore.dev/cosign/system_config/installation/):

```sh
cosign verify "drumsergio/cashpilot@$digest" \
  --certificate-identity https://github.com/GeiserX/CashPilot/.github/workflows/build.yml@refs/heads/main \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

Check the provenance with the [GitHub CLI](https://cli.github.com/). It reads the image from Docker Hub, so sign in there first (`docker login`):

```sh
gh attestation verify "oci://index.docker.io/drumsergio/cashpilot@$digest" -R GeiserX/CashPilot \
  --signer-workflow GeiserX/CashPilot/.github/workflows/build.yml
```

Both commands exit with an error when the image was not built by this repository's workflow, and also when the tag was published before signing started. Pin the digest that passed in your compose file (`drumsergio/cashpilot@sha256:...`), so the image you run is the image you checked.

The same commands work for every image in the table. Use a tag that the image publishes: only `drumsergio/cashpilot` and `drumsergio/cashpilot-worker` have the `:3` tag, and the others have exact version tags (the image's Docker Hub page lists them). Use the workflow file that builds the image in both `--certificate-identity` and `--signer-workflow`:

| Image | Workflow in `--certificate-identity` and `--signer-workflow` |
|---|---|
| `drumsergio/cashpilot`, `drumsergio/cashpilot-worker`, `drumsergio/cashpilot-tunnel` | `build.yml` |
| `drumsergio/cashpilot-xmrig` | `xmrig-image.yml` |
| `drumsergio/cashpilot-earnapp` | `earnapp-image.yml` |
| `drumsergio/cashpilot-anyone` | `anyone-image.yml` |
| `drumsergio/cashpilot-krig` | `krig-image.yml` |
| `drumsergio/cashpilot-srbminer-multi` | `srbminer-multi-image.yml` |
| `drumsergio/cashpilot-teneo-beacon` | `teneo-beacon-image.yml` |

To read the SBOM of the CashPilotClub images:

```sh
docker buildx imagetools inspect drumsergio/cashpilot:3 --format '{{ json (index .SBOM "linux/amd64").SPDX }}'
```

## Hardening Recommendations

1. **Use a reverse proxy with TLS** if accessible beyond localhost
2. **Set strong, unique values** for `CASHPILOT_SECRET_KEY` and `CASHPILOT_API_KEY`, and **back up `/data/.fernet_key`**: without it, stored credentials cannot be decrypted
3. **Do not use `--privileged`** for the CashPilotClub container itself
4. **Keep Docker Engine updated** on all hosts
5. **Use `--network host` only when necessary** (e.g., cross-subnet worker communication)
6. **Restrict Docker socket access**: do not mount it in containers that don't need it, and run the worker behind the shipped Docker socket proxy
7. **Review deployed service configurations**: CashPilotClub deploys third-party containers; review their security posture independently
8. **Back up your SQLite database** regularly (`/data/cashpilot.db`)
9. **Enable strict worker-URL mode** (`CASHPILOT_WORKER_URL_POLICY=strict`) for internet-exposed deployments, with `CASHPILOT_WORKER_ALLOWED_HOSTS` set to your worker subnets

## Responsible Disclosure

We follow coordinated disclosure practices. We will:

- Not take legal action against good-faith security researchers
- Work with you to understand and resolve the issue
- Credit you in the security advisory (unless you prefer anonymity)
- Not disclose the vulnerability publicly until a fix is available

## Break the fence

A standing challenge, for credit only. Try to get past the controls that hold an earner, on a lab install of your own. It costs nothing to enter, and it pays no cash.

**What you can attack.** The latest release of CashPilotClub, installed with the shipped `docker-compose.yml` on Docker, with default settings:

- **The LAN fence.** From inside an earner container on a fenced worker, reach an address the fence drops: your LAN, the host, a tailnet address or cloud metadata ([network isolation](docs/isolation.md)).
- **The socket proxy's policy.** Through the worker's filtered socket, get Docker to do something the policy refuses: a privileged container, a host folder outside the allowlist, a call the worker does not need, or a container without the worker's owner label ([security defaults](docs/security-defaults.md#docker-socket-proxy)).
- **The worker API.** Make a worker carry out a request that has no valid fleet key, or delete a critical volume without the owner's signed approval.

**What counts as a bypass.** A way to do what one of those controls says it stops, which we can reproduce from your steps. These do not count: a limit we already list in the [threat model](docs/threat-model.md#limits), a setting that turns a control off or weakens it on purpose (`CASHPILOT_ISOLATION=off`, a worker in `legacy` mode, Podman, `CASHPILOT_PROXY_BIND_MOUNTS` or `CASHPILOT_COMPOSE_DIR` set), and a bug in Docker or the kernel itself (report that upstream).

**Rules.**

- Test only on a lab install you own. Never test on someone else's machine, a worker that is not yours, or a provider's service.
- Use only your own accounts and data. Do not degrade anyone's service.
- Report privately, through one of the channels in [Reporting a Vulnerability](#reporting-a-vulnerability) (the same contacts as `https://cashpilot.club/.well-known/security.txt`). Do not post details until a fix is released.
- The good-faith promises in [Responsible Disclosure](#responsible-disclosure) apply to you.

**What you get.** No money. With your permission, your name goes in the advisory and in the Hall of Fame below.

### Hall of Fame

One line per valid bypass, oldest first: `YYYY-MM-DD · name or handle · control bypassed · advisory link`.

*No bypass found yet.*

## Acknowledgments

We thank the security community for helping keep CashPilotClub safe. Contributors who report valid vulnerabilities will be credited here (with their permission).

*No vulnerabilities reported yet.*
