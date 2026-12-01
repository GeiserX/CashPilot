---
source_hash: 8dce62a2140c
---
# Export van inkomsten voor de belasting { #income-export-for-taxes }

Open **Payouts** (Uitbetalingen), zoek **Income for taxes** (Inkomsten voor de belasting) en kies een periode, een valuta en een formaat. **This year** (Dit jaar) loopt tot en met vandaag, en **Last year** (Vorig jaar) beslaat het vorige kalenderjaar. Laat de data leeg om de beschikbare geschiedenis tot en met vandaag te exporteren. CashPilot gebruikt UTC-data en neemt beide uiteinden van de periode mee.

**Format** (Formaat) heeft drie keuzes:

- **CashPilot CSV (all rows).** (CashPilot-CSV, alle rijen) Elke rij met verdiende en opgebouwde inkomsten en met uitbetalingen, met de kolommen hieronder.
- **Koinly universal: payouts (cash basis).** (Koinly universal: uitbetalingen, kasstelsel) Een bestand dat Koinly importeert zoals het is. Het heeft één rij per bevestigde uitbetaling. Zie [Koinly-bestand](#koinly-file).
- **Koinly universal: earnings (accrual basis).** (Koinly universal: inkomsten, baten-en-lastenstelsel) Hetzelfde Koinly-formaat, met verdiende en opgebouwde inkomsten opgeteld per afgelopen UTC-maand.

Deze export is geen belastingadvies. Hij legt vast wat CashPilot zag. De belastingregels van het land waar je aangifte doet, bepalen wat je moet aangeven en wanneer.

CashPilot verwijdert metingen van inkomsten 400 dagen nadat ze zijn vastgelegd. Het bewaart van elke dienst de laatste oudere meting, zodat het de volgende stijging kan meten. De CSV gebruikt de geschiedenis die overblijft, dus een voorbij jaar kan maar een deel van zijn verdiende of opgebouwde inkomsten bevatten.

## De jaarlijkse herinnering { #the-yearly-reminder }

Van 1 december tot en met 31 januari herinnert CashPilot eigenaars eraan de export te downloaden. De herinnering verschijnt in de bel op het dashboard, met een link naar de export en naar deze pagina. Je meldingskanalen ontvangen de herinnering eenmaal in december en eenmaal in januari, buiten de stille uren die je instelt bij **Instellingen** > **Meldingen**. De stille uren lopen standaard van 21:00 tot 09:00. De herinnering verschijnt alleen als CashPilot voor dat jaar een meting boven nul of een bevestigde uitbetaling heeft.

- **In december** staat erin dat het jaar bijna wordt afgesloten. De meeste landen belasten het
  kalenderjaar, waaronder Spanje.
- **In januari** is het jaar compleet. Het is ook de laatste maand waarin het hele
  jaar er nog is: metingen worden na 400 dagen verwijderd, dus de eerste dagen van
  het jaar beginnen begin februari te verdwijnen. De aangifte komt vaak later,
  bijvoorbeeld van april tot juni in Spanje, dus download het jaar in januari en bewaar het
  bestand.

**Dismiss** (Negeren) in december verbergt hem tot 1 januari, waarna hij nog één keer verschijnt voor
het complete jaar. **Dismiss** (Negeren) in januari verbergt hem tot volgend jaar december.

## Kies een boekhoudgrondslag { #choose-an-accounting-basis }

- **Kasstelsel.** Gebruik de rijen met uitbetalingen. Die leggen geld vast dat de dienst heeft uitbetaald. CashPilot neemt alleen bevestigde uitbetalingen mee.
- **Baten-en-lastenstelsel.** Gebruik de rijen met verdiende en opgebouwde inkomsten. Verdiende rijen tonen tegoed dat je volgens de voorwaarden van de dienst kunt opnemen. Opgebouwde rijen tonen onbetaald pooltegoed dat de pool misschien nooit uitbetaalt.

Gebruik voor dezelfde inkomsten één grondslag. Tel je de rijen met uitbetalingen op bij de verdiende en opgebouwde rijen, dan kun je hetzelfde geld twee keer tellen. Controleer welke grondslag voor jouw aangifte geldt.

## CSV-kolommen { #csv-columns }

| Kolom | Betekenis |
|---|---|
| date | UTC-dag van de latere meting of van de uitbetaling. Een uitbetaling gebruikt de datum die je invoerde of de dag waarop CashPilot hem ontdekte. |
| period_start | UTC-dag van de vorige meting voor deze dienst en bron. Leeg bij uitbetalingen. Een gat tussen metingen betekent dat het bedrag de hele tussenperiode dekt. |
| kind | earned, accrued of payout. |
| service | Dienst-ID in CashPilot. |
| coin | Valuta- of tokencode zoals CashPilot die vastlegde. |
| amount | Bedrag in die valuta of dat token. |
| usd_rate | Aantal Amerikaanse dollars per eenheid van coin. |
| usd_value | Bedrag gewaardeerd in Amerikaanse dollars. |
| local_currency | Fiatvaluta die je voor de export koos. |
| local_rate | Eenheden van je gekozen valuta per Amerikaanse dollar. |
| local_value | Bedrag gewaardeerd in je gekozen valuta. |
| method | Uitbetalingsmethode, als die is vastgelegd. |

Een lege waardering betekent dat de koers niet beschikbaar was. Het bedrag in de eigen valuta staat er nog. CashPilot slaat interne punten over, zoals Grass-punten in metingen van inkomsten. De eerste meting per bron geeft een beginsaldo. Latere rijen leggen stijgingen vast, dus de CSV kan beginnen na de oudste meting in de gekozen periode.

Leest meer dan één bron hetzelfde account, dan kan de CSV die inkomsten meer dan één keer tellen.

De USD-koers komt van de latere meting of van het uitbetalingsrecord. Vult CashPilot de prijs van een meting achteraf in, dan gebruikt het de prijs van CoinGecko om 00:00 UTC op die dag. CashPilot gebruikt de recentste referentiekoers van de ECB op of vóór de dag van de rij om USD om te rekenen naar je gekozen valuta. Dat dekt weekenden, feestdagen en dagen waarop de ECB haar koers nog niet heeft gepubliceerd. [Dagkoersen van Frankfurter](https://frankfurter.dev/v1/)

Frankfurter vermeldt deze valuta voor de export. [Ondersteunde valuta](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR en ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD en ZAR.

Kies USD als je valuta niet in die lijst staat of Frankfurter niet beschikbaar is.

## Koinly-bestand { #koinly-file }

De twee Koinly-formaten gebruiken het Universal-template van Koinly. Koinly leest de kolommen op naam. [Universal-template van Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

Het voorbeeld gebruikt verzonnen bedragen.

| Kolom | Wat CashPilot schrijft |
|---|---|
| Date | UTC-tijd als YYYY-MM-DD HH:mm:ss. Een uitbetaling behoudt haar vastgelegde tijd. Een uitbetaling die je met de hand invoerde, krijgt 12:00:00. Een maandelijkse rij met inkomsten gebruikt de laatste dag van haar maand om 00:00:00. |
| Sent Amount, Sent Currency | Leeg. Inkomsten zijn een storting, dus alleen de Received-kant wordt ingevuld. |
| Received Amount, Received Currency | Het bedrag, en de coin zoals CashPilot die vastlegde. |
| Fee Amount, Fee Currency | Leeg. CashPilot legt geen kosten vast. |
| Net Worth Amount, Net Worth Currency | De waarde in de valuta die je koos. Ontbreekt die koers, dan is de waarde in USD. Beide zijn leeg als de coin geen prijs had, en Koinly gebruikt dan zijn eigen prijs. Een maandelijkse rij heeft alleen een waarde als elke meting erin een waarde heeft in dezelfde valuta. |
| Tag | mining voor mining-diensten, reward voor DePIN-diensten, en other income voor diensten voor bandbreedte, opslag en rekenkracht. Koinly telt alle drie als inkomsten. |
| Description | CashPilot, de dienst-ID, en de uitbetalingsmethode of de maand die de rij dekt, van de eerste tot de laatste dag. |
| TxHash | Leeg. CashPilot legt geen transactiehashes vast. |

Koinly prijst een belastingrapport op basis van het aantal transacties in een belastingjaar: tot 100, 1.000, 3.000 of 10.000. [Belastingabonnementen van Koinly](https://support.koinly.io/en/articles/9856841-tax-plans) Metingen van inkomsten komen ongeveer één keer per dag per dienst binnen, dus met één rij per meting komen 10 diensten op ongeveer 3.650 rijen per jaar. Daarom heeft het baten-en-lastenbestand één rij per maand, dienst, coin en soort: ongeveer 120 rijen per jaar voor 10 diensten. Elke meting krijgt de waarde van haar eigen dag voordat CashPilot haar bij de maand optelt. Als elke meting een waarde heeft, is de totale waarde van de maand daardoor dezelfde als in de CashPilot-CSV. De prijs daarvoor is de datum: Koinly ziet de coins binnenkomen op de laatste dag van de maand. Gebruik de CashPilot-CSV als je elke ontvangst op haar eigen dag moet aangeven.

Het baten-en-lastenbestand bevat alleen hele, afgelopen UTC-maanden, zodat een maandrij normaal gesproken gelijk blijft nadat je hem hebt geïmporteerd:

- De periode wordt afgerond op maandgrenzen. Het begin schuift terug naar de 1e van zijn maand, en het einde schuift door naar de laatste dag van zijn maand.
- De huidige maand blijft weg tot hij afloopt, omdat de meting van vandaag nog verandert. Exporteer opnieuw nadat de maand is afgelopen om hem toe te voegen.
- Een maand blijft ook weg als de verwijdering na 400 dagen een van haar metingen kan weghalen. **Income for taxes** (Inkomsten voor de belasting) toont welke maanden het bestand bevat voordat je het downloadt.
- Een latere export herhaalt de datum, coin en het bedrag van elke rij, dus Koinly slaat die rij over als duplicaat. [Duplicaatdetectie van Koinly](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Een lege Net Worth kan later een waarde krijgen, als CashPilot een ontbrekende prijs invult. Koinly behoudt de rij die je als eerste importeerde.
- Een afgelopen maand kan toch nog veranderen. Als je CashPilot Desktop koppelt, stuurt die eerdere metingen, en CashPilot kan later een ontbrekende prijs invullen. Na het koppelen van een client, of als het totaal van een maand afwijkt van Koinly, download je eerst de nieuwe export en controleer je dat die maand er nog in zit (oudere maanden buiten de bewaartermijn blijven weg). Verwijder daarna de CashPilot-rijen van die maand definitief in Koinly voordat je het nieuwe bestand importeert. Een gewone verwijdering streept een rij alleen door. Koinly slaat dan dezelfde rij in het nieuwe bestand over als duplicaat, en die inkomsten ontbreken. [Koinly: transacties verwijderen en definitief verwijderen](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Bevat de periode geen afgelopen maand, dan weigert CashPilot de export en zegt het waarom.

Het kasbestand heeft één rij per bevestigde uitbetaling. Er zijn meestal veel minder uitbetalingen dan metingen, dus het kasstelsel houdt het aantal transacties het laagst. Gebruik het als je aangifte dat toestaat.

Als je een eerder geïmporteerde uitbetaling opnieuw aanmaakt en de rij in Koinly definitief is verwijderd, importeer de uitbetaling dan opnieuw uit de nieuwe export. Vergelijk anders de volledige rijen, inclusief de kolommen Description en Tag. Als ze gelijk zijn, bewaar of herstel je de oorspronkelijke rij. Als ze verschillen, controleer dan of de vervangende uitbetaling in de nieuwe export staat. Verwijder daarna de oude rij definitief uit Koinly voordat je de vervanging importeert. Gewoon verwijderen kan de import blokkeren als alleen de waardering verandert.

Elk Koinly-bestand gebruikt één boekhoudmethode. Het bestand op kasbasis bevat uitbetalingen en het bestand op transactiebasis bevat inkomsten. Importeer de twee bestanden niet in hetzelfde Koinly-account. Als meerdere bronnen hetzelfde account bij een aanbieder uitlezen, controleer dan of het bestand op transactiebasis inkomsten dubbel telt.

Gebruik vóór het importeren van het bestand op kasbasis de dienst-ID in de kolom Description om uitbetalingen aan wallets te vinden die Koinly al synchroniseert. Koppel elke uitbetaling aan een afzonderlijke gesynchroniseerde storting. Vergelijk de datum en tijd in UTC, de munt en het bedrag. Als de overeenkomst onzeker is, Koinly een overboeking toont of het gestorte bedrag afwijkt, bewaar dan de CSV-rij en stem de transacties af voordat je importeert.

Als de CSV voor een overeenkomende uitbetaling een Net Worth Amount bevat, vergelijk dat bedrag en die valuta dan met de waarde van de gesynchroniseerde storting. Als de waarde afwijkt of ontbreekt en je de waardering uit de CSV wilt gebruiken, voer dan de totale waarde van de storting in de valuta uit de CSV in. [Waarde instellen in Koinly](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Voordat je een overeenkomende rij uit de CSV verwijdert, geef je de gesynchroniseerde storting een tag in Koinly en controleer je of die als inkomen verschijnt. Verwijder daarna alleen de overeenkomende rijen uit de CSV. Als je die uitbetaling al in Koinly had geïmporteerd, verwijder daar dan de dubbele CashPilot-rij.

Koinly kan een tag op een fiatstorting weigeren, zoals een uitbetaling in USD naar PayPal. Koinly telt die rij dan niet als inkomsten. Controleer het inkomstenrapport van Koinly, en haal fiatinkomsten uit de CashPilot-CSV als Koinly ze weglaat.

Importeer het bestand in een Koinly-wallet als eigen CSV-bestand (custom CSV). Nog geen Koinly-account? Je kunt je aanmelden via de [doorverwijzingslink](https://koinly.io/?via=FFF185D5) van CashPilot (het kost je niets; Koinly betaalt het project een commissie op betaalde abonnementen) of rechtstreeks naar [koinly.io](https://koinly.io) gaan.

## Importeren in een andere tool { #import-into-another-tool }

Zet de CSV vóór het importeren om naar het formaat van de tool. Kies eerst de rijen voor je boekhoudgrondslag. Sla rijen met uitbetalingen over voor een wallet die de tool al synchroniseert.

### rotki { #rotki }

Gebruik Generic Events met deze kopteksten.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Zet Type op Income en Location op external. rotki accepteert ook Deposit, Withdrawal, Loss, Spend en Staking als die typen een gebeurtenis beschrijven. Koppel coin aan Currency, amount aan Amount en service aan Description. Gebruik de asset-identifier van rotki waar die afwijkt van de coincode. Zet date om naar een UTC-Unix-tijdstempel in milliseconden. Laat beide fee-velden leeg. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

Kies een Koinly-formaat bij **Format** (Formaat). Zie [Koinly-bestand](#koinly-file). Wil je de CashPilot-CSV in plaats daarvan met de hand koppelen, gebruik dan de verplichte kolommen van het Universal-template.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Noteer Date als YYYY-MM-DD HH:mm:ss in UTC. Vul Received Amount met amount en Received Currency met coin. Laat beide Sent-velden leeg. Koppel bij bekende waarden local_value en local_currency aan de optionele Net Worth Amount en Net Worth Currency. Gebruik de kolom Tag voor mining of reward waar dat past. Description en TxHash zijn optioneel. [Universal-template van Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

Nog geen Koinly-account? Je kunt je aanmelden via de [doorverwijzingslink](https://koinly.io/?via=FFF185D5) van CashPilot (het kost je niets; Koinly betaalt het project een commissie op betaalde abonnementen) of rechtstreeks naar [koinly.io](https://koinly.io) gaan.

### CoinTracking { #cointracking }

Zet rijen met inkomsten om naar het gewone CSV-formaat van CoinTracking. De Custom Importer vereist handelsvelden aan beide kanten, en een rij met inkomsten heeft alleen een koopkant. [Vereisten van de Custom Importer van CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Zet Type op Income of Mining, wat van toepassing is. Koppel amount aan Buy Amount, coin aan Buy Currency en service aan Comment. Laat de Sell-velden leeg. Noteer Date als DD.MM.YYYY HH:MM:SS. De export geeft de UTC-dag, dus gebruik 00:00:00 voor de tijd. Gebruik de typelabels voor de taal van je account. [Gewoon CSV-formaat van CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

Nog geen CoinTracking-account? Deze aanmeldlink geeft je 10% korting op elk betaald abonnement: https://cointracking.info?ref=G962413. Het is een doorverwijzingslink. CoinTracking betaalt het CashPilot-project 20% van wat jij betaalt, en het kost jou niet meer.
