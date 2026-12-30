---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **Kategorie:** Bandbreite teilen | **Status:** Aktiv
>
> **Website:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Empfehlungslink: Der Maintainer von CashPilotClub kann damit eine Provision verdienen.</small>

> **Warnung: Honeygain kann dein Konto sperren und dein Guthaben entfernen.** Im [Hilfecenter](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) heißt es, dass ein automatisiertes System Konten sperrt, dass Honeygain nicht angibt, welche Aktivität dazu geführt hat, und dass die Credits entfernt werden. Im November und Dezember 2026 berichteten drei [Trustpilot](https://www.trustpilot.com/review/honeygain.com)-Rezensenten von einer Sperre oder Blockierung, als sie auszahlen wollten. Honeygain hat unser eigenes Konto am 22. Dezember 2026 ohne Vorwarnung gesperrt, und [unser Einspruch](../research/our-payouts.md#honeygain-account-suspension) war am 25. Dezember noch offen. Unsere drei früheren Auszahlungen sind angekommen.
>
> **Unsere Meinung:** Wir empfehlen Honeygain nicht. Wir sind der Ansicht, dass ein Mensch einen Fall prüfen sollte, bevor ein Konto und sein Guthaben verloren gehen. Wenn du es trotzdem nutzt, betreibe ein Gerät pro IP-Adresse, verwende kein VPN und keinen Proxy und zahle aus, sobald du das Minimum erreichst. Siehe [Wenn dein Konto gesperrt wird](#if-your-account-is-suspended).

## Beschreibung { #description }

Teile deine ungenutzte Internetbandbreite und erziele passives Einkommen. Honeygain leitet Verkehr für Web-Intelligence, Content-Delivery und Marktforschung über deine Verbindung. Honeygain kann ein Konto automatisch sperren und die darin enthaltenen Credits entfernen. Lies die Anleitung, bevor du dich anmeldest.

## Einnahmen-Schätzung { #earning-estimates }

| Kennzahl | Wert |
|--------|-------|
| Mindestauszahlung | $20 (Honeygain-Modus / PayPal); $0,50 über JumpTask ($1 erste Auszahlung) |
| Auszahlungshäufigkeit | Auf Anfrage |
| Zahlungsmethoden | PayPal, Geschenkkarte, Krypto |

> Die Einnahmen variieren je nach Standort. IPs in den USA und der EU verdienen mehr. Höchstens 10 Geräte pro Konto.

## Auszahlen { #cashing-out }

Zwei Modi mit getrennten Mindestbeträgen. Im Honeygain-Modus liegt das Minimum bei $20 (20.000 Credits), ausgezahlt an PayPal über Tipalti (etwa 15 % Gebühr) oder an JumpTask übertragen. Im JumpTask-Modus werden Einnahmen als JumpTask-Credits zum festen Kurs gesammelt (1.000 Credits = $1,00) ohne Honeygain-Übertragungsgebühr und über GIFQ (`redeem.gifq.com`) als Geschenkkarten, Prepaid-Wallets oder Krypto (Bitcoin, Ethereum, Tron, USDC) ab $0,50 ausgezahlt ($1 für die erste Auszahlung; einige Optionen haben ein höheres Minimum). Für eine Honeygain-Auszahlungsanfrage brauchst du einen sechsstelligen Code, der per E-Mail gesendet wird. Die erste PayPal-Auszahlung bleibt auf „waiting for details“ (Warten auf Angaben), bis du dich über den per E-Mail gesendeten Link bei Tipalti registrierst. Dieser Link funktioniert nur einmal. Öffne ihn also, wenn du den Vorgang in einem Zug abschließen kannst und dein Telefon zur Hand hast: Nach dem Festlegen eines Passworts musst du bei Tipalti eine Mobilfunknummer per SMS bestätigen (die Codes laufen innerhalb weniger Minuten ab). Danach fragt Tipalti deinen Namen, deine Adresse, dein Land, dein Geburtsdatum und deine PayPal-Adresse ab. Tipalti berechnet $2,02 pro Zahlung; wähle USD, um die Gebühr von 1,9–3 % für die Währungsumrechnung zu vermeiden. Die Zahlung erfolgt innerhalb von 2 Werktagen. Das Guthaben verlässt dein Konto, sobald du die Auszahlung anforderst, auch während die Auszahlung noch auf Tipalti wartet. Bei jeder späteren Tipalti-Anmeldung wird ein neuer SMS-Code gesendet, es sei denn, du aktivierst die Option, sich das Gerät 30 Tage lang zu merken. Im Oktober 2026 verlangte Tipalti von einem Zahlungsempfänger in Spanien kein Steuerformular.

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

Der Container meldet sich mit der E-Mail-Adresse und dem Passwort deines Honeygain-Kontos an. Der Einnahmen-Collector von CashPilotClub verwendet dieselben beiden Angaben unter **Settings → Earnings collection** (Einstellungen → Einnahmen erfassen).

### 3. Mit CashPilotClub bereitstellen { #3-deploy-with-cashpilotclub }

Öffne in der Web-UI von CashPilotClub **Catalog** (Katalog), klicke in der Zeile **Honeygain** auf **Add** (Hinzufügen) oder klicke in der oberen Leiste auf **+ Add service** (+ Dienst hinzufügen) und wähle den Dienst dort aus. Gib deine E-Mail-Adresse und dein Passwort ein und klicke auf **Deploy Honeygain**.

## Wenn eine Kopie keine Aufträge mehr erhält { #when-one-copy-stops-getting-work }

Eine Honeygain-Kopie kann verbunden bleiben und tagelang fast keinen Verkehr erhalten, während deine anderen Kopien weiterarbeiten. Ihr Container läuft, ihr Log sieht normal aus und dein Guthaben wächst durch die anderen Kopien weiter, sodass sonst nichts darauf hinweist.

Wenn du zwei oder mehr Kopien betreibst, vergleicht CashPilotClub den Verkehr, den jede Kopie sendet. Sendet eine Kopie 12 Stunden in Folge weniger als 5 % des Medians der anderen Kopien, benachrichtigt dich CashPilotClub über die Glocke und deine Benachrichtigungen. Der Median muss außerdem in jeder dieser Stunden mindestens 10 MB betragen, damit eine ruhige Phase bei allen Kopien keine Benachrichtigung auslöst. Die Benachrichtigung verschwindet, sobald die Kopie wieder Verkehr überträgt. CashPilotClub startet die Kopie nicht selbst neu. Sieh dir ihre Logs an und starte sie über das Dashboard neu, wenn die Störung anhält.

## Wenn dein Konto gesperrt wird { #if-your-account-is-suspended }

Honeygain nimmt Einsprüche an. Auf der [Seite zu Kontosperrungen](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) ist das Formular verlinkt, und dort heißt es, dass jeder Einspruch im Einzelfall geprüft wird.

Wenn du in der Europäischen Union lebst, gibt dir die [DSGVO](https://eur-lex.europa.eu/eli/reg/2016/679/oj) zusätzliche Rechte, die du schriftlich geltend machen kannst:

- **Artikel 15** gibt dir das Recht, eine Kopie der personenbezogenen Daten anzufordern, die ein Unternehmen über dich speichert. Wenn Artikel 22 auf die Entscheidung Anwendung findet, umfasst dies auch aussagekräftige Informationen über die involvierte Logik.
- **Artikel 22** betrifft Entscheidungen, die ausschließlich auf einer automatisierten Verarbeitung beruhen und dir gegenüber rechtliche Wirkung entfalten oder dich in ähnlicher Weise erheblich beeinträchtigen. Es gibt Ausnahmen, etwa wenn die Entscheidung für einen Vertrag erforderlich ist. In diesem Fall kannst du dennoch verlangen, dass ein Mensch eingreift, deinen Standpunkt darlegen und die Entscheidung anfechten.

Ob ein gesperrtes Konto als eine solche Entscheidung zählt, hängt vom Einzelfall ab. Uns ist keine Behörde bekannt, die über Sperrungen von Honeygain entschieden hat. In der [Datenschutzerklärung](https://www.honeygain.com/privacy-policy/) von Honeygain heißt es, das Unternehmen treffe keine Entscheidungen mit rechtlicher Wirkung, die ausschließlich auf automatisierter Verarbeitung beruhen, und von Algorithmen markierte Aktivitäten würden von einem Menschen geprüft. Im Hilfecenter heißt es, das System sperre das Konto automatisch. Wir haben beide Seiten am 25. Dezember 2026 geprüft.

## Docker-Konfiguration { #docker-configuration }

- **Image:** `honeygain/honeygain`
- **Plattformen:** linux/amd64, linux/arm64, linux/arm/v7

### Umgebungsvariablen { #environment-variables }

| Variable | Feld | Erforderlich | Geheim | Beschreibung |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Ja | Nein | Die E-Mail-Adresse deines Honeygain-Kontos |
| `HONEYGAIN_PASSWORD` | Password | Ja | Ja | Das Passwort deines Honeygain-Kontos |
| `HONEYGAIN_DEVICE_NAME` | Device name | Nein | Nein | Name, der in deinem Honeygain-Dashboard angezeigt wird (Standard: `cashpilot-{hostname}`) |
