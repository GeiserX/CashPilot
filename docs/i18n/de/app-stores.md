---
source_hash: 0aca8b8904ef
---
# App-Stores { #app-stores }

Du kannst CashPilotClub aus dem App-Store mehrerer Heimserver-Systeme installieren.
Pakete mit einem lokalen Worker installieren das Dashboard (`drumsergio/cashpilot`) und den Worker
(`drumsergio/cashpilot-worker`), der die Container der Dienste startet und stoppt.
Die Unraid-Vorlagen, die Umbrel-App sowie die Pakete für CasaOS und Runtipi installieren zusätzlich
den Docker-Socket-Proxy aus `docker-compose.yml`, sodass ihr Worker
nie den rohen Docker-Socket hält. Die TrueNAS-App, der Cosmos-Eintrag und
das Paket im offenen Pull Request für den CasaOS-App-Store binden den Docker-Socket
weiterhin direkt in den Worker ein.

Egal welchen Store du nutzt, halte das Dashboard in deinem LAN oder VPN. Es kann dem
Worker Befehle geben, und der Worker steuert Docker auf dem Host. Wo der Worker
den Socket selbst hält, ist das root auf dem Host.

## Heute gelistet { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid braucht eine Lizenz. Wenn du noch keine hast, kannst du sie über unseren [Empfehlungslink](https://unraid.net/pricing?via=b4de8c) kaufen. Empfehlungslink: CashPilotClub kann eine Provision erhalten, ohne dass dir zusätzliche Kosten entstehen.

Suche im Tab Apps nach **CashPilot** und installiere drei Vorlagen:
`cashpilot` (das Dashboard), `cashpilot-socket-proxy` und `cashpilot-worker`.

1. Installiere `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Er ist der einzige Container, der `/var/run/docker.sock` einbindet, schreibgeschützt, hat kein Netzwerk und bringt die sockguard-Richtlinie samt Digest fest im Image mit.
2. Installiere `cashpilot`, dann `cashpilot-worker`. Setze bei beiden denselben `CASHPILOT_API_KEY`. Worker und Proxy teilen sich den Host-Ordner `/var/run/cashpilot-docker`, in dem der Proxy den gefilterten Socket anbietet und `policy.digest` schreibt.

Bei einer Neuinstallation sperrt der Worker seine Verdienst-Apps standardmäßig von deinem LAN ab (**LAN isolation** ist
`auto`). Setze **Settings**, **Docker**, **Preserve user defined networks** auf
**Yes**, sonst bleiben die Verdienst-Apps nach jedem Neustart außer Betrieb, bis der Worker
sie zurückverschiebt.

Eine Installation aus der Zeit vor dem Proxy lässt ihren Worker am rohen Socket, weil
Community Applications einen installierten Container nie ändert. So stellst du sie um:

1. Stoppe `cashpilot-worker`.
2. Versieh mit Labels, was der alte Worker angelegt hat, damit der Worker es hinter
   dem Proxy weiter verwalten kann. Das läuft einmal mit dem rohen Socket und beendet sich:

   Dieses Beispiel nutzt für die Migration vor dem Upgrade den Worker 3.x.
   Der Worker 4.0 führt diese Migration ebenfalls aus. Sein Befehl `python -m app.owner_migrate`
   ruft `cashpilot migrate-owners` auf.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Er behält von jedem Volume, das er verschiebt, eine Kopie als `<volume>-pre-isolation`.
   Prüfe, ob er erfolgreich war: `echo $?` direkt danach muss `0` ausgeben. Gibt es
   etwas anderes aus, lies die Ausgabe des Befehls, behebe die Ursache und führe
   denselben Befehl erneut aus. Jeder Schritt wird im Ordner `cashpilot-migrate`
   festgehalten, sodass ein erneuter Lauf zu Ende bringt, was der fehlgeschlagene
   begonnen hat. Installiere den Proxy erst, wenn der Befehl mit `0` endet.

   Lies dann die letzte Zeile seiner Ausgabe. *Migration complete* bedeutet, dass der
   Worker alles hinter dem Proxy verwalten kann. *Migration done, with N
   thing(s) left as they were* bedeutet, dass der Befehl etwas gefunden hat, das er nicht
   verschieben konnte, etwa ein Volume oder Netzwerk, das auch ein Container nutzt, den
   der Worker nicht bereitgestellt hat. Die Zeilen darüber nennen jedes davon und den
   Befehl, der es freigibt. Führe diese Befehle und die Migration erneut aus, bis die
   letzte Zeile *Migration complete* lautet. Was du so lässt, wie es war, läuft weiter,
   aber der Worker kann es hinter dem Proxy nicht verwalten.
3. Installiere `cashpilot-socket-proxy` wie oben.
4. Bearbeite `cashpilot-worker`: Entferne den Pfad **Docker Socket** und füge aus der aktuellen Vorlage den Pfad **Filtered socket**, `DOCKER_HOST` und den zusätzlichen Parameter `--label cashpilot.deployed-by=worker` hinzu. Oder entferne den Container und installiere die Vorlage erneut mit demselben Ordner **Data**. Setze **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) auf dieselbe Version `X.Y.Z` wie beim Proxy. Setze **Repository** beim Dashboard auf `drumsergio/cashpilot:X.Y.Z`.

Die Vorlagen unter https://github.com/GeiserX/CashPilot/tree/main/unraid legen Dashboard, Socket-Proxy und Worker auf ein genaues Release fest. Installierte Container behalten ihre gespeicherten Image-Tags. So führst du ein Upgrade durch:

1. Erstelle zuerst eine Sicherung. Folge [Vor jeder Änderung sichern](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). Die automatische Sicherung liegt auf demselben Datenträger wie die Daten und ersetzt diese deshalb nicht. Unter Unraid heißt der Dashboard-Container `cashpilot`: Wo in einem Sicherungsbefehl `cashpilot-ui` steht, schreibe `cashpilot`. Wo ein Schritt `docker compose stop` verwendet, stoppe die Container stattdessen auf der Seite **Docker**.
2. Stoppe `cashpilot-worker`.
3. Setze **Repository** (`drumsergio/cashpilot:X.Y.Z`) beim Dashboard auf die Zielversion und klicke auf **Apply**.
4. Bearbeite `cashpilot-socket-proxy`, setze **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) auf die Zielversion und klicke dann auf **Apply**. (Kommst du von 3.x, leere außerdem **Post Arguments** `serve --config /config/sockguard.yaml` und entferne den ungenutzten Pfad `/config` **Policy**; siehe `UPGRADING.md`.)
5. Bearbeite `cashpilot-worker`, setze **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) auf dieselbe Version und klicke dann auf **Apply**.
6. Wenn du Worker auf anderen Hosts hast, hat die Sicherung auch sie gestoppt. Aktualisiere sie und starte sie wieder: [Jeden Worker und seinen Socket-Proxy aktualisieren](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub ist im **community**-Train von TrueNAS. Öffne Apps, dann Discover Apps,
und suche nach **CashPilot**.

Die App-Definition wird unter
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) gepflegt und legt
einen genauen Image-Digest fest. Die eigenen Bots von TrueNAS heben sie auf neue Releases, daher kann sie
ein paar Releases hinter dem neuesten CashPilotClub liegen.

Heute bindet ihr Worker den Docker-Socket direkt ein, ohne Socket-Proxy. Der
TrueNAS-Katalog hat einen Proxy nur für diese eine App abgelehnt
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): Er will ein einziges Socket-Proxy-Design
für alle Apps im Katalog, die den Docker-Socket nutzen. Bis es das gibt,
installiere mit Docker Compose, wenn du den Proxy willst
([Erste Schritte](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub ist im ServApps-Markt von Cosmos unter dem Namen **CashPilot** gelistet.
Der Eintrag liegt im eigenen Repository des Markts, unter
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
und hinkt unseren anderen Installationswegen heute hinterher:

- Er nutzt `drumsergio/cashpilot:latest` und `drumsergio/cashpilot-worker:latest`,
  eine Installation bekommt also den Build, auf den diese Tags gerade zeigen.
- Er bindet `/var/run/docker.sock` direkt in den Worker ein, ohne
  Socket-Proxy. Dort hat der Worker root auf dem Host.

Ein Pull Request, der den Socket-Proxy ergänzt und die Image-Tags festlegt, wartet
auf Prüfung ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Bis er gemergt ist, installiere stattdessen mit Docker Compose
([Erste Schritte](getting-started.md)).

### Umbrel { #umbrel }

Füge in umbrelOS den Community-App-Store von GeiserX hinzu: Öffne den App Store, klicke
auf das Menü **⋯**, wähle **Community App Stores** und füge Folgendes ein:
https://github.com/GeiserX/umbrel-app-store

Installiere dann CashPilotClub aus diesem Store. Das installiert das Dashboard, den
Docker-Socket-Proxy und einen Worker namens `umbrel`, sodass du Verdienst-Apps auf dem
Umbrel selbst bereitstellen kannst. Nur der Proxy bindet den Docker-Socket von umbrelOS ein, schreibgeschützt, und
die Verdienst-Apps sind von deinem LAN und dem Umbrel abgesperrt. Umbrel aktualisiert den
Worker zusammen mit der App. Worker auf anderen Rechnern können über die
Fleet-Seite beitreten.

Verwende beim ersten Öffnen das von Umbrel angezeigte Passwort als CashPilotClub-Einrichtungstoken.
Wähle dann dein eigenes CashPilotClub-Eigentümerpasswort.

Entferne jede Verdienst-App über das Dashboard, bevor du die App deinstallierst.
umbrelOS deinstalliert eine App ohne einen Schritt, der die Verdienst-Apps entfernen könnte. Sie
würden also ohne den Worker weiterlaufen, der ihre Sperre aufrechterhält.
[CashPilotClub vollständig entfernen](uninstall.md#umbrel) entfernt alle, die noch übrig sind.

## Warten auf Prüfung { #waiting-for-review }

### CasaOS { #casaos }

Ein Pull Request für den CasaOS-App-Store ist offen:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Bis er gemergt ist, installierst du es als eigene App: Wähle in CasaOS App Store,
dann Custom Install, dann Import, und füge den Inhalt von
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml
ein.

Verwende CasaOS 0.4.5 oder neuer.

Die Datei legt Dashboard, Socket-Proxy und Worker auf dasselbe genaue
Release fest. Halte alle drei Tags auf demselben Stand. Das Proxy-Image enthält die Richtlinie
für diesen Worker.

## Vorbereitet, noch nicht eingereicht { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Das Paket liegt fertig in
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
bereit, ist aber noch nicht im Runtipi-App-Store. Um es jetzt zu nutzen, füge in Runtipi
unter **Settings**, **App stores** den App-Store von GeiserX hinzu:
https://github.com/GeiserX/runtipi-appstore

Seine CashPilotClub-App installiert denselben Socket-Proxy. Sie behält die Dienstnamen
und Datenordner ihrer älteren Versionen, sodass ein Update sie an Ort und Stelle ersetzt.

## Andere Systeme { #other-systems }

Für jedes andere System verwendest du `docker-compose.yml` aus dem Repository, wie unter
[Erste Schritte](getting-started.md).
