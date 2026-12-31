---
source_hash: 4eb0eb15c543
---
# Saldi di pagamento on-chain { #on-chain-payout-balances }

Apri **Payouts** (Pagamenti) per vedere il saldo di un indirizzo di pagamento pubblico. Bitcoin usa
[mempool.space](https://mempool.space/docs/api/rest) e Kaspa usa
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon e Solana usano
nodi RPC pubblici. CashPilotClub può leggere questi indirizzi senza una chiave.

| Cosa vedi | Cosa significa |
|---|---|
| Un importo | L'explorer ha riportato un saldo. Uno zero riportato compare come zero. Passa il puntatore sull'importo per vedere la fonte. |
| In sospeso | Su Bitcoin, l'explorer vede una variazione non confermata. Un più significa fondi in arrivo. Un meno significa fondi in uscita. L'importo confermato è mostrato a parte. |
| Impossibile verificare | L'explorer non ha risposto o ha inviato dati che CashPilotClub non ha saputo leggere. |
| Indirizzo non valido | L'indirizzo non ha superato un controllo di formato. CashPilotClub ha saltato la richiesta. |
| Catena privata | Leggere un saldo Monero richiede la tua chiave di visualizzazione privata. Controlla il saldo nel tuo wallet. CashPilotClub non ti chiede mai questa chiave. |
| Un trattino | Per questa riga non c'è un indirizzo o un lettore, oppure la ricerca è disattivata. Quando è un'impostazione a disattivare la ricerca, passa il puntatore sul trattino per vedere quale. |

L'endpoint pubblico di Kaspa riporta un solo saldo. Non fornisce un importo
in sospeso separato.

La colonna on-chain mostra il saldo dell'indirizzo in questo momento. Può includere
trasferimenti da altre fonti. Il saldo non pagato del pool mostra ciò che il pool
tiene ancora per te. Un pagamento di OCEAN tramite Lightning non compare nel
saldo on-chain. Il saldo inoltre non può dirti quali trasferimenti sono arrivati dal
tuo pool.

## Cosa è arrivato all'indirizzo { #what-arrived-at-the-address }

Sotto il saldo, ogni riga indica anche se all'indirizzo è mai arrivato qualcosa.
Un saldo basso non prova nulla: è proprio l'aspetto che ha un indirizzo da cui sposti il tuo denaro.
Per questo CashPilotClub legge invece i trasferimenti in entrata. Questo descrive l'indirizzo.
Solo in un caso la pagina va oltre e dice che un pagamento sembra in ritardo (vedi
sotto).

| Cosa vedi | Cosa significa |
|---|---|
| Trasferimenti arrivati | Almeno un trasferimento di valore ha raggiunto l'indirizzo. Non mostra chi lo ha inviato né quanto vale. |
| Ancora nulla ricevuto | L'explorer ha elencato l'intera cronologia dell'indirizzo e non è mai arrivato nulla. È normale prima che un servizio raggiunga la tua soglia di pagamento, o per un servizio che paga solo quando lo chiedi. |
| Entrate non verificate | L'explorer non ha risposto, la cronologia è più lunga di una pagina, un pagamento non è ancora confermato, oppure nessun explorer può rispondere per questa catena. Passa il puntatore per vedere il motivo. |

Bitcoin risponde senza una chiave. Ethereum e Polygon richiedono una tua
[chiave API di Etherscan](https://etherscan.io/apis) in `CASHPILOT_ETHERSCAN_API_KEY`,
perché i nodi RPC pubblici non possono elencare i trasferimenti. CashPilotClub non fornisce alcuna chiave condivisa.
Etherscan vede quindi quali indirizzi controlli, collegati al tuo account.

Su Ethereum e Polygon, CashPilotClub legge ogni elenco che Etherscan tiene per
l'indirizzo: trasferimenti di token (ERC-20, ERC-721 ed ERC-1155), transazioni semplici
e interne, ricompense dei blocchi e, su Ethereum, ricompense degli uncle e prelievi
dei validatori. Un trasferimento dall'indirizzo a sé stesso non conta. C'è un accredito
che nessun explorer elenca: un contratto di token può assegnare token a un indirizzo mentre il
contratto viene creato, senza un record di trasferimento. Nessun servizio paga in questo modo.

Kaspa mostra solo "Trasferimenti arrivati", quando l'indirizzo ha un saldo:
del suo explorer pubblico non ci si può fidare per elencare l'intera cronologia di un indirizzo.
Solana resta non verificata: un pagamento in token arriva in un account token separato che
la cronologia dell'indirizzo stesso non elenca.

Un `CASHPILOT_ONCHAIN_URL_<CHAIN>` vuoto disattiva anche questa verifica per quella
catena.

### Quando un pagamento sembra in ritardo { #when-a-payout-looks-overdue }

Una riga può anche indicare **il pagamento sembra in ritardo**. CashPilotClub lo mostra solo quando
sono vere tutte e quattro queste condizioni:

- Il servizio paga da solo quando il tuo saldo supera un minimo, e non puoi
  modificare quel minimo. Oggi solo OCEAN è un servizio di questo tipo. Un pool in cui scegli
  tu la soglia non mostra mai questo avviso: il suo saldo può restare sopra il
  minimo del catalogo mentre non è dovuto nulla.
- All'indirizzo di pagamento non è mai arrivato nulla, e l'explorer ne ha elencato
  l'intera cronologia.
- Le letture valide coprono almeno 7 giorni di calendario UTC, misurati dalla data
  della prima lettura alla data della lettura più recente. Il saldo più basso
  che CashPilotClub ha letto in ogni data era sopra quel minimo. Servono almeno
  8 letture giornaliere consecutive. Un giorno esattamente sul minimo non
  conta. La lettura più recente deve essere di oggi o di ieri.
- Il saldo è cresciuto in quei giorni. Un saldo che resta soltanto fermo
  non mostra nuovi guadagni, quindi CashPilotClub non può dire se un pagamento è dovuto.

CashPilotClub conta a ritroso dalla lettura più recente. Un giorno senza lettura, una lettura
per un altro indirizzo, una lettura in un'altra valuta o un calo del saldo
interrompono il conteggio, e nulla prima di quel punto conta. Il saldo cresce soltanto
finché il denaro non esce, quindi dopo un calo la settimana ricomincia. Contano solo le letture di questo server:
i saldi importati dai worker no. Non contano nemmeno le letture precedenti al momento in cui CashPilotClub ha iniziato a registrare
l'indirizzo e il saldo più basso del giorno, quindi l'avviso
può comparire solo dopo una settimana di nuove letture. Lo stesso vale se esegui una
versione precedente di CashPilotClub sugli stessi dati e poi aggiorni di nuovo: la versione precedente
non conserva questi record, quindi CashPilotClub li dimentica e ricomincia la settimana.

Subito prima di mostrare l'avviso, CashPilotClub interroga di nuovo l'explorer e salta
la sua cache. Un pagamento arrivato pochi minuti fa rimuove subito l'avviso,
e la riga mostra quella risposta più recente. Se arriva una nuova lettura mentre l'explorer
risponde, CashPilotClub ritira l'avviso fino alla verifica successiva. Se la pagina non riesce ad
aggiornare le entrate, toglie qualsiasi avviso finché una verifica non riesce.

L'avviso non vale se hai un accordo di pagamento personalizzato con il
servizio, o se ti paga tramite Lightning: l'explorer non vede né l'uno né l'altro. Altrimenti
significa che un pagamento sembra dovuto e non è arrivato. Controlla la dashboard del servizio.

## Scegli dove va la ricerca { #choose-where-the-lookup-goes }

Ogni ricerca condivide con l'explorer il tuo indirizzo di pagamento pubblico e l'IP del server della UI.
L'explorer può collegare tra loro gli indirizzi che controlli dallo stesso IP.

Se gestisci un tuo nodo, imposta l'URL di base nell'ambiente del container della UI.
Lascia la variabile non impostata per usare il valore predefinito. Impostala a un valore vuoto per disattivare
la ricerca per quella catena.

Per esempio, un override di Compose per il servizio della UI potrebbe contenere:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Per configurare Bitcoin o Kaspa usa l'URL di base dell'API Esplora o Kaspa.
L'endpoint di Bitcoin fornisce anche la difficoltà della rete e le ricompense dei blocchi per i
[guadagni attesi](fleet.md#running-costs) di un pool Bitcoin. Quella lettura richiede un
backend mempool (la sua API `/v1/mining`); un semplice server Esplora risponde solo alla
ricerca del saldo, e allora la riga del pool non mostra nessun importo atteso.
Per Ethereum, Polygon e Solana, imposta le variabili corrispondenti
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` o
`CASHPILOT_ONCHAIN_URL_SOLANA` all'URL RPC di un nodo. Usa un URL HTTP o HTTPS
senza credenziali, query string o frammento. Applica la modifica
ricreando il container della UI con il nuovo ambiente.
