---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Categoria:** Condivisione di banda | **Stato:** Attivo
>
> **Sito web:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

## Descrizione { #description }

Condividi la banda internet inutilizzata e ottieni un reddito passivo. Honeygain fa passare dalla tua connessione traffico di web intelligence, distribuzione di contenuti e ricerche di mercato. È una delle piattaforme di condivisione di banda più consolidate, con oltre 12 milioni di utenti e più di 1 milione di pagamenti completati.

## Stime dei guadagni { #earning-estimates }

| Metrica | Valore |
|--------|-------|
| Intervallo mensile | 0 - 5 $ (stima) |
| Per | dispositivo |
| Pagamento minimo | 20 $ |
| Frequenza dei pagamenti | Su richiesta |
| Metodi di pagamento | PayPal, criptovalute |

> Varia in base alla località. Gli IP negli Stati Uniti e nell’Unione europea guadagnano di più. Massimo 10 dispositivi per account.

## Prelievi { #cashing-out }

Minimo 20 $ (20.000 crediti). Due opzioni: PayPal tramite Tipalti, con una commissione di circa il 15%, oppure crediti JumpTask senza commissioni, pagati in un wallet JumpTask. Una richiesta richiede un codice a 6 cifre inviato via email. Il primo pagamento PayPal resta «waiting for details» (in attesa dei dati) finché non ti registri su Tipalti dal link che ti inviano via email. Quel link funziona una sola volta, quindi aprilo quando puoi completare tutto in un’unica sessione e hai il telefono a portata di mano: dopo aver impostato una password, Tipalti ti chiede di confermare un numero di cellulare via SMS (i codici scadono entro pochi minuti), poi chiede nome, indirizzo, paese, data di nascita e il tuo indirizzo PayPal. Tipalti addebita 2,02 $ a pagamento; scegli USD per evitare la sua commissione di conversione valutaria dell’1,9-3%. Il pagamento arriva entro 2 giorni lavorativi. Il saldo lascia il tuo account appena fai la richiesta, anche mentre il pagamento è in attesa di Tipalti. Ogni accesso successivo a Tipalti invia un nuovo codice SMS, a meno che tu non selezioni l’opzione per ricordare il dispositivo per 30 giorni. A ottobre 2026 Tipalti non ha chiesto un modulo fiscale a un beneficiario in Spagna.

## Requisiti { #requirements }

| Requisito | Valore |
|-------------|-------|
| IP residenziale | Sì |
| Dispositivi per IP | 1 |
| Dispositivi per account | 10 |
| Banda minima | Nessuna |
| GPU richiesta | No |
| Archiviazione minima | Nessuna |
| Piattaforme supportate | Docker, Windows, macOS, Linux, Android |

## Istruzioni di configurazione { #setup-instructions }

### 1. Crea un account { #1-create-an-account }

Registrati su [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

### 2. Recupera le credenziali { #2-get-your-credentials }

Il container accede con l’email e la password che usi su dashboard.honeygain.com. Il collettore dei guadagni di CashPilotClub usa le stesse due credenziali, in **Settings → Earnings collection** (Impostazioni → Raccolta dei guadagni).

### 3. Distribuisci con CashPilotClub { #3-deploy-with-cashpilot }

Nell’interfaccia web di CashPilotClub, apri **Catalog** (Catalogo) e fai clic su **Add** (Aggiungi) nella riga **Honeygain**, oppure fai clic su **+ Add service** (+ Aggiungi servizio) nella barra in alto e selezionalo lì. Inserisci email e password, poi fai clic su **Deploy Honeygain** (Distribuisci Honeygain).

## Quando una copia smette di ricevere lavoro { #when-one-copy-stops-getting-work }

Una copia di Honeygain può restare connessa e ricevere quasi nessun traffico per giorni mentre le altre copie continuano a funzionare. Il suo container è in esecuzione, il log sembra normale e il saldo continua a crescere grazie alle altre copie, quindi nient’altro segnala il problema.

Se esegui due o più copie, CashPilotClub confronta il traffico inviato da ciascuna. Quando una copia invia meno del 5% della mediana delle altre copie per 12 ore consecutive, CashPilotClub ti avvisa tramite la campanella e le notifiche. In ciascuna di quelle ore la mediana deve anche essere di almeno 10 MB all’ora, così un periodo di scarso traffico per tutte le copie non genera alcun avviso. L’avviso scompare quando la copia riprende a trasportare traffico. CashPilotClub non riavvia la copia da solo. Controlla i suoi log e riavviala dalla dashboard se il blocco persiste.

## Configurazione Docker { #docker-configuration }

- **Immagine:** `honeygain/honeygain`
- **Piattaforme:** linux/amd64, linux/arm64, linux/arm/v7

### Variabili d’ambiente { #environment-variables }

| Variabile | Etichetta | Obbligatoria | Segreto | Descrizione |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Sì | No | L’email del tuo account Honeygain |
| `HONEYGAIN_PASSWORD` | Password | Sì | Sì | La password del tuo account Honeygain |
| `HONEYGAIN_DEVICE_NAME` | Device name | No | No | Nome mostrato nella dashboard di Honeygain (predefinito: `cashpilot-{hostname}`) |
