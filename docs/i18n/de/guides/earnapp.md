---
source_hash: ea0673c5d2ac
---
# EarnApp { #earnapp }

> **Kategorie:** Bandbreite teilen | **Status:** Aktiv
>
> **Website:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

!!! danger "EarnApp verbietet die Art, wie CashPilotClub es betreibt: Lies dies zuerst"

    In der EarnApp-Hilfe heißt es: **„Die Installation von EarnApp auf virtuellen Maschinen
    (VMs), in Docker-Containern oder auf Hosting-Diensten ist strengstens untersagt.“** Dort
    werden **private Server oder Heimserver** und **„jedes Gerät, das für geschäftliche Zwecke
    oder zur Monetarisierung verwendet wird“** als verbotene Umgebungen genannt. Als Strafe wird angegeben,
    dass dein **Konto ohne vorherige Ankündigung geschlossen** und alle **ausstehenden
    Zahlungen storniert** werden.

    CashPilotClub stellt jeden Dienst als Docker-Container bereit, normalerweise auf einem
    Heimserver. **Wenn du EarnApp über CashPilotClub bereitstellst, nimmst du dieses Risiko
    wissentlich in Kauf.** Diese Anleitung bleibt erhalten, damit du dich informiert entscheiden
    kannst und das Risiko nicht hinter einem Registrierungslink verborgen wird.

    EarnApp unterstützt über sein eigenes Installationsprogramm normale Desktops, Laptops, Telefone
    und Raspberry Pi. Wenn du damit verdienen möchtest, ist das der Weg, der dein Konto und
    dein Guthaben nicht gefährdet; CashPilotClub kann diese Installation nicht verwalten.

## Beschreibung { #description }

EarnApp von Bright Data lässt dich deine ungenutzte Bandbreite für passives Einkommen verkaufen. Bright Data ist das weltweit größte Proxy-Netzwerk und ermöglicht Fortune-500-Unternehmen die Datenerfassung.

## Einnahmen-Schätzung { #earning-estimates }

| Kennzahl | Wert |
|--------|-------|
| Mindestauszahlung | $10 |
| Auszahlungshäufigkeit | Auf Anfrage (Auto-Redeem verfügbar: PayPal mindestens $10, Wise mindestens $10, Amazon mindestens $50) |
| Zahlungsmethoden | PayPal, Amazon-Geschenkkarte, Wise |

> Stark vom Standort abhängig. IPs in den USA und der EU verdienen am meisten. Die Einnahmen steigen mit der verbrauchten Bandbreite.

## Auszahlen { #cashing-out }

Aktiviere Auto-Redeem einmal, dann zahlt EarnApp automatisch, sobald das Guthaben den Mindestbetrag der Methode erreicht: PayPal $10, Wise $10, Amazon $50. PayPal-Zahlungen kommen von Bright Data Ltd. Im Oktober 2026 kam eine PayPal-Zahlung mit etwa 2 % weniger als dem eingelösten Guthaben an.

## Voraussetzungen { #requirements }

| Voraussetzung | Wert |
|-------------|-------|
| Residential-IP | Ja |
| Geräte pro Konto | 15 |
| Mindestbandbreite | Keine |
| GPU erforderlich | Nein |
| Mindestspeicher | Keiner |
| Unterstützte Plattformen | Docker, Windows, macOS, Linux, Android |

## Einrichtung { #setup-instructions }

### 1. Konto erstellen { #1-create-an-account }

Registriere dich bei [EarnApp](https://earnapp.com/i/TSMD9wSm).

<small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

### 2. Node-UUID erzeugen { #2-make-a-node-uuid }

Jedes Gerät braucht eine eigene UUID: `sdk-node-` gefolgt von 32 kleingeschriebenen Hexadezimalzeichen. Erzeuge eine mit:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Verwende auf jeder Maschine eine neue UUID. Zwei Container mit derselben UUID zählen als ein Gerät.

### 3. Mit CashPilotClub bereitstellen { #3-deploy-with-cashpilotclub }

Öffne in der Web-UI von CashPilotClub **Catalog** (Katalog), klicke in der Zeile **EarnApp** auf **Add** (Hinzufügen) oder klicke in der oberen Leiste auf **+ Add service** (+ Dienst hinzufügen) und wähle den Dienst dort aus. Füge die UUID in **Node UUID** ein und klicke auf **Deploy EarnApp**.

### 4. Gerät mit deinem Konto verknüpfen { #4-link-the-device-to-your-account }

Dieser Schritt wird leicht übersehen, und das kostet dich Geld. Ein Node, der nie verknüpft wird,
läuft und überträgt trotzdem Verkehr, aber EarnApp schreibt seine Einnahmen dem Gerät gut, nicht
dir. Dein Guthaben verändert sich nicht, sodass es aussieht, als verdiene der Node nichts.

Nach dem Deployment zeigt CashPilotClub den Geräte-Link im Ergebnis des Deployments.
Du findest ihn auch im Container-Log (`docker logs cashpilot-earnapp`).
Eine Kopie hinter einem Proxy hat ihre eigene UUID und läuft als `cashpilot-earnapp-p<proxy id>`, daher
steht ihr Link im Log dieses Containers (`docker logs cashpilot-earnapp-p<proxy id>`).
Docker behält jedes Log ab dem Start des Containers, daher ist der Link noch da,
wenn das Ergebnis des Deployments nicht mehr angezeigt wird.
Öffne den Link einmal für jedes Gerät, während du bei EarnApp angemeldet bist. Die Seite sollte
„Device successfully linked“ (Gerät erfolgreich verknüpft) anzeigen.

Öffne zur Kontrolle **Passive income** (Passives Einkommen) im EarnApp-Dashboard. Jedes von dir betriebene Gerät sollte in
der Liste stehen. Fehlt eines, ist es noch nicht verknüpft. Eine nachträgliche Verknüpfung ist kein Problem: Die Einnahmen
aus der Zeit ohne Verknüpfung werden deinem Guthaben gutgeschrieben, sobald du es verknüpfst. Einer unserer eigenen Nodes lief
95 Tage lang ohne Verknüpfung, und die Verknüpfung fügte die Einnahmen dieses gesamten Zeitraums auf einmal hinzu.

Verknüpfe das Gerät erneut, wenn du es mit einer neuen UUID bereitstellst. Bei einer erneuten Bereitstellung mit derselben UUID ist nichts zu tun.

## Docker-Konfiguration { #docker-configuration }

- **Image:** `drumsergio/cashpilot-earnapp:1.665.73-r3`, das eigene Image von CashPilotClub
- **Plattformen:** linux/amd64, linux/arm64, linux/arm/v7

Das Image enthält keinen Code von Bright Data. Beim ersten Start lädt es den festgelegten EarnApp-Build
vom CDN von Bright Data herunter, prüft seinen SHA-256-Wert und speichert ihn im Volume `earnapp-data` zwischen. Daher
muss dieses CDN beim ersten Start erreichbar sein. `EARNAPP_UUID` muss aus `sdk-node-` und 32
kleingeschriebenen Hexadezimalzeichen bestehen, wie `earnapp showid` sie ausgibt. Wenn `earnapp run` sich beendet,
startet das Image es innerhalb desselben Containers neu und vermerkt dies im Log: Der Container selbst
läuft weiter. EarnApp gibt nie Speicher frei und sein Speicherverbrauch wächst mit dem Verkehr. Daher startet das Image
`earnapp run` auch neu, sobald es drei Viertel des Speicherlimits des Containers belegt: 192 MB
bei den 256 MB, die CashPilotClub festlegt. Ein Gerät, das von `fazalfarhan01/earnapp:lite` umgezogen wird, behält seine
UUID und sein Volume.

Eine Ausnahme gibt es von dieser Festlegung: Das CDN von Bright Data bewahrt nur den Build auf, den sein Installationsprogramm derzeit ausliefert.
Wenn der festgelegte Build nicht mehr vorhanden ist und das Volume keine zwischengespeicherte Kopie enthält, führt das Image stattdessen den vom
Installationsprogramm genannten Build aus. Dieser wird nur anhand der eigenen unsignierten `.sha256`-Datei des CDN geprüft, und das Image protokolliert
dies bei jedem Start. Eine zwischengespeicherte Kopie des festgelegten Builds wird bei jedem Start anhand der Festlegung geprüft. Siehe den Abschnitt „Upgrades“ unter
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

Wenn du ein anderes Image brauchst, trage es im Bereitstellungsformular im Feld **Advanced** (Erweitert) ein. Bei `venatum/earnapp`
funktioniert nur das Tag `lite`: `venatum/earnapp` (`latest`) und `venatum/earnapp:debian` starten
systemd und benötigen einen privilegierten Container. Daher lehnt CashPilotClub sie ab, wie es jedes Image ablehnt,
das ein Init-System startet.

### Umgebungsvariablen { #environment-variables }

| Variable | Feld | Erforderlich | Geheim | Beschreibung |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Ja | Nein | Deine EarnApp-Node-ID: sdk-node- gefolgt von 32 kleingeschriebenen Hexadezimalzeichen, wie 'earnapp showid' sie ausgibt |
