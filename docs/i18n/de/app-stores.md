---
source_hash: 07950ab5fb39
---
# App-Stores { #app-stores }

Du kannst CashPilot aus dem App-Store mehrerer Heimserver-Systeme installieren.
Pakete mit einem lokalen Worker installieren das Dashboard (`drumsergio/cashpilot`) und den Worker
(`drumsergio/cashpilot-worker`), der die Container der Dienste startet und stoppt.
Die Unraid-Vorlagen sowie die Pakete für CasaOS und Runtipi installieren zusätzlich
den Docker-Socket-Proxy aus `docker-compose.yml`, sodass ihr Worker
nie den rohen Docker-Socket hält. Die TrueNAS-App und
das Paket im offenen Pull Request für den CasaOS-App-Store binden den Docker-Socket
weiterhin direkt in den Worker ein.

Egal welchen Store du nutzt, halte das Dashboard in deinem LAN oder VPN. Es kann dem
Worker Befehle geben, und der Worker steuert Docker auf dem Host. Wo der Worker
den Socket selbst hält, ist das root auf dem Host.

## Heute gelistet { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid braucht eine Lizenz. Wenn du noch keine hast, kannst du sie über unseren [Empfehlungslink](https://unraid.net/pricing?via=b4de8c) kaufen. Empfehlungslink: CashPilotClub erhält 10 % des Lizenzpreises, ohne Mehrkosten für dich.

Suche im Tab Apps nach **CashPilot** und installiere drei Vorlagen:
`cashpilot` (das Dashboard), `cashpilot-socket-proxy` und `cashpilot-worker`.

Lass den Ordner **Policy** des Proxys auf seinem Standardwert,
`/mnt/user/appdata/cashpilot-socket-proxy`. Die Befehle unten, die Übersicht der
Vorlage und die Update-Schritte des Workers verwenden alle diesen Ordner. In einem
anderen Ordner findet der Proxy keine Richtlinie und bietet keinen Socket an.

1. Schreibe die Richtlinie des Proxys im Unraid-Terminal. Der Befehl steht in der
   Übersicht der Vorlage `cashpilot-socket-proxy`. Er schreibt
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` aus dem
   Image des Workers und gibt den Fingerabdruck der Richtlinie aus. Schlägt der
   Befehl fehl, hör hier auf. Wenn er erfolgreich war, verschiebe die Datei an ihren Platz.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. Installiere `cashpilot-socket-proxy`. Er ist der einzige Container, der
   `/var/run/docker.sock` einbindet, schreibgeschützt, und er hat kein Netzwerk.
3. Installiere `cashpilot`, dann `cashpilot-worker`. Setze bei beiden denselben
   `CASHPILOT_API_KEY` und trage den Fingerabdruck im Feld
   **Proxy policy fingerprint** des Workers ein. Worker und Proxy teilen sich den
   Host-Ordner `/var/run/cashpilot-docker`, in dem der Proxy den gefilterten
   Socket anbietet.

Der Worker sperrt seine Verdienst-Apps standardmäßig von deinem LAN ab (**LAN isolation** ist
`auto`). Setze **Settings**, **Docker**, **Preserve user defined networks** auf
**Yes**, sonst bleiben die Verdienst-Apps nach jedem Neustart außer Betrieb, bis der Worker
sie zurückverschiebt.

Eine Installation aus der Zeit vor dem Proxy lässt ihren Worker am rohen Socket, weil
Community Applications einen installierten Container nie ändert. So stellst du sie um:

1. Stoppe `cashpilot-worker`.
2. Versieh mit Labels, was der alte Worker angelegt hat, damit der Worker es hinter
   dem Proxy weiter verwalten kann. Das läuft einmal mit dem rohen Socket und beendet sich:

   Ersetze `X.Y.Z` durch die Version aus der aktuellen Worker-Vorlage.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. Bearbeite `cashpilot-worker`: Entferne den Pfad **Docker Socket** und füge aus der
   aktuellen Vorlage den Pfad **Filtered socket**, `DOCKER_HOST`, den Fingerabdruck und
   den zusätzlichen Parameter `--label cashpilot.deployed-by=worker` hinzu. Oder
   entferne den Container und installiere die Vorlage erneut mit demselben
   Ordner **Data**.
   Setze **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) auf dieselbe Version `X.Y.Z` wie die Richtlinie.
   Setze **Repository** beim Dashboard auf `drumsergio/cashpilot:X.Y.Z`.

Die Vorlagen unter https://github.com/GeiserX/CashPilot/tree/main/unraid legen eine genaue Version für Dashboard und Worker fest. Installierte Container behalten ihre gespeicherten Image-Tags. Halte beim Upgrade zuerst den Worker an und hole den Richtlinienbefehl für seine Zielversion aus der aktuellen Proxy-Vorlage.

1. Führe den Richtlinien-Befehl erneut aus. Er entfernt jeden Kandidaten aus einem
   früheren Lauf, bevor er einen neuen schreibt. Schlägt der Befehl fehl, hör hier auf.
2. Vergleiche die beiden Dateien und lies, was sich ändert:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Wenn du den Diff geprüft hast, führe diesen Befehl separat aus, um die neue Datei
   an ihren Platz zu verschieben.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   Starte nach dem Aktivieren der Richtlinie `cashpilot-socket-proxy` neu. Setze beim Worker **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) auf die Zielversion und **Proxy policy fingerprint** auf den neuen Fingerabdruck. Übernimm beide Änderungen zusammen. Setze **Repository** (`drumsergio/cashpilot:X.Y.Z`) beim Dashboard auf dieselbe Version.

### TrueNAS SCALE { #truenas-scale }

CashPilot ist im **community**-Train von TrueNAS. Öffne Apps, dann Discover Apps,
und suche nach **CashPilot**.

Die App-Definition wird unter
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot gepflegt und legt
einen genauen Image-Digest fest. Die eigenen Bots von TrueNAS heben sie auf neue Releases, daher kann sie
ein paar Releases hinter dem neuesten CashPilot liegen.

### Umbrel { #umbrel }

Füge in umbrelOS den Community-App-Store von GeiserX hinzu: Öffne den App Store, klicke
auf das Menü **⋯**, wähle **Community App Stores** und füge
https://github.com/GeiserX/umbrel-app-store
ein.

Installiere dann CashPilot aus diesem Store. Es installiert nur das Dashboard,
über das App-Gateway von Umbrel. Verwende beim ersten Öffnen das Passwort, das
Umbrel anzeigt, als CashPilot-Einrichtungstoken. Wähle dann dein eigenes
CashPilot-Eigentümer-Passwort. Um Verdienst-Apps auszuführen, verbinde auf der Seite Flotte
einen Worker auf einem separaten Linux-Rechner oder einer virtuellen Maschine.

## Warten auf Prüfung { #waiting-for-review }

### CasaOS { #casaos }

Ein Pull Request für den CasaOS-App-Store ist offen:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Bis er gemergt ist, installierst du es als eigene App: Wähle in CasaOS App Store,
dann Custom Install, dann Import, und füge den Inhalt von
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml
ein.

Es braucht CasaOS 0.4.5 oder neuer: Ab diesem Release baut sein App-Manager auf
Docker Compose 2.23 auf, das die Richtlinie des Socket-Proxys aus der Datei liest.
Ältere Versionen verwerfen sie, und der Worker kann Docker dann nicht erreichen.

Diese Datei legt ein genaues Release fest. Setze vor dem Import beide Image-Tags
(`drumsergio/cashpilot` und `drumsergio/cashpilot-worker`) auf das neueste
Release von https://github.com/GeiserX/CashPilot/releases. Die Proxy-Richtlinie
in der Datei folgt `main`; meldet die Statusseite des Workers, dass seine Richtlinie
veraltet ist, importiere die Datei erneut.

## Vorbereitet, noch nicht eingereicht { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Das Paket liegt fertig in
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
bereit, ist aber noch nicht im Runtipi-App-Store. Um es jetzt zu nutzen, füge in Runtipi
unter **Settings**, **App stores** den App-Store von GeiserX hinzu:
https://github.com/GeiserX/runtipi-appstore

Seine CashPilot-App installiert denselben Socket-Proxy. Sie behält die Dienstnamen
und Datenordner ihrer älteren Versionen, sodass ein Update sie an Ort und Stelle ersetzt.

## Andere Systeme { #other-systems }

Für jedes andere System verwendest du `docker-compose.yml` aus dem Repository, wie unter
[Erste Schritte](getting-started.md).
