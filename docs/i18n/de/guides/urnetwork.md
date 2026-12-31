---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **Kategorie:** Bandbreite teilen | **Status:** Aktiv
>
> **Website:** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

## Beschreibung { #description }

URnetwork ist ein dezentrales VPN- und Bandbreiten-Netzwerk. Du verdienst, indem du als Community-Provider Bandbreite bereitstellst. Der Provider-Container authentifiziert sich mit der E-Mail-Adresse und dem Passwort deines Kontos (mit dem Unterbefehl `auth-provide` der Binärdatei), speichert das Sitzungs-JWT im Volume `urnetwork-data` und beginnt mit der Bereitstellung, ohne dass du ein Token manuell extrahieren musst.

## Einnahmen-Schätzung { #earning-estimates }

| Kennzahl | Wert |
|--------|-------|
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
| Unterstützte Plattformen | Docker, Windows, macOS, Linux, Android |

## Einrichtung { #setup-instructions }

### 1. Konto erstellen { #1-create-an-account }

Registriere dich bei [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

### 2. Zugangsdaten holen { #2-get-your-credentials }

Der Provider meldet sich mit der E-Mail-Adresse und dem Passwort deines URnetwork-Kontos an. Noch kein Konto? Registriere dich über [URnetwork](https://ur.io/c?bonus=1Q3G19). Wenn du das Konto mit der Anmeldung über Google oder Apple erstellt hast, lege zuerst ein Passwort dafür fest: Der Provider ohne grafische Oberfläche hat keinen Browser, in dem er einen SSO-Ablauf ausführen könnte.

### 3. Mit CashPilotClub bereitstellen { #3-deploy-with-cashpilotclub }

Öffne in der Web-UI von CashPilotClub **Catalog** (Katalog), klicke in der Zeile **URnetwork** auf **Add** (Hinzufügen) oder klicke in der oberen Leiste auf **+ Add service** (+ Dienst hinzufügen) und wähle den Dienst dort aus. Gib deine E-Mail-Adresse und dein Passwort ein und klicke auf **Deploy URnetwork**. Der Provider authentifiziert sich beim ersten Start (`Jwt written to /root/.urnetwork/jwt` in seinem Log), speichert die Sitzung im Volume `urnetwork-data` und beginnt mit der Bereitstellung.

### 4. Auszahlung erhalten { #4-get-paid }

URnetwork zahlt Provider in SN25α aus, dem Token des Bittensor-Subnetzes 25. Guthaben aus Settlement v2 sammelt sich ohne Verfallsdatum an.

1. Melde dich bei deinem URnetwork-Konto an und öffne **Earnings** (Einnahmen). Das Abo-Portal wickelt die Zahlungen für Abonnements ab.
2. Verknüpfe deinen Bittensor-Coldkey und erteile die Zustimmung zur Auszahlung.
3. Warte auf eine automatische Auszahlung oder verwende **Claim now** (Jetzt beanspruchen), wenn die Seite anzeigt, dass du dazu berechtigt bist. Bei beiden Optionen übernimmt URnetwork die Netzwerkgebühr.

Für eine direkte Beanspruchung verwendest du einen EVM-Gas-Key, der mit TAO aufgeladen ist. SN25α geht an deinen Coldkey. [URnetwork-Settlement-API](https://ur.io/docs/api/other)

> **URnetwork schon einmal bereitgestellt und nie etwas verdient?** Releases von CashPilotClub vor dieser Korrektur fragten eine Variable `UR_AUTH_TOKEN` ab, die die Provider-Binärdatei nie gelesen hat. Der Container lief daher einfach ohne Authentifizierung (Issue #344). Aktualisiere CashPilotClub und stelle URnetwork anschließend über **Deploy** (Bereitstellen) im Katalog erneut mit deiner E-Mail-Adresse und deinem Passwort bereit.

## Android-App { #android-app }

Die Android-App von URnetwork startet als VPN-Client, bei dem **Provide mode** (Bereitstellungsmodus) auf **Never** (Nie) gesetzt ist. Wenn du sie nur installierst und dich anmeldest, teilt sie nichts und verdient nichts, bis du die Bereitstellung einschaltest:

1. Öffne **Account > Settings > Provide mode** (Konto > Einstellungen > Bereitstellungsmodus) und wähle **Always** (Immer). (**Auto** teilt nur dann öffentlich, wenn dein eigenes VPN verbunden ist; **Network** (Netzwerk) teilt nur mit deinen eigenen Geräten.) Lass direkt darunter **Allow providing on cellular network** (Bereitstellung über das Mobilfunknetz erlauben) ausgeschaltet, es sei denn, du möchtest mobile Daten verbrauchen.
2. Schalte unter **Settings > General** (Einstellungen > Allgemein) die Option **Ignore battery optimizations** (Akku-Optimierungen ignorieren) ein, damit Android das Teilen im Hintergrund nicht beendet.
3. Öffne **Earnings** (Einnahmen) und verknüpfe eine Bittensor-Wallet, damit Auszahlungen gesendet werden können.

Wenn du Provide mode einschaltest, wird der Datenverkehr anderer Personen über deine Verbindung geleitet.

## Docker-Konfiguration { #docker-configuration }

- **Image:** `bringyour/community-provider:g4-latest` (der Release-Kanal, den die [Provider-Dokumentation](https://docs.ur.io/provider) als am stabilsten bezeichnet)
- **Plattformen:** linux/amd64, linux/arm64

### Umgebungsvariablen { #environment-variables }

| Variable | Feld | Erforderlich | Geheim | Beschreibung |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Ja | Nein | Die E-Mail-Adresse deines URnetwork-Kontos |
| `UR_PASSWORD` | Password | Ja | Ja | Das Passwort deines URnetwork-Kontos (ohne Leerzeichen); wird von `auth-provide` verwendet, die Sitzung bleibt im Volume gespeichert |
