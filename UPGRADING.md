# Upgrading CashPilotClub

**Read this before upgrading.** Each major release has its own section, newest
first: what changed in that version, then how to upgrade, step by step. Between
the majors, only releases that need you to *do* something are listed here. If a
version is not mentioned, `docker compose pull && docker compose up -d` is all
it needs.

[CHANGELOG.md](https://github.com/GeiserX/CashPilot/blob/main/CHANGELOG.md) carries the detailed notes recorded so far, but it is
**not** a complete release history, so do not treat it as the authoritative list
of what an upgrade requires. This file is: what breaks, who it affects, and what
to type.

**Upgrade the UI and every worker to the same version.** The Compose files
pin both images to the same tag. For a worker in a Secure VM, see the
[4.0 worker instructions](#upgrade-each-worker-and-its-socket-proxy).

**Back up `/data` first.** `cashpilot.db` holds your earnings history and
`.fernet_key` decrypts every stored credential; without that key they cannot be
recovered. [Backing up and restoring CashPilotClub](https://geiserx.github.io/CashPilot/backup-restore/) has the
commands, and [Backing up node identities](https://geiserx.github.io/CashPilot/backup/) covers the rest.

---

## From 4.0.7 to 4.1.0: Desktop stops earners when it cannot apply the LAN fence

**Affects you if** you use CashPilotClub Desktop with Docker and the LAN fence
is on. New installs have it on.

**What changes.** The fence keeps earners away from your home network. Desktop
applies its rules with a small helper image, which is a new one in this version.
When Desktop cannot apply the fence, it now stops the earners on that network,
unless it can prove that the rules are in place. It tells you which services it
stopped and why, tries again every few minutes, and starts them by itself as
soon as the fence holds. A service that you stopped yourself stays stopped.
Earners behind a proxy or a VPN have their own rules and run on.

**What to do.** Nothing. The first start after the update downloads the new
helper image, about 50 MB. Keep the computer online for it. Without the
download, Desktop stops the earners on the fence until it succeeds.

Desktop does not use the two older helper images any more. To free their space:

```bash
docker image rm drumsergio/cashpilot-worker@sha256:19a4f7df51e4f6ae5acb0a9c5156a7ee0a8c6c607312d03b4d7e5318f907719d
docker image rm python@sha256:13776e2caf0d34b5e76aedb7cec8682d4912b694e2cfda15ec7391124c1d211b
```

Docker refuses this while another container uses the image. The Secure VM has
its own copy of the first one.

---

## From 4.1 back to 4.0

**Was 4.1 your first version?** Then these steps do not work for you: there is no older
data to go back to. 4.0.7 can only start with an empty data folder.

4.1 changes the database, and 4.0.7 cannot open it: the dashboard does not start,
and its log says `unsupported schema version 24`. Your data stays as it was. To go
back, restore the copy that 4.1 made before the change.

**You lose what the dashboard saved after the upgrade to 4.1:** readings, settings
and new workers. Your earner containers keep running, and their volumes do not change.

**Earners that you deployed or changed with 4.1** keep running too, and 4.0.7 shows them.
You can stop, start and restart them and read their logs. But 4.0.7 does not have the
settings that you gave them in 4.1:

- **Deployed with 4.1:** you do not have to deploy it again. But do not press **Redeploy**.
  If the service has required settings, it refuses. If not, it makes the earner again with
  the default settings and without its proxy. To change or update it, remove it from the box
  and deploy it again with all its settings. Do not let it delete the data. If you saved a login for its earnings in 4.1,
  save it again in **Settings**.
- **Changed with 4.1:** it keeps running with the new settings. But 4.0.7 knows only the old
  ones, and **Redeploy** puts those back.
- **Removed with 4.1:** 4.0.7 says that no box runs it. Forget the deployment there.

CashPilot Club makes the copy by itself, at the first start of 4.1. On the server,
`/data/backups/pre-4.1.0/` has the database, the keys and the settings of 4.0. On each
worker, the folder of the same name has the worker's key and ID.

**Did you come straight from 3.x to 4.1?** Then the server has only `pre-4.0.0`, with
your 3.x data. Use that name in steps 4 and 5, on the server and on the workers.
4.0.7 then upgrades the data again.

**On a host that has only a worker,** the commands are the same except for the names: add
`-f docker-compose.worker.yml` after `docker compose`, and leave out `cashpilot-ui`.

1. Stop CashPilot Club everywhere. Do not change the image versions yet, because the
   restore needs the 4.1 images. On the server, run

   ```sh
   docker compose stop
   ```

   On each host that has only a worker, run
   `docker compose -f docker-compose.worker.yml stop`.
2. Stop the browsers that you made on the **Browsers** page. On each host with a worker,
   run

   ```sh
   docker ps --quiet --filter label=cashpilot.browser | xargs -r docker stop
   ```

   4.0.7 does not know these browsers. It lists each one as a service with the name
   `unknown`, cannot manage it, and does not check its network fence. So do not leave one
   running. A stopped browser stays stopped, also after a restart of the host.
3. Copy the whole `/data` folder of the server and of the worker. Do this only now, when
   everything is stopped: a running database keeps its newest changes in a second file, and
   a copy of it can be broken. On the server, run

   ```sh
   docker cp cashpilot-ui:/data cashpilot-ui-data-4.1
   docker cp cashpilot-worker:/data cashpilot-worker-data-4.1
   ```

   On a host that has only a worker, run only the second command. If a folder with one of these
   names is there from an earlier time, rename it first. Otherwise `docker cp` puts the new copy
   inside it, and the old files stay where the restore looks for them. With these copies you can
   return to this point. They hold your keys, so keep them private.
4. On the server, run

   ```sh
   docker compose run --rm --no-deps --user 1000:0 --entrypoint cashpilot cashpilot-ui restore-backup pre-4.1.0
   ```

   The answer starts with `Restored backup 'pre-4.1.0'`. If you keep the encryption key
   outside `/data`, supply the same key. Run this command and the next one only with the 4.1
   images. The 4.0 program leaves the worker's old pairing behind, and a later 4.1 may then
   need you to pair it again.
5. For each worker, run

   ```sh
   docker compose run --rm --no-deps --user 1000:0 --entrypoint cashpilot cashpilot-worker restore-backup pre-4.1.0
   ```

   On a host that has only a worker, add `-f docker-compose.worker.yml` after
   `docker compose`. This also removes the worker's pairing with the server. The command
   lists files that it kept. That is normal: they describe containers that still run.
6. Put back the Compose files you had with 4.0.7. If you did not keep them, set all
   three images (`drumsergio/cashpilot`, `drumsergio/cashpilot-socket-proxy` and
   `drumsergio/cashpilot-worker`) to `:4.0.7`.
7. Start the server with

   ```sh
   docker compose up -d
   ```

   Then start each host that has only a worker, with
   `docker compose -f docker-compose.worker.yml up -d`. If you once came from 3.x, this start
   can rename the copy `pre-4.0.0` of a worker to `pre-4.0.0-1` and make a new one.
8. Sign in and check your history. On **Fleet**, each worker must be online with version
   4.0.7.

**The workers connect again by themselves,** also those that were paired. 4.0.7 does not
know the pairing, so they use plain HTTP and the key they had before, and the two settings
`CASHPILOT_UI_KEY` and `CASHPILOT_UI_FLEET_URL` have no effect. Give them up to 4 minutes.
Only two cases need you:

- You removed `CASHPILOT_UI_URL` from a worker. Put it back: 4.0.7 needs it.
- You added the worker with 4.1. Its restore in step 5 says that the backup is empty, because
  4.0 never ran there. Add the worker again on **Fleet**.

**If the copy does not exist,** the restore changes nothing and says `backup 'pre-4.1.0'
does not exist or is incomplete`. Leave everything stopped. Use the backup that you made
yourself before the upgrade. Or stay on 4.1: if no restore was successful yet, start it again
with `docker compose up -d`. If one was, for example on the server and then not on a worker,
first put back all the copies from step 3.
If another error stops a restore, fix its cause and run the same command again. To give up
instead, [put back the copy](https://geiserx.github.io/CashPilot/backup-restore/#restore)
from step 3 before you start 4.1.

**If the disk was full at the first start of 4.1,** there is no copy, but 4.1 did not
change your data either. It does not start without the copy. The dashboard does not open,
and `docker logs cashpilot-ui` says `insufficient disk space for pre-upgrade backup`, with
the space it needs. Free some space, and 4.1 makes the copy and starts by itself. Or set
the images to `:4.0.7` and start again. You need no restore in that case.

**Your browsers stay on the disk.** Each one is a stopped container and a volume with its
logins, and for some extensions also a wallet. Nothing in 4.0.7 uses or deletes them. Keep
them if you want to upgrade to 4.1 again. If not, delete them by hand. This cannot be undone.
`docker ps --all --filter label=cashpilot.browser` lists the containers, for example
`cashpilot-browser-default`. Delete that one and its volume with

```sh
docker rm --volumes cashpilot-browser-default
docker volume rm cashpilot-browser-profile-default
```

If you deleted a browser in 4.1 but kept its logins, only the volume is left.
`docker volume ls --filter name=cashpilot-browser-profile` lists them all.

**If only one side went back,** a paired worker and the server refuse each other. Either
bring both to the same version, or end the pairing on the side that still has 4.1:

- Only the worker went back: press **Back to Legacy** on **Fleet**.
- Only the server went back: run `docker exec cashpilot-worker cashpilot unpair` on the
  worker's host.

**Upgrading to 4.1 again later** is safe. 4.1 makes a new `pre-4.1.0` copy and keeps the
older one as `pre-4.1.0-1`. Each worker starts unpaired, so pair it again.

---

## From 4.0.6 to 4.0.7: the Linux Secure VM checks itself again

**Affects you if** you run the Secure VM on a Linux computer or server with the
`cashpilot-vm` script.

**What changes.** The script stops the guest's network in more cases where it
cannot prove that the guest is kept off your home network. It also cuts the
guest before the computer sleeps.

**What to do.** The update buttons do not replace this script. Put the new one in
its place:

```bash
curl -fsSLo cashpilot-vm https://raw.githubusercontent.com/GeiserX/CashPilot/v4.0.7/scripts/cashpilot-vm \
  && echo "9e315923816066c6ebce2cc9a2457ee5da1e27b7e42164608c8173e581be0dcb  cashpilot-vm" | sha256sum -c - \
  && sudo install -m 755 cashpilot-vm /usr/local/sbin/cashpilot-vm
```

On Unraid, replace `/boot/config/cashpilot-vm/cashpilot-vm` with it too, or the
next boot brings the older one back.

There is no other step by hand. The script renews its own systemd units on its
next check.

**What you will see.** For up to a minute after you replace the script, the page
can still show the "ok" of the older one. Then the guest is offline for about
2 seconds, while the new script checks everything once. The guest does not
restart, and its data stays as it is.

If you need to return to 4.0.6, follow
[Go back to 4.0.6](https://geiserx.github.io/CashPilot/secure-vm/#go-back-to-406).
These steps were tested with a real guest that was installed for CashPilotClub
Desktop. They were not tested on a server install or on Unraid.

---

## After 4.0.4: recreate the Docker socket proxy

**Affects you if** you update CashPilotClub with the button in **Settings**,
**About and updates**, and a worker runs behind `cashpilot-socket-proxy`. That
button updates the server and the workers. It never recreates the proxy, so the
old one keeps running.

**What changes.** The proxy moves from sockguard 3.0.0 to 3.6.3. The 3.0 line
gets no security fixes any more. The new version also refuses more requests
that a compromised worker could send, for example a volume mounted over `/proc`.
Your settings stay as they are.

**What to do.** Update the server and the workers first. Then, on every host
that runs a worker, go to the folder of your Compose file and run:

```bash
docker compose pull cashpilot-socket-proxy
docker compose up -d cashpilot-socket-proxy
```

On a host that runs only a worker, the file has another name:

```bash
docker compose -f docker-compose.worker.yml pull cashpilot-socket-proxy
docker compose -f docker-compose.worker.yml up -d cashpilot-socket-proxy
```

Use the same `-p`, `-f` and `--env-file` options that you started CashPilotClub
with. If your Compose file names an exact version of the proxy image, such as
`:4.0.4`, change it to the version of your server first.

On Unraid, open the **Docker** tab, click `cashpilot-socket-proxy` and choose
**Edit**. Set the version at the end of **Repository** to the version of your
dashboard, and click **Apply**.

The worker connects to the new proxy by itself. If you update with
`docker compose pull && docker compose up -d`, the proxy is already part of it
and there is nothing else to do.

---

## 4.0.3: confirm an owner's password change and a new owner

**What changes.** Two changes now ask the signed-in owner for their own current
password: setting the password of an owner account with
`POST /api/users/{id}/password`, and making somebody an owner with
`PATCH /api/users/{id}`.

- The request takes the password in a new field, `step_up_password`. Without it,
  the answer is 403 and `detail.error` is `step_up_required`. With a wrong
  password, `detail.error` is `step_up_failed`.
- After five wrong passwords in five minutes, the answer is 429 with a
  `Retry-After` header. `POST /api/users/me/password`, the change of your own
  password, now has the same limit.
- Nothing changes for viewer and writer accounts: an owner still sets their
  password and role without a confirmation. The admin API key still cannot set an
  owner's password or make an owner.

**What to do.** Nothing if you use the dashboard. If a script signs in as an
owner and makes one of these two changes, send that owner's current password as
`step_up_password`. If you lost the owner's password,
`docker exec cashpilot-ui python -m app.users reset-password <name>` works as before and
does not ask for the old one.

---

## 3.7.6: the security update if you stay on 3.7

**Affects you if** your server runs 3.7.5 or an earlier version and you do not move
to 4.0 yet. On 4.0.0, 4.0.1 or 4.0.2, take the newest 4.0 release instead: 4.0.3 and
later have the same fix. If you come from a version before 3.7, read the parts of this
page about the versions in between first.

**Why.** Somebody who controls an enrolled worker, phone or Desktop app, or who has
your fleet key, could put content into the dashboard of a signed-in person. That
content could start actions that the person did not intend, such as deploying a
service. The advisory has the details: [GHSA-f5p8-q848-wq89](https://github.com/GeiserX/CashPilot/security/advisories/GHSA-f5p8-q848-wq89).

**What to do.** Update the server first, then every worker. Your data, settings and
`.env` stay as they are.

With Compose, on the server host:

1. Look at the `image:` lines of `drumsergio/cashpilot` and
   `drumsergio/cashpilot-worker` in your Compose file. Change `:3.7.5` or an older
   tag to `:3.7.6`. You can keep `:3.7` and `:3`: both have 3.7.6 now.
2. Run `docker compose pull`, and then `docker compose up -d`. Use the same `-p`,
   `-f` and `--env-file` options that you started CashPilotClub with.

On each host that runs only a worker, do the same with
`docker compose -f docker-compose.worker.yml`.

On Unraid, open the **Docker** tab, click `cashpilot` and choose **Edit**. Set
**Repository** to `drumsergio/cashpilot:3.7.6` and click **Apply**. Then set
`cashpilot-worker` to `drumsergio/cashpilot-worker:3.7.6` in the same way.

Check **Fleet** for the version of each worker. Remove every worker, phone or
Desktop app there that you do not know. If somebody else may have seen your fleet
key, replace it and enroll your workers again.

**Going back to 3.7.5** needs no restore, because both versions use the same database
schema: set the two images to `:3.7.5` and run the same commands. But 3.7.5 does not
have the fix, so do it only for a short time.

---

## 4.0.2: socket proxy refuses nested bind paths

**Affects you if** you set `CASHPILOT_PROXY_BIND_MOUNTS` or `CASHPILOT_COMPOSE_DIR` and one listed folder sits inside another (for example, both `/mnt/user/storj` and `/mnt/user/storj/data`, or a path inside `CASHPILOT_COMPOSE_DIR`). Default installs leave both variables unset and are not affected.

**What changes.** The socket proxy now refuses nested bind paths at startup. If any two listed folders are nested, `cashpilot-socket-proxy` exits before serving with an error that names both paths:

```text
cashpilot-socket-proxy: invalid CASHPILOT_PROXY_BIND_MOUNTS / CASHPILOT_COMPOSE_DIR: nested bind mount paths "<outer>" and "<inner>" are not allowed; keep only one
```

`CASHPILOT_COMPOSE_DIR` takes one folder. If its value has a comma, the proxy still starts, but it does not use that value and says so in its log.

**What to do.** Edit `CASHPILOT_PROXY_BIND_MOUNTS` (and `CASHPILOT_COMPOSE_DIR` if set) in `.env` beside your Compose file, or in the **Allowed bind mounts** field on both `cashpilot-socket-proxy` and `cashpilot-worker` on Unraid, so no listed folder sits inside another. List only the exact folders each service mounts (for example, `/mnt/user/storj/identity,/mnt/user/storj/data` without `/mnt/user/storj`). Then restart the stack (`docker compose up -d`, or click **Apply** on Unraid).

**If your settings file is outside your Compose folder**, list the settings file's full path (for example `/opt/stack/.env`), not its folder. Versions before 4.0.2 asked for the folder. Take a Compose folder `/opt/stack/cashpilot` and a settings file `/opt/stack/.env`. If `CASHPILOT_PROXY_BIND_MOUNTS` lists `/opt/stack`, the proxy refuses to start, because the Compose folder sits inside it. Open that settings file, not an `.env` beside your Compose file. In `CASHPILOT_PROXY_BIND_MOUNTS`, replace `/opt/stack` with `/opt/stack/.env`, and keep `CASHPILOT_COMPOSE_DIR=/opt/stack/cashpilot`. If the proxy starts and a listed folder already holds the settings file, do not add the file as well. Then start the stack again with the command you normally use.

---

## 4.0.2: keep Desktop 2.3.0 until its Secure VM is off your Mac

**Affects you if** you set up the Secure VM in Desktop 2.3.0 on a Mac.

**What changes.** Desktop 4.0.2 cannot manage that Secure VM. The commands `--macvm install`, `--macvm daemon` and `--macvm remove` stop with a message and change nothing.

**What to do.** Keep Desktop 2.3.0 installed and remove the Secure VM there: open **Security**, press **Remove the Secure VM**, then **Remove it**. macOS asks for your administrator password. This removes the VM, the earners in it and their sign-ins, so save what you need first. Then install the new version.

If you still want the Secure VM, stay on 2.3.0 for now.

If the new version does not start because of the Secure VM, install 2.3.0 again from https://github.com/GeiserX/CashPilot-Desktop/releases/tag/v2.3.0, remove the Secure VM there, and then install the new version again.

---

## 4.0.0: Back up first and upgrade the server before the workers

### What changed

The server and worker now run in Rust. They use your existing data folders,
database and keys. Keep those folders mounted so you can sign in with the
same account and each worker keeps its identity. The first start saves a
copy under `/data/backups/pre-4.0.0/` on the server and on each worker.
The server upgrades the database to schema 23, including the
[earnings account migration](#earnings-account-migration-schema-22).

The socket proxy now comes with its own policy. Each worker needs the matching
proxy. The main Compose file now covers both single-host and fleet servers.
There is still a separate file for remote workers. The files follow `:4.0`
for patch updates. Use `:4.0.0` on all three images to stay on this exact
release. **`:latest` stays on 3.x.**

If you use Desktop, follow the [Desktop steps](#cashpilotclub-desktop-moves-into-this-release).
A standalone Desktop needs no server.

### Back up before changing anything

1. These steps assume 3.7. If you are on an older release, follow the
   earlier sections on this page to get to 3.7 first. Check the running
   image versions. Some older 3.7 downloads pointed to 3.6. Check that
   `docker compose version` reports 2.24.0 or later. That is what
   `docker-compose.yml` needs. With 2.20.1 to 2.23.3, for example on a
   Synology NAS, take [the file for older Compose versions](https://geiserx.github.io/CashPilot/older-docker-compose/#existing-install)
   from release 4.0.4 or later instead.
2. Record the image versions and the data mounts on each host. Save the old
   Compose files, overrides, `.env`, proxy configuration and any external key
   files in a private folder outside the installation. Keep your original
   project name and install directory. In the folder that holds the Compose
   file, this block copies the Compose files and `.env` into a new folder in
   your home folder. If the Compose file has another name, such as
   `docker-compose.worker.yml` or `compose.yaml`, put the name in the first line:

   ```sh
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

   `.env` can hold your keys, so every copied file has mode 600 and only you
   can open the folder. Copy the proxy configuration, external key files and
   any more Compose files with other names into it yourself.
3. While 3.7 is still running, [back up and verify the database and keys](https://geiserx.github.io/CashPilot/backup-restore/).
   Only the verification step needs Python. Use the 3.7 dashboard image
   for that check.
4. Stop the stack with its **old** file. Run `docker compose stop` on the
   server and `docker compose -f docker-compose.worker.yml stop` on each
   worker-only host. If you used `docker-compose.fleet.yml`, select that file
   with `-f` on the server. Keep all volumes.
5. With the stack stopped, copy the server's entire `/data` and `/fleet` and
   each worker's own `/data`, including hidden files such as `.worker_id`,
   `.worker_key` and `.node-accounts.db`. Keep the key that decrypts
   `cashpilot.db`, whether it comes from `.fernet_key`, a file or a secret
   manager. Store a copy off the host. The automatic backup lives on the
   same disk as the data.

If you use an app store, take its full backup too. Wait for its 4.0 package
before updating. On Unraid, save all three templates and their app data.
Stop the worker, update the dashboard first, then follow the
[proxy instructions](#unraid-saved-cashpilot-socket-proxy-template) before
changing the worker to the same version.

### Upgrade the server

Take 4.0.3 or a later 4.0 release. Earlier 4.0 releases do not have the security fix
of [GHSA-f5p8-q848-wq89](https://github.com/GeiserX/CashPilot/security/advisories/GHSA-f5p8-q848-wq89).

1. Download `docker-compose.yml` and `SHA256SUMS` from the newest 4.0 release
   on the [releases page](https://github.com/GeiserX/CashPilot/releases)
   into an empty folder. Check the file with
   `sha256sum --ignore-missing -c SHA256SUMS`. On macOS, run
   `shasum -a 256 docker-compose.yml` and compare the result with the
   line for that file in `SHA256SUMS`. Copy the verified Compose file into
   your install directory. If `COMPOSE_FILE` still names the old fleet file, change it
   to `docker-compose.yml`.
2. Carry over your mounts, private addresses and settings. Read the
   [Compose changes](#compose-settings-to-carry-over) before starting.
   Check the [Docker host settings](#docker-hosts-docker_host-and-tls-variables)
   if your worker connects to Docker over the network.
   Put the server settings in `.env`. Remove any `CASHPILOT_VERSION`
   override so the server reports the version supplied by the image.
   The worker uses its built-in version. Remove any old `command:` or
   `entrypoint:` overrides that launch Python or Uvicorn. Both images
   now start their own service.
3. Run `docker compose config --images`. Check for
   `drumsergio/cashpilot:4.0`, `drumsergio/cashpilot-socket-proxy:4.0`
   and `drumsergio/cashpilot-worker:4.0` or the exact tags of your 4.0 release.
   Compare the volume names and paths in `docker compose config` with
   your records. Keep that output private because it can include secrets.
4. Run `docker compose pull`, then `docker compose up -d`. Start all services
   together, never only the dashboard. Version 4 renames a Docker network, and
   the old worker still uses the old one. If the dashboard is already down with
   `network ... has active endpoints`, the same `docker compose up -d` repairs
   it. Your earners keep running.
   Read `docker compose logs cashpilot-ui` and run
   `docker compose exec cashpilot-ui cashpilot check`. Sign in and check
   your earnings history and saved accounts. If the setup screen appears
   on an existing install, stop and check the data mount before continuing.

### Upgrade each worker and its socket proxy

An enrolled 3.7 worker keeps working with a 4.0 server, so you can upgrade one worker host at a time.

**Secure VM.** An enrolled 3.7 worker inside a Secure VM keeps working with
a 4.0 server. Leave the guest and its data in place. Instructions for
upgrading the guest will follow. The steps below are for ordinary Docker
hosts.

1. The server steps above already upgraded the proxy and the worker on the
   server host. Open **Fleet** and wait until this worker shows the new
   version, is online and shows no Docker warning before you go on. **Fleet**
   can show the old worker's status for up to 3 minutes, so check the version
   first instead of trusting an older green row.
   On each additional host, download `docker-compose.worker.yml`
   and `SHA256SUMS` from the same release. Check the file as above,
   using `shasum -a 256 docker-compose.worker.yml` on macOS. Put it in the old install directory and keep the worker's
   own `.env` and data mount. Check the server URL, worker name and private address.
   Check [Docker host settings](#docker-hosts-docker_host-and-tls-variables)
   if you connect to Docker over the network.
2. On each additional host, run
   `docker compose -f docker-compose.worker.yml pull` followed by
   `docker compose -f docker-compose.worker.yml up -d`.
3. Check **Fleet** before moving to the next host. Look for the same worker
   online, with the expected version and running containers. If a worker is
   missing, check its logs, data mount and connection settings. Keep the
   old keys and backups until every host has checked in.
4. If your Mysterium node still has its old start command, redeploy it once
   from the dashboard, whatever version you come from. The current command has
   `--active-services=` in it. A running node keeps its old command until you
   redeploy it. The node keeps its identity and its data volume.
   A node that runs the image of an earlier CashPilotClub release keeps running
   after the upgrade. The dashboard shows when the catalog has a newer image.
   Releases 4.0.0 and 4.0.1 stopped such a node. If yours is stopped, upgrade the
   server and the worker to 4.0.2 or later, and the worker starts it again.

### Worker enrollment

A worker accepts the shared fleet key for enrollment only. Normal upgrades
from 3.7.x need no action. A worker that cannot write to `/data` or is older
than 1.0.0 takes no commands until it has joined. Make `/data` writable or
update the worker and it will join by itself.

If it has been unconfirmed for over 24 hours and shows **enrollment incomplete**,
remove its row on **Fleet** first. Enroll it again with a new token if you
used a one-time token the first time.

### CashPilotClub Desktop moves into this release

**Affects you if** you run CashPilotClub Desktop 2.x on a computer.

**What changes.**

- Desktop 4.0 ships in the CashPilotClub release itself, with the same version as the server. Its downloads are on the [CashPilotClub releases page](https://github.com/GeiserX/CashPilot/releases): `CashPilot-Desktop-darwin-arm64.zip` (Macs with Apple silicon, M1 and newer), `CashPilot-Desktop-darwin-amd64.zip` (Macs with an Intel processor), `CashPilot-Desktop-linux-amd64.tar.gz` and `CashPilot-Desktop-linux-arm64.tar.gz` (Raspberry Pi and other 64-bit Arm computers). For Windows, take the setup: `CashPilot-Desktop-windows-amd64-setup.exe`, or `CashPilot-Desktop-windows-arm64-setup.exe` on Arm. It asks before it replaces an earlier version. `CashPilot-Desktop-windows-amd64.exe` and `CashPilot-Desktop-windows-arm64.exe` are the app as one file, without a setup. Put that file in a folder where it can stay before you open it: if you use background earning, it starts from that place. The Windows files are not signed, as in 2.3.0. Windows can show "Windows protected your PC" when you open one: check the file first (see below), then choose **More info** and **Run anyway**. Smart App Control or the rules of a company can block the file without that choice. The Linux files need Debian 12, Ubuntu 22.04 or a newer system. `CashPilot-Desktop-SHA256SUMS` lists their checksums. The release's other file, `SHA256SUMS`, covers only the server. The CashPilot-Desktop repository gets no new releases.
- On macOS we recommend running the node with Docker. Without Docker it earns very little on this system, because the earning services need Docker's network setup. Install Docker and use the Docker option for the normal setup.
- Desktop 2.3.0 has no release check, so it cannot learn that 4.0 exists, and the 4.0 server's **Fleet** page does not tell it yet. Get 4.0 from the releases page yourself.
- Desktop 4.0 checks once a day whether a newer CashPilotClub release with Desktop downloads is out, and shows a note you can close. It never downloads or installs anything. **Settings** turns the check off.
- Desktop still does not update itself. Download the new version and install it over the old one.
- When you uninstall Desktop 4.0 and delete your data, the app's keys stay in the Windows Credential Manager, the macOS keychain or the Linux keyring, because another data folder can use them; an earlier Desktop version removed them, so on Windows delete the entries that start with `CashPilot Desktop:` yourself if you do not need them any more. Keep the ones with `securevm-guest-passwords` in the name. The uninstall keeps the Secure VM and its passwords on purpose. All steps are in [Remove CashPilotClub Desktop](https://geiserx.github.io/CashPilot/uninstall/#remove-cashpilotclub-desktop).
- The setting **System Timezone** is gone, because no feature used it.
- The background helper works while no window is open. After a later 4.x update it ends itself, and the new version starts within some minutes.
- A computer that is joined to a server hands it the earnings from before the join. On the day of the upgrade, the history on the server can show slightly less gain than the Desktop did; the balance is right.
- **Prometheus on CashPilotClub Desktop.** From version 4.0 on, `/metrics` needs the fleet API key. Desktop 2.x asked for no key, so a scrape that you set up there stops until it has one. If you never turned on `metricsEnabled`, nothing changes for you. It still answers only to programs on the same computer. Put this into the scrape job, with the key from the **Fleet** page and your own fleet port if you changed it:

  ```yaml
  scrape_configs:
    - job_name: cashpilot-desktop
      authorization:
        type: Bearer
        credentials: <your fleet API key>
      static_configs:
        - targets: ["127.0.0.1:8085"]
  ```

  Without the key the scrape gets the answer 401. A program that cannot send `Authorization` can send the key in the header `X-API-Key`.

**What to do.**

1. If Desktop is paired, upgrade its server to 4.0 first.
2. In **Settings**, under **Background Earning**, turn off **Earning in the background** if it is on. Then quit Desktop. Your earners stop until step 5. Now nothing writes in the Desktop data folder any more: copy the whole folder, and keep the old installer. If you no longer have it, [download 2.3.0 again](https://github.com/GeiserX/CashPilot-Desktop/releases/latest). The usual folders are `~/Library/Application Support/com.cashpilot.desktop` on macOS, `%APPDATA%\CashPilot Desktop` on Windows and `~/.local/share/cashpilot-desktop` on Linux. Use your actual folder if you set `XDG_DATA_HOME`, `CASHPILOT_DESKTOP_DATA_DIR` or `--data-dir`. The key that opens your saved logins is usually not in this folder. It is in the Windows Credential Manager, the macOS keychain or the Linux keyring, so keep the `CashPilot Desktop` entries there, and put a copy back only on the same user account.
3. Download the Desktop file for your computer from the release, and check it. On Linux: `sha256sum --ignore-missing -c CashPilot-Desktop-SHA256SUMS`. On macOS, use the macOS commands in [What the Desktop app cannot do yet](#what-the-desktop-app-cannot-do-yet): they download the file, check it, and ask the question of step 4. The app that they put in the folder `cashpilot-4` is the one to install. If you downloaded the zip in a browser, run `shasum -a 256` on it. Safari unpacks the zip and moves it to the Trash, where `shasum` answers "Operation not permitted": move the zip out of the Trash first. On Windows, run `(Get-FileHash .\CashPilot-Desktop-windows-amd64-setup.exe -Algorithm SHA256).Hash` in PowerShell, with the name of your file. Compare the result of `shasum` or PowerShell with the file's line in `CashPilot-Desktop-SHA256SUMS`; upper and lower case do not matter. If you have the GitHub CLI, you can also confirm that this project's release workflow built the file: `gh attestation verify CashPilot-Desktop-windows-amd64-setup.exe -R GeiserX/CashPilot --signer-workflow GeiserX/CashPilot/.github/workflows/desktop-release.yml`, with the name of your file. The Desktop files arrive after the server's, and `CashPilot-Desktop-SHA256SUMS` comes last. If it is missing, keep 2.x until it is there.
4. On Linux, install the packages the app needs. On Debian, Raspberry Pi OS and Ubuntu: `sudo apt install ca-certificates libwebkit2gtk-4.1-0 libayatana-appindicator3-1`. Then, on macOS and Linux, ask the new version whether it can replace yours: [What the Desktop app cannot do yet](#what-the-desktop-app-cannot-do-yet) has the commands. On Windows, the setup asks by itself; before you open the app as one file, run `.\CashPilot-Desktop-windows-amd64.exe --check --upgrade | Out-Host; "answer $LASTEXITCODE"` in PowerShell, with the name of your file: the answers mean the same. Then install it over 2.x, and open it with the same data folder. Allow the first start to finish copying and upgrading your data. If it stops, see [If the update stops](#if-the-desktop-update-stops). The first start takes over the 2.x install: it keeps your data folder, settings, keys and pairing. Only if background earning was still on, it also stops the 2.x background helper and starts the 4.0 one in its place. It then says once what 4.0.0 does not have yet.
5. If you turned off background earning in step 2, turn it on again in **Settings**. Check your settings, history and pairing before you remove the old installer or the copy.
6. Homebrew users: update the cask `cashpilotclub` with [the Homebrew steps](#update-cashpilotclub-desktop-within-40). There is no package for winget or the AUR.

#### If the Desktop update stops

Keep 2.x installed and follow the message in the window. It says why the update stopped. Uninstalling 2.x does not get past it: 4.0 reads the same data folder and stops again for the same reason. If 2.x is no longer on the computer, install 2.3.0 again. It uses the same data folder.

If you still want to uninstall 2.x, your data stays and 4.0 can open it, but only if you do this:

- On Windows, leave **Delete my CashPilot data** unticked. That choice also deletes the key for your saved logins, and a copy of the folder cannot replace it.
- On macOS with Homebrew, do not use `--zap`. It deletes the data folder.

Then turn background earning on again in 4.0 if you used it.

### What the Desktop app cannot do yet

These come with a later 4.0 version:

- Backup and restore of the data of a service. The backup files you have stay on your disk,
  and you can restore them from that version on.
- Services through a proxy.
- Commands from your server.
- Deleting old history. All of it stays for now, so `retentionDays` in `config.json` has no effect.

**Secure VM.** Desktop 4.0 has none yet, on Linux, macOS or Windows. If you use the one in Desktop
2.3.0 on a Mac with Apple silicon, stay on 2.3.0 or remove the VM there before you upgrade. No
Desktop version has offered one on Windows or Linux. On an x86_64 Linux computer with KVM you can
put a worker of your server in a [Secure VM](https://geiserx.github.io/CashPilot/secure-vm/). That
needs no Desktop app. The
[roadmap](https://github.com/GeiserX/CashPilot/blob/main/ROADMAP.md) says what is planned.

Your earlier Desktop version stays in use, and nothing in its folder changes, when:

- the Secure VM is installed,
- your server can start and stop services on that computer,
- a service runs through a proxy,
- you used it to save or restore a backup of the data of a service,
- a restore of the data of a service did not finish, or
- a service runs without Docker, or did and is stopped now, and 4.0.0 cannot take it over (see below).

You can also switch that off or remove it in the earlier version, and then open 4.0.0 again. For a
service without Docker, better keep the earlier version.

**Mysterium without Docker** moves to 4.0.0 with the same settings and the same node identity.
4.0.0 reads the identity in the folder `.mysterium` of your home folder and keeps a copy of it in
the `backups` folder of the Desktop data folder, in a folder whose name starts with
`identity-mysterium-`. Keep that copy private: it holds the keys of your node. Only then 4.0.0 stops
the node, and it starts the node again when the upgrade is done. A node that you had stopped stays
stopped. If 4.0.0 cannot read the identity, or the node uses another data folder, your earlier
Desktop version stays in use. The message says why.

4.0.0 starts the node with its current arguments, so you do not have to deploy it again. The node
then writes a small log and runs the service types that CashPilot supports: `data_transfer`, `dvpn`
and `monitoring`. It also uses the UDP port range from the form, `23000:23029` if you did not change
it. The earlier versions let it take any UDP port from 10000 to 60000. If you forward ports on your
router, forward the range from the form.

Do not open the earlier version while 4.0.0 runs. It does not know about the node of 4.0.0, and can
start a second one with the same identity.

4.0.0 looks again at each start, because you can go back to 2.x and come back. It does not look
again at one of these: when 4.0.0 has worked in the folder and you then let your server start and
stop services from 2.x, 4.0.0 starts all the same and takes no commands from your server.

**On macOS and Linux**, ask the new version before you replace the old one. Unpack it into a folder
of its own and run it with `--check --upgrade`. It changes nothing and opens no window.

On macOS, use Terminal for the download too, so that Safari does not unpack the zip. On a Mac with
an Intel processor, write `amd64` in place of `arm64` in the first line.

```bash
file=CashPilot-Desktop-darwin-arm64.zip
from=https://github.com/GeiserX/CashPilot/releases/latest/download
curl -fLO "$from/$file" &&
  curl -fLO "$from/CashPilot-Desktop-SHA256SUMS" &&
  grep "  $file\$" CashPilot-Desktop-SHA256SUMS | shasum -a 256 -c - &&
  ditto -x -k "$file" cashpilot-4 &&
  { "cashpilot-4/cashpilot-desktop.app/Contents/MacOS/CashPilot Desktop" --check --upgrade; echo "answer $?"; }
```

If a download fails or the checksum is wrong, the commands stop there. They unpack and run nothing,
and no `answer` line appears.

On Linux, start in the folder with the file from step 3. On Arm, write `arm64` in place of `amd64`
in the first line.

```bash
file=CashPilot-Desktop-linux-amd64.tar.gz
mkdir cashpilot-4
tar -xzf "$file" -C cashpilot-4
"cashpilot-4/CashPilot Desktop" --check --upgrade; echo "answer $?"
```

`answer 0` means that you can replace the earlier program. `answer 3` means: stay on 2.x. The text
above it says why.

If you replaced the program already, 4.0.0 does not start, and the data folder is as it was. A 2.x
background helper that runs goes on, at the longest until the computer restarts. After that nothing
of CashPilotClub works in the background, and some of your services can stay down. So go back soon:
unpack the archive of the last 2.x version over 4.0.0 in the same way, and open the app once.

**Homebrew** asks the same question by itself, stops, and puts the earlier app back. The app says
the same if the new version is there already. In that case, install
[the last 2.x version](https://github.com/GeiserX/CashPilot-Desktop/releases/latest) again.

It is the same with the data of Desktop 1.x, which only 2.x can read. Install the last 2.x version,
open it once, and then install 4.0.0.

### Update CashPilotClub Desktop within 4.0

Your readings, payouts, settings and saved logins stay, because they are not inside the app. Put the new version over the old one. Do not remove the old one first.

**macOS**

1. Get the new zip from [cashpilot.club/download](https://cashpilot.club/download/) and open it. Safari opens it by itself.
2. Quit the app from its icon in the menu bar: **Quit CashPilotClub Desktop**. If it still runs, macOS says that the item "is in use" and replaces nothing.
3. Drag the new app to **Applications**, and choose **Replace**.
4. Open it. macOS asks once whether you want to open an app from the Internet. The end of the **Dashboard** page shows the new version.

**macOS with Homebrew**

If you installed the app with Homebrew, quit it from its icon in the menu bar. Then run:

```bash
brew update
brew trust --cask geiserx/mcp-upgrade/cashpilotclub
brew upgrade --cask cashpilotclub
```

Open the app again. Homebrew does not load a cask from a third-party tap until you trust it, and `--cask` limits the trust to this one app. Without the trust, `brew upgrade` alone skips the app and shows no message. If the window stays open during the update, it keeps running the old version.

**Linux**

1. Quit the app from its icon in the top bar: **Quit CashPilotClub Desktop**.
2. Unpack the new `.tar.gz` into the same folder as before, so that it replaces the old file.
3. Open the app again.

**The background helper** changes to the new version by itself, on macOS and Linux. This takes about one minute. If you update from 4.0.6 or earlier, it can take up to 15 minutes. Until then, **Settings** can say that the installed helper has another version. You do not have to do anything. Earners in Docker run on during the update.

**Windows**

We have not walked through these steps on Windows ourselves.

- **With the setup:** run the new setup. It asks before it replaces the earlier version.
- **With the app as one file:** quit the app. Put the new file over the old one, in the same folder and with the same name. Then start it. The setup does not replace this file.

<a id="go-back-from-402-to-401"></a>

### Go back to an earlier 4.0 release

You can go back from one 4.0 release to another without restoring a backup, and you keep your readings and settings. This works as long as 4.1.0 or a later release never opened this database. If 4.1 opened it, follow [From 4.1 back to 4.0](#from-41-back-to-40).

**Do not stay on 4.0.0, 4.0.1 or 4.0.2.** They do not have the security fix of [GHSA-f5p8-q848-wq89](https://github.com/GeiserX/CashPilot/security/advisories/GHSA-f5p8-q848-wq89). If you can, do not go below 4.0.3.

1. In `docker-compose.yml`, set all three images (`drumsergio/cashpilot`, `drumsergio/cashpilot-socket-proxy` and `drumsergio/cashpilot-worker`) to the release you want, for example `:4.0.3`. On any worker-only host, set `drumsergio/cashpilot-socket-proxy` and `drumsergio/cashpilot-worker` in `docker-compose.worker.yml` to the same release.
2. Run `docker compose up -d` on the server host, and `docker compose -f docker-compose.worker.yml up -d` on each worker-only host. Keep the same `.env`, project name and volumes.
3. Check **Fleet** for the worker version and your running containers.

**CashPilotClub Desktop:** download the file of the earlier release from the [releases page](https://github.com/GeiserX/CashPilot/releases). Then follow [Update CashPilotClub Desktop within 4.0](#update-cashpilotclub-desktop-within-40) with this file in place of the new one. On macOS, skip step 1, because it downloads the newest version.

**Mysterium note.** As worker step 4 above explains, 4.0.0 and 4.0.1 stop a Mysterium node that still runs the image of an earlier CashPilotClub release. If you have such a node, redeploy it on the current catalog image first or stay on 4.0.2 or later.

### Go back to 3.7

To go back to another 4.0 release instead, follow [Go back to an earlier 4.0 release](#go-back-to-an-earlier-40-release): your data stays in place and you do not restore a backup.

If the server fails to start, history is missing or workers cannot reconnect,
stop the upgrade. Going back restores the old database. **You lose readings
and settings saved since the backup.** The restore commands leave running
earner containers and their volumes alone.

1. Stop 4.0 on every upgraded host. Run `docker compose stop` on the server
   and `docker compose -f docker-compose.worker.yml stop` on worker-only
   hosts. Keep the 4.0 files and images in place for the restore.
2. On the server, run
   `docker compose run --rm --no-deps --user 1000:0 --entrypoint cashpilot cashpilot-ui restore-backup pre-4.0.0`.
   Supply the same external encryption key if you use one.
3. For each upgraded worker, run
   `docker compose run --rm --no-deps --user 1000:0 --entrypoint cashpilot cashpilot-worker restore-backup pre-4.0.0`.
   On a worker-only host, add `-f docker-compose.worker.yml` after
   `docker compose`. Read the list of files kept to match the current
   containers. If a backup is missing or the command fails, keep the stack
   stopped and restore your verified copy from before the upgrade.
4. Restore the saved 3.7 Compose files, proxy settings, keys and `.env`.
   If you need replacement files for 3.7.5, download the individual Compose
   files under **Assets** on the [3.7.5 release page](https://github.com/GeiserX/CashPilot/releases/tag/v3.7.5).
   Those files use `:3.7`. The copies in the source tree at that tag still
   use `:3.6`. Check the dashboard and worker tags against your saved versions.
   Restore the old proxy image and policy too. Start the dashboard first
   with `docker compose up -d cashpilot-ui`, then the rest of the stack with
   `docker compose up -d`. Use the old `-f` selection where needed.
5. Sign in, check your history, and confirm that each worker reconnects and
   new readings arrive.

To undo a Desktop upgrade, stop the app and helper, restore the original
Desktop folder and reinstall 2.x.

### Go back on an app store

Stop the upgraded containers first. Keep the backup and the saved 3.7
settings together. Start the dashboard before the workers and check **Fleet**
afterwards.

- **Unraid.** Stop the dashboard, proxy and worker in the **Docker** tab.
  Run these commands in the Unraid terminal for the containers you upgraded.
  Replace the example paths with the ones saved in your templates and use
  the exact 4.0 images you installed. If you use an external key, supply
  the same key or mount its file as in the original template.

  ```sh
  docker run --rm --network none --user 1000:0 --entrypoint cashpilot \
    -v /mnt/user/appdata/cashpilot:/data \
    drumsergio/cashpilot:4.0.0 restore-backup pre-4.0.0
  docker run --rm --network none --user 1000:0 --entrypoint cashpilot \
    -v /mnt/user/appdata/cashpilot-worker:/data \
    drumsergio/cashpilot-worker:4.0.0 restore-backup pre-4.0.0
  ```

  If either restore fails, keep the containers stopped and restore your
  saved app data. Put back all three saved templates, including the old
  proxy policy and arguments. Apply the dashboard first, then the proxy
  and worker.
- **CasaOS.** Restore your saved app data and import the saved 3.7 Compose
  file with its original proxy settings.
- **Runtipi.** Restore the app backup and select the saved 3.7 package
  and settings before restarting it.
- **umbrelOS.** Restore your Umbrel backup and use the 3.7 package from
  the community store's history.
- **Home Assistant add-on.** Restore the add-on backup made before the
  update, including its configuration and data.

### API keys with the same value

**Affects you if** two of `CASHPILOT_API_KEY`, `CASHPILOT_ADMIN_API_KEY` and
`CASHPILOT_READONLY_API_KEY` have the same value. A value from a `_FILE`
variable counts, and so does the key in `/fleet/.fleet_key` when
`CASHPILOT_API_KEY` is not set.

**What changes.** 3.x started with two equal keys. 4.0 refuses to start, because
it cannot tell which of the two a caller sent. `check` and `check --upgrade` name
the two variables.

**What to do.** Give each key its own value before you upgrade, for example from
`openssl rand -hex 32`. Leave `CASHPILOT_API_KEY` as it is and change the admin
or read-only key. Then put the new value into each script, tile or app that
uses it.

### Login CAPTCHA

**Affects you if** `CASHPILOT_CAPTCHA_PROVIDER` is set on the server.

**What changes.** The Rust server checks the sign-in CAPTCHA as 3.x does.

- It supports the same providers: `turnstile`, `hcaptcha` and `recaptcha`.
- It uses the same keys.
- The check runs after the login rate limit and before the password check.
- If the provider cannot answer, sign-in is refused.
- `check` and the start refuse a provider with a missing key or an example
  key, as 3.x does.
- `CASHPILOT_CAPTCHA_SECRET_KEY` can now also come from
  `CASHPILOT_CAPTCHA_SECRET_KEY_FILE`.

**What to do.** Keep your existing provider and keys.

### Metrics

**What changes.** `/metrics` serves the same Prometheus families, labels and
help texts as 3.x.

- With `CASHPILOT_METRICS_TOKEN` set, scrapers must send
  `Authorization: Bearer <token>`. Without it, they get `401 Unauthorized`.
- Values read from the database refresh at most every 30 seconds.

Three things differ from 3.x:

- The `version` label of `cashpilot_info` is the 4.x version.
- Counters start again from zero when the server restarts.
- A request that does not succeed (status 300 or above, so redirects and
  errors) counts under the path label `/{other}`, unless its path, with
  `{slug}` and `{id}` folded as before, is exactly a 3.x route such as
  `/api/identities` or `/api/services/{slug}/start`, or `/metrics/`. A
  method outside GET, HEAD, POST, PUT, PATCH, DELETE and OPTIONS counts as
  `OTHER`. 3.x kept each unknown path and method as its own series, so
  anyone could add series without limit.

**What to do.** Check any alert or graph that depends on these three points.

### DNS servers of isolated containers

**Affects you if** you set `CASHPILOT_CONTAINER_DNS` empty on a 3.x worker.

**What changes.** In 3.x an empty value gave the isolated containers the Docker
daemon's DNS servers. In 4.0 empty means unset, so they get `1.1.1.1` and
`9.9.9.9`. A container keeps its DNS servers until it is next deployed.

**What to do.** Nothing if these two servers are fine. To use your own resolver,
set `CASHPILOT_CONTAINER_DNS` to its IP address, run `docker compose up -d` so
that the worker starts again with it, and then redeploy the containers. On
CashPilotClub's isolated network the fence drops lookups to a private address,
such as a resolver on your LAN, so name a public one there. A resolver on the
LAN works only on
[a bridge of your own with a DNS exception](https://geiserx.github.io/CashPilot/home-network-security/#name-lookups-need-a-resolver-the-rules-allow).

### Earnings summary and payout progress

**What changes.** The earnings summary and the live payout progress now read
the same strict account history as the dashboard. Some databases have history
that the server cannot read:

- a reading without an account registration;
- an impossible date;
- a duplicate day.

For such a database, these two answers are now `503`. In 3.x they gave a total
that left those readings out.

### Sign-in sessions

**What changes.**

- The server keeps a stored cutoff for revoked sessions. If it cannot read
  these cutoffs, it now refuses to start. Before this change, it started
  without them.
- Under a base path, the session cookie path is now the exact prefix, such as
  `/ingress`. This is the same as 3.x.
- `FORWARDED_ALLOW_IPS` is not read in 4.0 (proxies on `127.0.0.1` and `::1` remain trusted by default); if you previously set `FORWARDED_ALLOW_IPS` for a reverse proxy on another host or container, set `CASHPILOT_TRUSTED_PROXY=1` instead, but only when that proxy is the only way to reach the dashboard. `FORWARDED_ALLOW_IPS` trusted the addresses you listed. `CASHPILOT_TRUSTED_PROXY=1` trusts the forwarded headers of every client that can connect.

**What to do.** Nothing unless you set `FORWARDED_ALLOW_IPS`. If you did, first make sure that people can reach the dashboard only through exactly one reverse proxy you control: close its published port, or limit that port to the proxy. Then set `CASHPILOT_TRUSTED_PROXY=1`. If people also open the dashboard directly, leave it off.

### Unraid saved `cashpilot-socket-proxy` template

**Affects you if** you installed `cashpilot-socket-proxy` on Unraid on 3.x and are upgrading it to 4.0.

**What changes.** In 4.0, `drumsergio/cashpilot-socket-proxy` bakes the sockguard policy into the image and refuses extra arguments or policy-overriding `SOCKGUARD_*` environment variables so a stale 3.x config cannot silently run behind a 4.0 image. Unraid keeps your saved XML template across updates, so an upgraded container still points at `codeswhat/sockguard`, still carries the 3.x **Post Arguments** (`serve --config /config/sockguard.yaml`), and still mounts the old `/config` **Policy** folder.

**What to do.**

1. In Unraid's **Docker** tab, click **Edit** on `cashpilot-socket-proxy` and switch on **Advanced View**.
2. Change **Repository** from `codeswhat/sockguard:...` to `drumsergio/cashpilot-socket-proxy:4.0.0`. Use the same version as the dashboard.
3. Clear **Post Arguments** (remove `serve --config /config/sockguard.yaml`).
4. The `/config` **Policy** path (`/mnt/user/appdata/cashpilot-socket-proxy`) is unused in 4.0 and can be removed.
5. Remove any `SOCKGUARD_*` environment variables other than `SOCKGUARD_UPSTREAM_SOCKET` or `SOCKGUARD_LOG_LEVEL`. If you previously set `SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS` for extra host paths (such as Storj), move those comma-separated paths to `CASHPILOT_PROXY_BIND_MOUNTS`.
6. Click **Apply**.
7. When you edit the worker, you can remove the old **Proxy policy fingerprint** field (`CASHPILOT_PROXY_POLICY`). The 4.0 worker ignores it.

### Compose settings to carry over

Start with the new file. Compare it with your saved 3.7 file before you
recreate any container.

- **Proxy.** Keep the new `drumsergio/cashpilot-socket-proxy:<4.x>` service.
  Leave out the old `codeswhat/sockguard` image, its `configs:` block and its
  `SOCKGUARD_*` bind settings. The proxy and worker need the same
  `CASHPILOT_COMPOSE_DIR` and `CASHPILOT_PROXY_BIND_MOUNTS` in `.env`.
- **Server settings.** The dashboard reads `.env` next to the Compose file.
  A shell export or `docker compose --env-file /path/to/custom.env` alone
  no longer passes those settings into the dashboard. If you used a custom
  file, first save any existing `.env`, then run
  `cp -p /path/to/custom.env .env && chmod 600 .env`. Merge in any other
  settings you need. Keep server secrets off worker-only hosts.
- **Fleet connections.** The old `docker-compose.fleet.yml` settings now
  live in `docker-compose.yml`. Port `8443` is commented out. If remote
  workers or Android used that TLS connection, uncomment the
  `CASHPILOT_FLEET_PORT` line under `cashpilot-ui.ports` and keep your
  private `CASHPILOT_BIND_ADDR` so the connection is not lost.
  The server's worker used to be called `server-a` and now defaults to
  `local`. Set `CASHPILOT_WORKER_NAME=server-a` in `.env` to keep its name.
- **Worker address.** If another machine calls your local worker, uncomment
  the worker's `ports:` block and set `CASHPILOT_WORKER_BIND_ADDR` to its
  private or VPN address. A dashboard on the same Compose network needs
  no published worker port. On remote hosts, set `CASHPILOT_UI_URL` and
  `CASHPILOT_WORKER_NAME` explicitly. The old `http://server-a:8080` and
  `server-b` defaults are gone.
- **Reverse proxy.** The Compose network is now named `cashpilot-owned`.
  If your proxy used the old project-specific network to reach
  `cashpilot-ui:8080`, update its external network name. Once the server
  starts, run `docker network connect cashpilot-owned <proxy-container>`
  if needed, then reload your proxy.

### CasaOS: ownership migration removed

**Affects you if** you re-import the 4.0 CasaOS compose file over an install from before 1.73 (before owner-labelled volumes).

**What changes.** The 4.0 CasaOS compose file drops the one-time `cashpilot-migrate` service.

**What to do.** Upgrade to the latest 3.x first. Wait until `docker logs cashpilot-migrate` shows `Migration complete` (existing volumes are now labeled), then re-import the 4.0 CasaOS compose file.

### Optional: switch existing installs to file-backed earner secrets

With `CASHPILOT_EARNER_SECRETS` unset (or empty), a new install defaults to `file` mode automatically and records the choice in `/data/.earner_secrets_file`. An upgraded install keeps `env` mode while any earner holds a password in Docker's container settings, so nothing restarts or changes unexpectedly on upgrade. Once the last such earner is removed, the worker counts as new and uses `file` mode on its next start or deploy.

To switch an upgraded box right away, use **Switch to file mode** in **Settings > Earner credentials**, or set `CASHPILOT_EARNER_SECRETS=file` in `.env` (or in your worker template) and recreate `cashpilot-worker`. To force the old behaviour explicitly, set `CASHPILOT_EARNER_SECRETS=env`. Newly deployed or recreated earner containers in `file` mode receive their credentials via read-only `0400` files instead of container environment variables, so `docker inspect` no longer exposes them.

### Docker hosts (`DOCKER_HOST` and TLS variables)

**Affects you if** your worker sets `DOCKER_HOST`, `DOCKER_TLS_VERIFY` or
`DOCKER_CERT_PATH`.

**What changes.**

- The 4.0 worker connects to Docker in two ways only:
  - a Unix socket, `unix:///...`;
  - plain text, `tcp://host:port` or `http://host:port`, with a port that is
    not zero, and no path, query or fragment.
- TLS to Docker is not supported in 4.0 yet. `https://`, `ssh://` and
  `npipe://` hosts are refused.
- With a `tcp://` or `http://` host, `DOCKER_TLS_VERIFY` and `DOCKER_CERT_PATH`
  are refused. This includes a value that is set but cannot be read, such as
  one that is not UTF-8.
- 3.x (docker-py) read a bare `IP:port` or `host:port` as `tcp://`. 4.0
  refuses it. A `tcp://` or `http://` address without a port is refused too.
- In the worker image, `cashpilot check` and `cashpilot serve` both refuse these
  settings, so the worker does not start.
- For `unix://` sockets, `DOCKER_TLS_VERIFY` and `DOCKER_CERT_PATH` are
  ignored, as in docker-py.

**What to do.** Pick one of these three.

1. **Move to the filtered Unix socket proxy (recommended).** Use the
   `cashpilot-socket-proxy` service from the 4.0 `docker-compose.yml`. Set
   `DOCKER_HOST=unix:///run/cashpilot-docker/docker.sock` as shown in the
   worker service. Mount the same `cashpilot_docker_api` volume at
   `/run/cashpilot-docker` in both the proxy and the worker, as the 4.0
   compose files do. Without that mount the worker cannot reach the socket.
   Remove `DOCKER_TLS_VERIFY` and `DOCKER_CERT_PATH`. The proxy lets the
   worker make only the Docker calls it needs.
2. **Keep a plain-text Docker host on purpose.** Write the address as
   `tcp://host:port` or `http://host:port`, with the port. Do not write a bare
   `host:port`. Remove `DOCKER_TLS_VERIFY` and `DOCKER_CERT_PATH`. Plain text
   has no encryption and no login, so use it only on a network you trust.
3. **Stay on 3.x.** Do this if your Docker host is protected by TLS or SSH and
   you cannot run the worker next to Docker with the socket proxy. Keep the
   3.x images, pinned as `:3.7` or `:3`, until 4.x supports TLS to Docker.

---

## Unraid: follow `:3`, not `:latest`

**Affects you if** an Unraid app's **Repository** ends in `:latest`:
`drumsergio/cashpilot:latest` or `drumsergio/cashpilot-worker:latest`. The
current templates pin an exact version instead, so only older installs have it.

**What changes.** `:latest` stays on the last 3.x release. The release
workflow moves `:latest` only for a 3.x release, so 4.0 never moves it. An app
that follows `:latest` stops getting updates after the last 3.x. Every stable
3.x release moves `:3`, and every stable 4.x release moves `:4`.

**What to do.** Edit each app and set **Repository** to
`drumsergio/cashpilot:3` and `drumsergio/cashpilot-worker:3`, then **Apply**.
Change both apps. To stay on one release, use its exact version, such as
`drumsergio/cashpilot:3.7.0`. To move to 4.0, follow the [4.0.0 upgrade steps](#400-back-up-first-and-upgrade-the-server-before-the-workers).

---

## Earnings account migration (schema 22)

**Affects you if** you move from schema 21 or earlier to a build with
schema 22 or later. This change comes **after 3.7.0**, which uses schema 21.
If you are upgrading from 3.4.0 to 3.7.0, skip only this migration.
Follow both **After 3.5.0** and **After 3.4.0** below.

Back up the dashboard data before upgrading. The migration adds an empty
account ID to legacy readings and extends the daily uniqueness index to
include the source account. It creates the source registry, dated owner
mappings, collector IDs and node provenance tables. It preserves every
existing raw stream and creates no links. The worker stores its new IDs
in `/data/.node-accounts.db`. Keep that file with the worker volume.

Upgrade the server before sending tagged imports. Earlier clients can still
send untagged readings. See [Mapping earnings accounts](https://geiserx.github.io/CashPilot/fleet/#mapping-earnings-accounts)
to review duplicate histories and choose a future or historical rule.
For a downgrade, restore the pre-upgrade backup. Older writers expect the
previous unique index and cannot store two accounts for one source and day.

---

## After 3.5.0: move the socket proxy to sockguard 3.0.0

**Affects you if** your worker runs behind `cashpilot-socket-proxy`. Your
compose file pins the proxy, and the in-app update never recreates it, so
pulling new CashPilotClub images leaves the old proxy running.

**Why move.** sockguard 2.4.10 refuses a container that clears Docker's list
of masked or read-only paths, but not one that replaces the list with its own.
Docker then protects only the paths in the new list, so a compromised worker
could start a root container with `/proc/sys` writable, a known way to root
on the host. sockguard 3.0.0 refuses any such list. CashPilotClub never sends one.

**Your settings stay as they are.** sockguard 3.0.0 reads the same policy and
the same `CASHPILOT_COMPOSE_DIR` and `CASHPILOT_PROXY_BIND_MOUNTS` entries, by
the same rules.

**What to do**, on every host that runs a worker:

1. In your compose file, set the proxy's image to
   `codeswhat/sockguard:3.0.0@sha256:5c30287664fe38b127bf244bee21fe86dc70d8f4beb7c21690627daef3b5ed7a`,
   or take the compose file of this release. On Unraid, edit the
   cashpilot-socket-proxy app, set **Repository** to that line, and apply.
2. With Compose, run `docker compose up -d cashpilot-socket-proxy` with the
   same `-p` (or `COMPOSE_PROJECT_NAME`), `-f` and `--env-file` options you
   started CashPilotClub with. Another project name makes `up` fail on the proxy's
   fixed container name and leaves the old proxy running. On Unraid, applying
   the app in step 1 already recreated the proxy, so skip to step 3. Either
   way, the worker reconnects to the new proxy by itself.
3. Check with `docker inspect -f '{{.Config.Image}}' cashpilot-socket-proxy`.
   If the proxy keeps restarting, `docker logs cashpilot-socket-proxy` says
   why.

---

## After 3.4.0: updates from the dashboard are opt-in per server

**Affects you if** you update CashPilotClub with the button in **Settings**,
**About and updates**. Every server now starts in **Announce only**: the card
and the Fleet page show the newest release, and the button is gone. To get it
back for a server, pick that server in the card and set **Updates from
CashPilotClub** to **Allowed**. Nothing else changes, and the update itself works
as before.

**If your own pipeline updates CashPilotClub**, you can now lock a server against
dashboard updates. Add `CASHPILOT_UPGRADE_MODE=announce` to the `.env` next to
its compose file. Then run `docker compose up -d` with the same `-f` options
you started it with (`-f docker-compose.worker.yml` on a worker-only server).
The shipped compose files
pass the variable to the worker. If you keep your own copy of the compose
file, add `- CASHPILOT_UPGRADE_MODE=${CASHPILOT_UPGRADE_MODE:-}` to the
worker's `environment:` list, or the worker never sees it.

**New servers can enrol with a one-time token** in place of the shared key
([how](https://geiserx.github.io/CashPilot/fleet/#add-a-server-with-a-one-time-token)). Nothing changes
for the servers you have: the shared key still enrols, and enrolled workers
keep their own keys. If you keep your own copy of `docker-compose.worker.yml`
and want to use a token, add
`- CASHPILOT_ENROLL_TOKEN=${CASHPILOT_ENROLL_TOKEN:-}` to the worker's
`environment:` list.

---

## After 3.0.1: move the socket proxy to sockguard 2.4.10

**Affects you if** your worker runs behind `cashpilot-socket-proxy` and you
set `CASHPILOT_COMPOSE_DIR` or `CASHPILOT_PROXY_BIND_MOUNTS`. sockguard 2.4.9
and older check a bind's host path as the request writes it, while Docker
resolves the path on the host. So a container allowed to bind one host path
could reach another through a symlink or `..`. A compromised worker could
plant a link to `/` in a listed folder and bind it with a second container
([GHSA-mf7f-7vq6-9w8f](https://github.com/CodesWhat/sockguard/security/advisories/GHSA-mf7f-7vq6-9w8f),
high). sockguard 2.4.10 binds a listed host path only as itself. With both
variables unset the proxy allows no host path, so the flaw does not reach
you, but take the new proxy anyway.

Your compose file pins the proxy, and the in-app update never recreates it.
Pulling new CashPilotClub images leaves the old proxy running.

**Check your entries first.** sockguard 2.4.10 refuses to start when an
entry of either variable has a trailing slash, `//`, `.` or `..`, and it binds
an entry only as itself, never a folder under it. Print the values Compose
will use, with the same `-f` and `--env-file` options you started CashPilotClub
with, so a shell variable that overrides the file shows too:

```sh
docker compose config --environment | grep -E '^CASHPILOT_(COMPOSE_DIR|PROXY_BIND_MOUNTS)='
```

Write each entry as the plain absolute path, for example
`/mnt/user/storj/identity`, not `/mnt/user/storj/identity/`. If a service
binds a folder under one of your entries, list that folder itself, as the
section below says. An install started with `--env-file` and a settings file
outside the compose folder: list that file, or a folder that holds it, exactly.

**What to do**, on every host that runs a worker:

1. In your compose file, set the proxy's image to
   `codeswhat/sockguard:2.4.10@sha256:af66f6dcab2d6c04c4a45823ea9b72549985bf1957dea3bb4382c1515ab9461e`,
   or take the compose file of this release. On Unraid, edit the
   cashpilot-socket-proxy app, set **Repository** to that line, check
   **Allowed bind mounts** the same way, and apply. Then, in the
   cashpilot-worker app, set **Proxy bind mounts** to the same list and
   apply (a restart keeps the old value), and go on with step 3.
2. Run `docker compose up -d cashpilot-socket-proxy cashpilot-worker`, with
   the same `-f` and `--env-file` options you started CashPilotClub with (without
   its settings file Compose gives the proxy no entries at all). The worker
   reads the same entries, so a worker left running keeps the old ones after
   you change them. Then check with
   `docker inspect -f '{{.Config.Image}}' cashpilot-socket-proxy`. If the proxy
   keeps restarting, `docker logs cashpilot-socket-proxy` names the entry it
   refused.
3. A container created through the old proxy keeps the mounts Docker
   resolved for it then. Neither `docker inspect` nor the host can show now
   what a bind resolved to back then: Docker prints the source as the request
   wrote it, and a link swapped back to a folder leaves no trace. So recreate
   every container the worker created that binds a host path. The proxy
   labels each one it created `cashpilot.deployed-by=worker`; this lists those
   that bind a host path, so the proxy itself and your other containers stay
   out of it:

   ```sh
   docker ps -aq --filter label=cashpilot.deployed-by=worker | xargs -r docker inspect --format '{{.Name}}: {{range .Mounts}}{{if eq .Type "bind"}}{{.Source}} {{end}}{{end}}' | grep -v ': *$'
   ```

   Stop each one listed (`docker stop <name>`) before anything else, so none
   can change your folders while you check them. Then check that no entry is
   a link: `readlink -f <entry>` must print the entry itself. Then redeploy
   each one from CashPilotClub, so it is created again through the new proxy, or
   remove it. A redeploy whose source is not exactly one of your entries is
   refused; remove that container. Keep your entries apart from each other
   and from your compose folder, as
   [the security defaults](https://geiserx.github.io/CashPilot/security-defaults/) say.

---

## After 3.0.1: take the new proxy policy before you deploy onocoy or a GPU miner

**Affects you if** your worker runs behind `cashpilot-socket-proxy` and you
want to deploy onocoy or a service that uses this machine's GPU (KRig for
Kryptex Pool, or SRBMiner-Multi). onocoy is the first service that passes a
USB serial receiver (`/dev/ttyUSB<n>` or `/dev/ttyACM<n>`) into its container,
so the policy changes.

Until your compose file carries the new policy, the proxy refuses onocoy's
container. The worker also refuses every GPU deploy, even one your old policy
allowed: it checks that the proxy's policy is the one its image was built for
before it hands a GPU to a container. Running containers keep running, and
every other service deploys as before. The worker's status page and the
dashboard's update card say the policy is out of date.

**What to do.** Run the command the worker's status page shows. It reads
`docker-compose.yml` and writes `docker-compose.new.yml`, which differs only in
the policy block and its `CASHPILOT_PROXY_POLICY` fingerprint lines. If your
file has another name, such as `docker-compose.worker.yml` on a worker-only
server or `docker-compose.fleet.yml` on a fleet host, write that name in place
of `docker-compose.yml` in the command. If the command fails or
`docker-compose.new.yml` is empty, stop and keep your file. Otherwise check the
diff, move `docker-compose.new.yml` over the file you read, then run
`docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker`
with the same `-f` and `--env-file` options you started CashPilotClub with. Without
its settings file, Compose gives the proxy no bind-mount entries. Or take this
release's compose file. On Unraid, follow the policy steps in
[App stores](https://geiserx.github.io/CashPilot/app-stores/#unraid-community-applications).

## After 3.0.1: each host folder a service binds is listed on its own

**Affects you if** your worker runs behind the socket proxy, you set
`CASHPILOT_PROXY_BIND_MOUNTS`, and a service binds a folder *inside* one of the
folders you listed. For example, you listed `/mnt/user/storj` and Storj binds
`/mnt/user/storj/identity` and `/mnt/user/storj/data`. Until 3.0.1 the worker
let a deploy bind any folder under a listed one. A container that could write
into a listed folder could then plant a link to `/` there and bind it with a
second deploy. Now a deploy binds a host path only when it equals one entry
of the list exactly (a trailing slash aside). A folder under a listed one is
refused, and so is a path written with `//`, `.` or `..`.

Containers that already run keep running. The worker refuses the next deploy
or redeploy of such a service, before it stops the running container, and the
message names the exact path to add.

**What to do.** In the `.env` next to your compose file, list each folder a
service binds, and take out the parent folder unless a service binds it
itself. Two entries where one is inside the other bind neither, because a
container that binds the outer one could put a link where the inner one is:

```sh
# Before
CASHPILOT_PROXY_BIND_MOUNTS=/mnt/user/storj
# After
CASHPILOT_PROXY_BIND_MOUNTS=/mnt/user/storj/identity,/mnt/user/storj/data
```

Then run `docker compose up -d` once, so the proxy and the worker read the
new list.

A container that already binds a folder above one of your new entries keeps
that mount until it is recreated, and it can still write into that entry.
Such a folder is the parent you took out, or any folder between it and the
entry, which the old rule also allowed. The worker checks the list only at
the next deploy, never the mounts of a running container. So before you
deploy anything that binds the new entries, redeploy each of those
containers with binds that are on the new list, or remove it (`docker rm`
leaves the files of a bound folder on the host). Leave every other container
as it is, the socket proxy included. This lists every container's bind
sources, so you can find the ones whose source is a folder above a new entry:

```sh
docker ps -aq | xargs docker inspect --format '{{.Name}}: {{range .Mounts}}{{if eq .Type "bind"}}{{.Source}} {{end}}{{end}}'
```

Named volumes and installs that leave `CASHPILOT_PROXY_BIND_MOUNTS` unset
need nothing.

---

## After 3.0.1: the read-only key and metrics work from `.env`

**Affects you if** you set `CASHPILOT_READONLY_API_KEY`,
`CASHPILOT_METRICS_ENABLED` or `CASHPILOT_METRICS_TOKEN` in `.env`. Up to
3.0.1 the compose files did not pass these to the UI container. So the
read-only key got HTTP 401 on every call, also from cashpilot-mcp in
read-only mode, and `/metrics` answered 404. The fleet compose file did not
pass `CASHPILOT_ADMIN_API_KEY` either.

**What to do.** Add the missing lines to the `environment` list of
`cashpilot-ui` in your compose file:

```yaml
      - CASHPILOT_READONLY_API_KEY=${CASHPILOT_READONLY_API_KEY:-}
      - CASHPILOT_METRICS_ENABLED=${CASHPILOT_METRICS_ENABLED:-false}
      - CASHPILOT_METRICS_TOKEN=${CASHPILOT_METRICS_TOKEN:-}
```

In `docker-compose.fleet.yml`, also add
`- CASHPILOT_ADMIN_API_KEY=${CASHPILOT_ADMIN_API_KEY:-}` if it is not there.

Or compare with the current file. Download it under another name, so it does
not overwrite yours:

```sh
curl -fsSL -o docker-compose.upstream.yml https://raw.githubusercontent.com/GeiserX/CashPilot/main/docker-compose.yml
```

If you run `docker-compose.fleet.yml`, put that name in the URL. Merge its
settings into your own compose file, and keep the image tags of the series you
run. Keep your `.env`.

Then recreate the UI with your own compose file:

```sh
# With docker-compose.yml:
docker compose -f docker-compose.yml up -d
# With docker-compose.fleet.yml:
docker compose -f docker-compose.fleet.yml up -d
```

If your file has another name, put that name after `-f`.

---

## 3.0: upgrade the UI first, then change the image tags

### What changed in 3.0

CashPilotClub 3.0 changes how the UI and the workers agree on which container to
replace. A worker now replaces a running container only when the UI names that
exact container. A 2.x UI cannot do that, so a 3.0 worker under a 2.x UI
refuses to replace anything. That is why this release is a major version: the
UI and every worker must move to 3.0 together, the UI first. The same release
adds mining, GPU grants and new earnings figures.

#### Why upgrade

- **A redeploy cannot replace the wrong container.** Before 3.0, a redeploy
  replaced whatever container had the service's name. A container that
  changed outside CashPilotClub could be replaced, and the files in it lost. In
  3.0 the UI shows you the container IDs it is about to replace, and the
  worker refuses if the container changed in the meantime. Proxied copies get
  the same check on Start and on tunnel recovery.
- **GPU services get a GPU, and nothing else does.** A catalog service that
  declares a GPU gets that one device. Every other container gets
  `NVIDIA_VISIBLE_DEVICES=void`, so a CUDA image cannot take the GPU through a
  host whose default Docker runtime is `nvidia`.
- **Mining is in the catalog** (beta), with pool balances read from your
  public payout address only.

#### Approval before a container is replaced

- A redeploy, a settings change or a rename of a running service shows the
  containers it will replace, by ID, and waits for your approval.
- A proxied copy saves the full Docker ID of its container. A copy whose ID is
  not saved yet, or changed, asks for your approval on its next Start.
  Automatic recovery skips such a copy and shows an alert on the Fleet page.
- From the Fleet page you can deploy to a joined CashPilotClub Desktop, and stop
  and start its services, once it runs Desktop 2.0.
  [Fleet dashboard](https://geiserx.github.io/CashPilot/fleet/#fleet-dashboard)

#### Mining (beta)

- **A new Mining section in the catalog.** Run [XMRig](https://geiserx.github.io/CashPilot/guides/xmrig/) or
  [unMineable](https://geiserx.github.io/CashPilot/guides/unmineable/) on your CPU, or
  [SRBMiner-Multi](https://geiserx.github.io/CashPilot/guides/srbminer-multi/) or
  [KRig for Kryptex Pool](https://geiserx.github.io/CashPilot/guides/kryptex-pearl/) on an NVIDIA GPU. The
  CPU thread setting caps the threads the miner starts, also on virtual
  machines.
- **Pool balances without a key.** CashPilotClub reads the unpaid balance of
  [OCEAN](https://geiserx.github.io/CashPilot/guides/ocean/), [SupportXMR](https://geiserx.github.io/CashPilot/guides/supportxmr/),
  [HeroMiners Kaspa](https://geiserx.github.io/CashPilot/guides/herominers-kas/),
  [2Miners ETC](https://geiserx.github.io/CashPilot/guides/2miners-etc/) and unMineable from your public
  payout address. For OCEAN it also shows what your hashrate should earn next
  to what the pool credited. [Mining](https://geiserx.github.io/CashPilot/mining/)
- **Miners on your network.** Set `CASHPILOT_MINERS` on a worker, and Fleet
  shows the hashrate, temperature and power of Bitaxe (AxeOS) and cgminer
  devices. [LAN miner readings](https://geiserx.github.io/CashPilot/mining-devices/)

#### GPU grants (beta)

A catalog entry can declare the GPU it needs. The worker then passes in one
NVIDIA device request, or the AMD or Intel render node, and nothing more. It
gives each miner its own GPU, and it notices when a grant is gone. A custom
service and a proxied copy never get a GPU. [GPU services](https://geiserx.github.io/CashPilot/gpu/)

#### Earnings and running costs

- **Bitcoin and Kaspa payout addresses** are read without a key.
  `CASHPILOT_ONCHAIN_URL_<CHAIN>` points the lookup at your own server.
  [On-chain payout balances](https://geiserx.github.io/CashPilot/onchain/)
- **Coin balances keep 12 decimals**, so a small payout no longer shows as
  0.00.
- **Break-even tariff, fixed-price hosting and heat credit** on the Fleet
  page's running costs. A miner tracked through its pool is no longer counted
  as running on free electricity. [Running costs](https://geiserx.github.io/CashPilot/fleet/#running-costs)
- **Income export.** `GET /api/earnings/income.csv` writes your income for a
  tax tool. [Income export for taxes](https://geiserx.github.io/CashPilot/income-export/)
- A catalog entry with no account to create shows **Visit** instead of
  **Sign Up**.

The companion apps that work with 3.0 are listed under
[Companion apps](#companion-apps) below.

### Upgrade from 2.x

**Affects everyone on 2.x.** The compose files pin a release series
(`drumsergio/cashpilot:2.10`), so `docker compose pull` and the in-app
**Update** button keep a 2.x install on 2.x. The update card still tells you
that 3.0.0 exists. Moving to 3.0 means taking the new compose file or
changing the tags.

**What breaks if you do nothing.** Nothing, while the UI and every worker stay
on 2.x. The risk is a worker that reaches 3.0 before the UI. A 3.0 worker
replaces a running container only when the UI confirms which container it
replaces, and a 2.x UI cannot do that. So it refuses every redeploy, settings
change, rename and proxied rebuild of a container that already runs. It also
refuses the Start of a proxied copy made before 3.0 when that Start must move
the copy into a new tunnel. Such a copy has no saved container ID yet. It
stays down, also when the traffic cap reset would start it again. The 2.x UI
shows the worker's answer: "This worker runs CashPilotClub v3.0.x and replaces an
existing container only when the UI confirms which container it replaces, and
this UI is too old to do that. Update the UI, then redeploy. Nothing was
changed." The worker names its exact version where this quote has 3.0.x.
For a Start, the answer ends in "then Start the copy again". The
Fleet page marks that worker in amber, because it is on another release
series.

The other order works. A 3.0 UI still deploys to a 2.10 worker: it reads the
running containers itself and asks you to approve a replacement.

**What to do.**

1. Back up the dashboard's `/data` and your node identities (see the top of
   this file). [Backing up and restoring](https://geiserx.github.io/CashPilot/backup-restore/#backup) and
   [Backing up node identities](https://geiserx.github.io/CashPilot/backup/) have the steps.
2. On the UI host, keep a copy of your current compose file. You need it to
   roll back. Run the line for the file you use:

   ```sh
   # The dashboard and its worker on one host:
   cp docker-compose.yml docker-compose.2.10.yml
   # A dashboard with remote workers:
   cp docker-compose.fleet.yml docker-compose.fleet.2.10.yml
   ```

   Then replace the file with the 3.0 one of the same name:

   ```sh
   curl -fsSLO https://raw.githubusercontent.com/GeiserX/CashPilot/v3.0.1/docker-compose.yml
   ```

   Replace `v3.0.1` with the newest 3.0 release
   (https://github.com/GeiserX/CashPilot/releases), and the file name with
   the one you use. Carry over your own changes, such as container names,
   mounts or ports, and keep your `.env`. Or keep your file and change every
   `drumsergio/cashpilot:2.10` and `drumsergio/cashpilot-worker:2.10` tag to
   `3.0`. If you set the read-only key or metrics in `.env`, also add the
   lines from
   [After 3.0.1](#after-301-the-read-only-key-and-metrics-work-from-env).
   Then recreate the containers:

   ```sh
   # With docker-compose.yml:
   docker compose up -d --force-recreate
   # With docker-compose.fleet.yml:
   docker compose -f docker-compose.fleet.yml up -d --force-recreate
   ```

   Both files also run a worker on the UI host, so that worker is now on 3.0.
3. Do the same on every worker host, with `docker-compose.worker.yml`. Keep a
   copy first:

   ```sh
   cp docker-compose.worker.yml docker-compose.worker.2.10.yml
   ```

   Then take the 3.0 file or change the tag, carry over your changes and
   keep your `.env`. Then run:

   ```sh
   docker compose -f docker-compose.worker.yml up -d --force-recreate
   ```

   If you saved the worker file as `docker-compose.yml`, use that name in
   these commands and leave out `-f`.

On Unraid, an app that follows `:latest` or `:3` takes 3.0 at its next update.
Follow `:3`, not `:latest`: see
[Unraid: follow `:3`, not `:latest`](#unraid-follow-3-not-latest). Update the UI
app first, then the worker app. If Watchtower or a similar tool updates your
containers, keep the same order.

Then read the parts below that apply to you. Each one has the details and the
commands:

- A worker behind the socket proxy needs the new proxy policy before it
  deploys a service that uses a GPU.
- A service that sets an `NVIDIA_` variable is refused until you remove it.
- A proxied copy made before 3.0 asks you once to approve its containers.
- Scripts must confirm in a second call before a route replaces a running
  container. These routes ask: deploy, rename, device ID change, import-draft
  deploy, adding a proxied copy that already runs, and the worker command
  deploy. A proxied copy's Start may also ask for its containers and a
  `group_approval` in return.

### Take the new proxy policy before you deploy a service that uses a GPU

**Affects you if** your worker runs behind `cashpilot-socket-proxy` and you
want to deploy a catalog service that uses a GPU ([GPU grant](https://geiserx.github.io/CashPilot/gpu/)).
Nothing else changes: every other service deploys as before.

The proxy's policy now lets the worker pass in an NVIDIA GPU request and the
render nodes `/dev/dri/renderD128` to `renderD135` and `/dev/kfd`. Until your
compose file carries that policy, the worker refuses a GPU service's deploy
and names the fix. Its status page and the dashboard's update card say the
policy is out of date.

**What to do.** Run the command the worker's status page shows. It reads
`docker-compose.yml` and writes `docker-compose.new.yml`, which differs only in
the policy block and its `CASHPILOT_PROXY_POLICY` fingerprint lines. If your
file has another name, such as `docker-compose.worker.yml` on a worker-only
server or `docker-compose.fleet.yml` on a fleet host, write that name in place
of `docker-compose.yml` in the command. If the command fails or
`docker-compose.new.yml` is empty, stop and keep your file. Otherwise check the
diff, move `docker-compose.new.yml` over the file you read, then run
`docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker`
with the same `-f` and `--env-file` options you started CashPilotClub with. Without
its settings file, Compose gives the proxy no bind-mount entries. Or take this
release's compose file.

### The GPU lines in the worker's compose file are gone

**Affects you if** you uncommented the GPU lines of the worker in
`docker-compose.yml` or `docker-compose.fleet.yml` (`devices: /dev/dri`,
`gpus: all` or the `nvidia` reservation). The 3.0 files no longer have them. The worker now reads the GPUs
from sysfs, and it gives a GPU only to a catalog service that declares one.

**What to do.** Nothing is required. You can remove those lines.

### A custom service that sets `NVIDIA_` variables

**Affects you if** a service you deploy sets an environment variable that
starts with `NVIDIA_`, or a custom service uses an NVIDIA GPU.

- The worker refuses a deploy with any `NVIDIA_` variable (HTTP 403). Saving a
  custom service with one is refused too (HTTP 400).
- The worker sets `NVIDIA_VISIBLE_DEVICES=void` on every container it creates
  without an NVIDIA grant. On a host whose default Docker runtime is `nvidia`,
  such a container loses the GPU on its next deploy
  ([who gets a GPU](https://geiserx.github.io/CashPilot/gpu/#who-gets-a-gpu)).

**What to do.** Remove the `NVIDIA_` variables from the service before you
redeploy it. Run a GPU workload that the catalog does not grant outside
CashPilotClub, or ask for a catalog entry.

### API scripts and cashpilot-mcp: a replacement asks for confirmation

**Affects you if** a script or an AI agent calls the CashPilotClub API, or you use
[cashpilot-mcp](https://github.com/GeiserX/cashpilot-mcp).

- No owner route replaces a running container in one call any more. These
  routes now need a confirmation:
  - `POST /api/deploy/{slug}`, for a redeploy or a change in the number of
    copies (a change in copies redeploys copy 1 first)
  - `POST /api/deploy/{slug}/device-names/copies`, the rename of proxied
    copies
  - `POST /api/identities/{id}/change`, a device ID change
  - `POST /api/import/drafts/{slug}/deploy`, the deploy of an import draft
  - `POST /api/proxies/{proxy_id}/copies`, when the copy already runs
  - `POST /api/workers/{worker_id}/command` with `"command": "deploy"`, when
    the service already runs on that worker
- Every 409 below puts its fields under `detail`, not at the top level of
  the body. Read `body["detail"]["error"]`, not `body["error"]`.
- A call that does not confirm gets HTTP 409. The error is
  `deploy_target_changed` for a 3.0 worker, and `confirm_deploy_targets` for a
  joined Desktop or a 2.x worker. Handle both. `deploy_target_changed` also
  carries `detail.current_container`.
- To confirm, send the call with `"replace_existing": true`. The answer is
  HTTP 409 with a body like this:

  ```json
  {
    "detail": {
      "error": "confirm_deploy_targets",
      "message": "Replace these containers ...",
      "expected_containers": {"1": "<container id>"}
    }
  }
  ```

  Show `message` to the owner. The keys of `expected_containers` are copy
  numbers as strings, or `p<proxy id>` for a proxied copy. Each value is that
  copy's container ID, or `none` when the worker found no container. A 3.0
  worker gives full IDs, and a 2.x worker short ones. Send the same call again
  with `"replace_existing": true` and `"expected_containers"` set to
  `detail.expected_containers`, unchanged. A 3.0 worker replaces only those
  containers. A 2.x worker or a joined Desktop does not check the IDs itself.
  The UI reads its containers again just before it sends the deploy, and
  refuses when an ID changed. A container that changes after that read can
  still be replaced. Update 2.x workers to 3.0 to close that gap. No Desktop
  release closes it yet. The import-draft route takes no
  `replace_existing`. It replaces a running container only when the call
  sends `expected_containers`.
- Adding a proxied copy that already runs takes no `replace_existing`
  either. The answer is HTTP 409 `confirm_deploy_targets` with
  `expected_containers` keyed `p<proxy_id>`. Send the same call again with
  that object.
- The worker command deploy reads `expected_container` from its `spec`: the
  container ID it may replace, or `"none"`, which is the default. When the
  service already runs, the answer is HTTP 409 `deploy_target_changed` with
  `current_container`. Send the deploy again with that ID as
  `spec.expected_container`.
- The Start of a proxied copy
  (`POST /api/proxies/{proxy_id}/copies/{worker_id}/{slug}/start`) can answer
  HTTP 409 with `"error": "confirm_proxy_start_targets"`,
  `expected_containers` and `group_approval`. Send the Start again with both
  fields as you got them.
- `GET /api/workers` returns `watts` as a number or `null`. Before 3.0 it was a
  string, empty when not set. Each worker also has a new `unmetered` field.
- `GET /api/earnings/breakdown` keeps 12 decimals instead of 4.

**What to do.** Use cashpilot-mcp 0.4.1 or later: older versions cannot
redeploy a running service. Add the confirmation step to your scripts.

### A proxied copy may ask you to approve its containers once

**Affects you if** you run copies through a proxy (Proxies on the Fleet page).

The worker now saves the full container ID of each proxied copy when it
deploys or moves it. It replaces a copy only if that copy still has the saved
ID. Copies made before this release have no saved ID yet.

- The first Start that must move such a copy into a new tunnel asks you to
  approve the containers. Approve them once. After that the ID is saved.
- A copy the traffic cap stopped is not started again by itself if it needs
  this approval. A Fleet alert says so. Press Start for the copy on the Fleet
  page.
- Automatic recovery of a tunnel skips such copies and shows a "skipped
  recovery" alert. Stop the copy, then Start it on the Fleet page.
- A worker on 2.5 or older made tunnels that Docker restarts by itself.
  Upgrade that worker to 2.10.2 first, so it replaces them for you.
- A worker older than 2.2.0 ran each copy with a tunnel of its own. A 3.0
  worker no longer moves these pairs into the proxy's shared tunnel when it
  starts. They keep running as they are. A pair moves on the next Start of
  its copy, after you approve its containers. Or upgrade that worker to 2.10.2
  first, which moves them when it starts.

A worker before this release that stopped in the middle of a move can leave a
container named `cashpilot-<service>-p<N>-moving` or `-next`. The worker no
longer settles these by itself, and Start for that copy is refused. Settle it
by hand on that box:

1. If `cashpilot-<service>-p<N>` exists, the move finished. Run
   `docker rm cashpilot-<service>-p<N>-moving` (or `-next`).
2. If it does not exist and the `-moving` container exists, run
   `docker rm cashpilot-<service>-p<N>-next` (if it exists), then
   `docker rename cashpilot-<service>-p<N>-moving cashpilot-<service>-p<N>`.
3. If only the `-next` container exists, do not remove it. Run
   `docker rename cashpilot-<service>-p<N>-next cashpilot-<service>-p<N>`.

Leave out `-v`, so the copy's volumes stay. Then press Start for the copy on
the Fleet page.

### Companion apps

**Affects you if** you use CashPilotClub Desktop, cashpilot-mcp, the Android app or
the Home Assistant integration with this server.

- **[CashPilotClub Desktop](https://github.com/GeiserX/CashPilot-Desktop) 2.0.0 or
  later** takes server commands (deploy, stop, start) from a 3.0 server. It offers its command address only to a server that
  says it can command a Desktop safely, and 3.0 is the first such release.
  Under a 2.x server, Desktop 2.0 only reports what runs on it. Desktop 1.7.0
  under a 3.0 server also only reports.
- After an upgrade from Desktop 1.x, server commands start off. Turn them on
  in the Desktop's dashboard if you want this server to command it.
- Desktop does not update itself. Download it from its
  [releases page](https://github.com/GeiserX/CashPilot-Desktop/releases).
  From 4.0, Desktop ships in the
  [CashPilotClub release](https://github.com/GeiserX/CashPilot/releases) instead:
  see "CashPilotClub Desktop moves into this release" under 4.0.
- **[cashpilot-mcp](https://github.com/GeiserX/cashpilot-mcp) 0.4.1 or later**
  is needed to redeploy a running service, because it sends the confirmation
  that 3.0 asks for.
- CashPilotClub Desktop 2.0 has its own upgrade steps. Its pairing moves to a new
  file once, so a later downgrade to 1.x needs a new join. When the server
  refuses its key (HTTP 401), you must join again by hand. It also refuses
  `NVIDIA_` variables, so a 1.x custom service that sets one cannot be
  redeployed until you remove them.
- The [Android app](https://github.com/GeiserX/CashPilot-android) and the Home
  Assistant integration talk to 3.0 as they did to 2.x. They need no update.
  Home Assistant shows every balance in USD with 2 decimals, so a coin balance
  from a mining pool shows wrong there (0.0006 XMR shows as 0.00). Read coin
  balances in CashPilotClub.

**What to do.** Upgrade this server to 3.0 before you upgrade a Desktop to
2.0. Update cashpilot-mcp to 0.4.1.

### Rolling back

3.0 adds one table to the database and changes no other, so 2.10.2 opens the
same database. Move the UI and every worker back together. 2.10.2 has no
Mining catalog, so remove the mining services you deployed on 3.0 before you
go back. A container that got a GPU on 3.0 keeps it on 2.10.2 until something
redeploys it.

On each host, put back the 2.10 compose file you kept in step 2 or 3, then
recreate the containers. Run the lines for the file that host uses:

```sh
# The dashboard and its worker on one host:
cp docker-compose.2.10.yml docker-compose.yml
docker compose up -d --force-recreate
# A dashboard with remote workers:
cp docker-compose.fleet.2.10.yml docker-compose.fleet.yml
docker compose -f docker-compose.fleet.yml up -d --force-recreate
# A worker host:
cp docker-compose.worker.2.10.yml docker-compose.worker.yml
docker compose -f docker-compose.worker.yml up -d --force-recreate
```

If you did not keep it, download the 2.10 file under the name of the copy, so
it does not overwrite your current file:

```sh
curl -fsSL -o docker-compose.2.10.yml https://raw.githubusercontent.com/GeiserX/CashPilot/v2.10.2/docker-compose.yml
```

For the fleet or worker file, put its name in the URL and in the copy name, as
in the lines above. Carry over your own changes from your current file into the
copy. Then run the lines above for that host.

If you only changed the tags, change them back to `2.10`. If you also took the
3.0 proxy policy, the 2.10 worker may report that its proxy policy is out of
date. Then put back the 2.10 file, or run the policy command shown under
**Settings**, **About and updates**.

On Unraid, edit each app and set **Repository** to
`drumsergio/cashpilot:2.10` and `drumsergio/cashpilot-worker:2.10`, then
**Apply**. Change both apps. While these tags stay, an update keeps them on
2.10. Set them back to `:3` when you are ready to return to 3.0.

---

## After 2.3.0: the fleet key no longer reads the dashboard, and `/data` closes to other users

**Affects you if** a dashboard tile, widget or script calls the CashPilotClub API
with the shared fleet key (`CASHPILOT_API_KEY`), or if something other than
CashPilotClub reads its `/data` folder.

- The fleet key only enrolls workers. Every dashboard API route now answers it
  with 403 "The fleet key only enrolls workers". Workers, CashPilotClub Desktop and
  the Android app are not affected: they only send heartbeats and earnings
  imports, which still take it.
- The UI and the worker now create their files for their own user alone
  (`umask 077`), and an image started as root sets `/data` to `700`. A sidecar,
  backup job or file share that reads `/data` as another user loses access.

**What to do.**

1. For a tile, widget or script: set `CASHPILOT_READONLY_API_KEY` on the UI,
   `docker compose up -d`, and give that key to the tile instead
   ([Heimdall tile](https://github.com/GeiserX/CashPilot/blob/main/contrib/heimdall/README.md#which-key-to-use)).
2. For anything else that reads `/data`: run it as the image's user (uid 1000)
   or as root.

---

## After 2.0.6: redeploy Mysterium once to move it off the host network

**Affects you if** you run Mysterium through CashPilotClub. Through 2.0.6 the node
ran on the host's network with `NET_ADMIN`, so a compromised node or a
malicious image update could rewrite the host's firewall, the LAN fence
included, and reach your LAN, your tailnet and every other container. Later
releases run it in its own network namespace on `cashpilot-isolated`, behind
the fence, and the worker starts it only once the fence is in place
([Mysterium on the fenced bridge](https://geiserx.github.io/CashPilot/isolation/#mysterium-on-the-fenced-bridge)).

A running node keeps running until you redeploy it, in any isolation mode:
the upgraded worker does not stop, start or change it. Redeploy it once to
move it behind the fence. Until then the Fleet page shows it under its worker
with a **Redeploy MystNodes to move behind the fence** button (or, with
isolation off, says to switch it on first), the dashboard lists it under
drift, and **Check isolation** fails on it.

**What to do, in this order.**

1. Upgrade the UI **and the worker that runs Mysterium**. The dashboard refuses
   to redeploy Mysterium onto an older worker.
2. Switch isolation on in Fleet: if the Fleet page offers **Turn on
   isolation**, press it. A worker with `CASHPILOT_ISOLATION=off` needs it set
   to `auto` and a restart. In `off` or `legacy` mode, and on Podman, the
   worker refuses to redeploy Mysterium, since on Docker's default bridge the
   other earners could reach its WebUI; the running node is left as it is. On
   your own network (`CASHPILOT_CONTAINER_NETWORK`) it runs under your rules.
3. Move the UDP range below 32768 first: set `UDP_PORTS` to a
   free range below 32768 other than the default, such as `23100:23129`,
   and change the router forward to match. A value equal to the default
   (`23000:23029`) reads as a field left as it was, so the range on record
   would stay; to take the default itself, remove the service from that
   machine (its data volume stays) and deploy again.
   Or keep the range and reserve it on the host instead, with no router
   change. First read `sysctl net.ipv4.ip_local_reserved_ports`: if it lists
   ranges, add yours (with a dash) to them, comma-separated, and use the whole
   list in both places, or the write drops them. Then run
   `sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100` and put the
   line `net.ipv4.ip_local_reserved_ports = 56000-56100` in
   `/etc/sysctl.d/90-mysterium-ports.conf` so it survives a reboot. It stops automatic picks only; a
   program that binds one of the ports by number still fails the start. The worker cannot see the host's
   reservation, so Fleet keeps warning about the range; once it is reserved,
   redeploy anyway.
   The worker publishes the range 1:1 through Docker, and a node's range on
   record (`56000:56100` through 2.0.6, `56000:56029` in 2.0.7 and 2.1.0) sits in
   Linux's ephemeral range, 32768-60999, where any program on the host can
   hold a port for a moment. One taken port fails the whole start. The
   worker then puts the old node back and names the port, so nothing is
   lost, but the node does not move. A node that keeps its old range still
   works while no host program holds one of its ports. 30 ports also save
   about 175 MB of memory in Docker's port proxy against 101. UPnP no longer
   works for the node, so forward the range by hand if you relied on it.
4. Redeploy Mysterium once from the dashboard. It keeps its data volume or
   data folder, so it keeps its identity and its earnings: the worker reads
   the identity from the running node before it removes it, compares it with
   the new one's, and stops the new node if they differ. That needs both
   reads, so back up the keystore first anyway
   ([Backing up node identities](https://geiserx.github.io/CashPilot/backup/)) and check the identity after
   (`docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`).

**If you reach the WebUI through a reverse proxy.** `UI_ADDRESS` is now the
host addresses port 4449 is published on. A Docker network gateway in it is
published as before. A LAN address is published too, but a host `INPUT` rule
no longer restricts it, since published ports go through Docker's forwarding:
use a `DOCKER-USER` rule or keep the proxy on the same machine.

**If the worker runs gVisor by default** (`CASHPILOT_CONTAINER_RUNTIME=runsc`):
nothing to do. Mysterium's catalog entry requires `runc` and wins over it.

**To go back** to 2.0.6, a redeploy is not enough: 2.0.6 keeps the network on
record, so the node would stay on the bridge with its WebUI listening only
inside its own namespace. Remove Mysterium from 2.0.6's dashboard, keeping its
data volume (the default), then deploy it again: a fresh deploy uses 2.0.6's
catalog, host network and UDP range included, on the same data volume or
folder. Back it up first, as for the redeploy.

---

## 2.0: change the image tags

### What changed in 2.0

CashPilotClub 2.0 adds no big feature of its own. It closes a run of releases,
1.62 to 1.73, that changed what the worker can do on your host, how far an
earner can reach into your network, and how many IPs one box can earn on.
Several of those releases need a step from you when you upgrade, so they get a
major version together.

#### Why upgrade

What an older install leaves open, by version:

- **1.70 and older:** the worker holds the raw Docker socket. Whoever takes
  over the worker is root on your host.
- **1.72 and older,** with the dashboard and a worker on one host: a
  compromised worker can read `.fernet_key` and decrypt every provider login
  you stored.
- **Anything deployed before 1.70:** earners carrying strangers' traffic can
  reach your LAN, your router and your other machines, until you turn the
  fence on.

2.0 closes all three. It also carries the fixes since 1.73: the in-app update
works behind the socket proxy, identity backups you confirmed stay confirmed
through the migration, earners from the old pre-worker deploy path stay
visible after it, Podman workers can deploy, and traffic caps on proxies
recover after a box was offline. Releases are cut from one branch, so every
fix from now on ships in 2.x and the `1.73` tag gets no more patches.

#### Security

##### The worker no longer holds the Docker socket

Whoever holds the Docker socket is root on the host. In the shipped compose
files the socket now sits with a socket proxy,
[sockguard](https://github.com/CodesWhat/sockguard) 2.4.6, pinned by digest.
The worker talks to Docker only through it. The proxy reads every request,
including its JSON body, and refuses:

- every Docker API call the worker does not make (swarm, secrets, plugins,
  builds, exec of arbitrary commands, image push, and more);
- privileged containers, host PID, IPC and user namespaces, unconfined seccomp
  or AppArmor;
- binds of `/`, of the socket, or of any host folder you did not list;
- any added capability other than `NET_ADMIN`, `NET_RAW`, `SETUID` and
  `SETGID`, any device other than `/dev/net/tun`, and any runtime other than
  `runc` and gVisor.

A CI job opens a pull request when sockguard ships a new release, so the pin
does not go stale.
[Docker socket proxy](https://geiserx.github.io/CashPilot/security-defaults/#docker-socket-proxy) has the
full list.

##### Owner isolation keeps a compromised worker out of the dashboard

The proxy labels every container, volume and network the worker creates with
`cashpilot.deployed-by=worker`, and refuses the worker everything without that
label. On a host that runs the dashboard and a worker together, a compromised
worker can no longer read the dashboard's `/data`. That folder holds
`.fernet_key`, the key that decrypts every login CashPilotClub stores. Nor can it
read the keys in the dashboard container's environment. It cannot touch
containers you started by hand either.

It is not yet a full root boundary. If you set `CASHPILOT_COMPOSE_DIR` or
`CASHPILOT_PROXY_BIND_MOUNTS`, a symlink planted in one of those folders can
still reach the host's root, until sockguard can check binds for symlinks.
Leave both unset and that path is closed.
[Owner isolation](https://geiserx.github.io/CashPilot/security-defaults/#docker-socket-proxy) lists what a
compromised worker can still do.

##### Earners are fenced off your LAN

On a new install the worker puts bridge-networked earners on their own Docker
network and writes one firewall table that drops traffic from them to:

- private ranges (`10/8`, `172.16/12`, `192.168/16`);
- `100.64/10`, which covers carrier-grade NAT and your tailnet;
- `169.254/16`, cloud metadata;
- the host itself, any subnet directly attached to it, and your home's own
  public IP, which most routers would loop back into the LAN.

An upgraded install turns it on with **Turn on isolation** on the Fleet page,
and **Check isolation** starts two short-lived containers to test that it holds.

Limits: through 2.0.6 Mysterium ran on host networking and was not covered by
the fence; later releases move it onto the fenced bridge in its own network
namespace on its next redeploy, and run it only with isolation on or on your
own network
([Mysterium on the fenced bridge](https://geiserx.github.io/CashPilot/isolation/#mysterium-on-the-fenced-bridge)).
A second WAN or extra public IPs are not dropped. Docker Desktop, rootless
Docker, and Unraid are not tested yet. On Podman the fence is not available
yet: a worker there deploys on Podman's default network and the Fleet page says
so. [Network isolation](https://geiserx.github.io/CashPilot/isolation/#lan-isolation-by-default) has the
details, and [Test your isolation](https://geiserx.github.io/CashPilot/isolation-check/) has the checks by
platform.

##### gVisor where it works

If your Docker daemon has gVisor's `runsc` runtime, `CASHPILOT_CONTAINER_RUNTIME`
puts the bridge-networked earners in it, with exceptions per service. We
measured about a fifth less peak throughput and six to nine times the CPU per
byte moved. It does not run on stock Unraid.
[gVisor, optional](https://geiserx.github.io/CashPilot/home-network-security/#7-gvisor-optional) has the
numbers and the install steps.

##### Node identities are backed up before you can lose them

Some earners keep state that has no copy anywhere else: a Mysterium keystore,
a Storj identity. CashPilotClub refuses to delete those volumes unless you ask for
it explicitly. The Payouts page lists them under **Back these up**, one line
per box, with an encrypted **Download backup** button. A box that has been
backed up asks again when its volume changes or after six months.
[Backing up node identities](https://geiserx.github.io/CashPilot/backup/) explains how.

#### Proxied copies: earn on more than one IP

Providers count devices per public IP, so a second copy of an earner on the
same box usually earns nothing. A proxied copy is an extra copy of a deployed
service that leaves through a proxy instead, so one box earns on its own IP plus
one IP per proxy.

- Three kinds of proxy: SOCKS5, HTTP CONNECT, or a Tailscale exit node on
  another connection you own.
- **Test** starts a throwaway tunnel, shows the exit IP and country, and passes
  only when that IP is public and, when the worker knows its own public IP, is
  not the box's own.
- It fails closed. The earner has no network of its own. It shares the
  namespace of a tunnel container whose firewall drops every packet that does
  not go through the proxy. The earner starts only after the tunnel has seen an
  exit IP within 45 seconds. If the proxy dies, the copy stops earning
  and nothing leaks out of your own IP. `scripts/proxy_leak_test.sh` checks
  this against a real Docker daemon.
- An optional traffic cap per proxy, in GB, stops its copies at a threshold
  (90% of the cap by default) and starts them again on the reset day.

Limits: services that need host networking, published ports, volumes, devices
or extra network capabilities cannot run through a proxy. That rules out
Mysterium, Bitping and Storj. Neither can a service whose terms forbid proxies.
UDP goes out only through a Tailscale exit node, never through SOCKS5 or HTTP
CONNECT. [Proxied copies](https://geiserx.github.io/CashPilot/proxies/) covers setup and DNS.

#### Also new since 1.62

- **Provider ratings.** Every provider gets a letter grade from the same ten
  questions, each answer backed by a source you can open. At 2.0.0 none of the
  graded providers earned an A or a B. [Provider ratings](https://geiserx.github.io/CashPilot/ratings/)
- **Activity.** Off by default. Once you turn it on, it shows what each earner
  does on the network: connections, ports, networks, countries, and alerts for
  mail ports and attempts on your LAN. It reads socket tables only, never
  traffic. [Activity](https://geiserx.github.io/CashPilot/activity/)
- **Custom services.** Run any image the catalog lacks, by name and tag, with
  the catalog's restrictions. [Custom services](https://geiserx.github.io/CashPilot/custom-services/)
- **Import from another tool.** Bring your logins over from money4band,
  CashFactory or InternetIncome, and review them before saving.
  [Moving from money4band](https://geiserx.github.io/CashPilot/migrate/money4band/)
- **Payouts.** The Payouts page lists each service, the boxes it runs on and
  the address it pays to. A balance drop is offered as a payout for you to
  confirm. The [service guides](https://geiserx.github.io/CashPilot/guides/) give each minimum payout,
  and several say what a first cash-out asks for, such as a one-time
  registration link or a phone check by SMS.
- **App stores.** Install from Unraid Community Applications or TrueNAS SCALE.
  CasaOS and Runtipi packages are in this repository and run the socket proxy.
  [App stores](https://geiserx.github.io/CashPilot/app-stores/)
- **Catalog.** At 2.0.0 the catalog held 40 active services and 1 in beta: 17
  ran in Docker, 24 were tracked, and 15 had a balance collector.
  [How CashPilotClub compares](https://geiserx.github.io/CashPilot/comparison/) sets today's catalog against
  five other stacks, every cell sourced.

#### Companion apps in 2.0

- **[CashPilotClub Desktop 1.0](https://github.com/GeiserX/CashPilot-Desktop)**
  runs the same catalog as an app for macOS (Apple Silicon), Windows and
  Linux. It works as a full dashboard or as a worker that joins this one, and
  pins every service image by digest.
- **[CashPilotClub for Android 1.0](https://github.com/GeiserX/CashPilot-android)**
  reports a phone's earning apps to the
  [Fleet page](https://geiserx.github.io/CashPilot/fleet/#fleet-dashboard) next to your servers. It ships
  from GitHub releases and is waiting for review on
  [F-Droid](https://gitlab.com/fdroid/fdroiddata/-/merge_requests/56196).

### Upgrade from 1.x

**Affects everyone on 1.x.** The compose files pin a release series
(`drumsergio/cashpilot:1.73`), so `docker compose pull` and the in-app
**Update** button never move a 1.x install to 2.0. Moving to 2.0 means taking
the new compose file or changing the tags.

Beyond the fixes since 1.73, 2.0 changes nothing of its own, and it uses the
same database. It is the major version for the releases below, several of
which need a step from you: the socket proxy, owner isolation and its one-shot
migration, and LAN isolation for upgraded installs.

**What to do.** Follow the three steps below on each host. Coming from before
1.73, also follow the sections below for your version.

**Unraid.** Back up your data and node identities in step 1 below. Then update
`cashpilot` and `cashpilot-worker`, in that order, from the **Docker** tab. Skip
Compose steps 2 and 3 and follow the Unraid steps in
[App stores](https://geiserx.github.io/CashPilot/app-stores/#unraid-community-applications).

#### 1. Back up first

- **The dashboard's `/data`.** `cashpilot.db` holds your earnings history and
  `.fernet_key` decrypts every stored login. Without that key the logins
  cannot be recovered. [Backing up and restoring](https://geiserx.github.io/CashPilot/backup-restore/#backup)
  has a script that copies both without stopping the container, and the
  commands to check the copy.
- **Node identities.** On the Payouts page, use **Download backup** for every
  box listed under **Back these up**. A Mysterium keystore or a Storj identity
  has no other copy. [Backing up node identities](https://geiserx.github.io/CashPilot/backup/)

The migration below keeps its own copy of every volume it touches, but a
backup you hold is the one that survives a lost disk.

#### 2. Take the 2.0 compose file

On each host, first keep a copy of your current compose file, for example
`cp docker-compose.yml docker-compose.1.x.yml`. Rolling back needs it. Then
replace your compose file with the 2.0 one:
`docker-compose.yml` where the dashboard runs, `docker-compose.fleet.yml` for a
dashboard with remote workers, or `docker-compose.worker.yml` on a worker-only
host. Carry over your own changes and keep your `.env`. If you keep your old
file, it must already have the `cashpilot-socket-proxy` and
`cashpilot-migrate` services; then change every `drumsergio/cashpilot:1.x` and
`drumsergio/cashpilot-worker:1.x` tag to `2.0`.

If your worker still mounts `/var/run/docker.sock`, the new file is what moves
the socket to the proxy. Set `CASHPILOT_COMPOSE_DIR=/folder/with/the/compose/file`
in `.env` if you want the in-app update, which opens the symlink path
described above. On a GPU host, read
[the socket proxy section](#docker-socket-proxy-take-the-new-compose-file-once)
first: the proxy refuses to recreate a CashPilotClub service with a GPU.

#### 3. Start it

```sh
docker compose up -d --force-recreate
```

Add `-f` and your file name if it is not `docker-compose.yml`. Do the
dashboard host first, then every worker host. The dashboard and every worker
should run the same version.

#### What the one-shot migrator does

On an install from before 1.73, `cashpilot-migrate` runs once, before the
socket proxy starts. Docker cannot add a label to an existing volume or
network, so it moves your data onto labelled ones:

- each volume of an earner the worker started is copied to a backup named
  `<volume>-pre-isolation`, checked by digest, recreated with the label,
  filled back from the backup and checked again. The earner is then recreated
  as it was. A Mysterium identity keeps its address;
- the worker's own volumes are copied into new ones named
  `cashpilot_worker_data_owned` and, where the dashboard runs too,
  `cashpilot_fleet_owned`;
- the `cashpilot-isolated` network is rebuilt with the label, with its earners
  put back on it.

It deletes nothing. It can take a few minutes on a node with a large volume.
If it stops halfway, after a reboot or a kill, run the same command again and
it finishes from where it stopped. If it already ran on 1.73, it finds nothing
to do and exits.

#### What you see when it is done

- `docker logs cashpilot-migrate` ends with *Migration complete: everything the
  worker uses carries cashpilot.deployed-by=worker.* A run that had to leave
  something alone ends with *Migration done, with N thing(s) left as they
  were*, and the lines above it say what and why.
- The worker's status page says *Docker access: socket proxy*.
- The dashboard shows every earner running, the Fleet page shows each worker on
  2.0, and a Mysterium node shows the same address as before.

Two things work differently afterwards:

- On the host where the dashboard and a worker run together, the in-app update
  updates the worker only. Update the dashboard with
  `docker compose pull && docker compose up -d`.
- Earners you started by hand, or from a compose file CashPilotClub exported, no
  longer show in the dashboard. They keep running and earning.

If you came from 1.69 or older, your earners are still on Docker's default
bridge. Press **Turn on isolation** on each worker's row on the Fleet page,
then **Check isolation**.

Once everything has run well for a while, remove what the migration left
behind.
[The owner isolation section](#owner-isolation-take-the-compose-file-again-two-features-change-on-the-uis-host)
lists each leftover and the commands.

#### Rolling back from 2.0

2.0 uses the same database schema as every release since 1.67. To go back to
1.73, set the tags back to `1.73` and run `docker compose up -d`.

To go back further, put back the copy of your old compose file you kept in
step 2, for example `cp docker-compose.1.x.yml docker-compose.yml`, and run
`docker compose up -d`. Use your own file names, and add
`-f docker-compose.fleet.yml` or `-f docker-compose.worker.yml` where you use
those files. The migration copies and never deletes, so your old
worker volumes and each `<volume>-pre-isolation` backup are still there,
unless you removed them. That is why you keep them for a while. A compose file
from before the socket proxy leaves the proxy running: remove it with
`docker rm -f cashpilot-socket-proxy`. Going back past 1.67, restore the
`/data` backup you took as well.

> **The old volumes hold the data from the day you migrated.** On 2.0 the
> worker writes to `cashpilot_worker_data_owned`, and on its host the dashboard to
> `cashpilot_fleet_owned`. The old compose file mounts `cashpilot_worker_data`
> and `cashpilot_fleet` again, so everything written on 2.0 is missing there.
> The newest data stays in the `_owned` volumes until you remove them.

---

## Socket proxy on sockguard 2.4.7: take the new proxy line

**Affects you if** your worker runs behind `cashpilot-socket-proxy`. sockguard
2.4.7 is built with Go 1.27.4, which fixes a crash in Go's HTTP server
(GO-2026-6859 / CVE-2026-97054). The proxy serves HTTP over the socket, so
2.4.6 and older carry that crash. Your compose file pins the proxy image, so
pulling new CashPilotClub images, or an in-app update, leaves the old proxy
running.

**What to do**, on every host that runs a worker:

1. In your compose file, set the proxy's image to
   `codeswhat/sockguard:2.4.7@sha256:8d985328da6b62a0909656e8c584791d356b5e869f0988deeaef4c08e4cc23da`,
   or take the compose file of this release.
2. Run `docker compose up -d cashpilot-socket-proxy` (with `-f` and your file
   if it is not `docker-compose.yml`), then check with
   `docker inspect -f '{{.Config.Image}}' cashpilot-socket-proxy`.

## Socket proxy on sockguard 2.4.6: take the new proxy line

**Affects you if** your worker runs behind `cashpilot-socket-proxy`. sockguard
2.4.5 panics when it decodes a malformed zstd frame (GO-2026-6865 /
CVE-2026-116591); 2.4.6 fixes it. Your compose file pins the proxy image, so
pulling new CashPilotClub images, or an in-app update, leaves 2.4.5 running.

**What to do**, on every host that runs a worker:

1. In your compose file, set the proxy's image to
   `codeswhat/sockguard:2.4.6@sha256:9a7142d9f8254e7fde7543e046eff920463f5df27b36d959915b44fb4878d06f`,
   or take the compose file of this release.
2. Run `docker compose up -d cashpilot-socket-proxy` (with `-f` and your file
   if it is not `docker-compose.yml`), then check with
   `docker inspect -f '{{.Config.Image}}' cashpilot-socket-proxy`.

---

## Owner isolation: take the compose file again; two features change on the UI's host

**Affects you if** your worker runs behind `cashpilot-socket-proxy`. Until now
a compromised worker on the UI's host could read the UI's `/data`, including
`.fernet_key`, the key that decrypts every login CashPilotClub stores, and the
keys in the UI container's environment. The proxy now lets the worker reach
only the containers, volumes and networks it created
([what that closes](https://geiserx.github.io/CashPilot/security-defaults/#docker-socket-proxy)).

**What you lose.**

- **The in-app update no longer updates the dashboard** on the host where the
  UI and a worker run together. It updates the worker; the UI is not the
  worker's to recreate. Update the dashboard with
  `docker compose pull && docker compose up -d`. The update card says so.
  Worker-only hosts are not affected.
- **Earners you started yourself disappear from the worker**: one started by
  hand, or from a compose file CashPilotClub exported. The worker can no longer see
  them, so the dashboard stops listing them as external services. They keep
  running and earning; only CashPilotClub's view of them goes.

**What to do.**

1. Take the new compose file, the same way as in
   [the socket proxy section](#docker-socket-proxy-take-the-new-compose-file-once).
2. Run `docker compose up -d --force-recreate` (with `-f` and your file if it
   is not `docker-compose.yml`).

That runs `cashpilot-migrate` once, before the proxy starts. Docker cannot add a
label to an existing volume or network, so it moves your data onto labelled
ones:

- every volume of an earner the worker started is copied to a backup named
  `<volume>-pre-isolation`, checked, recreated with the label, filled back from
  the backup and checked again, and the earner is recreated as it was. A
  Mysterium identity keeps its address, and a backup you confirmed on the
  Payouts page stays confirmed (if you migrated with 1.73.0 or 1.73.1, the
  page shows those boxes as changed: confirm them again). Each backup carries the label
  `cashpilot.backup-of=<volume>`, and the log line
  *Backup … holds the data of …* says which earner it belonged to;
- the worker's own volumes are copied into new ones with `_owned` names
  (`cashpilot_worker_data_owned`, and `cashpilot_fleet_owned` where the UI runs
  too);
- `cashpilot-isolated` is rebuilt with the label and its earners put back.

It can take a few minutes on a node with a large volume. If it stops halfway (a
reboot, a kill), run the same command again: it finishes from where it stopped.
`docker logs cashpilot-migrate` shows what it did. A second run finds nothing to
do and exits.

A volume that a container you started also uses, or one with a custom driver,
is left as it was, with a warning in that log. The earner keeps running and
the worker still sees and controls it, but redeploying it (an update included)
is refused while it uses that volume. Move its data to a volume CashPilotClub
creates, or redeploy it on a new one.

**What is left behind, and how to remove it.** Nothing is deleted for you:

- each `<volume>-pre-isolation` backup (`docker volume ls --filter label=cashpilot.backup-of`);
- the old `cashpilot_worker_data` and `cashpilot_fleet` volumes, prefixed with
  your project name (`docker volume ls | grep -E 'cashpilot_(worker_data|fleet)$'`);
- `cashpilot-docker-api`, the old socket volume, which held only the socket;
- the folder `cashpilot-migrate-state` next to your compose file, the
  migration's record (root only; it holds each earner's settings, credentials
  included).

Once the dashboard shows every earner running and earning, and a Mysterium
node shows its old address, remove them from your compose folder. `<project>`
is your compose project name, usually the folder's name:

```sh
docker volume ls -q --filter label=cashpilot.backup-of | xargs -r docker volume rm
docker volume rm cashpilot-docker-api <project>_cashpilot_worker_data <project>_cashpilot_fleet \
  && sudo rm -rf cashpilot-migrate-state
```

The folder goes only once both old volumes are gone, which is what the `&&`
checks: while an old `cashpilot_worker_data` or `cashpilot_fleet` exists, the folder is what stops the next
`docker compose up` from copying it over the new one again.

---

## v1.72.1: take the compose file again if your worker runs behind the socket proxy

**Affects you if** you took the compose file of v1.71.0, v1.71.1 or v1.72.0,
the ones with `cashpilot-socket-proxy`. Their policy refused the Docker calls the
LAN fence makes to build and use its network. On a fresh install, every earner
on the bridge network was refused with an isolation error, and turning
isolation on from the Fleet page failed. Activity could not read a
host-network earner such as Mysterium either. Their stand-in for an unset bind
folder was also a path Docker could create, which a compromised worker could
use to reach the host's files.

**What to do.**

1. If you set `CASHPILOT_ISOLATION=off` to get past that error, remove it (or
   set it to `auto`) first, so the new worker starts with the fence.
2. Take the v1.72.1 compose file, the same way as in the next section.
3. Run `docker compose up -d --force-recreate`, with `-f` and the file you
   use if it is not `docker-compose.yml` (for example
   `docker compose -f docker-compose.worker.yml up -d --force-recreate` on a
   worker-only server). Without `--force-recreate`, Compose can keep the
   running proxy and its old policy.
4. If your earners already sit on the default bridge, turn isolation on from
   the Fleet page.

The worker's status page compares the policy fingerprint in the worker's own
settings with the one its image expects. It catches an old compose file, but
not a proxy that kept running with the old policy: `--force-recreate` is what
covers that.

## Docker socket proxy: take the new compose file once

**Affects you if** your worker runs from a compose file that mounts
`/var/run/docker.sock` into `cashpilot-worker`. Nothing breaks if you do
nothing: the in-app update and `docker compose pull && up -d` only pull new
images and keep your compose file, so the worker keeps the raw socket, which is
root on the host. The worker's status page says *Docker access: direct socket
(root on this host)*.

**What changed.** The shipped compose files add `cashpilot-socket-proxy`, a
pinned sockguard container that holds the socket, passes the worker only the
Docker calls it makes, and refuses dangerous containers
([what it refuses](https://geiserx.github.io/CashPilot/security-defaults/#docker-socket-proxy)). The worker
no longer mounts the socket.

**What to do.**

1. Check `docker compose version` says 2.23.1 or newer; the policy is inline
   in the compose file.
2. Replace your compose file with the new `docker-compose.yml` (or
   `docker-compose.fleet.yml`, or `docker-compose.worker.yml` on a worker-only
   server). Keep your own changes, except these: the proxy refuses to recreate
   a CashPilotClub service with a GPU (`devices: /dev/dri`, `gpus`, an NVIDIA
   reservation), and the **Update** button says so before it starts. On a
   GPU host, stay on your old compose file for now.
3. Only if you want the in-app update: add your compose folder to the `.env`
   next to it. This lets containers bind that folder through the proxy, which
   weakens it ([what that costs](https://geiserx.github.io/CashPilot/security-defaults/#docker-socket-proxy)).
   Without it, update with `docker compose pull && docker compose up -d`:

       CASHPILOT_COMPOSE_DIR=/the/folder/with/docker-compose.yml

   If a service keeps its data in a host folder (Storj, for example), add each
   folder it binds, comma-separated. The worker binds a listed path only as
   itself, never a folder under it, so list the folders themselves, not their
   parent. Each entry also counts as a `CASHPILOT_ALLOWED_VOLUME_ROOTS` entry,
   so you need not list it twice:

       CASHPILOT_PROXY_BIND_MOUNTS=/mnt/user/storj/identity,/mnt/user/storj/data

   Named volumes (Mysterium's identity, EarnApp's device id) need nothing,
   unless a container already keeps that data in a host folder (one created
   by hand or by an old release): a redeploy keeps that folder, so it has to
   be listed here too. The worker refuses such a redeploy, naming the folder,
   before it stops the container.

   Each folder you list here is one a compromised worker could use to reach
   root on the host ([why](https://geiserx.github.io/CashPilot/security-defaults/#docker-socket-proxy)).
   Leave both settings unset if you update by hand and run no host-folder
   service.
4. Run `docker compose up -d` once (on a worker-only server,
   `docker compose -f docker-compose.worker.yml up -d`, unless you saved it as
   `docker-compose.yml`). It starts the proxy and recreates the
   worker behind it. The containers the worker deployed keep running.
5. Open the worker's status page: it should say *Docker access: socket proxy*.
   If it adds that the policy is not the one the image expects, a later
   release changed the policy. The message gives the command that updates
   only the policy in your compose file, and the `docker compose up -d
   --force-recreate cashpilot-socket-proxy cashpilot-worker` that loads it.

**If something is refused.** The dashboard shows the proxy's reason, and
`docker logs cashpilot-socket-proxy` lists every refused call. A bind outside
the allowed folders names `CASHPILOT_PROXY_BIND_MOUNTS`. The proxy and the worker
both allow only `runc` and the gVisor runtimes; a deploy that names another one
(`crun`, `nvidia`, `io.containerd.runc.v2`) is refused before the running
container is touched, so pick one of those in `CASHPILOT_CONTAINER_RUNTIME`
and its overrides. If the **Update** button says it needs `CASHPILOT_COMPOSE_DIR`,
it prints the exact line to add.

**To go back,** put your old compose file back, run `docker compose up -d`
(with the same `-f` as above if you used one),
then remove the proxy with `docker rm -f cashpilot-socket-proxy`.

## LAN isolation by default (since v1.70.0)

**Affects you if** a worker runs earners on Docker's default bridge, which is
every worker deployed before this release unless you set
`CASHPILOT_CONTAINER_NETWORK`.

**What changed.** A new install fences its earners off your LAN, the host, your
tailnet and cloud metadata by itself: a Docker network plus one firewall table
the worker writes ([LAN isolation by default](https://geiserx.github.io/CashPilot/isolation/#lan-isolation-by-default)).

**What breaks if you do nothing.** Nothing. An upgraded worker keeps its earners
where they are and writes no firewall rule. The Fleet page shows "Earners on
this worker can reach your LAN and this host" on its row.

**What to do.** Upgrade the UI and every worker, then press **Turn on
isolation** on each worker's row. It redeploys each earner once onto the new
network and keeps their volumes and identities. Then press **Check isolation**
to see it hold. To stay on Docker's default bridge on purpose, set
`CASHPILOT_ISOLATION=off` on the worker; **Check isolation** still reports the
earners as exposed. If you already run your own rules with
`CASHPILOT_CONTAINER_NETWORK`, nothing changes.

---

## v1.46.0: redeploy Mysterium once to close the tailnet to its customers

**Affects you if** you run Mysterium through CashPilotClub and deployed it before
v1.46.0. Otherwise **no action is required**.

**What changed.** The node blocks a list of private ranges for its VPN
customers. Its default list leaves out `100.64.0.0/10` (Tailscale and
carrier-grade NAT) and `169.254.0.0/16` (cloud metadata). Since v1.46.0 the
catalog starts the node with both added, through `--firewall.protected.networks`.

**What breaks if you do nothing.** Nothing stops working. A node deployed
earlier keeps the default list, so a customer's traffic can still reach those
ranges, and **Check isolation** on the Fleet page flags it.

**What to do.** Upgrade the UI and the worker that runs Mysterium, then redeploy
Mysterium from the dashboard. The identity stays in its data volume. Details:
[Mysterium](https://geiserx.github.io/CashPilot/isolation-check/#mysterium).

---

<a id="v1366-a-mysterium-node-deployed-by-cashpilot-has-to-be-redeployed-once"></a>

## v1.36.6: a Mysterium node deployed by CashPilotClub has to be redeployed once

**Affects you if** you run Mysterium (MystNodes) through CashPilotClub. Check on the
host that runs it:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'
```

`0` means **no action is required**. Anything else means the node has been
online, listed and earning nothing.

**What changed.** CashPilotClub starts every service with all Linux capabilities
dropped and adds back only what the service's catalog entry declares. Mysterium
declared `NET_ADMIN` alone. Its node configures the VPN interface and firewall
through `sudo`, and sudo needs `SETUID` and `SETGID`, so since v1.15.0 every
session failed at setup while the node kept registering and looking healthy. The
catalog now declares all three, and a redeploy now takes capabilities from the
catalog instead of repeating the ones the container was first created with.

**What breaks if you do nothing.** Nothing new. The node stays as it is: running
and not earning.

**What to do.**

1. Upgrade the UI **and the worker that runs Mysterium** to v1.36.6. A worker on
   an older version refuses the deploy with `403 Blocked capabilities: SETGID,
   SETUID`, because each worker checks capabilities against its own catalog.
2. Check where the node keeps its identity **before** you redeploy:

   ```bash
   docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}} -> {{.Destination}}{{println}}{{end}}'
   ```

   `volume mysterium-data...` is what CashPilotClub creates: open Mysterium in the
   dashboard and **redeploy** it, and the node keeps its identity and
   reputation. A `bind` mount means the container was created or changed outside
   CashPilotClub. On v1.36.7 or newer a redeploy keeps the mounts the container has
   now, so redeploy it from the dashboard too. On v1.36.6 exactly, a redeploy
   would move it onto the `mysterium-data` volume, which is a different
   identity: upgrade first, or recreate that container by hand with the same
   mount, following the [Mysterium guide](https://geiserx.github.io/CashPilot/guides/mysterium/).
3. Confirm: `docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK`, and
   the `grep -c` above stays at `0` for the new container.

MystNodes takes several hours to re-score a node. The full walkthrough is in the
[Mysterium guide](https://geiserx.github.io/CashPilot/guides/mysterium/).

---

## v1.11.30: the shared fleet key stops working for a worker that never enrolled

**Affects you if** a worker appears in your fleet but has never confirmed its own
key. On the Workers page these now show an **"enrollment incomplete"** badge. If
every worker shows a normal *Last seen* time and no badge, **no action is
required**.

In practice this means: a worker running a pre-1.0.0 image, or one whose `/data`
is read-only or is not a persistent volume, so it cannot keep the key it was
issued. It also affects **the Android app before v0.2.0**, which did not persist
its per-worker key.

**What changed.** `CASHPILOT_API_KEY` is the shared *enrollment* key. Once a
worker has been issued its own key, the shared one is meant to stop working for
it. That is the entire point of per-worker keys. Until now, a worker that never
confirmed kept the shared key valid for its identity **forever**, and the UI
re-sent that key to whoever held it every 60 seconds. The window is now bounded
at **24 hours from the moment the key was issued**.

**What breaks if you do nothing.** Such a worker starts receiving `401` on its
heartbeat and disappears from the dashboard. Containers it manages keep running
and keep earning; you simply stop seeing and controlling them.

**What to do.** Give the worker somewhere to keep its key, then let it enrol
again:

1. Upgrade that worker to `1.0.0` or newer.
2. Make sure `/data` is a **writable, persistent** volume, not a tmpfs and not
   read-only.
3. **Keep `/data/.worker_id`.** It is the worker's identity, read once at
   startup. If it is missing, the worker registers under a brand-new id and you
   get a duplicate row in the fleet rather than the same machine re-enrolling.
   Before recreating the container, make sure the file exists and is owned by
   the container user:

   ```bash
   ls -l /path/to/worker/data/.worker_id
   chown 1000:1000 /path/to/worker/data/.worker_id
   ```

4. Remove the worker on the fleet page, then **restart the container**. The
   identity is read at startup, so `docker compose up -d` on an already-running
   container does not re-read it:

   ```bash
   docker compose restart cashpilot-worker
   docker logs cashpilot-worker | grep -i enrol
   ```

   It writes `/data/.worker_key` once enrolled. Confirm that file exists.
5. For the **Android app**, update it to **v0.2.0 or newer**; earlier builds
   cannot persist the key at all.

Existing, already-enrolled workers are untouched: they authenticate with their
own key, which does not expire.

---

## v1.11.4: the example compose files pin a release series

**Affects you if** you copied `docker-compose.yml` from the repo and are relying
on it tracking the newest build. Your existing deployment is **unaffected until
you edit your compose file**: nothing changes underneath you.

**What changed.** The examples pin `1.11` instead of `latest`, so following the
quickstart gives you a known version rather than whatever was pushed most
recently.

**What to do.** Nothing. If you want a different version, pin an explicit one
(`drumsergio/cashpilot:1.12.0`) rather than a floating tag. `:latest` is not
supported: it makes the version you are running unknowable, which is what
produced a months-old bug report against a bug that had already been fixed.

---

<a id="v150-cashpilot-refuses-to-start-if-it-cannot-persist-its-encryption-key"></a>

## v1.5.0: CashPilotClub refuses to start if it cannot persist its encryption key

**Affects you if** your `/data` is not writable. **No action is required** if it
is a normal bind mount or volume.

**What changed.** Credentials are encrypted with a key at `/data/.fernet_key`. If
that could not be written, CashPilotClub used to carry on with a key that died with
the process, so everything encrypted during that run became unreadable on the
next restart. It now refuses to start instead.

**What breaks if you do nothing.** The container exits at startup with an error
naming the path.

**What to do.** Fix the mount so `/data` is writable. For a throwaway instance,
mount an empty writable folder or volume at `/data` and delete it afterwards.

**In 4.0,** `CASHPILOT_ALLOW_EPHEMERAL_KEY=true` does not replace a writable
`/data`. It lets the server start without a stored key only when the database
still works, an account already exists and no credentials are stored. The server
then saves no provider credentials. Before you create the first account it does not
start.

**Back up `/data/.fernet_key`.** Without it, stored credentials cannot be
decrypted, not by you, and not by us.

---

## v1.0.4: the dashboard binds to loopback by default

**Affects you if** you reach the dashboard from another machine on your LAN and
you use the shipped compose file. **No action is required** if you browse from
the host itself, or if you front it with a reverse proxy on the same machine.

**What changed.** The compose files bind the dashboard (and, in the fleet
compose, the Docker-socket worker) to `127.0.0.1` instead of `0.0.0.0`. The
worker has the Docker socket, which is root-equivalent on the host, so publishing
it to the whole network by default was the wrong default.

**What breaks if you do nothing.** The dashboard stops answering on the LAN
address you were using.

**What to do.** Set `CASHPILOT_BIND_ADDR` to `0.0.0.0`, or better, to the one
interface you actually want it on. Put it in the `.env` file next to the compose
file, not on the command line. The in-app update reads `.env` and never your
shell. When the published address or port is not in that file, the update
refuses to run rather than move your dashboard back to loopback.

```bash
printf '\nCASHPILOT_BIND_ADDR=192.168.1.10\n' >> .env
docker compose up -d
```

The same goes for `CASHPILOT_UI_PORT`, the host port, if 8080 is taken. That
variable needs the current compose file, whose `ports:` line reads
`${CASHPILOT_UI_PORT:-8080}:8080`; the file from v1.61 and older hard-codes
`8080:8080` and ignores it. Download the current compose file, or
keep your own edited port mapping, which the update also accepts.

The leading newline in `printf` keeps the new line from joining the last line
of an `.env` that does not end in one.

**On a single-host install**, leave the worker on loopback. Only the UI needs to
reach it, and it does so over the Docker network.

**On a fleet**, a remote worker must be reachable by the UI, and it uses a
*different* variable: `CASHPILOT_WORKER_BIND_ADDR` in `docker-compose.fleet.yml`.
Left on loopback, a remote worker is unreachable and its containers become
unmanageable. Bind it to the interface the UI reaches it on: a tailnet address
rather than `0.0.0.0`, since that port carries the Docker socket API:

```bash
printf '\nCASHPILOT_WORKER_BIND_ADDR=100.x.y.z\n' >> .env
docker compose up -d
```

---

## v1.0.0: per-worker fleet keys

### What changed in v1.0.0

v1.0.0 hardens fleet authentication. Instead of one shared key doing
everything, **each worker now gets its own key**. This is a breaking change
for existing fleets: worker and UI images must both be on v1.0.0+, and workers
re-enroll automatically on their first heartbeat after the upgrade.

| | Before (0.x) | v1.0.0 |
|---|---|---|
| Heartbeat, worker to UI | shared `CASHPILOT_API_KEY` | worker's **own** key (after enrollment) |
| Commands, UI to worker | shared key | that worker's **own** key |
| Role of `CASHPILOT_API_KEY` | authenticates everything | **enrollment/bootstrap only** |

**Why:** with per-worker keys, a key that leaks from one worker only affects
that one worker, and no worker can present another worker's identity to the
UI. The shared key stops being a fleet-wide credential once a worker is
enrolled.

> **The shared key is still sensitive.** `CASHPILOT_API_KEY` is now an
> *enrollment* credential, not a fleet-wide command key. It remains
> high-value: anyone holding it can enroll a new worker that then receives
> deploy specs (which carry service credentials). Keep protecting it.

#### How enrollment works (automatic)

1. A worker's **first** heartbeat authenticates with the shared
   `CASHPILOT_API_KEY`.
2. The UI issues that worker a unique key. The UI stores it **encrypted** and
   returns it to the worker **once**.
3. The worker persists the key under its own private `/data/.worker_key` and
   uses it from then on. The UI addresses that worker with the same key.
4. Once a heartbeat signed with its own key reaches the UI, the shared key
   **no longer works** for that worker. The worker sends that heartbeat at once.

You don't handle keys by hand: this all happens on the next heartbeat.

### Upgrade from 0.x

**Affects you if** you run CashPilotClub 0.x: the UI and its workers must both
move to v1.0.0.

**What breaks if you do nothing.** A worker left on a 0.x image under a v1.0.0
UI never finishes enrolling, and after 24 hours it goes offline. Step 2 below
says why.

**What to do.**

1. **Upgrade the UI** image to `drumsergio/cashpilot:1.0.0` or newer.
2. **Upgrade every worker** image to `drumsergio/cashpilot-worker` at the same
   version as the UI. A worker newer than its UI can refuse work: a 3.0
   worker refuses redeploys from a 2.x UI. Do not leave old-version workers
   running against a v1.0.0 UI. An
   old worker image only knows the shared key and cannot persist the one it is
   issued, so it never finishes enrolling. For the first 24 hours it keeps
   heartbeating on the shared key, which means anyone holding
   `CASHPILOT_API_KEY` can impersonate it for that long. After that it is
   refused and goes offline. The fleet page marks such a worker
   **enrollment incomplete**.

   The same thing happens to a current worker image whose `/data` is read-only
   or is not a persistent volume, because it has nowhere to keep
   `/data/.worker_key`. To recover one: fix the image or the volume, then
   remove the worker in the fleet page so it enrolls again from scratch.
3. Keep `CASHPILOT_API_KEY` **unchanged**: enrollment still needs it.
4. Restart the containers. Each worker auto-enrolls on its first heartbeat.
   Confirm that every worker shows **online** in the fleet dashboard.

Persist the worker's `/data` volume (the compose files already do) so its key
survives restarts.

#### Recovery and rollback

- **A worker's `/data` was wiped** (lost its key): it will try the shared key,
  which the UI now rejects for an enrolled worker. Remove the worker in the
  fleet dashboard, and it re-enrols on its own. The worker keeps sending the
  key it persisted. After roughly ten consecutive rejections, it discards that
  key and re-enrols with the shared one. Expect a few minutes of 401s in the
  worker log while that plays out. To skip the wait, delete `/data/.worker_key`
  on that host and restart the container.
- **Rolling back to 0.x:** roll back the UI and every worker together, never
  a worker alone. A 0.x worker under a v1.0.0 UI never finishes enrolling, and
  it goes offline after 24 hours (step 2 above). Set the UI image back to the
  0.x tag you ran before, then set every worker to the same 0.x tag.

---

## Everything else

No action required. Pull and recreate:

```bash
docker compose pull && docker compose up -d
```

**On a fleet, run that on every host.** It only updates the Compose project it
runs in, so remote workers stay on their old version until you upgrade them too,
and the UI and workers are meant to be on the same release.
