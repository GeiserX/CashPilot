# Docker Compose 2.20.1 to 2.23.3 (Synology)

`docker-compose.yml` needs Docker Compose 2.24.0 or newer. Some systems have an
older one that you cannot easily replace, such as the 2.20.1 in Synology's
Container Manager. For Compose 2.20.1 to 2.23.3, each release from v4.0.4 on
also has these two files:

| Your server | File on the [releases page](https://github.com/GeiserX/CashPilot/releases/latest) |
|---|---|
| The dashboard, with a worker | `docker-compose.old-compose.yml` |
| Only a worker, for a dashboard elsewhere | `docker-compose.worker.old-compose.yml` |

They start the same containers from the same images with the same settings. The
one difference: they need a file named `.env` in the same folder. It can be empty.

To see your version, run `docker compose version`.

!!! note "Not tested on a real Synology"
    We test these files with the real Docker Compose 2.20.1, on Linux and macOS.
    We have not tried them on a Synology NAS. The names of its windows and buttons
    below come from [Synology's help](https://kb.synology.com/en-global/DSM/help/ContainerManager/docker_project?version=7)
    and from [Immich's Synology guide](https://docs.immich.app/install/synology/).
    If something looks different on yours, please
    [tell us](https://github.com/GeiserX/CashPilot/issues).

**The install command in the README does not work here.** It stops with
`Docker Compose 2.24.0 or newer is required` and changes nothing. If you run it
later, after you got a newer Compose, it says
`Existing docker-compose.yml differs from the release asset.` That is expected:
your file is the one from this page. It keeps working with newer versions of
Compose, so you do not have to replace it.

## New install, in a terminal

On a Synology, connect with SSH and go to the shared folder for your containers
first, for example `cd /volume1/docker`. If Docker refuses with a permission
error, put `sudo` before each `docker` command.

1. Make a folder named `cashpilot` and go into it. Compose names your data after
   the folder, so keep this name:

    ```bash
    mkdir cashpilot
    cd cashpilot
    ```

2. Download the file and the list of checksums:

    ```bash
    curl -fsSLO https://github.com/GeiserX/CashPilot/releases/latest/download/docker-compose.old-compose.yml
    curl -fsSLO https://github.com/GeiserX/CashPilot/releases/latest/download/SHA256SUMS
    ```

3. Check the file before you use it:

    ```bash
    sha256sum --ignore-missing -c SHA256SUMS
    ```

    It must say `docker-compose.old-compose.yml: OK`. If it says anything else,
    stop, delete both files and download them again.

4. Rename it to `docker-compose.yml`. Compose looks for that name, so the
   commands in all our other guides then work as they are written:

    ```bash
    mv docker-compose.old-compose.yml docker-compose.yml
    ```

5. Make the `.env` file. This line keeps the passwords of your earners
   [out of Docker's settings](earner-secrets.md):

    ```bash
    echo 'CASHPILOT_EARNER_SECRETS=file' > .env
    ```

6. Start it:

    ```bash
    docker compose pull
    docker compose up -d
    ```

Then [open the dashboard](getting-started.md#2-open-the-dashboard). It answers
only on the server itself at first. On a NAS, use the `ssh` tunnel from that
section, or [give it your NAS's LAN address](configuration.md#bind-the-dashboard-to-a-lan-address).

## New install, in Container Manager

1. **Download.** On your computer, open the
   [newest release](https://github.com/GeiserX/CashPilot/releases/latest) and
   download `docker-compose.old-compose.yml` and `SHA256SUMS`.

2. **Check the file before you use it.** Open a terminal in your download folder
   and run the command for your computer:

    | Computer | Command |
    |---|---|
    | Windows (PowerShell) | `Get-FileHash docker-compose.old-compose.yml` |
    | macOS | `shasum -a 256 docker-compose.old-compose.yml` |
    | Linux | `sha256sum docker-compose.old-compose.yml` |

    Open `SHA256SUMS` in a text editor. The long number must be the same as the
    one before `docker-compose.old-compose.yml`. Capital letters do not matter.
    If the numbers differ, delete the file and download it again.

3. **Rename it** to `docker-compose.yml`. Container Manager asks for a file with
   that name.

4. **Prepare the settings.** Make a text file named `env.txt` with this one line:

    ```dotenv
    CASHPILOT_EARNER_SECRETS=file
    ```

    It keeps the passwords of your earners
    [out of Docker's settings](earner-secrets.md).

    The dashboard answers only on the NAS itself at first. To open it from your
    computer without an `ssh` tunnel, add a second line with the address of your
    NAS, for example `CASHPILOT_BIND_ADDR=192.168.1.20`. Then everyone on your
    network can reach its sign-in page, so do this only on a network that you
    trust. [More about this address](configuration.md#bind-the-dashboard-to-a-lan-address).

5. **Put both files on the NAS.** In **File Station**, make a folder named
   `cashpilot` inside the `docker` shared folder. Upload `docker-compose.yml` and
   `env.txt` into it. Then rename `env.txt` to `.env`, with the dot in front and
   nothing after it. Windows and macOS can hide or refuse a name that starts with
   a dot, so rename it on the NAS and not on your computer. To change the file
   later in Synology's Text Editor, rename it to `env.txt`, edit it, and
   rename it back.

6. **Make the project.** Open **Container Manager**, then **Project**, and click
   **Create**.
    - **Project Name**: `cashpilot`
    - **Path**: the `cashpilot` folder from step 5
    - **Source**: the `docker-compose.yml` that you uploaded. If the window asks
      whether to use the file that is already in the folder, click **OK**. If it
      does not ask, choose to upload `docker-compose.yml` and pick the file on
      your computer.

7. **Finish.** You do not need the web portal through Web Station. Click **Done**
   and let the project start.

Then open the dashboard as described
[under the terminal steps](#new-install-in-a-terminal). Its setup token is in the
log of the `cashpilot-ui` container.

!!! danger "Do not use Clean or Delete on this project"
    In Container Manager, **Clean** also removes the project's volumes, and
    **Delete** deletes its data. For CashPilotClub that is your earnings history
    and the key to your saved passwords. Use **Stop** and **Start**, and keep a
    [backup](backup-restore.md).

## Existing install

Stay in the folder that you have. Another folder name gives you a new, empty
install. If you come from a version before 4.0, read [Upgrading](upgrading.md)
first and make its backup.

1. Download the file and check it, as in steps 2 and 3
   [above](#new-install-in-a-terminal), but in a new empty folder.
2. Keep a copy of your old file: `cp docker-compose.yml docker-compose.yml.old`.
   If you changed that file yourself, make the same changes in the new one.
3. Save the new file as `docker-compose.yml` in your folder. In Container Manager,
   open the project, go to **YAML Configurations** and paste the new text there.
4. Keep your `.env` as it is. If you have none, make an empty one with
   `touch .env`, or upload an empty `env.txt` and rename it. Do not add
   `CASHPILOT_EARNER_SECRETS=file` now: it changes how earners get their
   passwords, and those that you have need [a redeploy](earner-secrets.md) for it.
5. Run `docker compose pull` and `docker compose up -d`. If you started
   CashPilotClub with `docker compose -p <name>`, add the same `-p <name>` to both
   commands, because another name gives you a new, empty install. In Container
   Manager, deploy the project with the new text.

## Only a worker

Use `docker-compose.worker.old-compose.yml` in the same way. In a terminal, save it
as `docker-compose.worker.yml`, because the commands in [Fleet](fleet.md) use that
name, and add `-f docker-compose.worker.yml` to every `docker compose` command, for
example `docker compose -f docker-compose.worker.yml up -d`. For Container Manager, save it as `docker-compose.yml`. The `.env` file holds
the address of your dashboard and the enrolment token, as Fleet explains.

## Update later

The file names a series such as `4.0`, and Docker fetches the newest version of it.

- **From the dashboard:** **Settings**, **About and updates**, as described in
  [Updating](getting-started.md#updating-cashpilot).
- **In a terminal,** in the `cashpilot` folder:

    ```bash
    docker compose pull
    docker compose up -d
    ```

    For a worker alone, add its file name to both:
    `docker compose -f docker-compose.worker.yml pull`, then the same with `up -d`.

For a new series, read [Upgrading](upgrading.md) first. Then get the new
file as under [Existing install](#existing-install).

## When it does not start

| Message | What to do |
|---|---|
| `Failed to load /volume1/docker/cashpilot/.env: open /volume1/docker/cashpilot/.env: no such file or directory` | The `.env` file is missing, or it has another name such as `.env.txt`. Run `touch .env` in the folder that the message names, or upload an empty `env.txt` there and rename it to `.env`. Then start again. |
| `services.cashpilot-ui.env_file.0 must be a string` (or `cashpilot-worker`) | This is the normal file, for Compose 2.24.0 or newer. Get the one from this page. |
