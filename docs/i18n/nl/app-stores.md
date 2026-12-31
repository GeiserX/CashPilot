---
source_hash: 0aca8b8904ef
---
# App stores { #app-stores }

Je kunt CashPilotClub installeren vanuit de app store van verschillende thuisserversystemen.
Pakketten met een lokale worker installeren het dashboard (`drumsergio/cashpilot`) en de worker
(`drumsergio/cashpilot-worker`), die de dienstcontainers start en stopt.
De Unraid-templates, de Umbrel-app en de CasaOS- en Runtipi-pakketten installeren ook
de Docker-socket-proxy uit `docker-compose.yml`, zodat hun worker
nooit de kale Docker-socket in handen heeft. De TrueNAS-app, de Cosmos-vermelding en
het pakket in de openstaande pull request voor de CasaOS-app store mounten de Docker-socket
nog steeds rechtstreeks in de worker.

Welke store je ook gebruikt, houd het dashboard op je LAN of VPN. Het kan
de worker aansturen, en de worker bestuurt Docker op de host. Waar de worker
de socket zelf vasthoudt, is dat root op de host.

## Nu vermeld { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid heeft een licentie nodig. Heb je er nog geen, dan kun je die kopen via onze [doorverwijzingslink](https://unraid.net/pricing?via=b4de8c). Doorverwijzingslink: CashPilotClub kan een commissie ontvangen zonder extra kosten voor jou.

Zoek naar **CashPilot** in het tabblad Apps en installeer drie templates:
`cashpilot` (het dashboard), `cashpilot-socket-proxy` en `cashpilot-worker`.

1. Installeer `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Dit is de enige container die `/var/run/docker.sock` koppelt, alleen-lezen, heeft geen netwerk en heeft het sockguard-beleid met zijn digest in de image ingebouwd.
2. Installeer `cashpilot` en daarna `cashpilot-worker`. Zet op beide dezelfde `CASHPILOT_API_KEY`. De worker en de proxy delen de hostmap `/var/run/cashpilot-docker`, waar de proxy de gefilterde socket aanbiedt en `policy.digest` schrijft.

Bij een nieuwe installatie schermt de worker zijn verdien-apps standaard af van je LAN (**LAN isolation** is
`auto`). Zet **Settings**, **Docker**, **Preserve user defined networks** op
**Yes**, anders blijven de verdien-apps na elke herstart uit totdat de worker
ze terugzet.

Een installatie van vóór de proxy houdt haar worker op de kale socket, omdat
Community Applications een geïnstalleerde container nooit wijzigt. Zo zet je hem over:

1. Stop `cashpilot-worker`.
2. Label wat de oude worker heeft aangemaakt, zodat de worker het achter de proxy
   nog kan beheren. Dit draait één keer met de kale socket en stopt dan:

   Dit voorbeeld gebruikt de 3.x-worker voor de migratie vóór de upgrade.
   De 4.0-worker voert deze migratie ook uit. Zijn opdracht `python -m app.owner_migrate`
   roept `cashpilot migrate-owners` aan.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Van elk volume dat de opdracht verplaatst, bewaart ze een kopie als `<volume>-pre-isolation`.
   Controleer dat ze is geslaagd: `echo $?` direct daarna moet `0` tonen. Toont het
   iets anders, lees dan de uitvoer van de opdracht, los de oorzaak op en voer
   dezelfde opdracht opnieuw uit. Elke stap wordt vastgelegd in de map `cashpilot-migrate`,
   dus een nieuwe poging maakt af wat de mislukte poging begon. Installeer
   de proxy pas als de opdracht eindigt met `0`.

   Lees daarna de laatste regel van de uitvoer. *Migration complete* betekent dat de
   worker alles achter de proxy kan beheren. *Migration done, with N
   thing(s) left as they were* betekent dat de opdracht iets vond dat ze niet kon
   verplaatsen, zoals een volume of netwerk dat ook wordt gebruikt door een container die de worker niet
   heeft uitgerold. De regels erboven noemen elk ervan en de opdracht die het
   vrijmaakt. Voer die opdrachten en de migratie opnieuw uit, totdat de laatste regel
   *Migration complete* zegt. Iets wat je laat zoals het was blijft werken, maar
   de worker kan het niet achter de proxy beheren.
3. Installeer `cashpilot-socket-proxy` zoals hierboven.
4. Bewerk `cashpilot-worker`: verwijder het pad **Docker Socket** en voeg uit de huidige template het pad **Filtered socket**, `DOCKER_HOST` en de extra parameter `--label cashpilot.deployed-by=worker` toe. Of verwijder de container en installeer de template opnieuw met dezelfde map **Data**. Zet **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) op dezelfde versie `X.Y.Z` als de proxy. Zet de **Repository** van het dashboard op `drumsergio/cashpilot:X.Y.Z`.

De templates op https://github.com/GeiserX/CashPilot/tree/main/unraid zetten het dashboard, de socketproxy en de worker vast op een exacte release. Geïnstalleerde containers houden hun opgeslagen image-tags. Zo upgrade je:

1. Maak eerst een back-up. Volg [Maak een back-up voordat je iets wijzigt](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). De automatische back-up staat op dezelfde schijf als de gegevens en vervangt deze dus niet. Op Unraid heet de dashboardcontainer `cashpilot`: waar een back-upopdracht `cashpilot-ui` zegt, schrijf je `cashpilot`. Waar een stap `docker compose stop` gebruikt, stop je de containers in plaats daarvan op de pagina **Docker**.
2. Stop `cashpilot-worker`.
3. Zet de **Repository** van het dashboard (`drumsergio/cashpilot:X.Y.Z`) op de doelversie en klik op **Apply**.
4. Bewerk `cashpilot-socket-proxy`, zet **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) op de doelversie en klik op **Apply**. (Kom je van 3.x, maak dan ook **Post Arguments** `serve --config /config/sockguard.yaml` leeg en verwijder het ongebruikte pad `/config` **Policy**; zie `UPGRADING.md`.)
5. Bewerk `cashpilot-worker`, zet **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) op dezelfde versie en klik op **Apply**.
6. Heb je workers op andere hosts, dan heeft de back-up die ook gestopt. Werk ze bij en start ze weer: [Werk elke worker en zijn socketproxy bij](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub staat in de **community**-train van TrueNAS. Open Apps, daarna Discover Apps,
en zoek naar **CashPilot**.

De app-definitie wordt bijgehouden op
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) en pint
een exacte image-digest. De eigen bots van TrueNAS zetten hem over naar nieuwe releases, dus hij kan
een paar releases achterlopen op de nieuwste CashPilotClub.

Op dit moment mount de worker ervan de Docker-socket rechtstreeks, zonder socket-proxy. De
TrueNAS-catalogus heeft een proxy voor alleen deze app afgewezen
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): ze wil één ontwerp voor een socket-proxy
voor elke app in de catalogus die de Docker-socket gebruikt. Tot dat er is,
installeer je met Docker Compose als je de proxy wilt
([Aan de slag](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub staat in de Cosmos ServApps-markt onder de naam **CashPilot**.
De vermelding staat in de eigen repository van de markt, op
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
en loopt op dit moment achter op onze andere installaties:

- Ze draait `drumsergio/cashpilot:latest` en `drumsergio/cashpilot-worker:latest`,
  dus een installatie krijgt de build waar die tags op dat moment naar verwijzen.
- Ze mount `/var/run/docker.sock` rechtstreeks in de worker, zonder
  socket-proxy. Daar heeft de worker root op de host.

Een pull request die de socket-proxy toevoegt en de image-tags vastzet, wacht
op beoordeling ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Tot die is samengevoegd, installeer je in plaats daarvan met Docker Compose
([Aan de slag](getting-started.md)).

### Umbrel { #umbrel }

Voeg de community-app store van GeiserX toe in umbrelOS: open de App Store, klik op
het menu **⋯**, kies **Community App Stores** en plak
https://github.com/GeiserX/umbrel-app-store

Installeer daarna CashPilotClub vanuit die store. Dit installeert het dashboard, de
Docker-socket-proxy en een worker met de naam `umbrel`, zodat je verdien-apps op de
Umbrel zelf kunt uitrollen. Alleen de proxy mount de Docker-socket van umbrelOS, alleen-lezen, en
de verdien-apps zijn afgeschermd van je LAN en de Umbrel. Umbrel werkt de
worker samen met de app bij. Workers op andere machines kunnen zich aansluiten vanaf de
pagina Vloot.

Gebruik bij de eerste start het wachtwoord dat Umbrel toont als CashPilotClub-installatietoken.
Kies daarna een eigen eigenaarswachtwoord voor CashPilotClub.

Verwijder elke verdien-app via het dashboard voordat je de app verwijdert.
umbrelOS verwijdert een app zonder een stap die de verdien-apps zou kunnen verwijderen, dus
ze zouden blijven draaien zonder de worker die hun afscherming in stand houdt.
[CashPilotClub volledig verwijderen](uninstall.md#umbrel) verwijdert wat er nog over is.

## Wacht op beoordeling { #waiting-for-review }

### CasaOS { #casaos }

Er staat een pull request open bij de CasaOS-app store:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Tot die is samengevoegd, installeer je het als eigen app: kies in CasaOS App Store,
daarna Custom Install, daarna Import, en plak de inhoud van
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Gebruik CasaOS 0.4.5 of nieuwer.

Het bestand pint het dashboard, de socket-proxy en de worker op dezelfde exacte
release. Houd alle drie de tags gelijk. De proxy-image bevat het beleid
voor die worker.

## Voorbereid, nog niet ingediend { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Het pakket staat klaar in
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
maar nog niet in de Runtipi-app store. Wil je het nu gebruiken, voeg dan de GeiserX-app
store toe in Runtipi, onder **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

De CashPilotClub-app daarin installeert dezelfde socket-proxy. Hij behoudt de dienstnamen
en gegevensmappen van zijn oudere versies, dus een update vervangt ze ter plekke.

## Andere systemen { #other-systems }

Gebruik voor elk ander systeem `docker-compose.yml` uit de repository, zoals in
[Aan de slag](getting-started.md).
