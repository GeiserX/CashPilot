---
source_hash: b9821f4054b3
---
# ProxyLite { #proxylite }

> **Kategorie:** Bandbreite teilen | **Status:** Aktiv
>
> **Website:** [proxylite.ru](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

## Beschreibung { #description }

ProxyLite macht deinen Internetverkehr zu Geld, indem du Bandbreite mit geprüften Organisationen teilst. Funktioniert sowohl mit Residential- als auch mit VPS- und Rechenzentrumsverbindungen. Die Einrichtung ist einfach und erfordert nur eine Benutzer-ID aus dem Dashboard. Der Dienst bietet eine großzügige lebenslange Empfehlungsprovision von 15 %.

## Einnahmen-Schätzung { #earning-estimates }

| Kennzahl | Wert |
|--------|-------|
| Monatliche Spanne | $0 bis $3 (Schätzung) |
| Pro | Gerät |
| Mindestauszahlung | $5 |
| Auszahlungshäufigkeit | Auf Anfrage |
| Zahlungsmethoden | Krypto, PayPal |

> Residential-IPs verdienen mehr. VPS- und Rechenzentrumsverbindungen werden zu niedrigeren Sätzen akzeptiert.

## Voraussetzungen { #requirements }

| Voraussetzung | Wert |
|-------------|-------|
| Residential-IP | Nein |
| Mindestbandbreite | Keine |
| GPU erforderlich | Nein |
| Mindestspeicher | Keiner |
| Unterstützte Plattformen | Docker, Windows, Linux |

## Einrichtung { #setup-instructions }

### 1. Konto erstellen { #1-create-an-account }

Registriere dich bei [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Öffne den Link und melde dich dann auf der Website im selben Browserfenster mit Google oder VK an, bevor du die App installierst, damit die Empfehlung erhalten bleibt.

<small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

### 2. Zugangsdaten holen { #2-get-your-credentials }

Nach der Registrierung in Schritt 1 wird deine Benutzer-ID im Dashboard unter `lk.proxylite.ru` angezeigt. Es handelt sich um eine numerische ID (z. B. `521465`).

### 3. Mit CashPilotClub bereitstellen { #3-deploy-with-cashpilot }

Öffne in der Web-UI von CashPilotClub **Catalog** (Katalog), klicke in der Zeile **ProxyLite** auf **Add** (Hinzufügen) oder klicke in der oberen Leiste auf **+ Add service** (+ Dienst hinzufügen) und wähle den Dienst dort aus. Füge deine Benutzer-ID ein und klicke auf **Deploy ProxyLite**.

## Docker-Konfiguration { #docker-configuration }

- **Image:** `proxylite/proxyservice`
- **Plattformen:** linux/amd64

### Umgebungsvariablen { #environment-variables }

| Variable | Feld | Erforderlich | Geheim | Beschreibung |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Ja | Nein | Die ID deines ProxyLite-Kontos (nach der Registrierung im Dashboard unter lk.proxylite.ru zu finden) |
