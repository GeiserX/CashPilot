---
source_hash: 8dce62a2140c
---
# Einnahmen-Export für die Steuer { #income-export-for-taxes }

Öffne **Payouts** (Auszahlungen), such **Income for taxes** (Einnahmen für die Steuer) und wähle einen Zeitraum, eine Währung und ein Format. **This year** (Dieses Jahr) reicht bis heute, und **Last year** (Letztes Jahr) umfasst das vorige Kalenderjahr. Lass die Daten leer, um die verfügbare Historie bis heute zu exportieren. CashPilot verwendet UTC-Daten und schließt beide Enden des Zeitraums ein.

**Format** hat drei Optionen:

- **CashPilot CSV (all rows)** (CashPilot-CSV, alle Zeilen). Jede verdiente, aufgelaufene und Auszahlungszeile, mit den unten aufgeführten Spalten.
- **Koinly universal: payouts (cash basis)** (Koinly Universal: Auszahlungen, Zuflussprinzip). Eine Datei, die Koinly unverändert importiert. Sie hat eine Zeile pro bestätigter Auszahlung. Siehe [Koinly-Datei](#koinly-file).
- **Koinly universal: earnings (accrual basis)** (Koinly Universal: Einnahmen, Periodenabgrenzung). Dasselbe Koinly-Format, mit verdienten und aufgelaufenen Einnahmen, summiert pro abgeschlossenem UTC-Monat.

Dieser Export ist keine Steuerberatung. Er hält fest, was CashPilot gesehen hat. Die Steuerregeln dort, wo du deine Steuererklärung abgibst, bestimmen, was du melden musst und wann.

CashPilot löscht Einnahmen-Messwerte 400 Tage nach ihrer Aufzeichnung. Es behält für jeden Dienst den letzten älteren Messwert, damit es den nächsten Zuwachs messen kann. Die CSV verwendet die verbleibende Historie, daher kann ein vergangenes Jahr nur einen Teil seiner verdienten oder aufgelaufenen Einnahmen enthalten.

## Die jährliche Erinnerung { #the-yearly-reminder }

Vom 1. Dezember bis zum 31. Januar erinnert CashPilot Eigentümer daran, den Export herunterzuladen. Die Erinnerung erscheint in der Glocke des Dashboards mit einem Link zum Export und zu dieser Seite. Deine Benachrichtigungskanäle erhalten die Erinnerung einmal im Dezember und einmal im Januar, außerhalb der unter **Einstellungen** > **Benachrichtigungen** eingestellten Ruhezeit. Standardmäßig gilt die Ruhezeit von 21:00 bis 09:00 Uhr. Die Erinnerung erscheint nur, wenn CashPilot für das betreffende Jahr einen Messwert über null oder eine bestätigte Auszahlung erfasst hat.

- **Im Dezember** weist sie darauf hin, dass das Jahr bald endet. Die meisten Länder besteuern das Kalenderjahr, darunter Spanien.
- **Im Januar** ist das Jahr vollständig. Es ist auch der letzte Monat, in dem das ganze Jahr noch vorhanden ist: Messwerte werden nach 400 Tagen gelöscht, daher verschwinden die ersten Tage des Jahres ab Anfang Februar. Die Steuererklärung folgt oft später, in Spanien zum Beispiel von April bis Juni. Lade das Jahr also im Januar herunter und bewahre die Datei auf.

**Dismiss** (Ausblenden) im Dezember blendet sie bis zum 1. Januar aus, dann erscheint sie noch einmal für das vollständige Jahr. **Dismiss** (Ausblenden) im Januar blendet sie bis zum nächsten Dezember aus.

## Wähle eine Buchungsgrundlage { #choose-an-accounting-basis }

- **Zuflussprinzip.** Verwende die Auszahlungszeilen. Sie erfassen Geld, das der Dienst ausgezahlt hat. CashPilot nimmt nur bestätigte Auszahlungen auf.
- **Periodenabgrenzung.** Verwende die verdienten und aufgelaufenen Zeilen. Verdiente Zeilen zeigen Guthaben, das du nach den Bedingungen des Dienstes auszahlen kannst. Aufgelaufene Zeilen zeigen unbezahltes Pool-Guthaben, das der Pool vielleicht nie zahlt.

Verwende für dieselben Einnahmen eine einzige Grundlage. Fügst du Auszahlungszeilen zu den verdienten und aufgelaufenen Zeilen hinzu, kann dasselbe Geld doppelt gezählt werden. Prüfe, welche Grundlage für deine Steuererklärung gilt.

## CSV-Spalten { #csv-columns }

| Spalte | Bedeutung |
|---|---|
| date | UTC-Tag des späteren Messwerts oder der Auszahlung. Eine Auszahlung verwendet das Datum, das du eingegeben hast, oder den Tag, an dem CashPilot sie erkannt hat. |
| period_start | UTC-Tag des vorherigen Messwerts für diesen Dienst und diese Quelle. Bei Auszahlungen leer. Eine Lücke zwischen Messwerten bedeutet, dass der Betrag den ganzen Zeitraum abdeckt. |
| kind | earned, accrued oder payout. |
| service | Dienst-ID in CashPilot. |
| coin | Währungs- oder Token-Code, wie CashPilot ihn aufgezeichnet hat. |
| amount | Betrag in dieser Währung oder diesem Token. |
| usd_rate | Anzahl US-Dollar pro Einheit von coin. |
| usd_value | Betrag, bewertet in US-Dollar. |
| local_currency | Fiat-Währung, die du für den Export gewählt hast. |
| local_rate | Einheiten deiner gewählten Währung pro US-Dollar. |
| local_value | Betrag, bewertet in deiner gewählten Währung. |
| method | Auszahlungsmethode, falls aufgezeichnet. |

Eine leere Bewertung bedeutet, dass der Kurs nicht verfügbar war. Der native Betrag ist trotzdem vorhanden. CashPilot überspringt interne Punkte wie Grass-Punkte in den Einnahmen-Messwerten. Der erste Messwert pro Quelle liefert einen Anfangsbestand. Spätere Zeilen erfassen Zuwächse, daher kann die CSV nach dem ältesten Messwert im gewählten Zeitraum beginnen.

Liest mehr als eine Quelle dasselbe Konto, kann die CSV diese Einnahmen mehr als einmal zählen.

Der USD-Kurs stammt aus dem späteren Messwert oder aus dem Auszahlungsdatensatz. Ergänzt CashPilot nachträglich den Preis eines Messwerts, verwendet es den Preis von CoinGecko um 00:00 UTC an diesem Tag. Um USD in deine gewählte Währung umzurechnen, verwendet CashPilot den jüngsten Referenzkurs der EZB am Tag der Zeile oder davor. Das deckt Wochenenden, Feiertage und Tage ab, an denen die EZB ihren Kurs noch nicht veröffentlicht hat. [Tageskurse von Frankfurter](https://frankfurter.dev/v1/)

Frankfurter führt diese Währungen für den Export. [Unterstützte Währungen](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR und ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD und ZAR.

Wähle USD, wenn deine Währung nicht in dieser Liste steht oder Frankfurter nicht verfügbar ist.

## Koinly-Datei { #koinly-file }

Die beiden Koinly-Formate verwenden die Universal-Vorlage von Koinly. Koinly liest die Spalten anhand ihres Namens. [Koinly-Universal-Vorlage](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

Das Beispiel verwendet erfundene Beträge.

| Spalte | Was CashPilot schreibt |
|---|---|
| Date | UTC-Zeit als YYYY-MM-DD HH:mm:ss. Eine Auszahlung behält ihre aufgezeichnete Uhrzeit. Eine Auszahlung, die du von Hand eingegeben hast, zeigt 12:00:00. Eine monatliche Einnahmenzeile verwendet den letzten Tag ihres Monats um 00:00:00. |
| Sent Amount, Sent Currency | Leer. Einnahmen sind eine Einzahlung, daher ist nur die Received-Seite ausgefüllt. |
| Received Amount, Received Currency | Der Betrag und der Coin, wie CashPilot ihn aufgezeichnet hat. |
| Fee Amount, Fee Currency | Leer. CashPilot zeichnet keine Gebühren auf. |
| Net Worth Amount, Net Worth Currency | Der Wert in der Währung, die du gewählt hast. Fehlt dieser Kurs, ist der Wert in USD angegeben. Beide sind leer, wenn der Coin keinen Preis hatte, und Koinly verwendet dann seinen eigenen Preis. Eine Monatszeile hat nur dann einen Wert, wenn jeder Messwert darin einen Wert in derselben Währung hat. |
| Tag | mining für Mining-Dienste, reward für DePIN-Dienste und other income für Dienste der Kategorien Bandbreite, Speicher und Rechenleistung. Koinly zählt alle drei als Einnahmen. |
| Description | CashPilot, die Dienst-ID und die Auszahlungsmethode oder der Monat, den die Zeile abdeckt, von seinem ersten bis zu seinem letzten Tag. |
| TxHash | Leer. CashPilot zeichnet keine Transaktions-Hashes auf. |

Koinly berechnet den Preis eines Steuerberichts nach der Anzahl der Transaktionen in einem Steuerjahr: bis zu 100, 1.000, 3.000 oder 10.000. [Koinly-Steuertarife](https://support.koinly.io/en/articles/9856841-tax-plans) Einnahmen-Messwerte kommen für jeden Dienst etwa einmal am Tag, daher ergibt eine Zeile pro Messwert bei 10 Diensten etwa 3.650 Zeilen im Jahr. Deshalb hat die Datei nach Periodenabgrenzung eine Zeile für jeden Monat, Dienst, Coin und jede Art: etwa 120 Zeilen im Jahr für 10 Dienste. Jeder Messwert erhält den Wert seines eigenen Tages, bevor CashPilot ihn zum Monat addiert. Hat jeder Messwert einen Wert, ist der Gesamtwert des Monats daher derselbe wie in der CashPilot-CSV. Der Preis dafür ist das Datum: Koinly sieht die Coins am letzten Tag des Monats eingehen. Verwende die CashPilot-CSV, wenn du jeden Zufluss an seinem eigenen Tag melden musst.

Die Datei nach Periodenabgrenzung enthält nur ganze, abgeschlossene UTC-Monate, daher bleibt eine Monatszeile normalerweise unverändert, nachdem du sie importiert hast:

- Der Zeitraum wird auf Monatsgrenzen ausgerichtet. Der Anfang rückt auf den 1. seines Monats zurück, und das Ende rückt auf den letzten Tag seines Monats vor.
- Der laufende Monat bleibt außen vor, bis er endet, weil sich der heutige Messwert noch ändert. Exportiere nach Monatsende erneut, um ihn hinzuzufügen.
- Ein Monat bleibt auch außen vor, wenn die Löschung nach 400 Tagen einen seiner Messwerte entfernen kann. **Income for taxes** (Einnahmen für die Steuer) zeigt, welche Monate die Datei enthält, bevor du sie herunterlädst.
- Ein späterer Export wiederholt Datum, Coin und Betrag jeder Zeile, daher überspringt Koinly sie als Duplikat. [Duplikaterkennung von Koinly](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Ein leerer Net Worth kann später einen Wert erhalten, wenn CashPilot einen fehlenden Preis ergänzt. Koinly behält die Zeile, die du zuerst importiert hast.
- Ein abgeschlossener Monat kann sich trotzdem noch ändern. Wenn du CashPilot Desktop koppelst, sendet es frühere Messwerte, und CashPilot kann einen fehlenden Preis später ergänzen. Nachdem du einen Client gekoppelt hast oder wenn die Summe eines Monats von Koinly abweicht, lade zuerst den neuen Export herunter und prüfe, ob er diesen Monat noch enthält (ältere Monate jenseits der Aufbewahrungsfrist bleiben außen vor). Lösche dann die CashPilot-Zeilen dieses Monats in Koinly endgültig, bevor du die neue Datei importierst. Normales Löschen streicht eine Zeile nur durch. Koinly überspringt dann dieselbe Zeile in der neuen Datei als Duplikat, und diese Einnahmen fehlen. [Koinly: Transaktionen löschen und endgültig löschen](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Enthält der Zeitraum keinen abgeschlossenen Monat, verweigert CashPilot den Export und nennt den Grund.

Die Datei nach Zuflussprinzip hat eine Zeile für jede bestätigte Auszahlung. Auszahlungen sind meist weit seltener als Messwerte, daher hält das Zuflussprinzip die Zahl der Transaktionen am niedrigsten. Verwende es, wenn deine Steuererklärung es zulässt.

Wenn du eine bereits importierte Auszahlung neu anlegst und ihre Zeile in Koinly endgültig gelöscht wurde, importiere die Auszahlung erneut aus dem neuen Export. Andernfalls vergleiche beide Zeilen vollständig, einschließlich der Spalten Description und Tag. Wenn sie übereinstimmen, behalte die ursprüngliche Zeile oder stelle sie wieder her. Wenn sie sich unterscheiden, prüfe, ob der neue Export den Ersatz enthält. Lösche dann die alte Zeile in Koinly endgültig, bevor du den Ersatz importierst. Bei einer reinen Bewertungsänderung kann einfaches Löschen den erneuten Import blockieren.

Jede Koinly-Datei verwendet nur eine Abrechnungsgrundlage. Die Datei nach Zuflussprinzip enthält Auszahlungen, die Datei nach Entstehungsprinzip enthält Erträge. Importiere die beiden Dateien nicht in dasselbe Koinly-Konto. Wenn mehrere Quellen dasselbe Anbieterkonto auslesen, prüfe in der Datei nach Entstehungsprinzip, ob Erträge doppelt erfasst sind.

Suche vor dem Import der Datei nach Zuflussprinzip anhand der Dienst-ID in der Spalte Description nach Auszahlungen an Wallets, die Koinly bereits synchronisiert. Ordne jeder Auszahlung genau eine eigene synchronisierte Einzahlung zu. Vergleiche Datum und Uhrzeit in UTC sowie Währung und Betrag. Wenn die Zuordnung unsicher ist, Koinly einen Transfer anzeigt oder der Einzahlungsbetrag abweicht, behalte die CSV-Zeile und kläre die Abweichung vor dem Import.

Wenn die CSV für eine zugeordnete Auszahlung einen Net Worth Amount enthält, vergleiche diesen Betrag und seine Währung mit dem Wert der synchronisierten Einzahlung. Wenn der Wert fehlt oder abweicht und du die CSV-Bewertung übernehmen willst, trage den exportierten Gesamtwert der Einzahlung in der exportierten Währung ein. [Wert in Koinly festlegen](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Bevor du eine zugeordnete Zeile aus der CSV entfernst, versehe die synchronisierte Einzahlung in Koinly mit einem Tag und prüfe, ob sie als Einnahme erscheint. Entferne dann nur die zugeordneten Zeilen aus der CSV. Wenn du diese Auszahlung zuvor in Koinly importiert hast, lösche dort die doppelte CashPilot-Zeile.

Koinly lehnt bei einer Fiat-Einzahlung, etwa einer USD-Auszahlung an PayPal, möglicherweise ein Tag ab. Dann zählt es diese Zeile nicht als Einnahmen. Prüfe den Einnahmenbericht von Koinly, und übernimm Fiat-Einnahmen aus der CashPilot-CSV, wenn Koinly sie weglässt.

Importiere die Datei als eigene CSV-Datei in eine Koinly-Wallet. Noch kein Koinly-Konto? Du kannst dich über den [Empfehlungslink](https://koinly.io/?via=FFF185D5) von CashPilot registrieren (es kostet dich nichts; Koinly zahlt dem Projekt bei kostenpflichtigen Tarifen eine Provision) oder direkt zu [koinly.io](https://koinly.io) gehen.

## In ein anderes Werkzeug importieren { #import-into-another-tool }

Wandle die CSV vor dem Import in das Format des Werkzeugs um. Wähle zuerst die Zeilen für deine Buchungsgrundlage. Lass Auszahlungszeilen für eine Wallet weg, die das Werkzeug bereits synchronisiert.

### rotki { #rotki }

Verwende Generic Events mit diesen Kopfzeilen.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Setze Type auf Income und Location auf external. rotki akzeptiert auch Deposit, Withdrawal, Loss, Spend und Staking, wenn diese Typen ein Ereignis beschreiben. Ordne coin dem Feld Currency zu, amount dem Feld Amount und service dem Feld Description. Verwende die Asset-Kennung von rotki, wo sie vom Coin-Code abweicht. Wandle date in einen UTC-Unix-Zeitstempel in Millisekunden um. Lass beide Gebührenfelder leer. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

Wähle in **Format** ein Koinly-Format. Siehe [Koinly-Datei](#koinly-file). Um die CashPilot-CSV stattdessen von Hand zuzuordnen, verwende die Pflichtspalten der Universal-Vorlage.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Formatiere Date als YYYY-MM-DD HH:mm:ss in UTC. Setze Received Amount aus amount und Received Currency aus coin. Lass beide Sent-Felder leer. Bei bekannten Werten ordnest du local_value und local_currency den optionalen Feldern Net Worth Amount und Net Worth Currency zu. Verwende die Spalte Tag für mining oder reward, wo es passt. Description und TxHash sind optional. [Koinly-Universal-Vorlage](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

Noch kein Koinly-Konto? Du kannst dich über den [Empfehlungslink](https://koinly.io/?via=FFF185D5) von CashPilot registrieren (es kostet dich nichts; Koinly zahlt dem Projekt bei kostenpflichtigen Tarifen eine Provision) oder direkt zu [koinly.io](https://koinly.io) gehen.

### CoinTracking { #cointracking }

Wandle Einnahmezeilen in das reguläre CSV-Format von CoinTracking um. Der Custom Importer verlangt Handelsfelder auf beiden Seiten, und eine Einnahmezeile hat nur eine Kaufseite. [Anforderungen des CoinTracking Custom Importer](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Setze Type je nach Fall auf Income oder Mining. Ordne amount dem Feld Buy Amount zu, coin dem Feld Buy Currency und service dem Feld Comment. Lass die Sell-Felder leer. Formatiere Date als DD.MM.YYYY HH:MM:SS. Der Export liefert den UTC-Tag, verwende also 00:00:00 als Uhrzeit. Verwende die Typbezeichnungen in der Sprache deines Kontos. [Reguläres CSV-Format von CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

Noch kein CoinTracking-Konto? Dieser Registrierungslink gibt dir 10 % Rabatt auf jeden kostenpflichtigen Tarif: https://cointracking.info?ref=G962413. Das ist ein Empfehlungslink. CoinTracking zahlt dem CashPilot-Projekt 20 % von dem, was du zahlst, und es kostet dich nicht mehr.
