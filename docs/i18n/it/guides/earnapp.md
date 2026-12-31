---
source_hash: ef8f60532293
---
# EarnApp { #earnapp }

> **Categoria:** Condivisione di banda | **Stato:** Attivo
>
> **Sito web:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

!!! danger "EarnApp vieta il modo in cui CashPilotClub lo esegue: leggi prima questo"

    Il centro assistenza di EarnApp afferma: **«L’installazione di EarnApp su macchine virtuali
    (VM), container Docker o servizi di hosting è severamente vietata.»** Indica
    come ambienti vietati i **server personali o domestici** e **«qualsiasi dispositivo usato per scopi commerciali o
    di monetizzazione»**, e afferma che la sanzione è la **chiusura dell’account senza preavviso** e l’annullamento di eventuali
    **pagamenti in sospeso**.

    CashPilotClub distribuisce ogni servizio come container Docker, di solito su un server
    domestico. **Distribuire EarnApp tramite CashPilotClub significa accettare consapevolmente
    questo rischio.** Questa guida viene mantenuta affinché la decisione sia informata, non per
    nascondere il rischio dietro un link di registrazione.

    EarnApp supporta normali desktop, portatili, telefoni e Raspberry Pi tramite
    il proprio programma di installazione. Se vuoi guadagnare con questo servizio, quella è la via che
    non mette a rischio account e saldo, e CashPilotClub non può gestirla.

## Descrizione { #description }

EarnApp di Bright Data ti permette di vendere la banda inutilizzata per ottenere un reddito passivo. Bright Data è la più grande rete proxy del mondo e supporta la raccolta di dati per aziende Fortune 500.

## Stime dei guadagni { #earning-estimates }

| Metrica | Valore |
|--------|-------|
| Pagamento minimo | 10 $ |
| Frequenza dei pagamenti | Su richiesta (riscossione automatica disponibile: PayPal minimo 10 $, Wise minimo 10 $, Amazon minimo 50 $) |
| Metodi di pagamento | PayPal, buono regalo Amazon, Wise |

> Dipende molto dalla località. Gli IP negli Stati Uniti e nell’Unione europea guadagnano di più. I guadagni aumentano con la banda consumata.

## Prelievi { #cashing-out }

Attiva una sola volta la riscossione automatica ed EarnApp paga da solo ogni volta che il saldo raggiunge il minimo del metodo: PayPal 10 $, Wise 10 $, Amazon 50 $. I pagamenti PayPal arrivano da Bright Data Ltd. A ottobre 2026 un pagamento PayPal è arrivato con un importo inferiore di circa il 2% rispetto al saldo riscosso.

## Requisiti { #requirements }

| Requisito | Valore |
|-------------|-------|
| IP residenziale | Sì |
| Dispositivi per account | 15 |
| Banda minima | Nessuna |
| GPU richiesta | No |
| Archiviazione minima | Nessuna |
| Piattaforme supportate | Docker, Windows, macOS, Linux, Android |

## Istruzioni di configurazione { #setup-instructions }

### 1. Crea un account { #1-create-an-account }

Registrati su [EarnApp](https://earnapp.com/i/TSMD9wSm).

<small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

### 2. Crea un UUID del nodo { #2-make-a-node-uuid }

Ogni dispositivo ha bisogno del proprio UUID: `sdk-node-` seguito da 32 caratteri esadecimali minuscoli. Creane uno con:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Usa un nuovo UUID su ogni macchina. Due container con lo stesso UUID contano come un solo dispositivo.

### 3. Distribuisci con CashPilotClub { #3-deploy-with-cashpilotclub }

Nell’interfaccia web di CashPilotClub, apri **Catalog** (Catalogo) e fai clic su **Add** (Aggiungi) nella riga **EarnApp**, oppure fai clic su **+ Add service** (+ Aggiungi servizio) nella barra in alto e selezionalo lì. Incolla l’UUID in **Node UUID** e fai clic su **Deploy EarnApp** (Distribuisci EarnApp).

### 4. Collega il dispositivo al tuo account { #4-link-the-device-to-your-account }

Questo passaggio è facile da dimenticare e, se lo salti, ti costa denaro. Un nodo che non viene mai collegato
continua a funzionare e a trasportare traffico, ma EarnApp accredita ciò che guadagna al dispositivo, non a
te. Il tuo saldo non si muove, quindi sembra che il nodo non guadagni nulla.

Dopo il deploy, CashPilotClub mostra il link del dispositivo nel risultato del deploy.
Lo trovi anche nel log del container (`docker logs cashpilot-earnapp`).
Una copia dietro proxy ha il proprio UUID e gira come `cashpilot-earnapp-p<proxy id>`, quindi
il suo link è nel log di quel container (`docker logs cashpilot-earnapp-p<proxy id>`).
Docker conserva ogni log dall’avvio del container, quindi il link resta lì
anche quando il risultato del deploy non è più visibile.
Apri il link una volta per ogni dispositivo mentre sei connesso a EarnApp. La pagina dovrebbe
mostrare «Device successfully linked» (Dispositivo collegato correttamente).

Per controllare, apri **Passive income** (Reddito passivo) nella dashboard di EarnApp. Ogni dispositivo che esegui dovrebbe essere
nell’elenco. Se ne manca uno, non è ancora collegato. Collegarlo in ritardo non è un problema: ciò che ha guadagnato
mentre non era collegato passa al tuo saldo quando lo colleghi. Uno dei nostri nodi ha funzionato senza collegamento per
95 giorni e il collegamento ha aggiunto in una sola volta i guadagni dell’intero periodo.

Ripeti il collegamento ogni volta che ridistribuisci con un nuovo UUID. Una ridistribuzione che conserva l’UUID non richiede nulla.

## Configurazione Docker { #docker-configuration }

- **Immagine:** `drumsergio/cashpilot-earnapp:1.665.73-r5`, immagine propria di CashPilotClub
- **Piattaforme:** linux/amd64, linux/arm64, linux/arm/v7

L’immagine non contiene codice di Bright Data. Al primo avvio scarica la build fissata di EarnApp
dal CDN di Bright Data, ne controlla lo sha256 e la conserva nella cache del volume `earnapp-data`, quindi
al primo avvio quel CDN deve essere raggiungibile. `EARNAPP_UUID` deve essere `sdk-node-` seguito da 32
caratteri esadecimali minuscoli, come stampato da `earnapp showid`. Se `earnapp run` termina, l’immagine
lo riavvia all’interno dello stesso container e lo segnala nel log: il container stesso
continua a funzionare. EarnApp non restituisce mai memoria e il suo consumo cresce con il traffico, quindi l’immagine
riavvia anche `earnapp run` quando usa tre quarti del limite di memoria del container: 192 MB
con il limite di 256 MB impostato da CashPilotClub. Un dispositivo trasferito da `fazalfarhan01/earnapp:lite` conserva
UUID e volume.

C’è un’eccezione alla versione fissata: il CDN di Bright Data conserva solo la build distribuita oggi dal suo programma di installazione.
Se la build fissata non è più disponibile e il volume non contiene una copia nella cache, l’immagine esegue invece la build
indicata dal programma di installazione, verificandola solo con il file `.sha256` non firmato del CDN stesso, e registra
questa circostanza a ogni avvio. Una copia nella cache della build fissata viene verificata con il valore fissato a ogni avvio. Consulta la sezione Upgrades di
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

Se ti serve un’altra immagine, inseriscila nella casella **Advanced** (Avanzate) del modulo di distribuzione. Per `venatum/earnapp`
funziona solo il tag `lite`: `venatum/earnapp` (`latest`) e `venatum/earnapp:debian` avviano
systemd e richiedono un container privilegiato, quindi CashPilotClub li rifiuta, come rifiuta qualsiasi immagine
che avvii un sistema init.

### Variabili d’ambiente { #environment-variables }

| Variabile | Etichetta | Obbligatoria | Segreto | Descrizione |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Sì | No | L’ID del tuo nodo EarnApp: sdk-node- seguito da 32 caratteri esadecimali minuscoli, come stampato da 'earnapp showid' |
