---
source_hash: 0aca8b8904ef
---
# App store { #app-stores }

Puoi installare CashPilotClub dall'app store di diversi sistemi per server domestici.
I pacchetti con un worker locale installano la dashboard (`drumsergio/cashpilot`) e il worker
(`drumsergio/cashpilot-worker`), che avvia e ferma i container dei
servizi. I template di Unraid, l'app di Umbrel e i pacchetti CasaOS e Runtipi installano
anche il socket proxy di Docker da `docker-compose.yml`, quindi il loro worker
non tiene mai il socket Docker grezzo. L'app di TrueNAS, la scheda di Cosmos e
il pacchetto nella pull request aperta sull'app store di CasaOS montano ancora il
socket Docker direttamente nel worker.

Qualunque store usi, tieni la dashboard sulla tua LAN o VPN. Può comandare
il worker, e il worker pilota Docker sull'host. Dove il worker tiene
lui stesso il socket, questo equivale a root sull'host.

## Già pubblicato { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid richiede una licenza. Se non ne hai ancora una, puoi acquistarla tramite il nostro [link referral](https://unraid.net/pricing?via=b4de8c). Link referral: CashPilotClub può ricevere una commissione senza costi aggiuntivi per te.

Cerca **CashPilot** nella scheda Apps e installa tre template:
`cashpilot` (la dashboard), `cashpilot-socket-proxy` e `cashpilot-worker`.

1. Installa `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). È l'unico container che monta `/var/run/docker.sock`, in sola lettura, non ha rete e contiene già nell'immagine la policy di sockguard e il suo digest.
2. Installa `cashpilot`, poi `cashpilot-worker`. Imposta lo stesso `CASHPILOT_API_KEY` su entrambi. Worker e proxy condividono la cartella host `/var/run/cashpilot-docker`, dove il proxy serve il socket filtrato e scrive `policy.digest`.

In una nuova installazione, per impostazione predefinita il worker isola con una barriera le sue app di guadagno dalla tua LAN (**LAN isolation** è
`auto`). Imposta **Settings**, **Docker**, **Preserve user defined networks** su
**Yes**, altrimenti le app di guadagno restano ferme dopo ogni riavvio finché il worker non
le riporta indietro.

Un'installazione precedente al proxy mantiene il suo worker sul socket grezzo, perché
Community Applications non modifica mai un container installato. Per spostarlo:

1. Ferma `cashpilot-worker`.
2. Etichetta ciò che il vecchio worker ha creato, così il worker può continuare a gestirlo dietro
   il proxy. Questo comando viene eseguito una sola volta con il socket grezzo e poi termina:

   Questo esempio usa il worker 3.x per la migrazione prima dell'aggiornamento.
   Anche il worker 4.0 esegue questa migrazione. Il suo comando `python -m app.owner_migrate`
   richiama `cashpilot migrate-owners`.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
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
4. Modifica `cashpilot-worker`: rimuovi il percorso **Docker Socket** e aggiungi dal template attuale il percorso **Filtered socket**, `DOCKER_HOST` e il parametro extra `--label cashpilot.deployed-by=worker`. Oppure rimuovi il container e reinstalla il template con la stessa cartella **Data**. Imposta **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sulla stessa versione `X.Y.Z` del proxy. Imposta il **Repository** della dashboard su `drumsergio/cashpilot:X.Y.Z`.

I template su https://github.com/GeiserX/CashPilot/tree/main/unraid fissano dashboard, socket proxy e worker a una release esatta. I container installati mantengono i tag immagine salvati. Per aggiornare:

1. Prima di tutto fai un backup. Segui [Fai un backup prima di modificare qualsiasi cosa](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). Il backup automatico si trova sullo stesso disco dei dati, quindi non sostituisce questo. Su Unraid il container della dashboard si chiama `cashpilot`: dove un comando di backup dice `cashpilot-ui`, scrivi `cashpilot`. Dove un passaggio usa `docker compose stop`, ferma invece i container nella pagina **Docker**.
2. Ferma `cashpilot-worker`.
3. Imposta il **Repository** della dashboard (`drumsergio/cashpilot:X.Y.Z`) sulla versione di destinazione e fai clic su **Apply**.
4. Modifica `cashpilot-socket-proxy`, imposta **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) sulla versione di destinazione e fai clic su **Apply**. (Se aggiorni dalla 3.x, svuota anche **Post Arguments** `serve --config /config/sockguard.yaml` e rimuovi il percorso `/config` **Policy**, non più usato; vedi `UPGRADING.md`.)
5. Modifica `cashpilot-worker`, imposta **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sulla stessa versione e fai clic su **Apply**.
6. Se hai worker su altri host, il backup ha fermato anche quelli. Aggiornali e riavviali: [Aggiorna ogni worker e il suo proxy del socket](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub è nel train **community** di TrueNAS. Apri Apps, poi Discover Apps,
e cerca **CashPilot**.

La definizione dell'app è mantenuta in
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) e fissa
un digest d'immagine esatto. Sono i bot di TrueNAS a spostarla sulle nuove release, quindi può essere
qualche release indietro rispetto al CashPilotClub più recente.

Oggi il suo worker monta direttamente il socket Docker, senza socket proxy. Il
catalogo di TrueNAS ha rifiutato un proxy per questa sola app
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): vuole un unico design di socket proxy
per tutte le app del catalogo che usano il socket Docker. Finché non esiste,
installa con Docker Compose se vuoi il proxy
([Primi passi](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub è nel market ServApps di Cosmos con il nome **CashPilot**.
La scheda si trova nel repository del market stesso, in
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
e oggi è indietro rispetto alle nostre altre installazioni:

- Esegue `drumsergio/cashpilot:latest` e `drumsergio/cashpilot-worker:latest`,
  quindi un'installazione riceve qualunque build a cui quei tag puntano in quel momento.
- Monta `/var/run/docker.sock` direttamente nel worker, senza socket
  proxy. Lì il worker ha root sull'host.

Una pull request che aggiunge il socket proxy e fissa i tag delle immagini è in attesa
di revisione ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Finché non viene accettata, installa invece con Docker Compose
([Primi passi](getting-started.md)).

### Umbrel { #umbrel }

Aggiungi l'app store della community di GeiserX in umbrelOS: apri l'App Store, fai clic
sul menu **⋯**, seleziona **Community App Stores** e incolla
https://github.com/GeiserX/umbrel-app-store

Poi installa CashPilotClub da quello store. Installa la dashboard, il socket proxy
di Docker e un worker chiamato `umbrel`, così puoi distribuire app di guadagno
sull'Umbrel stesso. Solo il proxy monta il socket Docker di umbrelOS, in sola lettura, e
le app di guadagno sono isolate con una barriera dalla tua LAN e dall'Umbrel. Umbrel aggiorna il
worker insieme all'app. I worker su altre macchine possono unirsi dalla
pagina Flotta.

Al primo avvio, usa la password mostrata da Umbrel come token di configurazione
di CashPilotClub. Poi scegli una tua password per il proprietario di CashPilotClub.

Prima di disinstallare l'app, rimuovi ogni app di guadagno dalla dashboard.
umbrelOS disinstalla un'app senza un passaggio che possa rimuovere le app di guadagno, quindi
continuerebbero a funzionare senza il worker che mantiene attiva la loro barriera.
[Rimuovere completamente CashPilotClub](uninstall.md#umbrel) rimuove quelle eventualmente rimaste.

## In attesa di revisione { #waiting-for-review }

### CasaOS { #casaos }

È aperta una pull request sull'app store di CasaOS:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Finché non viene accettata, installalo come app personalizzata: in CasaOS scegli App Store,
poi Custom Install, poi Import, e incolla il contenuto di
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Usa CasaOS 0.4.5 o successivo.

Il file fissa dashboard, socket proxy e worker alla stessa release
esatta. Mantieni allineati tutti e tre i tag. L'immagine del proxy include la policy
per quel worker.

## Pronto, non ancora inviato { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Il pacchetto è pronto in
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
ma non è ancora nell'app store di Runtipi. Per usarlo subito, aggiungi l'app
store di GeiserX in Runtipi, in **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

La sua app CashPilotClub installa lo stesso socket proxy. Mantiene i nomi dei servizi
e le cartelle dati delle sue versioni precedenti, quindi un aggiornamento li sostituisce sul posto.

## Altri sistemi { #other-systems }

Per qualsiasi altro sistema, usa `docker-compose.yml` dal repository, come in
[Primi passi](getting-started.md).
