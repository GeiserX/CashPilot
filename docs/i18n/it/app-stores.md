---
source_hash: 07950ab5fb39
---
# App store { #app-stores }

Puoi installare CashPilot dall'app store di diversi sistemi per server domestici.
I pacchetti con un worker locale installano la dashboard (`drumsergio/cashpilot`) e il worker
(`drumsergio/cashpilot-worker`), che avvia e ferma i container dei
servizi. I template di Unraid e i pacchetti CasaOS e Runtipi installano
anche il socket proxy di Docker da `docker-compose.yml`, quindi il loro worker
non tiene mai il socket Docker grezzo. L'app di TrueNAS e
il pacchetto nella pull request aperta sull'app store di CasaOS montano ancora il
socket Docker direttamente nel worker.

Qualunque store usi, tieni la dashboard sulla tua LAN o VPN. Può comandare
il worker, e il worker pilota Docker sull'host. Dove il worker tiene
lui stesso il socket, questo equivale a root sull'host.

## Già pubblicato { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid richiede una licenza. Se non ne hai ancora una, puoi acquistarla tramite il nostro [link referral](https://unraid.net/pricing?via=b4de8c). Link referral: CashPilotClub riceve il 10% del prezzo della licenza, senza costi aggiuntivi per te.

Cerca **CashPilot** nella scheda Apps e installa tre template:
`cashpilot` (la dashboard), `cashpilot-socket-proxy` e `cashpilot-worker`.

Lascia la cartella **Policy** del proxy al suo valore predefinito,
`/mnt/user/appdata/cashpilot-socket-proxy`. I comandi qui sotto, la panoramica
del template e i passaggi di aggiornamento del worker usano tutti quella cartella. In un'altra cartella
il proxy non trova alcuna policy e non serve alcun socket.

1. Scrivi la policy del proxy dal terminale di Unraid. Il comando è nella
   panoramica del template `cashpilot-socket-proxy`. Scrive
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` a partire
   dall'immagine del worker e stampa l'impronta della policy. Se il comando non riesce,
   fermati qui. Dopo che è riuscito, sposta il file al suo posto.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. Installa `cashpilot-socket-proxy`. È l'unico container che monta
   `/var/run/docker.sock`, in sola lettura, e non ha alcuna rete.
3. Installa `cashpilot`, poi `cashpilot-worker`. Imposta lo stesso
   `CASHPILOT_API_KEY` su entrambi e inserisci l'impronta nel campo
   **Proxy policy fingerprint** del worker. Il worker e il proxy condividono la cartella
   dell'host `/var/run/cashpilot-docker`, dove il proxy serve il socket
   filtrato.

Per impostazione predefinita il worker isola con una barriera le sue app di guadagno dalla tua LAN (**LAN isolation** è
`auto`). Imposta **Settings**, **Docker**, **Preserve user defined networks** su
**Yes**, altrimenti le app di guadagno restano ferme dopo ogni riavvio finché il worker non
le riporta indietro.

Un'installazione precedente al proxy mantiene il suo worker sul socket grezzo, perché
Community Applications non modifica mai un container installato. Per spostarlo:

1. Ferma `cashpilot-worker`.
2. Etichetta ciò che il vecchio worker ha creato, così il worker può continuare a gestirlo dietro
   il proxy. Questo comando viene eseguito una sola volta con il socket grezzo e poi termina:

   Sostituisci `X.Y.Z` con la versione indicata nel modello corrente del worker.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
   ```

   Conserva una copia di ogni volume che sposta come `<volume>-pre-isolation`.
   Verifica che sia riuscito: `echo $?` subito dopo deve stampare `0`. Se
   stampa qualsiasi altra cosa, leggi l'output del comando, correggi la causa ed esegui di nuovo lo
   stesso comando. Ogni passaggio viene registrato nella cartella `cashpilot-migrate`,
   quindi una nuova esecuzione completa ciò che l'esecuzione non riuscita aveva iniziato. Non installare
   il proxy finché il comando non termina con `0`.

   Poi leggi l'ultima riga del suo output. *Migration complete* significa che il
   worker può gestire tutto dietro il proxy. *Migration done, with N
   thing(s) left as they were* significa che il comando ha trovato qualcosa che non è riuscito a
   spostare, come un volume o una rete usati anche da un container che il worker non ha
   distribuito. Le righe sopra di essa nominano ciascun elemento e il comando che
   lo libera. Esegui quei comandi e di nuovo la migrazione, finché l'ultima riga
   non dice *Migration complete*. Un elemento che lasci com'era continua a funzionare, ma
   il worker non può gestirlo dietro il proxy.
3. Installa `cashpilot-socket-proxy` come sopra.
4. Modifica `cashpilot-worker`: rimuovi il percorso **Docker Socket** e aggiungi, dal
   template attuale, il percorso **Filtered socket**, `DOCKER_HOST`, l'impronta e il
   parametro aggiuntivo `--label cashpilot.deployed-by=worker`. Oppure rimuovi il container e installa di nuovo il template con la
   stessa cartella **Data**.
   Imposta **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sulla stessa versione `X.Y.Z` usata per la policy.
   Imposta **Repository** della dashboard su `drumsergio/cashpilot:X.Y.Z`.

I modelli in https://github.com/GeiserX/CashPilot/tree/main/unraid fissano una versione precisa per dashboard e worker. I container installati conservano i propri tag. Per aggiornare, arresta prima il worker e prendi dal modello corrente del proxy il comando della policy per la versione di destinazione.

1. Esegui di nuovo il comando della policy. Rimuove ogni candidato di un'esecuzione precedente
   prima di scriverne uno nuovo. Se il comando non riesce, fermati qui.
2. Confronta i due file e leggi cosa cambia:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Dopo aver esaminato il diff, esegui separatamente questo comando per spostare il nuovo file
   al suo posto.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   Dopo aver attivato la policy, riavvia `cashpilot-socket-proxy`. Modifica il worker una volta sola, impostando **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sulla versione di destinazione e **Proxy policy fingerprint** sulla nuova impronta. Imposta **Repository** (`drumsergio/cashpilot:X.Y.Z`) della dashboard sulla stessa versione.

### TrueNAS SCALE { #truenas-scale }

CashPilot è nel train **community** di TrueNAS. Apri Apps, poi Discover Apps,
e cerca **CashPilot**.

La definizione dell'app è mantenuta in
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot e fissa
un digest d'immagine esatto. Sono i bot di TrueNAS a spostarla sulle nuove release, quindi può essere
qualche release indietro rispetto al CashPilot più recente.

### Umbrel { #umbrel }

Aggiungi l'app store della community di GeiserX in umbrelOS: apri l'App Store, fai clic
sul menu **⋯**, seleziona **Community App Stores** e incolla
https://github.com/GeiserX/umbrel-app-store

Poi installa CashPilot da quello store. Installa solo la dashboard,
tramite il gateway delle app di Umbrel. Quando lo apri per la prima volta, usa la password che
Umbrel mostra come token di configurazione di CashPilot. Poi scegli una tua password
per il proprietario di CashPilot. Per eseguire app di guadagno, collega dalla pagina Flotta un worker su un'altra macchina Linux
o su una macchina virtuale.

## In attesa di revisione { #waiting-for-review }

### CasaOS { #casaos }

È aperta una pull request sull'app store di CasaOS:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Finché non viene accettata, installalo come app personalizzata: in CasaOS scegli App Store,
poi Custom Install, poi Import, e incolla il contenuto di
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Richiede CasaOS 0.4.5 o successivo: da quella release il suo gestore di app si basa su
Docker Compose 2.23, che legge dal file la policy del socket proxy.
Le versioni più vecchie la scartano, e allora il worker non riesce a raggiungere Docker.

Quel file fissa una release esatta. Prima di importarlo, imposta entrambi i tag d'immagine
(`drumsergio/cashpilot` e `drumsergio/cashpilot-worker`) sulla release più
recente da https://github.com/GeiserX/CashPilot/releases. La policy del proxy
nel file segue `main`; se la pagina di stato del worker dice che la sua policy è
superata, importa di nuovo il file.

## Pronto, non ancora inviato { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Il pacchetto è pronto in
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
ma non è ancora nell'app store di Runtipi. Per usarlo subito, aggiungi l'app
store di GeiserX in Runtipi, in **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

La sua app CashPilot installa lo stesso socket proxy. Mantiene i nomi dei servizi
e le cartelle dati delle sue versioni precedenti, quindi un aggiornamento li sostituisce sul posto.

## Altri sistemi { #other-systems }

Per qualsiasi altro sistema, usa `docker-compose.yml` dal repository, come in
[Primi passi](getting-started.md).
