---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Kategorie:** Bandbreite teilen | **Status:** Aktiv
>
> **Website:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

## Beschreibung { #description }

Mit Repocket kannst du durch das Teilen deiner ungenutzten Internetbandbreite passives Einkommen erzielen. Residential-IPs verdienen am meisten; VPS- und Rechenzentrums-IPs werden zu niedrigeren Sätzen akzeptiert. Der Docker-Container authentifiziert sich mit der E-Mail-Adresse deines Kontos und einem API-Schlüssel aus dem Repocket-Dashboard (nicht mit deinem Passwort).

## Einnahmen-Schätzung { #earning-estimates }

| Kennzahl | Wert |
|--------|-------|
| Monatliche Spanne | $0 bis $4 (Schätzung) |
| Pro | Gerät |
| Mindestauszahlung | $4 ($2 nach der ersten Auszahlung) |
| Auszahlungshäufigkeit | Auf Anfrage |
| Zahlungsmethoden | Geschenkkarte (Tremendous), Krypto (USDT auf Polygon) |

> Residential-IPs verdienen mehr. VPS- und Rechenzentrums-IPs werden akzeptiert, aber zu niedrigeren Sätzen.

## Auszahlen { #cashing-out }

Repocket legt den Mindestbetrag pro Konto fest: Im Oktober 2026 betrug er $4 vor der ersten Auszahlung und $2 danach, deutlich unter den früher beworbenen $20. Methoden: Tremendous (an deine E-Mail-Adresse) oder USDT auf Polygon. Jede Anfrage muss innerhalb von 2 Stunden über einen per E-Mail gesendeten Link bestätigt werden, und es kann jeweils nur eine Anfrage ausstehen. Im Oktober 2026 lehnte Repocket eine Tremendous-Anfrage mit „Please, message support“ (Bitte kontaktiere den Support) ab, während USDT auf Polygon funktionierte.

## Voraussetzungen { #requirements }

| Voraussetzung | Wert |
|-------------|-------|
| Residential-IP | Ja |
| Geräte pro Konto | Repocket kann Limits festlegen. Seine Nutzungsbedingungen nennen keine feste Obergrenze. |
| Mindestbandbreite | Keine |
| GPU erforderlich | Nein |
| Mindestspeicher | Keiner |
| Unterstützte Plattformen | Docker, Windows, macOS, Linux, Android |

## Einrichtung { #setup-instructions }

### 1. Konto erstellen { #1-create-an-account }

Registriere dich bei [Repocket](https://link.repocket.com/b1zM).

<small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

### 2. API-Schlüssel holen { #2-get-your-api-key }

Melde dich an und öffne [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet) (Bandbreite teilen). Kopiere den **API key** (API-Schlüssel), der unter **Use this API key with Docker** (Diesen API-Schlüssel mit Docker verwenden) angezeigt wird. Dieser API-Schlüssel, nicht dein Kontopasswort, dient dem Docker-Container zur Authentifizierung.

### 3. Mit CashPilotClub bereitstellen { #3-deploy-with-cashpilot }

Öffne in der Web-UI von CashPilotClub **Catalog** (Katalog), klicke in der Zeile **Repocket** auf **Add** (Hinzufügen) oder klicke in der oberen Leiste auf **+ Add service** (+ Dienst hinzufügen) und wähle den Dienst dort aus. Gib die E-Mail-Adresse deines Kontos und den API-Schlüssel ein und klicke dann auf **Deploy Repocket**. Der Schlüssel ist eine UUID der Version 4: acht Hexadezimalzeichen, dann drei Gruppen aus vier Zeichen und schließlich zwölf, durch Bindestriche getrennt. CashPilotClub lehnt alles andere ab, bevor es den Worker kontaktiert, sodass ein versehentlich eingefügtes Passwort nie den Container erreicht. Der Einnahmen-Collector unter **Settings → Earnings collection** (Einstellungen → Einnahmen erfassen) ist eine separate Anmeldung mit der E-Mail-Adresse und dem Passwort deines Kontos; er konfiguriert nicht den Container.

### Container wiederherstellen, der ständig neu startet { #recover-a-container-that-keeps-restarting }

Ein Repocket-Container, der mit einem Passwort oder einem anderen falschen Wert in `RP_API_KEY` gestartet wurde, protokolliert den Fehler 403 `Access denined.` (diese Schreibweise stammt von Repocket), beendet sich und wird von Docker neu gestartet. Ein Wechsel des CashPilotClub-Images oder ein Neustart des Containers ändert seine Umgebung nicht. Der einzige Ausweg ist daher ein neuer Container:

1. Öffne Repocket auf dem Dashboard und klicke auf **Remove** (Entfernen). Es geht nichts verloren: Repocket bewahrt dein Guthaben und deine Geräte auf seiner Seite auf.
2. Stelle Repocket erneut bereit und gib den API-Schlüssel von der [Seite „Bandwidth sharing“](https://app.repocket.com/dashboard/share-internet) ein. CashPilotClub lehnt den alten gespeicherten Wert jetzt ab, sodass eine erneute Bereitstellung ihn nicht zurückbringen kann.
3. Prüfe nach einer Minute die Logs und die Neustartanzahl des Containers, um die Verbindung zu bestätigen.

## Docker-Konfiguration { #docker-configuration }

- **Image:** `repocket/repocket`
- **Plattformen:** linux/amd64, linux/arm64

### Umgebungsvariablen { #environment-variables }

| Variable | Feld | Erforderlich | Geheim | Beschreibung |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Ja | Nein | Die E-Mail-Adresse deines Repocket-Kontos |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | Ja | Ja | Dein Repocket-API-Schlüssel von der Seite „Bandwidth sharing“ im Dashboard (nicht dein Kontopasswort) |
