# Security Policy

[Report a vulnerability privately](#reporting-a-vulnerability). To secure a
deployment, review the [defaults](docs/security-defaults.md), [verify the
release image](#verify-an-image) and [test network isolation](docs/isolation.md#check-it-from-the-dashboard).

## Supported Versions

| Version | Supported |
|---------|:---------:|
| Latest release | Yes |
| Older releases | No |

Only the most recent release line receives security patches. There are no LTS branches.

The shipped Compose files pin a `major.minor` release series. Run
`docker compose pull && docker compose up -d` to apply patch updates in
that series. Read [UPGRADING.md](UPGRADING.md) before changing series.
The `:latest` tag stays on 3.x. It will not take an installation to 4.0.

## Reporting a Vulnerability

Use [GitHub Security Advisories](https://github.com/GeiserX/CashPilot/security/advisories)
and select **Report a vulnerability**. You can also email
[info@cashpilot.club](mailto:info@cashpilot.club). Keep vulnerability details
out of public issues. Remove credentials and personal data from reports.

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

1. Send a private report by advisory or email.
2. We acknowledge it within 72 hours.
3. We assess severity with CVSS and identify the affected components.
4. We develop and test a patch. The commit type `security:` or
   `security(scope):` puts the fix in the Security release notes and
   triggers the update banner on older dashboards.
5. We publish patched Docker images.
6. After the embargo we publish an advisory and credit you if you wish.

We notify you before public disclosure.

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

The [Quick Start](docs/getting-started.md) keeps the control plane private.
New Docker installs apply a [LAN fence](docs/isolation.md#lan-isolation-by-default)
with nftables or legacy iptables. It blocks connections from earners to
the host, RFC 1918 networks, CGNAT and tailnet addresses, and cloud metadata.

The worker sets `cap_drop: ALL`, restores only approved capabilities for each
service, applies `no-new-privileges` and limits processes. Active and beta
catalog images use SHA-256 digests. Review custom image overrides separately.
[Verify the release images](#verify-an-image) before use.

### Docker Socket Access

The UI sends authenticated commands to the worker. In the shipped Compose
files, only `cashpilot-socket-proxy` mounts `/var/run/docker.sock`. Direct
access to that socket grants root control of the host.

In 4.0 the Rust socket proxy launcher verifies the policy packaged with
the image. [sockguard](https://github.com/CodesWhat/sockguard) 3.6.3, pinned
by digest, filters API calls and their request bodies. The
[policy and tests](docs/security-defaults.md#docker-socket-proxy) cover
ownership checks, permitted devices and capabilities, and command execution.
The proxy rejects privileged containers and mounts of the Docker socket.
Host networking remains available to the firewall helper and control probe.

Keep allowed host directories separate. The proxy requires exact paths
since [sockguard 2.4.10](https://github.com/CodesWhat/sockguard/security/advisories/GHSA-mf7f-7vq6-9w8f).
If one allowed path contains another, a compromised worker can still use
a symlink to reach host files. Include the Compose directory in this check.
Leave `CASHPILOT_COMPOSE_DIR` and `CASHPILOT_PROXY_BIND_MOUNTS` unset
unless you need them.

The worker runs as `cashpilot` (UID 1000) with `no-new-privileges`.
The entrypoint grants the group access needed for the socket.
Keep both Docker and the worker API private. If the worker status shows
*Docker access: direct socket (root on this host)*, review the
[upgrade steps](UPGRADING.md) or [app-store instructions](docs/app-stores.md#unraid-community-applications).
Check older Compose or Unraid installs, TrueNAS, Cosmos and manual `docker run` setups.

### Authentication

The UI hashes passwords with bcrypt and stores signed session tokens in
HTTP-only cookies. The viewer, writer and owner roles grant increasing
permissions. Container management requires a writer or owner.
Owners add, change and delete accounts under **Settings → Users**.
`CASHPILOT_ADMIN_API_KEY` grants owner API access.
`CASHPILOT_READONLY_API_KEY` permits reporting GET requests only.

Authenticated workers have the `fleet` role. Since 1.0.0 the UI issues each
worker a separate key at enrollment. It stores the key encrypted and
returns it once. After confirmation, heartbeats and commands use that
worker's key. Keep the shared enrollment credential (`CASHPILOT_API_KEY`)
separate from the admin key. Prefer [one-time enrollment](docs/fleet.md#add-a-server-with-a-one-time-token).

The login page has no password recovery, by design. Since 4.1, an owner can
reset another account's password under **Settings**, **Users**. When no owner
can sign in, a reset requires access to the server: run the
[recovery commands](docs/faq.md#forgot-password) in the UI container.

| Task | 4.0 | 3.x |
|---|---|---|
| Reset a password | `cashpilot users reset-password` | `python -m app.users reset-password` |
| Rotate the session key | `cashpilot users rotate-session-key` | `python -m app.users rotate-session-key` |

The 4.0 image has no Python interpreter. It also accepts both 3.x commands
and runs their Rust equivalents. Add the username after `reset-password`
to choose an account. To invalidate all existing cookies, rotate the
session key and restart the UI. If you supply the key through
`CASHPILOT_SECRET_KEY` or `CASHPILOT_SECRET_KEY_FILE`, change it at the
source and recreate the UI container instead.

An unclaimed EarnApp or ProxyRack device ID lets its holder add that device
to an account. Logs and notifications mask all but the last four characters
and omit the claim link. The owner's notification bell shows the full ID
and link. Container logs mask them for everyone except the owner. A writer
who deploys a device receives its claim step in the deploy response.
Only owners can see per-node earnings, identities and LAN addresses.

### Data Storage

The UI stores `/data/cashpilot.db` in a Docker volume. SQLite serves no
network listener. The default retention period is 400 days, with automatic
purging.

- The UI encrypts service credentials with Fernet. On first start it generates `/data/.fernet_key` unless you supply a key. Keep [the key outside the data folder](docs/encryption-key.md) with `CASHPILOT_ENCRYPTION_KEY_FILE`. This file takes priority over `/data/.fernet_key` and the restore variable `CASHPILOT_ENCRYPTION_KEY`.
- A key that decrypts none of the stored credentials stops startup. Failure to persist a new key also stops startup. In 4.0, `CASHPILOT_ALLOW_EPHEMERAL_KEY` lifts that only for an install that has an account and no stored credentials, and the server then saves no provider credentials. In 3.x it starts any install that has no stored credentials, and the server still saves new ones. After the next restart they are unreadable, and the server refuses to start. The separate `CASHPILOT_SECRET_KEY` signs sessions.
- On the worker, [`CASHPILOT_EARNER_SECRETS=file`](docs/earner-secrets.md) keeps supported catalog secrets out of `docker inspect`. Check worker logs for fallback warnings. Host root can still read the running process and secret volume.

#### Device IDs

**Settings > Device ids** retains deployment names and IDs after removal
until the owner forgets them. The UI records only `per_device` and
`identifier` values it sent to the worker. It excludes passwords, tokens,
keys and wallet seeds. It never collects these values from logs or files.
Identities reported by nodes are labeled separately and cannot be reused.
Each copy has one current identity and a limited history of changes.
Deleting a worker retires its IDs so a replacement can reuse them.

Only a signed-in owner can list or reveal these encrypted values. Every
reveal writes an audit entry first. Encryption protects the database file
alone. The running UI can decrypt the values.

API keys receive masked IDs. An admin API key cannot promote an owner,
change an owner's password or authorize a different image to receive a
recorded ID. Using an image outside the catalog and current deployment
requires the owner's password. Reusing an active device ID on another
machine also prompts the owner because a provider may merge or ban it.

### Network Assumptions

Keep the dashboard on loopback (`127.0.0.1:8080`). The combined Compose
file keeps the worker API internal. The worker-only file binds `8081` to
loopback by default. The [fleet port](docs/fleet.md#the-fleet-port) on
`8443` accepts TLS heartbeats and earnings imports only. Its port mapping
is disabled by default. Never forward these ports from the public internet.

Use a [private VPN or SSH tunnel](docs/home-network-security.md)
for remote access. Protect both directions of worker traffic. For a
reverse proxy, terminate dashboard TLS there and restrict incoming clients.
Use TCP passthrough for the separate fleet port. You can also
[protect sign-in with a CAPTCHA](docs/security-defaults.md#protect-the-sign-in-page-with-a-captcha).

Review these settings when you put a reverse proxy in front of the dashboard.

| Variable | Default | Description |
|----------|---------|-------------|
| `CASHPILOT_TRUSTED_PROXY` | unset (off) | Opt-in. When set (`1`/`true`/`yes`/`on`), trusts the right-most `X-Forwarded-For` entry as the real client IP. Several header lines count as one list. Only enable this behind exactly one reverse proxy you control. Otherwise clients can forge the header. |
| `CASHPILOT_BASE_URL` | -- | The externally-visible base URL (e.g. `https://cashpilot.example.com`). Used by `CASHPILOT_SECURE_COOKIE=auto` to detect HTTPS |
| `CASHPILOT_SECURE_COOKIE` | `auto` | Controls the session cookie's `Secure` flag. `auto` sets it when `CASHPILOT_BASE_URL` starts with `https`. Override with a truthy (`true`/`1`/`yes`/`on`) or falsy (`false`/`0`/`no`/`off`) value |
| `CASHPILOT_SESSION_EPOCH` | `0` | Unix timestamp. Bump it to mass-invalidate every existing session (e.g. after a credential leak). The UI rejects older tokens. |

### Worker URL Validation (SSRF)

A heartbeat supplies the worker URL. The UI validates it before sending a
command because the request includes the worker's bearer token.

- By default, LAN and Tailscale workers are allowed. Checks block loopback,
  link-local and cloud metadata addresses, including `169.254.169.254` and
  `fd00:ec2::254`. Leave `CASHPILOT_WORKER_ALLOW_METADATA` off.
- The UI resolves hostnames before each request, checks the result and uses
  that address without a second lookup. It normalizes IPv4-mapped IPv6
  addresses and refuses unresolved names.
- [Plain HTTP](docs/fleet.md#plain-http-only-on-your-own-network) is limited
  to private destinations for both commands and heartbeats. Use HTTPS for
  other destinations. URL validation still applies to HTTPS.
- Use [Fleet Management](docs/fleet.md) to restrict worker addresses to
  specific CIDRs and hostname suffixes with `CASHPILOT_WORKER_URL_POLICY`
  and `CASHPILOT_WORKER_ALLOWED_HOSTS`.

<a id="what-cashpilot-will-never-do"></a>

## What CashPilotClub will never do

**We will never hold your keys on a server we control.** You keep your
credentials and wallet material on your own systems.

**We will never offer key recovery.** We cannot decrypt your data. Back up
`/data/.fernet_key` or your external key separately. Keep any backup
passphrase in a safe place.

**We will never ship tooling that eases multi-account evasion.** Providers
can limit accounts per household. Breaking those terms can cost you your
balance.

### For contributors

A pull request that adds any of the following will be declined with a link to this section:

- a server-held key, passphrase, or seed, including "remember it for convenience"
- a cloud sync or hosted-backup path for credentials or wallet material
- an automatic off-machine backup timer
- anything whose purpose is to make one household look like several accounts

This includes storing backup passphrases on a project server for recovery.

The reasoning in full is in [Direction and Roadmap](https://geiserx.github.io/CashPilot/roadmap/).

## Verify an image

CashPilotClub signs the release images listed below with Cosign. A
short-lived Sigstore certificate identifies the GitHub workflow. Check
both the signature and the build provenance attestation. The main project
images also include a software bill of materials (SBOM). These checks
identify the build and its contents. Third-party catalog images have
separate publishers.

Signing starts after v3.3.0 for `drumsergio/cashpilot`, `drumsergio/cashpilot-worker` and `drumsergio/cashpilot-tunnel`. The dedicated socket proxy joins the signed builds in 4.0. The other images in the table are signed from their first revision tag (`<version>-r<N>`) published after that. A tag published before signing started has no signature or attestation. `drumsergio/cashpilot-teneo-beacon` is not signed yet.

Use the release tag from your Compose file. Resolve it once so both
checks use the same digest even if the tag moves. This example reads the
dashboard image from the shipped Compose configuration.

```sh
image=$(docker compose config --images cashpilot-ui)
digest=$(docker buildx imagetools inspect "$image" --format '{{.Manifest.Digest}}')
```

Check the signature with [cosign](https://docs.sigstore.dev/cosign/system_config/installation/):

```sh
cosign verify "drumsergio/cashpilot@$digest" \
  --certificate-identity https://github.com/GeiserX/CashPilot/.github/workflows/build.yml@refs/heads/main \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

Sign in to Docker Hub with `docker login`. This [GitHub CLI command](https://cli.github.com/manual/gh_attestation_verify)
reads the attestation from Docker Hub and checks the repository and
workflow names recorded when the image was signed.

```sh
gh attestation verify "oci://index.docker.io/drumsergio/cashpilot@$digest" -R GeiserX/CashPilot \
  --bundle-from-oci --signer-workflow GeiserX/CashPilot/.github/workflows/build.yml
```

Stop if either command fails. Pin the verified digest in Compose
(`drumsergio/cashpilot@sha256:...`) to run the exact image you checked.

For other images, use the published repository name and tag, then change
the repository in both verification commands. Use the matching workflow
below in `--certificate-identity` and `--signer-workflow`.

| Image | Workflow in `--certificate-identity` and `--signer-workflow` |
|---|---|
| `drumsergio/cashpilot`, `drumsergio/cashpilot-worker`, `drumsergio/cashpilot-tunnel`, `drumsergio/cashpilot-socket-proxy` | `build.yml` |
| `drumsergio/cashpilot-browser-chrome` | `browser-image.yml` |
| `drumsergio/cashpilot-xmrig` | `xmrig-image.yml` |
| `drumsergio/cashpilot-earnapp` | `earnapp-image.yml` |
| `drumsergio/cashpilot-anyone` | `anyone-image.yml` |
| `drumsergio/cashpilot-krig` | `krig-image.yml` |
| `drumsergio/cashpilot-srbminer-multi` | `srbminer-multi-image.yml` |

Versions 3.7.5 and 3.7.6 of `drumsergio/cashpilot`, `drumsergio/cashpilot-worker`
and `drumsergio/cashpilot-tunnel` were each built by their own workflow, from
their own branch. For these two versions, use the values below in place of
`build.yml@refs/heads/main` in `--certificate-identity` and `build.yml` in
`--signer-workflow`.

| Version | `--certificate-identity` ends with | `--signer-workflow` ends with |
|---|---|---|
| 3.7.6 | `release-3.7.6.yml@refs/heads/release/3.7.6` | `release-3.7.6.yml` |
| 3.7.5 | `publish-v375.yml@refs/heads/publish/v3.7.5` | `publish-v375.yml` |

Read the SBOM for the same dashboard digest on Linux amd64.

```sh
docker buildx imagetools inspect "drumsergio/cashpilot@$digest" --format '{{ json (index .SBOM "linux/amd64").SPDX }}'
```

## Hardening Recommendations

1. Use a [dedicated machine or VM](docs/home-network-security.md#4-dont-run-it-next-to-what-you-cannot-lose).
   Keep Docker updated. Use the supplied socket proxy and avoid privileged
   containers and host networking for earners.
2. [Set up an earner VLAN](docs/home-network-security.md#1-give-it-its-own-network-segment)
   and [test the router](docs/home-network-security.md#test-the-vlan).
   Run [Check isolation](docs/isolation.md#check-it-from-the-dashboard)
   after network or firewall changes.
3. Keep admin, session and enrollment secrets distinct. Back up
   [the database](docs/backup-restore.md) and [node identities](docs/backup.md).
   Store the encryption key separately.
4. For a fixed fleet, set `CASHPILOT_WORKER_URL_POLICY=strict` and restrict
   `CASHPILOT_WORKER_ALLOWED_HOSTS` to your workers.
5. Review each provider's terms and image. A VLAN cannot change your public
   IP. Where permitted, [route traffic through a dedicated proxy and cap
   usage](docs/home-network-security.md#choose-an-exit-ip-and-traffic-cap).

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
- Report privately, through one of the channels in [Reporting a Vulnerability](#reporting-a-vulnerability) (the same contacts as [`https://cashpilot.club/.well-known/security.txt`](https://cashpilot.club/.well-known/security.txt)). Do not post details until a fix is released.
- The good-faith promises in [Responsible Disclosure](#responsible-disclosure) apply to you.

**What you get.** No money. With your permission, your name goes in the advisory and in the Hall of Fame below.

### Hall of Fame

One line per valid bypass, oldest first: `YYYY-MM-DD · name or handle · control bypassed · advisory link`.

*No bypass found yet.*

## Acknowledgments

We thank the security community for helping keep CashPilotClub safe. Contributors who report valid vulnerabilities will be credited here (with their permission).

*No vulnerabilities reported yet.*
