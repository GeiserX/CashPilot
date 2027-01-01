# Backing Up Node Identities

!!! info "Looking for the UI's own data?"

    This page is about the identities your SERVICES generate. CashPilotClub's own
    database and its credential-encryption key are a separate job; see
    [Backup and Restore](backup-restore.md). Losing `.fernet_key` makes every
    stored credential permanently undecryptable, so that page matters more.

Some services keep state on your machine that **exists nowhere else**: a node
identity, a relay key, a wallet generated inside the container on first run.
Lose the disk and you lose the held payout balance and the node's accumulated
reputation with it. Redeploying gives you a *new* node, starting from zero.

Most people never back these up, because nothing tells them the files exist.

CashPilotClub knows which mounts matter: the catalog marks them `critical_volumes`,
the same list the delete guard refuses on, so it can export exactly those.

## The one thing to understand first

!!! danger "Lose the passphrase and the backup is gone"

    There is **no recovery**. Not by CashPilotClub, not by resetting anything, not
    by asking anyone. This is deliberate: a backup CashPilotClub could recover is a
    backup that anyone who compromises CashPilotClub can also recover.

    Write the passphrase down somewhere that is not the machine being backed up.

## How it works

**Encryption happens on the worker**, on the machine that holds the data. The
bundle payload is ciphertext whenever the UI holds it: an export comes back
encrypted, and a restore passes the uploaded file to the worker as it is. The
bundle header is readable JSON, authenticated but not encrypted: anyone with the
file can read its service slug, worker name, targets and payload SHA-256
digest. It never holds key material. Apart from the
passphrase below, plaintext key material never crosses the fleet network and
never sits in the dashboard's memory. A passphrase is the one secret that crosses: it goes once from the UI to
the worker, in the export or restore request that uses it, and CashPilotClub never
stores or logs it.

**You choose the target**, and CashPilotClub cannot decrypt either kind:

- **A recipient public key** (preferred). An X25519 public key. CashPilotClub never
  sees the private half, so it *cannot* open the bundle even in principle. Use
  your own, or have CashPilotClub generate a pair and keep the private key yourself.
- **A passphrase**, which is used to derive a key and then discarded with the
  request. Minimum 12 characters, because the realistic attack on a stolen
  bundle is offline guessing, and length is the only defence. You type it
  twice, because a typo makes a file nobody can open.

Use a recipient key when the UI and the worker run on different machines. A
passphrase travels from the UI to the worker inside the request, over the
worker link; a public key is no secret, so nothing sensitive crosses that link.

**The container is paused while its state is read.** A keystore or SQLite file
copied mid-write produces a backup that opens perfectly and restores a broken
node, a failure that only shows up when you finally need it. Pause rather than
stop, so a node does not lose uptime score for a backup.

**The bundle is returned in the response and nowhere else.** There is no upload,
no cloud sync, no webhook: not disabled, *absent*. Once such a path exists in
the code, anyone who compromises the UI can switch it on.

**There is no scheduled backup**, for the same reason: a timer needs a stored
secret, which is exactly the server-held key that would break the first rule.
Instead the Payouts page warns about every box without a confirmed backup.

## Take a backup from the Payouts page

The Payouts page lists every running service with state like this under
**Back these up**, one line per box. Each line has two buttons:

- **Download backup** asks for a passphrase (twice) or a recipient public key, has the
  box read and encrypt the state, and downloads a `.cpbackup` file. The
  container is paused for the second or two the read takes.
- **I have a backup** is for state you already copy with your own tools.

![The Back these up card on the Payouts page: one line per box, with a confirmed backup shown quietly with its date, a box with no confirmed backup asked to back one up, and the I have a backup and Download backup buttons](images/screenshots/payouts-backups.png)

Either one marks that box as backed up, with the date. Once every box is
marked, the warning folds into one quiet line.

Owner accounts only. A worker older than this feature answers "update the
worker" instead of exporting.

### When the page asks again

A confirmation lapses, and the box shows as not backed up again, when:

- **the volume changed.** Each worker reports a fingerprint of where the state
  lives: the named volume and its creation time, or the host folder of a bind
  mount. Removing the volume and making a new one, pointing the service at
  another folder, or running it on a new box all change it. Recreating the
  container over the same volume, which every image update does, does not.
- **six months have passed.** The fingerprint does not see a new identity
  generated inside the same volume or folder, so the time limit covers that.

A worker too old to report the fingerprint is judged on the time limit alone,
and the line says so. After the worker is updated, a confirmation made before
then asks once more, because there was no fingerprint to compare against.

**Undo** next to a confirmed line takes the confirmation back.

## Restore from the dashboard

**Settings > Restore from a backup** puts a node identity or wallet back on a
box from a `.cpbackup` file. It covers Mysterium, ProxyBase and Anyone, whose
identity sits on a named Docker volume. The rules:

- **It only creates.** The box must not have the service in any state, and
  its identity volume must not exist. The restore never writes over anything.
  To replace a running identity, take its backup first, then remove the service
  from that box on the dashboard and say yes when it asks to delete its data
  (the owner only, with your password). Then restore.
- **Passphrase files only.** A file sealed to a key is refused before anything
  secret is asked for: its private key never goes through the dashboard. Use
  the command line steps below for it.
- **Owner only, with your password.** The worker checks a one-use approval for
  this service, this box and this exact file. The admin API key cannot restore.
- **Files it does not know need the name typed.** CashPilotClub keeps the SHA-256
  of every file it exports (the Device ids list shows them). For any other
  file, you type the service name, because nobody can tell from the file whose
  identity or wallet is inside. A file exported before this record existed is
  one of these: the preview names the boxes that run the service now.
- **One identity, one box.** CashPilotClub links every file of one node, so two
  files of the same node count as one: exports by the volume they were read
  from, and an export of a node that came from a restore to the file it was
  restored from, however many times the node moved. The restore is refused,
  naming the box, when any of them was restored on a box that still runs the
  volume the restore made, or came from a box that still runs it on the same
  volume. A box that was wiped and runs a new volume does not count, once a
  heartbeat sent after the export or restore shows the new volume. A restore
  sent to a box that gave no answer (a timeout, a dropped connection, a gateway
  error) counts on that box, running or not, until a retry there succeeds or
  you forget the row in the Device ids list; one the worker answered it undid
  does not. For a file it does not know, the box named inside the file counts
  too. Two boxes on one identity look like one node to the provider, which may
  merge or ban them. One restore runs at a time.
- **Plain HTTP needs your yes.** The passphrase goes to the worker in the
  request. To a worker reached over `http://`, it crosses your network
  unencrypted, so the restore asks you to tick a box that accepts this. Give
  the worker an HTTPS address to avoid it.
- **Checked before it starts.** The worker creates the container without
  starting it, writes the backup into its new volume, reads the folder back
  from the container and compares every file, link, owner and permission. Only
  then does the container start (Mysterium only behind a confirmed LAN fence).
  On any failure, the containers the restore made are removed. The volumes it
  made stay: Docker deletes a volume by name only, so the worker cannot prove
  at the delete that the volume is still the one it made, and it never
  deletes one on its own. Each volume carries a random label the restore made
  it with, and the box records that label: a volume under the same name
  without it is another client's, and the box never offers to delete it. A
  volume the restore made and never wrote holds none of the backup, so the
  dashboard does not hold the identity on that box for it. The label is read
  again right before each write. If another client replaced the volume while
  the restore wrote, the backup may be in that volume, so the restore reports
  it as left, the dashboard keeps holding the identity there, and the box
  never deletes that volume: check it yourself. **Remove from this box** for
  that restore clears the box's record of the unfinished restore. The answer
  then names that volume as one another client replaced, which the box kept,
  and never shows the removal as a plain success. That Remove does not end
  the dashboard's hold on the identity on that box: as for a restore that gave
  no answer, the hold stays until a retry there succeeds, or until you forget
  the row in the Device ids list, which you can do 6 hours after the restore.
  A Mysterium the restore made and could not remove is
  held stopped, so the LAN fence guard never starts data that did not check
  out. While a restore runs, and after a restore that failed or stopped
  mid-write (a worker restart), Start, Restart, Deploy and Restore refuse the
  service. Open the service on the dashboard and press **Remove from this
  box** next to that box. A box that kept only the restore's volume has no
  container to show, so it is listed under **A restore did not finish**. The
  dashboard says its data volume there holds a partial restore, then lists
  each volume the box would delete, with the time Docker made it. You, the
  owner, confirm exactly those, with your password. The box deletes those or
  nothing: a volume made again under the same name since reads another time
  and stays. Docker gives that time only to the second, so the box takes no
  confirmation for a volume made in the last 2 seconds; try again a moment
  later. If the service now mounts a volume another client made in place of
  the restore's, the box removes nothing. As the last step before each
  delete, the box reads the volume again and compares the time Docker made
  it, and the restore's label, with what you confirmed; a volume replaced
  before that read stays. One gap stays
  open: Docker deletes a volume by name and has no delete that holds only
  while it is the same volume. If another client with access to the Docker
  socket removes the volume and makes its own under the name in the instant
  between that read and the delete, Docker deletes the new one. Keeping every
  volume to close that gap would make every delete you confirm impossible.
  A record from an older CashPilotClub names the volume without the label. When
  the box can no longer tell whether such a volume is the restore's, it keeps
  the volume and keeps the service held, and the answer names the volume.
  The hold ends only once that volume is gone, and no Remove deletes it:
  check it, copy out anything you want to keep, delete it yourself, then
  press Remove again. The delete goes to that box only, only while that partial
  restore is still there, and the audit log records it. Then restore again.
- **Nothing kept.** The file waits in a private folder under the data folder.
  It is deleted once the restore runs, or 15 minutes after it arrived if no
  restore uses it. A restore that is running at that moment keeps the file
  until it ends, and then the file is deleted. If CashPilotClub stops before then,
  it deletes the file when it starts again. The passphrase goes to the worker in that one
  request and is never stored or logged.

Storj and Sia keep their state in host folders, and Storj's is over the 64 MB
export cap: restore those with the command line steps.

## Restore a backup from the command line

### Choose where to restore MystNodes

> **Desktop 4.0 only.** On a Mac, Windows x64 or Linux x64, do not click
> **Deploy** for a local restore. A fresh install of 4.0 can start a new
> node outside Docker and leave the restored volume unused. Use a Docker
> worker or upgrade Desktop first.

Keep your Desktop 2.x `.cpbackup` file. For MystNodes, record the old node's
full `0x...` address. If the old node is still running, use the identity
check in step 3, then stop it. Choose a destination before creating a volume.

- If you use the server and have a passphrase backup, follow
  [Restore from the dashboard](#restore-from-the-dashboard) on a Docker
  worker with no MystNodes container or data volume. Skip the command line
  steps and go straight to the identity check in step 3.
- If Desktop manages a Docker worker, run the commands below on that worker.
  In step 3, open **Catalog > MystNodes** and select that worker under
  **Where**. If you cannot select it, stop.
- For a local restore, use Desktop 4.1 or later. Desktop 4.0 also works on
  Linux ARM64 and Windows ARM64. Run the commands below on that computer.
  In step 3, open **Catalog > MystNodes** and choose **This computer** if
  **Where** appears.

For either Desktop option, use Docker with LAN isolation on. Restore into an
empty `mysterium-data` volume. Leave **Advanced > Image** blank and click
**Deploy** only after checking the destination.

On a fresh install of Desktop 4.1 or later on a Mac, Windows x64 or Linux x64,
look for the question about using the restored identity in Docker. Confirm
only after the old node has stopped. If Desktop offers to start a new node,
choose **Cancel**. Start Docker and check the engine and volume before trying
again. If an old container blocks the restore, stop it and remove the
container only. **Keep its data volume.** Even a stopped container can
start again when Docker restarts.

The commands in steps 1 and 2 use Bash. On Windows, run them in Bash in
Windows Subsystem for Linux (WSL). PowerShell cannot use `<` to feed the
archive to Docker. Check that Docker in WSL uses the same engine as Desktop
before you create the volume.

For any local Desktop restore, open **Settings > Runtime > Show runtime** and
look for **Docker context**. Use that name with `docker --context NAME` in
place of `docker` below. If Podman or `DOCKER_HOST` leaves the context blank,
use `docker --host HOST` with Desktop's socket or address. Stop if you cannot
confirm the engine.

Desktop 4.0 cannot create or import these files in the app.
Back up native services and [Desktop's own data folder](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#cashpilotclub-desktop-moves-into-this-release)
separately.

### Open the file and restore the service

You need the `.cpbackup` file and its passphrase or private key.

**1. Open the file** on a machine you trust. The tool asks for the passphrase or
private key at the prompt; it never takes it on the command line. On 4.0+,
`cashpilot backup decrypt` is the native command; the `python -m app.state_backup`
form works on both 3.x and 4.0+. The native command always makes the output
folder (`0700`) and the `.tar` files (`0600`) private. The Python tool of 3.x
follows the umask of its own process, so the commands below set `umask 077`
there. For the container, a umask in your own shell has no effect. Pass
`--user "$(id -u):$(id -g)"` so the output belongs to your host user:

```bash
docker run --rm -it --network none --user "$(id -u):$(id -g)" \
  -v "$PWD:/work" --entrypoint sh drumsergio/cashpilot:<version> \
  -c 'umask 077 && exec python -m app.state_backup "$@"' sh \
  decrypt /work/<file>.cpbackup --out /work/restored
```

Or with Python and the `cryptography` package, from a copy of `app/state_backup.py`:

```bash
(umask 077 && python3 state_backup.py decrypt <file>.cpbackup --out restored)
```

It checks the file's integrity, refuses an altered one, and writes one tar
archive per folder, printing where each goes. It never overwrites a file: give
it an empty `--out` folder. Step 2 extracts as root, so it also refuses the
whole file if any entry could land outside its folder (an absolute path, `..`,
a link pointing out, a device or pipe), names a path twice, is a sparse file,
carries an extended attribute such as a file capability, has a control
character in a name or link target, or has an invalid time. The error says
which rule fired. It writes each entry again from its name, type, permission
bits, owner ids, time and contents only, and drops setuid, setgid and sticky
bits. A file that unpacks to more than 256 MB or holds more than 20,000 entries
is refused too. An export runs the same checks before it hands you the file,
so a backup that this command would refuse is never exported. A good run prints:

```
mysterium from box-a, checksum verified.
  restored/mysterium-node.tar  ->  restores /var/lib/mysterium-node
```

**2. Put it back into an empty volume, before the service starts.** A service
that started without its state has already made a new identity, and mixing the
two is worse than either. If a Docker container already runs with a new
identity, remove it in CashPilot Club first. Keep its volumes and move the
contents of the volume you plan to restore aside before you extract the backup.

For the Mysterium example, run these commands on the chosen Docker host.

```bash
docker volume create mysterium-data
docker run --rm -i --network none -v mysterium-data:/var/lib/mysterium-node \
  alpine:3.22 tar -x -C /var/lib < restored/mysterium-node.tar
```

The volume name and the path are the ones in the service's catalog entry
(`docker.volumes`); for a bind mount, mount the host folder instead of the
volume. The archive keeps each file's owner and mode.

**3. Deploy the service** in CashPilot Club on the Docker engine where you
restored the data. If you use Desktop for MystNodes, check the
[destination](#choose-where-to-restore-mystnodes) first.

**Check the MystNodes identity** as soon as the node starts. Run this on the
Docker host.

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities
```

If you already started MystNodes outside Docker, open
`http://127.0.0.1:4050/identities` on that computer instead.

Compare the full `0x...` address in `id` with the old node's address.
**Stop the node immediately if the address differs or you cannot confirm it.**

- On the server dashboard, open **MystNodes** and click **Stop** next to
  the copy on the worker where you restored the backup.
- In Desktop, open **Fleet** and click **Stop** under the worker's name.
- For a local node in Desktop, open **Dashboard > Services** and click **Stop**
  next to **MystNodes**.

Keep the backup and volume. Do not claim the new node or let it earn.

To make a key pair for recipient mode, run the same tool with `keygen`. Keep
the private key offline; give CashPilotClub only the public one.

## Is my backup actually any good?

"I have a backup file" and "I have a backup that works" are different claims,
and people discover the difference on the worst possible day.

The worker's verify endpoint (`POST /api/containers/<slug>/backup/verify`)
decrypts the bundle **in memory on the worker** and compares its digest against
the state currently on disk. Nothing is written, and no plaintext is produced.
It answers three ways:

| Answer | Meaning |
|---|---|
| matches | This bundle restores exactly what is running now. |
| does not match | It opens fine but is **out of date**: the node has moved on. |
| cannot open | Wrong passphrase or key, or the file has been altered. |

## The Device ids list

Some services do not keep their identity in a volume. They take it from the
deploy: a device UUID (EarnApp, ProxyRack, Spide, SpeedShare) or a device name.
CashPilotClub keeps these values in **Settings > Device ids**, so you can find the
device at the provider later or give a new box the same id. Only a signed-in
owner sees this section. An API key cannot read it.

- **The list.** Each row shows the service, the field, the box, the copy and
  the state: in use, removed, or entered by you. It also shows when CashPilotClub
  first and last saw the id. A row stays after you remove or redeploy the
  service. Only **Forget** deletes it. The list also holds the Mysterium node
  identity that the node reports, and the SHA-256 of each `.cpbackup` file
  CashPilotClub made or restored.
- **Show and Copy.** A value stays hidden until you press Show or Copy. Each
  press writes a row to the audit log before the value leaves the server. If
  that row cannot be written, you get an error and no value.
- **Change an id.** A row that is in use and that a deploy set has a
  **Change** button. Use it to give a running service a new device UUID or
  device name on one box, without removing it. Type the new id, or press
  **Use one this service had before** to pick an earlier one. CashPilotClub checks
  the id as the deploy form does: the shape the service needs, such as
  `sdk-node-` and 32 hex characters for EarnApp, and one word with no spaces.
  If another box runs that id, CashPilotClub asks first. Docker sets a container's
  settings when it creates it, so CashPilotClub makes that one container again with
  the new id and keeps every other setting. Nothing else on the box changes.
  The old id stays in the list as removed. The provider sees a new device, so
  link it to your account if needed. For EarnApp, sign in and open the device-link
  address from the new container's log. Docker keeps that log from the container's
  start, so `docker logs cashpilot-earnapp 2>&1 | grep -i link` finds it even after
  the log view in CashPilotClub has scrolled past it. Extra copies and proxied copies on that box use
  ids made from the box's id. The running ones change with it. A stopped
  proxied copy keeps its old id until you add it to its proxy again. A proxied
  copy whose new id already runs on another box keeps its old id too, and
  CashPilotClub says so. A service
  the catalog marks broken, dead or dropped has no **Change** button, because
  CashPilotClub no longer deploys it. Each change writes an `identity_change` row
  to the audit log, without the id.
- **Add an id.** Use this for an id that CashPilotClub did not deploy with, for
  example one from before you used CashPilotClub. Pick the service, the box, the
  copy and the field, and paste the id. The id must be one word of up to 256
  letters, digits or `_ . : @ + = / -`. The row says "Entered by you", and its
  creation goes to the audit log. CashPilotClub does not treat this id as running
  on the box. So it never makes a deploy ask about an id that another box
  uses. When you deploy that service again, **Use one this service had before**
  offers it for that field. Type the field as the list shows it (`Node UUID`)
  or as its setting (`EARNAPP_UUID`), in any letter case: CashPilotClub keeps it
  under the setting. A field name the service does not have is kept as you
  typed it, but no deploy offers it.
- **Download all.** This gives you a JSON file with every row in full: the
  service, the field, the value, the box, the copy, the state, and the first
  seen, last seen and removed times. CashPilotClub asks for your password first.
  It writes an `identity_export` row to the audit log before the file leaves
  the server. If that row cannot be written, you get an error and no file.
  The file holds ids that let whoever has them claim the device, so store it
  as you store your passwords.

The list is also in `cashpilot.db`, so a backup of the database and
`.fernet_key` keeps it too. See [Backup and Restore](backup-restore.md).

## What is not covered

- **State over 64 MB is refused.** Identities, keystores and wallets are
  kilobytes. Storj and Sia hostd mark their whole storage folder as
  irreplaceable, which is far too big for one download. Back those up at the
  disk level with your own tools and use **I have a backup**.
- Services with no `critical_volumes` entry are refused rather than backed up.
  If a service's state is re-downloadable, a backup teaches a false habit; if it
  is genuinely irreplaceable and missing from the catalog, that is a catalog bug
  worth reporting.
- Credentials in CashPilotClub's own database are a different thing, protected by a
  different key. This feature is only about state inside service containers.
