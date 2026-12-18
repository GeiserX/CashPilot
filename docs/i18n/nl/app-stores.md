---
source_hash: 07950ab5fb39
---
# App stores { #app-stores }

Je kunt CashPilot installeren vanuit de app store van verschillende thuisserversystemen.
Pakketten met een lokale worker installeren het dashboard (`drumsergio/cashpilot`) en de worker
(`drumsergio/cashpilot-worker`), die de dienstcontainers start en stopt.
De Unraid-templates en de CasaOS- en Runtipi-pakketten installeren ook
de Docker-socket-proxy uit `docker-compose.yml`, zodat hun worker
nooit de kale Docker-socket in handen heeft. De TrueNAS-app en
het pakket in de openstaande pull request voor de CasaOS-app store mounten de Docker-socket
nog steeds rechtstreeks in de worker.

Welke store je ook gebruikt, houd het dashboard op je LAN of VPN. Het kan
de worker aansturen, en de worker bestuurt Docker op de host. Waar de worker
de socket zelf vasthoudt, is dat root op de host.

## Nu vermeld { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid heeft een licentie nodig. Heb je er nog geen, dan kun je die kopen via onze [doorverwijzingslink](https://unraid.net/pricing?via=b4de8c). Doorverwijzingslink: CashPilotClub krijgt 10% van de licentieprijs, zonder extra kosten voor jou.

Zoek naar **CashPilot** in het tabblad Apps en installeer drie templates:
`cashpilot` (het dashboard), `cashpilot-socket-proxy` en `cashpilot-worker`.

Laat de map **Policy** van de proxy op de standaardwaarde staan,
`/mnt/user/appdata/cashpilot-socket-proxy`. De opdrachten hieronder, het overzicht
van het template en de updatestappen van de worker gebruiken allemaal die map. In een andere map
vindt de proxy geen beleid en biedt hij geen socket aan.

1. Schrijf het beleid van de proxy vanuit de Unraid-terminal. De opdracht staat in het
   overzicht van het template `cashpilot-socket-proxy`. Ze schrijft
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` uit de
   worker-image en toont de vingerafdruk van het beleid. Mislukt de opdracht,
   stop dan hier. Zet het bestand op zijn plaats nadat ze is geslaagd.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. Installeer `cashpilot-socket-proxy`. Het is de enige container die
   `/var/run/docker.sock` mount, alleen-lezen, en hij heeft geen netwerk.
3. Installeer `cashpilot`, daarna `cashpilot-worker`. Stel op beide dezelfde
   `CASHPILOT_API_KEY` in, en zet de vingerafdruk in **Proxy policy fingerprint**
   van de worker. De worker en de proxy delen de hostmap
   `/var/run/cashpilot-docker`, waar de proxy de gefilterde
   socket aanbiedt.

De worker schermt zijn verdien-apps standaard af van je LAN (**LAN isolation** is
`auto`). Zet **Settings**, **Docker**, **Preserve user defined networks** op
**Yes**, anders blijven de verdien-apps na elke herstart uit totdat de worker
ze terugzet.

Een installatie van vóór de proxy houdt haar worker op de kale socket, omdat
Community Applications een geïnstalleerde container nooit wijzigt. Zo zet je hem over:

1. Stop `cashpilot-worker`.
2. Label wat de oude worker heeft aangemaakt, zodat de worker het achter de proxy
   nog kan beheren. Dit draait één keer met de kale socket en stopt dan:

   Vervang `X.Y.Z` door de versie uit de huidige worker-template.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. Bewerk `cashpilot-worker`: verwijder het pad **Docker Socket**, en voeg het
   pad **Filtered socket**, `DOCKER_HOST`, de vingerafdruk en de extra parameter
   `--label cashpilot.deployed-by=worker` uit het huidige
   template toe. Of verwijder de container en installeer het template opnieuw met
   dezelfde map **Data**.
   Zet **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) op dezelfde versie `X.Y.Z` als die voor het beleid.
   Zet **Repository** van het dashboard op `drumsergio/cashpilot:X.Y.Z`.

De sjablonen op https://github.com/GeiserX/CashPilot/tree/main/unraid zetten het dashboard en de worker vast op een specifieke release. Geïnstalleerde containers behouden hun image-tag. Stop voor een upgrade eerst de worker en haal het beleidscommando voor de doelversie uit het huidige proxysjabloon.

1. Voer de beleidsopdracht opnieuw uit. Ze verwijdert elke kandidaat van een eerdere uitvoering
   voordat ze een nieuwe schrijft. Mislukt de opdracht, stop dan hier.
2. Vergelijk de twee bestanden en lees wat er verandert:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Voer na het bekijken van de diff deze opdracht apart uit om het nieuwe bestand
   op zijn plaats te zetten.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   Start na het activeren van het beleid `cashpilot-socket-proxy` opnieuw. Zet bij de worker **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) op de doelversie en **Proxy policy fingerprint** op de nieuwe vingerafdruk. Pas beide wijzigingen samen toe. Zet **Repository** (`drumsergio/cashpilot:X.Y.Z`) van het dashboard op dezelfde versie.

### TrueNAS SCALE { #truenas-scale }

CashPilot staat in de **community**-train van TrueNAS. Open Apps, daarna Discover Apps,
en zoek naar **CashPilot**.

De app-definitie wordt bijgehouden op
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot en pint
een exacte image-digest. De eigen bots van TrueNAS zetten hem over naar nieuwe releases, dus hij kan
een paar releases achterlopen op de nieuwste CashPilot.

### Umbrel { #umbrel }

Voeg de community-app store van GeiserX toe in umbrelOS: open de App Store, klik op
het menu **⋯**, kies **Community App Stores** en plak
https://github.com/GeiserX/umbrel-app-store

Installeer daarna CashPilot vanuit die store. Het installeert alleen het dashboard,
via de appgateway van Umbrel. Gebruik bij de eerste keer openen het wachtwoord dat
Umbrel toont als CashPilot-installatietoken. Kies daarna een eigen eigenaarswachtwoord
voor CashPilot. Verbind vanuit de vlootpagina (Fleet) een worker op een aparte Linux-machine
of virtuele machine om verdien-apps uit te voeren.

## Wacht op beoordeling { #waiting-for-review }

### CasaOS { #casaos }

Er staat een pull request open bij de CasaOS-app store:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Tot die is samengevoegd, installeer je het als eigen app: kies in CasaOS App Store,
daarna Custom Install, daarna Import, en plak de inhoud van
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Het vereist CasaOS 0.4.5 of nieuwer: vanaf die release is de appbeheerder gebouwd op
Docker Compose 2.23, dat het beleid van de socket-proxy uit het bestand leest.
Oudere versies laten het weg, en de worker kan Docker dan niet bereiken.

Dat bestand pint een exacte release. Zet vóór het importeren beide image-tags
(`drumsergio/cashpilot` en `drumsergio/cashpilot-worker`) op de nieuwste
release van https://github.com/GeiserX/CashPilot/releases. Het proxybeleid
in het bestand volgt `main`; meldt de statuspagina van de worker dat zijn beleid
verouderd is, importeer het bestand dan opnieuw.

## Voorbereid, nog niet ingediend { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Het pakket staat klaar in
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
maar nog niet in de Runtipi-app store. Wil je het nu gebruiken, voeg dan de GeiserX-app
store toe in Runtipi, onder **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

De CashPilot-app daarin installeert dezelfde socket-proxy. Hij behoudt de dienstnamen
en gegevensmappen van zijn oudere versies, dus een update vervangt ze ter plekke.

## Andere systemen { #other-systems }

Gebruik voor elk ander systeem `docker-compose.yml` uit de repository, zoals in
[Aan de slag](getting-started.md).
