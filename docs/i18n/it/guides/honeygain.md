---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **Categoria:** Condivisione di banda | **Stato:** Attivo
>
> **Sito web:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

> **Avviso: Honeygain può sospendere il tuo account e rimuovere il tuo saldo.** Il suo [centro assistenza](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) afferma che un sistema automatizzato sospende gli account, che Honeygain non dirà quale attività lo ha causato e che i crediti vengono rimossi. Nel novembre e dicembre 2026, tre recensori su [Trustpilot](https://www.trustpilot.com/review/honeygain.com) hanno segnalato una sospensione o un blocco al momento del prelievo. Honeygain ha bloccato il nostro account senza preavviso il 22 dicembre 2026, e [il nostro ricorso](../research/our-payouts.md#honeygain-account-suspension) era ancora aperto il 25 dicembre. I nostri tre pagamenti precedenti sono arrivati regolarmente.
>
> **La nostra opinione:** non consigliamo Honeygain. Riteniamo che una persona debba esaminare un caso prima che un account e il relativo saldo vadano persi. Se lo usi comunque, esegui un solo dispositivo per indirizzo IP, non usare VPN o proxy e preleva appena raggiungi il minimo. Vedi [Se il tuo account viene sospeso](#if-your-account-is-suspended).

## Descrizione { #description }

Condividi la banda internet inutilizzata e ottieni un reddito passivo. Honeygain fa passare dalla tua connessione traffico di web intelligence, distribuzione di contenuti e ricerche di mercato. Honeygain può sospendere un account automaticamente e rimuovere i crediti al suo interno. Leggi la guida prima di registrarti.

## Stime dei guadagni { #earning-estimates }

| Metrica | Valore |
|--------|-------|
| Pagamento minimo | 20 $ (modalità Honeygain / PayPal); 0,50 $ tramite JumpTask (1 $ primo pagamento) |
| Frequenza dei pagamenti | Su richiesta |
| Metodi di pagamento | PayPal, carte regalo, criptovalute |

> Varia in base alla località. Gli IP negli Stati Uniti e nell’Unione europea guadagnano di più. Massimo 10 dispositivi per account.

## Prelievi { #cashing-out }

Due modalità con minimi separati. In modalità Honeygain il minimo è 20 $ (20.000 crediti), pagati su PayPal tramite Tipalti (commissione di circa il 15%) o trasferiti a JumpTask. In modalità JumpTask i guadagni si accumulano come crediti JumpTask a tasso fisso (1.000 crediti = 1,00 $) senza commissione di trasferimento di Honeygain e si riscattano tramite GIFQ (`redeem.gifq.com`) come carte regalo, portafogli prepagati o criptovalute (Bitcoin, Ethereum, Tron, USDC) da 0,50 $ (1 $ per il primo pagamento; alcune opzioni fissano un minimo più alto). Una richiesta di pagamento Honeygain richiede un codice a 6 cifre inviato via email. Il primo pagamento PayPal resta «waiting for details» (in attesa dei dati) finché non ti registri su Tipalti dal link che ti inviano via email. Quel link funziona una sola volta, quindi aprilo quando puoi completare tutto in un’unica sessione e hai il telefono a portata di mano: dopo aver impostato una password, Tipalti ti chiede di confermare un numero di cellulare via SMS (i codici scadono entro pochi minuti), poi chiede nome, indirizzo, paese, data di nascita e il tuo indirizzo PayPal. Tipalti addebita 2,02 $ a pagamento; scegli USD per evitare la sua commissione di conversione valutaria dell’1,9-3%. Il pagamento arriva entro 2 giorni lavorativi. Il saldo lascia il tuo account appena fai la richiesta, anche mentre il pagamento è in attesa di Tipalti. Ogni accesso successivo a Tipalti invia un nuovo codice SMS, a meno che tu non selezioni l’opzione per ricordare il dispositivo per 30 giorni. A ottobre 2026 Tipalti non ha chiesto un modulo fiscale a un beneficiario in Spagna.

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

Il container accede con l’email e la password del tuo account Honeygain. Il collettore dei guadagni di CashPilotClub usa le stesse due credenziali, in **Settings → Earnings collection** (Impostazioni → Raccolta dei guadagni).

### 3. Distribuisci con CashPilotClub { #3-deploy-with-cashpilotclub }

Nell’interfaccia web di CashPilotClub, apri **Catalog** (Catalogo) e fai clic su **Add** (Aggiungi) nella riga **Honeygain**, oppure fai clic su **+ Add service** (+ Aggiungi servizio) nella barra in alto e selezionalo lì. Inserisci email e password, poi fai clic su **Deploy Honeygain** (Distribuisci Honeygain).

## Quando una copia smette di ricevere lavoro { #when-one-copy-stops-getting-work }

Una copia di Honeygain può restare connessa e ricevere quasi nessun traffico per giorni mentre le altre copie continuano a funzionare. Il suo container è in esecuzione, il log sembra normale e il saldo continua a crescere grazie alle altre copie, quindi nient’altro segnala il problema.

Se esegui due o più copie, CashPilotClub confronta il traffico inviato da ciascuna. Quando una copia invia meno del 5% della mediana delle altre copie per 12 ore consecutive, CashPilotClub ti avvisa tramite la campanella e le notifiche. In ciascuna di quelle ore la mediana deve anche essere di almeno 10 MB all’ora, così un periodo di scarso traffico per tutte le copie non genera alcun avviso. L’avviso scompare quando la copia riprende a trasportare traffico. CashPilotClub non riavvia la copia da solo. Controlla i suoi log e riavviala dalla dashboard se il blocco persiste.

## Se il tuo account viene sospeso { #if-your-account-is-suspended }

Honeygain accetta ricorsi. La sua [pagina sulle sospensioni](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) contiene il link al modulo e afferma che ogni ricorso viene esaminato caso per caso.

Se ti trovi nell’Unione europea, il [GDPR](https://eur-lex.europa.eu/eli/reg/2016/679/oj) ti riconosce anche diritti che puoi esercitare per iscritto:

- **Articolo 15** ti consente di chiedere una copia dei dati personali che un’azienda detiene su di te. Se l’articolo 22 si applica alla decisione, copre anche informazioni significative sulla logica utilizzata.
- **Articolo 22** riguarda le decisioni basate unicamente sul trattamento automatizzato che producono effetti giuridici o incidono in modo analogo significativamente su di te. Prevede eccezioni, ad esempio quando la decisione è necessaria per un contratto. In tal caso puoi comunque chiedere l’intervento di una persona, esprimere la tua opinione e contestare la decisione.

Se un account sospeso rientri in tale decisione dipende dal caso. Non conosciamo alcuna autorità che si sia espressa sulle sospensioni di Honeygain. L’[informativa sulla privacy](https://www.honeygain.com/privacy-policy/) di Honeygain afferma di non prendere decisioni con effetti giuridici basate unicamente su un trattamento automatizzato e che le attività segnalate dai suoi algoritmi passano a una revisione umana. Il suo centro assistenza afferma che il sistema sospende l’account automaticamente. Abbiamo controllato entrambe le pagine il 25 dicembre 2026.

## Configurazione Docker { #docker-configuration }

- **Immagine:** `honeygain/honeygain`
- **Piattaforme:** linux/amd64, linux/arm64, linux/arm/v7

### Variabili d’ambiente { #environment-variables }

| Variabile | Etichetta | Obbligatoria | Segreto | Descrizione |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Sì | No | L’email del tuo account Honeygain |
| `HONEYGAIN_PASSWORD` | Password | Sì | Sì | La password del tuo account Honeygain |
| `HONEYGAIN_DEVICE_NAME` | Device name | No | No | Nome mostrato nella dashboard di Honeygain (predefinito: `cashpilot-{hostname}`) |
