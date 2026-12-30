---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **Kategorie:** Bandbreite teilen | **Status:** Aktiv
>
> **Website:** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

## Beschreibung { #description }

Traffmonetizer lässt dich deinen Internetverkehr zu Geld machen, indem du Bandbreite mit geprüften Unternehmen teilst. Seine [Nutzungsbedingungen](https://traffmonetizer.io/terms-of-service) erlauben nur eine Residential-IP und verbieten Server, VPNs und Proxys, daher gehört der Dienst nicht auf einen VPS. Die Anmeldung erfolgt einfach über ein Token, das als Befehlszeilenargument übergeben wird. ARM-Architekturen für Raspberry Pi und ähnliche Geräte werden unterstützt.

## Einnahmen-Schätzung { #earning-estimates }

| Kennzahl | Wert |
|--------|-------|
| Mindestauszahlung | $10 |
| Auszahlungshäufigkeit | Auf Anfrage |
| Zahlungsmethoden | Krypto, Bank |

> Standorte in den USA und der EU verdienen mehr. Jede Heimverbindung, auf der du den Dienst betreibst, bringt eine eigene Residential-IP mit. Die Nutzungsbedingungen verbieten VPNs und Proxys, daher kannst du mit einem Proxy keine weiteren IPs hinzufügen.

> **Eine öffentliche IP teilt den Verkehr.** Nutzen mehrere Geräte dieselbe Residential-IP, verteilt Traffmonetizer den Verkehr auf sie. Weitere Geräte auf dieser Verbindung erhöhen die Gesamteinnahmen nicht.

## Auszahlen { #cashing-out }

Mindestens $10. PayPal wird nicht mehr angeboten. Hinterlege zuerst eine Auszahlungsmethode im Profil: USDT auf Solana oder TON (niedrigste Gebühren), Arbitrum (niedrige Gebühren) oder Tron TRC20 (hohe Netzwerkgebühren) oder eine Banküberweisung ab $1.000. Die erste gespeicherte Adresse gilt sofort; eine spätere Änderung muss per E-Mail bestätigt werden. Vor der ersten Auszahlung kann das Dashboard einen Messenger-Kontakt (WhatsApp, Telegram oder Skype) verlangen. Eine Anfrage zahlt ganze Dollar aus, und die Centbeträge bleiben im Guthaben.

## Domänenumzug (November 2026) { #domain-move-to-traffmonetizerio-november-2026 }

Am 2. November 2026 wurde die alte Domäne nicht mehr aufgelöst: Der Registrar hatte die Domäne gesperrt. Traffmonetizer verlegte Website, Dashboard und API auf eine neue Domäne, kündigte dies am 3. November per E-Mail an und veröffentlichte am selben Tag ein neues Image `traffmonetizer/cli_v2`. Container mit dem älteren Image protokollieren weiterhin `Status: [any ip] - disconnected` und verdienen nichts.

Wenn du Traffmonetizer vor dem Umzug betrieben hast:

1. **Entferne den Container von VPSs und Servern.** Betreibe Traffmonetizer nicht auf einem VPS oder Server. Läuft er dort bereits, entferne den Container in CashPilotClub.
2. **Stelle ihn nur auf Workern mit Residential-IP erneut bereit.** Öffne auf jedem Worker mit Residential-IP die Zeile von Traffmonetizer in CashPilotClub und stelle den Dienst erneut bereit, ohne etwas zu ändern. Die Bereitstellung lädt das neue Image und behält dein Token und den Gerätenamen. `docker logs cashpilot-traffmonetizer` sollte anschließend `connected` anzeigen. Dein aktuelles Token funktioniert weiterhin für den Container.
3. **Ersetze das Token des Einnahmen-Collectors, falls es abgelehnt wird.** Das zuvor aus dem alten Dashboard kopierte Token erhielt von der neuen API die Antwort `401 Unauthorized`; ein neues Token aus dem neuen Dashboard funktionierte sofort. Wenn CashPilotClub dein Traffmonetizer-Token als abgelehnt meldet, melde dich in deinem Traffmonetizer-Dashboard an, kopiere `authToken` wie in Schritt 2 der Einrichtung und füge es unter **Settings → Earnings collection** (Einstellungen → Einnahmen erfassen) ein.

Konto, Guthaben und Geräte wurden unverändert übernommen. Empfehlungslinks auf der alten Domäne funktionieren nicht mehr. Wenn du deinen eigenen Traffmonetizer-Empfehlungslink teilst, behalte deinen Teil `?aff=<your code>` und ändere nur die Domäne auf die aktuelle, dieselbe Domäne wie beim Registrierungslink unten.

## Voraussetzungen { #requirements }

| Voraussetzung | Wert |
|-------------|-------|
| Residential-IP | Ja (die Nutzungsbedingungen verbieten Server, VPNs und Proxys) |
| Geräte pro IP | Unbegrenzt |
| Mindestbandbreite | Keine |
| GPU erforderlich | Nein |
| Mindestspeicher | Keiner |
| Unterstützte Plattformen | Docker, Windows, macOS, Android |

## Einrichtung { #setup-instructions }

### 1. Konto erstellen { #1-create-an-account }

Registriere dich bei [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

### 2. Zugangsdaten holen { #2-get-your-credentials }

Melde dich in deinem Traffmonetizer-Dashboard an, drücke F12, öffne **Application → Local Storage → den Eintrag des Traffmonetizer-Dashboards** und kopiere den Wert von `authToken`. Der Einnahmen-Collector von CashPilotClub verwendet dasselbe Token unter **Settings → Earnings collection** (Einstellungen → Einnahmen erfassen).

### 3. Mit CashPilotClub bereitstellen { #3-deploy-with-cashpilotclub }

Wähle einen Worker mit Residential-IP. Öffne in der Web-UI von CashPilotClub **Catalog** (Katalog), klicke in der Zeile **Traffmonetizer** auf **Add** (Hinzufügen) oder klicke in der oberen Leiste auf **+ Add service** (+ Dienst hinzufügen) und wähle den Dienst dort aus. Füge dein Token ein und klicke auf **Deploy Traffmonetizer**.

## Docker-Konfiguration { #docker-configuration }

- **Image:** `traffmonetizer/cli_v2`
- **Plattformen:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub kennzeichnet jedes Tag dieses Images als `linux/amd64`, auch die echten ARM-Builds, daher kann Docker sie nicht selbst auswählen. CashPilotClub stellt `arm64v8` auf einem Worker mit 64-Bit-ARM und `arm32v7` auf einem Worker mit 32-Bit-ARM bereit, je nach der Architektur, die der Worker meldet. Wenn du es manuell auf einem Raspberry Pi betreibst, gib ausdrücklich das Tag `arm64v8` (oder `arm32v7`) an.

### Umgebungsvariablen { #environment-variables }

| Variable | Feld | Erforderlich | Geheim | Beschreibung |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Ja | Ja | Der Wert von `authToken` im Local Storage deines Browsers beim aktuellen Dashboard |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | Nein | Nein | Name, der im Dashboard zur Geräteverwaltung angezeigt wird (Standard: `cashpilot-{hostname}`) |
| `HOME` | Data folder | Nein | Nein | Wo der Agent seine Geräte-ID speichert, im Datenvolume. Lass den Wert, wie er ist (Standard: `/var/lib/tm`) |

### Geräte-ID { #device-id }

Der Agent speichert seine Geräte-ID in `$HOME/.config/traffmonetizer/cli_device_ids.json`. CashPilotClub setzt `HOME=/var/lib/tm` und bindet dort das Volume `traffmonetizer-data` ein, so wie es Traffmonetizers eigene [Docker-Hub-Seite](https://hub.docker.com/r/traffmonetizer/cli_v2) tut. So behält das Gerät seine ID über Image-Updates und erneute Deployments hinweg. Jede zusätzliche Kopie auf einem Worker bekommt ihr eigenes Volume (`traffmonetizer-data-2`, `-3`, ...) und ihre eigene Geräte-ID. Wenn du eine Kopie entfernst, wird ihr Volume mit entfernt.

Kopien, die vor dem Volume bereitgestellt wurden, hielten die ID im Container selbst, daher registrierte jedes Update ein neues Gerät. Das erste erneute Deployment nach dem Upgrade legt die Volumes an, und jede Kopie registriert sich einmal als neues Gerät. Danach behält sie ihre ID. Entferne die alten Offline-Geräte im Traffmonetizer-Dashboard, wenn du eine aufgeräumte Liste möchtest.
