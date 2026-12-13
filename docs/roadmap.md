# Direction and Roadmap

This page describes what CashPilotClub is today, what we intend it to become, and the
avenues we are weighing to get there, including the ones we have decided against
and why. It is written to be argued with. If a trade-off here looks wrong, open an
issue; the reasoning is laid out precisely so it can be challenged.

## What CashPilotClub is today { #what-cashpilot-is-today }

CashPilotClub is a **self-hosted dashboard for passive-income services**. You run it on
your own hardware (a home server, a NAS, a VPS), and it does three things:

1. **Deploys** Docker containers for services that pay you for idle resources:
   bandwidth sharing, DePIN nodes, storage, and compute.
2. **Collects** your earnings from those services' own APIs and dashboards, and
   stores the history locally in SQLite.
3. **Shows** it in one place, across every machine you run, with per-service and
   per-server drill-down.

Architecturally it is two components, always separate:

- The **UI**: the single dashboard. Collects earnings, schedules work, manages
  users. It has **no Docker socket** and cannot touch containers directly.
- One **Worker** per machine: drives Docker through a socket proxy, manages local containers,
  reports back over an authenticated heartbeat.

The catalog of services is plain YAML under `services/`, and it is the single source
of truth: the UI, the deployment path, the collectors and the docs all derive from
it. Credentials are encrypted at rest. Deployed containers run with all Linux
capabilities dropped, `no-new-privileges`, and a PID limit.

**What it is not.** It is not a hosted service, not a wallet, not an exchange, and
not a way to make meaningful money. What a service pays depends on your connection,
location and demand, and the dashboard shows what your own nodes report. Anyone
promising a figure is selling something.

## What we want it to become

> **The tool that makes running earning services on your own hardware safe,
> honest, and boring.**

Three words, each load-bearing:

**Safe.** Several of these services generate cryptographic material (a node
identity, a relay key, a wallet) that lives in a container volume and cannot be
recovered if it is destroyed. Making that impossible to lose by accident is the
single most valuable thing we can build. Since 1.5.0 the catalog marks those volumes
(`critical_volumes`) and CashPilotClub refuses to delete them without an explicit
override.

**Honest.** The passive-income space is full of inflated earnings claims, dead
services still listed as live, and referral links dressed up as recommendations. We
state no figure for what a service should earn, mark services dead when they die,
and check the catalog against reality on a schedule. What your own nodes earn is
what the dashboard shows.

**Boring.** Set it up, and it should keep working without you. Credentials that
expire should say so before they break. A service that stops earning should raise an
alert, not silently return zero.

## Where we fall short today

Being specific about the gaps, because they set the roadmap. The first three
below are closed; each says in which release.

### Deployment is stateless

Every redeploy rebuilds the container specification from the catalog YAML. Nothing
records what was *actually* deployed. If the running container differs from what the
catalog describes (a bind mount where the catalog declares a named volume, an
environment variable that was substituted at deploy time), the redeploy silently
produces a *different* container.

For a stateless bandwidth service that is harmless. For a service holding a node
identity it is destructive: the new container gets a fresh, empty volume, and the
key that represented months of accrued reputation or a held payout balance is no
longer attached to anything.

This is the root cause of the most serious class of bug in the project, and it is
not a key-management problem; it is a **memory** problem.

**Closed in 1.5.0** (avenue A below): the deployed spec is recorded, encrypted, and
a redeploy starts from it. Since 1.36.7 a redeploy that replaces a container also
keeps the mounts it has now, so a node edited by hand keeps its identity.

### Nothing knows which state is irreplaceable

Of the services in the catalog, only a handful hold something unrecoverable:

| What it holds | Consequence of loss |
|---|---|
| Node identity / keystore | New identity: registration, reputation and vetting progress reset |
| Storage node identity | Forfeits the accrued held-back payout balance |
| Relay keys | New relay fingerprint; any locked stake is stranded |
| A generated wallet | The volume *is* the money; there is no recovery |

**Closed in 1.5.0.** Each service declares these volumes as `critical_volumes`
in its catalog entry, with what they hold. Storj, Mysterium, Anyone Protocol,
ProxyBase Markets and Sia (hostd) declare them today.

### Volume deletion is unguarded

**Closed in 1.5.0.** Removing a service can delete its named volumes, and that
path now refuses any volume marked critical unless the request sets
`allow_delete_critical`. It also refuses when it cannot tell whether a volume is
critical.

### Collectors are fragile by nature

Some services expose a clean API. Others require scraping a dashboard, or a session
cookie copied out of a browser that expires in hours. When a provider redesigns a
page, the collector silently reports "cannot parse" and earnings stop being recorded
even though the service is still earning. This is inherent to the domain, but the
*handling* of it can be much better than it is. Avenue E below covers what has
shipped.

## Avenues

Each avenue below is a direction we could take, with the case for and against.

### A. Make deployment stateful

Record the specification that was actually deployed, and redeploy from that record,
with the catalog supplying only the image and defaults.

The precedence is worth stating exactly, because "the catalog is the source of truth"
is true of a *new* deployment and not of an existing one:

- **The catalog owns what a new deployment looks like**, and always owns the image, so
  upgrades still land.
- **The record owns what an existing deployment looks like**: its mounts, ports,
  hostname and env, because that is what is actually running.
- **Anything the operator supplies on this deploy wins over both**, or a rotated
  credential could never be corrected.
- **A missing or unreadable record falls back to the catalog**, which is exactly
  today's behaviour, and is logged rather than silently assumed.
- Where the record and the catalog disagree, the difference is **reported back**, not
  resolved quietly.

**For.** Removes the root cause of accidental state loss rather than detecting it.
Smaller than most alternatives. Fixes the related annoyance where a user must retype
paths from memory on every redeploy. Gives an audit trail of what was deployed when.

**Against.** The record can drift from reality if a container is edited outside
CashPilotClub. It does not help when a disk fails.

**Risk.** Low. The main hazard is trusting a stale record, which argues for pairing
it with a check against the live container rather than replacing that check.

**Verdict: do this first.** It is the highest ratio of harm removed to code written.

**Status: shipped in 1.5.0.** A redeploy that differs from its record logs the
difference.

### B. Guard the destructive paths

Mark volumes that hold irreplaceable state in the catalog. Before a redeploy
destroys a container, compare its existing mounts to the incoming specification and
**refuse** if a flagged mount would be dropped or replaced, showing the difference
and requiring an explicit override. Apply the same guard to volume deletion.

**For.** Catches drift from any source, including containers created outside
CashPilotClub. Costs no new privilege: mount metadata is already available to the
Worker. Prevents the one genuinely irreversible operation in the codebase.

**Against.** Adds friction to a routine action. Users learn to click past warnings.

**Risk.** Low, provided it **blocks rather than warns**. A warning at the end of a
long day is not a safety mechanism.

**Verdict: do this, and make it a block with an explicit override.**

**Status: the volume-deletion guard shipped in 1.5.0, as a block with the
`allow_delete_critical` override.** On redeploy we chose to keep the live mounts
(1.36.7) rather than refuse, so the container comes back on the same data.

### C. Encrypted backup and migration

Let the user export the irreplaceable state of a service as an encrypted bundle,
verify a bundle restores correctly, and move a node between machines.

**For.** The only avenue that survives disk failure. Migration between machines is
currently a manual, error-prone process. Users overwhelmingly do not back these
files up on their own, because nothing tells them the files exist.

**Against.** Reading key material out of a container volume is a genuinely new
capability for the Worker, the component that already drives Docker. It
must be designed so that a compromised installation cannot decrypt past exports.

**Risk.** The highest of any avenue, in two directions. Technically, it creates a
path by which secrets can leave the machine. Structurally, a tool that holds keys
invites the assumption that it can recover them.

**Where the passphrase lives, and where encryption runs.** The two supported modes put
the plaintext in different trust boundaries, so this has to be settled before the
constraints below mean anything:

- **Passphrase mode**: the passphrase is supplied by the operator at export time and
  never stored. Encryption happens on the Worker holding the volume, so plaintext key
  material exists only in that process, for the duration of the export.
- **Public-key mode**: the operator supplies only a public key. The Worker encrypts to
  it and never possesses anything that can decrypt the result, so a later compromise of
  the installation cannot read past exports. This is the stronger guarantee and the
  reason the mode exists.

Neither mode may persist the passphrase or private key. The private key never leaves
the owner's machine. The passphrase crosses once,
from the UI to the Worker, in the export or restore request that uses it, and is never
stored or logged. A compromised installation must be able to produce new exports it
cannot itself read.

**Design constraints, non-negotiable if we build it:**

- Encryption happens on the Worker. The UI handles the bundle as ciphertext only.
- The user supplies the encryption target: a public key, or a passphrase. **The
  installation must not be able to decrypt its own exports.**
- No scheduled or automatic export. A timer needs a stored secret, which
  reintroduces exactly the risk we are avoiding. Alert the user instead.
- No destination other than the response to the authenticated user. No cloud
  upload, no remote sync, no webhook.

**Verdict: worth building, after A and B, and only with the constraints above.**

**Status: export and verify shipped in 1.10.0, on the Worker API, with both modes
and the constraints above.** The bundle is ChaCha20-Poly1305; the passphrase mode
derives its key with scrypt. Restore from the dashboard (issue #741) takes passphrase
files only, creates a new container and volume on a box without the service, and
checks the files before it starts; key-sealed files and Storj stay on the command line
([backup.md](backup.md#restore-from-the-dashboard)).

### D. Keep the catalog honest automatically

A scheduled check already verifies that each service's website, referral link and
container image still resolve, and reports problems that need a human. Extend it to
notice services whose earnings have flatlined, and to distinguish "provider is down
today" from "provider is gone".

**For.** Catalog rot is the most common way a user silently stops earning. Automation
scales where manual review does not.

**Against.** Every automated check risks false positives, and a report that cries
wolf is a report nobody reads.

**Risk.** Low, if the distinction between *confirmed broken* and *could not verify*
is preserved rigorously: a link that redirects somewhere unexpected is not proof of
a dead service.

**Verdict: continue, carefully.**

**Status:** the weekly liveness check shipped in 1.4.0. Since 1.5.0 the dashboard
flags services that are running but no longer earning (`/api/earnings/flatlines`).

### E. Make collectors resilient and honest about credentials

Several collectors depend on values a user copies out of a browser. Some expire in
hours. Today nothing tells the user that, so a collector configured in the morning
can be dead by evening with no explanation.

Improvements worth making:

- Ask for the **durable** credential where one exists, not only the short-lived one.
- Show credential age and expected lifetime in the interface.
- Distinguish "your credential expired" from "the provider changed their page" in
  alerts, since they need different actions from the user.
- Keep a fallback only if it identifies the account balance unambiguously.
  Report a collector error when no verified pattern matches.

**For.** Directly addresses the most common support burden. Cheap.

**Against.** None of substance.

**Verdict: ongoing work, always worth doing.**

**Status:** credential age and expected lifetime are shown since 1.5.0
(`/api/credentials/health`), and since 1.42.0 a pasted token that carries its own
expiry (a JWT) is judged by that date.

### F. Broaden what can earn

Most catalog services sell **bandwidth**. Adding more of them to one connection has
diminishing returns: they compete for the same upstream, and several providers'
terms forbid running competitors alongside each other.

The genuine growth is in **different resources**: disk (storage nodes), and compute
(GPU rental). These do not cannibalise bandwidth earnings because they sell
something else entirely.

**For.** Higher earnings ceiling than any additional bandwidth service.

**Against.** Compute means real electricity cost, which can exceed revenue depending
on local prices and hardware. Storage means committing disk for months, since payout
balances accrue slowly and are forfeited if a node is abandoned.

**Risk.** Recommending a service that costs a user more in power than it earns would
be a serious breach of the "honest" principle.

**Verdict: expand deliberately, and publish a power-cost calculation alongside any
compute service rather than an earnings range alone.**

**Status:** net profit after power cost is reported since 1.7.0
(`/api/earnings/net`), and since 1.10.0 the fleet page says whether each machine
earns more than its electricity costs (`/api/fleet/economics`).

Mining entries state the miner and pool fees and explain how to check the
electricity cost. The pool pays a public address. Wallet keys and recovery
phrases stay in the user's wallet.

### G. What we will not build

**A hosted version that holds users' keys.** This is the clearest line in the
project. Software that runs on the user's own machine, where key material never
leaves it and the maintainers cannot access it, is a fundamentally different thing
from a service that stores other people's secrets. The latter is a regulated
activity with capital, licensing and anti-money-laundering obligations, and it is
not what this project is for. We stay on the side of the line where the user holds
everything.

To be precise rather than sweeping: the obligations that attach to holding other
people's keys depend on jurisdiction and on the activity. US FinCEN guidance
distinguishes a *user* from an *administrator* or *exchanger*, and in the EU, MiCA
regulates custody and administration of crypto-assets on behalf of clients as its own
service. The point is not that every hosted-key design is unlawful everywhere; it is
that it moves the project into a regulated category we have no intention of entering,
and that the design constraint is therefore deliberate rather than an oversight.

**Any key recovery service.** If a user loses the secret that protects an export
(the passphrase, or the private key matching the public key it was encrypted to), the
data is gone. Both recovery secrets are the user's alone. Saying so plainly is more
honest than implying a safety net that does not exist.

**Automatic multi-account setups.** Several providers forbid multiple accounts per
household, and tooling that makes evasion easy would put users at risk of forfeited
balances.

### H. Shipped and planned features

The checklist in [ROADMAP.md](https://github.com/GeiserX/CashPilot/blob/main/ROADMAP.md)
tracks these items.

- **Proxied copies** shipped in 1.69.0. An extra copy of an earner can leave through
  a proxy, so one box earns on more exit IPs. See [Proxied copies](proxies.md).
- **Auto-claim of daily rewards** is planned. CashPilotClub will claim the daily rewards
  of the services that offer one (Honeygain lucky pot, Grass daily check-in, and
  others) by itself. It will have a switch per service. The default is not decided
  yet.
- **P2P fleet management** is future work. One image runs on every box, and control
  is distributed across the fleet, so managing it does not depend on one central UI.
- **A supporter key** is built. It is an optional key for people who want to fund
  the project. Pasted in Settings > About, it shows a thank-you mark and nothing
  else, and CashPilotClub checks it offline, with no request to any server. Nothing
  in CashPilotClub is locked behind it. How supporters get a key is not set yet.

## How this improves things for users

Concretely, in the order a user would notice:

1. **You stop being able to destroy your own earnings by accident.** The most
   dangerous operations refuse to run without an explicit confirmation that shows
   exactly what would change.
2. **You find out what is precious.** The interface says which services hold
   something unrecoverable and where it lives, so backing it up becomes possible.
3. **Credentials stop failing silently.** You learn a credential is about to expire
   before it does, and when something breaks you are told whether to re-copy a
   cookie or wait for a provider fix.
4. **Moving to a new machine stops being frightening.** Export, verify, restore.
5. **The catalog reflects reality.** Dead services are marked dead; services that
   merely had a bad afternoon are not.
6. **Earnings stay honest.** No page states what a service should earn: the
   dashboard shows what your own nodes report. Power costs are stated for
   anything compute-related, and no service is recommended on the strength of
   a referral.

## Principles

When a decision is unclear, these resolve it:

- **The user holds everything.** No key we cannot lose, because we never had it.
- **Irreversible operations must be hard to trigger and easy to understand.**
- **Silence is a bug.** A service that stops earning should say so.
- **Honest numbers, including zero.** The only earnings figures we show are the
  ones your own nodes report, and zero is a real answer.
- **The catalog is the source of truth**, and it must be checked against reality
  rather than trusted.
- **Third-party containers are untrusted.** They run with minimum privilege, and
  additions to that privilege are justified per service, not granted broadly.
