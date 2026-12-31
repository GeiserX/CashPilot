---
source_hash: 83dc46050e22
---
# ProxyLite { #proxylite }

> **Categoria:** Condivisione di banda | **Stato:** Attivo
>
> **Sito web:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

## Descrizione { #description }

ProxyLite monetizza il tuo traffico internet condividendo la banda con organizzazioni verificate. Funziona sia su connessioni residenziali sia su VPS e datacenter. La configurazione è semplice e richiede solo un ID utente dalla dashboard.

## Stime dei guadagni { #earning-estimates }

| Metrica | Valore |
|--------|-------|
| Pagamento minimo | 1.000 monete (10 RUB); carte bielorusse 30.000 monete (300 RUB) |
| Frequenza dei pagamenti | Su richiesta |
| Metodi di pagamento | Sberbank, ricarica telefonica (Russia e alcuni paesi della CSI), YooMoney, Visa/Mastercard/Belcard (BY) |

> Verifica le opzioni di prelievo prima di avviare il servizio. Il nostro account (verificato il 2026-12-31, 100 monete = 1 RUB) mostrava solo quattro opzioni: Sberbank (min. 1.000 monete / 10 RUB, commissione 0%, solo cittadini della Federazione Russa), ricariche telefoniche per Russia, Bielorussia, Kazakistan e alcuni paesi della CSI (min. 1.000 monete / 10 RUB; 3.000 monete / 30 RUB in alcuni paesi della CSI, commissione 0%), YooMoney (min. 1.000 monete / 10 RUB, commissione 0%, disponibile per i cittadini di tutti i paesi) e carte bielorusse Visa/MasterCard/Belcard (min. 30.000 monete / 300 RUB, commissione 0% o 1,5 BYN per banche diverse da BNB e BSB, convertito in BYN). La homepage pubblica di ProxyLite pubblicizza ancora PayPal, criptovalute (Bitcoin) e Payeer e le FAQ citano QIWI, ma nessuna di queste opzioni è comparsa nel nostro account.

> Gli IP residenziali guadagnano di più. Le connessioni VPS e datacenter sono accettate a tariffe inferiori.

## Requisiti { #requirements }

| Requisito | Valore |
|-------------|-------|
| IP residenziale | No |
| Banda minima | Nessuna |
| GPU richiesta | No |
| Archiviazione minima | Nessuna |
| Piattaforme supportate | Docker, Windows, Linux |

## Istruzioni di configurazione { #setup-instructions }

### 1. Crea un account { #1-create-an-account }

Registrati su [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Apri il link, poi accedi con Google o VK sul sito nella stessa finestra del browser prima di installare l’app, in modo che il referral venga conservato.

<small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

### 2. Recupera le credenziali { #2-get-your-credentials }

Dopo la registrazione del passaggio 1, il tuo User ID è visibile nella tua dashboard di ProxyLite. È un ID numerico (ad esempio `521465`).

### 3. Distribuisci con CashPilotClub { #3-deploy-with-cashpilotclub }

Nell’interfaccia web di CashPilotClub, apri **Catalog** (Catalogo) e fai clic su **Add** (Aggiungi) nella riga **ProxyLite**, oppure fai clic su **+ Add service** (+ Aggiungi servizio) nella barra in alto e selezionalo lì. Incolla il tuo User ID, poi fai clic su **Deploy ProxyLite** (Distribuisci ProxyLite).

## Configurazione Docker { #docker-configuration }

- **Immagine:** `proxylite/proxyservice`
- **Piattaforme:** linux/amd64

### Variabili d’ambiente { #environment-variables }

| Variabile | Etichetta | Obbligatoria | Segreto | Descrizione |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Sì | No | L’ID del tuo account ProxyLite (mostrato nella tua dashboard di ProxyLite dopo la registrazione) |
