---
source_hash: c17df10d4c59
---
# Pagsisimula { #getting-started }

## Mga kailangan { #prerequisites }

- **Docker** na may **Compose v2 plugin, bersyon 2.24.0 o mas bago**. Tingnan
  gamit ang `docker compose version`. Humihinto ang mas lumang bersyon sa mga linyang ginagawang
  opsyonal ang `.env` file. Kung mayroon kang 2.20.1 hanggang 2.23.3, halimbawa sa isang Synology
  NAS, gamitin ang [file para sa mga mas lumang bersyon](older-docker-compose.md).
  Kasama na ang plugin sa Docker Desktop. Sa purong Docker
  Engine sa Linux, i-install ito mula sa package repository ng Docker
  (<https://docs.docker.com/compose/install/linux/>). Sa macOS na may Colima,
  i-install ito gamit ang Homebrew at i-link ito bilang Docker plugin:

    ```sh
    brew install docker-compose
    mkdir -p ~/.docker/cli-plugins
    ln -sfn "$(brew --prefix)/opt/docker-compose/bin/docker-compose" ~/.docker/cli-plugins/docker-compose
    ```

- Isang host na Linux, macOS o Windows (amd64 o arm64)
- Hindi bababa sa 1 GB na bakanteng RAM para sa CashPilot Club at sa mga serbisyong pinamamahalaan nito
- **Isang CashPilot Club bawat Docker host.** Tingnan ang babala sa ibaba.

!!! warning "Isang CashPilot Club bawat Docker host"
    Huwag magpatakbo ng dalawang install ng CashPilot Club sa iisang Docker host. Gumagamit ang
    mga compose file ng mga nakapirming pangalan ng container (`cashpilot-ui`, `cashpilot-worker`,
    `cashpilot-socket-proxy`), kaya pumapalya ang pangalawang kopya ng file dahil sa
    salungatan ng pangalan. Kung papalitan mo ang mga pangalan para malusutan iyon, magkasalo pa rin
    sa host ang dalawang install. Pinamamahalaan ng bawat worker ang bawat container na may
    mga label ng CashPilot Club, alinmang install ang gumawa nito. Kaya inililista, hinihinto
    at pinapalitan ng bawat dashboard ang mga earner app ng isa pa. Magkasalo rin ang dalawa sa
    network na `cashpilot-isolated`, sa mga pangalan ng earner app (`cashpilot-<service>`),
    sa mga host port nila at sa mga volume gaya ng `mysterium-data`. Para sa pangalawang
    install, gumamit ng ibang host o VM. Para magpatakbo ng mga earner app sa mas maraming server, magdagdag
    na lang ng mga worker sa iisang dashboard ([Fleet](fleet.md)).

## Mabilis na pagsisimula { #quick-start }

### 1. Kunin ang compose file at ilunsad { #1-fetch-the-compose-file-and-launch }

Patakbuhin ang [Docker install command na sumusuri sa file](https://github.com/GeiserX/CashPilot#quick-start) sa Bash. Gagawa ito ng folder na `cashpilot` at sisimulan ang app. Patakbuhin ang susunod na mga Compose command mula sa folder na iyon.

Nagsisimula ito ng tatlong container na tuloy-tuloy na tumatakbo.

| Container | Port | Layunin |
|-----------|------|---------|
| **cashpilot-ui** | 8080 (8443 opt-in) | Web dashboard, pagkolekta ng kita, katalogo ng serbisyo. Ang port 8443 ang opt-in na [fleet port](fleet.md#the-fleet-port) (i-uncomment sa `docker-compose.yml` para sa mga remote na makina): TLS lang, hindi kailanman ang dashboard |
| **cashpilot-worker** | 8081 | Docker agent na nagde-deploy at nagbabantay sa mga container ng serbisyo |
| **cashpilot-socket-proxy** | wala | Hawak ang Docker socket at binibigyan ang worker ng sinalang kopya ([Mga default sa seguridad](security-defaults.md)) |

### 2. Buksan ang dashboard { #2-open-the-dashboard }

Pumunta sa [http://localhost:8080](http://localhost:8080) sa iyong browser. Dahil wala pang account, mapupunta ka sa welcome page, na gumagawa ng account ng may-ari.

Sa isang headless server, sa loopback lang ng server nakikinig ang dashboard. Magbukas muna ng tunnel mula sa sarili mong computer, pagkatapos ay buksan doon ang `http://localhost:8080`: `ssh -L 8080:localhost:8080 <your-server>`.

!!! tip "Gamit na ang port 8080?"
    Pumili ng ibang host port sa isang `.env` file katabi ng `docker-compose.yml`,
    sa halip na i-edit ang compose file:

    ```bash
    printf '\nCASHPILOT_UI_PORT=8088\n' >> .env
    docker compose up -d
    ```

    Pagkatapos, buksan ang `http://localhost:8088`. Panatilihin ang value sa `.env`, dahil
    ang in-app update ay bumabasa sa file na iyon at hindi sa iyong shell. (Nagsisimula ang `printf` sa
    newline para hindi kailanman madugtong ang linya sa huling linya ng dati nang `.env`.)

    Kailangan ng variable ang isang `docker-compose.yml` na ang linyang `ports:` ay
    `${CASHPILOT_UI_PORT:-8080}:8080`. Ang file mula v1.61 at mas luma ay naka-hard-code na
    `8080:8080` at hindi ito pinapansin. I-download ang kasalukuyang file, o
    panatilihin ang sarili mong in-edit na port mapping: tinatanggap din iyon ng in-app update.

Para sa ibang device sa iyong network, tingnan ang [I-bind ang dashboard sa isang LAN
address](configuration.md#bind-the-dashboard-to-a-lan-address) o ang
[HTTPS ng dashboard gamit ang Caddy o nginx](configuration.md#dashboard-https-with-caddy-or-nginx).

!!! warning "Kailangan ang setup token sa unang takbo"
    Sa unang pagsisimula, gumagawa ang CashPilot Club ng isang beses na setup token at ipinapakita ito sa logs ng container na **cashpilot-ui**:

    ```bash
    docker compose logs cashpilot-ui
    ```

    Hanapin ang linyang ganito:

    ```
    Setup token to create the owner account: <token>  (first run: ...)
    ```

    Para ipakita ang linyang iyon lang: `docker compose logs cashpilot-ui | grep "Setup token"`.

    Kopyahin ang token na iyon sa field na **Setup token** (Setup token) sa hakbang na **Owner account** (Account ng may-ari) ng welcome page, kasama ang username at password, para gawin ang unang account (ang may-ari). Sa logs lang ito ipinapakita, hindi kailanman sa URL, at permanente itong itinatapon kapag may account na ng may-ari.

### 3. Tingnan ang katalogo ng serbisyo { #3-browse-the-service-catalog }

Inililista ng pahinang **Catalog** (Katalogo) ang bawat serbisyo kasama ang mga platform nito at ang kailangan nito (residential IP, GPU). Mag-filter ayon sa kategorya (Bandwidth, DePIN, Storage, Compute, Mining, Sensors) o maghanap ayon sa pangalan. Binubuksan ng **Add** (Idagdag) ang setup wizard sa serbisyong iyon, ipinapakita ng **Details** (Mga detalye) ang paglalarawan nito, mga payout at panganib sa pag-deploy, at ang mga serbisyong hindi tumatakbo sa Docker ay may link na **Visit** (Bisitahin) sa halip.

Dalawang uri ng serbisyo ang kailangang tingnang mabuti muna: mga serbisyong nagbabayad lang pagkatapos mong mag-lock ng token stake, gaya ng Anyone Protocol, Sia at Flux, at mga relay na naglalathala ng iyong IP, na maaaring magpababa sa ibinabayad sa iyo ng mga residential bandwidth app. Tingnan ang [Dalawang bagay na susuriin bago ka mag-deploy](guides/index.md).

### 4. Magdagdag ng mga serbisyo gamit ang wizard { #4-add-services-with-the-wizard }

Kapag may account na ng may-ari, binubuksan ng **Add services** (Magdagdag ng mga serbisyo) ang setup wizard; sa susunod, binubuksan itong muli ng button na **+ Add service** (+ Magdagdag ng serbisyo) sa itaas na bar. Pumili ng mga kategorya, pagkatapos ay mga serbisyo. Para sa bawat serbisyo, ipinapakita ng wizard ang link na **Sign Up** (Mag-sign up), hinihingi lang ang mga credential na kailangan ng serbisyong iyon (email at password, API token, at iba pa) at hinahayaan kang piliin ang mga worker na magpapatakbo nito. I-click ang **Deploy** (I-deploy) at kukunin ng CashPilot Club ang image, gagawin ang container at sisimulang bantayan ito.

### 5. Bantayan ito sa dashboard { #5-watch-it-on-the-dashboard }

Ipinapakita ng dashboard ang bawat na-deploy na serbisyo kasama ang status at balanse nito, at ipinapakita ng pahinang **Fleet** (Fleet) ang bawat worker.

## Paano ito gumagana { #how-it-works }

```mermaid
graph LR
    A[User] -->|Browse & Configure| B[CashPilot Club UI<br>Port 8080]
    B -->|Deploy Commands| C[CashPilot Club Worker<br>Port 8081]
    C -->|Docker API| D[Service Containers]
    D -->|Health & Status| C
    C -->|Heartbeat| B
    B -->|Collect Earnings| E[Service APIs]
    E -->|Balance Data| B
```

1. **Ikaw ang nagko-configure** ng mga serbisyo sa web UI -- pumili ng serbisyo, ilagay ang mga credential, i-click ang deploy.
2. **Ipinapadala ng UI** ang spec ng container (image, env vars, volumes) sa worker sa pamamagitan ng REST API.
3. **Ginagawa ng worker** ang Docker container at sinisimulang bantayan ang kalusugan nito.
4. **Iniuulat ng worker** ang status ng container pabalik sa UI bawat 60 segundo sa pamamagitan ng mga heartbeat.
5. **Kinokolekta ng UI** ang kita mula sa mga API ng serbisyo ayon sa iskedyul na maaaring i-configure (default: bawat oras).
6. **Ipinapakita ng dashboard** ang pinagsamang kita, ang hati ayon sa serbisyo, at ang kalusugan ng mga container.

## Configuration { #configuration }

### Mga environment variable ng UI { #ui-environment-variables }

| Variable | Default | Paglalarawan |
|----------|---------|-------------|
| `TZ` | `UTC` | Timezone para sa pag-iskedyul at pagpapakita |
| `CASHPILOT_SECRET_KEY` | *(awtomatikong ginagawa)* | Signing key para sa mga login session. Naka-save sa `/data/.secret_key`. **Hindi nito ine-encrypt ang mga credential** |
| `CASHPILOT_ENCRYPTION_KEY` | *(awtomatikong ginagawa)* | Fernet key na nag-e-encrypt sa mga naka-imbak na credential. Naka-save sa `/data/.fernet_key`. Ginagamit lang kapag wala ang file na iyon, at hindi kailanman isinusulat sa `/data`. Nananaig sa dalawang ito ang `CASHPILOT_ENCRYPTION_KEY_FILE` (isang path): tingnan ang [Encryption key sa labas ng data folder](encryption-key.md) |
| `CASHPILOT_API_KEY` | *(mula sa `/fleet`)* | Pinagsasaluhang enrolment key para sa mga worker. Nakakakuha ang bawat worker ng sarili nitong key kapag nag-enroll ito; tingnan ang [Fleet](fleet.md) |
| `CASHPILOT_COLLECT_INTERVAL` | `60` | Ilang minuto sa pagitan ng bawat ikot ng pagkolekta ng kita |
| `CASHPILOT_UI_PORT` | `8080` | Host port kung saan inilalathala ang UI. Itakda ito sa `.env` kapag gamit na ang 8080 |
| `CASHPILOT_BIND_ADDR` | `127.0.0.1` | Host interface kung saan inilalathala ang port ng UI. **Loopback bilang default**: kayang utusan ng dashboard ang worker na may Docker socket, kaya hindi ito bukas sa iyong network sa simula. Magtakda ng tiyak na IP (hal. Tailscale/VPN address) o `0.0.0.0` para buksan ito, o (mas mainam) magpatakbo ng reverse proxy na may authentication sa harap nito |

Nakapirmi sa `8080` ang web port ng UI sa loob ng container (itinakda sa `CMD` ng container). Pinipili lang ng `CASHPILOT_UI_PORT` at `CASHPILOT_BIND_ADDR` ang host port at interface kung saan ito inilalathala.

### Mga environment variable ng worker { #worker-environment-variables }

| Variable | Default | Paglalarawan |
|----------|---------|-------------|
| `TZ` | `UTC` | Timezone |
| `CASHPILOT_UI_URL` | -- | URL ng container ng UI, hal. `http://cashpilot-ui:8080` |
| `CASHPILOT_API_KEY` | -- | Dapat tumugma sa enrolment key ng UI. Kailangan lang para mag-enroll; pagkatapos, sariling key na ang ginagamit ng worker |
| `CASHPILOT_WORKER_NAME` | *(hostname)* | Pangalang ipinapakita para sa worker na ito sa fleet dashboard |
| `CASHPILOT_WORKER_URL` | *(awtomatikong natutukoy)* | URL na ginagamit ng UI para maabot ang worker na ito, hal. `http://192.168.1.50:8081`. Itakda ito nang tahasan para sa mga fleet na tumatawid ng host: maaaring mag-ulat ang awtomatikong pagtukoy ng IP na panloob sa container na hindi maaabot |
| `CASHPILOT_WORKER_BIND_ADDR` | `127.0.0.1` | **Remote-worker compose (`docker-compose.worker.yml`)**: host interface kung saan inilalathala ang API port ng worker na may Docker socket, loopback bilang default. Hindi talaga inilalathala ng default na `docker-compose.yml` ang port 8081. Kayang i-deploy/ihinto ng worker API ang kahit anong container (= root sa host), kaya para sa remote worker, i-bind sa pribado/VPN na interface (hal. Tailscale IP), **hindi kailanman** sa pampublikong IP |
| `CASHPILOT_PORT` | `8081` | Port na **inaanunsyo** ng worker sa UI. *Hindi* nito binabago ang listen port, na nakapirmi sa `CMD` ng image; tingnan ang [sanggunian sa configuration](configuration.md) |

### Halimbawa ng Docker Compose { #docker-compose-example }

```yaml
--8<-- "docker-compose.yml"
```

!!! note "Ito ang totoong file"

    Isinama nang buo ang block sa itaas mula sa `docker-compose.yml` sa
    repository, kaya hindi ito maaaring lumayo sa talagang inilalabas. Dati, isang
    kinopya-sa-kamay na bersyon nito ang naglathala sa Docker-socket API ng worker sa bawat
    interface at nag-pin ng `:latest`, na parehong sinasabi ng pahinang
    [mga default sa seguridad](security-defaults.md) na huwag gawin.

!!! warning "Access sa Docker socket"
    Pinamamahalaan ng worker ang mga container ng serbisyo sa pamamagitan ng Docker, pero hindi nito mina-mount ang `/var/run/docker.sock`. Ang container na `cashpilot-socket-proxy` ang may hawak ng socket at ipinapasa lang sa worker ang mga tawag na ginagawa nito, at tinatanggihan ang mga privileged container at ang pag-bind ng mga host folder na hindi mo inilista ([ano ang tinatanggihan nito](security-defaults.md#docker-socket-proxy)). Opt-in ang in-app update: tumatakbo lang ito kapag may `CASHPILOT_COMPOSE_DIR=<this folder>` sa `.env` katabi ng compose file, at hinahayaan ng setting na iyon ang mga container na i-bind ang folder, na nagpapahina sa proxy ([ano ang kapalit niyon](security-defaults.md#docker-socket-proxy)). Huwag itong itakda at mag-update gamit ang `docker compose pull && docker compose up -d`. Kontrolado pa rin ng worker ang bawat container sa host, kaya patakbuhin ang CashPilot Club sa nakalaang makina o VLAN para sa pinakamahusay na seguridad.

!!! tip "Pagpapanatili ng secret key"
    Ine-encrypt ang mga credential gamit ang `CASHPILOT_ENCRYPTION_KEY`, **hindi** ang `CASHPILOT_SECRET_KEY`, na nagsa-sign lang ng mga login session. Awtomatikong ginagawa ang encryption key sa unang takbo at iniimbak sa `/data/.fernet_key`. **I-backup ang file na iyon.** Kapag ginawang muli ang volume nang wala ito, gagawa ng bagong key at magiging permanenteng hindi mabasa ang bawat naka-imbak na credential. Ang pagtatakda ng `CASHPILOT_ENCRYPTION_KEY` ay para sa pag-restore ng backup na iyon; laging nananaig ang key file, kaya walang binabago ang pagtatakda nito sa isang maayos na instance.

!!! tip "Mga password at secret sa UI"
    Palitan ang sarili mong password kahit kailan mula sa avatar menu -> **Change password** (Palitan ang password) (available sa lahat ng role); nila-log out nito ang iba mo pang session. Sa **Settings** (Mga setting), write-only ang mga naka-imbak na secret: maglagay ng value para palitan ito, o iwanang blangko ang field para panatilihin ang dati. Hindi kailanman ibinabalik sa browser ang mga naka-save na credential.

## Pag-update ng CashPilot Club { #updating-cashpilot }

Nagpi-pin ang compose file ng isang major.minor na serye, gaya ng `drumsergio/cashpilot:X.Y`, kaya kinukuha ng `pull` ang pinakabagong patch ng seryeng iyon:

```bash
docker compose pull
docker compose up -d
```

Kinukuha ng `docker compose pull` ang pinakabagong nailathalang image at ginagawang muli ng `up -d`
ang mga container lang na nagbago ang image. Nagtatakda ang mga kasamang compose file ng
`pull_policy: always`, kaya kahit ang `docker compose up -d` lang ay kukuha muna ng
pinakabagong image.

**Mula sa dashboard.** Ang **Settings** (Mga setting), **About and updates** (Tungkol at mga update) ay nagpapatakbo ng parehong dalawang
command para sa iyo mula sa isang panandaliang helper container. Binabasa ng helper ang iyong
mga compose file at ang `.env` katabi nila (o ang mga file na ipinasa mo gamit ang
`--env-file`), hindi kailanman ang shell kung saan mo sinimulan ang CashPilot Club. Halimbawa, sinimulan mo ito gamit ang `CASHPILOT_UI_PORT=8088 docker compose up -d`.
Ibabalik ng update ang dashboard sa 8080, kaya humihinto ito at sinasabi sa iyo kung bakit
sa halip. Ilagay ang value na iyon sa `.env` at gagana ang button.

Nagsisimula ang bawat server sa **Announce only** (Anunsyo lang): ipinapakita ng CashPilot Club ang mga bagong release nito at hindi ito kailanman ina-update. Itakda ang **Updates from CashPilot Club** (Mga update mula sa CashPilot Club) sa **Allowed** (Pinapayagan) para sa server na iyon sa parehong card para lumabas ang button.

!!! note "**Hindi** mo kailangang mag-rebuild"
    Naglalabas ang CashPilot Club ng mga prebuilt na multi-arch image sa Docker Hub
    ([`drumsergio/cashpilot`](https://hub.docker.com/r/drumsergio/cashpilot),
    [`drumsergio/cashpilot-worker`](https://hub.docker.com/r/drumsergio/cashpilot-worker)).
    May kinalaman lang ang `docker compose build` / `--build` kung sinasadya mong
    mag-build mula sa source gamit ang `docker-compose.build.yml`. Para sa karaniwang install,
    ang `pull` + `up -d` ang buo at tamang proseso ng pag-update.

### Pag-pin ng tiyak na bersyon { #pinning-a-specific-version }

Para manatili sa iisang eksaktong release, palitan ang series tag na `X.Y` sa
`docker-compose.yml` ng buong release tag na `X.Y.Z` sa parehong
`drumsergio/cashpilot` at `drumsergio/cashpilot-worker` (laging parehong tag sa
dalawa), at alisin ang `pull_policy: always`. Tingnan ang mga tag sa
[Docker Hub](https://hub.docker.com/r/drumsergio/cashpilot/tags).

Para lumipat sa mas bagong serye, i-edit ang parehong tag: sa host ng UI muna, pagkatapos sa
bawat host ng worker. Basahin muna ang
[mga hakbang sa release sa UPGRADING.md](upgrading.md). Kahit ang isang minor
upgrade ay maaaring mangailangan ng mga pagbabago sa iyong compose file.

### Pag-automate ng mga update (opsyonal) { #automating-updates-optional }

Kung gusto mo ng mga update na hindi mo na kailangang galawin, ituro ang isang scheduler sa parehong dalawang command,
halimbawa gamit ang isang araw-araw na cron entry:

```cron
0 4 * * *  cd /path/to/cashpilot && docker compose pull && docker compose up -d
```

O magpatakbo ng auto-updater gaya ng [Watchtower](https://containrrr.dev/watchtower/)
o [Diun](https://crazymax.dev/diun/) sa mga container ng CashPilot Club. Opsyonal
ang mga ito. Walang kasamang updater ang CashPilot Club.

### Paglilinis ng mga lumang image { #cleaning-up-old-images }

Nagbubura lang ang CashPilot Club ng image pagkatapos itong palitan ng isang [update ng app image](image-updates.md),
at sa worker lang na may raw na Docker socket. Kung hindi, bawat update at bawat redeploy
ay maaaring mag-iwan ng naunang image sa disk. Sa isang test fleet na may tatlong server, umabot sa mga 3 GB
lahat-lahat ang mga lumang image ng CashPilot Club at ng mga earner app. Maliit iyon kumpara
sa karaniwang iniiwan ng ibang program sa parehong host, kaya tingnan ang
buong host:

```bash
docker system df
```

Ang value na `RECLAIMABLE` sa linyang `Images` ang kayang palayain ng Docker.

**Bakit hindi ito ginagawa ng CashPilot Club para sa iyo.** Naaabot ng worker ang Docker sa pamamagitan ng
socket proxy. Para sa mga image, hinahayaan lang ito ng proxy na kumuha ng isa at magbasa ng isa ayon sa pangalan,
at wala nang iba. Hindi nito kayang ilista ang mga image ng host o magbura ng isa. Ang worker na
kayang gawin iyon ay makikita at mabubura rin ang mga image ng bawat iba pang program sa host.
Tingnan ang [ano ang tinatanggihan ng proxy](security-defaults.md#docker-socket-proxy).

**Hakbang 1: alisin ang mga dangling image.** Walang tag ang dangling image. Pinapanatili ng `docker image prune` ang mga image na ginagamit ng tumatakbo o nakahintong container. Maaaring may maiwang dangling image kapag nag-update ka gamit ang gumagalaw na tag gaya ng `X.Y` o `latest`.

Inaalis nito ang mga dangling image sa buong Docker host, kabilang ang sa ibang
workload. Suriin muna ang mga ito gamit ang `docker image ls --filter dangling=true`.

```bash
docker image prune
```

Binubura rin nito ang image na pinatakbo mo bago ang update sa isang gumagalaw na tag: kapag
dumating na ang bagong image para sa seryeng iyon, wala nang tag ang luma. Para may madaanan pabalik, isulat
ang eksaktong bersyon bago ka mag-update (ipinapakita ito sa ibaba ng sidebar), para
makuha mo ulit ang `drumsergio/cashpilot:<X.Y.Z>`. O i-pin ang compose file sa
eksaktong tag na `X.Y.Z`; sa ganoon, nananatili ang tag ng lumang image at hakbang 2 ang angkop.

Nilalaktawan ng `--force` ang kumpirmasyon sa cron.

```cron
30 4 * * 0  docker image prune --force
```

!!! warning "Huwag idagdag ang `-a`"
    Binubura ng `docker image prune -a` ang bawat image na hindi ginagamit ng kahit anong container
    ngayon, dangling man o may tag. Kasama roon ang mga image ng mga stack na sinadya mong ihinto
    at mga image na ikaw mismo ang nag-build at hindi mo na makukuha ulit.

**Hakbang 2: alisin ang mga lumang naka-pin na tag.** Ang image na naka-pin sa isang bersyon ay nananatili ang tag
pagkatapos mong lumipat sa mas bago, kaya nilalaktawan ito ng `prune`. Naka-pin ang mga image ng CashPilot Club
na ito:

| Repository | Ano ang nagpi-pin dito |
|---|---|
| `drumsergio/cashpilot` | Ang compose file (isang lumang serye, o isang eksaktong bersyon na pini-pin mo) |
| `drumsergio/cashpilot-worker` | Ang compose file, tulad ng nasa itaas |
| `drumsergio/cashpilot-tunnel` | Ang worker, isang tag bawat bersyon ng worker |
| `drumsergio/cashpilot-earnapp` | Ang entry ng EarnApp sa katalogo |
| `drumsergio/cashpilot-anyone` | Ang entry ng Anyone Protocol sa katalogo |

Maaaring maging dangling ang lumang image na naka-pin sa digest sa classic image store.
Maaaring panatilihin ng containerd image store ang lumang reference. Hanapin ito gamit
ang `docker image ls --digests`, tiyaking walang container na gumagamit nito, at alisin
ang mismong reference gamit ang `docker image rm repo@sha256:<old-digest>`.

Panatilihin ang kasalukuyan at dating tag para makabalik.
Ilista ang mga tag na posibleng alisin. Maaaring ginagamit pa ng isang container ang image sa pamamagitan ng ID o ibang tag. Para sa image ng worker ang halimbawang ito.
Para sa ibang repository mula sa talahanayan, palitan ang `repo`:

```bash
repo=drumsergio/cashpilot-worker
used=$(docker ps -a --format '{{.Image}}')
docker image ls "$repo" --format '{{.Repository}}:{{.Tag}}' | grep -vxF "$used"
```

Tingnan kung may gumagamit ng image bago alisin ang tag. Inaalis lang ng utos ang tag kapag walang nahanap na container ang Docker na gumagamit ng image:

```bash
old_tag=X.Y.Z
image="$repo:$old_tag"
if containers=$(docker ps -aq --filter "ancestor=$image") && [ -z "$containers" ]; then
  docker image rm "$image"
fi
```

Huwag lagyan ng `-f` at
panatilihin ang image kapag nag-ulat ang Docker ng conflict. Maaaring maalis ang tag
habang ginagamit ang image kung may isa pang reference. Kung gagawin mong muli ang container gamit ang inalis na tag, baka kailangan mong i-download ulit ang image.

Ipinapakita ng column na **Host disk** (Disk ng host) sa dashboard ang bakanteng espasyo sa filesystem na
naglalaman ng `/data` ng worker. Kadalasang nasa parehong filesystem ang mga image, sa ilalim ng
data root ng Docker, pero hindi palagi. Ipinapakita ng `docker info --format '{{.DockerRootDir}}'`
ang data root ng Docker. Sa containerd image store, ang default sa
bagong install ng Docker Engine 29, nasa ilalim ng root ng containerd ang mga image,
karaniwang `/var/lib/containerd`. Ipinapakita ng `docker info --format '{{.Driver}}'` ang
`overlayfs` para sa containerd image store at `overlay2` para sa klasiko.
Tingnan ang bakanteng espasyo sa filesystem na naglalaman ng directory na angkop.

## Mga suportadong serbisyo { #supported-services }

Sinusuportahan ng CashPilot Club ang **<!-- n:live -->66<!-- /n --> serbisyo** na aktibo o nasa beta, sa anim na kategorya:

- **Bandwidth Sharing** (<!-- n:bandwidth -->18<!-- /n -->): ibahagi ang iyong internet bandwidth para sa passive income
- **DePIN** (<!-- n:depin -->15<!-- /n -->): mga decentralized physical infrastructure network
- **GPU Compute** (<!-- n:compute -->8<!-- /n -->): paupahan ang iyong GPU para sa AI at compute na trabaho
- **Storage** (<!-- n:storage -->3<!-- /n -->): ibahagi ang espasyo sa disk sa mga decentralized storage network
- **Mining** (<!-- n:mining -->21<!-- /n -->): mag-deploy ng miner o subaybayan ang isang pool ayon sa payout address ([Mining](mining.md))
- **Sensors**: mag-stream ng GNSS correction data mula sa isang [onocoy station](guides/onocoy.md)

Sa mga ito, **<!-- n:docker -->31<!-- /n -->** ang maaaring i-deploy at pamahalaan nang awtomatiko sa pamamagitan ng Docker. Sinusubaybayan din ng katalogo ang <!-- n:tracked -->32<!-- /n --> external na serbisyo (<!-- n:extension -->18<!-- /n --> browser extension, app o self-managed node, <!-- n:gpu -->8<!-- /n --> GPU node, <!-- n:mining_pools -->6<!-- /n --> mining pool). Binabasa ng CashPilot Club ang mga balanse nila kung saan may collector. May <!-- n:manual_miners -->3<!-- /n --> pang entry sa pagmimina na may gabay para sa external na pag-setup at link sa dashboard ng provider.

Tingnan ang buong katalogo sa seksyong [Mga gabay sa serbisyo](guides/index.md).

## Mga susunod na hakbang { #next-steps }

- [Paano ito gumagana](how-it-works.md) -- Unawain ang disenyong hinati sa UI + Worker
- [Pamamahala ng fleet](fleet.md) -- Mag-deploy sa maraming server
- [Pagprotekta sa iyong home network](home-network-security.md) -- Ilayo ang mga container sa iyong LAN, at kung kailan nakakatulong ang gVisor
- [Mga gabay sa serbisyo](guides/index.md) -- Detalyadong tagubilin sa pag-setup para sa bawat serbisyo
- [Ganap na pag-alis ng CashPilot Club](uninstall.md) -- Alisin ang lahat ng ginawa nito, para magsimulang muli o para umalis
