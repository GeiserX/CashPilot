---
source_hash: 07950ab5fb39
---
# Mga app store { #app-stores }

Maaari mong i-install ang CashPilot mula sa app store ng ilang home-server system.
Ini-install ng mga package na may lokal na worker ang dashboard (`drumsergio/cashpilot`) at ang worker
(`drumsergio/cashpilot-worker`), na nagsisimula at humihinto sa mga container ng
serbisyo. Ang mga Unraid template at ang mga package ng CasaOS at Runtipi ay
nag-i-install din ng Docker socket proxy mula sa `docker-compose.yml`, kaya hindi kailanman
hawak ng worker nila ang hilaw na Docker socket. Ang TrueNAS app at ang package sa bukas
na pull request ng CasaOS app store ay direkta pa ring nagma-mount ng Docker
socket sa worker.

Alinmang store ang gamitin mo, panatilihin ang dashboard sa iyong LAN o VPN. Kaya nitong utusan
ang worker, at ang worker ang nagpapatakbo ng Docker sa host. Kung saan hawak mismo ng worker
ang socket, katumbas iyon ng root sa host.

## Nakalista ngayon { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Kailangan ng Unraid ng lisensya. Kung wala ka pa nito, mabibili mo ito sa aming [referral link](https://unraid.net/pricing?via=b4de8c). Referral link: kumikita ang CashPilotClub ng 10% ng lisensya, nang walang dagdag na gastos sa iyo.

Hanapin ang **CashPilot** sa Apps tab at i-install ang tatlong template:
`cashpilot` (ang dashboard), `cashpilot-socket-proxy` at `cashpilot-worker`.

Panatilihin ang **Policy** folder ng proxy sa default nito,
`/mnt/user/appdata/cashpilot-socket-proxy`. Ginagamit ng mga command sa ibaba, ng overview
ng template at ng mga hakbang sa pag-update ng worker ang folder na iyon. Sa ibang folder,
walang mahahanap na policy ang proxy at wala itong isisilbing socket.

1. Isulat ang policy ng proxy mula sa Unraid terminal. Nasa overview ng template na
   `cashpilot-socket-proxy` ang command. Isinusulat nito ang
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` mula sa
   image ng worker at ipinapakita ang fingerprint ng policy. Kung pumalya ang command,
   huminto rito. Kapag nagtagumpay ito, ilipat ang file sa lugar nito.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. I-install ang `cashpilot-socket-proxy`. Ito lang ang container na nagma-mount ng
   `/var/run/docker.sock`, read-only, at wala itong network.
3. I-install ang `cashpilot`, pagkatapos ang `cashpilot-worker`. Itakda ang parehong
   `CASHPILOT_API_KEY` sa dalawa, at ilagay ang fingerprint sa
   **Proxy policy fingerprint** ng worker. Magkasalo ang worker at ang proxy sa folder
   ng host na `/var/run/cashpilot-docker`, kung saan isinisilbi ng proxy ang na-filter na
   socket.

Bilang default, nilalagyan ng worker ng bakod ang mga earner app nito mula sa iyong LAN
(`auto` ang **LAN isolation**). Itakda sa **Yes** ang **Settings**, **Docker**,
**Preserve user defined networks**, kung hindi ay mananatiling down ang mga earner app
pagkatapos ng bawat reboot hanggang ibalik sila ng worker.

Ang install mula bago pa ang proxy ay nananatiling nasa hilaw na socket ang worker, dahil
hindi kailanman binabago ng Community Applications ang naka-install nang container. Para ilipat ito:

1. Ihinto ang `cashpilot-worker`.
2. Lagyan ng label ang ginawa ng lumang worker, para mapamahalaan pa rin ito ng worker
   sa likod ng proxy. Tumatakbo ito nang isang beses gamit ang hilaw na socket at saka lumalabas:

   Palitan ang `X.Y.Z` ng bersiyong nasa kasalukuyang template ng worker.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
   ```

   Nagtatabi ito ng kopya ng bawat volume na inililipat nito bilang `<volume>-pre-isolation`.
   Tiyaking nagtagumpay ito: dapat mag-print ng `0` ang `echo $?` kaagad pagkatapos nito. Kung
   iba ang i-print nito, basahin ang output ng command, ayusin ang sanhi at patakbuhin muli ang
   parehong command. Itinatala ang bawat hakbang sa folder na `cashpilot-migrate`,
   kaya tinatapos ng muling pagtakbo ang sinimulan ng pumalyang pagtakbo. Huwag i-install
   ang proxy hangga't hindi lumalabas ang command nang may `0`.

   Pagkatapos, basahin ang huling linya ng output nito. Ang *Migration complete* ay nangangahulugang
   kaya ng worker na pamahalaan ang lahat sa likod ng proxy. Ang *Migration done, with N
   thing(s) left as they were* ay nangangahulugang may nakita ang command na hindi nito
   mailipat, gaya ng volume o network na ginagamit din ng isang container na hindi
   i-deploy ng worker. Pinapangalanan ng mga linya sa itaas nito ang bawat isa at ang command
   na nagpapalaya rito. Patakbuhin ang mga command na iyon at muli ang migration, hanggang
   sabihin ng huling linya ang *Migration complete*. Patuloy na gumagana ang bagay na iniwan mo
   nang ganoon, pero hindi ito mapamahalaan ng worker sa likod ng proxy.
3. I-install ang `cashpilot-socket-proxy` gaya ng nasa itaas.
4. I-edit ang `cashpilot-worker`: alisin ang path na **Docker Socket**, at idagdag ang
   path na **Filtered socket**, ang `DOCKER_HOST`, ang fingerprint at ang extra parameter na
   `--label cashpilot.deployed-by=worker` mula sa kasalukuyang
   template. O kaya, alisin ang container at i-install muli ang template gamit ang
   parehong **Data** folder.
   Itakda ang **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sa bersiyong `X.Y.Z` na ginamit sa policy.
   Itakda ang **Repository** ng dashboard sa `drumsergio/cashpilot:X.Y.Z`.

Naka-pin sa eksaktong release ang dashboard at worker sa mga template sa https://github.com/GeiserX/CashPilot/tree/main/unraid. Pinapanatili ng mga naka-install na container ang kanilang image tag. Para mag-upgrade, ihinto muna ang worker at kunin ang policy command para sa target na bersiyon sa kasalukuyang proxy template.

1. Patakbuhin muli ang policy command. Inaalis nito ang anumang candidate mula sa naunang
   pagtakbo bago sumulat ng bago. Kung pumalya ang command, huminto rito.
2. Ikumpara ang dalawang file at basahin kung ano ang nagbabago:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Pagkatapos suriin ang diff, patakbuhin nang hiwalay ang command na ito para ilipat ang
   bagong file sa lugar nito.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   Kapag nailagay na ang policy, i-restart ang `cashpilot-socket-proxy`. Sa iisang pag-edit ng worker, itakda ang **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sa target na bersiyon at ang **Proxy policy fingerprint** sa bagong fingerprint. Itakda rin ang **Repository** (`drumsergio/cashpilot:X.Y.Z`) ng dashboard sa bersiyong iyon.

### TrueNAS SCALE { #truenas-scale }

Nasa **community** train ng TrueNAS ang CashPilot. Buksan ang Apps, pagkatapos ang Discover Apps,
at hanapin ang **CashPilot**.

Pinapanatili ang app definition sa
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot at nagpi-pin ito
ng eksaktong image digest. Ang sariling mga bot ng TrueNAS ang naglilipat dito sa mga bagong release, kaya maaaring
ilang release itong nahuhuli sa pinakabagong CashPilot.

### Umbrel { #umbrel }

Idagdag ang GeiserX community app store sa umbrelOS: buksan ang App Store, i-click
ang **⋯** menu, piliin ang **Community App Stores**, at i-paste ang
https://github.com/GeiserX/umbrel-app-store

Pagkatapos, i-install ang CashPilot mula sa store na iyon. Dashboard lang ang ini-install nito,
sa pamamagitan ng app gateway ng Umbrel. Sa unang pagbukas, gamitin ang password na
ipinapakita ng Umbrel bilang setup token ng CashPilot. Pagkatapos, pumili ng sarili mong password
bilang may-ari ng CashPilot. Para magpatakbo ng mga earner app, magkonekta ng worker na nasa hiwalay na Linux machine
o virtual machine mula sa Fleet page.

## Naghihintay ng review { #waiting-for-review }

### CasaOS { #casaos }

May bukas na pull request sa CasaOS app store:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Habang hindi pa ito naisasama, i-install ito bilang custom app: sa CasaOS piliin ang App Store,
pagkatapos ang Custom Install, pagkatapos ang Import, at i-paste ang laman ng
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Kailangan nito ang CasaOS 0.4.5 o mas bago: mula sa release na iyon, nakabatay ang app manager nito sa
Docker Compose 2.23, na bumabasa sa policy ng socket proxy mula sa file.
Itinatapon ito ng mas lumang bersyon, at hindi na maaabot ng worker ang Docker.

Nagpi-pin ang file na iyon ng eksaktong release. Bago mo ito i-import, itakda ang parehong image tag
(`drumsergio/cashpilot` at `drumsergio/cashpilot-worker`) sa pinakabagong
release mula sa https://github.com/GeiserX/CashPilot/releases. Sinusundan ng policy ng proxy
sa file ang `main`; kung sinasabi ng status page ng worker na luma na ang policy nito,
i-import muli ang file.

## Handa na, hindi pa naisusumite { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Handa na ang package sa
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
pero wala pa sa Runtipi app store. Para magamit ito ngayon, idagdag ang GeiserX app
store sa Runtipi, sa ilalim ng **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Ini-install ng CashPilot app nito ang parehong socket proxy. Pinapanatili nito ang mga pangalan
ng serbisyo at mga data folder ng mga mas lumang bersyon nito, kaya pinapalitan ng isang update
ang mga iyon sa kanilang lugar.

## Iba pang sistema { #other-systems }

Para sa kahit anong ibang system, gamitin ang `docker-compose.yml` mula sa repository, gaya ng nasa
[Pagsisimula](getting-started.md).
