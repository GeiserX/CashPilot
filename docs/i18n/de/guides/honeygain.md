---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Kategorie:** Bandbreite teilen | **Status:** Aktiv
>
> **Website:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

## Beschreibung { #description }

Teile deine ungenutzte Internetbandbreite und erziele passives Einkommen. Honeygain leitet Verkehr für Web-Intelligence, Content-Delivery und Marktforschung über deine Verbindung. Eine der etabliertesten Plattformen zum Teilen von Bandbreite mit über 12 Millionen Nutzern und mehr als 1 Million abgeschlossenen Auszahlungen.

## Einnahmen-Schätzung { #earning-estimates }

| Kennzahl | Wert |
|--------|-------|
| Monatliche Spanne | $0 bis $5 (Schätzung) |
| Pro | Gerät |
| Mindestauszahlung | $20 |
| Auszahlungshäufigkeit | Auf Anfrage |
| Zahlungsmethoden | PayPal, Krypto |

> Die Einnahmen variieren je nach Standort. IPs in den USA und der EU verdienen mehr. Höchstens 10 Geräte pro Konto.

## Auszahlen { #cashing-out }

Mindestens $20 (20.000 Credits). Es gibt zwei Möglichkeiten: PayPal über Tipalti mit etwa 15 % Gebühr oder JumpTask-Credits ohne Gebühr, ausgezahlt in ein JumpTask-Wallet. Für eine Anfrage brauchst du einen sechsstelligen Code, der per E-Mail gesendet wird. Die erste PayPal-Auszahlung bleibt auf „waiting for details“ (Warten auf Angaben), bis du dich über den per E-Mail gesendeten Link bei Tipalti registrierst. Dieser Link funktioniert nur einmal. Öffne ihn also, wenn du den Vorgang in einem Zug abschließen kannst und dein Telefon zur Hand hast: Nach dem Festlegen eines Passworts musst du bei Tipalti eine Mobilfunknummer per SMS bestätigen (die Codes laufen innerhalb weniger Minuten ab). Danach fragt Tipalti deinen Namen, deine Adresse, dein Land, dein Geburtsdatum und deine PayPal-Adresse ab. Tipalti berechnet $2,02 pro Zahlung; wähle USD, um die Gebühr von 1,9–3 % für die Währungsumrechnung zu vermeiden. Die Zahlung erfolgt innerhalb von 2 Werktagen. Das Guthaben verlässt dein Konto, sobald du die Auszahlung anforderst, auch während die Auszahlung noch auf Tipalti wartet. Bei jeder späteren Tipalti-Anmeldung wird ein neuer SMS-Code gesendet, es sei denn, du aktivierst die Option, sich das Gerät 30 Tage lang zu merken. Im Oktober 2026 verlangte Tipalti von einem Zahlungsempfänger in Spanien kein Steuerformular.

## Voraussetzungen { #requirements }

| Voraussetzung | Wert |
|-------------|-------|
| Residential-IP | Ja |
| Geräte pro IP | 1 |
| Geräte pro Konto | 10 |
| Mindestbandbreite | Keine |
| GPU erforderlich | Nein |
| Mindestspeicher | Keiner |
| Unterstützte Plattformen | Docker, Windows, macOS, Linux, Android |

## Einrichtung { #setup-instructions }

### 1. Konto erstellen { #1-create-an-account }

Registriere dich bei [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

### 2. Zugangsdaten holen { #2-get-your-credentials }

Der Container meldet sich mit der E-Mail-Adresse und dem Passwort an, die du bei dashboard.honeygain.com verwendest. Der Einnahmen-Collector von CashPilotClub verwendet dieselben beiden Angaben unter **Settings → Earnings collection** (Einstellungen → Einnahmen erfassen).

### 3. Mit CashPilotClub bereitstellen { #3-deploy-with-cashpilot }

Öffne in der Web-UI von CashPilotClub **Catalog** (Katalog), klicke in der Zeile **Honeygain** auf **Add** (Hinzufügen) oder klicke in der oberen Leiste auf **+ Add service** (+ Dienst hinzufügen) und wähle den Dienst dort aus. Gib deine E-Mail-Adresse und dein Passwort ein und klicke auf **Deploy Honeygain**.

## Wenn eine Kopie keine Aufträge mehr erhält { #when-one-copy-stops-getting-work }

Eine Honeygain-Kopie kann verbunden bleiben und tagelang fast keinen Verkehr erhalten, während deine anderen Kopien weiterarbeiten. Ihr Container läuft, ihr Log sieht normal aus und dein Guthaben wächst durch die anderen Kopien weiter, sodass sonst nichts darauf hinweist.

Wenn du zwei oder mehr Kopien betreibst, vergleicht CashPilotClub den Verkehr, den jede Kopie sendet. Sendet eine Kopie 12 Stunden in Folge weniger als 5 % des Medians der anderen Kopien, benachrichtigt dich CashPilotClub über die Glocke und deine Benachrichtigungen. Der Median muss außerdem in jeder dieser Stunden mindestens 10 MB betragen, damit eine ruhige Phase bei allen Kopien keine Benachrichtigung auslöst. Die Benachrichtigung verschwindet, sobald die Kopie wieder Verkehr überträgt. CashPilotClub startet die Kopie nicht selbst neu. Sieh dir ihre Logs an und starte sie über das Dashboard neu, wenn die Störung anhält.

## Docker-Konfiguration { #docker-configuration }

- **Image:** `honeygain/honeygain`
- **Plattformen:** linux/amd64, linux/arm64, linux/arm/v7

### Umgebungsvariablen { #environment-variables }

| Variable | Feld | Erforderlich | Geheim | Beschreibung |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Ja | Nein | Die E-Mail-Adresse deines Honeygain-Kontos |
| `HONEYGAIN_PASSWORD` | Password | Ja | Ja | Das Passwort deines Honeygain-Kontos |
| `HONEYGAIN_DEVICE_NAME` | Device name | Nein | Nein | Name, der in deinem Honeygain-Dashboard angezeigt wird (Standard: `cashpilot-{hostname}`) |
