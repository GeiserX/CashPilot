---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Kategorie:** Bandbreite teilen | **Status:** Aktiv
>
> **Website:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

## Beschreibung { #description }

Earn.fm bezahlt dich für das Teilen deiner Internetbandbreite. Die Authentifizierung erfolgt über einen UUID-API-Schlüssel aus dem Dashboard. Ein schlankes Docker-Image mit unkomplizierter Bereitstellung.

## Einnahmen-Schätzung { #earning-estimates }

| Kennzahl | Wert |
|--------|-------|
| Monatliche Spanne | $0 bis $3 (Schätzung) |
| Pro | Gerät |
| Mindestauszahlung | $15 |
| Auszahlungshäufigkeit | Auf Anfrage |
| Zahlungsmethoden | Krypto, PayPal, Geschenkkarte, Bank |

> Eine relativ neue Plattform. Die Einnahmen variieren je nach Standort und verfügbarer Bandbreite.

## Auszahlen { #cashing-out }

Mindestens $15. Methoden: USDT auf BEP20 oder Polygon ($1 Gebühr) oder TRC20 ($3 Gebühr), PayPal, Amazon- oder Starbucks-Geschenkkarten ab $15 oder eine Banküberweisung ab $1.000, von der Überweisungsgebühren abgezogen werden. Vor der ersten Auszahlung füllst du ein Abrechnungsprofil (offizieller Name und Adresse) aus, das für die Auszahlungsbelege verwendet wird.

## Voraussetzungen { #requirements }

| Voraussetzung | Wert |
|-------------|-------|
| Residential-IP | Bevorzugt; VPS/Rechenzentrum erlaubt |
| Geräte pro IP | 1 |
| Mindestbandbreite | Keine |
| GPU erforderlich | Nein |
| Mindestspeicher | Keiner |
| Unterstützte Plattformen | Docker, Linux |

## Einrichtung { #setup-instructions }

### 1. Konto erstellen { #1-create-an-account }

Registriere dich bei [Earn.fm](https://earn.fm/ref/GEISYB91).

<small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

### 2. API-Schlüssel holen { #2-get-your-api-key }

Gehe nach der Registrierung zu [app.earn.fm](https://app.earn.fm) > Account Settings und kopiere deinen UUID-API-Schlüssel.

### 3. Mit CashPilotClub bereitstellen { #3-deploy-with-cashpilot }

Öffne in der Web-UI von CashPilotClub **Catalog** (Katalog), klicke in der Zeile **Earn.fm** auf **Add** (Hinzufügen) oder klicke in der oberen Leiste auf **+ Add service** (+ Dienst hinzufügen) und wähle den Dienst dort aus. Füge deinen API-Schlüssel ein und klicke auf **Deploy Earn.fm**.

Der API-Schlüssel betreibt nur den Client. Um dein Guthaben auf dem Dashboard von CashPilotClub zu sehen, trage deine E-Mail-Adresse und dein Passwort für Earn.fm unter **Settings → Earnings collection** (Einstellungen → Einnahmen erfassen) ein.

## Flottenbetreiber (Fleetshare) { #fleet-operators-fleetshare }

Earn.fm bietet für größere Flotten außerdem eine Anbieterstufe namens **Fleetshare**. Fleetshare ist nicht als Dienst im Katalog von CashPilotClub aufgeführt: Es erfordert eine manuelle Genehmigung durch das Team, eine Online-KYC-Prüfung und eine unterzeichnete Lieferantenvereinbarung. Außerdem verwendet sein Container-Image Host-Netzwerke und lädt Watchtower, was mit den Voreinstellungen von CashPilotClub zur Netzwerkisolierung und zu festgelegten Images kollidiert. Sieh dir die [Fleetshare-Voraussetzungen](https://docs.fleetshare.ch/get-started/prerequisits/) an, wenn du eine geeignete Flotte direkt betreibst.

## Docker-Konfiguration { #docker-configuration }

- **Image:** `earnfm/earnfm-client`
- **Plattformen:** linux/amd64, linux/arm64, linux/arm/v7

### Umgebungsvariablen { #environment-variables }

| Variable | Feld | Erforderlich | Geheim | Beschreibung |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | Ja | Ja | UUID-API-Schlüssel aus app.earn.fm > Account Settings |
