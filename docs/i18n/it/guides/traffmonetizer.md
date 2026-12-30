---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **Categoria:** Condivisione di banda | **Stato:** Attivo
>
> **Sito web:** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

## Descrizione { #description }

Traffmonetizer ti permette di monetizzare il tuo traffico internet condividendo la banda con aziende verificate. I suoi [termini](https://traffmonetizer.io/terms-of-service) consentono solo IP residenziali e vietano server, VPN e proxy, quindi non va eseguito su un VPS. Usa una semplice autenticazione basata su token, passata tramite argomenti della riga di comando. Supporta le architetture ARM per Raspberry Pi e dispositivi simili.

## Stime dei guadagni { #earning-estimates }

| Metrica | Valore |
|--------|-------|
| Pagamento minimo | 10 $ |
| Frequenza dei pagamenti | Su richiesta |
| Metodi di pagamento | Criptovalute, banca |

> Le località negli Stati Uniti e nell’Unione europea guadagnano di più. Ogni connessione domestica su cui lo esegui aggiunge il proprio IP residenziale. I termini vietano VPN e proxy, quindi un proxy non è un modo per aggiungere IP.

> **Un solo IP pubblico condivide il traffico.** Quando più dispositivi usano lo stesso IP residenziale, Traffmonetizer divide il traffico tra loro. Aggiungere dispositivi su quella connessione non aumenta i guadagni totali.

## Prelievi { #cashing-out }

Minimo 10 $. PayPal non è più disponibile. Salva prima un metodo di pagamento nel profilo: USDT su Solana o TON (commissioni più basse), Arbitrum (commissioni basse) o Tron TRC20 (commissioni di rete elevate), oppure un bonifico bancario a partire da 1.000 $. Il primo indirizzo che salvi si applica subito; per modificarlo in seguito serve una conferma via email. Prima del primo prelievo, la dashboard può chiedere un contatto di messaggistica (WhatsApp, Telegram o Skype). Una richiesta paga solo i dollari interi e i centesimi restano nel saldo.

## Cambio di dominio (novembre 2026) { #domain-move-to-traffmonetizerio-november-2026 }

Il 2 novembre 2026 il vecchio dominio ha smesso di risolversi: il registrar ha sospeso il dominio. Traffmonetizer ha spostato il sito web, la dashboard e l’API su un nuovo dominio, lo ha annunciato via email il 3 novembre e lo stesso giorno ha pubblicato una nuova immagine `traffmonetizer/cli_v2`. I container con l’immagine precedente continuano a registrare `Status: [any ip] - disconnected` e non guadagnano nulla.

Se eseguivi Traffmonetizer prima dello spostamento:

1. **Rimuovi il container dai VPS e dai server.** Non eseguire Traffmonetizer su un VPS o un server. Se è già in esecuzione lì, rimuovi il container in CashPilotClub.
2. **Ridistribuisci solo su worker con IP residenziale.** Su ogni worker con un IP residenziale, apri la riga di Traffmonetizer in CashPilotClub e distribuisci di nuovo senza cambiare nulla. La distribuzione scarica la nuova immagine e conserva il token e il nome del dispositivo. A quel punto `docker logs cashpilot-traffmonetizer` dovrebbe mostrare `connected`. Il token attuale continua a funzionare per il container.
3. **Sostituisci il token del collettore dei guadagni se viene rifiutato.** Il token che avevamo copiato dalla vecchia dashboard ha ricevuto `401 Unauthorized` dalla nuova API, mentre uno nuovo dalla nuova dashboard ha funzionato subito. Se CashPilotClub segnala che il tuo token di Traffmonetizer è stato rifiutato, accedi alla tua dashboard di Traffmonetizer, copia `authToken` come nel passaggio 2 della configurazione e incollalo in **Settings → Earnings collection** (Impostazioni → Raccolta dei guadagni).

Account, saldo e dispositivi sono passati senza modifiche. I link referral sul vecchio dominio hanno smesso di funzionare. Se condividi il tuo link referral di Traffmonetizer, mantieni la tua parte `?aff=<your code>` e cambia solo il dominio con quello attuale, lo stesso dominio del link di registrazione qui sotto.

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

Accedi alla tua dashboard di Traffmonetizer, premi F12, apri **Application → Local Storage → la voce della dashboard di Traffmonetizer** e copia il valore di `authToken`. Il collettore dei guadagni di CashPilotClub usa lo stesso token, in **Settings → Earnings collection** (Impostazioni → Raccolta dei guadagni).

### 3. Distribuisci con CashPilotClub { #3-deploy-with-cashpilotclub }

Scegli un worker con un IP residenziale. Nell’interfaccia web di CashPilotClub, apri **Catalog** (Catalogo) e fai clic su **Add** (Aggiungi) nella riga **Traffmonetizer**, oppure fai clic su **+ Add service** (+ Aggiungi servizio) nella barra in alto e selezionalo lì. Incolla il token, poi fai clic su **Deploy Traffmonetizer** (Distribuisci Traffmonetizer).

## Configurazione Docker { #docker-configuration }

- **Immagine:** `traffmonetizer/cli_v2`
- **Piattaforme:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub etichetta ogni tag di questa immagine come `linux/amd64`, comprese le vere build ARM, quindi Docker non può sceglierle da solo. CashPilotClub distribuisce `arm64v8` su un worker ARM a 64 bit e `arm32v7` su uno a 32 bit, in base all’architettura riportata dal worker. Se lo esegui manualmente su un Raspberry Pi, usa esplicitamente il tag `arm64v8` (o `arm32v7`).

### Variabili d’ambiente { #environment-variables }

| Variabile | Etichetta | Obbligatoria | Segreto | Descrizione |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Sì | Sì | Il valore di `authToken` nel Local Storage del browser sulla dashboard attuale |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | No | No | Nome mostrato nella dashboard per la gestione del dispositivo (predefinito: `cashpilot-{hostname}`) |
| `HOME` | Data folder | No | No | Dove l’agente conserva l’ID del dispositivo, dentro il volume dei dati. Lascialo com’è (predefinito: `/var/lib/tm`) |

### ID del dispositivo { #device-id }

L’agente conserva l’ID del dispositivo in `$HOME/.config/traffmonetizer/cli_device_ids.json`. CashPilotClub imposta `HOME=/var/lib/tm` e vi monta il volume `traffmonetizer-data`, come fa la stessa [pagina Docker Hub](https://hub.docker.com/r/traffmonetizer/cli_v2) di Traffmonetizer, quindi il dispositivo mantiene il suo ID tra aggiornamenti dell’immagine e nuovi deploy. Ogni copia aggiuntiva su un worker riceve il proprio volume (`traffmonetizer-data-2`, `-3`, ...) e il proprio ID del dispositivo. Rimuovere una copia rimuove il suo volume.

Le copie distribuite prima che il volume esistesse tenevano l’ID nel container stesso, quindi ogni aggiornamento registrava un nuovo dispositivo. Il primo nuovo deploy dopo l’aggiornamento crea i volumi, e ogni copia si registra una volta come nuovo dispositivo. Dopo di che mantiene il suo ID. Rimuovi i vecchi dispositivi offline nella dashboard di Traffmonetizer se vuoi un elenco ordinato.
