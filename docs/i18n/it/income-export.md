---
source_hash: 8dce62a2140c
---
# Esportazione dei redditi per le tasse { #income-export-for-taxes }

Apri **Payouts** (Pagamenti), trova **Income for taxes** (Redditi per le tasse) e scegli un intervallo di date, una valuta e un formato. **This year** (Quest'anno) arriva fino a oggi, e **Last year** (Anno scorso) copre l'anno solare precedente. Lascia vuote le date per esportare lo storico disponibile fino a oggi. CashPilot usa date UTC e include entrambi gli estremi dell'intervallo.

**Format** (Formato) offre tre scelte:

- **CashPilot CSV (all rows)** (CSV di CashPilot, tutte le righe). Ogni riga guadagnata, maturata e di pagamento, con le colonne descritte sotto.
- **Koinly universal: payouts (cash basis)** (Koinly universale: pagamenti, criterio di cassa). Un file che Koinly importa così com'è. Ha una riga per ogni pagamento confermato. Vedi [File per Koinly](#koinly-file).
- **Koinly universal: earnings (accrual basis)** (Koinly universale: guadagni, criterio di competenza). Lo stesso formato Koinly, con i redditi guadagnati e maturati sommati per ogni mese UTC concluso.

Questa esportazione non è una consulenza fiscale. Registra ciò che CashPilot ha visto. Le norme fiscali del paese in cui presenti la dichiarazione decidono cosa devi dichiarare e quando.

CashPilot elimina le letture dei guadagni 400 giorni dopo averle registrate. Conserva l'ultima lettura più vecchia di ogni servizio, così può misurare l'aumento successivo. Il CSV usa lo storico che resta, quindi un anno passato può contenere solo una parte dei suoi redditi guadagnati o maturati.

## Il promemoria annuale { #the-yearly-reminder }

Dal 1° dicembre al 31 gennaio, CashPilot ricorda ai proprietari di scaricare l’esportazione. Il promemoria appare nella campanella della dashboard con i link all’esportazione e a questa pagina. I tuoi canali di notifica lo ricevono una volta a dicembre e una a gennaio, fuori dalle ore di silenzio configurate in **Impostazioni** > **Notifiche**. Per impostazione predefinita, le ore di silenzio vanno dalle 21:00 alle 09:00. Il promemoria appare solo se CashPilot ha una lettura superiore a zero o un pagamento confermato per quell’anno.

- **A dicembre** dice che l'anno sta per chiudersi. La maggior parte dei paesi
  tassa l'anno solare, Spagna compresa.
- **A gennaio** l'anno è completo. È anche l'ultimo mese in cui l'intero anno è
  ancora presente: le letture vengono eliminate dopo 400 giorni, quindi i primi
  giorni dell'anno iniziano a sparire all'inizio di febbraio. La dichiarazione
  arriva spesso più tardi, per esempio da aprile a giugno in Spagna, quindi
  scarica l'anno a gennaio e conserva il file.

**Dismiss** (Ignora) a dicembre lo nasconde fino al 1° gennaio, quando compare
ancora una volta per l'anno completo. **Dismiss** (Ignora) a gennaio lo nasconde
fino al dicembre successivo.

## Scegli un criterio contabile { #choose-an-accounting-basis }

- **Criterio di cassa.** Usa le righe dei pagamenti. Registrano i soldi che il servizio ha pagato. CashPilot include solo i pagamenti confermati.
- **Criterio di competenza.** Usa le righe guadagnate e maturate. Le righe guadagnate mostrano il credito che puoi prelevare secondo i termini del servizio. Le righe maturate mostrano il credito non pagato del pool, che il pool potrebbe non pagare mai.

Usa un solo criterio per lo stesso reddito. Aggiungere le righe dei pagamenti alle righe guadagnate e maturate può contare due volte gli stessi soldi. Verifica quale criterio vale per la tua dichiarazione.

## Colonne del CSV { #csv-columns }

| Colonna | Significato |
|---|---|
| date | Giorno UTC della lettura successiva o del pagamento. Un pagamento usa la data che hai inserito o il giorno in cui CashPilot l'ha rilevato. |
| period_start | Giorno UTC della lettura precedente per questo servizio e questa fonte. Vuoto per i pagamenti. Uno spazio tra due letture significa che l'importo copre l'intero intervallo. |
| kind | earned (guadagnato), accrued (maturato) o payout (pagamento). |
| service | ID del servizio in CashPilot. |
| coin | Codice della valuta o del token come registrato da CashPilot. |
| amount | Importo in quella valuta o in quel token. |
| usd_rate | Numero di dollari USA per unità di coin. |
| usd_value | Importo valutato in dollari USA. |
| local_currency | Valuta fiat che hai scelto per l'esportazione. |
| local_rate | Unità della valuta scelta per ogni dollaro USA. |
| local_value | Importo valutato nella valuta scelta. |
| method | Metodo di pagamento, se registrato. |

Una valutazione vuota significa che il tasso non era disponibile. L'importo nativo è comunque presente. CashPilot salta i punti interni, come i punti di Grass, nelle letture dei guadagni. La prima lettura di ogni fonte fornisce un saldo di apertura. Le righe successive registrano gli aumenti, quindi il CSV può iniziare dopo la lettura più vecchia dell'intervallo scelto.

Se più di una fonte legge lo stesso account, il CSV può contare quel reddito più di una volta.

Il tasso in USD viene dalla lettura successiva o dalla registrazione del pagamento. Quando CashPilot ricostruisce a posteriori il prezzo di una lettura, usa il prezzo di CoinGecko alle 00:00 UTC di quel giorno. Per convertire gli USD nella valuta scelta, CashPilot usa il tasso di riferimento BCE più recente pari o precedente al giorno della riga. Questo copre i fine settimana, i festivi e i giorni in cui la BCE non ha ancora pubblicato il suo tasso. [Tassi giornalieri di Frankfurter](https://frankfurter.dev/v1/)

Frankfurter elenca queste valute per l'esportazione. [Valute supportate](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR e ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD e ZAR.

Scegli USD se la tua valuta non è in quell'elenco o se Frankfurter non è disponibile.

## File per Koinly { #koinly-file }

I due formati Koinly usano il Universal template di Koinly. Koinly legge le colonne per nome. [Universal template di Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

L'esempio usa importi inventati.

| Colonna | Cosa scrive CashPilot |
|---|---|
| Date | Ora UTC nel formato YYYY-MM-DD HH:mm:ss. Un pagamento mantiene l'ora registrata. Un pagamento che hai inserito a mano riporta 12:00:00. Una riga mensile dei guadagni usa l'ultimo giorno del suo mese alle 00:00:00. |
| Sent Amount, Sent Currency | Vuote. Un reddito è un deposito, quindi è compilato solo il lato Received. |
| Received Amount, Received Currency | L'importo e la moneta come registrata da CashPilot. |
| Fee Amount, Fee Currency | Vuote. CashPilot non registra le commissioni. |
| Net Worth Amount, Net Worth Currency | Il valore nella valuta che hai scelto. Se manca quel tasso, il valore è in USD. Sono entrambe vuote quando la moneta non aveva un prezzo, e allora Koinly usa un suo prezzo. Una riga mensile ha un valore solo quando ogni lettura che contiene ha un valore nella stessa valuta. |
| Tag | mining per i servizi di mining, reward per i servizi DePIN e other income per i servizi di banda, archiviazione e calcolo. Koinly conta tutti e tre come reddito. |
| Description | CashPilot, l'ID del servizio e il metodo di pagamento oppure il mese coperto dalla riga, dal suo primo al suo ultimo giorno. |
| TxHash | Vuota. CashPilot non registra gli hash delle transazioni. |

Koinly fa pagare un report fiscale in base al numero di transazioni in un anno fiscale: fino a 100, 1.000, 3.000 o 10.000. [Piani fiscali di Koinly](https://support.koinly.io/en/articles/9856841-tax-plans) Le letture dei guadagni arrivano circa una volta al giorno per ogni servizio, quindi una riga per lettura porta 10 servizi a circa 3.650 righe all'anno. Per questo il file per competenza ha una riga per ogni mese, servizio, moneta e tipo: circa 120 righe all'anno per 10 servizi. Ogni lettura riceve il valore del proprio giorno prima che CashPilot la aggiunga al mese. Quando ogni lettura ha un valore, il valore totale del mese è quindi lo stesso del CSV di CashPilot. Il prezzo da pagare è la data: Koinly vede le monete arrivare l'ultimo giorno del mese. Usa il CSV di CashPilot se devi dichiarare ogni entrata nel suo giorno.

Il file per competenza contiene solo mesi UTC interi e conclusi, quindi una riga mensile di norma resta uguale dopo che l'hai importata:

- L'intervallo si allinea ai confini dei mesi. L'inizio arretra al 1° del suo mese e la fine avanza all'ultimo giorno del suo mese.
- Il mese in corso resta escluso finché non finisce, perché la lettura di oggi cambia ancora. Esporta di nuovo dopo la fine del mese per aggiungerlo.
- Un mese resta escluso anche se l'eliminazione dopo 400 giorni può rimuovere una delle sue letture. **Income for taxes** (Redditi per le tasse) mostra quali mesi contiene il file prima che tu lo scarichi.
- Un'esportazione successiva ripete data, moneta e importo di ogni riga, quindi Koinly la salta come duplicato. [Rilevamento dei duplicati di Koinly](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Un Net Worth vuoto può ricevere un valore più tardi, quando CashPilot completa un prezzo mancante. Koinly mantiene la riga che hai importato per prima.
- Un mese concluso può ancora cambiare. Quando abbini CashPilot Desktop, invia letture precedenti, e CashPilot può completare un prezzo mancante più tardi. Dopo aver abbinato un client, o quando il totale di un mese è diverso da quello di Koinly, scarica prima la nuova esportazione e verifica che contenga ancora quel mese (i mesi più vecchi oltre il periodo di conservazione restano esclusi). Poi elimina definitivamente le righe di CashPilot di quel mese in Koinly prima di importare il nuovo file. Un'eliminazione normale si limita a barrare una riga. Koinly poi salta la stessa riga del nuovo file come duplicato, e quel reddito manca. [Koinly: eliminare ed eliminare definitivamente le transazioni](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Se l'intervallo non contiene nessun mese concluso, CashPilot rifiuta l'esportazione e spiega il motivo.

Il file per cassa ha una riga per ogni pagamento confermato. I pagamenti di solito sono molto meno numerosi delle letture, quindi il criterio di cassa mantiene il numero di transazioni al minimo. Usalo se la tua dichiarazione lo consente.

Se ricrei un pagamento che avevi già importato e la relativa riga in Koinly è stata eliminata definitivamente, importa di nuovo il pagamento dal nuovo file. Altrimenti, confronta tutte le colonne delle due righe, incluse Description e Tag. Se le righe coincidono, conserva o ripristina quella originale. Se sono diverse, verifica che il nuovo file includa il pagamento sostitutivo. Poi elimina definitivamente la vecchia riga da Koinly prima di importare quella nuova. L’eliminazione normale può bloccare l’importazione se cambia solo la valutazione.

Ogni file Koinly usa un solo criterio contabile. Il file per cassa contiene i pagamenti e quello per competenza contiene i guadagni. Non importare entrambi i file nello stesso account Koinly. Se più fonti leggono lo stesso account del fornitore, controlla che il file per competenza non conteggi due volte gli stessi guadagni.

Prima di importare il file per cassa, usa l’ID del servizio nella colonna Description per trovare i pagamenti ricevuti nei portafogli che Koinly sincronizza già. Abbina ogni pagamento a un deposito sincronizzato distinto. Confronta la data e l’ora in UTC, la valuta e l’importo. Se l’abbinamento è incerto, se Koinly mostra un trasferimento o se l’importo depositato è diverso, tieni la riga nel CSV e riconcilia i movimenti prima dell’importazione.

Se il CSV riporta un Net Worth Amount per un pagamento abbinato, confronta l’importo e la valuta con il valore del deposito sincronizzato. Se il valore è diverso o mancante e vuoi usare quello del CSV, inserisci il valore complessivo del deposito nella valuta indicata nel CSV. [Impostare il valore in Koinly](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Prima di rimuovere dal CSV una riga abbinata, assegna un tag al deposito sincronizzato in Koinly e verifica che compaia come reddito. Poi rimuovi dal CSV solo le righe abbinate. Se hai già importato quel pagamento in Koinly, elimina da lì la riga duplicata di CashPilot.

Koinly può rifiutare un tag su un deposito in valuta fiat, come un pagamento in USD su PayPal. In quel caso non conta quella riga come reddito. Controlla il report dei redditi di Koinly e prendi i redditi in valuta fiat dal CSV di CashPilot se Koinly li esclude.

Importa il file in un wallet di Koinly come file CSV personalizzato. Non hai ancora un account Koinly? Puoi registrarti tramite il [link referral](https://koinly.io/?via=FFF185D5) di CashPilot (non ti costa nulla; Koinly paga al progetto una commissione sui piani a pagamento) oppure andare direttamente su [koinly.io](https://koinly.io).

## Importare in un altro strumento { #import-into-another-tool }

Converti il CSV nel formato dello strumento prima di importarlo. Prima scegli le righe del tuo criterio contabile. Salta le righe dei pagamenti per un wallet che lo strumento sincronizza già.

### rotki { #rotki }

Usa Generic Events con queste intestazioni.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Imposta Type su Income e Location su external. rotki accetta anche Deposit, Withdrawal, Loss, Spend e Staking quando quei tipi descrivono un evento. Associa coin a Currency, amount ad Amount e service a Description. Usa l'identificatore dell'asset di rotki dove è diverso dal codice di coin. Converti date in un timestamp Unix UTC in millisecondi. Lascia vuoti entrambi i campi della commissione. [Generic Events di rotki](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

Scegli un formato Koinly in **Format** (Formato). Vedi [File per Koinly](#koinly-file). Per associare invece a mano il CSV di CashPilot, usa le colonne obbligatorie del Universal template.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Formatta Date come YYYY-MM-DD HH:mm:ss in UTC. Imposta Received Amount da amount e Received Currency da coin. Lascia vuoti entrambi i campi Sent. Per i valori noti, associa local_value e local_currency ai campi facoltativi Net Worth Amount e Net Worth Currency. Usa la colonna Tag per mining o reward dove opportuno. Description e TxHash sono facoltativi. [Universal template di Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

Non hai ancora un account Koinly? Puoi registrarti tramite il [link referral](https://koinly.io/?via=FFF185D5) di CashPilot (non ti costa nulla; Koinly paga al progetto una commissione sui piani a pagamento) oppure andare direttamente su [koinly.io](https://koinly.io).

### CoinTracking { #cointracking }

Converti le righe dei redditi nel formato CSV normale di CoinTracking. Il Custom Importer richiede i campi della transazione su entrambi i lati, e una riga di reddito ha solo il lato di acquisto. [Requisiti del Custom Importer di CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Imposta Type su Income o Mining secondo il caso. Associa amount a Buy Amount, coin a Buy Currency e service a Comment. Lascia vuoti i campi Sell. Formatta Date come DD.MM.YYYY HH:MM:SS. L'esportazione fornisce il giorno UTC, quindi usa 00:00:00 come ora. Usa le etichette dei tipi nella lingua del tuo account. [Formato CSV normale di CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

Non hai ancora un account CoinTracking? Questo link di registrazione ti dà il 10% di sconto su ogni piano a pagamento: https://cointracking.info?ref=G962413. È un link referral. CoinTracking paga al progetto CashPilot il 20% di quello che paghi tu, e a te non costa di più.
