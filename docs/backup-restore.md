# Backing up and restoring CashPilotClub { #backing-up-and-restoring-cashpilot }

You need the database and its encryption key.

!!! danger "`.fernet_key` is not recoverable"

    Every credential you have entered (provider passwords, API keys, session
    cookies) is encrypted in the database with a key stored by default in
    `/data/.fernet_key`. **The database alone is not enough.** Restore
    `cashpilot.db` without that key and every stored credential is permanently
    undecryptable. There is no recovery, no reset, no support path: the
    plaintext does not exist anywhere else.

    Back up **both**. If you keep the key outside the data folder, keep its
    backup separate too.

This page covers the UI, the worker and the settings on the host. Backing up the *node identities*
your services generate (the Mysterium keystore and friends) is a separate job
and lives in [Backing Up Node Identities](backup.md).

---

## What is in `/data`

The UI's `/data` volume (`cashpilot_data` in the shipped compose files):

| Path | What it is | Lose it and… |
|---|---|---|
| `cashpilot.db` | SQLite: earnings history, deployments, workers, users, settings | you lose your history |
| `.fernet_key` | Encrypts every stored credential, at rest | **every credential is permanently unreadable** |
| `.secret_key` | Signs login sessions | everyone is logged out once; nothing else |
| `.identity_key` | The UI's own fleet key: its id is what boxes and phones will check on the [fleet port](fleet.md#the-fleet-port) once they support it | the UI gets a new id, and every box or phone that checks it must be given the new one |
| `.tls_key`, `.tls_chain.pem` | The fleet port's certificate, signed by `.identity_key` | nothing: the UI makes them again at start |

A UI restored with its `.identity_key` keeps its id, so no box has to be paired
again. `.identity_key` is not there when the fleet port has been off
(`CASHPILOT_FLEET_PORT=off`) since the first start, and that is fine. Setting
`off` later leaves an existing key in place, and the backup keeps copying it.

`.secret_key` **may not exist**, and that is normal. It is only written when
`CASHPILOT_SECRET_KEY` is unset; set the variable and the file is never
created. Verified on a live install: `/data` held `.fernet_key` and no
`.secret_key`.

`.secret_key` and `.fernet_key` are **different keys with different jobs**, and
they are easy to confuse because both are set by an environment variable with a
similar name. `CASHPILOT_SECRET_KEY` signs sessions. `CASHPILOT_ENCRYPTION_KEY`
can supply the credential key. By default the UI refuses to start if it finds
encrypted credentials and the key opens none of them. One readable value is
enough to start, so a successful login cannot tell you whether all are readable.

There are two other volumes:

- `cashpilot_fleet_owned` (`/fleet/.fleet_key`): the shared enrollment key. Shared by
  the UI and its co-located worker. If you lose it, set `CASHPILOT_API_KEY`
  explicitly or let it regenerate and re-enroll the workers.
- `cashpilot_worker_data_owned`: the worker's `/data`. It holds more than a key,
  so back up the whole folder, as [The worker's `/data`](#the-workers-data) shows.

### Host settings and the shared enrollment key

On each host, save your Compose file, any overrides and the hidden `.env`
beside it. Neither `/data` backup holds these settings. Run this in the folder
that holds the Compose file. If that file has another name, such as
`docker-compose.worker.yml` or `compose.yaml`, put the name in the first line:

```bash
COMPOSE=docker-compose.yml
( umask 077
[ -f "$COMPOSE" ] || { echo "$COMPOSE is not in this folder. Go to the folder that holds it, or set COMPOSE to the name of your file." >&2; exit 1; }
dir="$HOME/cashpilot-settings-$(date +%Y%m%d-%H%M%S)"
mkdir "$dir" || exit 1
for file in "$COMPOSE" docker-compose.fleet.yml docker-compose.worker.yml docker-compose.override.yml .env; do
  [ ! -f "$file" ] || { cp "$file" "$dir/" && chmod 600 "$dir/${file##*/}"; } || exit 1
done
echo "Saved in $dir" && ls -la "$dir" )
```

The copy goes into a new folder in your home folder, with the date and time in
its name. A second copy does not touch the first one. `.env` can hold your keys,
so only you can open the folder, and every file in it has mode 600. Keep an
encrypted copy on another machine. If you have more Compose files with other
names, or keep secrets in separate files, copy those into the same folder yourself.

For example, if you use `CASHPILOT_UI_PORT=8088`, losing `.env` puts the
dashboard back on port 8080. Restore the files together **before** running
Compose. Check `CASHPILOT_BIND_ADDR` and any host paths against the new
machine. With the default loopback address, open `http://localhost:8088`
after the restore.

With the standard compose file, the UI and local worker also share
`/fleet/.fleet_key`. This enrollment key is separate from the UI's
`.identity_key` and each worker's `.worker_key`.

- If you set `CASHPILOT_API_KEY`, save that value securely and restore it
  for both containers before starting them. It takes precedence over the
  file, which may be absent. Skip the copy below.
- Otherwise, start outside the install folder on the UI host. The block
  creates a private folder for the key. Choose a new folder name in both
  places if you already have a copy. Keep it with your protected host
  settings. If the copy fails, stop and check the key source.

```bash
( umask 077 &&
  mkdir -m 700 cashpilot-host-backup && cd cashpilot-host-backup &&
  docker cp cashpilot-ui:/fleet/.fleet_key .fleet_key.saved &&
  chmod 600 .fleet_key.saved && test -s .fleet_key.saved )
```

On a new host, put the saved value in `CASHPILOT_API_KEY` in the private
`.env` beside `docker-compose.yml` before creating the containers. Keep it
there on subsequent updates. Both services will use it instead of generating
a new shared key. Restore each worker's own data as well.

### The worker's `/data` { #the-workers-data }

Every worker, on this host or another one, keeps these files in its own `/data`
(`CASHPILOT_DATA_DIR`):

| Path | What it is | Lose it and… |
|---|---|---|
| `.worker_id` | The worker's identity, written at its first start | the UI refuses its heartbeats; after about ten it drops its key and enrolls as a new box, and you remove the old row on **Fleet**. Restoring the file avoids both |
| `.worker_key` | The worker's own key, issued at enrollment | the UI refuses its heartbeats while its row on **Fleet** exists. Restore the file, or remove the row so it enrolls again on its next heartbeat; an enrollment token works once, so make a new one with **Add a box** |
| `.node-accounts.db` | SQLite: a random account id per service copy on this worker | every copy gets a new account id, so earnings no longer match the earlier readings of that copy |
| `.isolation_on` | Records that the LAN fence is on | stopped earners on the default bridge can be taken for an upgraded install |
| `.fence_gated_stopped`, `.fence_gated_failed`, `.fence_gated_identity/` | Fence-gated earners you stopped, earners a failed deploy left, and node identities a redeploy is checking | the worker can start an earner you stopped, or one a failed deploy left |
| `.restore_unfinished` | A service restore that has not finished | the worker no longer holds that service while the restore is unfinished |
| `.routed` | The proxy each routed service went through last | the worker loses which proxy each service used |
| `.proxied_*` | Holds, trips and deploy records of [proxied copies](proxies.md) | the worker can start a copy you or the cap stopped, or lose track of a failed redeploy |

Most of these files appear only when the feature that writes them is in use.
Copy the whole folder rather than picking files. The worker container is
`cashpilot-worker` in the shipped compose files. If you set
`CASHPILOT_DATA_DIR`, put that path in `DATA` below.

**Do not run this backup during a restore.** It restarts the worker.

Stop the worker while you copy, so the account database is not written halfway
through. Only its heartbeat pauses; the earners keep running. Each run writes a
new folder, named to the second:

```bash
DATA=/data
BACKUP="cashpilot-worker-backup-$(date +%Y%m%d-%H%M%S)"
(
  umask 077
  trap '' INT HUP TERM
  copied=no
  if { docker stop cashpilot-worker || { for i in 1 2 3 4 5; do docker stop cashpilot-worker && break; done; false; }; } &&
     mkdir "$BACKUP.part" &&
     docker cp "cashpilot-worker:$DATA/." "$BACKUP.part/" &&
     test -s "$BACKUP.part/.worker_id" && test -s "$BACKUP.part/.worker_key"; then
    copied=yes
  fi
  for i in 1 2 3 4 5; do docker start cashpilot-worker && break; done || { echo "cashpilot-worker may be stopped; docker start cashpilot-worker failed, start it manually" >&2; exit 1; }
  if [ "$copied" != yes ] || [ -e "$BACKUP" ] || ! mv -f "$BACKUP.part" "$BACKUP"; then
    echo "Worker backup incomplete. Check the copy and enrollment." >&2
    exit 1
  fi
  echo "Worker identity and key present in $BACKUP"
)
```

Look for **Worker identity and key present**. The block tries to restart
the worker even after a failed copy. Seeing `cashpilot-worker` printed by
`docker start` only confirms the restart.

A folder ending in `.part` is an unfinished backup. **Do not restore it.**
Keep your last good copy. If either file is missing or empty, check that
the worker has enrolled and that `DATA` is correct, then repeat the backup.
This checks file presence only. It cannot tell whether the UI still accepts
the key.

To restore, stop the worker and copy the backup into it. Then replace
everything in its data folder with that copy, so no file made after the backup
stays behind, and start it. The swap runs only when the copy arrived with its
`.worker_id`, and the files go back to the folder's owner. **Run only one
restore at a time**: never run this worker-only recipe while a [full restore](#restore)
is running (confirm `/data/.restore.lock` does not exist in `cashpilot-ui`'s
volume first). While the folder holds `.restore-previous`, the old data that a
failed [full restore](#restore) set aside, the recipe stops before it stops the
worker or copies anything.

```bash
DATA=/data
BACKUP=cashpilot-worker-backup-YYYYMMDD-HHMMSS
IMAGE="$(docker inspect -f '{{.Config.Image}}' cashpilot-worker)" &&
docker run --rm --user 0 --entrypoint sh --volumes-from cashpilot-worker \
  -e DATA="$DATA" "$IMAGE" -c '
    old="$DATA/.restore-previous"
    if [ -e "$old" ]; then
      echo "$old holds the worker data an interrupted restore set aside. Check it, remove it, then restore again; nothing changed" >&2
      exit 1
    fi
    rm -rf "$DATA/.restore-incoming"' &&
docker stop cashpilot-worker &&
docker cp "$BACKUP/." "cashpilot-worker:$DATA/.restore-incoming" &&
docker run --rm --user 0 --entrypoint sh --volumes-from cashpilot-worker \
  -e DATA="$DATA" "$IMAGE" -c '
    cd "$DATA" && [ -f .restore-incoming/.worker_id ] &&
    find . -mindepth 1 -maxdepth 1 ! -name .restore-incoming ! -name .restore-previous -exec rm -rf {} + &&
    cp -R .restore-incoming/. . && rm -rf .restore-incoming &&
    chown -R "$(stat -c %u:%g .)" .' &&
docker start cashpilot-worker
```

This recipe is for a worker on an install that already runs. On a fresh
install, the [full restore](#restore) puts the local worker's data back
before anything starts.

The worker's `/data` is a **separate volume from the UI's, deliberately**.
The worker drives Docker, which is close to root on the host: through the
socket proxy with the shipped compose files, and with the raw socket, which
is root, in the [app-store listings](app-stores.md); it has no business being able to read the credential store. Do not consolidate them.

---

## Backup

A plain file copy of a live SQLite database can catch a torn write. The block
below stops `cashpilot-ui` briefly so SQLite flushes its journal, copies the
database and keys into a staging folder, starts `cashpilot-ui` again (even if a
copy fails), and gives the folder its final name only when every copy succeeds.
It works on both 3.x and 4.0+ images without requiring Python in the container.

The backup and the full restore both take the same lock on the UI volume.
If `/data/.restore.lock` already exists, the backup stops before it can
stop or start the UI. Wait for the other backup or restore to finish.
If neither is running, [check for a leftover lock](#clear-a-leftover-lock).

The block below puts everything that matters into one new directory, with the
date and time in its name:

- It never replaces or deletes an earlier backup. If a directory with the same
  name exists, the block says so and stops before it touches `cashpilot-ui`. It
  checks again after it has the lock, in case another backup just finished.
- It builds the set in a `.part` directory, which gets its final name only when
  every copy worked. A `.part` directory that stays behind comes from a failed
  run. It is not a backup, but it can hold keys, so delete it.
- `trap '' INT HUP TERM` keeps Ctrl-C or a closed terminal from leaving
  `cashpilot-ui` stopped mid-copy; the subshell restarts `cashpilot-ui` before
  returning. If you press Ctrl-C during the stop, press it once: the block waits
  until the container has stopped, which can take 10 seconds, and starts it
  again. No new backup is made then, so run the block again.
- `cashpilot.db` is copied from the stopped container, alongside
  `cashpilot.db-wal` if an uncheckpointed WAL file is present. That file can
  hold your newest changes. Restore such a backup only with the steps on this
  page: the restore steps of 3.7.4 and earlier leave the file out.
- Then THE key (`.fernet_key`): without it the database is half a backup.
- `.secret_key` is absent when `CASHPILOT_SECRET_KEY` (or
  `CASHPILOT_SECRET_KEY_FILE`) is set in the environment, and `.identity_key`
  is absent if the fleet port was off from the first start. For those optional
  files and `cashpilot.db-wal`, only Docker's missing-file message for that
  exact path is accepted; any other error (such as a lost Docker connection,
  permission error, or full disk) stops the backup.
- `umask 077` makes the directory and every file private to you from the
  start. The parentheses keep that umask and signal trap out of your shell.

The blocks on this page hold no comments for your own shell, so you can paste
them into zsh, the macOS shell: it runs a pasted comment line as a command
named `#`. The only comments sit inside the scripts that run in the container.

!!! note "If the key lives outside the data folder"

    Check the [key source](encryption-key.md) before copying.
    `CASHPILOT_ENCRYPTION_KEY_FILE` wins over `/data/.fernet_key`, which wins
    over `CASHPILOT_ENCRYPTION_KEY`. If the active key comes from the secret
    file or environment, save it separately in your secret manager and omit
    the entire `docker cp cashpilot-ui:/data/.fernet_key` line below.
    **Settings > Credential encryption key** can show the key once to the owner.

```bash
OUT="cashpilot-backup-$(date +%Y%m%d-%H%M%S)"
( umask 077 &&
new_out() {
  [ ! -e "$OUT" ] && [ ! -e "$OUT.part" ] && return 0
  echo "$OUT or $OUT.part already exists. Nothing was changed. Set OUT to another name." >&2
  return 1
} &&
new_out &&
cp_opt() {
  err=$(docker cp "$1" "$2" 2>&1) && return 0
  case "$err" in
    *"Could not find the file /data/${1##*/} in container"*)
      echo "$3"; return 0 ;;
  esac
  printf '%s\n' "$err" >&2
  return 1
} &&
trap '' INT HUP TERM &&
image=$(docker inspect -f '{{.Image}}' cashpilot-ui) &&
lock_id=$(od -An -N16 -tx1 /dev/urandom | tr -d '[:space:]') &&
[ "${#lock_id}" -eq 32 ] &&
ui_lock() {
  docker run --rm --sig-proxy=false --network none --volumes-from cashpilot-ui --user 0 \
    -e LOCK_ID="$lock_id" --entrypoint sh "$image" -c "$1"
} &&
lock_help() {
  echo "If no backup or restore is running, follow \"Clear a leftover lock\" on the backup and restore page." >&2
} &&
unlock() {
  for i in 1 2 3 4 5; do
    state=$(ui_lock 'if [ -d "/data/.restore.lock/$LOCK_ID" ]; then
      rmdir "/data/.restore.lock/$LOCK_ID" && rmdir /data/.restore.lock
    elif [ -d /data/.restore.lock ]; then
      set -- /data/.restore.lock/*
      [ -d "$1" ] || echo unmarked
    fi') || continue
    [ "$state" = unmarked ] && break
    return 0
  done
  lock_help
  return 1
} &&
trap 'unlock || exit 1' EXIT &&
{ ui_lock 'mkdir /data/.restore.lock && mkdir "/data/.restore.lock/$LOCK_ID"' || { lock_help; exit 1; }; } &&
new_out && mkdir "$OUT.part" &&
{ { docker stop cashpilot-ui >/dev/null || { for i in 1 2 3 4 5; do docker stop cashpilot-ui >/dev/null && break; done; false; }; } &&
  ( docker cp cashpilot-ui:/data/cashpilot.db "$OUT.part/cashpilot.db" &&
    cp_opt cashpilot-ui:/data/cashpilot.db-wal "$OUT.part/cashpilot.db-wal" \
      "no cashpilot.db-wal (WAL was checkpointed on stop), fine" &&
    docker cp cashpilot-ui:/data/.fernet_key "$OUT.part/.fernet_key" &&
    cp_opt cashpilot-ui:/data/.secret_key "$OUT.part/.secret_key" \
      "no .secret_key (CASHPILOT_SECRET_KEY is set in the environment), fine" &&
    cp_opt cashpilot-ui:/data/.identity_key "$OUT.part/.identity_key" \
      "no .identity_key (the fleet port was always off), fine" );
  rc=$?
  start_rc=0
  for i in 1 2 3 4 5; do docker start cashpilot-ui >/dev/null && break; done || { echo "cashpilot-ui may be stopped; docker start cashpilot-ui failed, start it manually" >&2; start_rc=1; }
  [ "$rc" -eq 0 ]; } &&
mv "$OUT.part" "$OUT" &&
find "$OUT" -type f -exec chmod 600 {} + &&
ls -la "$OUT" &&
[ "$start_rc" -eq 0 ] )
```

!!! warning "The backup is now as sensitive as the server"

    `.fernet_key` plus `cashpilot.db` is every provider credential you own, in a
    directory. Treat that pair the way you would treat the passwords themselves:
    encrypted storage, restricted permissions, and not in a git repository.

### Verify it, or it is not a backup

Use the same shell as the backup. For an external key, replace the first
line with `KEY=/absolute/path/to/saved-secret`. Use a private file containing
the saved key alone, outside the backup folder. If you wrote
`CASHPILOT_ENCRYPTION_KEY` to a temporary file, delete that file after
the check, even if it fails. Keep the original in your secret store.

The check runs in the **3.7.5 UI image**, because 4.x images have no Python and
no command that checks a backup folder. Docker downloads that image once. To
remove it after the check, run `docker image rm drumsergio/cashpilot:3.7.5`,
unless your server still runs 3.7.5. The check
reads backups made by 3.x and by 4.x, and it does not touch your installed
version. The check mounts both files read-only and uses Python and SQLite on a
temporary copy.

```bash
KEY="$OUT/.fernet_key"
( unset CDPATH
[ -n "$OUT" ] || { echo "OUT is empty. Set it to the backup folder first, for example OUT=cashpilot-backup-20261111-031500" >&2; exit 1; }
for file in "$KEY" "$OUT/cashpilot.db"; do
  [ -s "$file" ] || { echo "Missing or empty file: $file" >&2; exit 1; }
done
docker run --rm --network none --entrypoint python \
  -v "$(cd "$OUT" && pwd):/saved:ro" \
  -v "$(cd "$(dirname "$KEY")" && pwd)/$(basename "$KEY"):/key:ro" \
  -e CASHPILOT_ENCRYPTION_KEY_FILE=/key \
  drumsergio/cashpilot:3.7.5 -c '
import shutil, sqlite3
from pathlib import Path
from app import database as db
db.verify_encryption_key_persisted()
copy = Path("/tmp/check.db")
shutil.copyfile("/saved/cashpilot.db", copy)
if Path("/saved/cashpilot.db-wal").is_file():
    shutil.copyfile("/saved/cashpilot.db-wal", Path("/tmp/check.db-wal"))
with sqlite3.connect(copy) as conn:
    if conn.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
        raise SystemExit("Database integrity check failed")
    print("SQLite ok. Earnings rows:", conn.execute("SELECT count(*) FROM earnings").fetchone()[0])
count = 0
for value in db._stored_ciphertexts(copy):
    db._fernet.decrypt(value.removeprefix("enc:").encode())
    count += 1
if not count:
    raise SystemExit("No encrypted values. Key match unproven.")
print("Encrypted values verified:", count)' )
```

Look for **Encrypted values verified** and a positive count. The check tries
every encrypted value the UI checks at startup without printing any secrets.
`InvalidToken` means at least one failed. Check the key source and backup
date before restoring. `database disk image is malformed` means the database
file is damaged. Use another backup. With no encrypted values, you can check the
database and key format but cannot prove the pair matches.

---

## Restore

On a fresh install, restore the [host settings and shared enrollment
key](#host-settings-and-the-shared-enrollment-key) first. The block below
restores the UI's data and, with `WORKER_OUT`, the local worker's data. If the
fresh UI has already started and made its own keys, the restore replaces the
fresh install's keys. After an interrupted restore, run the restore block again
before you start the UI. If it then names a `.restore-previous` folder, follow
the steps for that folder first. They are further down, just before the block.

Compose names the volume after your project (for example
`cashpilot_cashpilot_data`), not plain `cashpilot_data`. So the restore never
names the volume. It writes through the UI container's own `/data` mount, with
the CashPilotClub image you already have.

If the backup may have leaked, or you rotated the session key after you took it,
do not let its session key come back: anyone who holds that copy can sign a
login cookie. Uncomment `# rm -f /data/.secret_key` below. It runs after the copy
and before the UI starts. It also removes a key that the old volume still held,
and the UI then writes a new key when it starts. If you set
`CASHPILOT_SECRET_KEY` in the environment, there is no key file to remove: that
value is the leaked key, so give it a new value before the UI starts. A restored
database also brings back the accounts and passwords it held, so repeat the
account check and the password resets from the [FAQ](faq.md#forgot-password)
afterwards.

Set `OUT` to the backup directory first, for example
`OUT=cashpilot-backup-20261111-031500`. The `OUT` from the Backup steps exists only in
the shell that ran them. A relative or an absolute path both work.

Set `WORKER_OUT` too. On a fresh install, set it to the local worker's backup
from [the worker's `/data`](#the-workers-data), for example
`WORKER_OUT=cashpilot-worker-backup-20261111-031500`. The block then works in
this order:

1. It creates the containers.
2. It stops the worker and the UI, and restores the worker's data, then the
   UI's.
3. It checks that the worker's `.worker_id` and `.worker_key` came back.
4. It starts the stack, once.

A worker that starts with an empty `/data` enrolls as a new box, and **Fleet**
then shows the same box twice. Set `WORKER_OUT=none` only when no local worker
needs its data back: you restore the UI alone on an install whose worker keeps
its own data, or the host runs no worker.

The block restores the worker's data into the folder the worker reads: its
`CASHPILOT_DATA_DIR`, or `/data` when that is not set. It reads the setting
from the worker container. That folder must be on one of the worker's
volumes. Anywhere else, the files would land in the copy container and be
gone when it ends, so the block stops before it changes anything and says
so. It also stops if a part of that path is a link, which could lead out
of the volume. Mount a volume at that folder or at a folder above it, and
set `CASHPILOT_DATA_DIR` to a path with no links in it. Then restore again.

On a new machine, the block first creates the containers with
`docker compose create`, because the restore needs the UI container to exist.
Skip that line if CashPilotClub is already installed. The block then puts the files
back together, into the volume the UI really mounts. The parentheses keep
`set -e` and the `trap` out of your shell.

The restore checks that `cashpilot.db` and `.fernet_key` are both in the backup,
and that the worker backup holds `.worker_id` and `.worker_key`, before it stops
the UI or changes anything. It copies the files into a
temporary folder in the volume, and puts them in place only when every copy
worked. If any step fails, nothing starts.

The worker's data is never deleted before the backup is in place. The block
moves the data the worker had into `.restore-previous` in the worker's folder,
moves the copied backup in, and checks `.worker_id` and `.worker_key`. Only
then does it delete `.restore-previous`. If a move or the check fails, it puts
the old data back, and the worker stays stopped with the data it had. If even
that fails, or the restore is killed while it moves files, the old data stays
in `.restore-previous`, and the block says so when it can. A later restore
stops before it changes any data while that folder exists.

Put the old data back only if the UI copy did not finish. If it did finish, the
dashboard already has the backup, and the old worker data is from a different
time. If you are not sure and you still have the backup files, delete
`.restore-previous` and run the full restore again. Then both come from the same
backup. Without those files, keep the folder: it can be the only copy of the
worker's data.

To put the old data back, run this while no restore runs. With your own
`CASHPILOT_DATA_DIR`, use that folder in the first line:

```bash
DATA=/data
docker run --rm --volumes-from cashpilot-worker --user 0 -e DATA="$DATA" --entrypoint sh \
  "$(docker inspect -f '{{.Config.Image}}' cashpilot-worker)" -c '
    [ -d "$DATA/.restore-previous" ] || { echo "No .restore-previous folder, nothing to put back." >&2; exit 1; }
    [ ! -L "$DATA/.restore-previous" ] && cd "$DATA/.restore-previous" || exit 1
    if [ -d .restore-incoming ]; then
      find .. -mindepth 1 -maxdepth 1 ! -name .restore-incoming ! -name .restore-previous -exec rm -rf {} + &&
        rmdir .restore-incoming || exit 1
    fi
    for f in * .[!.]* ..?*; do
      if [ ! -e "$f" ] && [ ! -L "$f" ]; then continue; fi
      rm -rf "../$f" && mv "./$f" ../ || exit 1
    done
    cd .. && rmdir .restore-previous && echo "The old worker data is back"'
```

The command removes files from the backup only after the restore has set
all the old data aside. If the command stops halfway, run it again. If you
used an older restore script, files found only in the backup may remain
until the next restore. If that script had already finished the UI copy,
`.restore-previous` can hold only part of the old data: delete it and do
not put it back. To keep the backup instead, delete `.restore-previous`
and restore again.

If the UI copy fails, both services stay stopped and you can still put back
the old worker data. Once both copies succeed, the restore renames
`.restore-previous` to `.restore-incoming` before deleting it. If deletion
stops halfway, there is nothing to put back. Both restore recipes clear
that staging folder before copying a new backup. Look for **Worker identity
and key restored** after both copies succeed.

Some versions of Docker Compose do not end after one Ctrl-C (seen with 5.1.3).
If the prompt does not come back, press Ctrl-C once more. If the block was
already at its last step, run `docker compose up -d` to finish it.

If this host still has an unmigrated legacy worker volume (from before the
worker volume migration completed), finish or remove that legacy volume before
running a full restore so the Compose startup migrator does not copy legacy
files over the restored worker backup.

Only one restore runs at a time: two at once would mix their files. A restore
takes a `/data/.restore.lock` folder in the volume before it stops the UI, and
lets it go after the UI starts again, or as soon as a step fails. A second
restore stops before changing anything if a backup or restore holds the lock.
If it cannot take the lock for another reason, such as a read-only volume,
it stops and prints the error.
Each copy, the worker's and then the UI's, runs in a container named
`cashpilot-restore-copy`, one after the other. If only its
`docker run` is stopped, for example with Ctrl-C or a closed terminal, that
container can keep copying. So the restore removes it before it lets the lock
go, and a second restore never runs beside it. If the container cannot be
removed and is still there, the restore keeps the lock, says so and fails.
A restore also removes a copy container that an earlier one left, before it
stops anything. If it cannot, it stops there and changes nothing.

### Clear a leftover lock

Each run marks its lock with a unique folder and checks that name before
removing the lock. If Docker loses its connection, cleanup tries up to
five times. An empty lock has no name to check, so cleanup leaves it alone.

First check that **no backup or restore is running**. Then run these
commands. Docker may say there is no copy container left.

```bash
{ docker rm -f cashpilot-restore-copy || { left="$(docker ps -aq --filter "name=^cashpilot-restore-copy$")" && [ -z "$left" ]; }; } &&
docker run --rm --volumes-from cashpilot-ui --user 0 --entrypoint sh \
  "$(docker inspect -f '{{.Image}}' cashpilot-ui)" -c '
    for d in /data/.restore.lock/*; do [ ! -d "$d" ] || rmdir "$d" || exit 1; done
    rmdir /data/.restore.lock'
```

### Restore the saved files

If the key lives outside the data folder, the backup holds no `.fernet_key`.
In the block below, delete `&& test -s "$BACKUP/.fernet_key"` from the first
check, and the `cp` and `mv` lines for `.fernet_key`. Then start the UI with
the same `CASHPILOT_ENCRYPTION_KEY_FILE` or `CASHPILOT_ENCRYPTION_KEY` as
before. Only for `CASHPILOT_ENCRYPTION_KEY`, uncomment
`# rm -f /data/.fernet_key` below. A key file left by the fresh install
would take precedence over the environment variable.

```bash
docker compose create
(
  set -e
  BACKUP="$(cd "${OUT:?set OUT to the backup directory}" && pwd)"
  test -s "$BACKUP/cashpilot.db" && test -s "$BACKUP/.fernet_key" ||
    { echo "cashpilot.db or .fernet_key is missing from the backup; nothing changed" >&2; exit 1; }
  WORKER_BACKUP="${WORKER_OUT:?set WORKER_OUT to the local worker backup, or to none}"
  if [ "$WORKER_BACKUP" != none ]; then
    WORKER_BACKUP="$(cd "$WORKER_BACKUP" && pwd)"
    test -s "$WORKER_BACKUP/.worker_id" && test -s "$WORKER_BACKUP/.worker_key" ||
      { echo ".worker_id or .worker_key is missing from the worker backup; nothing changed" >&2; exit 1; }
    WORKER_ENV="$(docker inspect -f '{{range .Config.Env}}{{println .}}{{end}}' cashpilot-worker)"
    WORKER_DATA="$(printf '%s\n' "$WORKER_ENV" | sed -n 's/^CASHPILOT_DATA_DIR=/=/p' | tail -n 1)"
    WORKER_DATA="${WORKER_DATA:-=/data}"
    WORKER_DATA="${WORKER_DATA#=}"
    WORKER_MOUNTS="$(docker inspect -f '{{range .Mounts}}{{println .Destination}}{{end}}' cashpilot-worker)"
    ON_VOLUME="$(printf '%s\n' "$WORKER_MOUNTS" | while IFS= read -r m; do
      if [ -n "$m" ]; then case "$WORKER_DATA/" in ("$m"/*) echo yes ;; esac; fi; done)"
    case "/$WORKER_DATA/" in *"/../"*) ON_VOLUME= ;; esac
    test -n "$ON_VOLUME" ||
      { echo "The worker reads CASHPILOT_DATA_DIR=$WORKER_DATA, which is not a folder on one of its volumes; nothing changed" >&2; exit 1; }
    WORKER_IMAGE="$(docker inspect -f '{{.Config.Image}}' cashpilot-worker)"
  fi
  image="$(docker inspect -f '{{.Image}}' cashpilot-ui)"
  lock_id=$(od -An -N16 -tx1 /dev/urandom | tr -d '[:space:]')
  [ "${#lock_id}" -eq 32 ]
  ui_lock() {
    docker run --rm --sig-proxy=false --network none --volumes-from cashpilot-ui --user 0 \
      -e LOCK_ID="$lock_id" --entrypoint sh "$image" -c "$1"
  }
  lock_help() {
    echo "If no backup or restore is running, follow \"Clear a leftover lock\" on the backup and restore page." >&2
  }
  unlock() {
    for i in 1 2 3 4 5; do
      state=$(ui_lock 'if [ -d "/data/.restore.lock/$LOCK_ID" ]; then
        rmdir "/data/.restore.lock/$LOCK_ID" && rmdir /data/.restore.lock
      elif [ -d /data/.restore.lock ]; then
        set -- /data/.restore.lock/*
        [ -d "$1" ] || echo unmarked
      fi') || continue
      [ "$state" = unmarked ] && break
      return 0
    done
    lock_help
    return 1
  }
  trap '' INT HUP TERM
  trap 'unlock || exit 1' EXIT
  ui_lock '
    if err="$(mkdir /data/.restore.lock 2>&1)"; then
      mkdir "/data/.restore.lock/$LOCK_ID"
    elif [ -d /data/.restore.lock ]; then
      echo "Another restore is running or a backup holds /data/.restore.lock." >&2
      exit 1
    else
      echo "Could not take the restore lock /data/.restore.lock: $err" >&2
      exit 1
    fi' || { lock_help; exit 1; }
  docker rm -f cashpilot-restore-copy >/dev/null 2>&1 || { left="$(docker ps -aq --filter "name=^cashpilot-restore-copy$")" && [ -z "$left" ]; } ||
    { echo "Could not remove cashpilot-restore-copy, the copy container an earlier restore left; nothing changed" >&2; exit 1; }
  trap 'trap "" INT HUP TERM
  if docker rm -f cashpilot-restore-copy >/dev/null 2>&1 || { left="$(docker ps -aq --filter "name=^cashpilot-restore-copy$")" && [ -z "$left" ]; }; then
    unlock || exit 1
  else
    echo "Could not remove the copy container cashpilot-restore-copy, so /data/.restore.lock stays." >&2
    lock_help
    exit 1
  fi' EXIT
  trap 'exit 1' INT HUP TERM
  if [ "$WORKER_BACKUP" != none ]; then docker stop cashpilot-worker; fi
  docker stop cashpilot-ui
  if [ "$WORKER_BACKUP" != none ]; then
    docker run --rm --name cashpilot-restore-copy --volumes-from cashpilot-worker -v "$WORKER_BACKUP":/saved:ro \
      -e DATA="$WORKER_DATA" --user 0 --entrypoint sh "$WORKER_IMAGE" -c '
    set -e
    in="$DATA/.restore-incoming"
    old="$DATA/.restore-previous"
    fail() { echo "$1" >&2; exit 1; }
    # A link would lead the copy out of the volume, into this container.
    p=
    rest="${DATA#/}"
    while [ -n "$rest" ]; do
      p="$p/${rest%%/*}"
      case "$rest" in */*) rest="${rest#*/}" ;; *) rest= ;; esac
      if [ -L "$p" ]; then fail "$p is a link, and the restore does not follow links in CASHPILOT_DATA_DIR=$DATA; nothing changed"; fi
    done
    if [ -e "$old" ]; then
      fail "$old holds the worker data an interrupted restore set aside. Check it, remove it, then restore again; nothing changed"
    fi
    cleanup() { rm -rf "$in"; }
    trap cleanup EXIT
    # Copy the backup into the volume first. A failed copy leaves the worker data as it was.
    mkdir -p "$DATA"
    rm -rf "$in"
    cp -R /saved "$in" || fail "Could not copy the worker backup; the worker data is as it was"
    if [ ! -s "$in/.worker_id" ] || [ ! -s "$in/.worker_key" ]; then
      fail ".worker_id or .worker_key did not arrive; the worker data is as it was"
    fi
    owner="$(stat -c %u:%g "$DATA")"
    case "$owner" in 0:*) owner=1000:0 ;; esac
    chown -R "$owner" "$in"
    chown "$owner" "$DATA"
    # Moves every entry of $1 but the two restore folders into $2. A move inside
    # one volume copies nothing, so it cannot run out of space.
    move_all() {
      for f in "$1"/* "$1"/.[!.]* "$1"/..?*; do
        if [ ! -e "$f" ] && [ ! -L "$f" ]; then continue; fi
        case "${f##*/}" in .restore-incoming|.restore-previous) continue ;; esac
        mv "$f" "$2/" || return 1
      done
    }
    # The data the worker had waits in $old until the backup is in place and checked.
    mkdir "$old"
    # This reserved name cannot come from the old data. Remove the marker before moving anything back.
    if ! move_all "$DATA" "$old" || ! mkdir "$old/.restore-incoming"; then
      move_all "$old" "$DATA" && rmdir "$old" || fail "Could not put all of it back: the worker data is in $old"
      fail "Could not set the worker data aside; it is as it was"
    fi
    # Keep $old in place until the UI restore below also succeeds, so a UI failure
    # still leaves the previous worker identity and key recoverable.
    if ! (move_all "$in" "$DATA" && [ -s "$DATA/.worker_id" ] && [ -s "$DATA/.worker_key" ]); then
      find "$DATA" -mindepth 1 -maxdepth 1 ! -name .restore-incoming ! -name .restore-previous -exec rm -rf {} + &&
        rmdir "$old/.restore-incoming" && move_all "$old" "$DATA" && rmdir "$old" || fail "Could not put all of it back: the worker data is in $old"
      fail "Putting the worker backup in place failed; the worker data is as it was"
    fi'
  fi
  docker run --rm --name cashpilot-restore-copy --volumes-from cashpilot-ui -v "$BACKUP":/backup:ro \
    --user 0 --entrypoint sh "$image" -c '
  set -e
  stage=
  cleanup() { if [ -n "$stage" ]; then rm -rf "$stage"; fi; }
  trap cleanup EXIT
  # Files an interrupted earlier restore left are not from this backup.
  rm -rf /data/.restore-staging.*
  rm -f /data/cashpilot.db.restore /data/.fernet_key.restore /data/.secret_key.restore /data/.identity_key.restore
  # Copy into a folder of this run first. A failed copy leaves the volume as it was.
  stage="$(mktemp -d /data/.restore-staging.XXXXXX)"
  cp /backup/cashpilot.db "$stage/cashpilot.db"
  # Optional: present when a backup was taken with an uncheckpointed WAL.
  if [ -f /backup/cashpilot.db-wal ]; then cp /backup/cashpilot.db-wal "$stage/cashpilot.db-wal"; fi
  cp /backup/.fernet_key  "$stage/.fernet_key"
  # Optional: absent whenever CASHPILOT_SECRET_KEY is set.
  if [ -f /backup/.secret_key ]; then cp /backup/.secret_key "$stage/.secret_key"; fi
  # Optional: absent in a backup from before the fleet port, or with it off.
  if [ -f /backup/.identity_key ]; then cp /backup/.identity_key "$stage/.identity_key"; fi
  # A database log left by the install you replace would be replayed over the backup.
  rm -f /data/cashpilot.db-wal /data/cashpilot.db-shm
  mv "$stage/cashpilot.db" /data/cashpilot.db
  if [ -f "$stage/cashpilot.db-wal" ]; then mv "$stage/cashpilot.db-wal" /data/cashpilot.db-wal; fi
  mv "$stage/.fernet_key" /data/.fernet_key
  # The folder holds only what this run copied.
  if [ -f "$stage/.secret_key" ]; then mv "$stage/.secret_key" /data/.secret_key; fi
  # The fleet certificate is made again at start, signed by the restored key.
  if [ -f "$stage/.identity_key" ]; then mv "$stage/.identity_key" /data/.identity_key; fi
  # Only if the backup may have leaked, or the session key was rotated after it:
  # rm -f /data/.secret_key
  # Only when restoring with CASHPILOT_ENCRYPTION_KEY:
  # rm -f /data/.fernet_key
  # The app runs as the owner of /data: uid 1000, or the user you set with --user.
  # A new bind mount is still owned by root, so use uid 1000 there.
  owner="$(stat -c %u:%g /data)"
  case "$owner" in 0:*) owner=1000:0 ;; esac
  chown "$owner" /data/cashpilot.db
  if [ -f /data/cashpilot.db-wal ]; then chown "$owner" /data/cashpilot.db-wal; fi
  for key in /data/.*_key; do
    if [ -f "$key" ]; then
      chmod 600 "$key"
      chown "$owner" "$key"
    fi
  done'
  if [ "$WORKER_BACKUP" != none ]; then
    docker run --rm --name cashpilot-restore-copy --volumes-from cashpilot-worker \
      -e DATA="$WORKER_DATA" --user 0 --entrypoint sh "$WORKER_IMAGE" -c '
      in="$DATA/.restore-incoming"
      [ ! -e "$in" ] && [ ! -L "$in" ] && mv "$DATA/.restore-previous" "$in" ||
        { echo "Could not set the old data aside for deletion. Check $DATA/.restore-previous and $in." >&2; exit 1; }
      rm -rf "$in"'
    echo "Worker identity and key restored"
  fi
  docker compose up -d
)
```

Once the restore succeeds, follow the UI logs in a separate step.

```bash
docker logs -f cashpilot-ui
```

If the UI already runs with the old key, replace the key and restart (on 4.0+,
`cashpilot users rotate-session-key` is the native form; `python -m app.users`
works on both 3.x and 4.0+):

```bash
docker exec cashpilot-ui python -m app.users rotate-session-key && docker restart cashpilot-ui
```

### What the logs should say

Look for the ready line and for a startup error. When you also restored a local
worker backup, open **Fleet** after `docker compose up -d` and confirm that the
worker reports **Online** (proving the restored UI and worker backups share the
same enrollment) before treating recovery as complete.

A good start ends with this line:

```
cashpilot-server ready on 0.0.0.0:8080
```

A backup from an older release is migrated before that line. The log does not
print the schema version or the migrations. If the UI cannot use the database, it
stops and says why. This backup came from a newer release than the one you run:

```
server startup failed: unsupported schema version <N>
```

This database file is damaged:

```
server startup failed: SQLite operation failed (DatabaseCorrupt)
```

By default the UI also stops if the key decrypts none of the stored credentials.
This is the error when the key belongs to another install:

```
server startup failed: credential-encryption key from data decrypts none of the 1 stored credential(s)
```

This is the error when the key is missing:

```
server startup failed: database already holds 1 encrypted credential(s), but no key was found in CASHPILOT_ENCRYPTION_KEY_FILE, /data/.fernet_key, or CASHPILOT_ENCRYPTION_KEY; refusing to mint a new key (set CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true to start anyway)
```

Restore the original `.fernet_key` or supply the original external key.
**The credentials cannot be recovered any other way.** CashPilotClub makes no new
key on that start, so the next start with the right key works.

### Restoring the key from a secret instead

If you keep the key outside the data folder, give it back the same way:
`CASHPILOT_ENCRYPTION_KEY_FILE` pointing at the file (a Docker secret, or a file
your secret manager writes), or `CASHPILOT_ENCRYPTION_KEY` with the value:

```yaml
environment:
  - CASHPILOT_ENCRYPTION_KEY_FILE=/run/secrets/cashpilot_encryption_key
```

The order is `CASHPILOT_ENCRYPTION_KEY_FILE`, then `/data/.fernet_key`, then
`CASHPILOT_ENCRYPTION_KEY`. A key from the variable is never written into
`/data`, so the data folder stays without its key. A running install never has
its key replaced by a stale variable, and a key that reads none of the stored
credentials stops the start. The recipes are in
[Encryption key outside the data folder](encryption-key.md).

---

## Things CashPilotClub refuses to do, and why { #things-cashpilot-refuses-to-do-and-why }

Three refusals you may run into. All three are the software declining to destroy
something.

**It will not overwrite an unreadable `.fernet_key`.** If the file exists but is
corrupt or the wrong length, startup fails rather than generating a replacement,
because generating one would destroy the only artifact that could still decrypt
your credentials. Restore the file, or move it aside and re-enter the
credentials, which is a real choice you are allowed to make.

**It will not start if the key cannot be persisted.** A read-only or
unwritable `/data` means every credential entered during that run becomes
undecryptable the moment the container restarts. Failing at startup is kinder
than failing silently, hours later. For a throwaway instance, mount an empty
writable folder or volume at `/data` and delete it afterwards.
`CASHPILOT_ALLOW_EPHEMERAL_KEY=true` is no replacement for that: without a
writable database, or before the first account exists, the server does not start
with it either.

**A failed decrypt is logged as an ERROR, not a warning.** This is unattended
software. The downstream symptom is a provider authentication failure that
points nowhere near the real cause, so it is logged loudly, at the point where
the cause is still visible.

---

## Upgrades

The images pin `major.minor` in the shipped compose files, so `docker compose
pull` picks up patch fixes and never crosses a minor boundary without an edit.

Before a minor or major upgrade: **take the backup above.** Migrations are
forward-only (there is no down migration), so the way back is a restore.

The [upgrade page](upgrading.md) says when a release changes the database. For
example, 4.0.0 does.
