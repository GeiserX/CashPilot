---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Categoria:** Condivisione di banda | **Stato:** Attivo
>
> **Sito web:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

## Descrizione { #description }

Repocket ti permette di ottenere un reddito passivo condividendo la banda internet inutilizzata. Gli IP residenziali guadagnano di più; gli IP di VPS e datacenter sono accettati a tariffe inferiori. Il container Docker si autentica con l’email del tuo account e una chiave API dalla dashboard di Repocket (non con la tua password).

## Stime dei guadagni { #earning-estimates }

| Metrica | Valore |
|--------|-------|
| Intervallo mensile | 0 - 4 $ (stima) |
| Per | dispositivo |
| Pagamento minimo | 4 $ (2 $ dopo il primo pagamento) |
| Frequenza dei pagamenti | Su richiesta |
| Metodi di pagamento | Buono regalo (Tremendous), criptovalute (USDT su Polygon) |

> Gli IP residenziali guadagnano di più. Gli IP di VPS e datacenter sono accettati, ma a tariffe inferiori.

## Prelievi { #cashing-out }

Repocket imposta il minimo per ogni account: a ottobre 2026 era di 4 $ prima del primo pagamento e di 2 $ dopo, molto al di sotto dei 20 $ pubblicizzati in precedenza. Metodi: Tremendous (alla tua email) o USDT su Polygon. Ogni richiesta viene confermata tramite un link inviato via email entro 2 ore e può esserci una sola richiesta in sospeso alla volta. A ottobre 2026 Repocket ha rifiutato una richiesta Tremendous con «Please, message support» (Contatta l’assistenza), mentre USDT su Polygon è andato a buon fine.

## Requisiti { #requirements }

| Requisito | Valore |
|-------------|-------|
| IP residenziale | Sì |
| Dispositivi per account | Repocket può imporre limiti. I suoi termini non indicano un tetto fisso. |
| Banda minima | Nessuna |
| GPU richiesta | No |
| Archiviazione minima | Nessuna |
| Piattaforme supportate | Docker, Windows, macOS, Linux, Android |

## Istruzioni di configurazione { #setup-instructions }

### 1. Crea un account { #1-create-an-account }

Registrati su [Repocket](https://link.repocket.com/b1zM).

<small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

### 2. Recupera la chiave API { #2-get-your-api-key }

Accedi e apri [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). Copia la **API key** mostrata sotto **Use this API key with Docker**. È questa chiave API, non la password del tuo account, che il container Docker usa per autenticarsi.

### 3. Distribuisci con CashPilotClub { #3-deploy-with-cashpilot }

Nell’interfaccia web di CashPilotClub, apri **Catalog** (Catalogo) e fai clic su **Add** (Aggiungi) nella riga **Repocket**, oppure fai clic su **+ Add service** (+ Aggiungi servizio) nella barra in alto e selezionalo lì. Inserisci l’email dell’account e la chiave API, poi fai clic su **Deploy Repocket** (Distribuisci Repocket). La chiave è un UUID versione 4: otto caratteri esadecimali, poi tre gruppi di quattro e infine dodici, separati da trattini. CashPilotClub rifiuta qualsiasi altro valore prima di contattare il worker, quindi una password incollata per errore non raggiunge mai il container. Il collettore dei guadagni in **Settings → Earnings collection** (Impostazioni → Raccolta dei guadagni) è un accesso separato con l’email e la password del tuo account; non configura il container.

### Ripristinare un container che continua a riavviarsi { #recover-a-container-that-keeps-restarting }

Un container Repocket avviato con una password, o qualsiasi altro valore errato, in `RP_API_KEY` registra un errore 403 `Access denined.` (l’errore di ortografia è di Repocket), termina e Docker lo riavvia. Cambiare l’immagine di CashPilotClub o riavviare il container non modifica il suo ambiente, quindi l’unica soluzione è un nuovo container:

1. Apri Repocket sulla dashboard e fai clic su **Remove** (Rimuovi). Non perdi nulla: Repocket conserva saldo e dispositivi sui propri sistemi.
2. Distribuisci di nuovo Repocket e inserisci la chiave API dalla [pagina Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). Ora CashPilotClub rifiuta il vecchio valore registrato, quindi una ridistribuzione non può ripristinarlo.
3. Dopo un minuto, controlla i log del container e il conteggio dei riavvii per verificare che si connetta.

## Configurazione Docker { #docker-configuration }

- **Immagine:** `repocket/repocket`
- **Piattaforme:** linux/amd64, linux/arm64

### Variabili d’ambiente { #environment-variables }

| Variabile | Etichetta | Obbligatoria | Segreto | Descrizione |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Sì | No | L’email del tuo account Repocket |
| `RP_API_KEY` | API Key (UUIDv4, non la tua password) | Sì | Sì | La tua chiave API di Repocket dalla pagina Bandwidth sharing della dashboard (non la password del tuo account) |
