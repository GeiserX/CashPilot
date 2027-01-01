---
source_hash: db2bae11fa9c
---
# Hoe CashPilotClub zich verhoudt tot andere projecten { #how-cashpilot-compares }

Deze pagina vergelijkt CashPilotClub met de andere open projecten die meerdere apps voor passief inkomen in Docker draaien. We hebben elk project op 2026-12-09 gecontroleerd: de nieuwste commit en release, de sterren en de dode aanbieders die het nog start. We hebben die dag ook elke cel van IGM en CashFactory opnieuw gelezen. De kolommen van money4band en de HA-add-ons beschrijven de hieronder genoemde releases, die we op 2026-11-04 hebben gelezen. De kolom van CashPilotClub hebben we op 2026-11-28 gelezen, en die van InternetIncome op 2026-12-09. Elke cel over een ander project linkt naar het bestand waar ze vandaan komt, op een vaste commit, zodat je het zelf kunt nagaan. Klopt een cel niet of is ze verouderd, [open dan een issue](https://github.com/GeiserX/CashPilot/issues).

## Vergeleken projecten { #projects-compared }

| Project | Wat we controleerden | Sterren op 2026-12-09 | Licentie |
|---|---|---|---|
| [money4band][m4b-tree] | Release 5.0.0, tag-commit `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | Release 3.0.0-beta.10, tag-commit `79f0193` (2026-12-04), plus wat de README beweert over zijn gesloten binary | 245 | Propriëtair, [eigen licentie v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` op `91c3389` (2026-12-07) | 259 | Geen LICENSE-bestand. De [README][ii-license] staat kopiëren van het origineel toe en verbiedt het verspreiden van aangepaste kopieën |
| [CashFactory][cf-tree] | `main` op `0ff4bd0` (2025-04-08) | 410 | Het bestand [LICENSE][cf-license-file] is GPL-3.0, maar de [README][cf-license] verbiedt het verspreiden van aangepaste kopieën |
| [home-assistant-passive-income][ha-tree] (HA-add-ons) | Release 2.0.6, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | De huidige catalogus op `main`: de aantallen in zijn kolom worden gegenereerd, dus ze veranderen mee met elke wijziging in de catalogus | 91 | GPL-3.0 |

money4band had twee codelijnen toen we het controleerden. Zijn standaardbranch `main` (`3bfafb1`) bevatte de 4.x-code, en release 5.0.0 was gebouwd vanuit een aparte geschiedenis. Sindsdien is `main` overgestapt op 5.x. Het staat op `de001e9` (2026-11-23), drie commits na release 5.1.2. Deze pagina vergelijkt release 5.0.0.

De web-UI, het vlootbeheer en de installatiebinary van IGM zijn gesloten broncode en staan niet in zijn repository. Waar een cel daarvan afhangt, staat er "README beweert" en linkt ze naar de regel in de README. Al het andere in de kolom van IGM komt uit de shellscripts en compose-bestanden in de repo.

Weggelaten: [earning-machine](https://github.com/jf-m/earning-machine) en [passiveMachine](https://github.com/Xpl0itU/passiveMachine) hebben sinds 2024 geen commits meer gehad. Een zoekopdracht op GitHub vond niets anders dat wordt onderhouden en meer dan één app draait, alleen images voor één app.

## Kort samengevat { #short-version }

- **InternetIncome, money4band, IGM en, sinds v1.69.0, CashPilotClub kunnen via proxy's op veel IP-adressen verdienen.** De eerste drie draaien elke app één keer per proxy, en proxy's zijn de hoofdfunctie van InternetIncome. CashPilotClub draait extra kopieën van een dienst die al op een worker is uitgerold, elk via een SOCKS5-, HTTP CONNECT- of Tailscale-exit-node-proxy ([proxy-kopieën](proxies.md)).
- **InternetIncome start 25 apps, IGM start er 20 en de worker van CashPilotClub start er <!-- n:docker -->31<!-- /n -->.** CashPilotClub volgt in totaal meer diensten (<!-- n:live -->63<!-- /n -->) omdat het ook browserextensies, desktop- en GPU-diensten volgt die het niet draait. Sinds v1.64.0 kan het ook elke image draaien die je noemt, als [eigen dienst](custom-services.md).
- **money4band en IGM claimen dagelijkse beloningen voor je, en CashPilotClub niet.** money4band en IGM houden app-images actueel met Watchtower. In money4band houdt Watchtower de Docker-socket vast. In IGM loopt het via een socket-proxy zodra IGM Guard het heeft omgezet, en houdt het de socket vast wanneer Guard uit staat. Sinds v3.2.1 heeft CashPilotClub een eigen dagelijkse controle, via zijn socket-proxy. Nieuwe installaties werken zichzelf bij, en bijgewerkte installaties beginnen met de controle uit. Het slaat images over die op digest zijn gepind. Als een nieuwe build faalt, start het de oude container opnieuw, en laat het je weten als ook dat mislukt.
- **CashPilotClub is hier de enige die saldi uit je accounts bij de aanbieders leest en een geschiedenis bijhoudt.** money4band 5.0.0 toont schattingen uit zijn eigen catalogus, niet uit je accounts. De andere linken naar het dashboard van elke aanbieder.
- **CashPilotClub is hier de enige opensourceoplossing met één UI voor veel servers.** De README van IGM beweert vlootbeheer, maar die code zit in zijn gesloten binary.
- **CashPilotClub (sinds v1.70.0) en IGM (sinds 3.0.0-beta.10, 2026-12-04) houden containers van verdien-apps standaard van je LAN af, met beperkingen.** In IGM geldt de standaard voor nieuwe installaties en voor installaties die nog geen IGM-app hebben. Bij een installatie die al IGM-apps draait, blijft het uit tot je IGM Guard aanzet ([release-opmerkingen][igm-release], [code][igm-guard-mode]). In CashPilotClub staat het aan voor nieuwe installaties en voor bijgewerkte installaties zonder verdien-app op de standaardbridge van Docker. Een bijgewerkte installatie waarvan de verdien-apps al op die bridge staan, houdt ze daar tot je isolatie aanzet, en een netwerk dat je in `CASHPILOT_CONTAINER_NETWORK` noemt, krijgt geen afscherming van CashPilotClub ([isolatie](isolation.md#modes)). Sinds 2.0.7 draait Mysterium ook achter de afscherming; een node die tot en met 2.0.6 is uitgerold, blijft zonder afscherming op het netwerk van de host tot je hem opnieuw uitrolt ([Mysterium achter de afscherming](mysterium-fence.md)).
- **Elk ander project hier start nog steeds IPRoyal Pawns, dat in 2026 stopte met het delen van bandbreedte ([Pawns][pawns-end]).** IGM biedt nog 5 dode aanbieders aan, InternetIncome 4, money4band 5.0.0 3 (1 in 5.1.2), CashFactory 2 en de HA-add-ons 1 ([rij hieronder](#side-by-side)). CashPilotClub houdt een onderhouden catalogus bij: het verbergt elke aanbieder die het als dood markeert en weigert die uit te rollen. [Stopgezette diensten](discontinued-services.md) geeft voor de meeste ervan de reden. Een wekelijkse controle zoekt naar links van aanbieders die niet meer werken ([workflow][cp-liveness]).

## Naast elkaar { #side-by-side }

De kolom van CashPilotClub beschrijft de huidige catalogus op `main`, geen release: de aantallen ervan worden uit de catalogus gegenereerd, dus tussen releases door kunnen ze code beschrijven die nog niet is uitgebracht. Elke cel ervan is kort, en de [opmerkingen onder de tabel](#cashpilot-notes) bevatten de details en de links naar de code. De andere kolommen beschrijven de commits in de tabel hierboven.

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | HA-add-ons |
|---|---|---|---|---|---|---|
| Apps die het kan starten (zie [hoe we telden](#how-we-counted)) | <!-- n:docker -->31<!-- /n --> gedraaid door de worker, plus [eigen images](custom-services.md); <!-- n:live -->63<!-- /n --> gevolgd in totaal | 15 ([catalogus][m4b-catalog]). De README zegt 35, wat [ook][m4b-readme-35] community-apps en geschrapte apps omvat | 20 ([apps.json][igm-apps]) | 25 ([script][ii-script]) | 11 ([compose-bestand][cf-compose]) | 10 ([add-on-mappen][ha-tree]) |
| Dode aanbieders die het nog start (zie [hoe we telden](#how-we-counted)) | Geen. Een aanbieder die als dood, defect of geschrapt is gemarkeerd, wordt verborgen en bij het uitrollen geweigerd ([code][cp-undeployable]) | 3 van de 15: IPRoyal Pawns, BearShare en PacketShare ([catalogus][m4b-catalog]). Release 5.1.2 schrapte BearShare en PacketShare en start Pawns nog steeds ([5.1.2][m4b-512-pawns]) | 5 van de 20 in `apps.json`: Pawns, Peer2Profit, SpeedShare, GagaNode en WizardGain ([apps][igm-apps]). Zijn compose-bestanden definiëren ook nog BearShare en PacketShare, 7 in totaal ([compose][igm-bearshare], [compose][igm-packetshare]) | 4 van de 25: Pawns, PacketShare, Peer2Profit en WizardGain ([script][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain]). Zijn Depin-blok logt ook in bij Gradient, waarvan de nodebeloningen in augustus 2025 stopten ([script][ii-depin]) | 2 van de 11: Pawns en Peer2Profit ([compose][cf-dead]) | 1 van de 10: Pawns ([add-on][ha-pawns]) |
| Hoe je het installeert | Docker Compose: één UI, plus een worker op elke server ([vloot](fleet.md)) | Python-CLI of een kant-en-klare binary die een compose-bestand schrijft ([release][m4b-tree]) | Installer via `curl \| sh` ([README][igm-install]) die een gesloten binary downloadt, alleen gecontroleerd tegen een SHA256SUMS-bestand uit dezelfde release ([installer][igm-installer-sums]) | Eén bashscript van 1.788 regels dat `sudo docker run` aanroept ([script][ii-script]) | Een statisch compose-bestand plus `setup.sh`, uitgevoerd met sudo ([setup][cf-setup]) | Een Home Assistant-add-on-repository; vereist Home Assistant OS of Supervised |
| Veel servers, één overzicht | Ja ([vloot](fleet.md)) | Nee, één stack per apparaat | README beweert ja, in de gesloten binary ([README][igm-features]) | Nee | Nee | Nee |
| Veel proxy's of IP-adressen | Ja, via SOCKS5-, HTTP CONNECT- of Tailscale-exit-node-proxy's ([proxy-kopieën](proxies.md), [opmerkingen](#cashpilot-notes)) | Ja ([README][m4b-features], [code][m4b-multiproxy]) | Ja ([README][igm-features], [compose][igm-proxy]) | Ja, zijn hoofdfunctie ([README][ii-readme-top]) | Nee | Nee |
| Inkomsten | <!-- n:collectors -->21<!-- /n --> collectors lezen saldi uit je accounts bij de aanbieders en houden een geschiedenis bij | Schattingen uit bereiken in de catalogus, geen accountgegevens ([code][m4b-earnings]) | Niets gevonden in de scripts | Geen | Geen | Geen |
| Uitbetalingen | Stelt een uitbetaling voor wanneer een saldo daalt, en legt die vast zodra je bevestigt ([schema][cp-payouts]) | Geen | Geen | Geen | Geen | Geen |
| Dagelijkse beloningen claimen | Nee | Ja, sidecars ([README][m4b-features]) | Ja ([README][igm-features], [compose][igm-sidecars]) | Nee | Nee | Nee |
| Inloggegevens in rust | Versleuteld (Fernet) in de database van de UI. Sinds v3.1.0 kan de sleutel buiten de datamap staan, als Docker-secret of uit een secret manager ([opmerkingen](#cashpilot-notes)) | Versleuteld (Fernet); het sleutelbestand staat in de datamap ([code][m4b-crypto]) | Versleuteld (AES-256 met openssl); het sleutelbestand staat naast de kluis ([code][igm-encryptor]) | Platte tekst in `properties.conf`; sommige wachtwoorden worden als argumenten van `docker run` meegegeven ([script][ii-password-arg]) | Platte tekst in `.env` ([bestand][cf-env]) | Add-on-opties, door de Supervisor opgeslagen in `/data/options.json` ([HA-documentatie][ha-options]) |
| Containerinstellingen van verdien-apps | Capabilities verwijderd, behalve die de catalogus toekent; `no-new-privileges`, een pids-limiet; privileged geweigerd ([opmerkingen](#cashpilot-notes)) | `no-new-privileges` op elke niet-geprivilegieerde dienst ([code][m4b-nnp]); de proxycontainer is privileged met `NET_ADMIN` ([template][m4b-tun]) | Niets ingesteld op app-diensten; Mysterium krijgt `NET_ADMIN` ([compose][igm-hosting-myst]); de proxycontainer krijgt `NET_ADMIN`, met `no-new-privileges` en een pids-limiet ([compose][igm-proxy]) | Ebesucher draait met `seccomp=unconfined` ([script][ii-seccomp]); proxycontainers en Mysterium krijgen `NET_ADMIN` | Niets ingesteld | Geen enkele add-on vraagt om privileged, hostnetwerk of toegang tot de Docker API ([voorbeeldconfiguratie][ha-config]) |
| Docker-socket gemount in | De socket-proxy, die elke aanroep filtert, en een eenmalige container wanneer je een oudere installatie overzet ([opmerkingen](#cashpilot-notes)) | Watchtower ([template][m4b-watchtower]) | Met IGM Guard aan, de standaard voor nieuwe installaties: een socket-proxy (sockguard) op een intern netwerk, die Watchtower aanroept ([compose][igm-sockguard]). Als die omzetting mislukt, meldt IGM dat en houdt Watchtower de ruwe socket ([code][igm-guard-switch]). Met Guard uit: Watchtower, met de ruwe socket ([compose][igm-watchtower-raw]). Het root-bestandssysteem van Watchtower is alleen-lezen en het zet `no-new-privileges` ([compose][igm-watchtower]) | Vier hulpcontainers voor herstarten ([script][ii-sock-helper]) en Watchtower ([script][ii-watchtower]) | Portainer, gepubliceerd op de poorten 8000, 9000 en 9443 op alle interfaces ([compose][cf-portainer]), en twee Watchtowers ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | Geen |
| Image-tags | Elke image van een verdien-app uit de catalogus die de worker kan uitrollen (<!-- n:digest_pinned -->31<!-- /n --> van de <!-- n:docker -->31<!-- /n -->) is op digest gepind, gecontroleerd door een test ([test][cp-pin-test]). Een [eigen dienst](custom-services.md) kan een tag zonder digest gebruiken | Alle 15 app-images gebruiken `:latest` ([voorbeeld][m4b-image]); proxycontainer gepind op v2.6.0, Watchtower op `:1` | Meestal geen tag, dus Docker gebruikt `latest` ([compose][igm-hosting]). Een paar apps krijgen een tag uit `apps.json`, zoals `:alpine` voor EarnApp op elk platform en de ARM-tags van Traffmonetizer ([apps][igm-apps]) | Meestal `:latest` ([voorbeeld][ii-seccomp]); EarnApp `:lite`, Honeygain gepind op 0.6.6 bij gebruik via proxy op amd64 ([script][ii-honeygain]), Traffmonetizer met tags per architectuur op ARM; Watchtower `:nightly` | `:latest` of geen tag, behalve EarnApp `:lite` ([compose][cf-compose]) | Eén versie per add-on, opgehoogd door een dagelijkse CI-job ([workflow][ha-bump], [voorbeeld][ha-dockerfile]) |
| Updates van app-images | Sinds v3.2.1 een dagelijkse controle die je per vloot, machine of app instelt: uit, alleen melden of automatisch bijwerken. Nieuwe installaties beginnen op automatisch bijwerken, bijgewerkte installaties op uit. Images die op digest zijn gepind, worden overgeslagen. Een nieuwe container die binnen 2 minuten faalt, wordt vervangen door de oude, en je krijgt te horen als de oude niet start ([image-updates](image-updates.md), [code][cp-image-updates]) | Watchtower ([template][m4b-watchtower]) | Watchtower elke 4 uur ([compose][igm-watchtower]) | Watchtower één keer per dag, als je dat aanzet ([script][ii-watchtower]) | Twee Watchtowers, elk beperkt tot één app, PacketStream ([compose][cf-watchtower-ps]) en EarnFM ([compose][cf-watchtower-efm]); de andere 9 apps worden niet bijgewerkt | De add-on-updates van Home Assistant |
| LAN-isolatie | Standaard aan voor nieuwe Docker-installaties, niet op Podman ([isolatie](isolation.md#lan-isolation-by-default), [opmerkingen](#cashpilot-notes)) | Eigen bridgesubnet ([configuratie][m4b-subnet]), dat het LAN niet blokkeert | IGM Guard, standaard aan voor nieuwe installaties sinds 3.0.0-beta.10. Een firewalltabel verwerpt privébereiken, het tailnetbereik, link-local metadata en verkeer naar de host ([code][igm-guard]). Bij een installatie die al IGM-apps draait, blijft het uit tot je het aanzet ([code][igm-guard-mode], [release-opmerkingen][igm-release]) | Niets gevonden | Niets gevonden | Niets gevonden |
| ARM | arm64-UI en -worker, met een platformcontrole vóór elke uitrol ([ARM](arm.md)) | arm64- en armv7-binary's ([release][m4b-release]) | README beweert amd64 en arm64, arm32 met beperkingen, en zet QEMU op ([README][igm-arch]) | Vereist binfmt-emulatie voor images die alleen voor amd64 zijn ([README][ii-arm]) | README zegt dat het niet werkt op een Raspberry Pi ([README][cf-raspberry]) | Per add-on; ProxyRack is alleen amd64 ([configuratie][ha-proxyrack]) |
| UI | Web-UI, plus clients voor Desktop, Android, MCP en Home Assistant | CLI, menu's en een lokaal webdashboard dat standaard aan 127.0.0.1 is gebonden ([code][m4b-bind]) | CLI, menu's en volgens de README een web-UI op poort 4747 die op het LAN bereikbaar is ([README][igm-webui]) | Geen, een script | Een bladwijzerpagina op poort 80 plus Portainer ([README][cf-ui]) | Het add-on-paneel van Home Assistant |
| Nieuwste release | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20. Deze pagina vergelijkt 5.0.0 | 3.0.0-beta.10, 2026-12-04 | Geen releases met versienummer | v1.10, 2024-07-17 | 2.0.10, 2026-11-17. Deze pagina vergelijkt 2.0.6 |
| Uitgaande verbindingen naast die van de apps | Updatecontrole, opvragen van het publieke IP-adres, wisselkoersen en on-chain saldi ([opmerkingen](#cashpilot-notes)) | GitHub-releases, voor zijn updatecontrole ([code][m4b-updater]); Docker Hub en ghcr.io, om image-tags te controleren ([code][m4b-registry]); wanneer je de IP-controle uitvoert, `api.ipify.org`, `ifconfig.me` of `icanhazip.com` voor je publieke IP-adres en `ip-api.com` via gewone HTTP voor IP-scores ([code][m4b-ipscore]) | GitHub-releases ([code][igm-version]); `api.ipify.org`, `ifconfig.me` of `icanhazip.com` voor je publieke IP-adres ([code][igm-ifconfig]); `ip-api.com` via gewone HTTP voor IP-scores ([code][igm-ipscore]). De gesloten binary is niet gecontroleerd | Niets gevonden | Niets gevonden | Niets gevonden |

### Opmerkingen bij de kolom van CashPilotClub { #cashpilot-notes }

- **Veel proxy's of IP-adressen.** Sinds v1.69.0 draait CashPilotClub extra kopieën van een dienst die al op een worker is uitgerold, elk via een eigen proxy. SOCKS5 en HTTP CONNECT dragen alleen TCP: de tunnel laat alleen TCP naar de poort van de proxy naar buiten, dus UDP-relays van SOCKS5 worden verworpen. Een Tailscale-exit-node draagt ook UDP. De verdien-app deelt de netwerknamespace van een tunnelcontainer ([code][cp-proxy-deploy]). Die namespace laat alleen loopback, de tunnel en de eigen verbinding van de tunnel met de proxy naar buiten: TCP naar zijn adres en poort, of de gemarkeerde pakketten van tailscaled ([tunnelfirewall][cp-tunnel-fw]). Sinds v3.2.1 krijgt een kopie die `NET_ADMIN`, `NET_RAW` of `/dev/net/tun` heeft een eigen namespace op een intern netwerk, waarvan de enige uitweg een sluis is. De sluis past die regels toe in zijn eigen namespace, buiten het bereik van de kopie ([geïsoleerde tunnels](proxies.md#copies-that-need-net_admin-or-net_raw)). Zo houdt een dode proxy de verdien-app tegen in plaats van haar verkeer te laten lekken ([hoe het werkt](proxies.md#how-it-works)). Een dienst kan niet via een proxy draaien als hij hostnetwerk, gepubliceerde poorten, een GPU, een hostapparaat anders dan `/dev/net/tun`, of `SYS_ADMIN` nodig heeft, of als zijn voorwaarden proxy's of containers verbieden. Een kopie kan ook geen hostmap met het origineel delen. Sinds v3.2.1 draaien `NET_ADMIN`, `NET_RAW` en `/dev/net/tun` nadat de eigenaar elk ervan heeft aangevinkt; daarvoor werd elk ervan geweigerd. Een dienst waarvan de voorwaarden het account kunnen opschorten (Honeygain), draaide eerder wel en heeft nu ook een vinkje nodig. Daarom verdienen sinds v3.2.1 <!-- n:noproxy -->15<!-- /n --> van de <!-- n:docker -->31<!-- /n --> verdien-apps alleen vanaf het eigen IP-adres van de server ([wat niet kan](proxies.md#what-cannot-run-through-a-proxy)).
- **Inkomsten.** Sommige collectors hebben een cookie of token nodig dat uit je browser is gekopieerd, en sommige daarvan verlopen. De handleiding van elke dienst zegt welke.
- **Inloggegevens in rust.** Standaard bewaart de UI het bestand met de versleutelingssleutel in hetzelfde datavolume als de database ([code][cp-fernet]). Sinds v3.1.0 verplaatst `CASHPILOT_ENCRYPTION_KEY_FILE` de sleutel daaruit, bijvoorbeeld naar een Docker-secret of een secret manager. De UI weigert dan te starten met een sleutel die geen enkele van de opgeslagen inloggegevens ontsleutelt ([handleiding](encryption-key.md)). Inloggegevens van verdien-apps bereiken elke worker als omgevingsvariabelen van de container, dus standaard staan ze als platte tekst in de Docker-configuratie van die worker (`docker inspect`). Sinds v3.1.0 houdt de worker met `CASHPILOT_EARNER_SECRETS=file` de wachtwoorden van de meeste verdien-apps uit de catalogus buiten die configuratie ([handleiding](earner-secrets.md)).
- **Containerinstellingen van verdien-apps.** De worker verwijdert alle capabilities en voegt daarna terug wat de catalogus voor de dienst opsomt. Hij zet `no-new-privileges` en een pids-limiet, en hij weigert geprivilegieerde containers ([code][cp-hardening], [code][cp-privileged], [standaardbeveiliging](security-defaults.md)). Mysterium draait in zijn eigen netwerknamespace op de afgeschermde bridge met `NET_ADMIN`, `SETUID` en `SETGID`, op een image die op digest is gepind ([catalogus][cp-myst]). Een optionele gVisor-runtime kan een kernel in gebruikersruimte toevoegen ([runtimes](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **Docker-socket.** Sinds v1.71.0 heeft de worker geen socket. De socket-proxy houdt hem vast: `drumsergio/cashpilot-socket-proxy` met het sockguard-beleid in de image ingebakken ([compose][cp-sock]). Zijn filtering is de beveiliging. Zijn `:ro`-mount is dat niet, want een alleen-lezen bind van een Unix-socket laat nog steeds de volledige Docker API toe. De worker krijgt een gefilterde kopie die geprivilegieerde containers, binds van `/` of van de socket, en capabilities of apparaten buiten die van de catalogus weigert ([socket-proxy](security-defaults.md#docker-socket-proxy)). Een verdien-app krijgt de socket nooit ([code][cp-mounts]). Sinds sockguard 2.4.10 bindt de proxy een vermeld hostpad alleen als zichzelf, dus een symlink die in een toegestane map is geplaatst, leidt nergens heen, en sinds v4.0.2 weigert `cashpilot-socket-proxy` bij het opstarten geneste paden in `CASHPILOT_PROXY_BIND_MOUNTS` en `CASHPILOT_COMPOSE_DIR` ([details](security-defaults.md#docker-socket-proxy)). De vermeldingen voor TrueNAS en Cosmos, en een Unraid-worker die vóór de proxytemplate is geïnstalleerd, mounten de ruwe socket nog in de worker ([app-stores](app-stores.md)).
- **LAN-isolatie.** Standaard aan sinds v1.70.0, voor nieuwe installaties en voor bijgewerkte installaties zonder verdien-app op de standaardbridge van Docker. De worker zet verdien-apps op zijn eigen bridge en schrijft er een firewalltabel voor ([code][cp-fence]). De tabel verwerpt privébereiken, het tailnetbereik, cloudmetadata, de verbonden subnetten van de host en de host zelf. Met detectie van het publieke IP-adres aan verwerpt hij ook het publieke IP-adres van het huis ([isolatie](isolation.md#lan-isolation-by-default)). Een bijgewerkte installatie waarvan de verdien-apps al op de standaardbridge staan, blijft daar tot je op **Turn on isolation** (Isolatie inschakelen) drukt. `CASHPILOT_ISOLATION=off` zet het uit. Met `CASHPILOT_CONTAINER_NETWORK` ingesteld schrijft CashPilotClub geen afscherming voor dat netwerk, en zijn de firewallregels aan jou. Op Podman is er geen afscherming, en de vlootpagina zegt dat ([modi](isolation.md#modes), [code][cp-fence-mode]). Sinds 2.0.7 wordt Mysterium ook afgeschermd. Een node die tot en met 2.0.6 is uitgerold, blijft op het netwerk van de host tot je hem opnieuw uitrolt ([Mysterium achter de afscherming](mysterium-fence.md)). Een controle toont wat verdien-apps kunnen bereiken ([controle](isolation-check.md)).
- **Uitgaande verbindingen.** Naast de apps zelf roept CashPilotClub het volgende aan:
    - GitHub-releases, één keer per dag, voor zijn updatecontrole (`CASHPILOT_UPDATE_CHECK=off` stopt dat, [code][cp-update]).
    - `api.ipify.org`, `ifconfig.me` of `icanhazip.com` één keer per uur vanaf elke worker, voor zijn publieke IP-adres (`CASHPILOT_EGRESS_DETECT=off` stopt dat, [code][cp-egress]).
    - CoinGecko en Frankfurter, voor wisselkoersen ([code][cp-rates]).
    - mempool.space, api.kaspa.org en openbare RPC-nodes van Ethereum, Ethereum Classic, Polygon en Solana, voor [on-chain saldi](onchain.md).
    - iptoasn.com, voor de tabel met netwerknamen van CashPilotClub, hooguit één keer per week, zolang een worker [activiteit](activity.md#network-names-and-countries) aan heeft staan of IP-controles niet uit staan ([code][cp-ipgeo]).
    - GitHub (raw.githubusercontent.com), check.torproject.org en spamhaus.org, voor de lijsten voor [IP-kwaliteit](ip-quality.md), hooguit dagelijks (de Tor-lijst elke 6 uur). Er wordt geen uitgaand IP-adres verstuurd. Instellingen → IP-controles → Uit stopt ze.
    - proxycheck.io, api.ipapi.is en api.abuseipdb.com, alleen wanneer de eigenaar IP-controles op online zet. Elk krijgt het uitgaande IP-adres dat het controleert ([IP-kwaliteit](ip-quality.md#the-online-services)).
    - elke aanbieder, voor collectors.

    Het dashboard levert zijn lettertypen en Chart.js zelf, dus een paginaweergave roept geen CDN aan.

Geen van de projecten stuurt gebruikstelemetrie in de code die we lazen. De gesloten binary van IGM kon niet worden gelezen.

Elk project hier geeft inloggegevens van apps als omgevingsvariabelen aan containers door, en InternetIncome geeft er sommige ook als commandoargumenten mee, dus op de host die de apps draait staan ze als platte tekst in de containerconfiguratie van Docker (`Env` en `Args` in `docker inspect`), leesbaar voor iedereen met toegang tot Docker. Sinds v3.1.0 kan CashPilotClub de wachtwoorden van de meeste verdien-apps uit de catalogus optioneel daarbuiten houden (zie de opmerkingen bij CashPilotClub). De rij "Inloggegevens in rust" beschrijft alleen de opgeslagen kopie.

## Hoe we telden { #how-we-counted }

- **CashPilotClub.** Diensten in de catalogus met de status active of beta en een Docker-image, zonder GPU-rekenkracht of miningpools mee te tellen. Het getal op deze pagina komt uit `cashpilot-tools-catalog generate-readme-tables`, en CI faalt als het afwijkt.
- **money4band 5.0.0.** Eén JSON-bestand per app in `config/catalog/supported/`: 15. De "35 apps" van de README tellen ook de communitycatalogus mee, die standaard uit staat ([configuratie][m4b-community]), apps zonder Docker-image, en geschrapte apps.
- **IGM.** Vermeldingen in `apps.json`: 20, allemaal ingeschakeld. De proxycontainer, Watchtower en de sidecars voor het claimen zijn niet meegeteld.
- **InternetIncome.** Elk commentaarblok `# Starting ... container` in `internetIncome.sh`, behalve de blokken voor de proxy en Watchtower: 26. De blokken voor Chrome en Firefox van Ebesucher zijn één app, en dat geldt ook voor EarnFM en EarnFM Fleetshare, die hetzelfde EarnFM-account gebruiken. Het blok voor de Depin-extensies start Grass en Gradient ([script][ii-depin]), twee apps. Totaal 25. De tabel in de README noemt 30 apps, sommige alleen met een aanmeldlink.
- **CashFactory.** Verdiendiensten in `docker-compose.yml`: 11. Portainer, de webserver en de twee Watchtowers zijn niet meegeteld. Eén dienst is uitgecommentarieerd.
- **HA-add-ons.** Add-on-mappen met een configuratiebestand: 10. Negen gebruiken `config.yaml` en EarnFM gebruikt `config.yml` ([EarnFM][ha-earnfm]).
- **Dode aanbieders.** Een aanbieder telt als dood wanneer onze pagina [stopgezette diensten](discontinued-services.md) hem als dood vermeldt. Pawns telt ook mee: zijn eigen pagina zegt dat het delen van bandbreedte niet meer wordt aangeboden ([Pawns][pawns-end]). We hebben elke lijst op 2026-12-09 gecontroleerd.

We hebben niet gecontroleerd of elke app op elke lijst nog uitbetaalt.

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
[m4b-512-pawns]: https://github.com/MRColorR/money4band/blob/eebbdd410131e4b0fd4c9f9d49f84dc60e6a0e3d/config/catalog/supported/IPROYALPAWNS.json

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
[igm-bearshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L186-L198
[igm-packetshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.single.yml#L57-L70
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
[ii-pawns]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1007-L1025
[ii-packetshare]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1049-L1067
[ii-p2p]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1120-L1138
[ii-wizardgain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1194-L1212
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
[cf-dead]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L83-L115
[cf-setup]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/setup.sh#L12

[ha-tree]: https://github.com/bvlinsky/home-assistant-passive-income/tree/bf4b9f4558a06fef28154cde51d2aff087713b0e
[ha-config]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/config.yaml
[ha-proxyrack]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/proxyrack/config.yaml
[ha-dockerfile]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/Dockerfile#L1
[ha-bump]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/.github/workflows/update-addon-versions.yml#L5
[ha-pawns]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/pawns/config.yaml
[ha-earnfm]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/earnfm/config.yml
[ha-options]: https://developers.home-assistant.io/docs/add-ons/configuration#options--schema

[cp-payouts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L541-L557
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L51
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/orchestrator.py#L1534-L1541
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1977-L1978
[cp-mounts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1586-L1631
[cp-myst]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/services/bandwidth/mysterium.yml#L25-L27
[cp-pin-test]: https://github.com/GeiserX/CashPilot/blob/02664c39a36d04c1555bfda169f478323d6d48e3/tests/test_catalog_image_pins.py#L16-L46
[cp-sock]: https://github.com/GeiserX/CashPilot/blob/4e205e8f02b812ee9dc2d72e4b3f5622f2d4322b/docker-compose.yml#L146-L205
[cp-update]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/update_check.py#L46-L56
[cp-rates]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/exchange_rates.py#L125-L145
[cp-egress]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L373-L380
[cp-proxy-deploy]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/proxy_tunnel.py#L1145
[cp-tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/tunnel/cp-tunnel#L1-L27
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L103-L125
[cp-fence-mode]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L29-L52
[cp-ipgeo]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/ipgeo.py#L1-L40
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-undeployable]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/app/constants.py#L50-L54
[cp-liveness]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/.github/workflows/catalog-liveness.yml#L1-L10

[pawns-end]: https://pawns.app/llm-info/
