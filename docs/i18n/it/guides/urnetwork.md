---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **Categoria:** Condivisione di banda | **Stato:** Attivo
>
> **Sito web:** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

## Descrizione { #description }

URnetwork è una rete decentralizzata di VPN e condivisione di banda. Guadagni fornendo banda come provider della community. Il container del provider si autentica con l’email e la password del tuo account (il sottocomando `auth-provide` del binario), salva il JWT di sessione nel volume `urnetwork-data` e inizia a fornire banda, senza alcuna estrazione manuale di token.

## Stime dei guadagni { #earning-estimates }

| Metrica | Valore |
|--------|-------|
| Pagamento minimo | Non indicato |
| Frequenza dei pagamenti | Per epoca (settimanale), da riscuotere |
| Metodi di pagamento | Criptovalute (SN25α su Bittensor) |

> Funziona su VPS e connessioni residenziali. Pagato in SN25α (subnet 25 di Bittensor) per epoca settimanale dal 6 ottobre 2026. Supporta la modalità proxy per configurazioni con più IP.

## Requisiti { #requirements }

| Requisito | Valore |
|-------------|-------|
| IP residenziale | No |
| Banda minima | Nessuna |
| GPU richiesta | No |
| Archiviazione minima | Nessuna |
| Piattaforme supportate | Docker, Windows, macOS, Linux, Android |

## Istruzioni di configurazione { #setup-instructions }

### 1. Crea un account { #1-create-an-account }

Registrati su [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

### 2. Recupera le credenziali { #2-get-your-credentials }

Il provider accede con l’email e la password del tuo account URnetwork. Ti serve un account? Registrati con [URnetwork](https://ur.io/c?bonus=1Q3G19). Se hai creato l’account con l’accesso Google o Apple, imposta prima una password: il provider senza interfaccia grafica non ha un browser in cui completare una procedura SSO.

### 3. Distribuisci con CashPilotClub { #3-deploy-with-cashpilotclub }

Nell’interfaccia web di CashPilotClub, apri **Catalog** (Catalogo) e fai clic su **Add** (Aggiungi) nella riga **URnetwork**, oppure fai clic su **+ Add service** (+ Aggiungi servizio) nella barra in alto e selezionalo lì. Inserisci email e password e fai clic su **Deploy URnetwork** (Distribuisci URnetwork). Al primo avvio il provider si autentica (`Jwt written to /root/.urnetwork/jwt` nel suo log), conserva la sessione nel volume `urnetwork-data` e inizia a fornire banda.

### 4. Ricevi i pagamenti { #4-get-paid }

URnetwork paga i provider in SN25α, il token della subnet 25 di Bittensor. I crediti di Settlement v2 si accumulano senza scadenza.

1. Accedi al tuo account URnetwork e apri **Earnings** (Guadagni). Il portale degli abbonamenti gestisce i pagamenti degli abbonamenti.
2. Collega la tua coldkey di Bittensor e dai il consenso al pagamento.
3. Attendi un pagamento automatico oppure usa **Claim now** (Riscuoti ora) quando la pagina indica che ne hai diritto. In entrambi i casi, URnetwork copre la commissione di rete.

Per riscuotere direttamente, usa una chiave EVM per il gas con TAO disponibili. SN25α arriva alla tua coldkey. [API di settlement di URnetwork](https://ur.io/docs/api/other)

> **Hai distribuito URnetwork in precedenza e non ha mai guadagnato nulla?** Le release di CashPilotClub precedenti a questa correzione chiedevano una variabile `UR_AUTH_TOKEN` che il binario del provider non ha mai letto, quindi il container funzionava semplicemente senza autenticazione (issue #344). Aggiorna CashPilotClub, poi distribuisci di nuovo URnetwork dal catalogo con la tua email e password usando **Deploy** (Distribuisci).

## App Android { #android-app }

L’app Android di URnetwork si avvia come client VPN con **Provide mode** (Modalità di fornitura) impostata su **Never** (Mai). Installarla e accedere non condivide nulla e non fa guadagnare nulla finché non attivi la fornitura di banda:

1. Apri **Account > Settings > Provide mode** (Account > Impostazioni > Modalità di fornitura) e scegli **Always** (Sempre). (**Auto** (Automatica) condivide pubblicamente solo mentre la tua VPN è connessa; **Network** (Rete) condivide solo con i tuoi dispositivi.) Subito sotto, lascia disattivata l’opzione **Allow providing on cellular network** (Consenti la fornitura su rete cellulare), a meno che tu non voglia consumare dati mobili.
2. In **Settings > General** (Impostazioni > Generali), attiva **Ignore battery optimizations** (Ignora ottimizzazioni della batteria) in modo che Android non interrompa la condivisione in background.
3. Apri **Earnings** (Guadagni) e collega un wallet Bittensor in modo che i pagamenti possano essere inviati.

Se attivi Provide mode, il traffico di altre persone viene instradato attraverso la tua connessione.

## Configurazione Docker { #docker-configuration }

- **Immagine:** `bringyour/community-provider:g4-latest` (il canale di release che la [documentazione del provider](https://docs.ur.io/provider) indica come più stabile)
- **Piattaforme:** linux/amd64, linux/arm64

### Variabili d’ambiente { #environment-variables }

| Variabile | Etichetta | Obbligatoria | Segreto | Descrizione |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Sì | No | L’email del tuo account URnetwork |
| `UR_PASSWORD` | Password | Sì | Sì | La password del tuo account URnetwork (senza spazi); usata da `auth-provide`, la sessione persiste nel volume |
