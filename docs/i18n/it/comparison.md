---
source_hash: b73a02822ad3
---
# Come si confronta CashPilot { #how-cashpilot-compares }

Questa pagina confronta CashPilot con gli altri progetti aperti che eseguono diverse app di reddito passivo in Docker. Abbiamo controllato ogni progetto il 2026-11-04. Abbiamo controllato di nuovo CashPilot il 2026-11-28, e IGM e InternetIncome di nuovo il 2026-12-09. Ogni cella su un altro progetto porta al file da cui proviene, a un commit fisso, così puoi verificarla tu stesso. Se una cella è sbagliata o non aggiornata, [apri una issue](https://github.com/GeiserX/CashPilot/issues).

## Progetti confrontati { #projects-compared }

| Progetto | Cosa abbiamo controllato | Stelle al 2026-11-04 | Licenza |
|---|---|---|---|
| [money4band][m4b-tree] | Release 5.0.0, commit del tag `af9d903` (2026-07-25) | 471 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | Release 3.0.0-beta.10, commit del tag `79f0193` (2026-12-04), più ciò che il README afferma sul suo binario chiuso | 238 | Proprietaria, [licenza propria v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` a `91c3389` (2026-12-07) | 257 | Nessun file LICENSE. Il [README][ii-license] permette di copiare l'originale e vieta di distribuire copie modificate |
| [CashFactory][cf-tree] | `main` a `0ff4bd0` (2025-04-08) | 410 | Il file [LICENSE][cf-license-file] è GPL-3.0, ma il [README][cf-license] vieta di distribuire copie modificate |
| [home-assistant-passive-income][ha-tree] (add-on di HA) | Release 2.0.6, `bf4b9f4` (2026-11-03) | 105 | Unlicense |
| CashPilot | Il catalogo attuale su `main`: i conteggi della sua colonna sono generati, quindi cambiano a ogni modifica del catalogo | 77 | GPL-3.0 |

money4band aveva due linee di codice quando abbiamo controllato. Il suo branch predefinito `main` (`3bfafb1`) conteneva il codice 4.x, e la release 5.0.0 era costruita da una storia separata. Da allora `main` è passato alla 5.x. È a `de001e9` (2026-11-23), tre commit dopo la release 5.1.2. Questa pagina confronta la release 5.0.0.

La UI web, la gestione della flotta e il binario di installazione di IGM sono a codice chiuso e non sono nel suo repository. Dove una cella dipende da loro, dice "il README afferma" e porta alla riga del README. Tutto il resto della colonna di IGM viene dagli script shell e dai file compose del repo.

Esclusi: [earning-machine](https://github.com/jf-m/earning-machine) e [passiveMachine](https://github.com/Xpl0itU/passiveMachine) non hanno commit dal 2024. Una ricerca su GitHub non ha trovato nient'altro di mantenuto che esegua più di un'app, solo immagini per una singola app.

## In breve { #short-version }

- **InternetIncome, money4band, IGM e, dalla v1.69.0, CashPilot possono guadagnare su molti IP tramite proxy.** I primi tre eseguono ogni app una volta per proxy, e i proxy sono la funzione principale di InternetIncome. CashPilot esegue copie aggiuntive di un servizio già distribuito su un worker, ciascuna tramite un proxy SOCKS5, HTTP CONNECT o exit node di Tailscale ([copie via proxy](proxies.md)).
- **InternetIncome avvia 25 app, IGM ne avvia 20 e il worker di CashPilot ne avvia <!-- n:docker -->30<!-- /n -->.** CashPilot segue più servizi in totale (<!-- n:live -->63<!-- /n -->) perché segue anche servizi come estensioni del browser, app desktop e GPU che non esegue. Dalla v1.64.0 può anche eseguire qualsiasi immagine che indichi come [servizio personalizzato](custom-services.md).
- **money4band e IGM riscuotono le ricompense giornaliere al posto tuo, e CashPilot no.** money4band e IGM tengono aggiornate le immagini delle app con Watchtower. In money4band, Watchtower ha il socket Docker. In IGM, passa da un socket proxy una volta che IGM Guard ce l'ha spostato, e ha il socket quando Guard è disattivato. Dalla v3.2.1 CashPilot ha un proprio controllo giornaliero, tramite il suo socket proxy. Le nuove installazioni si aggiornano da sole, e le installazioni aggiornate partono con il controllo disattivato. Salta le immagini fissate per digest. Quando una nuova build fallisce, riavvia il vecchio container, e ti avvisa se fallisce anche quello.
- **CashPilot è l'unico qui che legge i saldi dai tuoi account presso i fornitori e ne tiene uno storico.** money4band 5.0.0 mostra stime dal proprio catalogo, non dai tuoi account. Gli altri portano alla dashboard di ogni fornitore.
- **CashPilot è l'unico open source qui con una sola UI per molti server.** Il README di IGM afferma di gestire una flotta, ma quel codice è nel suo binario chiuso.
- **CashPilot (dalla v1.70.0) e IGM (dalla 3.0.0-beta.10, 2026-12-04) tengono i container delle app di guadagno fuori dalla tua LAN per impostazione predefinita, con dei limiti.** In IGM l'impostazione predefinita copre le nuove installazioni e le installazioni che non hanno ancora nessuna app di IGM. Un'installazione che esegue già app di IGM resta senza finché non attivi IGM Guard ([note di rilascio][igm-release], [codice][igm-guard-mode]). In CashPilot è attivo per le nuove installazioni e per le installazioni aggiornate senza app di guadagno sul bridge predefinito di Docker. Un'installazione aggiornata le cui app di guadagno stanno già su quel bridge le lascia lì finché non attivi l'isolamento, e una rete che indichi in `CASHPILOT_CONTAINER_NETWORK` non riceve nessuna barriera da CashPilot ([isolamento](isolation.md#modes)). Dalla 2.0.7 anche Mysterium gira dietro la barriera; un nodo distribuito fino alla 2.0.6 resta sulla rete dell'host, senza barriera, finché non lo ridistribuisci ([Mysterium dietro la barriera](mysterium-fence.md)).

## Fianco a fianco { #side-by-side }

La colonna di CashPilot descrive il catalogo attuale su `main`, non una release: i suoi conteggi sono generati dal catalogo, quindi tra una release e l'altra possono descrivere codice non ancora rilasciato. Ogni sua cella è breve, e le [note sotto la tabella](#cashpilot-notes) contengono i dettagli e i link al codice. Le altre colonne descrivono i commit della tabella qui sopra.

| | CashPilot | money4band 5.0.0 | IGM | InternetIncome | CashFactory | Add-on di HA |
|---|---|---|---|---|---|---|
| App che può avviare (vedi [come abbiamo contato](#how-we-counted)) | <!-- n:docker -->30<!-- /n --> eseguite dal worker, più [immagini personalizzate](custom-services.md); <!-- n:live -->63<!-- /n --> seguite in totale | 15 ([catalogo][m4b-catalog]). Il README dice 35, che [include][m4b-readme-35] app della community e app abbandonate | 20 ([apps.json][igm-apps]) | 25 ([script][ii-script]) | 11 ([file compose][cf-compose]) | 10 ([cartelle degli add-on][ha-tree]) |
| Come si installa | Docker Compose: una UI, più un worker su ogni server ([flotta](fleet.md)) | CLI Python o un binario precompilato che scrive un file compose ([release][m4b-tree]) | Installatore `curl \| sh` ([README][igm-install]) che scarica un binario chiuso, verificato solo con un file SHA256SUMS della stessa release ([installatore][igm-installer-sums]) | Un solo script bash di 1.788 righe che chiama `sudo docker run` ([script][ii-script]) | Un file compose statico più `setup.sh` eseguito con sudo ([setup][cf-setup]) | Un repository di add-on di Home Assistant; richiede Home Assistant OS o Supervised |
| Molti server, una sola vista | Sì ([flotta](fleet.md)) | No, uno stack per dispositivo | Il README afferma di sì, nel binario chiuso ([README][igm-features]) | No | No | No |
| Molti proxy o IP | Sì, tramite proxy SOCKS5, HTTP CONNECT o exit node di Tailscale ([copie via proxy](proxies.md), [note](#cashpilot-notes)) | Sì ([README][m4b-features], [codice][m4b-multiproxy]) | Sì ([README][igm-features], [compose][igm-proxy]) | Sì, è la sua funzione principale ([README][ii-readme-top]) | No | No |
| Guadagni | <!-- n:collectors -->21<!-- /n --> collettori leggono i saldi dai tuoi account presso i fornitori e ne tengono uno storico | Stime da intervalli del catalogo, non dati degli account ([codice][m4b-earnings]) | Nessuno trovato negli script | Nessuno | Nessuno | Nessuno |
| Pagamenti | Propone un pagamento quando un saldo scende, e lo registra quando confermi ([schema][cp-payouts]) | Nessuno | Nessuno | Nessuno | Nessuno | Nessuno |
| Riscossione delle ricompense giornaliere | No | Sì, con sidecar ([README][m4b-features]) | Sì ([README][igm-features], [compose][igm-sidecars]) | No | No | No |
| Credenziali a riposo | Cifrate (Fernet) nel database della UI. Dalla v3.1.0 la chiave può stare fuori dalla cartella dei dati, come secret di Docker o da un gestore di segreti ([note](#cashpilot-notes)) | Cifrate (Fernet); il file della chiave sta nella directory dei dati ([codice][m4b-crypto]) | Cifrate (AES-256 con openssl); il file della chiave sta accanto al vault ([codice][igm-encryptor]) | In chiaro in `properties.conf`; alcune password vengono passate come argomenti di `docker run` ([script][ii-password-arg]) | In chiaro in `.env` ([file][cf-env]) | Opzioni dell'add-on, salvate dal Supervisor in `/data/options.json` ([documentazione di HA][ha-options]) |
| Impostazioni dei container delle app di guadagno | Capability rimosse, tranne quelle concesse dal catalogo; `no-new-privileges`, un limite di pid; privilegiati rifiutati ([note](#cashpilot-notes)) | `no-new-privileges` su ogni servizio non privilegiato ([codice][m4b-nnp]); il container del proxy è privilegiato con `NET_ADMIN` ([template][m4b-tun]) | Niente impostato sui servizi delle app; Mysterium riceve `NET_ADMIN` ([compose][igm-hosting-myst]); il container del proxy riceve `NET_ADMIN`, con `no-new-privileges` e un limite di pid ([compose][igm-proxy]) | Ebesucher gira con `seccomp=unconfined` ([script][ii-seccomp]); i container dei proxy e Mysterium ricevono `NET_ADMIN` | Niente impostato | Nessun add-on chiede modalità privilegiata, rete dell'host o accesso all'API di Docker ([configurazione di esempio][ha-config]) |
| Socket Docker montato in | Il socket proxy, che filtra ogni chiamata, e un container di migrazione monouso ([note](#cashpilot-notes)) | Watchtower ([template][m4b-watchtower]) | Con IGM Guard attivo, l'impostazione predefinita per le nuove installazioni: un socket proxy (sockguard) su una rete interna, che Watchtower chiama ([compose][igm-sockguard]). Se quel passaggio fallisce, IGM lo segnala e Watchtower mantiene il socket grezzo ([codice][igm-guard-switch]). Con Guard disattivato: Watchtower, con il socket grezzo ([compose][igm-watchtower-raw]). Il filesystem root di Watchtower è in sola lettura e imposta `no-new-privileges` ([compose][igm-watchtower]) | Quattro container di supporto per i riavvii ([script][ii-sock-helper]) e Watchtower ([script][ii-watchtower]) | Portainer, pubblicato sulle porte 8000, 9000 e 9443 su tutte le interfacce ([compose][cf-portainer]), e due Watchtower ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | Nessuno |
| Tag delle immagini | <!-- n:pinned -->30<!-- /n --> delle <!-- n:docker -->30<!-- /n --> immagini delle app di guadagno fissate a una versione o a un digest; le altre sono mobili | Tutte le 15 immagini delle app usano `:latest` ([esempio][m4b-image]); container del proxy fissato alla v2.6.0, Watchtower a `:1` | Per lo più nessun tag, quindi Docker usa `latest` ([compose][igm-hosting]). Alcune app ricevono un tag da `apps.json`, come `:alpine` di EarnApp su ogni piattaforma e i tag ARM di Traffmonetizer ([app][igm-apps]) | Per lo più `:latest` ([esempio][ii-seccomp]); EarnApp `:lite`, Honeygain fissato alla 0.6.6 quando passa da proxy su amd64 ([script][ii-honeygain]), tag per architettura di Traffmonetizer su ARM; Watchtower `:nightly` | `:latest` o nessun tag, tranne EarnApp `:lite` ([compose][cf-compose]) | Una versione per add-on, aggiornata da un job di CI giornaliero ([workflow][ha-bump], [esempio][ha-dockerfile]) |
| Aggiornamenti delle immagini delle app | Dalla v3.2.1, un controllo giornaliero che imposti per flotta, macchina o app: disattivato, solo notifica o aggiornamento automatico. Le nuove installazioni partono con l'aggiornamento automatico, quelle aggiornate con disattivato. Le immagini fissate per digest vengono saltate. Un nuovo container che fallisce entro 2 minuti viene sostituito da quello vecchio, e ti viene detto se quello vecchio non si avvia ([aggiornamenti delle immagini](image-updates.md), [codice][cp-image-updates]) | Watchtower ([template][m4b-watchtower]) | Watchtower ogni 4 ore ([compose][igm-watchtower]) | Watchtower una volta al giorno, se lo attivi ([script][ii-watchtower]) | Due Watchtower, ciascuno limitato a un'app, PacketStream ([compose][cf-watchtower-ps]) ed EarnFM ([compose][cf-watchtower-efm]); le altre 9 app non vengono aggiornate | Gli aggiornamenti degli add-on di Home Assistant |
| Isolamento dalla LAN | Attivo per impostazione predefinita per le nuove installazioni ([isolamento](isolation.md#lan-isolation-by-default), [note](#cashpilot-notes)) | Sottorete bridge propria ([config][m4b-subnet]), che non blocca la LAN | IGM Guard, attivo per impostazione predefinita per le nuove installazioni dalla 3.0.0-beta.10. Una tabella del firewall scarta gli intervalli privati, l'intervallo della tailnet, i metadati link-local e il traffico verso l'host ([codice][igm-guard]). Un'installazione che esegue già app di IGM resta senza finché non lo attivi ([codice][igm-guard-mode], [note di rilascio][igm-release]) | Nessuno trovato | Nessuno trovato | Nessuno trovato |
| ARM | UI e worker arm64, con un controllo della piattaforma prima di ogni distribuzione ([ARM](arm.md)) | Binari arm64 e armv7 ([release][m4b-release]) | Il README afferma amd64 e arm64, arm32 con limiti, e configura QEMU ([README][igm-arch]) | Richiede l'emulazione binfmt per le immagini solo amd64 ([README][ii-arm]) | Il README dice che non funziona su un Raspberry Pi ([README][cf-raspberry]) | Per add-on; ProxyRack è solo amd64 ([config][ha-proxyrack]) |
| UI | UI web, più client Desktop, Android, MCP e Home Assistant | CLI, menu e una dashboard web locale collegata a 127.0.0.1 per impostazione predefinita ([codice][m4b-bind]) | CLI, menu e, secondo il README, una UI web sulla porta 4747 raggiungibile dalla LAN ([README][igm-webui]) | Nessuna, è uno script | Una pagina di segnalibri sulla porta 80 più Portainer ([README][cf-ui]) | Il pannello degli add-on di Home Assistant |
| Ultima release | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20. Questa pagina confronta la 5.0.0 | 3.0.0-beta.10, 2026-12-04 | Nessuna release con versione | v1.10, 2024-07-17 | 2.0.10, 2026-11-17. Questa pagina confronta la 2.0.6 |
| Chiamate in uscita oltre alle app | Controllo degli aggiornamenti, rilevamento dell'IP pubblico, tassi di cambio e saldi on-chain; font e Chart.js da CDN ([note](#cashpilot-notes)) | Release di GitHub, per il suo controllo degli aggiornamenti ([codice][m4b-updater]); Docker Hub e ghcr.io, per controllare i tag delle immagini ([codice][m4b-registry]); quando esegui il controllo dell'IP, `api.ipify.org`, `ifconfig.me` o `icanhazip.com` per il tuo IP pubblico e `ip-api.com` su HTTP semplice per i punteggi degli IP ([codice][m4b-ipscore]) | Release di GitHub ([codice][igm-version]); `api.ipify.org`, `ifconfig.me` o `icanhazip.com` per il tuo IP pubblico ([codice][igm-ifconfig]); `ip-api.com` su HTTP semplice per i punteggi degli IP ([codice][igm-ipscore]). Il binario chiuso non è stato controllato | Nessuna trovata | Nessuna trovata | Nessuna trovata |

### Note sulla colonna di CashPilot { #cashpilot-notes }

- **Molti proxy o IP.** Dalla v1.69.0 CashPilot esegue copie aggiuntive di un servizio già distribuito su un worker, ciascuna tramite il proprio proxy. SOCKS5 e HTTP CONNECT trasportano solo TCP: il tunnel fa uscire solo TCP verso la porta del proxy, quindi i relay UDP di SOCKS5 vengono scartati. Un exit node di Tailscale trasporta anche UDP. L'app di guadagno condivide il namespace di rete di un container tunnel ([codice][cp-proxy-deploy]). Quel namespace fa uscire solo il loopback, il tunnel e la connessione del tunnel stesso al proxy: TCP verso il suo indirizzo e la sua porta, o i pacchetti marcati di tailscaled ([firewall del tunnel][cp-tunnel-fw]). Dalla v3.2.1, una copia che ha `NET_ADMIN`, `NET_RAW` o `/dev/net/tun` riceve un namespace tutto suo su una rete interna, la cui unica via d'uscita è un gate. Il gate applica quelle regole nel proprio namespace, fuori dalla portata della copia ([tunnel isolati](proxies.md#copies-that-need-net_admin-or-net_raw)). Così un proxy morto ferma l'app di guadagno invece di far trapelare il suo traffico ([come funziona](proxies.md#how-it-works)). Un servizio non può girare tramite un proxy quando richiede la rete dell'host, porte pubblicate, una GPU, un dispositivo dell'host diverso da `/dev/net/tun`, o `SYS_ADMIN`, o quando i suoi termini vietano i proxy o i container. Inoltre una copia non può condividere una cartella dell'host con l'originale. Dalla v3.2.1, `NET_ADMIN`, `NET_RAW` e `/dev/net/tun` girano dopo che il proprietario spunta ciascuno; prima, ciascuno veniva rifiutato. Un servizio i cui termini possono sospendere l'account (Honeygain) prima girava, e ora richiede anch'esso una spunta. Quindi dalla v3.2.1 <!-- n:noproxy -->14<!-- /n --> delle <!-- n:docker -->30<!-- /n --> app di guadagno guadagnano solo dall'IP del server stesso ([cosa non può](proxies.md#what-cannot-run-through-a-proxy)).
- **Guadagni.** Alcuni collettori richiedono un cookie o un token copiato dal tuo browser, e alcuni di questi scadono. La guida di ogni servizio dice quali.
- **Credenziali a riposo.** Per impostazione predefinita la UI tiene il file della chiave di cifratura nello stesso volume dei dati del database ([codice][cp-fernet]). Dalla v3.1.0, `CASHPILOT_ENCRYPTION_KEY_FILE` sposta la chiave fuori da quel volume, per esempio in un secret di Docker o in un gestore di segreti. La UI allora si rifiuta di avviarsi con una chiave che non decifra nessuna delle credenziali salvate ([guida](encryption-key.md)). Le credenziali delle app di guadagno arrivano a ogni worker come variabili d'ambiente del container, quindi per impostazione predefinita sono in chiaro nella configurazione Docker di quel worker (`docker inspect`). Dalla v3.1.0, con `CASHPILOT_EARNER_SECRETS=file`, il worker tiene le password della maggior parte delle app di guadagno del catalogo fuori da quella configurazione ([guida](earner-secrets.md)).
- **Impostazioni dei container delle app di guadagno.** Il worker rimuove tutte le capability, poi riaggiunge quelle che il catalogo elenca per il servizio. Imposta `no-new-privileges` e un limite di pid, e rifiuta i container privilegiati ([codice][cp-hardening], [codice][cp-privileged], [impostazioni di sicurezza predefinite](security-defaults.md)). Mysterium gira nel proprio namespace di rete sul bridge con la barriera, con `NET_ADMIN`, `SETUID` e `SETGID`, su un'immagine fissata per digest ([catalogo][cp-myst]). Un runtime gVisor opzionale può aggiungere un kernel in spazio utente ([runtime](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **Socket Docker.** Dalla v1.71.0 il worker non ha il socket. Lo tiene il socket proxy: sockguard 3.0.0, fissato per digest ([compose][cp-sock]). Il controllo è il suo filtraggio. Il suo mount `:ro` non lo è, perché un bind in sola lettura di un socket Unix consente comunque l'intera API di Docker. Il worker riceve una copia filtrata che rifiuta i container privilegiati, i bind di `/` o del socket, e le capability o i dispositivi fuori da quelli del catalogo ([socket proxy](security-defaults.md#docker-socket-proxy)). Anche il container monouso `cashpilot-migrate` monta il socket. Dà l'etichetta di proprietario ai volumi e alla rete della barriera che le release precedenti hanno creato, e ricrea i loro container su di essi, così che l'isolamento per proprietario del proxy li copra. Termina prima che il proxy si avvii ([compose][cp-migrate]). Un'app di guadagno non riceve mai il socket ([codice][cp-mounts]). Da sockguard 2.4.10 il proxy fa il bind di un percorso dell'host elencato solo così com'è, quindi un link simbolico piazzato in una cartella consentita non porta da nessuna parte. Il proxy non è ancora un confine di root in ogni configurazione: quando un percorso elencato sta dentro un altro, contando `CASHPILOT_COMPOSE_DIR` come elencato (un percorso dentro la cartella compose, o un percorso che la contiene), un worker compromesso può sostituire quello interno con un link simbolico tramite un container che fa il bind di quello esterno, e raggiungere la `/` dell'host con un secondo ([dettagli](security-defaults.md#docker-socket-proxy)). La scheda di TrueNAS, e un worker Unraid installato prima del template con il proxy, montano ancora il socket grezzo nel worker ([app store](app-stores.md)).
- **Isolamento dalla LAN.** Attivo per impostazione predefinita dalla v1.70.0, per le nuove installazioni e per le installazioni aggiornate senza app di guadagno sul bridge predefinito di Docker. Il worker mette le app di guadagno su un bridge proprio e scrive una tabella del firewall per quel bridge ([codice][cp-fence]). La tabella scarta gli intervalli privati, l'intervallo della tailnet, i metadati del cloud, le sottoreti connesse dell'host e l'host stesso. Con il rilevamento dell'IP pubblico attivo, scarta anche l'IP pubblico di casa ([isolamento](isolation.md#lan-isolation-by-default)). Un'installazione aggiornata le cui app di guadagno stanno già sul bridge predefinito resta lì finché non premi **Turn on isolation** (Attiva l'isolamento). `CASHPILOT_ISOLATION=off` lo disattiva. Con `CASHPILOT_CONTAINER_NETWORK` impostato, CashPilot non scrive nessuna barriera per quella rete, e le regole del firewall sono compito tuo. Su Podman non c'è barriera, e la pagina della flotta lo dice ([modalità](isolation.md#modes), [codice][cp-fence-mode]). Dalla 2.0.7 anche Mysterium ha la barriera. Un nodo distribuito fino alla 2.0.6 resta sulla rete dell'host finché non lo ridistribuisci ([Mysterium dietro la barriera](mysterium-fence.md)). Un controllo mostra cosa possono raggiungere le app di guadagno ([controllo](isolation-check.md)).
- **Chiamate in uscita.** Oltre alle app stesse, CashPilot chiama:
    - le release di GitHub, una volta al giorno, per il suo controllo degli aggiornamenti (`CASHPILOT_UPDATE_CHECK=off` le ferma, [codice][cp-update]).
    - `api.ipify.org`, `ifconfig.me` o `icanhazip.com` una volta all'ora da ogni worker, per il suo IP pubblico (`CASHPILOT_EGRESS_DETECT=off` le ferma, [codice][cp-egress]).
    - CoinGecko e Frankfurter, per i tassi di cambio ([codice][cp-rates]).
    - mempool.space, api.kaspa.org e nodi RPC pubblici di Ethereum, Ethereum Classic, Polygon e Solana, per i [saldi on-chain](onchain.md).
    - iptoasn.com, per la tabella dei nomi di rete di CashPilot, al massimo una volta a settimana e solo mentre un worker ha l'[attività](activity.md#network-names-and-countries) attiva ([codice][cp-ipgeo]).
    - ogni fornitore, per i collettori.

    Il browser carica Google Fonts ([template][cp-cdn]) e Chart.js da jsDelivr ([template][cp-chartjs]).

Nessuno dei progetti invia telemetria d'uso nel codice che abbiamo letto. Il binario chiuso di IGM non si è potuto leggere.

Ogni progetto qui passa le credenziali delle app ai container come variabili d'ambiente, e InternetIncome ne passa alcune anche come argomenti dei comandi, quindi sull'host che esegue le app sono in chiaro nella configurazione dei container di Docker (`Env` e `Args` in `docker inspect`), leggibili da chiunque abbia accesso a Docker. Dalla v3.1.0 CashPilot può, in via facoltativa, tenere le password della maggior parte delle app di guadagno del catalogo fuori da quella configurazione (vedi le note su CashPilot). La riga "Credenziali a riposo" descrive solo la copia salvata.

## Come abbiamo contato { #how-we-counted }

- **CashPilot.** I servizi del catalogo con stato active o beta e un'immagine Docker, senza contare il calcolo su GPU e i pool di mining. Il numero in questa pagina viene da `scripts/generate_readme_tables.py`, e la CI fallisce se si discosta.
- **money4band 5.0.0.** Un file JSON per app in `config/catalog/supported/`: 15. Le "35 app" del README contano anche il catalogo della community, che è disattivato per impostazione predefinita ([config][m4b-community]), app senza immagine Docker e app abbandonate.
- **IGM.** Voci in `apps.json`: 20, tutte attive. Il container del proxy, Watchtower e i sidecar di riscossione non sono contati.
- **InternetIncome.** Ogni blocco di commento `# Starting ... container` in `internetIncome.sh`, a parte i blocchi del proxy e di Watchtower: 26. I blocchi Chrome e Firefox di Ebesucher sono un'unica app, e lo stesso vale per EarnFM ed EarnFM Fleetshare, che usano lo stesso account EarnFM. Il blocco delle estensioni Depin avvia Grass e Gradient ([script][ii-depin]), due app. Totale 25. La tabella del README elenca 30 app, alcune solo con un link di registrazione.
- **CashFactory.** Servizi di guadagno in `docker-compose.yml`: 11. Portainer, il server web e i due Watchtower non sono contati. Un servizio è commentato.
- **Add-on di HA.** Cartelle di add-on con un file di configurazione: 10.

Non abbiamo controllato se ogni app di ogni elenco paga ancora.

[m4b-tree]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28
[m4b-release]: https://github.com/MRColorR/money4band/releases/tag/5.0.0
[m4b-catalog]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported
[m4b-readme-35]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L114-L116
[m4b-features]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L98-L102
[m4b-multiproxy]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/multiproxy.py
[m4b-earnings]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/apps/earnings.py#L36-L48
[m4b-crypto]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/core/crypto.py#L20-L22
[m4b-nnp]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/compose_builder.py#L459-L462
[m4b-tun]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L54-L67
[m4b-watchtower]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L78-L97
[m4b-image]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported/HONEYGAIN.json
[m4b-subnet]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L362
[m4b-community]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L375-L381
[m4b-bind]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/api/server.py#L613-L624
[m4b-updater]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/updater.py#L165-L168
[m4b-registry]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/checker.py#L15-L16
[m4b-ipscore]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/ip_scorer.py#L24-L30

[igm-tree]: https://github.com/XternA/income-generator/tree/79f019398b3c5aceecd9a4c00431a21986f7a7e5
[igm-license]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/LICENSE
[igm-apps]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/apps.json
[igm-features]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L28-L37
[igm-install]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L49
[igm-webui]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L79
[igm-arch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L126-L132
[igm-installer-sums]: https://github.com/XternA/income-generator/blob/662225aa9ca009a991d1c6247a369ef20adc6850/install.sh#L291-L302
[igm-proxy]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.proxy.yml#L1-L48
[igm-sidecars]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.service.yml
[igm-hosting]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml
[igm-hosting-myst]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L105-L116
[igm-watchtower]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L1-L40
[igm-encryptor]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/encryptor.sh#L15-L22
[igm-version]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/version.sh#L8
[igm-ifconfig]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/network.sh#L8-L15
[igm-release]: https://github.com/XternA/income-generator/releases/tag/3.0.0-beta.10
[igm-sockguard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L41-L73
[igm-watchtower-raw]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.watchtower-raw.yml
[igm-guard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L149-L185
[igm-guard-mode]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L289-L307
[igm-guard-switch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L404-L410
[igm-ipscore]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/ip/ip-score.sh#L94-L97

[ii-tree]: https://github.com/engageub/InternetIncome/tree/91c33890e8c93899e16f9e6bf82e75d9ff42a89b
[ii-license]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L142-L145
[ii-readme-top]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L1-L6
[ii-arm]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L81-L85
[ii-script]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh
[ii-sock-helper]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L538
[ii-seccomp]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L562
[ii-password-arg]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1056
[ii-depin]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1068-L1080
[ii-honeygain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1095-L1100
[ii-watchtower]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1439-L1445

[cf-tree]: https://github.com/OlivierGaland/CashFactory/tree/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94
[cf-license-file]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/LICENSE
[cf-license]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L50-L53
[cf-raspberry]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L61
[cf-ui]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L46-L47
[cf-compose]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml
[cf-portainer]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L28-L36
[cf-watchtower-ps]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L131-L145
[cf-watchtower-efm]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L254-L268
[cf-env]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/.env#L25-L26
[cf-setup]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/setup.sh#L12

[ha-tree]: https://github.com/bvlinsky/home-assistant-passive-income/tree/bf4b9f4558a06fef28154cde51d2aff087713b0e
[ha-config]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/config.yaml
[ha-proxyrack]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/proxyrack/config.yaml
[ha-dockerfile]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/Dockerfile#L1
[ha-bump]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/.github/workflows/update-addon-versions.yml#L5
[ha-options]: https://developers.home-assistant.io/docs/add-ons/configuration#options--schema

[cp-payouts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L541-L557
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L51
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/orchestrator.py#L1534-L1541
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1977-L1978
[cp-mounts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1586-L1631
[cp-myst]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/services/bandwidth/mysterium.yml#L25-L27
[cp-sock]: https://github.com/GeiserX/CashPilot/blob/4e205e8f02b812ee9dc2d72e4b3f5622f2d4322b/docker-compose.yml#L146-L205
[cp-update]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/update_check.py#L46-L56
[cp-rates]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/exchange_rates.py#L125-L145
[cp-egress]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L373-L380
[cp-cdn]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/templates/base.html#L12-L16
[cp-chartjs]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/templates/base.html#L292
[cp-proxy-deploy]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/proxy_tunnel.py#L1145
[cp-tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/tunnel/cp-tunnel#L1-L27
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L103-L125
[cp-fence-mode]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L29-L52
[cp-ipgeo]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/ipgeo.py#L1-L40
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-migrate]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/docker-compose.yml#L91-L101
