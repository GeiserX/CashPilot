---
source_hash: 0aca8b8904ef
---
# Mga app store { #app-stores }

Maaari mong i-install ang CashPilotClub mula sa app store ng ilang home-server system.
Ini-install ng mga package na may lokal na worker ang dashboard (`drumsergio/cashpilot`) at ang worker
(`drumsergio/cashpilot-worker`), na nagsisimula at humihinto sa mga container ng
serbisyo. Ang mga Unraid template, ang Umbrel app at ang mga package ng CasaOS at Runtipi ay
nag-i-install din ng Docker socket proxy mula sa `docker-compose.yml`, kaya hindi kailanman
hawak ng worker nila ang hilaw na Docker socket. Ang TrueNAS app, ang listing sa Cosmos at ang package sa bukas
na pull request ng CasaOS app store ay direkta pa ring nagma-mount ng Docker
socket sa worker.

Alinmang store ang gamitin mo, panatilihin ang dashboard sa iyong LAN o VPN. Kaya nitong utusan
ang worker, at ang worker ang nagpapatakbo ng Docker sa host. Kung saan hawak mismo ng worker
ang socket, katumbas iyon ng root sa host.

## Nakalista ngayon { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Kailangan ng Unraid ng lisensya. Kung wala ka pa nito, mabibili mo ito sa aming [referral link](https://unraid.net/pricing?via=b4de8c). Referral link: maaaring makatanggap ng komisyon ang CashPilotClub nang walang dagdag na gastos sa iyo.

Hanapin ang **CashPilot** sa Apps tab at i-install ang tatlong template:
`cashpilot` (ang dashboard), `cashpilot-socket-proxy` at `cashpilot-worker`.

1. I-install ang `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Ito lang ang container na nagmo-mount ng `/var/run/docker.sock`, read-only, walang network, at nasa loob na ng image ang sockguard policy at ang digest nito.
2. I-install ang `cashpilot`, saka ang `cashpilot-worker`. Ilagay ang parehong `CASHPILOT_API_KEY` sa dalawa. Magkasalo ang worker at ang proxy sa host folder na `/var/run/cashpilot-docker`, kung saan inihahain ng proxy ang na-filter na socket at isinusulat ang `policy.digest`.

Sa bagong install, bilang default, nilalagyan ng worker ng bakod ang mga earner app nito mula sa iyong LAN
(`auto` ang **LAN isolation**). Itakda sa **Yes** ang **Settings**, **Docker**,
**Preserve user defined networks**, kung hindi ay mananatiling down ang mga earner app
pagkatapos ng bawat reboot hanggang ibalik sila ng worker.

Ang install mula bago pa ang proxy ay nananatiling nasa hilaw na socket ang worker, dahil
hindi kailanman binabago ng Community Applications ang naka-install nang container. Para ilipat ito:

1. Ihinto ang `cashpilot-worker`.
2. Lagyan ng label ang ginawa ng lumang worker, para mapamahalaan pa rin ito ng worker
   sa likod ng proxy. Tumatakbo ito nang isang beses gamit ang hilaw na socket at saka lumalabas:

   Ginagamit ng halimbawang ito ang 3.x worker para sa migration bago ang upgrade.
   Pinapatakbo rin ng 4.0 worker ang migration na ito. Tinatawag ng command nitong
   `python -m app.owner_migrate` ang `cashpilot migrate-owners`.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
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
4. I-edit ang `cashpilot-worker`: tanggalin ang path na **Docker Socket**, at idagdag mula sa kasalukuyang template ang path na **Filtered socket**, ang `DOCKER_HOST` at ang extra parameter na `--label cashpilot.deployed-by=worker`. O tanggalin ang container at i-install muli ang template gamit ang parehong folder na **Data**. Itakda ang **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sa parehong bersyong `X.Y.Z` ng proxy. Itakda ang **Repository** ng dashboard sa `drumsergio/cashpilot:X.Y.Z`.

Ang mga template sa https://github.com/GeiserX/CashPilot/tree/main/unraid ay naka-pin ang dashboard, socket proxy at worker sa eksaktong release. Pinapanatili ng mga naka-install na container ang naka-save nilang image tag. Para mag-upgrade:

1. Mag-back up muna. Sundin ang [Mag-back up bago baguhin ang anuman](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). Nasa parehong disk ng data ang awtomatikong backup, kaya hindi nito napapalitan ang backup na ito. Sa Unraid, `cashpilot` ang pangalan ng container ng dashboard: kung saan `cashpilot-ui` ang nakasulat sa isang backup command, isulat ang `cashpilot`. Kung saan gumagamit ang isang hakbang ng `docker compose stop`, ihinto na lang ang mga container sa **Docker** page.
2. Ihinto ang `cashpilot-worker`.
3. Itakda ang **Repository** ng dashboard (`drumsergio/cashpilot:X.Y.Z`) sa target na bersyon at i-click ang **Apply**.
4. I-edit ang `cashpilot-socket-proxy` at itakda ang **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) sa target na bersyon, saka i-click ang **Apply**. (Kung nag-a-upgrade ka mula sa 3.x, burahin din ang **Post Arguments** `serve --config /config/sockguard.yaml` at tanggalin ang hindi na ginagamit na path na `/config` **Policy**; tingnan ang `UPGRADING.md`.)
5. I-edit ang `cashpilot-worker` at itakda ang **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sa parehong bersyon, saka i-click ang **Apply**.
6. Kung may mga worker ka sa ibang host, inihinto rin sila ng pag-backup. I-upgrade at paandarin muli ang mga ito: [I-upgrade ang bawat worker at ang socket proxy nito](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

Nasa **community** train ng TrueNAS ang CashPilotClub. Buksan ang Apps, pagkatapos ang Discover Apps,
at hanapin ang **CashPilot**.

Pinapanatili ang app definition sa
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) at nagpi-pin ito
ng eksaktong image digest. Ang sariling mga bot ng TrueNAS ang naglilipat dito sa mga bagong release, kaya maaaring
ilang release itong nahuhuli sa pinakabagong CashPilotClub.

Sa ngayon, direktang mina-mount ng worker nito ang Docker socket, nang walang socket proxy. Tinanggihan ng
katalogo ng TrueNAS ang isang proxy para sa iisang app na ito
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): gusto nito ng iisang disenyo ng socket proxy
para sa bawat app sa katalogo na gumagamit ng Docker socket. Hangga't wala pa iyon,
mag-install gamit ang Docker Compose kung gusto mo ang proxy
([Pagsisimula](getting-started.md)).

### Cosmos { #cosmos }

Nasa Cosmos ServApps market ang CashPilotClub sa pangalang **CashPilot**.
Nasa sariling repository ng market ang listing, sa
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
at nahuhuli ito sa iba pa naming paraan ng pag-install sa ngayon:

- Pinapatakbo nito ang `drumsergio/cashpilot:latest` at `drumsergio/cashpilot-worker:latest`,
  kaya nakukuha ng isang install ang anumang build na itinuturo ng mga tag na iyon sa oras na iyon.
- Direkta nitong mina-mount ang `/var/run/docker.sock` sa worker, nang walang socket
  proxy. Doon, may hawak na root sa host ang worker.

Naghihintay ng review ang isang pull request na nagdaragdag ng socket proxy at nagpi-pin ng mga image tag
([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Habang hindi pa ito naisasama, mag-install na lang gamit ang Docker Compose
([Pagsisimula](getting-started.md)).

### Umbrel { #umbrel }

Idagdag ang GeiserX community app store sa umbrelOS: buksan ang App Store, i-click
ang **⋯** menu, piliin ang **Community App Stores**, at i-paste ang
https://github.com/GeiserX/umbrel-app-store

Pagkatapos, i-install ang CashPilotClub mula sa store na iyon. Ini-install nito ang dashboard, ang Docker
socket proxy at isang worker na pinangalanang `umbrel`, kaya maaari kang mag-deploy ng mga earner app sa
Umbrel mismo. Ang proxy lang ang nagma-mount ng Docker socket ng umbrelOS, read-only, at
may bakod ang mga earner app mula sa iyong LAN at sa Umbrel. Ina-update ng Umbrel ang
worker kasabay ng app. Maaaring sumali ang mga worker sa ibang makina mula sa
Fleet page.

Sa unang pagbukas, gamitin ang password na ipinapakita ng Umbrel bilang setup token ng
CashPilotClub. Pagkatapos, pumili ng sarili mong password para sa may-ari ng CashPilotClub.

Bago mo i-uninstall ang app, tanggalin ang bawat earner app mula sa dashboard.
Ina-uninstall ng umbrelOS ang isang app nang walang hakbang na makapagtatanggal sa mga earner app, kaya
patuloy silang tatakbo nang wala ang worker na nagpapanatili sa bakod nila.
Tinatanggal ng [Ganap na pagtanggal ng CashPilotClub](uninstall.md#umbrel) ang anumang natira.

## Naghihintay ng review { #waiting-for-review }

### CasaOS { #casaos }

May bukas na pull request sa CasaOS app store:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Habang hindi pa ito naisasama, i-install ito bilang custom app: sa CasaOS piliin ang App Store,
pagkatapos ang Custom Install, pagkatapos ang Import, at i-paste ang laman ng
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Gumamit ng CasaOS 0.4.5 o mas bago.

Nagpi-pin ang file ng dashboard, socket proxy at worker sa iisang eksaktong
release. Panatilihing magkakapareho ang tatlong tag. Kasama sa proxy image ang policy
para sa worker na iyon.

## Handa na, hindi pa naisusumite { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Handa na ang package sa
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
pero wala pa sa Runtipi app store. Para magamit ito ngayon, idagdag ang GeiserX app
store sa Runtipi, sa ilalim ng **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Ini-install ng CashPilotClub app nito ang parehong socket proxy. Pinapanatili nito ang mga pangalan
ng serbisyo at mga data folder ng mga mas lumang bersyon nito, kaya pinapalitan ng isang update
ang mga iyon sa kanilang lugar.

## Iba pang sistema { #other-systems }

Para sa kahit anong ibang system, gamitin ang `docker-compose.yml` mula sa repository, gaya ng nasa
[Pagsisimula](getting-started.md).
