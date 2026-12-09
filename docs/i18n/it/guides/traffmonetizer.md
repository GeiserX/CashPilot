---
source_hash: d1a9cc40119b
---
# Traffmonetizer { #traffmonetizer }

> **Categoria:** Condivisione di banda | **Stato:** Attivo
>
> **Sito web:** [traffmonetizer.io](https://traffmonetizer.io/?aff=2111758)
>
> <small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

## Descrizione { #description }

Traffmonetizer ti permette di monetizzare il tuo traffico internet condividendo la banda con aziende verificate. I suoi [termini](https://traffmonetizer.io/terms-of-service) consentono solo IP residenziali e vietano server, VPN e proxy, quindi non va eseguito su un VPS. Usa una semplice autenticazione basata su token, passata tramite argomenti della riga di comando. Supporta le architetture ARM per Raspberry Pi e dispositivi simili.

## Stime dei guadagni { #earning-estimates }

| Metrica | Valore |
|--------|-------|
| Intervallo mensile | 0 - 4 $ (stima) |
| Per | dispositivo |
| Pagamento minimo | 10 $ |
| Frequenza dei pagamenti | Su richiesta |
| Metodi di pagamento | Criptovalute, banca |

> Le località negli Stati Uniti e nell’Unione europea guadagnano di più. Ogni connessione domestica su cui lo esegui aggiunge il proprio IP residenziale. I termini vietano VPN e proxy, quindi un proxy non è un modo per aggiungere IP.

> **Un solo IP pubblico condivide il traffico.** Quando più dispositivi usano lo stesso IP residenziale, Traffmonetizer divide il traffico tra loro. Aggiungere dispositivi su quella connessione non aumenta i guadagni totali.

## Prelievi { #cashing-out }

Minimo 10 $. PayPal non è più disponibile. Salva prima un metodo di pagamento nel profilo: USDT su Solana o TON (commissioni più basse), Arbitrum (commissioni basse) o Tron TRC20 (commissioni di rete elevate), oppure un bonifico bancario a partire da 1.000 $. Il primo indirizzo che salvi si applica subito; per modificarlo in seguito serve una conferma via email. Prima del primo prelievo, la dashboard può chiedere un contatto di messaggistica (WhatsApp, Telegram o Skype). Una richiesta paga solo i dollari interi e i centesimi restano nel saldo.

## Passaggio del dominio a traffmonetizer.io (novembre 2026) { #domain-move-to-traffmonetizerio-november-2026 }

Il 2 novembre 2026 traffmonetizer.com ha smesso di risolversi: il registrar ha sospeso il dominio. Traffmonetizer ha spostato il sito web, la dashboard e l’API su traffmonetizer.io, lo ha annunciato via email il 3 novembre e lo stesso giorno ha pubblicato una nuova immagine `traffmonetizer/cli_v2`. I container con l’immagine precedente continuano a registrare `Status: [any ip] - disconnected` e non guadagnano nulla.

Se eseguivi Traffmonetizer prima dello spostamento:

1. **Rimuovi il container dai VPS e dai server.** Non eseguire Traffmonetizer su un VPS o un server. Se è già in esecuzione lì, rimuovi il container in CashPilotClub.
2. **Ridistribuisci solo su worker con IP residenziale.** Su ogni worker con un IP residenziale, apri la riga di Traffmonetizer in CashPilotClub e distribuisci di nuovo senza cambiare nulla. La distribuzione scarica la nuova immagine e conserva il token e il nome del dispositivo. A quel punto `docker logs cashpilot-traffmonetizer` dovrebbe mostrare `connected`. Il token attuale continua a funzionare per il container.
3. **Sostituisci il token del collettore dei guadagni se viene rifiutato.** Il token che avevamo copiato da app.traffmonetizer.com ha ricevuto `401 Unauthorized` dalla nuova API, mentre uno nuovo dalla nuova dashboard ha funzionato subito. Se CashPilotClub segnala che il tuo token di Traffmonetizer è stato rifiutato, accedi a [app.traffmonetizer.io](https://app.traffmonetizer.io), copia `authToken` come nel passaggio 2 della configurazione e incollalo in **Settings → Earnings collection** (Impostazioni → Raccolta dei guadagni).

Account, saldo e dispositivi sono passati senza modifiche. I vecchi link referral smettono di funzionare con il vecchio dominio; `https://traffmonetizer.io/?aff=<your code>` funziona allo stesso modo.

## Requisiti { #requirements }

| Requisito | Valore |
|-------------|-------|
| IP residenziale | Sì (i termini vietano server, VPN e proxy) |
| Dispositivi per IP | Illimitati |
| Banda minima | Nessuna |
| GPU richiesta | No |
| Archiviazione minima | Nessuna |
| Piattaforme supportate | Docker, Windows, macOS, Android |

## Istruzioni di configurazione { #setup-instructions }

### 1. Crea un account { #1-create-an-account }

Registrati su [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

### 2. Recupera le credenziali { #2-get-your-credentials }

Accedi a [app.traffmonetizer.io](https://app.traffmonetizer.io), premi F12, apri **Application → Local Storage → https://app.traffmonetizer.io** e copia il valore di `authToken`. Il collettore dei guadagni di CashPilotClub usa lo stesso token, in **Settings → Earnings collection** (Impostazioni → Raccolta dei guadagni).

### 3. Distribuisci con CashPilotClub { #3-deploy-with-cashpilot }

Scegli un worker con un IP residenziale. Nell’interfaccia web di CashPilotClub, apri **Catalog** (Catalogo) e fai clic su **Add** (Aggiungi) nella riga **Traffmonetizer**, oppure fai clic su **+ Add service** (+ Aggiungi servizio) nella barra in alto e selezionalo lì. Incolla il token, poi fai clic su **Deploy Traffmonetizer** (Distribuisci Traffmonetizer).

## Configurazione Docker { #docker-configuration }

- **Immagine:** `traffmonetizer/cli_v2`
- **Piattaforme:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub etichetta ogni tag di questa immagine come `linux/amd64`, comprese le vere build ARM, quindi Docker non può sceglierle da solo. CashPilotClub distribuisce `arm64v8` su un worker ARM a 64 bit e `arm32v7` su uno a 32 bit, in base all’architettura riportata dal worker. Se lo esegui manualmente su un Raspberry Pi, usa esplicitamente il tag `arm64v8` (o `arm32v7`).

### Variabili d’ambiente { #environment-variables }

| Variabile | Etichetta | Obbligatoria | Segreto | Descrizione |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Sì | Sì | Il valore di `authToken` nel Local Storage del browser su app.traffmonetizer.io |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | No | No | Nome mostrato nella dashboard per la gestione del dispositivo (predefinito: `cashpilot-{hostname}`) |
