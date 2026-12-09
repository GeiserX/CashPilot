---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Categoria:** Condivisione di banda | **Stato:** Attivo
>
> **Sito web:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

## Descrizione { #description }

Earn.fm ti paga per condividere la tua banda internet. Si autentica tramite una chiave API UUID disponibile nella dashboard. Immagine Docker leggera con una distribuzione semplice.

## Stime dei guadagni { #earning-estimates }

| Metrica | Valore |
|--------|-------|
| Intervallo mensile | 0 - 3 $ (stima) |
| Per | dispositivo |
| Pagamento minimo | 15 $ |
| Frequenza dei pagamenti | Su richiesta |
| Metodi di pagamento | Criptovalute, PayPal, buoni regalo, banca |

> Piattaforma relativamente nuova. I guadagni variano in base alla località e alla banda disponibile.

## Prelievi { #cashing-out }

Minimo 15 $. Metodi: USDT su BEP20 o Polygon (commissione di 1 $) oppure TRC20 (commissione di 3 $), PayPal, buoni regalo Amazon o Starbucks a partire da 15 $, oppure bonifico bancario a partire da 1.000 $ con le commissioni di trasferimento detratte. Prima del primo pagamento devi compilare un profilo di fatturazione (nome legale e indirizzo), usato per le ricevute di pagamento.

## Requisiti { #requirements }

| Requisito | Valore |
|-------------|-------|
| IP residenziale | Preferito; VPS e datacenter consentiti |
| Dispositivi per IP | 1 |
| Banda minima | Nessuna |
| GPU richiesta | No |
| Archiviazione minima | Nessuna |
| Piattaforme supportate | Docker, Linux |

## Istruzioni di configurazione { #setup-instructions }

### 1. Crea un account { #1-create-an-account }

Registrati su [Earn.fm](https://earn.fm/ref/GEISYB91).

<small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

### 2. Recupera la chiave API { #2-get-your-api-key }

Dopo la registrazione, vai su [app.earn.fm](https://app.earn.fm) > Account Settings e copia la tua chiave API UUID.

### 3. Distribuisci con CashPilotClub { #3-deploy-with-cashpilot }

Nell’interfaccia web di CashPilotClub, apri **Catalog** (Catalogo) e fai clic su **Add** (Aggiungi) nella riga **Earn.fm**, oppure fai clic su **+ Add service** (+ Aggiungi servizio) nella barra in alto e selezionalo lì. Incolla la chiave API e fai clic su **Deploy Earn.fm** (Distribuisci Earn.fm).

La chiave API serve solo a eseguire il client. Per vedere il saldo sulla dashboard di CashPilotClub, aggiungi l’email e la password di Earn.fm in **Settings → Earnings collection** (Impostazioni → Raccolta dei guadagni).

## Operatori di flotte (Fleetshare) { #fleet-operators-fleetshare }

Earn.fm offre anche un livello per fornitori chiamato **Fleetshare**, destinato alle flotte più grandi. Fleetshare non è elencato come servizio nel catalogo di CashPilotClub: richiede l’approvazione manuale del team, una procedura KYC online e un accordo di fornitura firmato; inoltre, la sua immagine del container usa la rete dell’host e scarica Watchtower, in conflitto con le impostazioni predefinite di CashPilotClub sull’isolamento di rete e sulle immagini fissate. Consulta i [prerequisiti di Fleetshare](https://docs.fleetshare.ch/get-started/prerequisits/) se gestisci direttamente una flotta che soddisfa i requisiti.

## Configurazione Docker { #docker-configuration }

- **Immagine:** `earnfm/earnfm-client`
- **Piattaforme:** linux/amd64, linux/arm64, linux/arm/v7

### Variabili d’ambiente { #environment-variables }

| Variabile | Etichetta | Obbligatoria | Segreto | Descrizione |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | Sì | Sì | Chiave API UUID da app.earn.fm > Account Settings |
