---
source_hash: b7929b6eae57
---
# URnetwork { #urnetwork }

> **Kategorie:** Bandbreite teilen | **Status:** Aktiv
>
> **Website:** [ur.io](https://ur.io/c?bonus=1Q3G19)
>
> <small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

## Beschreibung { #description }

URnetwork ist ein dezentrales VPN- und Bandbreiten-Netzwerk. Du verdienst, indem du als Community-Provider Bandbreite bereitstellst. Der Provider-Container authentifiziert sich mit der E-Mail-Adresse und dem Passwort deines Kontos (mit dem Unterbefehl `auth-provide` der Binärdatei), speichert das Sitzungs-JWT im Volume `urnetwork-data` und beginnt mit der Bereitstellung, ohne dass du ein Token manuell extrahieren musst.

## Einnahmen-Schätzung { #earning-estimates }

| Kennzahl | Wert |
|--------|-------|
| Monatliche Spanne | $0 bis $5 (Schätzung) |
| Pro | Gerät |
| Mindestauszahlung | Nicht angegeben |
| Auszahlungshäufigkeit | Pro Epoche (wöchentlich), durch Beanspruchen |
| Zahlungsmethoden | Krypto (SN25α auf Bittensor) |

> Funktioniert auf VPSs und Residential-IPs. Die Auszahlung erfolgt seit dem 6. Oktober 2026 in SN25α (Bittensor-Subnetz 25) pro wöchentlicher Epoche. Der Proxy-Modus für Einrichtungen mit mehreren IPs wird unterstützt.

## Voraussetzungen { #requirements }

| Voraussetzung | Wert |
|-------------|-------|
| Residential-IP | Nein |
| Mindestbandbreite | Keine |
| GPU erforderlich | Nein |
| Mindestspeicher | Keiner |
| Unterstützte Plattformen | Docker, Windows, macOS, Linux |

## Einrichtung { #setup-instructions }

### 1. Konto erstellen { #1-create-an-account }

Registriere dich bei [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

### 2. Zugangsdaten holen { #2-get-your-credentials }

Der Provider meldet sich mit deinem normalen URnetwork-Konto an: mit der E-Mail-Adresse und dem Passwort, die du bei [ur.io](https://ur.io) verwendest. Noch kein Konto? Registriere dich über [ur.io](https://ur.io/c?bonus=1Q3G19). Wenn du das Konto mit der Anmeldung über Google oder Apple erstellt hast, lege zuerst ein Passwort dafür fest: Der Provider ohne grafische Oberfläche hat keinen Browser, in dem er einen SSO-Ablauf ausführen könnte.

### 3. Mit CashPilotClub bereitstellen { #3-deploy-with-cashpilot }

Öffne in der Web-UI von CashPilotClub **Catalog** (Katalog), klicke in der Zeile **URnetwork** auf **Add** (Hinzufügen) oder klicke in der oberen Leiste auf **+ Add service** (+ Dienst hinzufügen) und wähle den Dienst dort aus. Gib deine E-Mail-Adresse und dein Passwort ein und klicke auf **Deploy URnetwork**. Der Provider authentifiziert sich beim ersten Start (`Jwt written to /root/.urnetwork/jwt` in seinem Log), speichert die Sitzung im Volume `urnetwork-data` und beginnt mit der Bereitstellung.

### 4. Auszahlung erhalten { #4-get-paid }

URnetwork zahlt Provider in SN25α aus, dem Token des Bittensor-Subnetzes 25. Guthaben aus Settlement v2 sammelt sich ohne Verfallsdatum an.

1. Melde dich bei [ur.io/app/account/earnings](https://ur.io/app/account/earnings) an. Das Portal pay.ur.io ist für Abonnements, nicht für Auszahlungen.
2. Verknüpfe deinen Bittensor-Coldkey und erteile die Zustimmung zur Auszahlung.
3. Warte auf eine automatische Auszahlung oder verwende **Claim now** (Jetzt beanspruchen), wenn die Seite anzeigt, dass du dazu berechtigt bist. Bei beiden Optionen übernimmt URnetwork die Netzwerkgebühr.

Für eine direkte Beanspruchung verwendest du einen EVM-Gas-Key, der mit TAO aufgeladen ist. SN25α geht an deinen Coldkey. [URnetwork-Settlement-API](https://ur.io/docs/api/other)

> **URnetwork schon einmal bereitgestellt und nie etwas verdient?** Releases von CashPilotClub vor dieser Korrektur fragten eine Variable `UR_AUTH_TOKEN` ab, die die Provider-Binärdatei nie gelesen hat. Der Container lief daher einfach ohne Authentifizierung (Issue #344). Aktualisiere CashPilotClub und stelle URnetwork anschließend über **Deploy** (Bereitstellen) im Katalog erneut mit deiner E-Mail-Adresse und deinem Passwort bereit.

## Docker-Konfiguration { #docker-configuration }

- **Image:** `bringyour/community-provider:g4-latest` (der Release-Kanal, den die [Provider-Dokumentation](https://docs.ur.io/provider) als am stabilsten bezeichnet)
- **Plattformen:** linux/amd64, linux/arm64

### Umgebungsvariablen { #environment-variables }

| Variable | Feld | Erforderlich | Geheim | Beschreibung |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Ja | Nein | Die E-Mail-Adresse deines URnetwork-Kontos (Anmeldung bei ur.io) |
| `UR_PASSWORD` | Password | Ja | Ja | Das Passwort deines URnetwork-Kontos (ohne Leerzeichen); wird von `auth-provide` verwendet, die Sitzung bleibt im Volume gespeichert |
