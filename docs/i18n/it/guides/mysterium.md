---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Categoria:** Condivisione di banda | **Stato:** Attivo
>
> **Sito web:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

## Descrizione { #description }

MystNodes (Mysterium Network) è una rete decentralizzata di VPN e proxy basata su tecnologia blockchain. Guadagni token MYST eseguendo un nodo che fornisce agli utenti servizi di VPN, proxy e scraping di dati. Richiede le capability NET_ADMIN, SETUID e SETGID e un dispositivo TUN, che usa all’interno del proprio namespace di rete sul bridge con barriera delle app di guadagno. Include una WebUI integrata per la gestione del nodo. Funziona sia su connessioni residenziali sia su VPS, ma il bonus referral viene pagato solo per i nodi su un IP residenziale.

## Stime dei guadagni { #earning-estimates }

| Metrica | Valore |
|--------|-------|
| Intervallo mensile | 0 - 10 $ (stima) |
| Per | dispositivo |
| Pagamento minimo | 5 MYST |
| Frequenza dei pagamenti | Regolamento automatico on-chain ogni volta che un nodo detiene 5 MYST non regolati |
| Metodi di pagamento | Criptovalute |

> Guadagni in token MYST. Gli IP residenziali guadagnano molto di più. WebUI del nodo sulla porta 4449 per la gestione, pubblicata solo sulla macchina in cui viene eseguito (127.0.0.1); da un’altra macchina apri prima un tunnel SSH (`ssh -L 4449:127.0.0.1:4449 <host>`, poi visita `http://127.0.0.1:4449`), oppure metti davanti un reverse proxy (vedi **WebUI address** più avanti). VPS accettati. Importante: dopo il primo avvio, imposta il tuo wallet beneficiario (di regolamento) tramite la WebUI o la CLI del nodo in modo che corrisponda al tuo account mystnodes.com: questo collega i guadagni on-chain alla tua dashboard cloud.

> **Un nodo per IP pubblico.** Mysterium applica rigorosamente il limite di un nodo attivo per indirizzo IP pubblico. Altri nodi sullo stesso IP risultano offline e non guadagnano nulla. Non eseguirlo su un telefono se un nodo Docker è già in esecuzione sulla stessa rete. Per altri nodi usa IP pubblici separati (ad esempio doppia WAN o località diverse). La flotta avvisa prima che un secondo nodo venga distribuito dietro un indirizzo che ne ha già uno.

> **Inoltro delle porte consigliato.** Inoltra l’intervallo UDP del nodo per massimizzare i guadagni; vedi **Port forwarding** più avanti. Senza inoltro molte sessioni VPN e proxy non riescono a connettersi, riducendo il reddito. Il nodo viene eseguito sul bridge con barriera di CashPilotClub oppure sulla tua rete (`CASHPILOT_CONTAINER_NETWORK`), dove le regole del firewall sono a tuo carico (vedi [Isolamento](../isolation.md)), con le capability `NET_ADMIN`, `SETUID` e `SETGID`.

## Prelievi { #cashing-out }

Nessun pulsante da premere. Ogni nodo si regola autonomamente su Polygon quando detiene 5 MYST non regolati e circa il 21% va in commissioni (il 20% di commissione Hermes più una piccola commissione di transazione), quindi a ogni regolamento arrivano circa 3,9 MYST al wallet beneficiario. La TequilAPI di ogni nodo elenca i suoi regolamenti su /transactor/settle/history. La cifra «total earnings» su MystNodes copre solo gli ultimi 30 giorni; non è né un saldo né un totale storico. I MYST bonus del programma di ricompense di MystNodes non si regolano da soli: riscuotili nella pagina Rewards, entro 30 giorni dalla distribuzione secondo il centro assistenza di MystNodes.

## Requisiti { #requirements }

| Requisito | Valore |
|-------------|-------|
| IP residenziale | No |
| Banda minima | Nessuna |
| GPU richiesta | No |
| Archiviazione minima | Nessuna |
| Piattaforme supportate | Docker, Windows, macOS, Linux, Android, estensione browser |

## Istruzioni di configurazione { #setup-instructions }

### 1. Crea un account { #1-create-an-account }

Registrati su [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE).

<small>Link referral: il maintainer di CashPilotClub può guadagnare una commissione grazie a questo link.</small>

### 2. Recupera le credenziali { #2-get-your-credentials }

Il nodo stesso non richiede credenziali ed entrambe le sue impostazioni hanno valori predefiniti. CashPilotClub accede a MystNodes con l’email e la password del tuo account, in **Settings → Earnings collection** (Impostazioni → Raccolta dei guadagni); il saldo e le cifre storiche provengono dal nodo stesso, letto dal worker.

### 3. Distribuisci con CashPilotClub { #3-deploy-with-cashpilot }

Nell’interfaccia web di CashPilotClub, apri **Catalog** (Catalogo) e fai clic su **Add** (Aggiungi) nella riga **MystNodes**, oppure fai clic su **+ Add service** (+ Aggiungi servizio) nella barra in alto e selezionalo lì. Entrambi i campi hanno valori predefiniti funzionanti, quindi puoi fare clic su **Deploy MystNodes** (Distribuisci MystNodes) senza modificarli.

## Configurazione Docker { #docker-configuration }

- **Immagine:** `mysteriumnetwork/myst`
- **Piattaforme:** linux/amd64, linux/arm64, linux/arm/v7

### Variabili d’ambiente { #environment-variables }

| Variabile | Predefinito | Funzione |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | Gli indirizzi dell’host su cui viene pubblicata la WebUI del nodo (porta 4449). Separati da virgole, senza spazi. |
| `UDP_PORTS` | `23000:23029` | Le porte UDP che il nodo usa per le sessioni, nel formato `start:end`. Inoltra lo stesso intervallo. Mantienilo sotto 32768 (vedi *Port forwarding*). Per tornare al valore predefinito dopo averlo cambiato, rimuovi il servizio da quella macchina (il volume dei dati resta) e distribuisci di nuovo. |

### Inoltro delle porte { #port-forwarding }

Ogni sessione prova prima a raggiungere direttamente il nodo sul suo intervallo UDP e,
se non ci riesce, ricorre all’hole punching, che molti acquirenti non riescono a completare. Il nodo usa
solo l’intervallo in `UDP_PORTS` (predefinito `23000:23029`), quindi inoltra esattamente quell’intervallo.
Crea una regola sul router:

| Campo | Valore |
|---|---|
| Protocollo | UDP |
| Porte esterne | 23000-23029 (il tuo `UDP_PORTS`) |
| Porte interne | le stesse, 23000-23029 |
| IP interno | l’indirizzo LAN della macchina che esegue il nodo |

Prima di scegliere un intervallo, leggi
[Scelta dell’intervallo di porte UDP](../mysterium-fence.md#choosing-the-udp-port-range):
una porta occupata da un altro programma impedisce l’avvio del nodo e un
intervallo compreso nelle porte effimere di Linux può essere occupato in modo casuale. Devi spostare un
nodo distribuito fino alla versione 2.0.6? Segui
[Spostare il tuo nodo Mysterium dietro la barriera](../mysterium-fence.md).

Assegna a quella macchina un indirizzo LAN fisso (una prenotazione DHCP), altrimenti la regola punta
all’host sbagliato dopo un cambio di lease. UPnP non funziona: il nodo si trova dietro
la barriera dalla LAN, che blocca il router, quindi non può chiedergli un
inoltro. Inoltra l’intervallo manualmente. La DMZ è l’ultima risorsa. La DMZ di un router invia
tutto il restante traffico in entrata all’host del nodo e può esporre a internet altri servizi
su quella macchina. Usa la DMZ solo su un host dedicato senza altri
servizi in ascolto oppure con un firewall dell’host che blocchi il traffico in entrata al di fuori
dell’intervallo UDP del nodo.

Il nodo viene eseguito sul bridge con barriera di CashPilotClub e il worker pubblica l’intervallo
1:1 sulla macchina (`23000/udp` su `23000/udp` e così via), quindi l’inoltro sul
router è lo stesso di quando il nodo condivideva la rete dell’host.

Mantieni l’intervallo sotto 32768. Le porte da 32768 a 60999 sono l’intervallo effimero di Linux: qualsiasi programma sulla macchina (una ricerca DNS, un client di gioco, un browser) può occuparne una per un momento. Sulla rete dell’host il nodo semplicemente saltava una porta occupata, ma Docker pubblica l’intero intervallo, quindi una sola porta occupata impedisce l’avvio del nodo. Il worker ripristina poi il nodo precedente e indica quale porta era occupata.

Ogni sessione occupa circa due porte, quindi le 30 porte predefinite supportano circa 15
sessioni simultanee, più di quante ne riceva un nodo domestico. Un intervallo da 20 a 30 porte è
sufficiente. Uno più ampio costa di più e non risolve nulla. Con lo userland proxy predefinito
di Docker ogni porta pubblicata costa circa 2,5 MB di memoria (Docker
avvia due piccoli processi proxy per porta; 101 porte hanno richiesto circa 250 MB);
con `"userland-proxy": false` questi processi non esistono. In entrambi i casi,
avvio e rimozione del nodo diventano più lenti a ogni porta: 101 porte hanno richiesto 3,7 s per
l’avvio e 7,1 s per la rimozione, 300 hanno richiesto 11,7 s e 19,2 s, 1.000 hanno richiesto 51 s e
84 s. CashPilotClub accetta un intervallo di al massimo 300 porte. Un nodo già in esecuzione
con un intervallo più ampio continua a funzionare, ma una sua ridistribuzione viene rifiutata finché
l’intervallo non viene ristretto. Se tutte le sessioni di un nodo falliscono, il problema non è la carenza di porte; vedi
[Router che riscrivono le porte di origine UDP](#routers-that-rewrite-udp-source-ports).
Il valore predefinito era `56000:56100` fino alla
2.0.6 e `56000:56029` nelle versioni 2.0.7 e 2.1.0, entrambi all’interno dell’intervallo effimero. In una ridistribuzione un nodo conserva
l’intervallo registrato, a meno che non sia più ampio di
300 porte. Per cambiarlo, imposta `UDP_PORTS` su un
intervallo libero sotto 32768 diverso dal predefinito, ad esempio `23100:23129`, modifica
l’inoltro sul router in modo corrispondente e ridistribuisci. Un valore uguale al predefinito viene letto
come un campo lasciato invariato, quindi resterebbe l’intervallo registrato. Per adottare
il predefinito stesso, rimuovi il servizio da quella macchina (il volume dei dati resta)
e distribuisci di nuovo.

In alternativa, conserva l’intervallo registrato e riservalo sull’host, così il kernel smette
di assegnarne le porte ad altri programmi, poi ridistribuisci senza modificare il
router. Per
`56000:56100`, sulla macchina che esegue il nodo, leggi prima
`sysctl net.ipv4.ip_local_reserved_ports`: se elenca già degli intervalli, aggiungi
`56000-56100`, separato da virgole, e usa l’intero elenco in entrambi i
comandi seguenti, altrimenti il primo elimina le prenotazioni già presenti.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

Il file in `/etc/sysctl.d/` mantiene l’impostazione dopo un riavvio. Una prenotazione
impedisce solo al kernel di assegnare autonomamente quelle porte: un programma sulla macchina
che ne associ una per numero la occupa comunque e l’avvio del nodo fallisce come
prima. Il worker non può leggere l’impostazione dell’host (viene eseguito sulla propria rete,
che ne ha una copia separata), quindi l’avviso della flotta sull’intervallo resta anche dopo la
prenotazione; una volta riservato l’intervallo, ridistribuisci comunque.

**Un altro file sysctl può annullare la prenotazione all’avvio.** I file vengono letti
in ordine e prevale l’ultimo che imposta `net.ipv4.ip_local_reserved_ports`. Se un
file successivo in ordine, come `99-something.conf`, la imposta per un altro
programma, dopo il riavvio successivo la tua prenotazione scompare senza alcuna
segnalazione. Trova ogni file che la imposta:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

Nel primo output, la riga `reserved_ports` appartiene all’intestazione immediatamente sopra.

Metti l’intero elenco combinato in un file, commenta la riga in ogni altro
file che la imposta e leggi di nuovo `sysctl net.ipv4.ip_local_reserved_ports`
dopo il riavvio successivo. Se l’altro file appartiene a un pacchetto o a uno strumento che
lo riscrive, la tua modifica non durerà: assegna invece al tuo file un nome successivo in ordine,
così l’elenco combinato verrà letto per ultimo. Con `systemd-sysctl` (il
primo comando qui sopra), prevale l’ultimo file nel suo output; legge
`/etc/sysctl.conf` solo tramite un link `99-sysctl.conf`, quindi un file con un nome
successivo, come `zz-mysterium.conf`, ha comunque la precedenza. Con
`sysctl --system` e senza systemd, `/etc/sysctl.conf` viene letto dopo tutte le
directory e nessun nome di file viene dopo: se l’altra impostazione si trova lì, metti
l’elenco combinato in quella riga. Se uno strumento riscrive `/etc/sysctl.conf` stesso,
imposta l’elenco combinato nelle impostazioni di quello strumento, altrimenti la riscrittura successiva eliminerà
la tua prenotazione.

**Un tuo firewall in `DOCKER-USER` può bloccare le sessioni.** Quando il
nodo si trova sul bridge di CashPilotClub, i pacchetti dei clienti verso il suo intervallo UDP vengono inoltrati
a un container e non più consegnati all’host stesso. Attraversano la catena
`DOCKER-USER` di Docker. Se la tua termina con una regola che blocca ciò che arriva
da internet, come `-i <wan interface> -j DROP`, ogni sessione verso
l’intervallo inoltrato viene bloccata lì. Aggiungi una regola immediatamente sopra quel blocco,
con la tua interfaccia e il tuo intervallo, e sotto eventuali regole di negazione già
presenti, così continueranno ad applicarsi. La regola restituisce il pacchetto alle regole di Docker
invece di accettarlo, quindi continua ad applicarsi il filtro di Docker per le porte non pubblicate.
Trova la posizione del blocco con
`sudo iptables -L DOCKER-USER --line-numbers` e inserisci a quel numero. `cp-isolated` è il bridge creato da CashPilotClub; su una
tua rete (`CASHPILOT_CONTAINER_NETWORK`), usa il bridge di quella rete:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

Quando un pacchetto raggiunge questa catena, Docker ha già riscritto la destinazione,
quindi il solo `--dport` corrisponderebbe anche a un altro container che mappa
un’altra porta dell’host su una porta di questo intervallo. La corrispondenza `--ctorigdstport` controlla
anche la porta a cui era destinato il pacchetto e `--ctstate DNAT` verifica che Docker
l’abbia riscritta, cosa che avviene solo per una porta pubblicata. Il nodo pubblica il suo intervallo 1:1 e
occupa quelle porte dell’host, quindi corrispondono solo le sue sessioni.

Poi salva la regola nel punto da cui l’avvio carica le regole (ad esempio
`/etc/iptables/rules.v4` con `netfilter-persistent`), nello stesso ordine, altrimenti
andrà persa dopo un riavvio. Confronta il file salvato con la catena attiva
(`sudo iptables -S DOCKER-USER`), perché possono divergere, e controlla
di nuovo la catena attiva dopo il riavvio successivo.

Il controllo del nodo stesso lo conferma. Annota l’ora subito dopo la modifica,
attendi una nuova sessione, poi leggi solo il log successivo a quell’ora, così un
successo precedente non potrà falsare la verifica:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

Dovrebbe mostrare `All ports [...] are reachable`. Quella riga riguarda le porte tra
parentesi, quindi confrontale con il tuo intervallo.

**Verifica.** Dopo alcune sessioni, sulla macchina che esegue il nodo:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` significa che i pacchetti degli acquirenti raggiungono il nodo attraverso
l’inoltro. Non dimostra che le sessioni funzionino: per questo occorre anche che le
risposte del nodo escano dalle porte annunciate, e un router che riscrive le porte di origine UDP
lo impedisce mentre questa riga resta `true` (vedi
[Router che riscrivono le porte di origine UDP](#routers-that-rewrite-udp-source-ports)).
Solo righe `Method:manual Success:false`, ciascuna seguita da
`Method:holepunching`, significano che l’inoltro non funziona. `/nat/type` del nodo continua a
riportare `prcone` sia che l’inoltro funzioni sia che non funzioni, quindi non basarti su di esso.

Anche CashPilotClub lo controlla, ogni 30 minuti. Quando un nodo ha avuto almeno cinque
connessioni dirette fallite e nessuna riuscita nelle ultime 6 ore, la
dashboard lo elenca sotto **Needs fixing** (Da correggere) con l’intervallo e l’indirizzo da inoltrare.
La voce scompare da sola quando una sessione si connette direttamente. Un nodo che non ha ancora avuto
sessioni non viene segnalato. La dashboard ricarica l’elenco ogni ora oppure quando
la apri.

Nello stesso controllo di 30 minuti il worker chiede anche al nodo stesso, in sola lettura,
lo stato di monitoraggio di Mysterium e le ultime cinque sessioni completate.
Elenca il nodo sotto **Needs fixing** (Da correggere) quando lo stato di monitoraggio è `failed`
e quando ciascuna di quelle cinque sessioni è terminata dopo circa un minuto senza aver trasportato dati. Una volta
esclusi la mancanza di `/dev/net/tun` o di `SETUID`/`SETGID`, entrambi indicano il
problema descritto nella sezione successiva.

### Router che riscrivono le porte di origine UDP { #routers-that-rewrite-udp-source-ports }

**Sintomo.** Il nodo è online, il controllo delle porte indica
`All ports [...] are reachable` e il log mostra `Method:manual Success:true`, eppure non guadagna
nulla. Ogni sessione termina dopo circa 60 secondi con 0 byte in entrambe le direzioni:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` risponde `{"status":"failed"}`,
`/node/monitoring-agent-statuses` mostra `connect_fail` senza
`tun_device_problem`, il controllo STUN del nodo registra `NATType:restricted` mentre una
riga funzionante indica `full`
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`)
e il discovery di Mysterium smette di offrire il nodo alla maggior parte degli acquirenti. La mancanza di
`SETUID`/`SETGID` o `/dev/net/tun` produce un quadro molto simile; escludila prima
con [la sezione seguente](#running-but-not-earning-monitoring-failed-quality-0).

**Causa.** Il router davanti alla macchina usa una mappatura dipendente dall’indirizzo
che si attiva dopo il traffico in entrata. Finché non è arrivato nulla su
una porta esterna P, i flussi in uscita da P conservano il loro numero. Quando un pacchetto
dall’esterno arriva a P, ogni flusso successivo in uscita da P verso un indirizzo
diverso esce con la porta di origine riscritta. Accade indipendentemente dal fatto che il
pacchetto raggiunga qualcosa: sono interessate anche le porte bloccate dal firewall dell’host.

Ogni sessione Mysterium fa esattamente questo. Prima di una sessione, il controllo delle porte del
nodo fa inviare da un server echo un pacchetto alla porta della sessione, marcandola.
Il nodo risponde poi all’acquirente da quella porta, il router
riscrive la porta di origine della risposta e il client dell’acquirente la scarta, perché
proviene da una porta che il nodo non ha mai offerto. La sessione viene stabilita, non trasporta
nemmeno un byte e va in timeout. Il traffico in entrata funziona per tutto il tempo, quindi ogni controllo che
verifica solo l’entrata va a buon fine. Un intervallo `UDP_PORTS` più ampio non aiuta: ogni sessione
marca la propria porta prima di usarla.

Alcuni di questi dispositivi (spesso un apparato in fibra dell’ISP con router integrato)
riservano anche le porte UDP in uscita a coppie: quando mappano la porta P trattengono P XOR 1
(23000 e 23001, 23002 e 23003) e un flusso successivo dalla porta partner
esce con una porta casuale. È un fenomeno reale ma secondario. Da solo riscrisse
solo una piccola percentuale di porte e quasi nessuna in un intervallo ampio.

**Conferma.** Il test decisivo consiste nell’inviare un pacchetto a una porta da
un’altra rete, poi chiedere a un server STUN pubblico quale porta vede per un flusso
in uscita dalla stessa porta. Richiede una seconda macchina fuori dalla rete domestica
(l’hotspot di un telefono, un VPS, la linea di un conoscente) e qualche minuto con il nodo
fermo, perché il nodo occupa tutte le porte in `UDP_PORTS`. CashPilotClub include un
piccolo script per la parte STUN, senza dipendenze oltre a Python 3:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Eseguilo su un host Linux con Docker Engine: Docker Desktop (macOS, Windows) mette
il proprio NAT davanti a ogni container e riscrive ogni porta indipendentemente da ciò che fa
il router.

1. Sulla macchina del nodo, scarica prima lo script e l’immagine, così non sarà necessario
   scaricare nulla mentre lo stato del router è ancora recente:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. Scegli due porte dispari in `UDP_PORTS`, ad esempio `23011` e `23021`, e ferma il
   nodo con **Stop** (Ferma) sulla dashboard di CashPilotClub. Un semplice `docker stop` non viene
   registrato come un arresto intenzionale, quindi il worker può riavviare il nodo
   durante il test. Porte dispari, perché lo script prova prima la porta dispari
   di ogni coppia: la partner pari viene dopo e l’effetto di accoppiamento
   descritto sotto può riscriverla senza alcun pacchetto dall’esterno.
3. Dalla macchina esterna, invia un pacchetto a `23021` sul tuo indirizzo pubblico
   (e niente a `23011`):
   `echo x | nc -u -w1 <your public IP> 23021`.
   `nc` non può stabilire se il pacchetto è arrivato. Per esserne certo, osservalo sulla
   macchina del nodo mentre lo invii:
   `sudo tcpdump -ni any -c 1 udp port 23021`. Se non appare nulla, il pacchetto
   è andato all’indirizzo sbagliato oppure l’inoltro non copre quella porta, e
   due porte che restituiscono entrambe `kept` non dimostrano nulla.
4. Entro un minuto, sulla macchina del nodo, esegui lo script su entrambe le coppie nella
   rete dell’host:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Riavvia il nodo con **Start** (Avvia) sulla dashboard.

Leggi solo le due porte dispari. Su un router con questa mappatura, `23021` restituisce
`REWRITTEN` e `23011` restituisce `kept`. Su un router funzionante entrambe conservano il proprio
numero. Se anche `23011` viene riscritta, ripeti i passaggi da 2 a 5 con altre due
porte dispari: inserisci la nuova porta nei comandi `nc` e `tcpdump` del passaggio 3 e
assegna a ogni `--start` del passaggio 4 il numero pari immediatamente inferiore a una delle due
porte. Fai lo stesso quando il tuo intervallo `UDP_PORTS` non contiene queste porte. Se ogni porta viene riscritta,
qualcosa riscrive tutte le porte; vedi sotto.

Eseguito senza il pacchetto in entrata, lo script rileva solo l’effetto secondario di accoppiamento.
Funziona comunque per questo, all’interno del namespace di rete del nodo con il
nodo in esecuzione:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

Su un router che accoppia anche le porte, la porta pari di ogni coppia viene riscritta:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

Su una linea funzionante ogni porta conserva il proprio numero. Quando tutte le porte
vengono riscritte, lo script lo segnala separatamente: si tratta di un NAT che
riscrive ogni porta (un NAT simmetrico, un carrier-grade NAT, una VPN o il NAT
di Docker Desktop). Il test misura solo porte senza inoltro, quindi non
stabilisce se il tuo inoltro di `UDP_PORTS` raggiunga il nodo: lo fa il controllo
delle porte del nodo stesso. Dietro un carrier-grade NAT nessun inoltro lo raggiunge; dietro una VPN
solo uno il cui provider ti inoltri porte UDP.
Lo script esce con codice
0 quando ogni coppia è stata verificata e ogni porta ha conservato il proprio numero, 1 quando una è stata
riscritta, 2 quando nessun server STUN ha risposto e 3 quando nulla è stato riscritto
ma qualche coppia non ha potuto essere verificata completamente (una porta non associabile o
senza risposta), quindi il risultato non dice nulla sull’accoppiamento; eseguilo di nuovo con
un altro `--start`. Esce con codice 4 quando `--start` e `--pairs` non producono porte
valide e 5 quando la macchina non riesce ad aprire un socket. Prova prima il server STUN di Google e poi quello di Cloudflare se
Google non risponde. Invia solo pochi pacchetti a un server STUN pubblico;
non tocca il nodo. `--start` sceglie la prima porta da verificare (predefinita 34100);
mantienila fuori da `UDP_PORTS`, le cui porte sono occupate dal nodo.

**Escludi il NAT dell’host stesso.** I pacchetti del container attraversano anche il
NAT di Docker sull’host prima di raggiungere il router. Quel NAT conserva la porta di origine
a meno che due flussi non entrino in conflitto su di essa, cosa rara, ma in quel caso ne sceglie un’altra e
lo script segnala `REWRITTEN` anche con un router corretto. La riscrittura del router
si ripete, un conflitto no, quindi esegui lo script due volte. (Il test decisivo
qui sopra viene eseguito sulla rete dell’host e non attraversa affatto il NAT di Docker.)
Per osservarlo direttamente, guarda la tabella delle connessioni dell’host entro un minuto da un’esecuzione
(come root sull’host, con lo strumento `conntrack` installato):

```bash
conntrack -L -p udp --orig-port-src 34100
```

La seconda metà della riga è la risposta come l’host si aspetta di riceverla. Quando il suo
`dport=` è ancora `34100`, l’host ha inviato il pacchetto sulla propria porta e
la riscrittura è avvenuta più avanti, sul router. Quando è diverso, il NAT dell’host
l’ha cambiata e il test non dice nulla sul router.

**Soluzione.** Un intervallo `UDP_PORTS` più ampio non aiuta con questo tipo di router (vedi
*Causa*). Ciò che funziona:

1. **Modalità bridge con un tuo router.** Metti l’apparato dell’ISP in modalità bridge (alcuni
   ISP la chiamano modalità ONT o «router off») ed esegui il NAT su un tuo router
   che conservi le porte di origine e mappi indipendentemente dall’endpoint (ciò che
   spesso viene chiamato endpoint-independent mapping o NAT «full cone»); lo fanno la maggior parte
   dei router basati su Linux e OpenWrt. Poi inoltra `UDP_PORTS` sul tuo router.
   Se l’apparato dell’ISP stesso ha un’impostazione con uno di questi nomi, attivarla
   può essere sufficiente. Costo: tutta la casa resta offline per qualche minuto
   e potrebbe essere necessario l’aiuto dell’ISP.

Tentativo senza successo: saltare il controllo delle porte del nodo. Con
`traversal = "holepunching"` nel `config-mainnet.toml` del nodo, il nodo
salta il metodo manuale e il relativo controllo delle porte e ricorre all’hole punching.
Su un nodo interessato ha funzionato per 90 minuti: ogni scambio di configurazione registrava
`Method:holepunching Success:true`, ma nessun acquirente ha mai confermato e nessuna
sessione è iniziata, mentre il monitoraggio restava fallito. I tentativi si sono interrotti dopo
la risposta di configurazione del nodo via NATS, prima di qualsiasi pacchetto tra i peer, quindi parte
della causa potrebbe essere dal lato dell’acquirente; non è ancora stata spiegata completamente. Non lo
consigliamo.

Ripeti il test decisivo dopo la modifica. Quando una porta che ha ricevuto un pacchetto in entrata
conserva il proprio numero,
il monitoraggio di Mysterium rivaluta il nodo entro poche ore, le sessioni successive
trasportano dati e la voce **Needs fixing** (Da correggere) scompare da sola.

### Indirizzo della WebUI { #webui-address }

Il nodo viene eseguito nel proprio namespace di rete sul bridge con barriera di CashPilotClub. La sua
WebUI è in ascolto su ogni indirizzo di quel namespace e il worker pubblica la
porta 4449 sugli indirizzi dell’host in `UI_ADDRESS`. Per impostazione predefinita è solo
`127.0.0.1`: nulla fuori dalla macchina può raggiungerla e CashPilotClub non
ne ha bisogno. Il worker legge saldo e totale storico del nodo dalla Tequila API del nodo stesso, all’interno del container.

Per mettere davanti un reverse proxy, aggiungi il solo indirizzo a cui il proxy si connette e
mantieni `127.0.0.1` per primo, ad esempio `127.0.0.1,172.18.0.1`:

- **Proxy in Docker sulla stessa macchina:** il gateway della rete Docker
  del proxy (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Solo i container su quella rete possono raggiungerlo. Crea quella rete prima della distribuzione del
  nodo: Docker rifiuta di pubblicare su un indirizzo che l’host non
  possiede e la distribuzione fallisce.
- **Proxy su un’altra macchina:** l’indirizzo LAN di questa macchina. Qualsiasi dispositivo sulla LAN
  potrà così raggiungere la WebUI. Una porta pubblicata attraversa l’inoltro di Docker,
  quindi una regola `INPUT` dell’host non la limita; limitala con una regola nella
  catena `DOCKER-USER` oppure mantieni il proxy sulla stessa macchina.

Mai `0.0.0.0`: pubblicherebbe la WebUI su ogni indirizzo della macchina.
La Tequila API (4050) non viene mai pubblicata; la WebUI la raggiunge dall’interno
del nodo.

Una pagina della WebUI che resta in caricamento all’infinito da un’altra macchina significa che qualcosa sul
percorso scarta silenziosamente la richiesta: NAT, un hypervisor senza inoltro di porta o
un firewall. Il browser attende fino al timeout. Controlla due cose. Primo, la porta
4449 è pubblicata sull’indirizzo che hai aperto (`docker ps` mostra le associazioni)? Se
non lo è, una normale LAN mostra subito «connection refused», ma un NAT o un
firewall intermedio lo trasforma in un’attesa infinita. Secondo, se la 4449 è
pubblicata lì, un firewall sul percorso la blocca comunque: consentila nella
catena `DOCKER-USER` oppure inoltrala sull’hypervisor. Il tunnel SSH
(`ssh -L 4449:127.0.0.1:4449 <host>`, poi visita `http://127.0.0.1:4449`)
evita entrambi i problemi.

Il pulsante **Node settings** (Impostazioni del nodo) su my.mystnodes.com rimanda all’IP locale che il nodo
segnala. Per un nodo sul bridge di CashPilotClub, normalmente è l’indirizzo interno del container,
quindi il pulsante non può aprire la WebUI. Usa invece il tunnel SSH
([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Impostalo nel modulo di distribuzione e ridistribuisci il nodo di quella macchina; ogni worker conserva
il proprio valore. Per tornare al solo loopback, inserisci `localhost`: il modulo considera
il valore precompilato `127.0.0.1` come non modificato e conserva l’indirizzo registrato per quella
macchina.

### Pagina Attività { #activity-page }

Il nodo ha un proprio namespace di rete, quindi la pagina [Activity](../activity.md)
lo legge come qualsiasi altra app di guadagno. Il traffico che il nodo inoltra per i
clienti VPN viene instradato dal kernel all’interno di quel namespace e non vi compare.

## Risoluzione dei problemi { #troubleshooting }

### «In esecuzione ma senza guadagni»: monitoraggio fallito, qualità 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Sintomo.** Il container è attivo e i suoi log sembrano normali. MystNodes ti invia un’email con
*"we're temporarily unable to track its status"* (non riusciamo temporaneamente a monitorarne lo stato). La dashboard non mostra alcun punteggio
di qualità e i guadagni restano fermi.

**Causa.** Il nodo non riesce ad attivare la sua interfaccia VPN. Ci sono due modi in cui
ciò può accadere e dall’esterno appaiono identici: il nodo continua ad avviarsi,
registrarsi e annunciarsi alla rete, ma non trasporta traffico.

1. **Nel container manca `/dev/net/tun`.** Mysterium fornisce `wireguard`
   e `dvpn` attraverso di esso.
2. **Al container mancano le capability `SETUID` e `SETGID`.** Il nodo viene eseguito
   come root e configura comunque la sua interfaccia e il firewall tramite
   `sudo ip ...` e `sudo iptables ...`. sudo cambia uid e gid durante l’operazione
   e un container avviato con `--cap-drop ALL` non può farlo senza ripristinare quelle due
   capability. Il dispositivo può essere presente e corretto e il
   nodo non riesce comunque a usarlo.

**Conferma.** Chiedi al nodo stesso. La sua Tequila API (4050) non è pubblicata
sull’host, quindi invia la richiesta dall’interno del container:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Un dispositivo mancante (causa 1) appare così:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Con il dispositivo presente e le capability mancanti (causa 2), il nodo segnala
solo `connect_fail`:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

In entrambi i casi `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` restituisce
`{"status":"failed"}`.

Poi controlla ogni causa. Entrambi i comandi vengono eseguiti entro i limiti del container stesso, quindi
falliscono esattamente quando fallisce il nodo:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

La causa 2 appare anche nel log del container, all’avvio e a ogni tentativo di
sessione:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Soluzione.** Se CashPilotClub ha distribuito il container, **ridistribuisci Mysterium dalla
dashboard** su CashPilotClub v1.36.6 o successivo, con il worker sulla stessa versione.
La dashboard elenca il nodo sotto **Needs fixing** (Da correggere) con un pulsante **Redeploy** (Ridistribuisci).
Il catalogo dichiara il dispositivo e le capability, la ridistribuzione li applica entrambi
e il volume `mysterium-data` viene riutilizzato, quindi il nodo conserva la sua identità.

Controlla prima il mount:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
Se indica `bind`, il container è stato creato o modificato fuori da CashPilotClub e una
ridistribuzione lo sposterebbe sul volume `mysterium-data`, che contiene un’identità
diversa. Per quel container usa i passaggi manuali seguenti.

Per un container creato fuori da CashPilotClub, ricrealo con il dispositivo e le
tre capability. Monta la **stessa** directory dei dati o volume usato attualmente dal container
(`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`); uno
diverso avvia una nuova identità del nodo.

```bash
docker create --name cashpilot-mysterium \
  --network cashpilot-isolated --restart no --runtime runc \
  -p 127.0.0.1:4449:4449 -p 23000-23029:23000-23029/udp \
  --cap-drop ALL --cap-add NET_ADMIN --cap-add SETUID --cap-add SETGID \
  --device /dev/net/tun \
  --security-opt no-new-privileges:true \
  -v /path/to/your/myst/data:/var/lib/mysterium-node \
  mysteriumnetwork/myst:1.39.9-alpine \
  --ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 \
  --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 \
  --udp.ports=23000:23029 \
  service --agreed-terms-and-conditions
```

Se un reverse proxy raggiunge la WebUI di questo nodo, aggiungi un `-p <address>:4449:4449` per
ogni indirizzo a cui si connette. La sorveglianza del worker copre solo i nodi distribuiti da CashPilotClub,
quindi questo container creato manualmente viene creato, non avviato, e non ha una
policy di riavvio: Docker non deve avviarlo prima che il worker abbia attivato la barriera.
Avvialo, ora e dopo ogni riavvio, solo quando è presente la regola host
della barriera (backend nftables; con quello `iptables-legacy`, verifica invece
`sudo iptables-legacy -t mangle -S CP-IN | grep -q host`):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

Questo verifica la presenza della tabella, non di ogni regola al suo interno, come fa invece
il worker. Una ridistribuzione dalla dashboard non prende in gestione questo container: dietro
il proxy del socket Docker il worker non può fermare o rimuovere un container che non ha
avviato, quindi la ridistribuzione fallisce finché non lo rimuovi personalmente. Un nodo
distribuito dal worker conserva la propria identità sul volume `mysterium-data`, quindi sarà
un nuovo nodo a meno che quel volume non contenga già i dati di questo nodo.

Verifica che abbia funzionato:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**La tua identità è al sicuro.** Risiede nella directory dei dati montata
(`/var/lib/mysterium-node/keystore/`), non nel container, quindi ricreare il
container conserva la stessa identità del nodo e la reputazione accumulata. Conferma
con `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
(la Tequila API è in ascolto solo all’interno del nodo); l’indirizzo deve essere invariato.

**Sull’host**, `/dev/net/tun` deve esistere (`ls -l /dev/net/tun`). Se non esiste,
carica il modulo con `modprobe tun`.

Il monitoraggio di MystNodes impiega un po’ di tempo per rivalutare un nodo dopo la correzione. Attendi
diverse ore prima di giudicarlo dalla dashboard invece che dal
`monitoring-agent-statuses` del nodo stesso.

> **Corretto nel catalogo.** Dichiara `/dev/net/tun` dalla v1.5.1 e le
> capability `SETUID` e `SETGID` dalla v1.36.6, quindi un container distribuito da CashPilotClub
> riceve tutto. Un container distribuito prima conserva la sua vecchia configurazione
> finché non lo ridistribuisci dalla UI.
