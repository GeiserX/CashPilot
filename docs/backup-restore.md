# Backing up and restoring CashPilotClub { #backing-up-and-restoring-cashpilot }

Two files decide whether a restore works. If you read nothing else on this page,
read this box.

!!! danger "`.fernet_key` is not recoverable"

    Every credential you have entered (provider passwords, API keys, session
    cookies) is encrypted in the database with the key in
    `/data/.fernet_key`. **The database alone is not enough.** Restore
    `cashpilot.db` without that key and every stored credential is permanently
    undecryptable. There is no recovery, no reset, no support path: the
    plaintext does not exist anywhere else.

    Back up **both**, always, together.

This page covers the CashPilotClub UI's own data. Backing up the *node identities*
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
is the credential key. Restoring the wrong one gets you a working login and
unreadable credentials.

There are two other volumes:

- `cashpilot_fleet_owned` (`/fleet/.fleet_key`): the shared enrollment key. Shared by
  the UI and its co-located worker. If you lose it, set `CASHPILOT_API_KEY`
  explicitly or let it regenerate and re-enroll the workers.
- `cashpilot_worker_data_owned`: the worker's `/data`. It holds more than a key,
  so back up the whole folder, as [The worker's `/data`](#the-workers-data) shows.

### The worker's `/data` { #the-workers-data }

Every worker, on this host or another one, keeps these files in its own `/data`
(`CASHPILOT_DATA_DIR`):

| Path | What it is | Lose it and… |
|---|---|---|
| `.worker_id` | The worker's identity, written at its first start | the UI refuses its heartbeats; after about ten it drops its key and enrolls as a new box, and you remove the old row on **Fleet**. Restoring the file avoids both |
| `.worker_key` | The worker's own key, issued at enrolment | the UI refuses its heartbeats while its row on **Fleet** exists. Restore the file, or remove the row so it enrolls again on its next heartbeat; an enrollment token works once, so make a new one with **Add a box** |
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

Stop the worker while you copy, so the account database is not written halfway
through. Only its heartbeat pauses; the earners keep running. Each run writes a
new folder, named to the second:

```bash
DATA=/data
BACKUP="cashpilot-worker-backup-$(date +%Y%m%d-%H%M%S)"
docker stop cashpilot-worker &&
( umask 077 && docker cp "cashpilot-worker:$DATA" "$BACKUP" ) ;
docker start cashpilot-worker
```

To restore, stop the worker and copy the backup into it. Then replace
everything in its data folder with that copy, so no file made after the backup
stays behind, and start it. The swap runs only when the copy arrived with its
`.worker_id`, and the files go back to the folder's owner.

```bash
DATA=/data
BACKUP=cashpilot-worker-backup-YYYYMMDD-HHMMSS
docker stop cashpilot-worker &&
docker cp "$BACKUP/." "cashpilot-worker:$DATA/.restore-incoming" &&
docker run --rm --user 0 --entrypoint sh --volumes-from cashpilot-worker \
  -e DATA="$DATA" "$(docker inspect -f '{{.Config.Image}}' cashpilot-worker)" -c '
    cd "$DATA" && [ -f .restore-incoming/.worker_id ] &&
    find . -mindepth 1 -maxdepth 1 ! -name .restore-incoming -exec rm -rf {} + &&
    cp -R .restore-incoming/. . && rm -rf .restore-incoming &&
    chown -R "$(stat -c %u:%g .)" .' &&
docker start cashpilot-worker
```

    The worker's `/data` is a **separate volume from the UI's, deliberately**.
    The worker drives Docker, which is close to root on the host: through the
    socket proxy with the shipped compose files, and with the raw socket, which
    is root, in the [app-store listings](app-stores.md); it has no business being able to read the credential store. Do not consolidate them.

---

## Backup

Stop nothing. SQLite is in WAL mode, but a plain file copy of a live database
can still catch a torn write, so use SQLite's own backup command for the
database and copy the keys alongside it.

The block below puts everything that matters into one dated directory:

- It builds the set in a `.part` directory, which replaces the last good backup
  only when every step worked. A failed run leaves that backup as it was.
- The database comes out on stdout, because `/tmp` in the container is a tmpfs
  and `docker cp` cannot read it. SQLite copies it consistently, without
  stopping the container.
- Then THE key: without it the database is half a backup.
- The session key is there only if `CASHPILOT_SECRET_KEY` is unset, so its
  absence is fine.
- The fleet key keeps the id of the UI for the boxes that check it. It is
  absent only if the fleet port was off from the first start. The container
  answers yes or no. Any other answer means `docker exec` failed: that, or a
  key that is there but cannot be copied, stops the backup, and the old one
  stays.
- `umask 077` makes the directory and every file private to you from the
  start. The parentheses keep that umask out of your shell.

The blocks on this page hold no comments for your own shell, so you can paste
them into zsh, the macOS shell: it runs a pasted comment line as a command
named `#`. The only comments sit inside the scripts that run in the container.

```bash
OUT="cashpilot-backup-$(date +%Y%m%d)"
( umask 077 &&
rm -rf "$OUT.part" && mkdir -p "$OUT.part" &&
docker exec cashpilot-ui python -c \
  'import sqlite3,sys; s=sqlite3.connect("/data/cashpilot.db"); d=sqlite3.connect(":memory:"); s.backup(d); sys.stdout.buffer.write(d.serialize())' \
  > "$OUT.part/cashpilot.db" &&
docker cp cashpilot-ui:/data/.fernet_key "$OUT.part/.fernet_key" &&
{ docker cp cashpilot-ui:/data/.secret_key "$OUT.part/.secret_key" 2>/dev/null \
  || echo "no .secret_key (CASHPILOT_SECRET_KEY is set in the environment), fine"; } &&
{ FLEET_KEY="$(docker exec cashpilot-ui sh -c \
    'if [ -e /data/.identity_key ]; then echo yes; else echo no; fi')" &&
  case "$FLEET_KEY" in
    yes) docker cp cashpilot-ui:/data/.identity_key "$OUT.part/.identity_key" ;;
    no) echo "no .identity_key (the fleet port was always off), fine" ;;
    *) echo "could not check the container for .identity_key; the last backup is kept" >&2; false ;;
  esac; } &&
rm -rf "$OUT" && mv "$OUT.part" "$OUT" ) &&
chmod 700 "$OUT" && chmod 600 "$OUT"/cashpilot.db "$OUT"/.*key &&
ls -la "$OUT"
```

!!! note "If the key lives outside the data folder"

    With `CASHPILOT_ENCRYPTION_KEY_FILE` or `CASHPILOT_ENCRYPTION_KEY` and no
    copy left in `/data` ([guide](encryption-key.md)), `/data/.fernet_key` does
    not exist, and the `docker cp ... .fernet_key` line above fails. Delete
    that line and back up the key from where it lives: the secret file, or your
    secret manager. Settings can also show the key once to the owner. Keep the
    key apart from the database backup: that separation is the point of the
    move.

!!! warning "The backup is now as sensitive as the server"

    `.fernet_key` plus `cashpilot.db` is every provider credential you own, in a
    directory. Treat that pair the way you would treat the passwords themselves:
    encrypted storage, restricted permissions, and not in a git repository.

### Verify it, or it is not a backup

An untested backup is a hope. Check that the two files are non-empty and that
the database opens. The first line checks the key, the one file that cannot be
made again. The integrity check should print `ok`:

```bash
test -s "$OUT/.fernet_key" && echo "key present"
sqlite3 "$OUT/cashpilot.db" "PRAGMA integrity_check;"
sqlite3 "$OUT/cashpilot.db" "SELECT count(*) FROM earnings;"
```

---

## Restore

Onto a fresh install. It does not matter if the fresh UI has already started
and made its own keys: the restore replaces them.

Compose names the volume after your project (for example
`cashpilot_cashpilot_data`), not plain `cashpilot_data`. So the restore never
names the volume. It writes through the UI container's own `/data` mount, with
the CashPilotClub image you already have.

If the backup may have leaked, or you rotated the session key after you took it,
do not let its session key come back: anyone who holds that copy can sign a
login cookie. Uncomment the `rm` line in the block below. It runs after the copy
and before the UI starts. It also removes a key that the old volume still held,
and the UI then writes a new key when it starts. If you set
`CASHPILOT_SECRET_KEY` in the environment, there is no key file to remove: that
value is the leaked key, so give it a new value before the UI starts. A restored
database also brings back the accounts and passwords it held, so repeat the
account check and the password resets from the [FAQ](faq.md#forgot-password)
afterwards.

Set `OUT` to the backup directory first, for example
`OUT=cashpilot-backup-20261111`. The `OUT` from the Backup steps exists only in
the shell that ran them. A relative or an absolute path both work.

On a new machine, the block first creates the containers with
`docker compose create`, because the restore needs the UI container to exist.
Skip that line if CashPilotClub is already installed. The block then puts the files
back together, into the volume the UI really mounts. The parentheses keep
`set -e` and the `trap` out of your shell.

The restore checks that `cashpilot.db` and `.fernet_key` are both in the backup
before it stops the UI or changes anything. It copies the files into a
temporary folder in the volume, and puts them in place only when every copy
worked. If any step fails, the UI does not start.

Only one restore runs at a time: two at once would mix their files. A restore
takes a `/data/.restore.lock` folder in the volume before it stops the UI, and
lets it go after the UI starts again, or as soon as a step fails. A second
restore started meanwhile stops with "Another restore is running" before it
changes anything. If the lock cannot be taken for another reason, for example
a volume it cannot write to, the restore stops there too and prints the error.
The copy runs in a container named `cashpilot-restore-copy`. If only its
`docker run` is stopped, for example with Ctrl-C or a closed terminal, that
container can keep copying. So the restore removes it before it lets the lock
go, and a second restore never runs beside it. If the container cannot be
removed and is still there, the restore keeps the lock, says so and fails.
A restore that was killed (for example with `kill -9`) can leave that folder,
and its copy container, behind. If no other restore runs, remove both, then
restore again (`docker rm` says "No such container" when there is none left):

```bash
docker rm -f cashpilot-restore-copy
docker run --rm --volumes-from cashpilot-ui --user 0 --entrypoint rmdir \
  "$(docker inspect -f '{{.Config.Image}}' cashpilot-ui)" /data/.restore.lock
```

If the key lives outside the data folder, the backup holds no `.fernet_key`.
In the block below, delete `&& test -s "$BACKUP/.fernet_key"` from the first
check, and the `cp` and `mv` lines for `.fernet_key`. Then start the UI with
the same `CASHPILOT_ENCRYPTION_KEY_FILE` or `CASHPILOT_ENCRYPTION_KEY` as
before. The key never enters `/data`.

```bash
docker compose create
(
  set -e
  BACKUP="$(cd "${OUT:?set OUT to the backup directory}" && pwd)"
  test -s "$BACKUP/cashpilot.db" && test -s "$BACKUP/.fernet_key" ||
    { echo "cashpilot.db or .fernet_key is missing from the backup; nothing changed" >&2; exit 1; }
  IMAGE="$(docker inspect -f '{{.Config.Image}}' cashpilot-ui)"
  docker run --rm --volumes-from cashpilot-ui --user 0 --entrypoint sh "$IMAGE" -c '
    if err="$(mkdir /data/.restore.lock 2>&1)"; then exit 0; fi
    if [ -d /data/.restore.lock ]; then
      echo "Another restore is running: /data/.restore.lock exists. If no other restore runs, remove the copy container (docker rm -f cashpilot-restore-copy) and that folder, then restore again." >&2
    else
      echo "Could not take the restore lock /data/.restore.lock: $err" >&2
    fi
    exit 1'
  trap 'if docker rm -f cashpilot-restore-copy >/dev/null 2>&1 || { left="$(docker ps -aq --filter "name=^cashpilot-restore-copy$")" && [ -z "$left" ]; }; then
    docker run --rm --volumes-from cashpilot-ui --user 0 --entrypoint sh "$IMAGE" -c "rmdir /data/.restore.lock"
  else
    echo "Could not remove the copy container cashpilot-restore-copy, so /data/.restore.lock stays. Remove the container (docker rm -f cashpilot-restore-copy), then that folder, then restore again." >&2
    exit 1
  fi' EXIT
  docker compose stop cashpilot-ui
  docker run --rm --name cashpilot-restore-copy --volumes-from cashpilot-ui -v "$BACKUP":/backup:ro \
    --user 0 --entrypoint sh "$IMAGE" -c '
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
  cp /backup/.fernet_key  "$stage/.fernet_key"
  # Optional: absent whenever CASHPILOT_SECRET_KEY is set.
  if [ -f /backup/.secret_key ]; then cp /backup/.secret_key "$stage/.secret_key"; fi
  # Optional: absent in a backup from before the fleet port, or with it off.
  if [ -f /backup/.identity_key ]; then cp /backup/.identity_key "$stage/.identity_key"; fi
  # A database log left by the install you replace would be replayed over the backup.
  rm -f /data/cashpilot.db-wal /data/cashpilot.db-shm
  mv "$stage/cashpilot.db" /data/cashpilot.db
  mv "$stage/.fernet_key" /data/.fernet_key
  # The folder holds only what this run copied.
  if [ -f "$stage/.secret_key" ]; then mv "$stage/.secret_key" /data/.secret_key; fi
  # The fleet certificate is made again at start, signed by the restored key.
  if [ -f "$stage/.identity_key" ]; then mv "$stage/.identity_key" /data/.identity_key; fi
  # Only if the backup may have leaked, or the session key was rotated after it:
  # rm -f /data/.secret_key
  chmod 600 /data/.*_key
  # The app runs as the owner of /data: uid 1000, or the user you set with --user.
  # A new bind mount is still owned by root, so use uid 1000 there.
  owner="$(stat -c %u:%g /data)"
  case "$owner" in 0:*) owner=1000:0 ;; esac
  chown "$owner" /data/cashpilot.db /data/.*_key'
  docker compose up -d
)
docker logs -f cashpilot-ui
```

If the UI already runs with the old key, replace the key and restart:

```bash
docker exec cashpilot-ui python -m app.users rotate-session-key && docker restart cashpilot-ui
```

### What the logs should say

Two lines tell you the restore worked.

The schema line reports the version and any migration that ran. Expect a
migration if the backup came from an older release, and none if it did not.
`<N>` is the schema version of the release you run, and it grows with releases:

```
Schema at version <N>; no migration needed this boot.
Schema now at version <N> (was 0). Migrations applied this boot: earnings.source
```

If the key did not come across, the UI does not start. Its log says which
key it tried and that it decrypts none of the stored credentials:

```
RuntimeError: The credential-encryption key in use comes from a new key,
because no key was found (/data/.fernet_key is missing), and it decrypts none
of the 1 stored credentials checked. This database was encrypted with another
key.
```

That message means exactly what it says: the database was restored and the key
was not. Put the original `.fernet_key` back. **The credentials cannot be
recovered any other way.** The key CashPilotClub made on that start is deleted
again, so the next start with the right key works.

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
than failing silently, hours later. If you really want a throwaway instance, set
`CASHPILOT_ALLOW_EPHEMERAL_KEY=true` and it starts with a key that dies with the
process.

**A failed decrypt is logged as an ERROR, not a warning.** This is unattended
software. The downstream symptom is a provider authentication failure that
points nowhere near the real cause, so it is logged loudly, at the point where
the cause is still visible.

---

## Upgrades

The images pin `major.minor` in the shipped compose files, so `docker compose
pull` picks up patch fixes and never crosses a minor boundary without an edit.

Before a minor or major upgrade: **take the backup above.** Migrations are
forward-only (there is no down migration), so the way back is a restore. The
schema line at startup tells you whether anything actually changed.
