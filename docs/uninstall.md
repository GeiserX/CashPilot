# Removing CashPilotClub completely { #removing-cashpilot-completely }

This page removes a CashPilotClub server or worker that runs in Docker, and everything it created on that machine, so that a new install starts clean. Use it to reset a test instance, or to leave for good.

**You have the Desktop app?** Go to [Remove CashPilotClub Desktop](#remove-cashpilotclub-desktop). The steps before it are for Docker installs only.

`docker compose down -v` is not enough on its own. It removes only CashPilotClub's own containers and their volumes. The services CashPilotClub deployed (the earners) keep running and earning. Their data, the fenced network and a firewall table also stay on the machine. The steps below remove those too.

Every command selects CashPilotClub's objects by their CashPilotClub labels or exact names. Nothing here prunes Docker, so your other containers, volumes and images are not touched.

The page assumes one CashPilotClub per Docker host. The label commands remove every CashPilotClub object on that host, so on a host with two installs they remove both. Run it only where the compose file holds CashPilotClub alone. If you merged CashPilotClub's services into a bigger compose file, step 2 and step 7 also remove your other services, their volumes and that file.

---

## Before you start

Removal deletes data that nothing can bring back. Decide first what you keep.

| Lost for good | What it means | Keep it with |
|---|---|---|
| Node identities: `mysterium-data`, `anon-data`, `proxybase-data`, `sia-hostd-data`, the Storj identity folder | The node's reputation, its unsettled earnings, and for ProxyBase and Sia the wallet. A new node starts from zero. | [Backing up node identities](backup.md) |
| The UI's `/data`: `cashpilot.db` and `.fernet_key` | The earnings history, the users and every saved credential | [Backing up and restoring](backup-restore.md) |

**Leaving for good.** Cash out each provider first: your balance stays at the provider, not in CashPilotClub. Storj pays the held-back amount only after a graceful exit ([Storj](guides/storj.md)). Sia keeps your collateral locked until the contracts end ([Sia](guides/sia-hostd.md)). Anyone keeps each relay's stake locked for its 180 days, so claim the rewards in your wallet first ([Anyone](guides/anyone-protocol.md)). The ProxyBase wallet lives in `proxybase-data`: save the mnemonic from the container's first-start logs, or back up the volume ([ProxyBase](guides/proxybase-xyz.md)).

**Starting fresh for a test.** Nothing above matters on a test instance. Run every step.

**Starting fresh but keeping your nodes.** Back up the identities, or keep their volumes. Step 5 shows the list of volumes, and you delete the lines you want to keep.

**A custom service that keeps data in a volume with no name.** Step 3 deletes those volumes together with the container, and step 5 does not list them. This happens when the image declares a volume and you gave the service no volume for that path. Copy the data out first with `docker cp`.

---

## Remove a standard install

This is for an install from `docker-compose.yml` ([Getting started](getting-started.md)). Run it on the machine itself, in a Linux or macOS shell (on Windows, in WSL). On macOS, paste the blocks directly into zsh.

Go to the folder that holds `docker-compose.yml`. If you started CashPilotClub with `docker compose -p <name>`, or from a folder with another name, run `export COMPOSE_PROJECT_NAME=<name>` first. `docker compose ls` shows the name. Without it, step 2 finds nothing and still reports no error.

Paste steps 1 to 5 in one go, because steps 3 to 5 use values that step 1 sets. If step 2 prints an error, CashPilotClub is still running, and its worker can put the fence back after step 4 removed it. Fix the error and run `docker compose down -v` again. Then paste steps 3 to 5 again before you go on to step 6. Do not run step 1 again: the containers it lists are gone by then, so it would empty the files.

A Storj node deployed before CashPilotClub 1.37.8, and not updated since, has no stop time of its own, so Docker stops it after 10 seconds. Stop that node first with `docker stop -t 300 cashpilot-storj`. A Storj image pulled before 7 October 2026 still stops the node after 10 seconds, whatever Docker's stop time, so a node you keep may report an unclean shutdown when it next starts.

```bash
echo "Step 1. Record the containers, volumes, folders and images"
docker ps -aq --filter label=cashpilot.managed=true > cashpilot-containers.txt
xargs -r docker inspect -f '{{range .Mounts}}{{if eq .Type "volume"}}{{println .Name}}{{end}}{{end}}' < cashpilot-containers.txt | grep -Ev '^([0-9a-f]{64})?$' > cashpilot-volumes.txt
xargs -r docker inspect -f '{{range .Mounts}}{{if eq .Type "bind"}}{{println .Source}}{{end}}{{end}}' < cashpilot-containers.txt | grep -v '^$' | sort -u > cashpilot-folders.txt
xargs -r docker inspect -f '{{.Config.Image}}' < cashpilot-containers.txt > cashpilot-images.txt
docker compose config --images >> cashpilot-images.txt
project=$(docker compose config | sed -n 's/^name: //p')
worker_image=$(docker compose config --images | grep -m 1 cashpilot-worker)

echo "Step 2. Stop CashPilotClub and remove its volumes and network"
docker compose down -v

echo "Step 3. Stop and remove the services and helpers"
xargs -r docker stop < cashpilot-containers.txt
for label in cashpilot.managed cashpilot.probe cashpilot.updater cashpilot.migrate; do
  docker ps -aq --filter label=$label
done | sort -u | xargs -r docker rm -fv

echo "Step 4. Remove the LAN fence"
docker network ls -q --filter label=cashpilot.isolation=managed | xargs -r docker network rm
docker network ls -q --filter label=cashpilot.deployed-by=worker | xargs -r docker network rm
if managed=$(docker network ls -q --filter label=cashpilot.isolation=managed) && [ -z "$managed" ]; then
  for family in ip ip6; do
    docker run --rm --network host --user 0:0 --cap-add NET_ADMIN --entrypoint nft "$worker_image" delete table $family cashpilot
  done
fi

echo "Step 5. List the remaining volumes"
docker volume ls -q --filter label=cashpilot.deployed-by=worker >> cashpilot-volumes.txt
docker volume ls -q --filter label=cashpilot.backup-of >> cashpilot-volumes.txt
docker volume ls -q --filter label=com.docker.compose.project=$project >> cashpilot-volumes.txt
sort -u -o cashpilot-volumes.txt cashpilot-volumes.txt
cat cashpilot-volumes.txt
```

What the steps do:

- Step 1 saves the services' containers, volumes, host folders and images to files. After a container is gone, nothing links its volumes and images to CashPilotClub any more.
- Step 3 gives each service the stop time CashPilotClub set for it, 5 minutes for Storj. Storage nodes need that time: a forced stop makes Storj report an unclean shutdown.
- Step 4 stops the services' traffic rules. If a line says `No such file or directory`, that table was not there, and you can ignore it. If Docker says the network `has active endpoints`, a container of yours still uses the fenced network. Step 4 then keeps the firewall tables, because that container needs them to stay fenced and to reach the internet. Disconnect or remove that container, then run step 4 again. Step 4 also keeps the tables when Docker cannot list the networks. On a host without nftables, step 4 removes only the network. A restart of the machine clears the rest ([Check that nothing is left](#check-that-nothing-is-left)). If you pointed `CASHPILOT_CONTAINER_NETWORK` at a network of your own, an upgrade may have labelled it as the worker's, and the second line removes it. To keep that network, leave out that line.
- Step 5 prints every volume step 6 will delete. Read it now. It includes node identities such as `mysterium-data`, and the `-pre-isolation` copies of them that an upgrade made. The list holds every named volume a service used. That includes a volume you created yourself and gave to a custom service, or one that another program shares. To keep a volume, delete its line from `cashpilot-volumes.txt`.

### Check the firewall on Docker Desktop or Colima

Check before step 6, while the worker image is still available. Docker
Desktop and Colima keep the rules inside their Linux VM. On Windows, a
check inside your WSL distribution alone misses Docker Desktop's VM.
Use the same terminal as step 1. This runs the worker image's firewall
tools in the VM's host network.

```bash
if rules=$(docker run --rm --network host --user 0:0 --cap-add NET_ADMIN \
  --entrypoint sh "$worker_image" -c '
    nft list tables && iptables-legacy-save && ip6tables-legacy-save')
then
  printf '%s\n' "$rules" | grep -E 'cashpilot|CP6?-|MYST'
else
  echo "Firewall check incomplete" >&2
fi
```

Expect no matches and no errors. Output such as `table ip cashpilot` or a
line starting with `:CP-FWD` means a table or chain remains. If you see a
match after the fenced network is gone, restart Docker Desktop or Colima
when you can interrupt the other containers, then **repeat the check**.
If host networking is unavailable or a tool fails, the result is inconclusive.
Run the [Linux checks](#check-that-nothing-is-left) inside the VM if you have
shell access.

### Finish removal on all platforms

**Step 6.** Remove the volumes and the images.

```bash
xargs -r docker volume rm < cashpilot-volumes.txt
sort -u cashpilot-images.txt | xargs -r docker image rm
```

Docker refuses to remove an image that another container still uses, and prints `conflict: unable to delete`. That image is shared with something else on the machine, so leave it.

The [check of a backup](backup-restore.md#verify-it-or-it-is-not-a-backup) downloads `drumsergio/cashpilot:3.7.5`, which the list does not hold. This removes it, and prints nothing if it is not there:

```bash
docker image ls --format '{{.Repository}}:{{.Tag}}' drumsergio/cashpilot:3.7.5 | xargs -r docker image rm
```

The in-app updater also pulls `docker:27.5.1-cli`. Other programs use that image too, so remove it only if nothing else on the machine does.

**Step 7.** Remove the files and folders you no longer need. `cashpilot-folders.txt` lists the host folders the services used, such as the Storj or Sia storage. Read it, and delete only the folders you no longer want.

!!! warning "Keep the old volumes and this folder together"
    If you kept `<project>_cashpilot_worker_data` or `<project>_cashpilot_fleet` in step 5, keep `cashpilot-migrate-state` too. Step 7 keeps the folder while either volume is on the machine, and when Docker does not answer.

```bash
cat cashpilot-folders.txt
vols=$(docker volume ls -q) && ! printf '%s\n' "$vols" | grep -qE '_cashpilot_(worker_data|fleet)$' && sudo rm -rf cashpilot-migrate-state
ids=$(docker compose ps -aq) && [ -z "$ids" ] && rm -f "${COMPOSE_FILE:-docker-compose.yml}" .env cashpilot-containers.txt cashpilot-volumes.txt cashpilot-folders.txt cashpilot-images.txt
```

`cashpilot-migrate-state` belongs to root and holds a copy of the services' settings, credentials included. `.env` can hold your keys. The last line deletes the compose file and `.env` only when CashPilotClub has no containers left. If they are still there, run step 2 again and read its error. If the folder holds nothing else, delete the folder itself.

### If you built from source, or run the fleet file

Before step 1, select your compose file. For a source build, substitute `docker-compose.build.yml` below.

```bash
export COMPOSE_FILE=docker-compose.worker.yml  # or docker-compose.build.yml
```

Step 7 then deletes that file. On a source checkout, delete the whole checkout folder instead. A source build also leaves Docker's build cache. `docker builder prune` removes it, but it removes the cache of every other build on the machine too.

---

## Other ways to install

### A fleet: every machine runs its own uninstall

The **Remove** button on the **Fleet** page only deletes the worker from the dashboard's list. The machine keeps its containers, and its services keep running and earning. Run the steps on every machine that runs a worker.

On a machine that runs only a worker, set the file first, then run steps 1 to 7:

```bash
export COMPOSE_FILE=docker-compose.worker.yml
```

To reinstall one worker and keep the rest of the fleet, remove that worker on the **Fleet** page as well, so it enrols again with its new key.

### Unraid, CasaOS, Runtipi and TrueNAS

The app store installs keep their data in host folders, not in volumes. Change the steps like this:

- In step 1, leave out the three lines that call `docker compose`. Read the worker image from the worker container instead: `worker_image=$(docker inspect -f '{{.Config.Image}}' cashpilot-worker)`. On Runtipi the container has a generated name, and `docker ps` shows it.
- Replace step 2 with the platform's own removal: on Unraid, **Remove** on the `cashpilot`, `cashpilot-worker` and `cashpilot-socket-proxy` containers in the Docker tab. On CasaOS, Runtipi and TrueNAS, uninstall the app.
- Run steps 3 to 6 as written. In step 5, leave out the line with `com.docker.compose.project`.
- Step 6 then leaves the CashPilotClub images. The check below lists them. Remove each with `docker image rm <name>`.
- In step 7, delete the app's data folders instead of the compose files:

| Platform | Folders |
|---|---|
| Unraid | `/mnt/user/appdata/cashpilot`, `/mnt/user/appdata/cashpilot-worker`, `/mnt/user/appdata/cashpilot-socket-proxy`, `/var/run/cashpilot-docker` and, if you migrated a pre-proxy install, `/mnt/user/appdata/cashpilot-migrate` |
| CasaOS | `/DATA/AppData/cashpilot` |
| Runtipi | `app-data/<app store>/cashpilot/data` in the Runtipi folder (`app-data/cashpilot/data` before Runtipi 4) |
| TrueNAS | the storage you chose when you installed the app |

We have not checked whether each platform's uninstall deletes these folders. Look for them, and delete them if they are still there.

### Umbrel

The GeiserX Umbrel store's app runs the dashboard, the socket proxy and a worker. Its socket proxy refuses every host-folder bind, so the services keep their data in Docker volumes only. Run the steps in a terminal on the Umbrel (over SSH), and change them like this:

- In step 1, leave out the three lines that call `docker compose`. Read the worker image from the worker container instead: `worker_image=$(docker inspect -f '{{.Config.Image}}' geiserx-cashpilot_worker_1)`. If you already uninstalled the app, that container is gone. Set the image the app ran instead, for example `worker_image=drumsergio/cashpilot-worker:3.6.0`, and Docker pulls it again in step 4.
- Replace step 2 with uninstalling the app in umbrelOS. That stops the dashboard, the proxy and the worker, and deletes the app's data folder. If `docker ps` still shows `geiserx-cashpilot_worker_1`, the uninstall did not finish. Uninstall the app again before you go on. `docker compose down -v` does not apply here.
- Run steps 3 to 6 as written. In step 5, leave out the line with `com.docker.compose.project`.
- Step 6 then leaves the CashPilotClub images. The check below lists them. Remove each with `docker image rm <name>`.
- Skip step 7. The services have no host folders, and umbrelOS deleted the app's own folder in step 2.

### A Portainer stack

Change the steps like this:

- In step 1, leave out the three lines that call `docker compose`. Set the project to the stack's name, `project=<stack name>`, and read the worker image as in the app store steps above. Also note where the stack keeps its migrate folder: `migrate_state=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/state"}}{{.Source}}{{end}}{{end}}' cashpilot-migrate)`. If that prints `No such object`, the container was removed earlier: find the folder with `sudo find / -type d -name cashpilot-migrate-state 2>/dev/null` and set `migrate_state` to the stack's path.
- Replace step 2 with **Delete this stack** in Portainer.
- Run steps 3 to 6 as written. Step 5 then lists the stack's volumes too.
- Step 6 then leaves the CashPilotClub images. The check below lists them. Remove each with `docker image rm <name>`.
- Run the first two lines of step 7, with `"$migrate_state"` in place of `cashpilot-migrate-state`. The warning above step 7 applies here too. Instead of the last line, run `rm -f cashpilot-containers.txt cashpilot-volumes.txt cashpilot-folders.txt cashpilot-images.txt`.

### Podman

The fence does not exist on Podman. Leave out the firewall lines in step 4, from `if` to `fi`.

The steps call the `docker` command. On a machine that has only `podman`, install your distribution's `podman-docker` package, which adds a `docker` command that runs Podman. On a machine that has both, `docker` talks to Docker, so the steps do not see the Podman containers. There, set `DOCKER_HOST` to the Podman socket first, for example `export DOCKER_HOST=unix:///run/podman/podman.sock`. We have not tested the steps on Podman. Read each list before you delete from it.

### Earners you started from an exported compose file

Those containers carry the same `cashpilot.managed=true` label, so step 1 and step 3 find and remove them too. Delete the exported compose file by hand.

---

## Remove CashPilotClub Desktop

This section is for the app from [cashpilot.club/download](https://cashpilot.club/download/) or from Homebrew. On every system it has two ways: **for a while**, which keeps your data for a later install, and **for good**.

| What | macOS | Linux | Windows |
|---|---|---|---|
| Settings, earnings history, saved logins | `~/Library/Application Support/com.cashpilot.desktop` | `~/.local/share/cashpilot-desktop` | `%APPDATA%\CashPilot Desktop` |
| The keys that open the saved logins | the login keychain (Keychain Access) | the login keyring, or hidden files in the data folder if there is no keyring | Windows Credential Manager |

!!! warning "The keys belong to the data"
    The app encrypts your saved logins and proxies with the key `credential-master-key`. If you delete this key, the app does not open the data folder any more, and no copy of it. It says **CashPilotClub failed to start**. Nobody can bring the logins back. Delete the keys only together with the data, and only if you want to use no copy of them again.

    The keys belong to your user account, so all data folders of the account share them. If another data folder still needs them, leave out `--delete-shared-keychain`. On Windows, keep the entries in the Credential Manager.

!!! warning "Your data are in another folder?"
    This is the case if you use `--data-dir` or `CASHPILOT_DESKTOP_DATA_DIR`, or `XDG_DATA_HOME` on Linux. Add `--data-dir "<your folder>"` to each cleanup command below. Without this option, the command uses the folder in these variables. If the terminal does not have them, it uses the folder in the table, and that can be the data of another copy.

**Leaving for good:** cash out at each provider first. Your balance stays there, not in the app.

**If this computer is joined to a server,** what you do depends on the way you choose:

- **For a while:** stay joined, and keep the row of this computer on the **Fleet** page of the server. The server shows that the computer has stopped reporting. When you install and open the app again, it goes on reporting.
- **For good:** leave the server first. In **Settings**, under **How this computer runs**, choose **Switch to Run everything here**, and confirm. This works without the server too. Then press **Remove** on the row of this computer on the **Fleet** page, because the row stays there. **Remove** also deletes the Activity history of this computer on the server.

If you left the server and want to join it again later, its old row must be gone first. Until then, the server refuses this computer.

**Earners in Docker:** they are containers, and they run on when you quit or remove the app. Remove each of them in the app first, or use the option `--remove-all-desktop-containers` below. It removes the containers of every CashPilotClub Desktop on this computer's Docker, and no others. Their volumes and images stay, and so do the Docker network `cashpilot-isolated` and its firewall rules.

### macOS

Always start with these two steps. If you only drag the app into the Trash, the background helper keeps running and stays in the login items.

1. At the end of **Settings**, under **Background Earning**, turn off **Earning in the background**. It then says **Off — earners stop when you quit**.
2. Quit the app from its icon in the menu bar: **Quit CashPilotClub Desktop**.

**For a while.** Drag the app from **Applications** to the Trash. Your data and the keys stay. Install the app again later, and it finds them. Then turn background earning on again.

**For good.** Open the Terminal app and run this before you delete the app:

```bash
"/Applications/cashpilot-desktop.app/Contents/MacOS/CashPilot Desktop" --uninstall-cleanup --delete-data --delete-shared-keychain
```

It removes the background helper, the data folder and the keys. Leave out `--delete-shared-keychain` if you want to keep the keys for a copy of the data. Decide now: once the data folder is gone, the command refuses this option. Add `--remove-all-desktop-containers` to remove the earners in Docker too. Then drag the app to the Trash.

These small files stay. They hold no logins. Some of them are locks, and all copies of the app share them. Delete the files only when no other copy of CashPilotClub Desktop runs in your user account:

```bash
rm -rf ~/Library/Caches/com.wails.cashpilot-desktop ~/Library/WebKit/com.wails.cashpilot-desktop
rm -f ~/Library/Preferences/com.wails.cashpilot-desktop.plist \
  ~/Library/LaunchAgents/.cloud.cashpilot.desktop.helper.registration.lock \
  "$HOME/Library/Application Support/com.cashpilot.desktop.keychain.lock"
```

**If you installed the app with Homebrew,** do the two steps at the top first. Before you use `--zap`, quit every other copy of CashPilotClub Desktop in your user account too, because `--zap` also removes the keychain lock that all copies share. Then run one of these commands instead of dragging the app to the Trash:

```bash
brew uninstall --cask cashpilotclub        # for a while: your data and the keys stay
brew uninstall --cask --zap cashpilotclub  # for good: the data folder goes to the Trash
```

`--zap` knows only the data folder in the table above. If your data are in another folder, do not use `--zap`: your data would stay, and the data of another copy could go to the Trash. Run the command under **For good** with `--data-dir "<your folder>"` instead, and then `brew uninstall --cask cashpilotclub`.

If you set up the Secure VM, remove it on the app's **Security** page before you use `--zap`. After `--zap`, empty the Trash to delete the data. The keys stay in the keychain, and the steps for them are below. Both commands also remove Homebrew's trust for the app. To install it again:

```bash
brew tap geiserx/mcp-upgrade
brew trust --cask geiserx/mcp-upgrade/cashpilotclub
brew install --cask geiserx/mcp-upgrade/cashpilotclub
```

**If the app is already in the Trash,** the background helper runs on until you sign out. After that, macOS keeps trying to start the missing app. Put the app back into **Applications**, or [download it again](https://cashpilot.club/download/). Then do the two steps at the top, or run the command for good, and remove the app again.

**If the data are gone and the keys are still there,** delete the keys by hand. All items of the app have the same name in Keychain Access, so look at the account of each one:

1. Open Keychain Access. Choose **login** at the left, and search for `CashPilot Desktop`.
2. Click each item once, and read its **Account** above the list.
3. Delete the items with the account `credential-master-key`, `fleet-api-key`, `upstream-pairing`, `upstream-pairing-alt`, `upstream-enrolment-key` or `upstream-worker-key`. The ones that start with `upstream-` exist only if the app was connected to a server.
4. Keep the item with the account `securevm-guest-passwords` as long as you use the Secure VM. The VM needs it.

### Linux

Always start with these two steps. If you only delete the app, the background helper keeps running. After the next sign-in, Linux tries to start the missing file again and again.

1. At the end of **Settings**, under **Background Earning**, turn off **Earning in the background**. It then says **Off — earners stop when you quit**.
2. Quit the app from its icon in the top bar: **Quit CashPilotClub Desktop**.

**For a while.** Delete the file `CashPilot Desktop` from the folder where you unpacked it. Your data and the keys stay. Unpack the app again later, and it finds them. Then turn background earning on again.

**For good.** First look where the keys are. In a terminal, run:

```bash
ls ~/.local/share/cashpilot-desktop/.credential_key
```

If your data are in another folder, look for `.credential_key` there. With `XDG_DATA_HOME`, that is `$XDG_DATA_HOME/cashpilot-desktop`.

Then go to the folder that holds the app, and run one of these two commands before you delete the app.

If `ls` shows the file, there is no keyring, and the keys are in the data folder. This command removes both:

```bash
"./CashPilot Desktop" --uninstall-cleanup --delete-data
```

If `ls` says "No such file or directory", the keys are in the keyring. This command removes the data folder and the keys:

```bash
"./CashPilot Desktop" --uninstall-cleanup --delete-data --delete-shared-keychain
```

Add `--remove-all-desktop-containers` to remove the earners in Docker too.

If the command says that it "could not confirm that the shared keychain entries were removed", the data folder is still there, but the app does not open it any more. Finish the removal:

- **You have a keyring:** it can be locked. Unlock it, and run the same command again. Do not use the first command here. It deletes the folder and leaves the keys, and the option for the keys is refused after that.
- **The computer has no keyring:** run the first command.

Then delete the app. These small files stay. They hold no logins. Some of them are locks, and all copies of the app share them. Delete the files only when no other copy of CashPilotClub Desktop runs in your user account:

```bash
rm -rf ~/.local/share/com.wails.cashpilot-desktop ~/.config/cashpilot-desktop
rm -f ~/.config/systemd/user/.cashpilot-helper.service.registration.lock \
  ~/.config/systemd/user/cashpilot-helper.service.reload-pending.lock
```

### Windows

We have not walked through these steps on Windows ourselves. They follow the uninstaller's own description.

If you used the setup: open **Settings > Apps > Installed apps**, find CashPilotClub Desktop, and click **Uninstall**. It closes the app and removes the background helper. It then asks what else to remove:

- **For a while:** leave **Delete my CashPilotClub data** empty. A new install finds your data again.
- **For good:** tick **Delete my CashPilotClub data**. Tick **Stop and remove the earning apps CashPilotClub Desktop started** too, unless they should run on. The keys stay in Windows. To delete them, open **Credential Manager > Windows Credentials** and remove the entries that start with `CashPilot Desktop:`. Keep the one with `securevm-guest-passwords` in its name as long as you have a Secure VM. Keep all of them if another data folder still needs them.

The uninstaller does not know a folder that you gave with `--data-dir`. In that case, leave **Delete my CashPilotClub data** empty, and delete your folder by hand after the uninstall.

If you use the app as one file without the setup, turn off **Earning in the background** at the end of **Settings** and quit it first. For good, run this in PowerShell, in the folder that holds the file, and then delete the file:

```powershell
& ".\CashPilot-Desktop-windows-amd64.exe" --uninstall-cleanup --delete-data --delete-shared-keychain 2>&1 | Out-Host
```

On a PC with an Arm processor the file is `CashPilot-Desktop-windows-arm64.exe`.

---

## Check that nothing is left

These checks are for a Docker install. Each command prints nothing on a clean machine:

```bash
docker ps -a --filter name=cashpilot --format '{{.Names}}'
docker ps -a --filter label=cashpilot.managed=true --format '{{.Names}}'
docker volume ls -q --filter name=cashpilot
docker volume ls -q --filter label=cashpilot.deployed-by=worker
docker volume ls -q --filter label=cashpilot.backup-of
docker network ls --filter name=cashpilot --format '{{.Name}}'
docker image ls --format '{{.Repository}}:{{.Tag}}' | grep -E 'drumsergio/cashpilot|codeswhat/sockguard'
docker volume ls -q | grep -xE 'mysterium-data|earnapp-data|bitping-data|urnetwork-data|proxybase-data|sia-hostd-data|anon-(data|config|run)'
```

If a line prints, remove that object by name: `docker rm -fv`, `docker volume rm`, `docker network rm` or `docker image rm`. Common cases are older CashPilotClub image tags from earlier updates and volumes from an install under another project name. Another is a service volume that an earlier removal from the dashboard kept. The last command lists the services' volumes by name, because the older ones carry no CashPilotClub label. Keep any you still want.

On Linux, check the firewall too:

```bash
sudo nft list tables | grep cashpilot
sudo iptables-legacy-save | grep -E 'CP6?-'
sudo ip6tables-legacy-save | grep -E 'CP6?-'
```

On a clean machine each line prints nothing. Any error, such as a failed `sudo`, means the check did not run: fix it and run the check again. If a line prints `command not found`, that check cannot run on this host. The worker used its own copy of the tool, so the table or chains may still be there: restart the machine to clear them.

On Docker Desktop and Colima, use the VM check [before step 6](#check-the-firewall-on-docker-desktop-or-colima). A restart alone does not verify that the rules are gone.

A host without nftables gets `CP-` and `CP6-` chains instead of the table, and step 4 does not remove them. A restart of the machine clears the table and the chains. It also clears the `MYST` chains and `myst` or `wg` interfaces that a Mysterium node deployed through 2.0.6 may have left on the host. The exception is a host that saves its whole firewall to a file, for example with `netfilter-persistent save`: remove the `cashpilot`, `CP-`, `CP6-` and `MYST` lines from that file too.

---

## Things you may have added yourself

CashPilotClub does not create these. Some pages in these docs suggest them. Check only the ones you set up:

| What | Where it came from | How to check |
|---|---|---|
| Backups of the UI and workers | [Backing up and restoring](backup-restore.md) | Check where you ran the copies for `cashpilot-backup-*`, unfinished `.part` folders, `cashpilot-settings-*` in your home folder, `cashpilot-worker-backup-*`, `cashpilot-host-backup/.fleet_key.saved` and any other saved key files. Check other drives and remote copies too. |
| Router port forwards for Mysterium, Storj, Sia or Anyone | the service guides | your router's port forwarding page |
| A daily update entry in cron | [Getting started](getting-started.md#automating-updates-optional) | `crontab -l` |
| Firewall rules for `cp-isolated`, and a boot hook that adds them (`earner-fence.service`, Unraid `go` file) | [Protecting your home network](home-network-security.md), [Test your isolation](isolation-check.md) | `sudo iptables -S DOCKER-USER`, `systemctl status earner-fence` |
| A reserved UDP port range for Mysterium | [Moving Mysterium behind the fence](mysterium-fence.md) | `grep -rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/` |
| gVisor runtimes in `/etc/docker/daemon.json` | [Protecting your home network](home-network-security.md#7-gvisor-optional) | `docker info --format '{{json .Runtimes}}'` |
| A Tailscale auth key, tag and exit node for proxied copies | [Proxied copies](proxies.md#tailscale-exit-nodes) | the Tailscale admin console |
| A reverse proxy in front of the dashboard | your own setup | your proxy's configuration |

The Docker checks and step 7 leave these backups in place. They can hold
credentials, keys and copies of `.env`. Keep the ones you need encrypted
and remove unwanted copies separately.

The reserved port list is shared with other programs. Remove only the Mysterium range from it.

---

## At the providers

Removing the containers does not remove anything at the providers. Each provider keeps your account, your balance and an offline device or node. Cash out first, then delete the offline devices in each provider's dashboard if you want a clean list. The [service guides](guides/index.md) link each provider's dashboard.
