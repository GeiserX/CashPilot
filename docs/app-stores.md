# App stores

You can install CashPilotClub from the app store of several home-server systems.
Packages with a local worker install the dashboard (`drumsergio/cashpilot`) and the worker
(`drumsergio/cashpilot-worker`), which starts and stops the service
containers. The Unraid templates, the Umbrel app and the CasaOS and Runtipi
packages also install the Docker socket proxy from `docker-compose.yml`, so
their worker never holds the raw Docker socket. The TrueNAS app, the Cosmos listing and the
package in the open CasaOS app store pull request still mount the Docker socket in the worker
directly.

Whichever store you use, keep the dashboard on your LAN or VPN. It can command
the worker, and the worker drives Docker on the host. Where the worker holds
the socket itself, that is root on the host.

## Listed today

### Unraid Community Applications

Unraid needs a licence. If you do not have one yet, you can buy it through our [referral link](https://unraid.net/pricing?via=b4de8c). Referral link: CashPilotClub may earn a commission, at no extra cost to you.

Search for **CashPilot** in the Apps tab and install three templates:
`cashpilot` (the dashboard), `cashpilot-socket-proxy` and `cashpilot-worker`.

1. Install `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). It is
   the only container that mounts `/var/run/docker.sock`, read-only, has no
   network, and ships with the sockguard policy and its digest baked into the
   image.
2. Install `cashpilot`, then `cashpilot-worker`. Set the same
   `CASHPILOT_API_KEY` on both. The worker and the proxy share the host folder
   `/var/run/cashpilot-docker`, where the proxy serves the filtered socket and
   writes `policy.digest`.

On a new install, the worker fences its earners off your LAN by default (**LAN isolation** is
`auto`). Set **Settings**, **Docker**, **Preserve user defined networks** to
**Yes**, or the earners stay down after each reboot until the worker moves
them back.

An install from before the proxy keeps its worker on the raw socket, because
Community Applications never changes an installed container. To move it:

1. Stop `cashpilot-worker`.
2. Label what the old worker made, so the worker can still manage it behind
   the proxy. This runs once with the raw socket and exits:

   This example uses the 3.x worker for the migration before the upgrade.
   The 4.0 worker also runs this migration. Its `python -m app.owner_migrate`
   command calls `cashpilot migrate-owners`.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   It keeps a copy of each volume it moves as `<volume>-pre-isolation`.
   Check that it succeeded: `echo $?` right after it must print `0`. If it
   prints anything else, read the command's output, fix the cause and run the
   same command again. Each step is recorded in the `cashpilot-migrate`
   folder, so a rerun finishes what the failed run started. Do not install
   the proxy until the command exits with `0`.

   Then read the last line of its output. *Migration complete* means the
   worker can manage everything behind the proxy. *Migration done, with N
   thing(s) left as they were* means the command found something it could not
   move, such as a volume or network that a container the worker did not
   deploy also uses. The lines above it name each one and the command that
   frees it. Run those commands and the migration again, until the last line
   says *Migration complete*. A thing you leave as it was keeps working, but
   the worker cannot manage it behind the proxy.
3. Install `cashpilot-socket-proxy` as above.
4. Edit `cashpilot-worker`: remove the **Docker Socket** path, and add the
   **Filtered socket** path, `DOCKER_HOST` and the
   `--label cashpilot.deployed-by=worker` extra parameter from the current
   template. Or remove the container and install the template again with the
   same **Data** folder.
   Set **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) to the same `X.Y.Z` version as the proxy.
   Set the dashboard's **Repository** to `drumsergio/cashpilot:X.Y.Z`.

The templates at https://github.com/GeiserX/CashPilot/tree/main/unraid pin the dashboard, socket proxy, and worker to an exact release. Installed containers keep their saved image tags. To upgrade:

1. Back up first. Follow [Back up before changing anything](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). The automatic backup is on the same disk as the data, so it does not replace this one. On Unraid the dashboard container is named `cashpilot`: where a backup command says `cashpilot-ui`, write `cashpilot`. Where a step uses `docker compose stop`, stop the containers on the **Docker** page instead.
2. Stop `cashpilot-worker`.
3. Set the dashboard's **Repository** (`drumsergio/cashpilot:X.Y.Z`) to the target version and click **Apply**.
4. Edit `cashpilot-socket-proxy` and set **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) to the target version, then click **Apply**. (If upgrading from 3.x, also clear **Post Arguments** `serve --config /config/sockguard.yaml` and remove the unused `/config` **Policy** path; see `UPGRADING.md`.)
5. Edit `cashpilot-worker` and set **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) to the same version, then click **Apply**.
6. If you have workers on other hosts, the backup stopped them too. Upgrade them and start them again: [Upgrade each worker and its socket proxy](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE

CashPilotClub is in the TrueNAS **community** train. Open Apps, then Discover Apps,
and search for **CashPilot**.

The app definition is maintained at
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) and pins
an exact image digest. TrueNAS's own bots move it to new releases, so it can be
a few releases behind the newest CashPilotClub.

Today its worker mounts the Docker socket directly, with no socket proxy. The
TrueNAS catalogue declined a proxy for this one app
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): it wants one socket proxy design
for every app in the catalogue that uses the Docker socket. Until that exists,
install with Docker Compose if you want the proxy
([Getting started](getting-started.md)).

### Cosmos

CashPilotClub is in the Cosmos ServApps market under the name **CashPilot**.
The listing lives in the market's own repository, at
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
and it is behind our other installs today:

- It runs `drumsergio/cashpilot:latest` and `drumsergio/cashpilot-worker:latest`,
  so an install gets whatever build those tags point to at the time.
- It mounts `/var/run/docker.sock` in the worker directly, with no socket
  proxy. There the worker holds root on the host.

A pull request that adds the socket proxy and pins the image tags is waiting
for review ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Until it is merged, install with Docker Compose
instead ([Getting started](getting-started.md)).

### Umbrel

Add the GeiserX community app store in umbrelOS: open the App Store, click
the **⋯** menu, select **Community App Stores**, and paste
https://github.com/GeiserX/umbrel-app-store

Then install CashPilotClub from that store. It installs the dashboard, the Docker
socket proxy and a worker named `umbrel`, so you can deploy earners on the
Umbrel itself. Only the proxy mounts umbrelOS's Docker socket, read-only, and
the earners are fenced off your LAN and the Umbrel. Umbrel updates the
worker together with the app. Workers on other machines can join from the
Fleet page.

When you first open it, use the password that Umbrel shows as the CashPilotClub
setup token. Then choose your own CashPilotClub owner password.

Before you uninstall the app, remove each earner from the dashboard.
umbrelOS uninstalls an app without a step that could remove the earners, so
they would keep running without the worker that keeps their fence in place.
[Removing CashPilotClub completely](uninstall.md#umbrel) removes any that are left.

## Waiting for review

### CasaOS

A pull request to the CasaOS app store is open:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Until it is merged, install it as a custom app: in CasaOS choose App Store,
then Custom Install, then Import, and paste the contents of
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Use CasaOS 0.4.5 or newer.

The file pins the dashboard, socket proxy and worker to the same exact
release. Keep all three tags together. The proxy image includes the policy
for that worker.

## Prepared, not yet submitted

### Runtipi

The package is ready in
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
but not yet in the Runtipi app store. To use it now, add the GeiserX app
store in Runtipi, under **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Its CashPilotClub app installs the same socket proxy. It keeps the service names
and data folders of its older versions, so an update replaces them in place.

## Other systems

For any other system, use `docker-compose.yml` from the repository, as in
[Getting started](getting-started.md).
