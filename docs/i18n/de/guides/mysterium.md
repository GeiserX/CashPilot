---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Kategorie:** Bandbreite teilen | **Status:** Aktiv
>
> **Website:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

## Beschreibung { #description }

MystNodes (Mysterium Network) ist ein dezentrales VPN- und Proxy-Netzwerk auf Blockchain-Grundlage. Du verdienst MYST-Token, indem du einen Node betreibst, der Nutzern VPN-, Proxy- und Data-Scraping-Dienste bereitstellt. Er benötigt die Capabilities NET_ADMIN, SETUID und SETGID sowie ein TUN-Gerät, das er in seinem eigenen Netzwerk-Namespace auf der abgesperrten Bridge der Verdienst-App verwendet. Eine eingebaute Web-UI dient der Node-Verwaltung. Funktioniert sowohl mit Residential- als auch mit VPS-Verbindungen, aber der Empfehlungsbonus wird nur für Nodes mit einer Residential-IP gezahlt.

## Einnahmen-Schätzung { #earning-estimates }

| Kennzahl | Wert |
|--------|-------|
| Monatliche Spanne | $0 bis $10 (Schätzung) |
| Pro | Gerät |
| Mindestauszahlung | 5 MYST |
| Auszahlungshäufigkeit | Automatische On-Chain-Abrechnung, sobald ein Node 5 MYST unabgerechnet hält |
| Zahlungsmethoden | Krypto |

> Einnahmen in MYST-Token. Residential-IPs verdienen deutlich mehr. Die Node-WebUI zur Verwaltung läuft auf Port 4449 und wird nur auf der Maschine veröffentlicht, auf der sie läuft (127.0.0.1). Von einer anderen Maschine aus öffnest du zuerst einen SSH-Tunnel (`ssh -L 4449:127.0.0.1:4449 <host>`, dann `http://127.0.0.1:4449` im Browser) oder setzt einen Reverse Proxy davor (siehe **WebUI address** unten). VPSs werden akzeptiert. Wichtig: Lege nach dem ersten Start über die Node-WebUI oder CLI dein Beneficiary-Wallet (Abrechnungs-Wallet) so fest, dass es zu deinem mystnodes.com-Konto passt -- dadurch werden die On-Chain-Einnahmen mit deinem Cloud-Dashboard verknüpft.

> **Ein Node pro öffentlicher IP.** Mysterium erzwingt strikt einen aktiven Node pro öffentlicher IP-Adresse. Weitere Nodes mit derselben IP werden als offline angezeigt und verdienen nichts. Betreibe keinen Node auf einem Telefon, wenn bereits ein Docker-Node im selben Netzwerk läuft. Verwende für weitere Nodes separate öffentliche IPs (z. B. Dual-WAN oder verschiedene Standorte). Die Seite **Fleet** (Flotte) warnt, bevor ein zweiter Node hinter einer Adresse bereitgestellt wird, die bereits einen hat.

> **Portweiterleitung empfohlen.** Leite den UDP-Bereich des Nodes weiter, um die Einnahmen zu maximieren; siehe **Port forwarding** unten. Ohne Weiterleitung können sich viele VPN- und Proxy-Sitzungen nicht verbinden, was die Einnahmen senkt. Der Node läuft auf der abgesperrten Bridge von CashPilotClub oder in deinem eigenen Netzwerk (`CASHPILOT_CONTAINER_NETWORK`), dessen Firewall-Regeln du selbst bereitstellen musst (siehe [Isolierung](../isolation.md)), mit den Capabilities `NET_ADMIN`, `SETUID` und `SETGID`.

## Auszahlen { #cashing-out }

Du musst keine Schaltfläche betätigen. Jeder Node rechnet auf Polygon selbst ab, sobald er 5 MYST unabgerechnet hält. Etwa 21 % gehen als Gebühren ab (die Hermes-Gebühr von 20 % plus eine kleine Transaktionsgebühr), sodass pro Abrechnung ungefähr 3,9 MYST das Beneficiary-Wallet erreichen. Die TequilAPI jedes Nodes listet seine Abrechnungen unter /transactor/settle/history auf. Die Angabe „total earnings“ auf MystNodes umfasst nur die letzten 30 Tage; sie ist weder ein Guthaben noch eine Gesamtsumme seit Beginn. Bonus-MYST aus dem Prämienprogramm von MystNodes werden nicht automatisch abgerechnet: Fordere sie laut MystNodes-Hilfe innerhalb von 30 Tagen nach ihrer Verteilung auf der Seite **Rewards** (Prämien) an.

## Voraussetzungen { #requirements }

| Voraussetzung | Wert |
|-------------|-------|
| Residential-IP | Nein |
| Mindestbandbreite | Keine |
| GPU erforderlich | Nein |
| Mindestspeicher | Keiner |
| Unterstützte Plattformen | Docker, Windows, macOS, Linux, Android, Browser-Erweiterung |

## Einrichtung { #setup-instructions }

### 1. Konto erstellen { #1-create-an-account }

Registriere dich bei [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE).

<small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

### 2. Zugangsdaten holen { #2-get-your-credentials }

Der Node selbst braucht keine Zugangsdaten, und beide Einstellungen haben Standardwerte. CashPilotClub meldet sich unter **Settings → Earnings collection** (Einstellungen → Einnahmen erfassen) mit der E-Mail-Adresse und dem Passwort deines Kontos bei MystNodes an; das Guthaben und die Gesamteinnahmen kommen vom Node selbst, den der Worker ausliest.

### 3. Mit CashPilotClub bereitstellen { #3-deploy-with-cashpilot }

Öffne in der Web-UI von CashPilotClub **Catalog** (Katalog), klicke in der Zeile **MystNodes** auf **Add** (Hinzufügen) oder klicke in der oberen Leiste auf **+ Add service** (+ Dienst hinzufügen) und wähle den Dienst dort aus. Beide Felder haben funktionierende Standardwerte, daher kannst du direkt auf **Deploy MystNodes** klicken.

## Docker-Konfiguration { #docker-configuration }

- **Image:** `mysteriumnetwork/myst`
- **Plattformen:** linux/amd64, linux/arm64, linux/arm/v7

### Umgebungsvariablen { #environment-variables }

| Variable | Standard | Funktion |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | Die Host-Adressen, auf denen die WebUI des Nodes (Port 4449) veröffentlicht wird. Durch Kommas getrennt, ohne Leerzeichen. |
| `UDP_PORTS` | `23000:23029` | Die UDP-Ports, die der Node für Sitzungen verwendet, im Format `start:end`. Leite denselben Bereich weiter. Halte ihn unter 32768 (siehe *Portweiterleitung*). Um nach einer Änderung zum Standard zurückzukehren, entferne den Dienst von dieser Maschine (sein Daten-Volume bleibt erhalten) und stelle ihn erneut bereit. |

### Portweiterleitung { #port-forwarding }

Jede Sitzung versucht zuerst, den Node direkt über seinen UDP-Bereich zu erreichen,
und greift auf Hole Punching zurück, wenn das nicht gelingt; daran scheitern viele Käufer. Der Node verwendet
nur den Bereich in `UDP_PORTS` (Standard `23000:23029`), leite also genau diesen
Bereich weiter. Lege eine einzige Regel auf deinem Router an:

| Feld | Wert |
|---|---|
| Protokoll | UDP |
| Externe Ports | 23000-23029 (dein `UDP_PORTS`) |
| Interne Ports | derselbe Bereich, 23000-23029 |
| Interne IP | die LAN-Adresse der Maschine, auf der der Node läuft |

Bevor du einen Bereich auswählst, lies
[Den UDP-Portbereich wählen](../mysterium-fence.md#choosing-the-udp-port-range):
Ein einziger Port darin, den ein anderes Programm belegt, verhindert den Start des Nodes, und ein
Bereich innerhalb der ephemeren Ports von Linux kann zufällig belegt werden. Du hast einen
Node über Version 2.0.6 bereitgestellt? Folge der Anleitung
[Deinen Mysterium-Node hinter die Sperre verlegen](../mysterium-fence.md).

Gib dieser Maschine eine feste LAN-Adresse (eine DHCP-Reservierung), sonst verweist
die Regel nach einem Wechsel der Lease auf den falschen Host. UPnP funktioniert nicht: Der Node befindet sich hinter
der LAN-Sperre, die den Router blockiert, und kann den Router daher nicht um eine
Weiterleitung bitten. Leite den Bereich manuell weiter. Eine DMZ ist der letzte Ausweg. Eine Router-DMZ leitet
den gesamten übrigen eingehenden Verkehr an den Host des Nodes, wodurch andere Dienste
auf dieser Maschine dem Internet ausgesetzt sein können. Verwende eine DMZ nur auf einem dedizierten Host ohne andere
lauschende Dienste oder mit einer Host-Firewall, die eingehenden Verkehr außerhalb
des UDP-Bereichs des Nodes blockiert.

Der Node läuft auf der abgesperrten Bridge von CashPilotClub, und der Worker veröffentlicht den Bereich
1:1 auf der Maschine (`23000/udp` auf `23000/udp` und so weiter). Die Weiterleitung auf
dem Router ist daher dieselbe wie zu der Zeit, als der Node das Netzwerk des Hosts mitbenutzte.

Halte den Bereich unter 32768. Die Ports 32768 bis 60999 bilden den ephemeren Bereich von Linux: Jedes Programm auf der Maschine (eine DNS-Abfrage, ein Spielclient, ein Browser) kann einen davon kurzzeitig belegen. Im Netzwerk des Hosts übersprang der Node einen belegten Port einfach, aber Docker veröffentlicht den Bereich als Ganzes, sodass ein einziger belegter Port den Start des Nodes scheitern lässt. Der Worker stellt anschließend den vorherigen Node wieder her und nennt den belegten Port.

Jede Sitzung belegt etwa zwei Ports, daher ermöglichen die standardmäßigen 30 Ports etwa 15
Sitzungen gleichzeitig, mehr als ein Heim-Node erhält. Ein Bereich von 20 bis 30 Ports
reicht aus. Ein größerer Bereich kostet mehr und behebt nichts. Mit Dockers standardmäßigem
Userland-Proxy kostet jeder veröffentlichte Port etwa 2,5 MB Arbeitsspeicher (Docker
startet zwei kleine Proxy-Prozesse pro Port; bei 101 Ports wurden etwa 250 MB gemessen);
mit `"userland-proxy": false` gibt es diese Prozesse nicht. In beiden Fällen dauern
Start und Entfernung des Nodes mit jedem Port länger: 101 Ports brauchten 3,7 s für
den Start und 7,1 s für das Entfernen, 300 brauchten 11,7 s und 19,2 s, 1.000 brauchten 51 s und
84 s. CashPilotClub akzeptiert einen Bereich von höchstens 300 Ports. Ein Node, der bereits
mit einem größeren Bereich läuft, läuft weiter, doch eine erneute Bereitstellung wird abgelehnt, bis der
Bereich verkleinert wird. Ein Node, dessen Sitzungen alle scheitern, hat nicht zu wenig Ports; siehe
[Router, die UDP-Quellports umschreiben](#routers-that-rewrite-udp-source-ports).
Der Standard war bis einschließlich
2.0.6 `56000:56100` und in 2.0.7 und 2.1.0 `56000:56029`, beide innerhalb des ephemeren Bereichs. Ein Node behält
bei einer erneuten Bereitstellung den für ihn gespeicherten Bereich, außer dieser ist breiter als
300 Ports. Um ihn zu ändern, setze `UDP_PORTS` auf einen
freien Bereich unter 32768, der nicht dem Standard entspricht, etwa `23100:23129`, passe
die Weiterleitung des Routers entsprechend an und stelle den Node erneut bereit. Ein Wert, der dem Standard entspricht,
wird als unverändertes Feld gelesen, sodass der gespeicherte Bereich erhalten bliebe. Um den
Standard selbst zu übernehmen, entferne den Dienst von dieser Maschine (sein Daten-Volume bleibt erhalten)
und stelle ihn erneut bereit.

Alternativ kannst du den gespeicherten Bereich behalten und ihn auf dem Host reservieren, damit der Kernel
seine Ports nicht mehr an andere Programme vergibt. Stelle den Node anschließend erneut bereit, ohne den
Router zu ändern. Lies für
`56000:56100` auf der Maschine, auf der der Node läuft, zuerst
`sysctl net.ipv4.ip_local_reserved_ports` aus: Werden dort bereits Bereiche aufgeführt, füge
`56000-56100` durch Kommas getrennt hinzu und verwende diese gesamte Liste in beiden
Befehlen unten, sonst entfernt der erste die bereits vorhandenen Reservierungen.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

Die Datei unter `/etc/sysctl.d/` bewahrt die Einstellung über einen Neustart hinweg. Eine Reservierung hindert
den Kernel nur daran, diese Ports selbst zu vergeben: Ein Programm auf der Maschine,
das einen davon ausdrücklich an seine Nummer bindet, belegt ihn trotzdem, und der Start des Nodes scheitert wie
zuvor. Der Worker kann die Einstellung des Hosts nicht lesen (er läuft in seinem eigenen Netzwerk,
das eine eigene Kopie davon hat). Die Fleet-Warnung zu diesem Bereich bleibt daher auch nach der
Reservierung bestehen; sobald der Bereich reserviert ist, stelle den Node trotzdem erneut bereit.

**Eine andere sysctl-Datei kann die Reservierung beim Start aufheben.** Die Dateien werden
der Reihe nach gelesen, und die letzte, die `net.ipv4.ip_local_reserved_ports` setzt, gewinnt. Wenn eine
später einsortierte Datei wie `99-something.conf` denselben Wert für ein anderes
Programm setzt, ist deine Reservierung nach dem nächsten Neustart ohne Hinweis verschwunden. Finde jede Datei, die ihn setzt:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

In der ersten Ausgabe gehört die Zeile `reserved_ports` zur Überschrift unmittelbar darüber.

Trage die gesamte kombinierte Liste in eine Datei ein, kommentiere die entsprechende Zeile in jeder anderen
Datei aus und lies `sysctl net.ipv4.ip_local_reserved_ports` nach dem nächsten Neustart erneut
aus. Gehört die andere Datei zu einem Paket oder Werkzeug, das sie neu schreibt, bleibt deine Änderung nicht bestehen:
Gib deiner Datei stattdessen einen Namen, der später einsortiert wird, damit die kombinierte Liste zuletzt
gelesen wird. Bei `systemd-sysctl` (dem ersten Befehl oben) gewinnt die letzte Datei in seiner Ausgabe;
`/etc/sysctl.conf` wird nur über einen Link `99-sysctl.conf` gelesen, sodass eine Datei mit
einem später einsortierten Namen wie `zz-mysterium.conf` sie trotzdem überschreibt. Bei
`sysctl --system` ohne systemd wird `/etc/sysctl.conf` nach allen
Verzeichnissen gelesen, und kein Dateiname wird danach einsortiert: Steht die andere Setzung dort, trage
die kombinierte Liste in diese Zeile ein. Wenn ein Werkzeug `/etc/sysctl.conf` selbst neu schreibt,
lege die kombinierte Liste in den eigenen Einstellungen dieses Werkzeugs fest, sonst entfernt die nächste Neuerstellung
deine Reservierung.

**Eine eigene Firewall in `DOCKER-USER` kann die Sitzungen verwerfen.** Sobald sich der
Node auf der Bridge von CashPilotClub befindet, werden Kundenpakete an seinen UDP-Bereich an
einen Container weitergeleitet und nicht mehr an den Host selbst zugestellt. Sie durchlaufen Dockers
Kette `DOCKER-USER`. Endet deine Kette mit einer Regel, die aus dem Internet eingehende Pakete verwirft,
etwa `-i <wan interface> -j DROP`, wird dort jede Sitzung an den
weitergeleiteten Bereich verworfen. Füge direkt über diesem Drop eine Regel
mit deinem eigenen Interface und Bereich ein, aber unterhalb deiner bereits vorhandenen Deny-Regeln,
damit diese weiterhin gelten. Die Regel gibt das Paket an Dockers eigene Regeln zurück,
statt es anzunehmen, sodass Dockers Filter für nicht veröffentlichte Ports weiterhin
greift. Finde die Position des Drops mit
`sudo iptables -L DOCKER-USER --line-numbers` und füge die Regel an dieser Stelle ein. `cp-isolated` ist die von CashPilotClub erstellte Bridge; in einem
eigenen Netzwerk (`CASHPILOT_CONTAINER_NETWORK`) verwendest du die Bridge dieses Netzwerks:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

Docker hat das Ziel bereits umgeschrieben, wenn ein Paket diese
Kette erreicht. Daher würde `--dport` allein auch zu einem anderen Container passen, der einen
anderen Host-Port auf einen Port in diesem Bereich abbildet. Der Vergleich mit `--ctorigdstport` prüft
zusätzlich den Port, an den das Paket gesendet wurde, und `--ctstate DNAT`, ob Docker
es umgeschrieben hat, was nur bei einem veröffentlichten Port der Fall ist. Der Node veröffentlicht seinen Bereich 1:1 und
belegt diese Host-Ports, sodass nur seine eigenen Sitzungen passen.

Speichere die Regel anschließend dort, von wo dein System die Regeln beim Start lädt (zum Beispiel
`/etc/iptables/rules.v4` mit `netfilter-persistent`), in derselben Reihenfolge, sonst
ist sie nach einem Neustart verschwunden. Vergleiche die gespeicherte Datei mit der aktiven Kette
(`sudo iptables -S DOCKER-USER`), da sie auseinanderlaufen können, und prüfe die
aktive Kette nach dem nächsten Neustart erneut.

Die eigene Prüfung des Nodes bestätigt die Regel. Notiere unmittelbar nach der Änderung die Uhrzeit,
warte auf eine neue Sitzung und lies dann nur das Log ab dieser Uhrzeit, damit ein älterer
Erfolg nicht als Antwort herhalten kann:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

Die Ausgabe sollte `All ports [...] are reachable` lauten. Diese Zeile gilt für die Ports in
den Klammern, vergleiche sie also mit deinem Bereich.

**Prüfe es.** Führe nach einigen Sitzungen auf der Maschine aus, auf der der Node läuft:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` bedeutet, dass die Pakete der Käufer den Node über die
Weiterleitung erreichen. Das beweist nicht, dass die Sitzungen funktionieren: Dafür müssen auch die
Antworten des Nodes über die angekündigten Ports nach draußen gelangen. Ein Router, der UDP-Quellports
umschreibt, verhindert dies, während die Zeile weiterhin `true` anzeigt (siehe
[Router, die UDP-Quellports umschreiben](#routers-that-rewrite-udp-source-ports)).
Nur Zeilen mit `Method:manual Success:false`, auf die jeweils
`Method:holepunching` folgt, bedeuten, dass die Weiterleitung nicht funktioniert. `/nat/type` des Nodes meldet weiterhin
`prcone`, ob die Weiterleitung funktioniert oder nicht, verlasse dich also nicht darauf.

CashPilotClub prüft dies ebenfalls, alle 30 Minuten. Hatte ein Node in den letzten 6 Stunden mindestens fünf
fehlgeschlagene direkte Verbindungen und keine einzige erfolgreiche, führt das
Dashboard ihn unter **Needs fixing** (Muss korrigiert werden) mit dem weiterzuleitenden Bereich und der Adresse auf.
Der Eintrag verschwindet von selbst, sobald eine Sitzung eine direkte Verbindung herstellt. Ein Node ohne
bisherige Sitzungen wird nicht markiert. Das Dashboard lädt seine Liste jede Stunde oder beim Öffnen neu.

In derselben 30-Minuten-Runde fragt der Worker außerdem den Node selbst schreibgeschützt
nach dem Monitoring-Status von Mysterium und den fünf zuletzt abgeschlossenen Sitzungen. Er
führt den Node unter **Needs fixing** (Muss korrigiert werden) auf, wenn der Monitoring-Status `failed` lautet
und wenn diese fünf Sitzungen jeweils nach etwa einer Minute ohne übertragene Daten endeten. Sobald ein
fehlendes `/dev/net/tun` oder fehlende `SETUID`/`SETGID`-Capabilities ausgeschlossen sind, deuten beide auf das
Problem im nächsten Abschnitt hin.

### Router, die UDP-Quellports umschreiben { #routers-that-rewrite-udp-source-ports }

**Symptom.** Der Node ist online, seine Portprüfung meldet
`All ports [...] are reachable`, und das Log zeigt `Method:manual Success:true`, trotzdem verdient er
nichts. Jede Sitzung endet nach etwa 60 Sekunden mit 0 Bytes in beiden Richtungen:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` antwortet mit `{"status":"failed"}`,
`/node/monitoring-agent-statuses` zeigt `connect_fail` ohne
`tun_device_problem`, die STUN-Prüfung des Nodes protokolliert `NATType:restricted`, während eine
funktionierende Zeile `full` ausgibt
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`),
und Mysteriums Discovery bietet den Node den meisten Käufern nicht mehr an. Fehlende
`SETUID`/`SETGID`-Capabilities oder ein fehlendes `/dev/net/tun` sehen sehr ähnlich aus; schließe diese Ursachen zuerst
mit [dem Abschnitt unten](#running-but-not-earning-monitoring-failed-quality-0) aus.

**Ursache.** Der Router vor der Maschine verwendet eine adressabhängige
Zuordnung, die nach eingehendem Verkehr aktiviert wird. Solange auf einem externen Port P nichts eingegangen ist,
behalten ausgehende Datenflüsse von P ihre Nummer. Sobald irgendein Paket
von außen an P eintrifft, verlässt jeder spätere ausgehende Datenfluss von P an eine andere
Adresse den Router mit einem umgeschriebenen Quellport. Das geschieht unabhängig davon, ob
das Paket etwas erreicht: Auch Ports sind betroffen, deren Pakete die Firewall des Hosts verwirft.

Jede Mysterium-Sitzung macht genau das. Vor einer Sitzung veranlasst die Portprüfung des Nodes
einen Echo-Server, ein Paket an den Sitzungsport zu senden, wodurch dieser Port
markiert wird. Der Node antwortet dem Käufer anschließend von diesem Port, der Router
schreibt den Quellport der Antwort um, und der Client des Käufers verwirft sie, da sie
von einem Port kommt, den der Node nie angeboten hat. Die Sitzung wird aufgebaut, überträgt aber nie
ein Byte und läuft in eine Zeitüberschreitung. Eingehend funktioniert durchgehend alles, daher besteht jede Prüfung, die
nur eingehenden Verkehr testet. Ein breiterer `UDP_PORTS`-Bereich hilft nicht: Jede Sitzung
markiert ihren eigenen Port, bevor sie ihn verwendet.

Manche dieser Geräte (häufig ein Glasfaser-Router des Internetanbieters mit eingebautem Router)
reservieren ausgehende UDP-Ports außerdem paarweise: Wenn sie Port P zuordnen, belegen sie P XOR 1
(23000 und 23001, 23002 und 23003), und ein späterer Datenfluss vom Partnerport
verlässt den Router mit einem zufälligen Port. Das ist real, aber zweitrangig. Für sich allein wurden
dadurch nur wenige Prozent der Ports umgeschrieben, in einem breiten Bereich fast keine.

**Bestätige es.** Der entscheidende Test besteht darin, aus einem anderen Netzwerk ein Paket an einen Port
zu senden und anschließend einen öffentlichen STUN-Server zu fragen, welchen Port er bei einem Datenfluss
von genau diesem Port nach außen sieht. Dafür brauchst du eine zweite Maschine außerhalb deines Heimnetzes
(einen Hotspot auf dem Telefon, einen VPS oder den Anschluss einer befreundeten Person) und ein paar Minuten mit gestopptem
Node, da der Node jeden Port in `UDP_PORTS` belegt. CashPilotClub liefert ein
kleines Skript für den STUN-Teil mit, das außer Python 3 keine Abhängigkeiten hat:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Führe es auf einem Linux-Host mit Docker Engine aus: Docker Desktop (macOS, Windows) setzt
jedem Container sein eigenes NAT vor, das jeden Port umschreibt, was auch immer
der Router tut.

1. Lade auf der Maschine des Nodes zuerst das Skript und das Image herunter, damit
   nichts heruntergeladen werden muss, solange der Zustand des Routers frisch ist:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. Wähle zwei ungerade Ports in `UDP_PORTS`, etwa `23011` und `23021`, und stoppe den
   Node über **Stop** im Dashboard von CashPilotClub. Ein einfaches `docker stop` wird nicht
   als beabsichtigter Stopp gespeichert, sodass der Worker den Node mitten
   im Test wieder starten kann. Ungerade Ports, weil das Skript zuerst den ungeraden Port
   jedes Paars testet: Sein gerader Partner folgt danach, und der unten beschriebene Paarungseffekt
   kann auch diesen ohne Paket von außen umschreiben.
3. Sende von der externen Maschine ein Paket an `23021` deiner öffentlichen Adresse
   (und nichts an `23011`):
   `echo x | nc -u -w1 <your public IP> 23021`.
   `nc` kann nicht erkennen, ob das Paket angekommen ist. Um sicherzugehen, beobachte den Empfang
   auf der Maschine des Nodes, während du es sendest:
   `sudo tcpdump -ni any -c 1 udp port 23021`. Erscheint nichts, wurde das Paket
   an die falsche Adresse gesendet oder die Weiterleitung deckt diesen Port nicht ab; dann
   beweisen zwei Ports, die beide als `kept` zurückkommen, nichts.
4. Führe innerhalb einer Minute auf der Maschine des Nodes das Skript für beide Paare im
   Netzwerk des Hosts aus:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Starte den Node über **Start** im Dashboard wieder.

Lies nur die beiden ungeraden Ports ab. Bei einem Router mit dieser Zuordnung kommt `23021` als
`REWRITTEN` zurück und `23011` als `kept`. Bei einem funktionierenden Router behalten beide ihre
Nummer. Wird auch `23011` umgeschrieben, wiederhole die Schritte 2 bis 5 mit zwei anderen
ungeraden Ports: Setze den neuen Port in die Befehle `nc` und `tcpdump` aus Schritt 3 ein und
gib jedem `--start` in Schritt 4 die gerade Zahl unmittelbar unter einem deiner beiden
Ports. Genauso gehst du vor, wenn dein `UDP_PORTS`-Bereich diese Ports nicht enthält. Wenn jeder Port umgeschrieben zurückkommt,
schreibt etwas jeden Port um; siehe unten.

Ohne das eingehende Paket findet das Skript nur den zweitrangigen Paarungseffekt.
Dafür funktioniert es weiterhin im Netzwerk-Namespace des Nodes bei laufendem Node:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

Bei einem Router, der Ports ebenfalls paart, kommt der gerade Port jedes Paars umgeschrieben zurück:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

Bei einer funktionierenden Leitung kommt jeder Port mit seiner eigenen Nummer zurück. Wenn jeder Port
umgeschrieben zurückkommt, weist das Skript gesondert darauf hin: Dann handelt es sich um ein NAT, das
jeden Port umschreibt (ein symmetrisches NAT, Carrier-Grade NAT, ein VPN oder
das eigene NAT von Docker Desktop). Der Test misst nur Ports ohne Weiterleitung, sagt also
nichts darüber aus, ob deine Weiterleitung von `UDP_PORTS` den Node erreicht: Das prüft die eigene
Portprüfung des Nodes. Hinter Carrier-Grade NAT erreicht keine Weiterleitung den Node; hinter einem VPN
nur eine, deren Anbieter UDP-Ports an dich weiterleitet.
Das Skript endet mit Status
0, wenn jedes Paar getestet wurde und jeder Port seine Nummer behielt, mit 1, wenn einer
umgeschrieben wurde, mit 2, wenn kein STUN-Server antwortete, und mit 3, wenn nichts umgeschrieben wurde,
aber ein Paar nicht vollständig getestet werden konnte (ein Port ließ sich nicht binden oder erhielt
keine Antwort). Das Ergebnis sagt dann nichts über die Paarung aus; führe es erneut mit
einem anderen `--start` aus. Es endet mit 4, wenn `--start` und `--pairs` keine gültigen
Ports ergeben, und mit 5, wenn die Maschine keinen Socket öffnen konnte. Es versucht zuerst den STUN-Server von Google und dann den von Cloudflare, wenn
Google nicht antwortet. Es sendet nur einige Pakete an einen öffentlichen STUN-Server und
berührt den Node nicht. `--start` wählt den ersten zu testenden Port (Standard 34100);
halte ihn außerhalb von `UDP_PORTS`, dessen Ports der Node belegt.

**Schließe das eigene NAT des Hosts aus.** Die Pakete des Containers durchlaufen auch Dockers
NAT auf dem Host, bevor sie den Router erreichen. Dieses NAT behält den Quellport,
außer zwei Datenflüsse kollidieren darauf, was selten vorkommt. Dann wählt es jedoch einen anderen, und
das Skript meldet `REWRITTEN`, obwohl der Router in Ordnung ist. Die Umschreibung durch den
Router wiederholt sich, eine Kollision nicht; führe das Skript daher zweimal aus. (Der entscheidende Test
oben läuft im Netzwerk des Hosts und durchläuft Dockers NAT überhaupt nicht.)
Für einen direkten Blick darauf prüfe innerhalb einer Minute nach einem
Durchlauf die Verbindungstabelle des Hosts (als root auf dem Host, mit installiertem `conntrack`-Werkzeug):

```bash
conntrack -L -p udp --orig-port-src 34100
```

Die zweite Hälfte der Zeile zeigt die Antwort, die der Host erwartet. Lautet ihr
`dport=` weiterhin `34100`, hat der Host das Paket über seinen eigenen Port gesendet, und
die Umschreibung erfolgte dahinter, am Router. Weicht der Wert ab, hat das NAT des Hosts
ihn geändert, und der Test sagt nichts über den Router aus.

**Lösung.** Ein breiterer `UDP_PORTS`-Bereich hilft bei dieser Art Router nicht (siehe
*Ursache*). Folgendes funktioniert:

1. **Bridge-Modus mit deinem eigenen Router.** Versetze das Gerät des Internetanbieters in den Bridge-Modus (manche
   Anbieter nennen ihn ONT-Modus oder „Router aus“) und führe NAT auf einem eigenen Router aus,
   der Quellports beibehält und unabhängig vom Endpunkt zuordnet (häufig
   Endpoint-Independent Mapping oder „Full Cone“-NAT genannt); die meisten
   Linux-basierten Router und OpenWrt tun dies. Leite `UDP_PORTS` anschließend auf deinem Router
   weiter. Hat das Gerät des Internetanbieters selbst eine Einstellung mit einem dieser Namen, kann
   deren Aktivierung bereits genügen. Kosten: Das ganze Haus ist für einige Minuten offline,
   und möglicherweise brauchst du die Hilfe des Internetanbieters.

Ohne Erfolg ausprobiert: die Portprüfung des Nodes zu überspringen. Mit
`traversal = "holepunching"` in der Datei `config-mainnet.toml` des Nodes überspringt der Node
die manuelle Methode und ihre Portprüfung und greift auf Hole Punching zurück.
Auf einem betroffenen Node lief dies 90 Minuten lang: Jeder Konfigurationsaustausch protokollierte
`Method:holepunching Success:true`, doch kein Käufer bestätigte jemals und keine
Sitzung begann; das Monitoring blieb fehlgeschlagen. Die Versuche stoppten nach
der Konfigurationsantwort des Nodes über NATS, bevor Pakete zwischen den Peers ausgetauscht wurden. Ein Teil
der Ursache könnte daher auf Seiten des Käufers liegen; vollständig erklärt ist es noch nicht. Wir
empfehlen es nicht.

Wiederhole den entscheidenden Test nach der Änderung. Sobald ein Port, der ein eingehendes
Paket erhalten hat, seine Nummer behält,
bewertet das Monitoring von Mysterium den Node innerhalb weniger Stunden neu, die nächsten Sitzungen
übertragen Daten, und der Eintrag **Needs fixing** (Muss korrigiert werden) verschwindet von selbst.

### WebUI-Adresse { #webui-address }

Der Node läuft in seinem eigenen Netzwerk-Namespace auf der abgesperrten Bridge von CashPilotClub. Seine
WebUI lauscht auf jeder Adresse innerhalb dieses Namespace, und der Worker veröffentlicht
Port 4449 auf den Host-Adressen in `UI_ADDRESS`. Standardmäßig ist das nur
`127.0.0.1`: Nichts außerhalb der Maschine kann die WebUI erreichen, und CashPilotClub benötigt
sie nicht. Der Worker liest Guthaben und Gesamteinnahmen des Nodes über die eigene Tequila-API des Nodes innerhalb des Containers aus.

Um einen Reverse Proxy davorzusetzen, füge die eine Adresse hinzu, mit der sich der Proxy verbindet, und
behalte `127.0.0.1` an erster Stelle, zum Beispiel `127.0.0.1,172.18.0.1`:

- **Proxy in Docker auf derselben Maschine:** das Gateway des Docker-Netzwerks des Proxys
  (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Nur Container in diesem Netzwerk können die WebUI erreichen. Erstelle dieses Netzwerk, bevor der
  Node bereitgestellt wird: Docker weigert sich, auf einer Adresse zu veröffentlichen, die der Host nicht
  hat, und die Bereitstellung scheitert.
- **Proxy auf einer anderen Maschine:** die LAN-Adresse der Maschine mit dem Node. Alles im LAN
  kann dann die WebUI erreichen. Ein veröffentlichter Port läuft über Dockers Weiterleitung,
  daher beschränkt eine `INPUT`-Regel des Hosts ihn nicht; beschränke ihn mit einer Regel in der
  Kette `DOCKER-USER` oder behalte den Proxy auf derselben Maschine.

Niemals `0.0.0.0`: Das veröffentlicht die WebUI auf jeder Adresse der Maschine.
Die Tequila-API (4050) wird nie veröffentlicht; die WebUI erreicht sie von innerhalb
des Nodes.

Wenn eine WebUI-Seite von einer anderen Maschine aus endlos lädt, verwirft etwas auf dem
Weg die Anfrage ohne Rückmeldung: NAT, ein Hypervisor ohne Portweiterleitung oder
eine Firewall. Der Browser wartet bis zur Zeitüberschreitung. Prüfe zwei Dinge. Erstens: Ist
4449 auf der geöffneten Adresse veröffentlicht (`docker ps` zeigt die Bindungen)? Wenn
nicht, meldet ein einfaches LAN sofort „connection refused“ (Verbindung abgelehnt), aber ein NAT oder eine
Firewall dazwischen macht daraus das endlose Warten. Zweitens: Wenn 4449 dort
veröffentlicht ist, kann eine Firewall auf dem Weg die Anfrage trotzdem verwerfen. Erlaube sie in der
Kette `DOCKER-USER` oder leite sie auf dem Hypervisor weiter. Der SSH-Tunnel
(`ssh -L 4449:127.0.0.1:4449 <host>`, dann `http://127.0.0.1:4449` im Browser)
umgeht beides.

Die Schaltfläche **Node settings** (Node-Einstellungen) auf my.mystnodes.com verweist auf die lokale IP, die der Node
meldet. Bei einem Node auf der Bridge von CashPilotClub ist das normalerweise die interne Adresse des Containers,
sodass die Schaltfläche die WebUI nicht öffnen kann. Verwende stattdessen den SSH-Tunnel
([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Lege die Adresse im Bereitstellungsformular fest und stelle den Node dieser Maschine erneut bereit; jeder Worker behält
seinen eigenen Wert. Um nur Loopback zu verwenden, gib `localhost` ein: Das Formular behandelt
den vorausgefüllten Wert `127.0.0.1` als unverändert und behält die für diese
Maschine gespeicherte Adresse.

### Seite „Activity“ { #activity-page }

Der Node hat einen eigenen Netzwerk-Namespace, daher liest die Seite [Activity](../activity.md) (Aktivität)
ihn wie jede andere Verdienst-App aus. Verkehr, den der Node für VPN-Kunden weiterleitet,
wird vom Kernel innerhalb dieses Namespace geroutet und erscheint dort nicht.

## Fehlerbehebung { #troubleshooting }

### „Läuft, verdient aber nichts“: Monitoring fehlgeschlagen, Qualität 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Symptom.** Der Container läuft, und seine Logs sehen fehlerfrei aus. MystNodes sendet dir eine E-Mail mit dem Hinweis
*"we're temporarily unable to track its status"* (wir können den Status vorübergehend nicht verfolgen). Das Dashboard zeigt keinen Qualitätswert,
und die Einnahmen bleiben unverändert.

**Ursache.** Der Node kann sein VPN-Interface nicht aktivieren. Dafür gibt es zwei Möglichkeiten,
die von außen gleich aussehen: Der Node startet weiterhin, registriert sich weiterhin, kündigt sich weiterhin
im Netzwerk an und überträgt keinen Verkehr.

1. **`/dev/net/tun` fehlt im Container.** Mysterium stellt darüber `wireguard`
   und `dvpn` bereit.
2. **Dem Container fehlen die Capabilities `SETUID` und `SETGID`.** Der Node läuft
   als root und konfiguriert sein Interface und seine Firewall trotzdem über
   `sudo ip ...` und `sudo iptables ...`. Dabei wechselt sudo UID und GID,
   und ein mit `--cap-drop ALL` gestarteter Container kann das nicht, außer diese beiden
   Capabilities werden wieder hinzugefügt. Das Gerät kann vorhanden und korrekt sein, und der
   Node kann es trotzdem nicht verwenden.

**Bestätige es.** Frage den Node selbst. Seine Tequila-API (4050) wird nicht auf dem
Host veröffentlicht, frage also aus dem Container heraus ab:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Ein fehlendes Gerät (Ursache 1) sieht so aus:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Bei vorhandenem Gerät und fehlenden Capabilities (Ursache 2) meldet der Node
nur `connect_fail`:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

In beiden Fällen gibt `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` den Wert
`{"status":"failed"}` zurück.

Prüfe anschließend jede Ursache. Beide Befehle laufen innerhalb der eigenen Beschränkungen des Containers und
scheitern daher genau dann, wenn es der Node tut:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

Ursache 2 erscheint außerdem im Container-Log, beim Start und einmal pro versuchter
Sitzung:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Lösung.** Wenn CashPilotClub den Container bereitgestellt hat, **stelle Mysterium über das
Dashboard erneut bereit**, mit CashPilotClub v1.36.6 oder neuer und einem Worker derselben Version.
Das Dashboard führt den Node unter **Needs fixing** (Muss korrigiert werden) mit einer Schaltfläche **Redeploy** (Erneut bereitstellen) auf.
Der Katalog deklariert das Gerät und die Capabilities, die erneute Bereitstellung wendet beides an,
und das Volume `mysterium-data` wird wiederverwendet, sodass der Node seine Identität behält.

Prüfe zuerst den Mount:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
Lautet die Angabe `bind`, wurde der Container außerhalb von CashPilotClub erstellt oder geändert, und eine
erneute Bereitstellung würde ihn auf das Volume `mysterium-data` verlegen, das eine andere
Identität enthält. Verwende für diesen Container die manuellen Schritte unten.

Erstelle einen außerhalb von CashPilotClub erstellten Container mit dem Gerät und den
drei Capabilities neu. Binde **dasselbe** Datenverzeichnis oder Volume ein, das der Container
derzeit verwendet (`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`); ein
anderes startet eine neue Node-Identität.

```bash
docker create --name cashpilot-mysterium \
  --network cashpilot-isolated --restart no --runtime runc \
  -p 127.0.0.1:4449:4449 -p 23000-23029:23000-23029/udp \
  --cap-drop ALL --cap-add NET_ADMIN --cap-add SETUID --cap-add SETGID \
  --device /dev/net/tun \
  --security-opt no-new-privileges:true \
  -v /path/to/your/myst/data:/var/lib/mysterium-node \
  mysteriumnetwork/myst:1.39.9-alpine \
  --ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 \
  --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 \
  --udp.ports=23000:23029 \
  service --agreed-terms-and-conditions
```

Wenn ein Reverse Proxy die WebUI dieses Nodes erreicht, füge für jede Adresse, mit der er sich verbindet, ein
`-p <address>:4449:4449` hinzu. Die Überwachung des Workers deckt nur von CashPilotClub
bereitgestellte Nodes ab. Daher wird dieser manuell erstellte Container nur angelegt, nicht gestartet, und hat keine
Restart-Richtlinie: Docker darf ihn nicht starten, bevor der Worker die Sperre
eingerichtet hat. Starte ihn jetzt und nach jedem Neustart nur, wenn die Host-Regel der Sperre
vorhanden ist (nftables-Backend; bei `iptables-legacy` prüfst du stattdessen
`sudo iptables-legacy -t mangle -S CP-IN | grep -q host`):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

Dies prüft wie der Worker, ob die Tabelle vorhanden ist, nicht jede Regel darin.
Eine erneute Bereitstellung über das Dashboard übernimmt diesen Container nicht: Hinter
dem Docker-Socket-Proxy kann der Worker einen Container, den er nicht gestartet hat, weder stoppen noch entfernen.
Daher scheitert die erneute Bereitstellung, bis du diesen Container selbst entfernst. Ein vom
Worker bereitgestellter Node speichert seine Identität auf dem Volume `mysterium-data`; es entsteht
also ein neuer Node, sofern dieses Volume nicht bereits die Daten dieses Nodes enthält.

Prüfe, ob die Änderung übernommen wurde:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**Deine Identität ist sicher.** Sie liegt im eingebundenen Datenverzeichnis
(`/var/lib/mysterium-node/keystore/`), nicht im Container. Das Neuerstellen des
Containers behält daher dieselbe Node-Identität und ihren angesammelten Ruf. Bestätige dies
mit `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
(die Tequila-API lauscht nur innerhalb des Nodes); die Adresse muss unverändert sein.

**Auf dem Host** muss `/dev/net/tun` vorhanden sein (`ls -l /dev/net/tun`). Falls nicht,
lade das Modul mit `modprobe tun`.

Das eigene Monitoring von MystNodes braucht nach der Korrektur eine Weile, um einen Node neu zu bewerten. Warte
einige Stunden, bevor du das Ergebnis am Dashboard statt an den eigenen
`monitoring-agent-statuses` des Nodes beurteilst.

> **Im Katalog korrigiert.** Dort werden `/dev/net/tun` seit v1.5.1 und die
> Capabilities `SETUID` und `SETGID` seit v1.36.6 deklariert, sodass ein von CashPilotClub
> bereitgestellter Container all dies erhält. Ein zuvor bereitgestellter Container behält seine alte Form,
> bis du ihn über die UI erneut bereitstellst.
