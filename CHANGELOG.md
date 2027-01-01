# Changelog

Every release, grouped by what changed. Generated from commit history.

> **Upgrading?** Read [UPGRADING.md](UPGRADING.md) first. This file lists what
> changed; that one lists what you have to *do*. They are not the same, and this
> file cannot be trusted to flag breaking changes — only the commits that cut a
> major release carry a breaking-change marker.

Releases before `1.0.0` were recorded by hand and are kept verbatim in
[docs/changelog-0.x-handwritten.md](docs/changelog-0.x-handwritten.md).

## [4.0.7] - 2027-01-01

### Documentation

- Show how to update the Desktop app, and how to remove it without leaving the helper behind (#1660)
- Show where to stop a restored MystNodes node and which shell to use (#1656)
- Help Desktop users keep their MystNodes identity on restore (#1655)

### Fixes

- Count confirmed payouts when balances drop (#1643)
- Help Mac users keep Secure VM passwords during cleanup (#1659)
- Take the Secure VM off the network reliably when a check cannot finish, before sleep and after a network change (#1651)
- Keep Refresh working without Docker and retry slow Mac updates (#1657)

## [4.0.6] - 2027-01-01

### Documentation

- Record how people get on with the 4.0 server, and what is still open (#1649)
- Plan the Secure VM for Windows hosts again, and say what works today (#1647)

### Fixes

- Keep Settings in place and stop suggesting unnecessary login changes (#1653)
- Leave other virtual machines their network in the macOS guard (not in the app yet) (#1654)
- Skip a database read and a lock that requests did not need (#1652)
- Compare the image pins with the highest version, not the latest tag (#1650)
- Remove known security problems from the Teneo Beacon image (#1646)

### Testing

- Notice a wrong folder name or a false claim in every language (#1648)

## [4.0.5] - 2027-01-01

### CI

- Show how many known CVEs each pinned earner image carries, refreshed every week (#1619)

### Dependencies

- Move the Docker socket proxy to sockguard 3.6.3, the supported release line (#1617)

### Documentation

- Help Mac users check before the Desktop update, and 3.7 users find the security fix (#1630)
- Plan browser earners in containers, Linux desktop apps and Kubernetes (#1629)
- Say when Titan's Android app was last checked, like the other discontinued services (#1620)
- Count the two new HeroMiners pools in the translated start pages
- Regenerate the counts, ratings and English texts for the HeroMiners pools

### Fixes

- Clear up the false alarms and confusing texts a new user meets in 4.0.4 (#1641)
- Install the rebuilt XMRig, Anyone Protocol, KRig and SRBMiner-Multi images (#1642)
- Show the real cause after an update, not a wrong or unclear warning (#1638)
- Use CashPilot Club in user-facing UI, README, and top docs (#1628)
- Remove known security problems from the XMRig, Anyone Protocol, KRig and SRBMiner-Multi images (#1636)
- Record Honeygain automated suspension incident and update payouts research (#1625)
- Update CashPilot Club logo and banner to solid black plane (#1627)
- Say that the metrics page needs the key and stays on this computer (#1622)
- Install the refreshed builds of our five earner images (#1623)
- Give Docker and Podman commands that work on a clean Linux (#1621)
- Hide the whole payout address of another pool when part of it looks like a Quantus one
- Hide a HeroMiners payout address that has other text attached to it
- Retry a dropped HeroMiners connection in the Rust server
- Keep the HeroMiners payout address out of logs and errors when the pool repeats it
- Read HeroMiners Pearl and Quantus balances in the Desktop app
- Read HeroMiners Quantus balances in the Rust server
- Correct the HeroMiners payout and address-privacy texts for Pearl and Quantus
- Track HeroMiners Quantus balances
- Refuse a mistyped HeroMiners address before the request
- Track HeroMiners Pearl balances
- Update the CashFactory, URnetwork and Kryptex pages in 19 languages, so none shows old text (#1612)
- Update the start pages in 19 languages, so none shows old text (#1613)
- Update the app and catalog text in 19 languages, so none shows old text (#1614)
- Show setup advice that fits the services you install yourself (#1616)
- Update the export, on-chain and migration pages in 19 languages, so none shows old text (#1611)

### Maintenance

- Leave the translated service counts out until the review is done

### Other

- List CapaCloud, a marketplace that rents out whole NVIDIA GPUs (#1618)

### Testing

- Tell the comparison with the 3.x server about the two new HeroMiners readers
- Record the companion answers with the HeroMiners pools
- Fail the replay when a newer source lost a collector

## [4.0.4] - 2026-12-31

### CI

- Check what we install and publish every week, so a changed package or a missing signature is noticed (#1600)

### Dependencies

- Bump github-actions group across 9 workflows (#1607)

### Documentation

- Translate nine top provider guides into Chinese, Japanese, Korean, Thai, Vietnamese, Indonesian and Filipino (#1598)
- Translate nine top provider guides into Russian, Ukrainian, Turkish, Arabic and Hindi (#1597)
- Translate nine top provider guides into seven European languages (#1596)
- Align security, comparison, incident, guide and upgrade docs with 4.0 (#1599)

### Fixes

- On macOS, also end what a service started when the service ends just as its stop time runs out (#1609)
- Say how to claim a new device after a deploy, and leave no half state in the Secure VM and Desktop (#1603)
- Keep dashboard page views private, and stop the isolation check calling untested addresses blocked (#1595)
- Stop offering Nodepay, and link to the download page of the desktop app (#1602)
- Let Docker Compose 2.20.1 install CashPilotClub, and land the open catalog, image and Rust fixes (#1601)
- Keep commission rates out of public referral disclosures (#1605)

## [4.0.3] - 2026-12-30

We recommend this update to everyone.

### What changed

- Owner accounts: setting an owner's password, or making somebody an owner, now asks for your own current password. Scripts that do this need one more field, see the [upgrade notes](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md).
- Manage window: the form shows the saved settings of a running service, and says so when a change is not applied.
- Dashboard: a stop, start or redeploy shows right away. A service that you stopped no longer asks for attention, and the catalog lists it under Not running.
- Setup wizard: a deploy uses the wallet and the fields of its own window, also when a service window is open for the same service.
- Names and amounts: unusual characters in reported names are drawn correctly, and longer currency codes show in full.
- Mysterium: an amount that the provider does not send shows as unknown, not as zero.
- Install: the installer ends with the address of your dashboard and how to read the setup token.
- Reverse proxy: with `CASHPILOT_TRUSTED_PROXY=1`, a visitor's address with a port or IPv6 brackets is read correctly.
- Sign-in: when the database cannot be read, the server says so and no longer calls the password wrong.
- Backup guide: the check of a backup also works on 4.x.

### Documentation

- Turn bare web addresses into clickable links across the docs site
- Start all services together so the dashboard comes up

### Fixes

- Show saved settings and service states correctly, and confirm owner account changes (#1604)
- Show Mysterium amounts, the install address and the backup check correctly (#1594)

## [4.0.2] - 2026-12-30

### What changed

- Wallets: the node keeps its other settings when a wallet is added.
- Desktop on macOS: `--macvm install`, `--macvm daemon` and `--macvm remove` now stop with a message and change nothing.
- Socket proxy: it now refuses nested bind paths in `CASHPILOT_PROXY_BIND_MOUNTS` and `CASHPILOT_COMPOSE_DIR` at startup. It names both paths and exits until only one is kept.
- Worker: an upgrade no longer stops a Mysterium node that runs the image of an earlier release. If 4.0.0 or 4.0.1 stopped your node, the new worker starts it again.
- Worker: a fresh install now always connects to the dashboard. Before, a worker that started faster than the dashboard could stay disconnected until it was restarted.

### Documentation

- Show the film and every account first, and say what each version brings (#1589)

### Fixes

- Keep node settings when a wallet is added, and keep nodes running after an upgrade (#1591)

## [4.0.1] - 2026-12-29

### Fixes

- Read ProxyRack balances again (#1588)

## [4.0.0] - 2026-12-29

### What changed

- The server and worker now run in Rust. They keep your existing data folders, earnings history and keys.
- The server and each worker save a backup before upgrading. Restore it before going back to 3.7.
- The socket proxy now includes its policy. Upgrade the server first, then each proxy and its worker together.
- One Compose file covers the dashboard and local worker, including fleet servers. Remote workers still have their own file.
- The 4.0 images use the same names. The `:latest` tag stays on 3.x.
- A worker accepts the shared fleet key for enrollment only.
- Run `cashpilot users` on the server, `cashpilot retire` on a worker and `cashpilot backup` in either container. The old Python commands for these tasks still work.
- SIGHUP no longer reloads the catalog. The server and worker ignore the signal.
- A discontinued service’s balance now excludes confirmed cash-outs dated after the UTC day of its last reading.
- Desktop 4.0 is part of this release and has the same version as the server. Its files for macOS, Windows and Linux arrive after the server's files.
- The Windows files are not signed yet, so Windows can show "Windows protected your PC". Check the file first, then choose More info and Run anyway. UPGRADING.md has the steps.

## [3.7.5] - 2026-12-27

### Catalog

- Mysterium: the start command now selects the service types that the node offers: VPN, data transfer and monitoring. The node no longer offers the data scraping service. The service page and the [Mysterium guide](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/mysterium.md) say the same.

### What to do

- Update CashPilot and its workers to 3.7.5. Then redeploy Mysterium from the dashboard on each machine that runs it. A running node keeps its old start command until you redeploy it. The node keeps its identity and its data volume.
- If you created the Mysterium container by hand, add `--active-services=data_transfer,dvpn,monitoring` after the word `service` and create the container again with the same data volume.

## [3.7.4] - 2026-12-25

### Catalog

- Lower Honeygain's grade from C to D and stop suggesting it first. Its help centre says that an automated system can suspend an account and remove the balance. The guide has a warning. Honeygain still works as a service, and its referral link has not changed.
- Stop offering Noderr. Its Android app has functions that its website does not explain. Existing records and history stay. The [Noderr guide](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/noderr.md) says what we found and how to stop using the app.

### Install files

- The compose files of this release install the 3.7 images. The files first attached to 3.7.3 installed 3.6. If you downloaded them before 25 December 2026, 13:58 UTC, download the compose file again.
- Check the install files of a release each time it is published or edited.

## [3.7.0] - 2026-12-11

### CI

- Show AntGain as listed in the rival table now that the catalogue has it
- Open an issue when a rival catalogue ships a provider we do not list
- Leave the Anyone description for the pin bump, which must rebuild that image anyway
- Show the CashPilotClub name in every image's short description, within 100 characters
- Re-own the referral-terms-watch.yml schedule so it fires
- Re-own the unraid-template-mirror.yml schedule so it fires
- Stop Scorecard counting the Trivy log4j fixture as 8 live vulnerabilities

### Documentation

- Show the CashPilotClub name and current demo data in every screenshot
- Tell Tari miners where to verify shares
- Keep Tari sign-ups on the referral link and guard the docs
- Keep sources and recovery steps that need no provider sign-up link
- Point readers to the EarnApp deploy result and polish translations
- Explain where to find existing provider accounts and downloads
- Offer only the referral link where a provider has one
- Tell AI agents to offer only the referral link when a provider has one
- Never ask for the owner key in an agent chat, and say how the key reaches the shell for the schema curl line
- Give the Umbrel app its own removal steps
- Say the Umbrel app now runs a worker on the Umbrel itself
- Say a worker deployed earlier keeps its old referral code until redeployed
- List IPRoyal Pawns, which ended bandwidth sharing in 2026
- Say plainly that nobody else can transfer or archive the project yet
- Stop the README screenshot showing a dead provider as Down
- Name the maintainer by role in GOVERNANCE.md
- Write down who maintains the project and what happens if he stops
- Say Pawns stopped paying for bandwidth only, and that Titan is not read
- Point readers of dead-app guides to live apps that still pay
- Qualify IGM Guard defaults and scope the CashPilot pin claim to catalog images
- Stop saying IGM has no LAN isolation now that its 3.0.0-beta.10 ships one
- Point Umbrel users to the community store instead of a stale 3.4.0 package
- Show the Unraid and Umbrel installs next to the Compose script
- Name the component in commit descriptions, since the changelog drops the scope
- Point readers to tools and discounts that fit CashPilot (#1174)

### Features

- Let people who like CashPilotClub find a way to support it from About
- Add an optional supporter key that only shows a thank-you mark in Settings > About
- Put the Koinly, CoinLedger and CoinTracking referral links at the income export button, one click instead of two
- Run copies through a WireGuard VPN, closed to everything else
- Add a seller's whole proxy list in one paste
- Serve the dashboard under a trusted proxy's path prefix, for Home Assistant ingress
- Give the owner the OpenAPI schema and an API reference page, still closed to anonymous callers
- Pause the update banner for a week after a dismissal so daily releases stop nagging, but show security releases at once
- Move a phone's worker off its Android ID name to its install id
- List AntGain, Trees App and Kryptex Pool Ethereum Classic
- Make a new provider entry carry its terms, referral code and pinned image
- Record which providers pay a daily reward and whether their terms allow auto-claim

### Fixes

- Retry image signing on transient Rekor errors and fail verification fast
- Verify just-pushed signing bundles without waiting on Docker Hub referrers
- Keep supporter controls accurate while requests complete
- Keep the saved supporter key out of the config API and drop control characters from its name
- Say "no extra cost" in the Russian and Ukrainian referral notes, and catch any plain Koinly link
- Give the miner image publish jobs time for the longer signature wait
- Wait up to 20 minutes for Docker Hub to list a new image signature
- Show referral bonuses in the reader's language
- Align AntGain and Trees App copy with payout evidence
- Show Titan's published referral rewards
- Show DAWN's published referral shares
- Drop the last earnings figures and correct four other entries
- Show what each referral pays, and drop typical-earnings claims
- Keep provider sign-ups on the referral link
- Wait up to five minutes for Docker Hub to list a new image signature
- Start the Traffmonetizer move heading with "Domain move" again so its test finds the section
- Leave a fee source on the provider own site off the deploy card when it has a referral link
- Drop the referral sign-up link from credential hints that already link the provider
- Show only the referral link when a provider has one
- Build the relay image again on anon 0.4.11.0, the only release the vendor still serves
- Say CashPilotClub in the backup CLI, the key refusal and the version hint
- Say CashPilotClub on the import page, alerts and console help
- Send an isolated copy's lookups to its WireGuard gate's resolver
- Refuse a WireGuard edit whose running key cannot be read
- Use 1.1.1.1 when the WireGuard file's resolver is unreachable
- Close the review gaps in list import and the one-tunnel rule
- Stop a WireGuard file running twice through a second proxy or a race
- Keep one WireGuard file to one tunnel, and send every lookup through the VPN
- Keep a pasted list's refused lines and long hosts from leaking or hanging
- Translate the proxy list import into every locale
- Give the API reference page's links the proxy's prefix
- Handle CodeRabbit's tip review: parameter and mount clashes, the fleet note under a prefix, newline mount points
- Leave anything mounted under /data alone when re-owning a restore
- Give files a backup restore left to root back to the app's user at start
- Keep "its policy" next to the proxy when the status page also notes an unopenable socket
- Run the LAN fence and the probes when the worker cannot see its own container
- Keep the prefix off the app's own paths, clear a root language cookie, and guard CP_BASE
- Make an earlier id reveal stale before the in-use question opens, so it cannot fill the field behind the dialog
- List the fields of an optional request body on the API reference page
- Show a known security release when the newest tag is unknown, and keep the plain and security dismissals apart
- Read the release list page by page back to the running version, so a security fix behind a full page of plain releases is still found
- Read a locale file only for a known locale code, so no cookie or header can name a path outside app/i18n
- Let Tab reach the setup wizard's service cards and Space pick them
- Ask every yes/no question in one in-app dialog so Enter, Enter on Remove no longer deletes a node's data
- Name every copy's volume from the catalogue and report a copy volume that stayed
- Lock the copies box on older workers and report a copy volume left on disk
- Keep each copy's device id across updates in its own volume
- Send unMineable miners through our cashpilot-club code
- Close the last races between a phone's move and enrolment, alerts and pushes
- Keep a phone's key and alerts when two reports overlap its move
- Keep the residential-IP rule in MystNodes' new-user bonus
- Describe MystNodes' new level-based referral rewards
- Bump Runtipi tipi_version so existing installs see the 3.6.0 package
- Install 3.6.0 in the CasaOS and Runtipi packages, not 3.2.1 under a 3.6.0 proxy policy
- Report a docker.platforms value that is not a list, and redraw the guide stub before writing the guide
- Let a scaffolded entry's own test allow its retirement, and refuse a platform list that is not one os/arch per item
- Keep the rival watch from crashing on a broken layout, raising a quoted provider, or overwriting the overlap page after a failed read
- Pin AntGain among the entries that accept both home and hosting addresses, and drop its stale not-listed row
- Let an admitted provider be retired, and keep the scaffold from guessing a slug type or image platforms
- Keep the rival watch from raising a provider twice or reading a broken layout as empty
- Close the gaps the design review found in the intake check
- Refuse a list where a reward field takes one word, and a link on a co.uk lookalike
- Stop one malformed link from failing the whole catalog load
- Say which off-network earners are stopped on an operator worker
- Warn about stopped earners off an operator network too
- Translate the operator-network Fleet warning into every locale
- Flag earners set up for another network than the isolated one
- Emit explicit init: false for catalog opt-outs
- Stop proxylite killing itself on restart
- Name Repocket's Use this API key with Docker section in every translation
- Use the Nodepay V2 referral link and Repocket's Bandwidth sharing label

### Maintenance

- Format the signing test with ruff so the lint check passes
- Remove the last changelog.d file, which the release never reads
- Drop changelog.d, which the release never reads

### Testing

- Drop the guard's temporary exceptions now that the catalogue and app fixes are on main
- Catch sign-up links in reference definitions written without a space
- Recognize the ProxyRack reference article
- Catch alternate sign-up links on every page
- Cover every renamed line in process
- Write the test WireGuard file as a tunnel reads it back
- Match the review fixes in the copy and Test tests
- Prove a failed second insert rolls back the first
- Count a killed, unreaped companion as stopped in the teardown test
- Read strings by their delimiter and match calls across lines in the no-native-confirm guard
- Kill the demo server's whole process group when it does not stop in time

## [3.6.0] - 2026-12-08

### CI

- Install the Docker SDK so the README count check runs again

### Dependencies

- Move the Docker socket proxy to sockguard 3.0.0

### Documentation

- Regenerate the guide index for Storj's reworded minimum
- Credit symlink-safe binds to sockguard 2.4.10 and make the proxy upgrade step Compose-specific
- Render the guide link in Supported Services as a link
- Give phone owners the exact values and the recreate step
- Say how a phone reaches and checks the fleet port
- Clarify image cleanup before pruning
- Keep the last running image tag for rollback
- Verify old image tags are unused before removal
- Correct payout, image cleanup, and Desktop setup guidance

### Features

- Count visits with self-hosted Umami (#1165)

### Fixes

- Name unpaid earnings in Storj's minimum and narrow Vast.ai's support pro to one reported claim
- Correct five translations, Storj's payout threshold, Bytelixir's buyer checks and Vast.ai's support evidence
- Also refuse count markers indented by up to three spaces
- Validate notes before publishing version tags
- Keep GitHub Release notes in sync with the changelog
- Correct catalog facts across locales
- Update 19 languages to the changed English, so none shows old text
- Preserve drift checks and allow approved legacy replacements
- Report malformed catalog commands as validation errors
- Keep quoted arguments in proxied copies and drift checks
- Preserve command arguments and apply catalog validation
- Clear stale success before a new run
- Restore failed attempts beside saved alerts
- Restore the last attempt and its outcome
- Isolate collection marker writes
- Keep and report credential and collection status
- Update Pawns examples and Salad expiry
- Align verdicts with provider evidence
- Give providers credit for verified payouts

### Maintenance

- Raise image revision for the alpine 3.25 base

### Packaging

- Bump alpine from 3.24 to 3.25 in /images/xmrig
- Bump astral-sh/uv from 0.13.10 to 0.13.13
- Bump tailscale/tailscale from v1.106.3 to v1.106.4 (#1177)

### Testing

- Guard Oracle Cloud production DMI detection
- Use the shared command tokenizer in catalog tests
- Isolate the persisted attempt in restart tests
- Expect a distinct constructor failure
- Use active fixtures and cover retired Pawns

## [3.5.0] - 2026-12-04

### CI

- Say how long a green test job takes now

### Documentation

- Name the copy container in the restore lock message
- Keep every comment out of the pasted blocks
- Say why the restore lock could not be taken
- Keep both blocks working when pasted into zsh
- Hold the restore lock from stopping the UI until it is up again
- Start a second restore only after the first UI is up
- Run one restore at a time, each with its own copies
- Stop saying boxes and phones check the UI key today
- Say what the fleet lock wait bound really gains
- Restore only the keys this run staged
- Say how to fix a fleet key file other users can read
- Keep the last backup when docker exec cannot check for the fleet key
- Keep the last backup when the fleet key cannot be copied
- Tell in-place installs how to publish 8443, and list the fleet port as an app setting
- Say what the fleet port is and that step 2a ships first
- Add the OwnDataClub member badge (#1166)
- Clarify pending payouts and Mysterium DMZ exposure
- Clarify the January push cutoff
- Say in every translated getting-started page that each server starts in announce only
- Link the receipts key to the on-chain page, not a heading translations lack yet
- Specify valid Kryptex rig names
- Start lolMiner setup in the download folder
- Verify and unpack lolMiner before running it
- State the plain-http risk of a token and match the design to the build
- Drop a redundant client-id condition from the onboarding design
- Answer the design review: token claim in one transaction, no shared key to a token worker, strict command fields
- Build fleet upgrades on the shipped updater, opt-in per worker, and add servers with one-time tokens
- Include both complete image references during migration
- Point upgrades to the pinned source templates
- Apply the policy before upgrading the worker
- Say only the TrueNAS app lacks the socket proxy
- Explain first launch and external workers
- Mark the translated Docker setup guides current
- Refresh the installer from each published release
- Install CashPilot with a verified Docker command
- Show the OpenSSF Scorecard in the README
- Say which copies stay in the old tunnel, and fix the real-Docker test's settled check
- Match each payout to a distinct deposit
- Check synced deposits before excluding payouts
- Keep payout valuations when wallets already sync
- Explain how to avoid duplicate and missing Koinly payouts

### Features

- Let boxes check they talk to the real UI over a TLS 1.3 fleet port
- Run the Secure VM for CashPilot Desktop on Linux
- Write the whole setup command for a new server in Add a box
- Say a payout looks overdue when a fixed-minimum service has held the balance above it for a week and nothing ever arrived
- Let a new server join with a one-time token instead of the shared key
- Make updates from the dashboard opt-in per server, with a lock the server sets itself
- Show whether anything ever reached each payout address
- Cover four more Kryptex Pool options
- Package the dashboard with separate Linux workers
- Surface missing managed deployments with redeploy and forget actions
- Read minted wallet addresses via narrow catalog-driven worker primitive

### Fixes

- Wait for Docker Hub to show a new image's signature before failing
- Start the guard timer only after the network watcher counts, so install connects the guest in time
- Cap a provider that doesn't pay at D, a container ban only at B
- Preserve removal retries for proxied copies
- Keep interrupted removals and saved specs consistent
- Give whole-service removal time to finish
- Preserve service data and recorded specs
- Defer repeated SIGTERM during cleanup
- Reap companion servers on termination during startup
- Exit unsuccessfully when the main UI fails to start
- Check demo startup and correct CI inputs
- Keep claim figures in one unit and past Grass payouts out of USDC
- Scope collector observations to the current account settings
- Preserve historical labels and guard account tiers
- Apply provider minimums and record the right currencies
- Read account data only from executable scripts
- Require an active account data statement
- Keep account assignments distinct and preserve refresh order
- Keep legacy balance parsing within each script tag
- Keep balance matches and queue errors tied to their source
- Preserve pending actions during currency changes
- Use verified balances and refresh pending conversions
- Clarify Titan and Nodepay rating notes
- Sync guide index and provider limit tests
- Refresh Repocket translation source stamps
- Correct provider limits and setup guidance
- Bind the fleet port like the dashboard and keep a stuck setup off the exit path
- Keep the restore lock while the copy container may still run
- Keep the closed fleet port message readable when no port number is known
- Never reopen the database for an import queued past the close
- Let a stop() after an over-budget one wait for the drain, not raise
- Remove the restore's copy container before the lock goes
- Bound the shutdown wait for earnings imports to 1 s
- Make overlapping stop() calls wait for one stop
- Keep stop() inside its 8 s budget when the server ignores the cancel
- End uvicorn's grace period before stop() gives up
- Let a cancelled earnings import finish its write
- Bound stop() to 8 s, inside Docker's 10 s stop grace
- Run the earnings import on its own connection
- Drain requests on every stop, and close connections only after
- Roll back an earnings import that is cancelled mid-write
- Let a stop() its caller gave up on leave the drain running
- Keep the dashboard's TCP port even when a uds is set
- Read the dashboard port with uvicorn's own parser too
- Reach uvicorn's click command without importing a main module
- Finish the failure-path drain even when stop() runs out of time
- Read the dashboard host with uvicorn's own parser
- Let requests in flight finish before a failed fleet server stops
- Bind the fleet port where the last --host puts the dashboard
- Answer 503 on every loop once the fleet server stopped
- Never take the fleet lock after its deadline
- Close fleet connections still in their TLS handshake when the server fails
- Remove a partial fleet key when its in-place write fails
- Stop saying the fleet key keeps impostors out before any client checks it
- Never replace a published fleet key where hard links fail
- Stop waiting for a fleet lock another process holds
- Say the fleet port is closed, whether it never opened or stopped later
- Say how to clear the lock file the TLS leaf needs
- Keep the fleet port from breaking the dashboard or advertising a dead port
- Word the bad fleet port setting cleanly and say where off works
- Offer the fleet port only while it is open, and say when its key cannot be read
- Cut the guest when the network watcher stops, and start a restarted guest only on a fingerprint that was read
- Restart netwatch at once after a failed count write, and start it with the guest
- Count network events even while net-changed waits, and never as a quiet network when no watcher counts them
- Void a guard pass on any network event, not only on a changed network
- Take no egress IP from a curl that failed
- Write each ledger entry before the change it records
- Lower the link before Desktop's Undo waits for the guard lock
- Lower the link even when the config cannot be read
- Hold Desktop's Stop under /run when the disk takes no marker
- Hold a server stop's cut through the wait for the guest
- Publish a cut or a new gen to status.json when it happens
- Kill the guest at once when its link cannot be proven down
- Cut and hold a leak the moment a probe answers
- Take back a server self-test result saved across a cut
- Keep a guard restart from starting the guest after Stop
- Take Undo's short way only when no ledger was ever written
- Let Undo finish without pgrep when no guest can have started
- List the trusted-zone entry and the user as removed only once they are gone
- Say ready only once the guard's last result is ok with the link up
- Check for an install again once the install lock is held
- Keep Undo's commands until every cleanup reads back
- Lower the link before Stop or Undo waits on the guest
- Void the last proof on every raise after a cut
- Cut a confirmed leak before anything that can fail
- Check a raise again before the fence lock goes
- Never take a failed firewall or route read for an empty one
- Drop every fenced destination on the host after a rewrite
- Report host firewall rules as removed only once they read back gone
- Call a Desktop install ready only once the guard passed and no leak was found
- Record the FORWARD policy change before making it, and undo it with forwarding
- Keep Undo from deleting a Desktop install that is still running
- Save a new network's path inputs only after its cut is proven
- Make Tailscale proxy tunnels use post-quantum handshakes
- Retain refusal evidence by source and retry push acknowledgement
- Preserve refusal evidence through missed heartbeats and restarts
- Write account-disabled pushes in the owner's language
- Recheck pending delivery before sending
- Retry delivery without discarding account evidence
- Retain newer account evidence through failed writes
- Keep account-disabled alerts consistent across workers
- Keep tariff drafts visible when costs fail
- Deploy the instance counts preflight assessed
- Fit long box names in narrow placement tables
- Discard fleet refreshes started before a heat save
- Preserve heat drafts and bound deploy preflight waits
- Keep dashboard and deployment feedback accurate
- Preserve escaped tags inside Android markup
- Match padded Android tags without losing relative formats
- Keep paired tags with a space before > after a percent
- Preserve source hashes in locale-wrapped JSON
- Preserve locale wrappers and tags after percentages
- Keep Android space flags and JSON message paths intact
- Validate locale inputs and relative Android placeholders
- Preserve watchdog state when Docker starts time out
- Keep watchdog evidence through gate cleanup and moves
- Keep an unconfirmed gate stop from rearming a cap
- Retain watchdog holds when Docker inspection fails
- Preserve watchdog holds across uncertain Docker outcomes
- Preserve watchdog holds during starts and moves
- Push and open the nightly translation PRs as GeiserX, so the job keeps running
- Send the income export reminder only in January
- Refuse a release tag part the comparators cannot read
- Accept only the vMAJOR.MINOR.PATCH tags the releases publish
- Refuse a release tag whose parts are not all numbers
- Drop only a blank key, keep any other value as configured
- Read a blank key as unset in env-info and cashpilot-vm too
- Treat a blank CASHPILOT_API_KEY as unset
- Leave a malformed worker version unjudged, show one v
- Show the worker's own version on its update card
- Keep a trip recovery finds at the rollback in the move record when its hold is refused
- Write a hold the move record owes before reading the source gate
- Hold a move whose record owes a hold even when its source cannot be looked up
- Read the destination trip file before a failed source lookup ends recovery
- Hold a known destination trip before a failed source lookup, and bound a wait on an unreadable trip file
- Settle a move recovery cannot stop or read instead of retrying it every pass
- Keep checking a server past its confirm window, since it can still finish
- Tell the owner how a server that still runs the worker rejoins
- End the panel's wait for a server that never used its own key, and report a failed revoke of the previous token
- Show Revoke only for a live token, and count a probe only when this worker answers
- Let a revoke answer change only the token it was for, and stop a poll already on its way
- Keep the Add a box panel on the token it shows, and end its wait when the server is gone
- Keep a gate's trip exit read during the stop when the gate is gone by the next lookup
- Never read a gate already killed before its trip read as clean
- Read each sidecar on its own and count a gate with no exit as not known
- Hold a copy whose gate is gone, killed or unreadable
- Keep the trip markers in step with removals and clears
- Refuse to move a copy Docker reports as paused
- Keep the cached receipt when the last re-read fails
- A drop during the day makes that day's low unknown
- Update 19 languages to the changed English, so none shows old text
- Leave a fresh database's payout evidence and startup log alone
- Count a drop overnight as money leaving
- Restart the week at any drop and forget evidence an older build touched
- Ignore a day whose stored low contradicts its balance
- Judge only the newest run and show the newest receipt
- Warn only when the balance kept growing above the minimum and a fresh check still finds nothing
- Say on the Payouts page when it calls a payout overdue
- Tell the owner how to recover a token-enrolled worker whose key no longer decrypts
- Name both heartbeat refusal messages literally so the key check sees them
- Write each heartbeat only to the worker row it was checked against
- Refuse an IPv6 zone or a control character in the dashboard URL
- Let a token heartbeat update only the worker row its claim made
- Make removal one transaction and read each enrolment decision from one snapshot
- Keep a removed server's token from deciding its next enrolment, and check the setup command against the server it runs on
- Flush a trip record that already names the copy before trusting it
- Retry a refused stop of a trip-held copy from memory until it stops
- Keep stopping a trip-held copy whose records the disk refused
- Keep a hold the live move could not write owed through recovery
- Hold a moved copy on any sign of a trip of the tunnel its clone ran in
- Update 19 languages to the changed English, so none shows old text
- Enforce pending holds until watchdog state settles
- Preserve pending source checks during move recovery
- Keep a destination watchdog hold on rollback
- Verify readiness before clearing an owner stop
- Recheck committed copy moves before retirement
- Recover interrupted copy moves and preserve watchdog holds
- Send no figure for a platform nothing has measured
- Keep a late save from reloading another box's card, and tell locked servers to update outside CashPilot
- Pin the new worker compose file for the VM and read the lock variable by name
- Keep another box's update button off after a failed mode save
- Read malformed heartbeats as unknown, keep the mode on client ids, and let the worker judge its own lock
- Stop and pause both chains when Etherscan refuses the key or rate-limits it
- Read Ethereum uncle rewards before saying nothing arrived
- Say "nothing received yet" only when every credit was read
- Validate translated counts and referral disclosures
- Distinguish external miners and disclose referral commissions
- Keep external miners on the manual collection path
- Classify Kryptex GPU balances as pool accruals
- Use the current Kryptex fees and account format
- Read an isolated source's inner again after its gate
- Refuse the cap's start when a legacy tunnel trips during its copy's move
- Hold every copy that moved out of a tunnel that tripped
- Write a read trip's holds before recovery stops the tunnel
- Hold every copy behind a trip recovery reads from the trip file
- Read a destination's trip before recovery drops a move half that ran behind it
- Keep installed workers on the matching proxy policy
- Pin the dashboard and worker to released versions
- Say the Blockcast code also goes in its signup URL
- Record which providers run no referral programme
- Preserve the worker API and first-run setup
- Declare the package submitter
- Close the database handle before starting the dashboard
- Refresh the README in its own release step
- Expose Forget error translations to the catalog audit
- Confirm fleet inventory before forgetting a deployment everywhere
- Keep saved routes while their proxy copies are registered
- Keep replacement deployments when a forget check races a change
- Show missing deployments and verify absence before forgetting them
- Clear a redeploy's trip record under the marker lock
- Stop a watchdog-held copy that still runs after its stop failed
- Retry retirement of stopped legacy tunnels
- Retry failed gate cleanup without discarding watchdog exits
- Bound retries when a staged tunnel keeps exiting
- Update 19 languages to the changed English, so none shows old text
- Refuse a downgrade while a tunnel replacement is left unfinished
- Hold for an updater whose start may still arrive, and let recovery rewrite its records
- Gate only the first record of a move or promotion
- Keep moves held while Docker cannot say whether a downgrade runs
- End the downgrade hold for an updater that was created but never started
- Keep the downgrade hold while its updater runs, as Docker reports it
- Hold copy moves only while none runs, and judge series tags by the release they pull
- Start no copy move or tunnel promotion while a downgrade runs
- Refuse an update to 3.4.0 or older while a copy move or tunnel promotion is half done
- Clear a held copy's stop after the successor's last read again
- Read the successor's tunnel again after a held copy's stop is cleared
- Keep held copies held until their move commits, and free stuck asides and backups
- Check the record clear after a recovery promotes the successor again
- Keep a promotion record whenever recovery cannot read or clear it
- Roll a promotion back only on a definite lost exit, and say when its record stays
- Give the final name back only while no copy moved into the successor
- Settle promotions a worker exit left half done
- Never stop an old tunnel a second time after its successor's last check
- Re-check a successor before deleting the tunnel it replaces
- Keep new watchdog trips across inner start retries
- Preserve a new watchdog trip during owner rollback
- Keep a tunnel an unheld peer still needs
- Preserve watchdog evidence through restart rollback
- Record member holds before refusing a cap restart
- Preserve destination trips when the cap sends settings
- Keep a new trip even when the owner retries the old one
- Remove a failed gate when Docker refuses its stop
- Preserve a replacement gate that trips before readiness
- Resume copies after an empty destination loses its gate
- Report an expired session as an auth error, not a crash
- Let a clean shutdown finish settling a heartbeat start
- Settle an unanswered heartbeat start before its tunnel can restart
- Wait for an unanswered start in a failed redeploy's rollback
- Keep the heartbeat replacing obsolete tunnels and reporting every proxy
- Only hold absence for a fresh routed move
- Distinguish partial inventory from proxy traffic samples
- Require verified Docker inventory before showing Missing
- Stop promptly when the tunnel already changed runs
- Tolerate a transient gate inspect timeout during isolated starts
- Read deployment placements only when a managed service is unseen
- Gate missing-row Redeploy button on owner role
- Translate proxy recovery skipped reason for changed deploy target
- Require isolated gate to be serving after earner start
- Reject padded SERIAL_DEVICE so check matches container env
- Fall back to catalog default when SERIAL_DEVICE is absent from record
- Preserve saved clones and give new tunnel runs time
- Free copy moves blocked on an unready destination
- Keep retry alerts on the legacy copy that failed
- Keep interrupted recovery retryable through final checks
- Preserve interrupted moves through late failures
- Keep a legacy retry error off held destination copies
- Stop the clone when a watchdog trip prevents rollback
- Recover interrupted moves when a tunnel goes down
- Keep a readiness refusal's 409 when a proxied deploy rolls back
- Carry a stale staged tunnel's recorded address when the final tunnel has none
- Keep the recorded address through a stale staged replacement, and put the original back over a dead clone
- Move legacy copies on a ready legacy tunnel's settings when the obsolete shared one has no exit, and drop an orphaned empty backup
- Bring a watchdog hold back with an undone move, and close a move record only once the saved ID is written
- Save the original as the copy again when a move is undone
- Keep a held copy held when its move fails late, and never start a copy its own deploy replaces
- Undo a change whose successor Docker cannot read, and check a cap-held copy's own tunnel for a trip
- Keep watchdog trips, redeploy asides and promotions intact through interrupted changes
- Resume cap-held copies, hold every moved copy, and report a held tunnel's failed replacement
- Refuse a proxied redeploy over an unsettled aside before stopping the copy
- Hold the copies that moved when the source trips and a later move fails
- Hold only the copies a staged source's trip reaches, and keep a done move done
- Hold copies a staged source's trip reaches, and never fail a done move on cleanup
- Close the gaps the second review found in copy moves
- Let a committed redeploy's copy move while Docker keeps its old earner
- Hold a tripped backup tunnel's copies before moving them
- Clear a held copy's stop inside its move, before the original goes
- Keep a moved copy's original while its isolated tunnel's gate is down
- Report why a copy move failed even when its clone cannot be removed
- Keep a copy Docker started when the start's answer was lost
- Finish interrupted tunnel replacements
- Recover promotion with an empty backup
- Resume interrupted tunnel replacements
- Preserve originals until replacements are ready
- Include the worker reason in proxy recovery alerts
- Make older tunnel replacements recoverable
- Never start a v3.2.1 isolated tunnel or its copy as it is while its replacement waits
- Recreate each isolated copy made by v3.2.1 once, so its lookups get their own resolver
- Keep an isolated copy's lookups off the box's own IP on Docker engines before 25.0.5
- Finish the off-mode advice with the steps it skipped
- Tell users to recreate the worker after changing CASHPILOT_ISOLATION
- Keep provider exception text out of warnings
- Redact exact credentials before pattern rewriting
- Redact longer credential values before their substrings
- Keep failure suppression independent and redact stored values
- Deduplicate fleet-key warnings and omit provider text
- Expose redacted credential and fleet-key failures
- Relayout collector inline confirmations
- Relayout when the outer collector fold opens
- Relayout collector cards without ResizeObserver
- Lay out deep-linked collectors before scrolling
- Use one exact collector desktop breakpoint
- Align collector keyboard and visual order
- Avoid sharing default SSL context when a client cert is provided
- Preserve partial verify overrides and key SSL context cache on SSL_CERT_FILE/DIR
- Skip default SSL context creation when verify is passed explicitly
- Tell users to recreate the container after an environment change
- Reject future earnings and clarify payout and reminder guides
- Refuse a receiver mapping that is not SERIAL_DEVICE, end the env-file loop, keep the reader bell available
- Treat an empty referral-terms baseline as missing
- Say when the referral-terms watch ran without its baseline
- Guard non-dict JSON and invalid numeric values as KIND_SHAPE
- Classify shape changes as KIND_SHAPE in remaining ten collectors
- Keep a HEAD 404 when the GET that should confirm it fails
- Confirm a HEAD 404 with GET, so ocean is not reported dead
- Skip host cgroupns probe behind the socket proxy
- Update 19 languages to the changed English, so none shows old text
- Require two consecutive collector notices before pushing
- Keep the CPU cap when an affinity limit hides CPUs
- Say how old each balance is, and warn when it is stale

### Maintenance

- Format the ratings cap test
- Format the import writer's signature
- Format the restore volume snapshot helper
- Apply the pinned formatter to copy recovery

### Other

- Keep Repocket observations and recoveries in account order
- Reject stale Repocket collector writes after account changes
- Use current-account balances for Repocket payouts
- Keep Repocket payout history when its email is unchanged
- Deduplicate receipt refreshes and honor script line endings
- Reject incomplete PacketStream assignments
- Space out incomplete receipt refreshes
- Keep valid receipt answers and skip inactive scripts
- Roll back a failed earnings import on Exception only
- Run the earnings import on the shared connection again
- Link to the Umbrel App Store submission
- Rate longevity fair from the dated governance contract
- Bring the listing up to date with the live micronode docs (#1071)

### Performance

- Stop reparsing the catalog in every socket-policy test
- Cut cashpilot-ui peak memory via incremental vacuum and shared SSL context

### Testing

- Detect cuts past the 5-entry history and close three timing gaps
- Take the per-destination host drops out of the no-host-drops variant too
- Prove each layer of the Desktop fence on a real KVM runner
- Cover graceful removal of restored services and proxied copies
- Check unknown lifetime through the endpoint
- Pin the dual-stack test's TLS client to TLS 1.3
- Time the stop budget on a controlled clock
- Catch ';#' comments and zsh errors in the pasted blocks
- Find the restore's up -d inside its subshell
- Take a free descriptor past 1024 instead of overwriting fd 1100
- Make the stop-timeout test fail when STOP_TIMEOUT is ignored
- Give dashboard_host the image CMD as sys.argv holds it
- Read the lock holder's pipe with a selector, not select()
- Fail instead of hanging when the lock holder never says it holds the lock
- Keep the fleet port off in every test, whatever the shell exports
- Kill and reap every race-test child when the test fails
- Prove a failed fleet server closes its connections and its socket
- Cover the port clash, the start race, the serving task and loose keys
- Stub only iptables-save in the leftovers read test
- Reach the server proof's probes before asserting the rerun
- Make the network-change test fail when the retry is gone
- Keep every root path under the test's own folder
- Name the commit the server seed golden came from
- Prove a guard raise under way cannot undo Desktop's Stop
- Retry a self-test whose guest write failed through the guard's own gate
- Require the cut count to rise at the lower and again by the end
- Pin six systemd-host tests to a host that is not Unraid
- Require the repaired FORWARD jump at position 1
- Model a missing chain in the host test that has no proven cut
- Check what FORWARD does with a policy-routed prefix, not that a drop line exists
- Assert which units a Desktop install enables for boot
- Pin initial branch in literal-path stray test
- Catch missed session writes and async loop suspension
- Verify worker imports at their copied image paths
- Make session, worker, and test isolation regressions fail
- Keep the heartbeat identity tests off the session database
- Pin that a failed staged move recovers on the next beat
- Keep an owner's Start when a source trip follows a refused removal
- Nothing measured gives no total and names every platform
- Check removal guards in the function that runs them
- Free the settling start even when a heartbeat test fails
- Keep the removal guard audit across inventory reporting
- Exercise the tunnel replacement guard on a real daemon
- A copy a trip reaches mid-move stays held in the old tunnel
- Drive the current bell code in the recovery-reason escaping test
- Teach the removal-guard map about the gate check and _undo_clone
- Guard the inner DNS chain's priority and document the bounded heartbeat wait
- Cover interrupted move removal guards
- Check recovery reason escaping in Fleet and the bell
- Preserve the empty-key override during recovery
- Support inline layout in the fake DOM
- Check the recreate command in the strings themselves, in every language
- Name the receiver the serial deploy maps
- Give the row and claim-modal checks the readingAge helper they now call
- Keep reset-day coverage stable across midnight

## [3.4.0] - 2026-12-01

### CI

- Bump the github-actions group with 6 updates (#1040)
- Sign every image and publish :MAJOR, so users can prove an image came from this repo
- Ship the compose files as signed release assets, so an install can prove its file is untouched
- Stop images with a fixable critical vulnerability before they reach a release
- Narrow Scorecard permissions and correct action tag comments
- Upload the report even when signing the published result fails
- Say the top level is read-only, not empty
- Make every workflow read-only at the top level and pin every action by commit

### Documentation

- Say a stale proxy policy also stops GPU deploys
- Count Blockcast BEACON among the tracked self-managed nodes
- List Kryptex Monero in the Kryptex Pool coins table
- Bump zensical in /docs in the docs_toolchain group (#1039)
- Describe the density penalty as onocoy computes it, and keep Compose options in the policy step
- Count every station within 50 km, and name the worker-only file in the policy step
- Set the Unraid worker's bind list too, not only restart it
- Stop the old bound containers before checking the entries
- Recreate the worker with the proxy and catch mounts through nested entries
- Check the migration's last line, not only its exit status
- Say which images are signed and from when
- Name both Telegram variables in the Notifications section
- Check replacement coverage before permanent delete in Koinly
- Pair Koinly referral link with a plain link
- Say income-generator's Watchtower holds the raw socket
- State money4band's key location fairly, and drop the last read-only socket claims
- Name every holder of the raw Docker socket, and stop calling a read-only mount a control
- State the limits of the cookie, cleartext, update and fence controls
- Put security first, with a threat model and a scorecard against four rivals
- Document the earnings collection timeout
- Say the CashPilot column tracks the live catalog
- Generate the roadmap's counts and stop calling a shipped item planned
- Let the generator own the CLAUDE.md counts and drop them from the portfolio blurb
- Replace hand-typed service counts with the catalog's real numbers
- Tell existing users to remove VPS deployments
- Mark Traffmonetizer as needing a residential IP in the guide index

### Features

- Add Kryptex Pool (Monero), Blockcast BEACON and Swarm Bee, plus a Livepeer guide
- Add a sensors category and onocoy, with opt-in serial device passthrough
- Add cash-out guide links, payout_verified schema, and referral terms watch
- Keep the Unraid worker off the raw Docker socket with a socket proxy template
- Surface fixes and imports on one page
- Add third-party image badge, secret-handoff confirmation, and proxy-risk flags
- Let the household choose what interrupts them, and keep reminder actions on one line
- Import income into Koinly in one step, without a paid tier for daily readings
- Mark services whose payouts are not verified yet
- Add provider sign-up onboarding step and IPv6 ULA/link-local isolation check
- Add HTTPS IP quality classification and per-account device limit warnings
- Add disclosure blocks for top 10 services and structured incidents schema
- Add four Kryptex Pool GPU coins
- Add trademark policy, catalog/guide quick-wins, and plain-link option
- Count a rented machine's monthly rent in its net profit
- Warn in the bell before a claim closes, and each year before the tax data starts to go
- Add IdlePay, a bandwidth earner that pays a fixed rate per GB

### Fixes

- Disclose Blockcast's browser location request, and keep xDAI out of the Swarm stake
- Let a Swarm Bee node withdraw to the operator's wallet
- Refuse a station password that spans lines in the wrapper too
- Take the station password on one line, and stop the policy step on an empty file
- List each serial receiver in the proxy policy, and keep onocoy off gVisor
- Pin the worker compose file the serial-receiver policy produced
- Let the third-party image badge wrap on a phone
- One receiver per service, a third-party image flag and a strict campaign date
- Carry the serial-receiver proxy policy to the Unraid worker
- Name each category checkbox by its visible label
- Pass -W interactive only to an awk that takes it silently
- Let the container start again after a restart
- Keep the station password out of the container log and the receiver on one copy
- Stream with the variables the image reads and keep the receiver on one copy
- Treat the serial receiver the same on every path
- Let serial receivers through the socket proxy, and map the recorded one
- Let only the newest identities read note the check
- Stop the Dashboard and Settings offering fixes that cannot work
- Pin the socket proxy template to sockguard 2.4.10 too
- Recreate every bound container on upgrade, and keep propagation when two spellings collide
- Pin the worker compose file with the sockguard 2.4.10 proxy line
- Keep every mount and env file readable under sockguard 2.4.10's exact binds
- Move the socket proxy to sockguard 2.4.10, so a bind grant cannot reach other host paths
- Let a slow Runtipi migration finish before the proxy gives up
- Keep the status page responsive while Docker is slow
- Keep one Policy folder everywhere, and carry 3.0.0's unfinished migration into the Runtipi volume
- Require review before policy promotion
- Describe migration access and pin CashPilot 3.2.1
- Publish proxy policy only after generation succeeds
- Give Unraid workers their own policy steps and flag a raw socket left beside the proxy
- Require a real cosign signature and keep the alias on the published revision
- Keep the SRBMiner label names and earnapp's alias repair, and verify a signed tag in SECURITY.md
- Send the tax reminder to Payouts and keep cleared fields empty
- Let the quiet-hours times wrap as two pairs on a 320 px phone
- Close the gaps the second review found
- Keep focus_target on stall entries the stall check rewrites
- Read the bell again when a newer dashboard read beats it
- Address review edge cases in alerts, env, and collectors
- Preserve payload.collected check in collector bell
- Check every compose file in SHA256SUMS, and never let a pre-release or a leading-zero tag count as a release
- Address CI failures and review findings for third-party ack and proxy flags
- Pin speedshare and remaining active/beta catalog images by sha256 digest
- Say which services an offline worker leaves out of the table
- Send every draft in Deploy all to the workers ticked when it was pressed
- Keep the update card on the worker the owner picked
- Catalog the summary's and-separator, fix Vietnamese diacritics
- Word the disclosure panel in the page's language
- Give the advice's service slot the same plural select
- Word the fence move advice in the reader's language
- Release quiet-hours-held reminders and recheck summary prefs
- Include bell reminders in the reminders group and quiet hours
- Keep unsaved settings edits and the next worker push
- Say why a month is left out of the Koinly file
- Tell users to delete re-exported months permanently in Koinly, so income is not skipped
- Keep each earnings series' last older reading, so the purge cannot change an exported month
- Keep Koinly accrual rows identical across exports, so a re-import never counts a month twice
- Reject a null payout_unverified instead of dropping the marker
- Word the tunnel power-cut warnings in the reader's language
- Update 19 languages to the changed English, so none shows old text
- Pull the fence helper's image when the socket proxy says it is missing
- Rename shadowing lambda arg and use exact href match in test
- Lazy-load app.ipgeo and document CASHPILOT_IP_REPUTATION_URL
- Escape empty-state worker counts and align batch 8 empty-state check
- Show lockout recovery alongside unreachable workers
- Surface locked-out workers instead of showing them as unreachable
- Restore catalog locale parity for flagship disclosures
- Bound collection runs with a timeout and escalate repeated lock skips
- Fail closed on an empty alias digest and pin the build helpers
- Stop the Teneo alias step when a digest lookup fails, instead of comparing two empty strings
- Enforce tariff preconditions on config writes
- Guard tariff clears against stale tabs
- Mark the stale-tab notice for English fallback
- Keep stale tabs from hiding or misreporting saved tariffs
- Preserve rent drafts and clear stale electricity tariffs
- Save a rent whose draft changed only its currency, and refuse a malformed price instead of clearing it
- Store each rent with its own currency, and keep an unread rented box out of the fleet net
- Keep a partly priced rent out of the fleet total, and let no stale tab change the rent currency
- Warn on a deadline's last safe day
- Drop a poll that started before Done once the reload after it is out
- Keep drawing the bell when the server answers slower than the poll
- Never let a reminder hide a dead scheduler, and push the due day once
- Stop reminding about a removed service, and keep Done from coming back
- State IdlePay's referral activation condition
- Say a home IP is preferred, not required, where a VPS also earns
- Label a changed reply as a shape error
- Say a home IP is preferred, not required, where a VPS also earns
- Fail the reading when the balance estimate is missing
- Warn that IdlePay is not verified yet before anyone adds it
- Make Traffmonetizer's guide say it needs a residential IP, and stop offering more IPs it forbids
- Stop calling Traffmonetizer VPS-friendly, since its terms allow only a residential IP
- Keep the machine name out of PR bodies

### Maintenance

- Ruff format the tax-export overview test
- Format the questions comprehension the way ruff format wants
- Wrap the long Spanish assertion the way ruff format wants
- Regenerate catalog i18n en.yml after Honeygain referral bonus change
- Publish a Teneo Beacon CLI startup image that downloads and verifies Teneo's own release

### Packaging

- Bump debian from `99c0b25` to `e67eeea` in /images/anyone-protocol (#1036)
- Bump debian from `89c1ea9` to `8aa5a7b` in /images/earnapp (#1037)
- Bump astral-sh/uv from 0.13.9 to 0.13.10
- Bump debian from `a72b443` to `8aa5a7b`

### Testing

- Read a link's whole fragment, so a suffixed anchor fails
- Ignore comments inside fenced code when collecting headings
- Expect the Runtipi migration to copy 3.0.0's state folder once
- Keep the test host's own Docker socket out of the raw-socket check
- Run main's update-card and Deploy all checks on the new page code
- Treat a header hidden for screen readers as hidden, like .sr-only
- Give the credential-save harness the Settings page helpers
- Give the bell renderer harness the drawn-read counter
- Give the loadSettings harness its env read counter
- Describe the 04-06 to 04-05 window case as an arbitrary range
- Give the page check the export's format field, so the Koinly note runs there too
- Stub the identity ledger so the file passes alone
- Count the transactional tariff writer in the timestamp guard

## [3.3.0] - 2026-11-29

### Documentation

- List QTC among the coins CashPilot prices

### Features

- Make the Fleet page below Boxes readable, and keep Run off until every risk is ticked
- Mine Quantus on Kryptex Pool with KRig, zero miner fee, signup through our referral link

### Fixes

- Push the release tag with the deploy key, so a workflow merge during the build no longer leaves a version untagged
- Keep Run off when a needs refresh fails after the last tick
- Keep the refusal when the proxy's name cannot be read
- Say the routed copy is gone when the deploy after leaving a route is refused
- Translate the Quantus GPU limits and pool fee, and say two GPU miners on one worker share its first GPU

### Maintenance

- Review every push instead of pausing after five commits

## [3.2.1] - 2026-11-28

### CI

- Run the suite once, so the job finishes inside its 45-minute limit

### Documentation

- Fix the runtime pin's host-network note, the half-done install, hand-registered runtimes and the Quick Start recreate
- Name the worker's compose file when recreating it to drop a gVisor pin
- Remove a gVisor pin first, since it locks the Standard default the undo needs
- Set the worker default back to Standard before the gVisor remove
- Say the fence covers only earners on its network, and how to undo a gVisor pin
- Say what undo needs first: stopped earners redeployed and env pins removed
- Say when an earner set to gVisor is refused: after the remove, and through a proxy
- Describe the Secure VM as the Fleet page offers it, and link its own page
- Install, check and undo gVisor from the Fleet page, and list every layer on one page
- Describe the Secure VM as both Desktop's Windows VM and the web UI's Linux VM
- Cover changed tags and links, and stamp a replaced entry stale on purpose
- Say how to add a web UI message now that every locale must carry it
- Say which credentials CashPilot can keep out of docker inspect
- Name v3.1.0 as the release that added both options
- Say the key can leave the data folder and earner passwords can leave docker inspect
- Recreate only containers that bind a folder above a new entry
- Cover containers that bind any folder above a new entry
- Recreate containers that still bind a delisted parent folder

### Features

- Run Bitping, Mysterium and URnetwork behind a proxy, each risk ticked by the owner
- Keep floating app images current by themselves, and undo a new build that fails
- Add, check and remove a Secure VM from the Fleet page
- Translate the security-layer messages that main added into every language
- Translate the bind-mount refusals that main added into every language
- Show the web UI in 19 more languages, checked on every PR
- Put earners in a fenced VM on any Linux host with one command
- Show the Secure VM fence per earner, and never call a stale or missing state ok
- Show the layers each earner got, and choose gVisor per earner from the Fleet page
- Send a worker's held reasons as codes, worded in the owner's language
- Show the catalog's own words in the reader's language
- Write alerts and pushes in the owner's language

### Fixes

- Keep a copy's watchdog hold when another copy's Start reruns the tunnel
- Never let the traffic cap start a copy its tunnel watchdog stopped
- Keep a damaged record's text out of the copy answer and the log
- Keep a worker's tick keys whole when a short proxy login is masked
- Roll back a settings change whose tunnel cannot be read, and keep a hand-made routed earner's folder
- Show only our own refusal text when a copy cannot be made
- Do not take a restarting container's count as the restart baseline
- Count an early restart or a vanished old container, and let a deferred notice answer nothing
- Keep history rows in order, retry a failed push, and confirm an undone update's old container stays up
- Mark the English copies of layers.load_failed stale with a wrong hash, as CONTRIBUTING says
- Keep the owner's runtime choice through odd reports, recorded modes and a route switch
- Say only what the self-test probed when it passes, and that a host name takes letters from A to Z
- Keep a Secure VM's commands on any UI address, call a future fence time unknown, and reload the install command after a rename
- Keep the API role values literal, and allow a count in a select's plural
- Keep the guest cut off when the fence cannot be saved, and run a UI self-test only under the guard lock
- Hold the guard lock through a red run's repair, and keep the command until remove deletes the disk
- Pin the worker compose file that main now ships
- Retry the guest's downloads on any error, since curl --retry skips a connection reset
- Never call the fence ok before the host rules check out, and keep the disk path until remove deletes the disk
- Start the guest cut off when boot cannot read the public IP, and never leave the fleet key after a failed first boot
- Move the compose hash with the release's image pins, so main stays green after a release
- Never write a fence with a drop missing or leave the fleet key on disk, and keep the red test to the VM's link
- Take the guard lock before remove stops anything, so a timeout leaves the install whole
- Stop remove before it deletes anything while a guard pass holds the lock
- Never start the guest over an unchecked link, and stop trusting an old public IP
- Keep the guest cut off whenever the guard cannot prove the fence
- Sign a restore's approval once the deploy lock is held, so a deploy ahead of it cannot expire it
- Pick and record a deploy's runtime under its deploy lock, and never fail a deploy the worker took over the record
- Keep a worker default off earners already there or reset, and record it only once the worker took the deploy
- Refuse to route an earner set to gVisor, since a routed copy runs under Standard
- Refuse a new earner under a gVisor default the worker lost, and show an offline worker's gVisor as unknown
- Refuse a gVisor choice the worker cannot take before a route is left, and show an offline worker's earners as unknown
- Translate the reason a service must run under Standard into every language
- Refuse gVisor for Bitping without the raw-socket runtime, and never leave an earner stopped for a choice
- Name every security-layer string key where it is asked for, so the key check sees it
- Call an earner fenced only once the filter is applied, and keep its runtime through a restore or a later env pin
- Show the whole gVisor command in its box
- Lock a runtime choice by an env pin only on bridge networking, as the worker applies it
- Read a string's own \x02 and \x03 as text, not as the check's markers
- List the workers that share a device id in the reader's list form
- Name what each "it" means in the messages translators doubted
- Write the English as whole sentences each locale can translate
- Name ZKsync Era as the chain Nodle pays out on
- Refuse a select or plural that gives one keyword twice
- Require "other" in each select, and join plural forms per select keyword
- See placeholders inside quoted ICU braces, and read XML by its own encoding
- Refuse a stamp when an editor saved the file during the write
- Compare every placeholder kind per select keyword, and let one select replace two of its name
- Fail a message with too many select combinations, and merge a repeated select's keywords
- Compare every combination of select keywords, so a swap across two selects fails
- Keep the report on nested selects small, and cap ICU nesting
- Accept a select that wraps more of the sentence, and tie each # to its plural
- Keep a catalog key quoted when en.yml quotes it
- Let the nightly sync use the three personal Claude seats too
- Let the nightly sync fill catalog gaps instead of refusing on them
- Run the nightly sync only on neutral seats with room, and translate the service catalog too
- Name exactly one folder with =1 in the take-out refusal
- Bind only host paths listed exactly in CASHPILOT_PROXY_BIND_MOUNTS, so a link in a listed folder cannot reach the host's root
- Read a held container's reason once, so its English and its key match
- Word the activity spike alert in the owner's language
- Write a heartbeat's alerts and the Fleet verdicts in the owner's language
- Name the isolation groups and the probe failures in the asked language
- Word the LAN activity alert as one sentence for each destination
- Say in the overdue push that the balance may be gone, as the page does

### Other

- Restamp the kept-route tick text after Route box became Route field

### Testing

- Check that an offline worker's Secure VM chip says unknown
- Check the layers badge on the dashboard row
- Expect the replaced-volume note as the whole sentence it now is
- Make a plural that hides its number name exactly one with =1

## [3.1.0] - 2026-11-28

### CI

- Install markupsafe, so the catalog check loads the catalog again
- Fail the translation check when a translated page types a count instead of keeping its marker
- Fail the translation check on a changed heading id, not only the build

### Documentation

- Carry the real money4band 5.0 commands into the 19 translations
- Retake the fleet screenshot, which still showed October's date
- Carry the money4band 5.0 commands and the capability wording into all 19 languages
- Give the money4band 5.0 command for the release binary and for source, and say which capabilities stay
- Carry the socket, proxy, outbound and import wording fixes into all 19 languages
- Say who plants the symlink, what the migrate container labels, and name the import page
- Carry the comparison rework and the money4band 5.0 steps into all 19 languages
- Make the Docker Compose install address a link, not plain text
- Drop the "Where CashPilot is behind" section and keep its facts in the notes
- Keep CashPilot's cells to one short clause, drop the commit-count row and check the column against v3.0.1
- Generate the comparison's pinned and no-proxy counts, and say how to import from money4band 5.0
- Remake the leaf key and chain together when they stop matching
- Take the Python peer id from the verified chain, renew the leaf with the identity, and let a Desktop hub accept enrolment
- Reset a box's failure count only on its own completed requests, and give each box its own recycle allowance
- Prove key possession on an enrolment retry, pair over iroh, and give the Desktop sidecar two sockets
- Bind a re-pair window to one endpoint id, and recover a lost enrolment reply and a stalled iroh request
- Word the iroh echo test so the three-container docs check does not misread it
- Format the iroh example the way ruff formats Markdown code
- Pin one transport design so the Python, Go and Kotlin lanes build the same thing
- Describe the LAN fence in plain words: the apps reach the internet and nothing else
- Say that the LAN fence is the default on new installs, not a guarantee
- Say that declared capabilities stay and that new installs fence the Docker earners
- Say that Mysterium runs behind the fence since 2.0.7
- Qualify the socket-proxy and container claims
- Describe CashPilot as it is now: five kinds of earners, the LAN fence and one fleet view
- Translate the Get started pages and the navigation into Italian
- Say "salud" for health, not "estado", in the Spanish pages
- Translate the Get started pages and the navigation into 17 more languages
- Carry the Mysterium fence fix into the Spanish comparison
- Say Mysterium runs behind the fence since 2.0.7
- Translate the Get started pages, two Reference pages and the navigation into Spanish
- Say the worker reaches Docker through the socket proxy, and list the mining catalog
- Publish the docs in 20 languages, with English at the same URLs
- Link CashPilot's official site and X account (#869)
- Point new Koinly users at a sign-up link that credits CashPilot (#868)
- Make the 3.0 install, upgrade and rollback work when followed word for word (#866)
- Add the CoinTracking referral link, with its 10% discount and disclosure
- Put every major's changes and upgrade steps in one UPGRADING.md section (#863)
- Ask before opening a referral link, and check who gets a bonus
- Keep the AI-agents page and the referral rule true to the catalog

### Features

- Give a service's data on disk its own glossary word, apart from status
- Keep the encryption key and earner passwords out of reach of a copy
- Word the log viewer in the page's language
- Word the server's refusals in the language of the page
- Word API errors and the worker's answers in the language of the page
- Translate changed English into every language each night, so no language falls behind
- Translate the catalog into 19 languages
- Load translated catalog strings, with English as the fallback
- Install gVisor with one pinned command and prove it with a red/green check
- Let the UI ask a Secure VM's host to run its self-test
- Let a Secure VM worker name its host, and let its removal forget it
- Give health and status separate words in every locale
- Fix one way of addressing the user per locale in the glossary
- Add the product glossary every surface translates with
- Add the locale parity check every CashPilot repo copies
- Let each user pick the web UI's language, ready for 20 locales
- Let the owner choose runc or gVisor per earner, and report what each host can give
- Add Clore.ai, move two links to our new referral codes, and tell AI agents to ask about referral links (#864)
- Sign up for Nodle through the CashPilot invite link
- Add Clore.ai and move ProxyBase Markets and Teneo to referral codes that pay us

### Fixes

- Roll back at once when the credentials file fails, and back up a key kept outside
- Keep the secrets plan from failing a deploy, and list when it falls back
- Never refuse a usable key or delete the last copy of it
- Show a worker without container shapes as unknown, never as zero earners
- Tell hardware relay owners where Anyone shows their fingerprint
- Write numbers the way each language reads them, and say where Nodle keeps NODL
- Drop an estimate's cents by the formatter's own rounding
- Keep the cents of a converted estimate, and convert an open service detail's too
- Give money4band 5.0 config edit commands that run as written
- Redraw the catalog once the first exchange rates arrive
- Word the restore refusals, the deploy deadline and the log pointers in the page's language
- Name the hold hours, the deploy and the lost balance in plain words
- Word the seed phrase checks and the import's saved list, and redraw the catalog in a new currency
- Read an older worker's English answer as it was meant, on any page
- Name exactly one with =1 where a plural hides its number
- Quote names one way, count days, files and ports with plurals, and say what the backup could not read
- Name the real update buttons in the About text
- Keep the device id refusal opening with "Only an id"
- Log a failed background task again, not an AttributeError from its callback
- Name CashPilot Desktop, the device id rule and the DNS addresses in plain words
- Word the encrypted money4band refusal in the language of the page
- Stop passing English words into messages, so every language reads whole
- Count 1.0 and 1.0001 the same in the page and on the server
- List each Claude account once, so the sync tries every one before it gives up
- Keep the sync's good answers and pages when a later call or check fails
- Give the money4band 5.0 config edit command that works for the release binary and for source
- Say the io.net claim is probably high in Filipino, and ask for a payout in Italian
- Rewrite internal notes in the service text for the people who read it
- Build each recorded gVisor install state from the previous one, never from the live file
- Restore daemon.json only when it is byte for byte a state the gVisor install left
- Remove a gVisor probe only when its labels say this worker made it
- Stop cashpilot-gvisor when Docker does not answer or daemon.json cannot be edited
- Make the gVisor check test what earners really get, and never call no answer "not installed"
- Stop a retried gVisor install from overwriting the only backup of daemon.json
- Retry a registration that got an HTTP error or a compact error answer
- Retry a registration that failed and keep a client an empty download would replace
- Keep the client and retry when ProxyRack's update host is down
- Let only the worker's own key ask the host for a self-test
- Refuse the stamp when the file changed after its last read
- Stop the parity check passing a select swap, broken braces and a stale stamp
- Never give two glossary terms one word in a locale
- Use the docs' words for health and status
- Give backup its own verb in the glossary note
- Keep handler names and the fleet key free of translated words
- Keep the bell's newer alerts when a slower services refresh draws the attention list
- Say how to decrypt an encrypted money4band 5.0 config
- Fail on a plural form left empty
- Keep counting the links that sit outside a plural
- Count links outside plural branches only, and never reuse a temporary file name
- Close the gaps the third full review of the parity check found
- Close the gaps the second full review of the parity check found
- Keep attribute placeholders in their printf position
- Compare placeholders in tag attributes and keep ignored keys when stamping
- Close the parity check's review gaps
- Count in English where a page shows English, and log a lost preference read
- Keep the last language choice and write counts the way the server does
- Keep an unreadable runtime list unknown, and refuse a runtime choice that a named runtime or a routed copy cannot honour
- Keep the wrap choice in memory when storage refuses writes
- Keep logs working without storage, redate lines after midnight, keep empty lines visible
- Show each log entry on one line with a short local time, so long Docker lines stop wrapping
- Deploy to Desktops only through their checked route, so a deploy never deletes a container that CashPilot did not make
- Never send a box's key over plain HTTP to a public address (#870)
- Say when Pawns refuses a copy because another device holds its IP (#871)
- Stop new workers refusing commands for a minute after they enrol, plus 7 UI fixes (#867)
- Show GPU hosts' monthly ranges per GPU, not per GPU-hour

### Maintenance

- Format the key-file test as the lockfile's ruff does

### Refactoring

- Move the rest of app.js's English into en.json
- Move the first half of app.js's English into en.json
- Move the Activity page's English into en.json
- Move the Payouts page's English into en.json
- Move the server pages' and the Fleet page's English into en.json

### Testing

- Stub the key and earner credential loaders in the device-id check
- See keys that a formatter wraps, and read Python source back in English
- Read a t() call back as the source it replaced, so tests keep their strings
- Check every string key both ways, and rename locals that would hide t()
- Make the custom image deploy tests pass when run alone (#865)
- Find a replacement referral URL among all README links

## [3.0.1] - 2026-11-27

### Fixes

- Send no request to a worker whose hostname does not resolve (#862)

## [3.0.0] - 2026-11-27

### CI

- Point every GitHub Release at UPGRADING.md so a major names its upgrade steps (#852)

### Features

- Release 3.0, because the UI and workers must upgrade together (#857)
- Show referral codes users must type by hand next to Sign Up (#859)
- Tell joined Desktops this server can command them safely (#854)
- Show what your hashrate should earn next to what the pool actually credited (#848)
- Mine on Kryptex Pool with KRig, zero miner fee, signup through our referral link (#841)
- Read Bitcoin and Kaspa payout addresses without a key (#839)
- Mine Pearl and other GPU coins with SRBMiner-Multi, fee and power stated (#843)
- Credit the heat a miner gives off when it replaces your heating (#842)
- Mine any coin through unMineable, with our referral code set on every worker (#844)
- Deploy to joined Desktops from the Fleet page, with each Desktop's own key (#819)
- Read hashrate, watts and temperature from your Bitaxe and cgminer miners on the LAN (#840)
- Download a tax-ready income CSV in your currency (#832)
- Deploy a Monero CPU miner with its fee and power cost stated (#834)
- Track 2Miners ETC balances (#837)
- Track HeroMiners Kaspa balances (#833)
- Show the tariff below which each machine pays for itself (#823)
- Track SupportXMR balances (#828)
- Track a mining pool balance from your payout address, starting with OCEAN (#826)
- Give a catalog miner the GPU it declares, and keep every other container off it (#825)

### Fixes

- Stop promising a Honeygain $5 and an open-ended Pawns bonus that the providers do not pay (#861)
- Lead the Catalog page with the services that pay the project again (#858)
- Show every referral bonus and keep our codes on every sign-in link (#860)
- Stop listing accountless mining pools as unresearched referrals (#856)
- Protect proxied copies from unintended replacement (#846)
- Tell an older UI to update instead of a bare 409 (#855)
- Hand each miner its own GPU and notice when a grant is gone (#849)
- Keep a refused balance read temporary instead of blaming the address (#851)
- Make the XMRig CPU setting hold on virtual machines too (#850)
- Make the XMRig CPU setting cap the threads it starts (#847)
- Prevent Desktop from replacing a container without approval (#831)
- Stop charging fixed-price workers for electricity (#838)
- Stop counting pool-tracked miners as free electricity (#836)
- Use address-only setup for OCEAN (#827)
- Stop offering Sign Up for providers that have no account, so nobody hunts for a form that does not exist (#821)
- Keep every satoshi when a coin balance drops (#822)

### Maintenance

- Restore the #838 title without rewriting history (#853)
- Publish a verified KRig startup image for Pearl mining (#835)
- Publish a CashPilot-built SRBMiner-Multi image for GPU mining (#829)
- Publish a CashPilot-built XMRig image from a verified upstream release

### Testing

- Fix the red main suite by loading renderMiners in the Desktop tag test (#845)

## [2.10.2] - 2026-11-25

### Fixes

- Keep the wallet seed out of CashPilot and the container settings (#820)

## [2.10.1] - 2026-11-25

### Documentation

- Tell Desktop users where to paste the Add a box block (#818)
- Explain why workers keep exit drops after a server rollback (#816)

### Fixes

- Stop flagging paired Desktops as out of date and stop auto-picking them for deploys (#817)

## [2.10.0] - 2026-11-24

### Features

- Warn you before a provider writes off your earnings (#814)
- Stop earners reaching the port forwards on your other internet lines (#810)
- Catch a Honeygain copy that stays up but gets no work for days (#808)
- Show the whole Storj payout for people who run several nodes (#807)

### Fixes

- Stop a health signal judging a window longer than the logs a worker reads (#815)
- Stop sending people to dead sites and wrong payout minimums (#813)
- Restart a Proxyrack copy whose client never downloaded, so it earns again by itself (#811)
- Stop losing referral credit on guide headers and three signup links (#805)
- Let stuck copies behind a proxy restart themselves like direct ones (#809)
- Tell you when EarnApp or ProxyRack rejects your credential (#812)
- Stop a failed scrape from storing $0 and booking phantom earnings (#806)
- Drop the g-jump shortcut and its footer hint, which stopped working (#804)

## [2.9.2] - 2026-11-24

### Dependencies

- Bump zensical to 0.1.3 for its security fixes (#803)
- Bump the sockguard group across 3 directories with 1 update (#802)
- Bump the minor-and-patch group with 4 updates (#801)

### Packaging

- Bump astral-sh/uv from 0.13.8 to 0.13.9 (#800)

### Testing

- Count only the restart that follows the memory cap (#799)

## [2.9.1] - 2026-11-23

### Fixes

- Deploy EarnApp 1.665.73-r3, so a busy node restarts EarnApp instead of swapping for days (#798)
- Restart EarnApp before its memory reaches the limit, so busy nodes stop swapping for hours (#797)

## [2.9.0] - 2026-11-23

### Features

- Restart a ProxyBase copy stuck on a dead relay, so it earns again without a manual restart (#796)

### Fixes

- Bring earners back after a power loss when Docker's one boot start fails (#795)

## [2.8.5] - 2026-11-22

### Fixes

- Stop earners filling their PID limit with zombies from our health probe (#794)

## [2.8.4] - 2026-11-18

### Fixes

- Start the fence guard when Docker comes back, not only when it answers at start (#793)

## [2.8.3] - 2026-11-18

### Fixes

- Stop a worker that lost Docker from reporting healthy for hours (#791)

## [2.8.2] - 2026-11-17

### CI

- Stop opening a PR per release; push the changelog and pins to main (#790)

### Fixes

- Let a catalog limit change reach a service that is already deployed (#789)

## [2.8.1] - 2026-11-17

### Fixes

- Give the client room for a burst of proxy connections (#787)

## [2.8.0] - 2026-11-17

### Features

- Let the owner change a deployed box's device id without removing the service (#783)

### Fixes

- Stop warning that the command changed when only a value in it did (#784)

## [2.7.0] - 2026-11-16

### Dependencies

- Bump the minor-and-patch group with 4 updates (#780)

### Features

- Keep ids CashPilot did not deploy with, and download the whole list (#777)

### Fixes

- Keep a proxied copy's ids when its ledger row was never written (#776)
- Show where a routed service leaves from on the dashboard, and fix the restore and Tailscale hints (#775)
- Stop a cancelled collection run from logging a false UnboundLocalError (#771)
- Keep a shared hold until every deploy of its ids has an answer (#774)
- Refuse an admin-key password reset on an account promoted to owner mid-request (#772)

### Packaging

- Bump astral-sh/uv from 0.11.16 to 0.13.8 (#778)
- Bump tailscale/tailscale from v1.104.4 to v1.104.7 (#779)

### Testing

- Roll back a dead test connection's open write so it cannot lock the next test's database (#773)

## [2.6.0] - 2026-11-16

### Features

- Put a lost node identity back from the dashboard, checked before it starts (#755)

### Fixes

- Never let one node identity be restored onto a second box (#768)
- Keep a routed copy's ids and running earner through failed redeploys and races (#765)

## [2.5.0] - 2026-11-15

### Documentation

- Fix the 4050 commands that always fail and explain a WebUI that never loads (#752)
- Show how to free the disk that old images take, without giving the worker image delete (#746)

### Features

- Route a service through a proxy from its first deploy, so its provider never sees the box's IP (#754)
- Keep the device ids a service ran with after it is removed (#753)
- Stop a stolen session from reading or replacing a wallet volume (#751)

### Fixes

- Let a redeploy keep required values the server already stores (#756)
- Give each box its own device name so providers stop merging them (#749)
- Keep claimable device IDs out of pushed notices and other roles (#748)
- Stop a backup file from unpacking 100 MB or file capabilities on restore (#750)
- Never send a stored proxy secret to a new server (#747)

### Testing

- Fail a hung test in minutes instead of holding a runner for six hours (#757)

## [2.4.0] - 2026-11-14

### Features

- Stop sign-in bots with an optional CAPTCHA (Turnstile, hCaptcha, reCAPTCHA) (#742)

## [2.3.3] - 2026-11-13

### Fixes

- List Wipter again, with the referral link (#736)

## [2.3.2] - 2026-11-12

### Fixes

- Count token earnings stored before rates were recorded (#734)

## [2.3.1] - 2026-11-12

### CI

- Never publish one version twice, and keep the docs site current (#729)

### Documentation

- How to remove CashPilot completely, so a fresh install starts clean (#725)
- Make the backup save the database and the restore reach the volume the UI mounts (#726)

### Fixes

- Stop the shared fleet key and worker deploys from reaching the owner's data and the host (#731)
- Stop password guessing past the login limit and cross-site actions as the owner (#730)

### Performance

- Stop rescanning health events and every host container, and flag earners that run but do not earn (#732)

## [2.3.0] - 2026-11-11

### CI

- One release a day at most, so a busy day is not nine version bumps (#719)

### Features

- Sign out a forged session by replacing the session key (#724)
- A way back in for an owner who forgot the password (#722)

### Fixes

- Cap the socket proxy at 256 MB so a leak cannot starve the host (#720)

## [2.2.9] - 2026-11-10

### Fixes

- Bring a shared tunnel back on its secret volume instead of failing the update (#717)

## [2.2.8] - 2026-11-10

### Fixes

- Never move working copies into a tunnel that has no exit (#713)

## [2.2.7] - 2026-11-10

### Fixes

- Say a proxy's tunnel change is stuck, and why, instead of calling its tunnel gone (#712)

## [2.2.6] - 2026-11-10

### Fixes

- Flag nodes whose router rewrites UDP ports instead of showing them healthy (#703)

## [2.2.5] - 2026-11-10

### Fixes

- Stop the UI log printing the Telegram bot token on every alert (#706)

## [2.2.4] - 2026-11-10

### Fixes

- Alert when a proxied copy or its tunnel disappears from a box (#707)

## [2.2.3] - 2026-11-10

### Fixes

- Stop tearing down a node Docker is still starting (#705)

## [2.2.2] - 2026-11-09

### Dependencies

- Bump ruff from 0.17.3 to 0.17.4 in the minor-and-patch group (#702)

### Packaging

- Bump debian from `f6b08b0` to `a72b443` (#701)

## [2.2.1] - 2026-11-09

### Documentation

- Stop a renamed data volume passing the keep-your-identity check (#696)

### Fixes

- Let a tag-only upgrade take a new socket proxy policy in one step (#699)

## [2.2.0] - 2026-11-09

### Features

- Run seven proxied copies on one tunnel's memory, not seven (#690)

## [2.1.9] - 2026-11-09

### Documentation

- Warn operators about the traps that stop Mysterium and proxied copies from earning (#672)

### Fixes

- Stop an aborted first collection from ending the restart grace for node notices (#693)

## [2.1.8] - 2026-11-09

### Fixes

- Log a Tailscale tunnel out when it stops, so it leaves no offline device behind (#689)

## [2.1.7] - 2026-11-09

### Fixes

- Keep a dashboard stop quiet on its own box until the next action there (#687)

## [2.1.6] - 2026-11-09

### Documentation

- Plan to make every CashPilot task doable by click or keyboard (#680)

### Fixes

- Name the worker that could not be reached instead of saying the node runs nowhere (#686)

## [2.1.5] - 2026-11-08

### Documentation

- Warn that a later sysctl file or a DOCKER-USER drop can silently undo the port setup (#684)

### Fixes

- Stop a slow worker leaving a removed copy's record behind to block its proxy (#683)

## [2.1.4] - 2026-11-08

### Fixes

- Stop warning that a redeploy is a second copy of the node it replaces (#682)

## [2.1.3] - 2026-11-08

### Fixes

- Let a box keep its UDP range by reserving it, and keep a hold through a refused deploy (#679)

## [2.1.2] - 2026-11-08

### Fixes

- Give each isolation mode the one step that moves a host-network node (#677)

## [2.1.1] - 2026-11-08

### Fixes

- Keep the running node when Docker refuses its replacement (#675)

## [2.1.0] - 2026-11-08

### Features

- One click to move a host-network Mysterium behind the fence (#670)

## [2.0.7] - 2026-11-08

### Fixes

- Fence Mysterium like every other earner, so a compromised node cannot rewrite the host firewall (#665)

## [2.0.6] - 2026-11-08

### Fixes

- Stop telling users to add a device by hand while CashPilot is still adding it (#668)

## [2.0.5] - 2026-11-08

### Fixes

- Keep adding a new ProxyRack device until the account accepts it, instead of dropping it (#664)

## [2.0.4] - 2026-11-08

### Fixes

- Give each copy on a box its own device id, so a SpeedShare copy earns as a second device (#663)

## [2.0.3] - 2026-11-08

### Fixes

- Count USDT and USDC cash-outs in the totals (#660)

## [2.0.2] - 2026-11-08

### Documentation

- Warn that commercial proxies can refuse earners, so a passing Test does not mean a copy earns (#657)

### Fixes

- Give a proxied copy of ProxyRack its own device id, so it earns as a second device (#659)

### Testing

- Stop flagging the 2.0 release feature as changelog bookkeeping (#658)

## [2.0.1] - 2026-11-07

### Fixes

- Retry a refused release check within the hour, so a rate-limited startup no longer hides updates for a day (#656)

## [2.0.0] - 2026-11-07

### Features

- Release 2.0, because upgrading from 1.x now needs a step (#652)

### Fixes

- Stop proxied copies, the owner migration and the in-app update from failing owners (#653)

## [1.73.4] - 2026-11-07

### Fixes

- Check the cap reset day at startup, so a UI restarted hourly still restarts capped copies (#629)

## [1.73.3] - 2026-11-07

### Dependencies

- Move the socket proxy to sockguard 2.4.6, which stops a malformed zstd frame crashing it (#631)

## [1.73.2] - 2026-11-07

### CI

- Bump github/codeql-action (#624)

### Fixes

- Stop marking Android phones offline between their 15-minute reports (#644)
- Fit the ratings table on the page with the worst con cut to three lines (#645)

## [1.73.1] - 2026-11-07

### Documentation

- Show a preview image in the site's colours when a page link is shared (#623)

### Fixes

- Stop an oversized backup from leaving the earner paused (#625)

### Maintenance

- Ship the store packages on 1.73.0, which carries the migrator (#628)

## [1.73.0] - 2026-11-07

### CI

- Open a PR when sockguard ships a new release (#622)

### Documentation

- Say a worker on the UI's host can read the stored logins' key (#618)

### Features

- Keep a compromised worker out of the UI's data with owner isolation (#621)

### Fixes

- Make the site check fail on self-closed raw tags and bad config, never crash (#619)

## [1.72.7] - 2026-11-06

### CI

- Bump github/codeql-action (#614)

### Dependencies

- Bump python-multipart (#612)
- Bump pytest-asyncio from 1.4.1 to 1.4.1.post1 (#613)

## [1.72.6] - 2026-11-06

### Documentation

- Say what a first payout really asks for, before users request one (#584)

## [1.72.5] - 2026-11-06

### Fixes

- Stop an untouched money4band config filling the import table, and stop one worker losing another's Activity sample (#609)

### Maintenance

- Move the site to Zensical (#602)

## [1.72.4] - 2026-11-06

### Documentation

- Warn that a fixed egress IP goes stale on a dynamic line and leaves NAT loopback open (#608)

## [1.72.3] - 2026-11-06

### Fixes

- Stop provider ratings claiming more than their sources say (#604)
- Stop store installs giving the worker root on the host, and let tunnel fixes ship (#607)

## [1.72.2] - 2026-11-06

### Documentation

- Stop telling users the worker holds the Docker socket and nothing fences the LAN (#603)
- Stop saying CashPilot has no proxies and no default LAN fence (#596)

### Fixes

- Make proxy edits reach running copies, and stop the cap restarting copies the owner stopped (#606)
- Stop the worker-only compose file pinning an old worker, and fix the v1.72.1 upgrade steps (#601)

## [1.72.1] - 2026-11-06

### Fixes

- Let fresh installs behind the socket proxy deploy bridge earners again (#598)

## [1.72.0] - 2026-11-06

### Features

- Make A the top grade at 90% and say a grade is a judgement call (#597)

## [1.71.1] - 2026-11-06

### Fixes

- Keep a worker isolated after a reboot that took its network (#594)

## [1.71.0] - 2026-11-06

### Features

- Take the raw Docker socket, which is root on the host, away from the worker (#583)

## [1.70.0] - 2026-11-06

### Documentation

- Compare CashPilot with five other stacks, every cell sourced and checkable (#568)
- Say the public-IP drop needs detection on, even with CASHPILOT_EGRESS_IP set (#589)

### Features

- Fence new installs' earners off the LAN, host and tailnet by default (#574)

### Fixes

- Fence earners in Docker's "default" network mode and count a second network as exposed (#590)

## [1.69.0] - 2026-11-06

### Features

- Earn on more exit IPs by running extra copies of an earner through a proxy (#576)

## [1.68.1] - 2026-11-05

### Fixes

- Stop the catalog scrolling sideways in narrow windows now that it has a Grade column (#586)

## [1.68.0] - 2026-11-05

### Features

- Grade every provider on published criteria so its real cons are visible before you sign up (#572)

## [1.67.0] - 2026-11-05

### Features

- Bring logins over from money4band, CashFactory and InternetIncome without retyping them (#571)

## [1.66.0] - 2026-11-05

### Documentation

- Let home-server users install CashPilot from their app store (#567)

### Features

- Show what Mysterium and other host-network earners connect to, without new privileges (#573)

## [1.65.3] - 2026-11-05

### Fixes

- Stop redeploys piling up anonymous volumes and deletes orphaning a deploying container (#570)

## [1.65.2] - 2026-11-05

### Testing

- Keep private host names out of fixtures and docs (#577)

## [1.65.1] - 2026-11-04

### Fixes

- Open a collector card without leaving a gap in the other column (#575)

## [1.65.0] - 2026-11-04

### Features

- Show what each earner container does on the network, opt-in (#560)

## [1.64.0] - 2026-11-04

### Features

- Run any image from a registry as a custom service, with no YAML to edit (#562)

## [1.63.0] - 2026-11-04

### Documentation

- Say referral rewards can be points, not always a cash commission (#559)

### Features

- Let the dashboard move off a taken port 8080 and still update itself (#561)

## [1.62.0] - 2026-11-04

### Features

- Show the new user's sign-up bonus next to every Sign Up button (#558)

## [1.61.3] - 2026-11-04

### Fixes

- Follow the move to traffmonetizer.io so containers and earnings work again (#556)

## [1.61.2] - 2026-11-02

### CI

- Let the compose-pin PR merge itself after a minor release (#552)
- Let the changelog PR merge itself by approving its held checks (#550)
- Keep CHANGELOG.md current by regenerating it after every release (#548)

### Dependencies

- Bump the minor-and-patch group with 6 updates (#553)

## [1.61.1] - 2026-11-01

### CI

- Bump the github-actions group with 2 updates (#546)
- Bump actions/setup-python to 7.1.0 (#545)

### Fixes

- Close the opentelemetry-api advisory by moving to 1.45.2 (#547)

## [1.61.0] - 2026-10-31

### Features

- Let every user pick from five built-in themes, adding Sunrise and Warm

## [1.60.0] - 2026-10-31

### Features

- Make Classic night the default theme, with Dark and Light one click away (#541)

## [1.59.0] - 2026-10-31

### Features

- Add an opt-in Classic night theme with the old rose and cyan look (#539)

## [1.58.4] - 2026-10-31

### Fixes

- Stop one locked write from blocking every write until a restart (#537)

## [1.58.3] - 2026-10-31

### Fixes

- Stop the services table scrolling sideways below 1220 px (#538)

## [1.58.2] - 2026-10-31

### Fixes

- Stop the Account disabled card overlapping and overflowing on phones (#536)

## [1.58.1] - 2026-10-31

### Documentation

- Show the app as it looks today, including the pages that had no picture (#533)
- Stop telling people to click buttons and set variables that no longer work (#532)

### Fixes

- Clear a removed service's disabled-account alert without a restart (#535)

## [1.58.0] - 2026-10-31

### Features

- Turn the backup warning into a confirmable reminder with an encrypted download
- Show a provider-disabled account as one clear card instead of a crash loop (#527)

### Fixes

- Keep every page inside the window at any width, wrapping before cutting

## [1.57.0] - 2026-10-31

### Features

- Make Add service the primary action and add it to every catalog row

## [1.56.5] - 2026-10-30

### Fixes

- Read the balance and lifetime from each node, not the cloud's 30-day sum (#526)

## [1.56.4] - 2026-10-30

### Fixes

- Show why a worker refused a deploy instead of "Worker request failed" (#525)

## [1.56.3] - 2026-10-30

### Fixes

- Deploy ProxyBase Markets on the current client, not one 38 releases old (#524)

## [1.56.2] - 2026-10-30

### Fixes

- Keep the runs-nowhere and container-down checks on when a Desktop is paired (#523)

## [1.56.1] - 2026-10-30

### Fixes

- Tell the user why a credential test failed instead of blaming an API change (#518)

## [1.56.0] - 2026-10-30

### Features

- Stop calling services deployed when no box runs them, and read wallets set inside containers (#499)

## [1.55.1] - 2026-10-30

### Fixes

- Stop counting a timed-out collection as a $0 success (#520)

## [1.55.0] - 2026-10-30

### Features

- Graph each server's resource use over time, down to one container (#515)

## [1.54.4] - 2026-10-30

### Fixes

- Make the disabled-account message reach the user and stay accurate (#516)
- Show a phone's apps as apps on the phone, not stopped containers (#513)
- Fit the placement grid in its column so no scrollbar cuts off the Up count (#514)

## [1.54.3] - 2026-10-30

### Fixes

- Stop warnings that send you to renew a working Bytelixir cookie or a correct IPRoyal password (#512)

## [1.54.2] - 2026-10-30

### Fixes

- Make the dashboard text bigger and easier to read (#500)

### Testing

- A stats timeout is no reading, not 0% CPU and 0 MB (#511)

## [1.54.1] - 2026-10-30

### Fixes

- Keep phones out of the resource-use panel (#510)

## [1.54.0] - 2026-10-30

### Features

- Show what each service costs its server next to what it earns (#497)

## [1.53.4] - 2026-10-30

### Documentation

- Warn about first cash-out steps before users reach them (#502)

## [1.53.3] - 2026-10-30

### Documentation

- Warn that some services pay only after a stake, and relays publish your IP (#496)

## [1.53.2] - 2026-10-30

### Fixes

- Use the forwarded UDP range, and say when the internet cannot reach it (#498)

## [1.53.1] - 2026-10-30

### Fixes

- Keep warning about containers CashPilot made before workers existed (#507)

## [1.53.0] - 2026-10-30

### Features

- Never warn about containers you made by hand, and let you mute or switch off drift warnings (#505)

## [1.52.0] - 2026-10-30

### Features

- Say when a container misses a catalog fix, so a redeploy is one click away (#503)

## [1.51.2] - 2026-10-30

### Fixes

- Stop the top bar flashing shortcut letters on hover (#495)

## [1.51.1] - 2026-10-29

### Fixes

- Keep the dashboard inside the screen on a real fleet with long device and image names (#494)

## [1.51.0] - 2026-10-29

### Features

- Keep what you earned across cash-outs, and let you record one by hand (#487)
- Put what needs fixing and what you earned first, in a console layout (#492)

## [1.50.6] - 2026-10-29

### Fixes

- Withdraw the payout question when a balance dip recovers by itself (#486)

## [1.50.5] - 2026-10-29

### Fixes

- Stop calling a balance unreadable while its payout question is open (#491)

## [1.50.4] - 2026-10-29

### Fixes

- Drop the repeated Traffmonetizer cashout note that stops Desktop loading the catalog (#490)

## [1.50.3] - 2026-10-29

### Fixes

- Correct cash-out minimums, methods and fees from real withdrawals (#489)

## [1.50.2] - 2026-10-29

### Documentation

- Point LynxPrompt links at lynxprompt.geiser.cloud

### Fixes

- Let the weekly VACUUM actually run, on a connection of its own (#485)

## [1.50.1] - 2026-10-29

### Documentation

- Write down why lifespan tests must stub startup DB tasks (#483)

### Fixes

- Run one ProxyRack copy per worker, since copies would share its device UUID (#481)

## [1.50.0] - 2026-10-29

### Features

- Tell the user to link EarnApp and ProxyRack devices, which otherwise earn for nobody (#469)
- Hold back the quiet heads-up while a device is not on the account (#476)

### Fixes

- Reclaim space freed by retention on installs that restart weekly (#482)
- Purge old data on every start, so an install that updates daily still purges (#477)

## [1.49.1] - 2026-10-29

### Fixes

- Call a credential expired only when the provider rejected it (#478)

## [1.49.0] - 2026-10-29

### Features

- Judge a quiet balance by the service's own rhythm, so one slow day never reads as broken (#474)
- Tell the user when a container has been down for 30 minutes (#472)

### Fixes

- Deploy EarnApp 1.665.73-r2, so a node with a dead agent is back online after 5 s (#475)
- Restart EarnApp after 5 s when a run lasted a minute, so a dead agent stops costing 75% uptime (#473)

## [1.48.4] - 2026-10-29

### Fixes

- Stop telling users the token lives 7 days (#471)
- Stop warning thousands of times a day about Grass points and phone workers (#470)
- Read Anyone relay rewards from the native contract, the AO endpoint is gone (#468)

## [1.48.3] - 2026-10-28

### Documentation

- Say to link each device, or its earnings never reach the account (#466)

### Fixes

- Stop the Service guides page reloading itself forever (#467)

## [1.48.2] - 2026-10-28

### Fixes

- Keep a new Anyone relay's queues inside its 1536 MB limit with image r2 (#464)
- Keep a relay's cell queues inside its container memory limit (#463)

## [1.48.1] - 2026-10-28

### Fixes

- Refuse a malformed EarnApp UUID at deploy instead of letting the node exit on every restart (#462)

## [1.48.0] - 2026-10-28

### Features

- Keep EarnApp nodes online when Bright Data retires the 2022 client (#455)

### Fixes

- Deploy EarnApp from our image, so nodes stop running the frozen 2022 client (#460)

## [1.47.1] - 2026-10-28

### Fixes

- Deploy Anyone relays from our image, so a fresh deploy runs instead of crash-looping (#459)

## [1.47.0] - 2026-10-28

### Features

- Run Anyone relays with no capabilities, so a fresh deploy stops crash-looping (#457)

## [1.46.0] - 2026-10-28

### Features

- Show users whether their earner firewall actually works (#454)

## [1.45.3] - 2026-10-27

### Documentation

- Say why the Tailscale DNS line reads REACHABLE on a fenced host, and how to check it (#452)
- Show earners can still reach a Tailscale network, and how to test and fix it per platform (#450)

### Fixes

- Refuse an image that boots systemd instead of looping it forever (#453)

## [1.45.2] - 2026-10-26

### Fixes

- Point payouts at the SN25α claim page instead of the retired USDC flow (#449)

### Maintenance

- Ship Python 3.15 in both images, and run the gates on it (#447)

## [1.45.1] - 2026-10-26

### Dependencies

- Bump the minor-and-patch group with 2 updates (#448)

## [1.45.0] - 2026-10-24

### Features

- Run a service more than once per worker where the provider pays per device (#444)

## [1.44.0] - 2026-10-24

### Features

- Run a service from an image you choose, so floating catalog images can be pinned (#443)

## [1.43.5] - 2026-10-23

### Fixes

- Say a signup link is a referral link where people click it, not only in the README (#442)

## [1.43.4] - 2026-10-20

### Fixes

- Stop trusting the compromised eMudhra intermediates in both images (#440)

## [1.43.3] - 2026-10-19

### Dependencies

- Bump the minor-and-patch group with 2 updates (#439)

## [1.43.2] - 2026-10-15

### Fixes

- Send Deeper Network readers through the affiliate shop link, the one step Deeper pays for (#438)

## [1.43.1] - 2026-10-15

### Fixes

- Stop reporting Salad as a referral programme with no code, the programme is gone (#436)

## [1.43.0] - 2026-10-15

### Features

- Lead every list with the services that pay the project best (#435)

## [1.42.0] - 2026-10-15

### Features

- Warn from the expiry a token carries, so a 7-day JWT cannot die unnoticed for two months (#433)

## [1.41.5] - 2026-10-15

### Fixes

- Send Repocket sign-ups through the referral link, which the catalog never had (#432)

## [1.41.4] - 2026-10-15

### CI

- Give both images a short description so Docker Hub search shows one (#430)

### Dependencies

- Bump the minor-and-patch group with 4 updates (#431)

### Documentation

- Make the CashPilot-Desktop follow-up part of every PR here, so a fix never lands on the web app alone (#429)

## [1.41.3] - 2026-10-12

### Fixes

- Refuse a Repocket password typed as the API key, before the container restart-loops (#428)

## [1.41.2] - 2026-10-11

### Documentation

- Warn that Storj Labs is in Chapter 11 and show its cut payout rates (#427)

## [1.41.1] - 2026-10-09

### Documentation

- Generate every service count from the catalog, so the docs stop contradicting it (#426)

### Fixes

- Reject a malformed port when the catalog loads, instead of a 500 at deploy (#425)

## [1.41.0] - 2026-10-09

### Features

- List Sia hostd storage nodes (#422)

## [1.40.2] - 2026-10-09

### Fixes

- Let a catalog port bind to loopback, so a wallet dashboard stays off the internet (#423)

## [1.40.1] - 2026-10-08

### Fixes

- Stop 4 s DNS stalls on the isolated bridge by giving its containers their own resolvers (#421)

## [1.40.0] - 2026-10-07

### Features

- List Noderr Micronodes with its testnet status stated, so nobody installs it expecting income (#419)

## [1.39.7] - 2026-10-06

### Dependencies

- Bump the minor-and-patch group with 5 updates (#418)

### Maintenance

- Drop the dead .tbd/ ignore rule; that tracker is gone (#416)
- Name the tracker's remote by an alias, so this repo no longer says where it is (#415)
- Keep Co-Authored-By trailers out of commits made with the beads hooks (#414)
- Tell agents this repo tracks work in beads (#413)
- Drop a machine-specific lefthook path from the committed hook (#412)
- Keep wallet-bearing beads off this public repo for good (#411)

## [1.39.6] - 2026-10-01

### CI

- Bump the github-actions group with 5 updates (#408)

### Dependencies

- Close three urllib3 advisories by moving to 2.8.0 (#410)

### Documentation

- Keep the table of contents on the home page, only the side nav is hidden (#407)

## [1.39.5] - 2026-09-30

### CI

- Let the stale job save its progress (#399)

### Documentation

- Hide the table of contents so the banner and screenshots get the full width (#405)
- Show the real app to a first-time visitor on the site and the README (#404)
- Publish the docs as a site at https://geiserx.github.io/CashPilot/ (#403)
- Make the README and docs match the code (#402)
- Fix broken README links on Docker Hub and a wrong mkdocs --strict comment (#401)
- Keep the README short and move the details into docs (#400)

### Fixes

- Show the new logo's jet on the welcome page, not the old plane (#406)

## [1.39.4] - 2026-09-29

### CI

- Let the stale workflow actually close issues (#395)

### Documentation

- New banner and social preview (#398)
- Read the banner from docs/images/banner.svg and drop the old copy (#396)
- Add the banner at docs/images/banner.svg where the portfolio looks (#397)

## [1.39.3] - 2026-09-28

### Dependencies

- Bump the minor-and-patch group with 2 updates (#394)

### Documentation

- Stop the sample relay config logging a harmless guard notice every minute (#393)

## [1.39.2] - 2026-09-27

### Documentation

- Stop the sample relay config filling notices.log with warnings (#391)

### Fixes

- Close the rollup issue when the weekly report is clean, and retire earn.cc and WizardGain (#392)

## [1.39.1] - 2026-09-27

### Fixes

- Stop flagging a digest-pinned service as outdated (#390)

## [1.39.0] - 2026-09-27

### Documentation

- Make the Pages buttons visible and stop the home page claiming things CashPilot does not do (#387)
- Fix the isolation guide's DNS advice and add what the gVisor rollout found (#386)

### Features

- Keep services under gVisor across dashboard redeploys (#388)

## [1.38.0] - 2026-09-26

### Features

- Let earners run on a firewalled bridge, and document how to protect a home network (#384)

## [1.37.10] - 2026-09-26

### Fixes

- Keep an export valid when a host path was not supplied (#383)

## [1.37.9] - 2026-09-26

### Fixes

- Refuse a WebUI address with an octet over 255 (#382)

## [1.37.8] - 2026-09-25

### Fixes

- Give the node its full stop grace instead of a 10 second kill (#381)

## [1.37.7] - 2026-09-25

### Fixes

- Let a reverse proxy reach the node WebUI again, loopback stays the default (#380)

## [1.37.6] - 2026-09-25

### Fixes

- Stop a redeploy rebuilding one machine's node with another machine's address (#379)

## [1.37.5] - 2026-09-25

### Fixes

- Let a redeploy carry catalog command fixes and retyped passwords to running services (#378)

## [1.37.4] - 2026-09-25

### Fixes

- Stop publishing the node's WebUI and API on every interface of the host (#376)

## [1.37.3] - 2026-09-25

### Fixes

- Stop telling operators they are paid in STORJ now that payouts are USDC (#375)

## [1.37.2] - 2026-09-21

### Dependencies

- Take uvicorn's keep-alive and Connection: close fixes (uvicorn 0.53.0, ruff 0.16.8, tzdata 2026.4) (#374)

## [1.37.1] - 2026-09-21

### CI

- Stop GitHub adding a co-author trailer to every pin commit (#372)

### Fixes

- Stop re-flagging dead services whose sites merely stay up (#373)

## [1.37.0] - 2026-09-20

### Features

- Tell an ARM worker before deploying that a provider has no build for it (#370)

## [1.36.11] - 2026-09-20

### Fixes

- Stop promising ARM builds that do not exist, and start checking (#369)

## [1.36.10] - 2026-09-20

### Fixes

- Run the real ARM build of Traffmonetizer on ARM workers (#368)

## [1.36.9] - 2026-09-20

### Fixes

- Stop browsers running the previous release's app.js after an upgrade (#367)

## [1.36.8] - 2026-09-20

### Documentation

- The image is amd64 only; the ARM tags exist but are mislabelled (#364)

### Fixes

- Make Logs, Restart and Stop work again on every service (#366)

## [1.36.7] - 2026-09-19

### Documentation

- Tell Mysterium users to redeploy once, and to check the mount first (#362)

### Fixes

- Stop a redeploy moving a node onto a different identity (#363)

## [1.36.6] - 2026-09-19

### CI

- Bump the github-actions group across 1 directory with 2 updates (#356)

### Dependencies

- Bump ruff from 0.16.6 to 0.16.7 in the minor-and-patch group (#359)
- Bump ruff from 0.16.5 to 0.16.6 in the minor-and-patch group (#358)

### Fixes

- Let the node run sudo so sessions stop dying at setup (#361)
- Stop the crypto-earnings tests expiring 30 days after they were written (#357)

## [1.36.5] - 2026-08-31

### Dependencies

- Bump the minor-and-patch group with 2 updates (#355)

### Fixes

- Stop cutting a release when only the dev tools moved (#354)

## [1.36.4] - 2026-08-24

### CI

- Bump the github-actions group with 5 updates (#353)

### Dependencies

- Bump the minor-and-patch group with 3 updates (#352)

## [1.36.3] - 2026-08-24

### Dependencies

- Bump the minor-and-patch group with 6 updates (#350)

### Fixes

- Make dependency updates reach the image (#351)

## [1.36.2] - 2026-08-19

### Fixes

- Cap offline pushes per worker — episode damping lost to a rhythmic phone (#349)

## [1.36.1] - 2026-08-19

### Fixes

- One offline push per episode, not one per phone nap (#348)

## [1.36.0] - 2026-08-19

### Features

- Update CashPilot from the dashboard (#346)

## [1.35.2] - 2026-08-19

### Fixes

- Bitping, proxybase and urnetwork could never authenticate (#345)

## [1.35.1] - 2026-08-14

### Fixes

- Tell the truth about Presearch, PassiveApp and Bytelixir (#340)

## [1.35.0] - 2026-08-13

### Features

- The UI can now report that it cannot do its job (#334)

## [1.34.2] - 2026-08-13

### Fixes

- A worker that cannot see Docker now says so (#333)

## [1.34.1] - 2026-08-13

### Fixes

- Make the alert pipeline able to report its own failures (#332)

## [1.34.0] - 2026-08-13

### Features

- A worker going offline now notifies, not just logs (#331)

## [1.33.3] - 2026-08-13

### Fixes

- Report unhealthy when the worker cannot reach the UI (#330)

## [1.33.2] - 2026-08-10

### Fixes

- Surface kept_from_previous_deployment in the deploy result (CashPilot-23yb) (#328)

## [1.33.1] - 2026-08-10

### Fixes

- Export docker.resources instead of silently dropping it (CashPilot-65q4) (#327)

## [1.33.0] - 2026-08-10

### Features

- Give collector notices the same dedupe and push that errors get (CashPilot-vb78) (#326)

## [1.32.0] - 2026-08-10

### Dependencies

- Bump the minor-and-patch group with 20 updates (#323)

### Features

- Add cpu_shares resource control to protect earners under host contention (#317)

## [1.31.0] - 2026-08-10

### Features

- Storj warns when satellites cannot reach the node (CashPilot-1gmy) (#321)

## [1.30.0] - 2026-08-10

### Features

- Flag a dial-back service whose advertised address the machine no longer has (#320)

## [1.29.0] - 2026-08-10

### Features

- Storj health signal for satellite dial-back failure + DDNS guidance (#318)

### Fixes

- The nightly live check never ran — a fabricated action pin killed it at setup (#315)

## [1.28.0] - 2026-08-08

### Features

- A 401 and a timeout are different problems — failure taxonomy end to end (CashPilot-5bdm) (#313)

## [1.27.0] - 2026-08-07

### Documentation

- Earnings benchmarks — venue, privacy line, generator contract (CashPilot-pbyv) (#309)
- Fleet upgrades + add-a-server onboarding — announce-only default, sidecar self-upgrade, no stored SSH (CashPilot-t5ja) (#307)

### Features

- Salad and deeper-network verifiably run referral programs — two new action items (#311)

## [1.26.0] - 2026-08-07

### Features

- Probe dead services for resurrection — blindness to dead→alive cost 5 months of Bytebenefit signups (CashPilot-lv8v) (#305)

### Fixes

- A name hit without the managed label is not ours — the worker could be told to force-remove itself (CashPilot-o4uw) (#306)

## [1.25.0] - 2026-08-07

### Features

- Referral registry + self-audit — a bare link can no longer hide (#304)

## [1.24.3] - 2026-08-07

### Fixes

- Bytebenefit lives at bytebenefit.io — revive with referral link (#303)

## [1.24.2] - 2026-08-07

### Fixes

- Judge an Android client against Android releases, not against the server (#302)

## [1.24.1] - 2026-08-07

### Fixes

- The update banner was always visible, empty, and linked nowhere (#301)

## [1.24.0] - 2026-08-07

### Features

- Measure in a browser whether the UI can actually be read (#299)

## [1.23.2] - 2026-08-07

### Fixes

- Modal buttons were painted in the link colour and underlined (#298)

## [1.23.1] - 2026-08-07

### Fixes

- Answer 401 before parsing an unauthenticated request body (#297)

## [1.23.0] - 2026-08-07

### Features

- Reconcile payouts against receipts, and make the wrong version unbuildable (#295)

## [1.22.1] - 2026-08-07

### Documentation

- The install recipe, from having actually installed it (#293)

### Fixes

- Say which ProxyBase holds the wallet (#294)

## [1.22.0] - 2026-08-07

### Documentation

- The submitted icon was wrong, and so was my reason (#290)

### Features

- A read-only API token, so a dashboard need not hold the keys (#291)

## [1.21.0] - 2026-08-07

### Documentation

- Say why the CA templates use :latest on purpose (#286)
- Publish the measured memory floor, not a guessed limit (#283)
- Correct a fabricated bead reference (#281)
- Act on the healthcheck the images already declare (#279)

### Features

- A Heimdall enhanced-app tile, ready to submit (#287)
- Name the volumes that hold money, in the catalog's own words (#277)

### Fixes

- One official mark, with the sun touching all four edges (#288)
- Stop telling people to publish the worker API on every interface (#280)
- Proxybase pays to an account, not a minted wallet (#276)

### Testing

- No tracked file may state a credential literally (#284)
- Pin the device ceiling's refusal, and stop asserting on source text (#282)
- Refuse to run against a tree contaminated by another branch (#278)

## [1.20.0] - 2026-08-06

### Documentation

- Stop publishing the internal growth playbook as a page (#271)

### Features

- Show what is actually at each payout address (dv6 tier 2) (#275)
- Read on-chain balances, honestly (dv6 tier 2, first slice) (#273)
- The payout screen — where your money actually goes (#274)
- Join the payout catalog to what was actually deployed (#269)

### Fixes

- Highlight the sidebar link for the page you are on (#272)

## [1.19.0] - 2026-08-06

### Documentation

- Say why the UI and worker have separate data volumes, and enforce it (#265)

### Features

- Declare where every service actually pays out (#267)

## [1.18.0] - 2026-08-06

### Documentation

- A restore page, because losing .fernet_key is unrecoverable (#262)

### Features

- Tell the operator when a newer release exists (#263)

## [1.17.0] - 2026-08-06

### Features

- Say what the schema is and what just migrated (#261)

### Fixes

- Bump the compose pins through a PR, because main is protected (#260)

## [1.16.0] - 2026-08-06

### CI

- Bump the example compose pins, so the check guards the release (#258)

### Documentation

- A self-hosting operability review, checked against the repo (#259)
- Group the top-level nav and build the site before merging, not after (#257)

### Features

- Accept a paired client's own earnings history (#256)

## [1.15.0] - 2026-08-06

### Documentation

- Generate the guide nav and index from the catalog (#253)

### Features

- Earnings readings record which machine took them (#255)

### Fixes

- Three releases shipped one worker image, reporting the wrong version (#254)

## [1.14.1] - 2026-08-05

### Fixes

- The fleet page turned "the phone could not tell" into "stopped" (#252)

## [1.14.0] - 2026-08-05

### Documentation

- CLAUDE.md denied a capability that has shipped since v1.5.1 (#249)
- Generate CHANGELOG.md from the ~200 releases that already happened (#251)
- Explain GPU passthrough, and pin that it stays optional (#248)

### Features

- Show host disk and GPU in the services table (#250)

## [1.13.0] - 2026-08-05

### Documentation

- The quickstart no longer contradicts the security page (#246)
- One configuration reference, and it states which source wins (#245)

### Features

- Workers report disk and GPU, and say when they cannot tell (#247)

## [1.12.1] - 2026-08-05

### Documentation

- Add UPGRADING.md, and pin the compose examples to 1.12 (#243)

### Fixes

- A container ID never overwrites a worker's real name (#244)

## [1.12.0] - 2026-08-05

### Features

- The heartbeat response carries what the worker's platforms earned (#242)

### Fixes

- Stop publishing agent working files on the public docs site (#241)

## [1.11.36] - 2026-08-05

### Fixes

- The claim modal said "Service not found" about services that exist (#240)

## [1.11.35] - 2026-08-05

### Fixes

- Show the version the app is actually running (#239)

## [1.11.34] - 2026-08-05

### Fixes

- The two container inventories no longer disagree (#238)

## [1.11.33] - 2026-08-05

### Fixes

- Three ways the fleet page misled the person reading it (#237)

## [1.11.32] - 2026-08-05

### Fixes

- Stop asserting a zero nobody measured, and say why Settings is empty (#236)

## [1.11.31] - 2026-08-05

### CI

- Make five guards report what they actually checked (#234)

### Fixes

- Unknown watts must suppress the net, not price it at zero (#235)

## [1.11.30] - 2026-08-05

### Fixes

- Bound the window in which the shared key still works for a worker (#233)

## [1.11.29] - 2026-08-05

### Fixes

- Collect credentials that were stored before saving them began tracking (#232)

## [1.11.28] - 2026-08-05

### Fixes

- Exchange-rate staleness was computed, published, and read by nobody (#231)

## [1.11.27] - 2026-08-05

### Fixes

- A fresh install and an upgraded one had different config schemas (#230)
- One ERROR per request when /fleet is not writable (#229)

## [1.11.26] - 2026-08-05

### Fixes

- The lockout alarm skipped the lockout it was most needed for (#228)

## [1.11.25] - 2026-08-05

### Fixes

- Two affirmatives nobody had earned (#227)

## [1.11.24] - 2026-08-04

### Fixes

- A container nobody could measure reported 0.00% CPU (#226)
- The release was announced before the images existed (#225)

## [1.11.23] - 2026-08-04

### Fixes

- Ticking two nodes behind one connection warned about nothing (#224)

## [1.11.22] - 2026-08-04

### Fixes

- The wizard's expected end state was a dashboard reading zero (#223)

## [1.11.21] - 2026-08-04

### Fixes

- The LAN-isolation warning named the wrong service, twice (#222)

## [1.11.20] - 2026-08-04

### Fixes

- A worker named "toString" was never flagged as a duplicate (#221)

## [1.11.19] - 2026-08-04

### Fixes

- Two worker rows, one name, and no way to tell them apart (#220)

## [1.11.18] - 2026-08-04

### Fixes

- The running-costs feature had no way to configure it (#219)

## [1.11.17] - 2026-08-04

### Fixes

- Neither image knew what version it was, so skew was undetectable (#218)
- The header plane was white and the wordmark was not the brand pink (#217)

## [1.11.16] - 2026-08-04

### Fixes

- The test suite ran against a resolution nothing else used (#216)
- Two more route sweeps were quietly shrinking on Starlette 1.3 (#215)

## [1.11.15] - 2026-08-04

### Fixes

- The fleet-offline recovery message named the wrong variable (#214)

## [1.11.14] - 2026-08-04

### Fixes

- A service was called idle before it had a chance to earn (#213)

## [1.11.13] - 2026-08-04

### Fixes

- A container you started yourself got live buttons that 404 (#212)

## [1.11.12] - 2026-08-04

### Fixes

- The credential checker was correct, complete, and had no caller (#211)

## [1.11.11] - 2026-08-04

### Fixes

- A worker that cannot read Docker fabricated downtime for every service (#210)

## [1.11.10] - 2026-08-04

### Fixes

- A correct balance was thrown away and reported as a collector failure (#209)

## [1.11.9] - 2026-08-04

### Fixes

- The one credential needing a shell command had no hint on screen (#208)

## [1.11.8] - 2026-08-04

### Fixes

- Three catalog entries stated their payout minimum in two units (#207)

## [1.11.7] - 2026-08-04

### Fixes

- Every wizard-deployed host registered as "cashpilot-{hostname}" (#206)

## [1.11.6] - 2026-08-04

### Fixes

- Flatline alerts reached the database, the notifier, and nobody else (#205)

## [1.11.5] - 2026-08-04

### Fixes

- An upgraded install kept its provider credentials in plaintext forever (#204)

## [1.11.4] - 2026-08-04

### Fixes

- The release workflow could not pass its own test suite (#203)
- The dashboard asserted $0.00 before anything had ever looked (#202)
- An unreachable host reported its containers as running (#201)
- A dollar balance was compared against a token minimum at 1:1 (#200)
- Fleet running costs subtracted a EUR tariff from a USD gross (#199)
- Removing a worker no longer locks the host out permanently (#197)
- Net earnings subtracted a EUR cost from a USD gross (beads batch 13) (#196)
- An undocumented payout minimum is not zero, and settings that never applied (beads batch 12) (#195)
- The quickstart installed 1.4 (issue #188), and bump cryptography past a CVE (#194)
- A wizard that congratulated failed deploys, and a modal missing its own recommendation (beads batch 11) (#193)

### Testing

- Prove the auth guard for every route instead of 14 hand-listed handlers (#198)

## [1.11.3] - 2026-08-04

### Fixes

- Preflight now applies the schema's documented vps_ip default (#192)

### Testing

- Two guards that could not fail, and one bead corrected (#191)

## [1.11.2] - 2026-08-04

### Fixes

- An unreachable machine is not a machine earning nothing (beads batch 8) (#190)
- Releases that publish nothing, and docs naming the wrong encryption key (beads batch 7) (#189)

## [1.11.1] - 2026-08-04

### Fixes

- Credentials alone now collect, and the collection test can fail (beads batch 6) (#187)

## [1.11.0] - 2026-08-04

### Features

- Make payouts visible — a queue to answer them, and progress toward the next one (#181)

## [1.10.1] - 2026-08-03

### Fixes

- Correct money, access-control and recovery defects found auditing v1.10.0

## [1.10.0] - 2026-08-02

### Features

- Own the attribution risk, and contain the lateral one (CashPilot-q0o) (#174) [skip ci]
- Is this machine worth keeping powered on? (CashPilot-l01) (#173) [skip ci]
- Optional container runtime, explicitly unsupported (CashPilot-54q) (#175) [skip ci]
- Payouts, lifetime-vs-balance, and how far off the cashout is (CashPilot-1og) (#171) [skip ci]
- Drop unsafe-inline from the CSP (CashPilot-guw) (#176) [skip ci]
- Generate the README service tables from the catalog (CashPilot-9q1) (#172) [skip ci]
- Encrypted export of irreplaceable service state (CashPilot-qqo) (#170) [skip ci]
- Notice when a provider changes its API, and test credentials on demand (CashPilot-bfl) (#169) [skip ci]
- Is anything actually crossing the wire? (CashPilot-t6y) (#168) [skip ci]

### Refactoring

- Componentize the duplicated app.js markup builders (CashPilot-cyc) (#179)
- Break the main -> routers -> main import cycle (CashPilot-sux) (#177) [skip ci]

## [1.9.1] - 2026-08-02

### Fixes

- Record only per-IP limits a provider actually states (CashPilot-4qv) (#167)

## [1.9.0] - 2026-08-02

### Features

- See the fleet the way providers do — by IP, not by machine (CashPilot-5qc) (#166)

## [1.8.0] - 2026-08-02

### Features

- Per-service disclosure — what it does with your machine (CashPilot-66x) (#165)
- Producer state — is it earning, not just running (CashPilot-b4e)

### Fixes

- Publish both images on every release, and fail if a tag is missing (CashPilot-0zw)

## [1.7.0] - 2026-08-02

### Documentation

- Clear the outstanding CodeRabbit findings on merged PRs

### Features

- Report net profit, not just gross earnings (CashPilot-f5u)

### Fixes

- Charge power per worker, not once for the whole fleet (CashPilot-yh5)

## [1.6.0] - 2026-08-02

### Documentation

- State the security defaults and enforce them in tests (CashPilot-964)
- Match the site theme to the product it documents

### Features

- Let the catalog declare a device, fixing Mysterium's missing TUN (CashPilot-6rv)

### Fixes

- Stop the flatline check crying wolf, and clear it on recovery

## [1.5.0] - 2026-08-02

### CI

- Bump the github-actions group with 4 updates (#144)

### Documentation

- Document the TUN device failure that looks like a healthy node
- Render the feature icons and redraw the header logo
- Record what CashPilot will never do (CashPilot-kct)
- Replace the competitor matrix with a comparison that stays true (CashPilot-qkc)
- Add a direction and roadmap page (#140)

### Features

- Detect services that are running but no longer earning (CashPilot-kbs)
- Persist the deployed spec and redeploy from it (CashPilot-tkd)
- Tell the user when a credential is about to expire (CashPilot-aug)
- Pre-deploy reality check (CashPilot-w58)
- Refuse deletes that would destroy irreplaceable state (CashPilot-efx)

### Fixes

- Detect release changes since the last tag, not the last commit
- Pin the example compose files to major.minor, not :latest (CashPilot-jz3)
- Stop logging raw worker error bodies, and 3 review follow-ups
- Clamp earnings per platform so a payout can't erase real earnings (CashPilot-glc)
- Stop silently destroying stored credentials (CashPilot-1ii)

## [1.4.4] - 2026-08-01

### Fixes

- Offer the durable cookies, not just the 2-hour one (#139)

## [1.4.3] - 2026-08-01

### Documentation

- Add language identifiers to the log-output code fences (#137)
- Record what actually resisted the container hardening (#136)
- Record the live-fleet hazards that look fine from outside (#135)

### Fixes

- Read the balance from the metric card, not a heading level (#138)

## [1.4.2] - 2026-07-31

### Fixes

- Do not use an ephemeral container ID as the worker identity (#134)
- Stop reporting a session-capture referral link as dead (#133)

## [1.4.1] - 2026-07-31

### Features

- Add proxybase.xyz service definition (#126)

## [1.4.0] - 2026-07-31

### Features

- Persist collector alerts and deliver them out-of-band (CashPilot-1ty) (#132)
- Weekly catalog liveness check with referral-link guard (CashPilot-owv) (#131)

## [1.3.11] - 2026-07-31

### Fixes

- Record the FX rate with each earnings reading (CashPilot-rrr) (#130)

## [1.3.10] - 2026-07-31

### Fixes

- Drop all capabilities + no-new-privileges on deployed containers (CashPilot-a5p) (#129)

## [1.3.9] - 2026-07-31

### Fixes

- Let operators opt specific volume roots past the block (CashPilot-52w) (#128)

## [1.3.8] - 2026-07-31

### Dependencies

- Update mkdocs-material requirement from >=9.7.6 to >=9.7.7 (#125)

### Fixes

- Refuse deploying broken/dropped services, not just dead (CashPilot-rp3) (#127)

## [1.3.7] - 2026-07-18

### Refactoring

- Extract shared action-button icon constants (CashPilot-cyc) (#124)

## [1.3.6] - 2026-07-18

### Performance

- Batch health-check writes, PRAGMA synchronous=NORMAL, concurrent exchange fetch (CashPilot-perf) (#123)

## [1.3.5] - 2026-07-18

### Fixes

- HSTS + CSP hardening directives + session cookie Secure behind a trusted proxy (CashPilot-sec) (#122)

## [1.3.4] - 2026-07-18

### Refactoring

- Extract SSRF worker-URL validation into app/worker_proxy.py (CashPilot-sux) (#121)

## [1.3.3] - 2026-07-18

### Fixes

- Unify the two deploy flows so the detail view validates + surfaces errors (CashPilot-cyc) (#120)

## [1.3.2] - 2026-07-18

### Fixes

- Api_worker_command earnings bug + main.py de-duplication (CashPilot-1k5) (#119)

## [1.3.1] - 2026-07-18

### Fixes

- Give each worker a stable client_id instead of its mutable hostname (CashPilot-ng1) (#118)

## [1.3.0] - 2026-07-18

### Features

- Detect deployed-image vs catalog-image drift and warn (CashPilot-5wi) (#117)

## [1.2.0] - 2026-07-18

### CI

- Install docker SDK so CI runs the full suite (fix red main from cm6 floor) (#115)

### Features

- Stricter loader validation to catch malformed entries (CashPilot-keb) (#116)

### Testing

- Harden security-path coverage + fix weak/flaky tests (CashPilot-cm6) (#114)

## [1.1.3] - 2026-07-18

### Performance

- Bcrypt off the event loop, earnings(date) index, bounded metrics cardinality (CashPilot-apm) (#113)

## [1.1.2] - 2026-07-18

### CI

- Pin third-party actions to SHAs, add HEALTHCHECKs, sync worker Docker Hub desc (CashPilot-7br) (#112)

## [1.1.1] - 2026-07-18

### Maintenance

- Remove verified dead code (CashPilot-4s2, partial) (#110)

## [1.1.0] - 2026-07-18

### Features

- Optional /metrics bearer token + atomic first-owner creation (CashPilot-2zx) (#109)

## [1.0.4] - 2026-07-18

### Fixes

- Pin validated worker IP to close SSRF DNS-rebinding TOCTOU (CashPilot-drz) (#111)
- Bind UI + Docker-socket worker to loopback by default (CashPilot-jia) (#107)

## [1.0.3] - 2026-07-17

### Fixes

- Durably revoke sessions on user delete/demote (survives restart) (#106)

## [1.0.2] - 2026-07-17

### Other

- Security + reliability + docs: whole-repo audit follow-ups (#105)

## [1.0.1] - 2026-07-17

### Dependencies

- Update tzdata requirement from >=2026.2 to >=2026.3 (#102)

### Fixes

- Migrate to GHCR peer-cli image + Access Token credentials (#103) (#104)

## [1.0.0] - 2026-07-10

### Features

- Per-worker fleet keys (full cutover, v1.0.0) (#101)

## [0.6.22] - 2026-07-10

### Performance

- Deferred audit follow-ups (health growth, first-run token, orchestrator coverage) (#100)

## [0.6.21] - 2026-07-10

### Fixes

- Code-audit findings — container escape, event-loop stalls, authz, error surfacing (#98)

## [0.6.20] - 2026-07-10

### Features

- Unstable health badge + /metrics exposure warning (#97)

## [0.6.19] - 2026-07-08

### Fixes

- Raise bitping mem_limit 128m->192m to prevent OOM (#96)

## [0.6.18] - 2026-07-05

### CI

- Bump the github-actions group with 2 updates (#94)
- Use GitHub-hosted ubuntu-latest runners (#93)

### Features

- Durable per-service Docker resource limits (#95)

### Security

- Block fork PRs from running on the self-hosted runner (#92)

## [0.6.17] - 2026-06-17

### CI

- Bump starlette from 1.0.1 to 1.3.1 (#91)

## [0.6.16] - 2026-06-17

### CI

- Bump cryptography from 48.0.0 to 48.0.1 (#90)

## [0.6.15] - 2026-06-17

### CI

- Bump python-multipart from 0.0.29 to 0.0.31 (#89)

## [0.6.14] - 2026-06-13

### CI

- Build multi-arch images via QEMU on the X64 runner (#86)

### Features

- Clearer earnings-tracking state on the dashboard (#82 follow-up) (#88)

### Fixes

- Make docker compose pull/up the correct update path (#84) (#87)

## [0.6.13] - 2026-06-11

### Fixes

- Codebase audit — bugs, dead code, hardening, test gaps (#85)

## [0.6.12] - 2026-06-11

### CI

- Bump the github-actions group with 9 updates (#81)
- Allow github-actions major bumps (#80)
- Bump deprecated GitHub Actions to current majors (#79)

### Fixes

- Repocket container env should be RP_EMAIL + RP_API_KEY (#82) (#83)

### Maintenance

- Remove AGENTS.md (migrated to CLAUDE.md)
- Merge AGENTS.md into CLAUDE.md
- Add CLAUDE.md

## [0.6.11] - 2026-05-25

### Documentation

- Add CashPilot-Desktop to ecosystem table

### Features

- Redesign onboarding as standalone synthwave page (#78)

## [0.6.10] - 2026-05-24

### Features

- Add Anyone Protocol collector and fix CI worker manifest (#77)

## [0.6.9] - 2026-05-23

### Fixes

- Auto-purge workers offline > 1 hour from fleet page (#76)

## [0.6.8] - 2026-05-23

### Fixes

- Update Earn.fm tests for Supabase auth constructor (#73)
- Earn.fm collector (Supabase auth), exchange rates, and CSP (#72)

### Maintenance

- Format earnfm.py (trailing newline) (#75)
- Trigger release build after test fix (#74)

## [0.6.7] - 2026-05-23

### Fixes

- Bytelixir collector incorrectly rejects authenticated dashboard at / (#71)

## [0.6.6] - 2026-05-23

### Fixes

- Sanitize credential values on save and improve Bytelixir hints (#70)

## [0.6.4] - 2026-05-23

### Fixes

- Chart and inline colors respect theme (light mode readability) (#69)

## [0.6.3] - 2026-05-23

### Fixes

- Use python -m uvicorn in Docker CMD (shebang path mismatch) (#68)

### Maintenance

- Add version input to build dispatch, pin compose to v0.6.2 (#67)

## [0.6.2] - 2026-05-23

### Fixes

- Release workflow skip compose pin push (branch protection) (#66)
- Rebuild worker on catalog changes, improve credential UX (#64)

## [0.6.1] - 2026-05-23

### Features

- EarnFM token auth, Prometheus metrics, orchestrator resilience (#62)

### Fixes

- Pin Docker images to v0.5.1 instead of latest
- Pin Docker images to v0.5.1 instead of latest

## [0.5.1] - 2026-05-23

### CI

- Convert Docker build to native split-build (amd64+arm64)

### Features

- Drop privileged from all services, rewrite earnfm to token auth (#61)

## [0.4.1] - 2026-05-19

### Dependencies

- Update pytest-cov requirement from >=5.0 to >=7.1.0 (#55)
- Update ruff requirement from >=0.11.0 to >=0.15.13 (#53)
- Update pytest requirement from >=8.0 to >=9.0.3 (#51)

### Features

- Security hardening, collector refactor, and API conformance (#57)

## [0.3.4] - 2026-05-19

### Dependencies

- Update uvicorn requirement from >=0.46.0 to >=0.47.0 (#52)

## [0.3.3] - 2026-05-19

### Dependencies

- Update python-multipart requirement from >=0.0.28 to >=0.0.29 (#50)
- Update pytest-asyncio requirement from >=0.23 to >=1.3.0 (#56)
- Update tzdata requirement from >=2024.1 to >=2026.2 (#54)

### Fixes

- Container crash when started with --user flag (Unraid) (#49)

## [0.3.2] - 2026-05-13

### Fixes

- Reject deploy of dead services and gate release on CI (#47)

## [0.3.1] - 2026-05-13

### Fixes

- Ecosystem audit — auth hardening, compose fixes, fleet docs, XSS, validation (#46)

## [0.2.90] - 2026-05-12

### Fixes

- Correct Presearch env var name to REGISTRATION_CODE (#45)

## [0.2.89] - 2026-05-12

### Dependencies

- Update python-multipart requirement from >=0.0.27 to >=0.0.28 (#43)

## [0.2.88] - 2026-05-04

### Dependencies

- Update httpx requirement from >=0.28 to >=0.28.1 (#39)

## [0.2.87] - 2026-05-04

### Dependencies

- Update fastapi requirement from >=0.115 to >=0.136.1 (#40)

## [0.2.86] - 2026-05-04

### Dependencies

- Update apscheduler requirement from >=3.10 to >=3.11.2 (#41)
- Update mkdocs-material requirement from >=9.5 to >=9.7.6 (#42)

## [0.2.85] - 2026-04-27

### Dependencies

- Update jinja2 requirement from >=3.1 to >=3.1.6 (#37)

## [0.2.84] - 2026-04-27

### Dependencies

- Update aiosqlite requirement from >=0.20 to >=0.22.1 (#36)

## [0.2.83] - 2026-04-27

### Dependencies

- Update uvicorn requirement from >=0.34 to >=0.46.0 (#34)

## [0.2.82] - 2026-04-27

### Dependencies

- Update cryptography requirement from >=44.0 to >=47.0.0 (#33)

## [0.2.81] - 2026-04-27

### Dependencies

- Update pyyaml requirement from >=6.0 to >=6.0.3 (#35)

## [0.2.80] - 2026-04-27

### Dependencies

- Update docker requirement from >=7.0 to >=7.1.0 (#32)

## [0.2.79] - 2026-04-27

### Dependencies

- Update uvloop requirement from >=0.21 to >=0.22.1 (#31)

## [0.2.78] - 2026-04-27

### Dependencies

- Update bcrypt requirement from >=4.0 to >=5.0.0 (#30)

## [0.2.77] - 2026-04-27

### CI

- Switch to self-hosted runner
- Switch to self-hosted runner
- Switch to self-hosted runner
- Switch to self-hosted runner
- Switch to self-hosted runner
- Switch to self-hosted runner
- Switch to self-hosted runner
- Switch to self-hosted runner

### Dependencies

- Update python-multipart requirement from >=0.0.18 to >=0.0.27 (#29)

### Documentation

- Add Codecov badge to README (#28)

### Features

- Add social preview image (1280x640 Open Graph)

### Fixes

- Add setup-python to CodeQL for self-hosted runner (#26)

### Testing

- Improve test coverage to 90%+ (#27)

## [0.2.76] - 2026-04-18

### Fixes

- Update Storj deployment and add stop_timeout support (#25)

## [0.2.75] - 2026-04-17

### Features

- Add option to clear service credentials (#23)

### Maintenance

- Add .ghost-portfolio.yml for portfolio page

## [0.2.74] - 2026-04-16

### Fixes

- Update proxyrack.yml to match min. payout. (#21)

## [0.2.73] - 2026-04-15

### Fixes

- Add missing fleet_key.py to worker Docker image (#20)

## [0.2.72] - 2026-04-15

### Fixes

- Use `UTC` import instead of `datetime.UTC` attribute (#18)

## [0.2.71] - 2026-04-15

### Fixes

- Suppress stack trace exposure in worker status page (#17)

## [0.2.70] - 2026-04-15

### Fixes

- Drop passlib + security hardening — fixes #15 (#16)

## [0.2.69] - 2026-04-15

### Features

- Add stale issues workflow

### Fixes

- Truncate password by UTF-8 bytes, not characters (closes #15)

### Maintenance

- Format test_summary_bonus.py

## [0.2.68] - 2026-04-05

### Features

- Signup bonus offset — subtract promotional credits from balances

## [0.2.67] - 2026-04-05

### Fixes

- 4 review findings — encryption, auth, storj tests, traffmon heuristic

## [0.2.66] - 2026-04-05

### Fixes

- MystNodes auto-settle cashout, rewards link, claim modal

## [0.2.65] - 2026-04-05

### Fixes

- Correct cashout URLs and min payout amounts

## [0.2.64] - 2026-04-05

### Fixes

- Traffmonetizer requires browser JWT (reCAPTCHA blocks login)

## [0.2.63] - 2026-04-05

### Fixes

- Traffmonetizer uses email/password, not Docker token

## [0.2.62] - 2026-04-05

### Fixes

- Update PacketStream scraper for new dashboard HTML

## [0.2.61] - 2026-04-05

### Fixes

- Green toast after credential save, silent dashboard refresh

## [0.2.60] - 2026-04-05

### Fixes

- Remove all optional collector fields, add hints for every service

## [0.2.59] - 2026-04-05

### Fixes

- Credential modal alignment, hide optional fields, add hints

## [0.2.58] - 2026-04-05

### Features

- Inline credential update from dashboard and notifications

## [0.2.57] - 2026-04-04

### Documentation

- Add growth strategy playbook

### Features

- Support Android apps in worker heartbeat and UI
- Add CodeRabbit configuration

### Fixes

- Label Android TX/RX in dashboard sub-rows
- Recreate idx_workers_status after migration, minor cleanups
- Use stable client_id for worker identity, add worker tests
- Address review findings on Android worker support
- Center sun in favicon, icon, and logo SVGs

### Maintenance

- Update to tailored CodeRabbit config

## [0.2.56] - 2026-04-02

### Dependencies

- Update bcrypt requirement from <4.1,>=4.0 to >=4.0,<5.1

### Documentation

- Add cross-references to related projects

## [0.2.55] - 2026-04-02

### Maintenance

- Update all icons and banner to new airplane logo

## [0.2.54] - 2026-03-31

### Documentation

- Update roadmap with all built features
- Add v1.5 Multi-Platform Agents to roadmap

### Features

- Add Salad earnings collector
- Add related projects section

### Fixes

- Auto-create external deployment for manual-only collectors
- Salad uses auth cookie + XSRF double-submit, not Bearer
- Salad API moved to app-api.salad.com with Bearer auth

## [0.2.53] - 2026-03-30

### Security

- Comprehensive audit and hardening (v0.2.49)

## [0.2.52] - 2026-03-30

### Fixes

- Use CSS grid for collector credentials to prevent overflow
- Use fence_code_format for mermaid (fence_mermaid removed in pymdownx 10+)

## [0.2.51] - 2026-03-30

### Features

- Add app icon for Unraid CA template

### Fixes

- Add credential fields for bytelixir/grass, setup guide links in wizard

## [0.2.50] - 2026-03-30

### Features

- Support Bearer API key auth on all API endpoints

## [0.2.49] - 2026-03-30

### Features

- Add Setup Guide links to service detail views
- Add repo polish: tests, templates, docs site, Unraid templates, comparison table
- Add Docker Hub README sync workflow

### Fixes

- Remove draft posts from repo

## [0.2.48] - 2026-03-28

### Fixes

- Fix Titan Network dashboard URL to edge.titannet.io

## [0.2.47] - 2026-03-28

### Fixes

- Fix dashboard URLs for Titan Network and Uprock

## [0.2.46] - 2026-03-28

### Fixes

- Remove GRASS from crypto-to-USD conversion

## [0.2.45] - 2026-03-28

### Fixes

- Fix Grass and Bytelixir collectors to return real earnings

## [0.2.44] - 2026-03-28

### Other

- Use remember_web + XSRF cookies for persistent auth

## [0.2.43] - 2026-03-28

### Features

- Add startup collection trigger and Grass 429 retry logic

## [0.2.42] - 2026-03-28

### Fixes

- Fix real earnings for Grass/Bytelixir, fix collector grid layout

## [0.2.41] - 2026-03-28

### Features

- Show credentials with eye toggle, dashboard links for deployed services

## [0.2.40] - 2026-03-28

### Fixes

- Fix collector grid: prevent row height sync when details expand

## [0.2.39] - 2026-03-28

### Features

- Show actual defaults for all env vars, add Default badge

## [0.2.38] - 2026-03-28

### Features

- Add show/hide toggle for secret env vars (Fleet API Key, etc)

## [0.2.37] - 2026-03-28

### Fixes

- Remove fake DATABASE_PATH env var, show defaults for all env vars

## [0.2.36] - 2026-03-28

### Fixes

- Remove General settings, add HOSTNAME_PREFIX + COLLECT_INTERVAL env vars

## [0.2.35] - 2026-03-28

### Fixes

- Fix ruff formatting in env-info endpoint

## [0.2.34] - 2026-03-28

### Other

- Redesign settings: dynamic env vars, all 13 collectors, fix saveSettings bug

## [0.2.33] - 2026-03-28

### Fixes

- Fix worker action/logs API paths: /api/containers → /api/services

## [0.2.32] - 2026-03-28

### Other

- UI overhaul: worker-aware deploy, per-worker management, catalog fixes

## [0.2.31] - 2026-03-28

### Fixes

- Pin bcrypt<4.1 to fix passlib initialization crash

## [0.2.30] - 2026-03-28

### Fixes

- Fix bcrypt 72-byte password limit on Python 3.14

## [0.2.29] - 2026-03-28

### Fixes

- Fix wizard deployed badges, node count, signup buttons, and Mysterium port forwarding

## [0.2.27] - 2026-03-28

### Features

- Add port forwarding requirement to Anyone Protocol guide

### Other

- Enable zkSync Era payouts, fix wallet description

## [0.2.26] - 2026-03-28

### Fixes

- Fix deploy flow: build full spec from YAML, resolve ${VAR} in volumes
- Remove manual Docker deployment sections from guides

## [0.2.25] - 2026-03-28

### Features

- Add dashboard table sorting, update service guides and configs

### Fixes

- Clean up guides and README: remove auto-generation, streamline docs

### Other

- Stop auto-generating README tables, keep README manually maintained

## [0.2.24] - 2026-03-28

### Other

- Rewrite README for UI+Worker architecture, add guide links to tables

## [0.2.23] - 2026-03-28

### Other

- Service audit: update statuses, fix Anyone Protocol, add graveyard
- Clarify README: CashPilot tracks both Docker and non-Docker services

## [0.2.22] - 2026-03-28

### Features

- Add dashboard screenshot, bind MystNodes UI to all interfaces

## [0.2.21] - 2026-03-28

### Fixes

- Update platform support for all 22 services

## [0.2.20] - 2026-03-28

### Other

- Green border on deployed services, remove earnings badge, add Docker platform

## [0.2.19] - 2026-03-28

### Other

- External services: show -- for health, add disconnected label

## [0.2.18] - 2026-03-28

### Fixes

- Update ProxyBase/EarnApp info, make dashboard rows clickable

## [0.2.17] - 2026-03-27

### Fixes

- Fix Bytelixir collector to handle URL-encoded session cookies
- Clean up AGENTS.md: remove deployment examples and private topology
- Update AGENTS.md: service statuses, new referral codes, URnetwork API, setup guides

## [0.2.16] - 2026-03-27

### Features

- Add URnetwork referral code, mark Peer2Profit and PacketShare as dead

## [0.2.15] - 2026-03-27

### Features

- Add 12 new services, update statuses and referral links

## [0.2.14] - 2026-03-27

### Dependencies

- Update bcrypt requirement from <4.1,>=4.0 to >=4.0,<5.1 (#3)

## [0.2.13] - 2026-03-27

### Packaging

- Bump python from 3.12-alpine to 3.14-alpine (#2)

## [0.2.12] - 2026-03-27

### Fixes

- Remove bonus referral fields from all services, update statuses and links

## [0.2.11] - 2026-03-27

### Other

- Show all services, fix platforms, verify URLs

## [0.2.10] - 2026-03-27

### Features

- Add constants.py to worker Dockerfile

## [0.2.9] - 2026-03-27

### Other

- Skip catalog services without Docker image instead of loading them

## [0.2.8] - 2026-03-27

### Fixes

- Fix worker reporting duplicate containers when m4b uses same images

## [0.2.7] - 2026-03-27

### Features

- Enable grouped security updates

### Fixes

- Fix topbar earnings on all pages and theme label duplication

## [0.2.6] - 2026-03-27

### Other

- Navbar Option C: avatar dropdown, move GitHub/sponsor to sidebar

## [0.2.5] - 2026-03-27

### Fixes

- Fix fleet page: remove local instance card, clean container badges

## [0.2.4] - 2026-03-27

### Other

- Redesign navbar: cleaner layout, currency selector, mobile responsive

## [0.2.3] - 2026-03-27

### Other

- Reduce dashboard auto-refresh to once per hour

## [0.2.2] - 2026-03-27

### Fixes

- Fix expanded service rows collapsing on auto-refresh
- Fix CI: release workflow calls build directly via workflow_call

## [0.2.1] - 2026-03-27

### Other

- Move container label constants to shared constants module

## [0.2.0] - 2026-03-27

### Other

- Split UI from Docker: UI never touches Docker, all ops via workers

## [0.1.2] - 2026-03-27

### Features

- Implement CASHPILOT_MODE=ui for Docker-free UI container

## [0.1.1] - 2026-03-27

### Other

- Auto-release patch versions on push to main

### Packaging

- Bump python from 3.12-alpine to 3.14-alpine (#1)

## [0.1.0] - 2026-03-27

### Features

- Add multi-currency system with exchange rate conversion
- Add collector alert notifications in navbar
- Add Grass and Bytelixir earnings collectors
- Add Ebesucher referral link
- Add Bytelixir referral link
- Show manual-only services with platform notice in setup wizard
- Show spinner instead of error when loading services
- Add SECURITY.md, sponsor button, fix cold-start dashboard timeout
- Add 400-day data retention and update deployment docs
- Add federation architecture spec and update collector status in AGENTS.md
- Add CI check to agent checklist in AGENTS.md
- Add privileged mode, command template substitution to orchestrator
- Add per-service earnings breakdown and manual claim flow
- Add collector credential forms to Settings page
- Add Storj storagenode earnings collector
- Add cashout button to deployed service cards
- Add IPRoyal Pawns earnings collector
- Add cashout section to schema and all 39 service YAMLs
- Add earnings dashboard API endpoints and fix route mismatches
- Add earnings collectors for EarnApp, MystNodes, and Traffmonetizer
- Add 12 new service YAMLs from competitor analysis
- Add mobile phone earning to roadmap, remove completed theme item
- Add dark/light theme toggle and GitHub link to navbar
- Add multi-node federation docs and fleet env vars to README
- Add CashPilot app icon (synthwave sun from banner)
- Add security FAQ: Docker isolation, hardening, and honest risk assessment
- Add FUNDING.yml
- Add one-click cashout button to roadmap
- Add federated multi-node fleet management (v1.2)
- Add CI/CD: linting, CodeQL, releases, dependabot, ruff formatting
- Add 10 starfield banner iterations, remove shooting stars
- Add 10 synthwave banner iterations for selection
- Add 8 banner candidates and federated master/child architecture
- Add container discovery labels and fallback lookup
- Add dual operating mode, compose export, and slim Dockerfile
- Add autopilot compass logo, ROADMAP, remove earnings estimates, update competitors
- Add authentication system with user roles and onboarding
- Add workflow_dispatch trigger to CI
- Add project banner SVG and replace README header
- Add referral codes for 13 services and update Repocket

### Fixes

- Fix ruff formatting in main.py
- Fix action buttons: visible, consistent size, instance badge in status
- Fix Grass collector: use /retrieveUser endpoint for totalPoints
- Fix Grass token hint: accessToken in localStorage, not console
- Fix Bytelixir collector: use session cookie (hCaptcha blocks login)
- Update Grass URLs from getgrass.io to grass.io
- Fix Bytelixir and Grass platform info from research
- Fix ruff formatting in orchestrator.py
- Remove dead services, fix platforms, detect external containers
- Remove redundant url_template and code fields from referral config
- Remove how_to_get_code from service definitions
- Fix setup wizard: filter non-deployable services, improve selection UX
- Fix category cards not responding to clicks in setup wizard
- Fix inconsistent cashout button width between enabled/disabled states
- Fix action button tooltips and consistent cashout button width
- Remove private server details from AGENTS.md
- Fix ruff formatting
- Fix duplicate earnings and lint error
- Fix ProxyRack collector: add required headers for API call
- Fix collector config: optional args, correct Supabase key, JWT token support
- Fix and add earnings collectors for all 10 services
- Fix Mysterium collector: add auth support, use correct API endpoint
- Fix host network mode incompatibility with port bindings
- Update roadmap: mark breakdown, claim, and health scoring as done
- Update roadmap: mark dashboard API and cashout YAMLs as done
- Update roadmap: mark EarnApp, MystNodes, Traffmonetizer collectors as done
- Fix Docker socket permissions and apply banner color palette
- Update roadmap: mark implemented federation features, fix service count
- Clean up README: remove referral config section, add legal disclaimer, add Type column
- Remove dead services, fix referral info
- Fix registration 500: pin bcrypt<4.1 for passlib compat
- Fix Alpine Docker build: GID 999 already in use
- Update fleet management spec with WebSocket agent architecture
- Fix license to GPL-3.0, fix Starlette 1.0 TemplateResponse API, add competitors
- Fix Gradient referral URL param and mark SpeedShare as broken

### Other

- Expandable instance rows, per-node earnings, notification bell always visible
- Copy status cache before appending worker containers (was mutating shared cache, growing instance count on every API call)
- Rename Total Earnings to Total Balance, fix first-day delta
- Always show instance count badge (1x, 2x, etc) for Docker services
- Aggregate services by slug, show instance count and external services
- Mark PacketShare and WizardGain as broken, remove from README
- Auto-refresh dashboard 10s after first load for fresh stats
- Cache container stats for instant dashboard loading
- Replace WebSocket federation with UI + Worker architecture
- Revamp README tables: richer columns, referral links in service names
- Redesign dashboard: unified services table with referral links
- Redesign onboarding UX: setup mode selection, preferences persistence
- Synthwave UI overhaul: navy-purple palette, rose/cyan accents, frosted glass
- Replace compass icon with synthwave sun across web UI
- Center banner vertically, embed referrals in service links
- Overhaul README service table with device limits and IP compatibility
- Finalize synthwave starfield banner, remove all candidates
- Optimize Docker image: Alpine base, drop tini, venv pattern
- Rewrite AGENTS.md with comprehensive service status and agent guide
- Initial release: CashPilot passive income platform
- Initial commit

<!-- Generated by git-cliff. Do not edit by hand: `git cliff -o CHANGELOG.md`. -->
