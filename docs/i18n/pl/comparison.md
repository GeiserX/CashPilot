---
source_hash: db2bae11fa9c
---
# Jak CashPilotClub wypada w porównaniu { #how-cashpilot-compares }

Ta strona porównuje CashPilotClub z innymi otwartymi projektami, które uruchamiają w Dockerze kilka aplikacji dochodu pasywnego. Każdy projekt sprawdziliśmy 2026-12-09: jego najnowszy commit i wydanie, gwiazdki oraz martwych dostawców, których nadal uruchamia. Tego dnia przeczytaliśmy też ponownie każdą komórkę IGM i CashFactory. Kolumny money4band i dodatków HA opisują wydania wymienione poniżej, które przeczytaliśmy 2026-11-04. Kolumnę CashPilotClub przeczytaliśmy 2026-11-28, a kolumnę InternetIncome 2026-12-09. Każda komórka o innym projekcie prowadzi do pliku, z którego pochodzi, przy ustalonym commicie, więc możesz to sam sprawdzić. Jeśli komórka jest błędna lub nieaktualna, [zgłoś problem](https://github.com/GeiserX/CashPilot/issues).

## Porównywane projekty { #projects-compared }

| Projekt | Co sprawdziliśmy | Gwiazdki 2026-12-09 | Licencja |
|---|---|---|---|
| [money4band][m4b-tree] | Wydanie 5.0.0, commit tagu `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | Wydanie 3.0.0-beta.10, commit tagu `79f0193` (2026-12-04), oraz twierdzenia README o jego zamkniętej binarce | 245 | Własnościowa, [własna licencja v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` w `91c3389` (2026-12-07) | 259 | Brak pliku LICENSE. [README][ii-license] pozwala kopiować oryginał i zabrania rozpowszechniania zmienionych kopii |
| [CashFactory][cf-tree] | `main` w `0ff4bd0` (2025-04-08) | 410 | Plik [LICENSE][cf-license-file] to GPL-3.0, ale [README][cf-license] zabrania rozpowszechniania zmienionych kopii |
| [home-assistant-passive-income][ha-tree] (dodatki HA) | Wydanie 2.0.6, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | Bieżący katalog na `main`: liczby w jego kolumnie są generowane, więc zmieniają się przy każdej zmianie katalogu | 91 | GPL-3.0 |

Gdy sprawdzaliśmy, money4band miał dwie linie kodu. Jego domyślna gałąź `main` (`3bfafb1`) zawierała kod 4.x, a wydanie 5.0.0 było zbudowane z osobnej historii. Od tego czasu gałąź `main` przeszła na 5.x. Wskazuje na `de001e9` (2026-11-23), trzy commity po wydaniu 5.1.2. Ta strona porównuje wydanie 5.0.0.

Interfejs webowy IGM, zarządzanie flotą i binarka instalatora mają zamknięty kod i nie ma ich w repozytorium. Tam, gdzie komórka od nich zależy, mówi „README twierdzi” i prowadzi do linii README. Wszystko inne w kolumnie IGM pochodzi ze skryptów powłoki i plików compose w repozytorium.

Pominięte: [earning-machine](https://github.com/jf-m/earning-machine) i [passiveMachine](https://github.com/Xpl0itU/passiveMachine) nie mają commitów od 2024. Wyszukiwanie na GitHubie nie znalazło nic innego utrzymywanego, co uruchamia więcej niż jedną aplikację, tylko obrazy z jedną aplikacją.

## W skrócie { #short-version }

- **InternetIncome, money4band, IGM i, od v1.69.0, CashPilotClub mogą zarabiać na wielu IP przez proxy.** Pierwsze trzy uruchamiają każdą aplikację raz na proxy, a proxy to główna funkcja InternetIncome. CashPilotClub uruchamia dodatkowe kopie usługi już wdrożonej na workerze, każdą przez proxy SOCKS5, HTTP CONNECT lub węzeł wyjściowy Tailscale ([kopie przez proxy](proxies.md)).
- **InternetIncome uruchamia 25 aplikacji, IGM 20, a worker CashPilotClub <!-- n:docker -->31<!-- /n -->.** CashPilotClub śledzi łącznie więcej usług (<!-- n:live -->63<!-- /n -->), bo śledzi też usługi w postaci rozszerzeń przeglądarki, aplikacji desktopowych i usług GPU, których nie uruchamia. Od v1.64.0 może też uruchomić dowolny wskazany przez ciebie obraz jako [własną usługę](custom-services.md).
- **money4band i IGM odbierają za ciebie codzienne nagrody, a CashPilotClub nie.** money4band i IGM utrzymują aktualność obrazów aplikacji przez Watchtower. W money4band Watchtower trzyma gniazdo Dockera. W IGM korzysta z socket proxy, gdy IGM Guard go na nie przełączy, a trzyma gniazdo, gdy Guard jest wyłączony. Od v3.2.1 CashPilotClub ma własne codzienne sprawdzanie, przez swój socket proxy. Nowe instalacje aktualizują się same, a zaktualizowane instalacje zaczynają z wyłączonym sprawdzaniem. Pomija ono obrazy przypięte przez digest. Gdy nowy build zawiedzie, CashPilotClub ponownie uruchamia stary kontener i informuje cię, jeśli to też się nie uda.
- **CashPilotClub jako jedyny z nich odczytuje salda z twoich kont u dostawców i przechowuje historię.** money4band 5.0.0 pokazuje szacunki z własnego katalogu, a nie z twoich kont. Pozostałe prowadzą do paneli poszczególnych dostawców.
- **CashPilotClub jako jedyny z otwartym kodem ma jeden UI dla wielu serwerów.** README IGM twierdzi, że ma zarządzanie flotą, ale ten kod jest w jego zamkniętej binarce.
- **CashPilotClub (od v1.70.0) i IGM (od 3.0.0-beta.10, 2026-12-04) domyślnie trzymają kontenery aplikacji zarobkowych z dala od twojego LAN-u, z ograniczeniami.** W IGM ustawienie domyślne obejmuje nowe instalacje i instalacje, które nie mają jeszcze żadnej aplikacji IGM. W instalacji, która już uruchamia aplikacje IGM, pozostaje wyłączone, dopóki nie włączysz IGM Guard ([informacje o wydaniu][igm-release], [kod][igm-guard-mode]). W CashPilotClub jest włączone w nowych instalacjach i w zaktualizowanych instalacjach bez aplikacji zarobkowej na domyślnym bridge'u Dockera. Zaktualizowana instalacja, której aplikacje zarobkowe już są na tym bridge'u, zostawia je tam, dopóki nie włączysz izolacji, a sieć wskazana w `CASHPILOT_CONTAINER_NETWORK` nie dostaje bariery od CashPilotClub ([izolacja](isolation.md#modes)). Od 2.0.7 Mysterium też działa za barierą; węzeł wdrożony w wersji do 2.0.6 włącznie zostaje w sieci hosta, bez bariery, dopóki nie wdrożysz go ponownie ([Mysterium za barierą](mysterium-fence.md)).
- **Każdy inny projekt z tej strony nadal uruchamia IPRoyal Pawns, które zakończyło udostępnianie przepustowości w 2026 ([Pawns][pawns-end]).** IGM nadal oferuje 5 martwych dostawców, InternetIncome 4, money4band 5.0.0 3 (1 w 5.1.2), CashFactory 2, a dodatki HA 1 ([wiersz poniżej](#side-by-side)). CashPilotClub prowadzi utrzymywany katalog: ukrywa każdego dostawcę, którego oznacza jako martwego, i odmawia jego wdrożenia. Strona [Wycofane usługi](discontinued-services.md) podaje powód dla większości z nich. Cotygodniowe sprawdzanie szuka linków dostawców, które przestały działać ([workflow][cp-liveness]).

## Obok siebie { #side-by-side }

Kolumna CashPilotClub opisuje bieżący katalog na `main`, a nie wydanie: jej liczby są generowane z katalogu, więc między wydaniami mogą opisywać jeszcze niewydany kod. Każda jej komórka jest krótka, a szczegóły i linki do kodu są w [uwagach pod tabelą](#cashpilot-notes). Pozostałe kolumny opisują commity z tabeli powyżej.

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | Dodatki HA |
|---|---|---|---|---|---|---|
| Aplikacje, które potrafi uruchomić (zobacz [jak liczyliśmy](#how-we-counted)) | <!-- n:docker -->31<!-- /n --> uruchamiane przez workera, plus [własne obrazy](custom-services.md); <!-- n:live -->63<!-- /n --> śledzonych łącznie | 15 ([katalog][m4b-catalog]). README mówi 35, co [obejmuje][m4b-readme-35] aplikacje społeczności i porzucone | 20 ([apps.json][igm-apps]) | 25 ([skrypt][ii-script]) | 11 ([plik compose][cf-compose]) | 10 ([foldery dodatków][ha-tree]) |
| Martwi dostawcy, których nadal uruchamia (zobacz [jak liczyliśmy](#how-we-counted)) | Brak. Dostawca oznaczony jako martwy, zepsuty lub porzucony jest ukryty i odrzucany przy wdrożeniu ([kod][cp-undeployable]) | 3 z 15: IPRoyal Pawns, BearShare i PacketShare ([katalog][m4b-catalog]). Wydanie 5.1.2 porzuciło BearShare i PacketShare, a nadal uruchamia Pawns ([5.1.2][m4b-512-pawns]) | 5 z 20 w `apps.json`: Pawns, Peer2Profit, SpeedShare, GagaNode i WizardGain ([aplikacje][igm-apps]). Jego pliki compose nadal definiują też BearShare i PacketShare, łącznie 7 ([compose][igm-bearshare], [compose][igm-packetshare]) | 4 z 25: Pawns, PacketShare, Peer2Profit i WizardGain ([skrypt][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain]). Jego blok Depin loguje się też do Gradient, którego nagrody za węzły skończyły się w sierpniu 2025 ([skrypt][ii-depin]) | 2 z 11: Pawns i Peer2Profit ([compose][cf-dead]) | 1 z 10: Pawns ([dodatek][ha-pawns]) |
| Jak się go instaluje | Docker Compose: jeden UI plus worker na każdym serwerze ([flota](fleet.md)) | CLI w Pythonie lub gotowa binarka, która zapisuje plik compose ([wydanie][m4b-tree]) | Instalator `curl \| sh` ([README][igm-install]), który pobiera zamkniętą binarkę, sprawdzaną tylko względem pliku SHA256SUMS z tego samego wydania ([instalator][igm-installer-sums]) | Jeden skrypt bash z 1788 liniami, który wywołuje `sudo docker run` ([skrypt][ii-script]) | Statyczny plik compose plus `setup.sh` uruchamiany przez sudo ([setup][cf-setup]) | Repozytorium dodatków Home Assistant; wymaga Home Assistant OS lub Supervised |
| Wiele serwerów, jeden widok | Tak ([flota](fleet.md)) | Nie, jeden stos na urządzenie | README twierdzi, że tak, w zamkniętej binarce ([README][igm-features]) | Nie | Nie | Nie |
| Wiele proxy lub IP | Tak, przez proxy SOCKS5, HTTP CONNECT lub węzły wyjściowe Tailscale ([kopie przez proxy](proxies.md), [uwagi](#cashpilot-notes)) | Tak ([README][m4b-features], [kod][m4b-multiproxy]) | Tak ([README][igm-features], [compose][igm-proxy]) | Tak, to jego główna funkcja ([README][ii-readme-top]) | Nie | Nie |
| Zarobki | <!-- n:collectors -->21<!-- /n --> kolektorów odczytuje salda z twoich kont u dostawców i przechowuje historię | Szacunki z zakresów w katalogu, nie dane z konta ([kod][m4b-earnings]) | Nic nie znaleziono w skryptach | Brak | Brak | Brak |
| Wypłaty | Proponuje wypłatę, gdy saldo spada, i zapisuje ją po twoim potwierdzeniu ([schemat][cp-payouts]) | Brak | Brak | Brak | Brak | Brak |
| Odbieranie codziennych nagród | Nie | Tak, kontenery pomocnicze ([README][m4b-features]) | Tak ([README][igm-features], [compose][igm-sidecars]) | Nie | Nie | Nie |
| Dane logowania w spoczynku | Zaszyfrowane (Fernet) w bazie danych UI. Od v3.1.0 klucz może leżeć poza folderem danych, jako sekret Dockera lub z menedżera sekretów ([uwagi](#cashpilot-notes)) | Zaszyfrowane (Fernet); plik klucza leży w katalogu danych ([kod][m4b-crypto]) | Zaszyfrowane (AES-256 przez openssl); plik klucza leży obok sejfu ([kod][igm-encryptor]) | Jawny tekst w `properties.conf`; niektóre hasła są przekazywane jako argumenty `docker run` ([skrypt][ii-password-arg]) | Jawny tekst w `.env` ([plik][cf-env]) | Opcje dodatku, zapisywane przez Supervisor w `/data/options.json` ([dokumentacja HA][ha-options]) |
| Ustawienia kontenerów aplikacji zarobkowych | Odebrane uprawnienia (capabilities) poza tymi, które przyznaje katalog; `no-new-privileges`, limit pids; kontenery uprzywilejowane odrzucane ([uwagi](#cashpilot-notes)) | `no-new-privileges` na każdej nieuprzywilejowanej usłudze ([kod][m4b-nnp]); kontener proxy jest uprzywilejowany z `NET_ADMIN` ([szablon][m4b-tun]) | Nic nie ustawiono dla usług aplikacji; Mysterium dostaje `NET_ADMIN` ([compose][igm-hosting-myst]); kontener proxy dostaje `NET_ADMIN`, z `no-new-privileges` i limitem pids ([compose][igm-proxy]) | Ebesucher działa z `seccomp=unconfined` ([skrypt][ii-seccomp]); kontenery proxy i Mysterium dostają `NET_ADMIN` | Nic nie ustawiono | Żaden dodatek nie prosi o tryb uprzywilejowany, sieć hosta ani dostęp do API Dockera ([przykładowa konfiguracja][ha-config]) |
| Gniazdo Dockera zamontowane w | Socket proxy, który filtruje każde wywołanie, oraz jednorazowy kontener, gdy przenosisz starszą instalację ([uwagi](#cashpilot-notes)) | Watchtower ([szablon][m4b-watchtower]) | Z włączonym IGM Guard, domyślnie w nowych instalacjach: socket proxy (sockguard) w sieci wewnętrznej, które wywołuje Watchtower ([compose][igm-sockguard]). Jeśli to przełączenie się nie uda, IGM o tym informuje, a Watchtower zachowuje surowe gniazdo ([kod][igm-guard-switch]). Z wyłączonym Guard: Watchtower, z surowym gniazdem ([compose][igm-watchtower-raw]). Główny system plików Watchtowera jest tylko do odczytu i ustawia on `no-new-privileges` ([compose][igm-watchtower]) | Cztery pomocnicze kontenery do restartów ([skrypt][ii-sock-helper]) i Watchtower ([skrypt][ii-watchtower]) | Portainer, publikowany na portach 8000, 9000 i 9443 na wszystkich interfejsach ([compose][cf-portainer]), oraz dwa Watchtowery ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | Brak |
| Tagi obrazów | Każdy obraz aplikacji zarobkowej z katalogu, który worker może wdrożyć (<!-- n:digest_pinned -->31<!-- /n --> z <!-- n:docker -->31<!-- /n -->), jest przypięty przez digest, co sprawdza test ([test][cp-pin-test]). [Własna usługa](custom-services.md) może używać tagu bez digestu | Wszystkie 15 obrazów aplikacji używa `:latest` ([przykład][m4b-image]); kontener proxy przypięty do v2.6.0, Watchtower do `:1` | Głównie bez tagu, więc Docker używa `latest` ([compose][igm-hosting]). Kilka aplikacji dostaje tag z `apps.json`, na przykład `:alpine` EarnApp na każdej platformie i tagi ARM Traffmonetizera ([aplikacje][igm-apps]) | Głównie `:latest` ([przykład][ii-seccomp]); EarnApp `:lite`, Honeygain przypięty do 0.6.6 przy pracy przez proxy na amd64 ([skrypt][ii-honeygain]), Traffmonetizer z tagami per architektura na ARM; Watchtower `:nightly` | `:latest` lub bez tagu, z wyjątkiem EarnApp `:lite` ([compose][cf-compose]) | Jedna wersja na dodatek, podbijana przez codzienne zadanie CI ([workflow][ha-bump], [przykład][ha-dockerfile]) |
| Aktualizacje obrazów aplikacji | Od v3.2.1 codzienne sprawdzanie, które ustawiasz dla floty, maszyny lub aplikacji: wyłączone, tylko powiadomienie lub automatyczna aktualizacja. Nowe instalacje zaczynają od automatycznej aktualizacji, zaktualizowane od wyłączonego. Obrazy przypięte przez digest są pomijane. Nowy kontener, który zawiedzie w ciągu 2 minut, zostaje zastąpiony starym, a ty dostajesz informację, jeśli stary nie wystartuje ([aktualizacje obrazów](image-updates.md), [kod][cp-image-updates]) | Watchtower ([szablon][m4b-watchtower]) | Watchtower co 4 godziny ([compose][igm-watchtower]) | Watchtower raz dziennie, jeśli go włączysz ([skrypt][ii-watchtower]) | Dwa Watchtowery, każdy ograniczony do jednej aplikacji, PacketStream ([compose][cf-watchtower-ps]) i EarnFM ([compose][cf-watchtower-efm]); pozostałe 9 aplikacji nie jest aktualizowanych | Aktualizacje dodatków Home Assistant |
| Izolacja LAN | Domyślnie włączona w nowych instalacjach na Dockerze, nie na Podmanie ([izolacja](isolation.md#lan-isolation-by-default), [uwagi](#cashpilot-notes)) | Własna podsieć bridge'a ([konfiguracja][m4b-subnet]), która nie blokuje LAN-u | IGM Guard, domyślnie włączony w nowych instalacjach od 3.0.0-beta.10. Tabela zapory odrzuca zakresy prywatne, zakres tailnetu, metadane link-local i ruch do hosta ([kod][igm-guard]). W instalacji, która już uruchamia aplikacje IGM, pozostaje wyłączony, dopóki go nie włączysz ([kod][igm-guard-mode], [informacje o wydaniu][igm-release]) | Nic nie znaleziono | Nic nie znaleziono | Nic nie znaleziono |
| ARM | UI i worker dla arm64, ze sprawdzeniem platformy przed każdym wdrożeniem ([ARM](arm.md)) | Binarki arm64 i armv7 ([wydanie][m4b-release]) | README twierdzi, że amd64 i arm64, arm32 z ograniczeniami, i konfiguruje QEMU ([README][igm-arch]) | Wymaga emulacji binfmt dla obrazów tylko amd64 ([README][ii-arm]) | README mówi, że nie działa na Raspberry Pi ([README][cf-raspberry]) | Zależnie od dodatku; ProxyRack tylko amd64 ([konfiguracja][ha-proxyrack]) |
| UI | Interfejs webowy oraz klienty Desktop, Android, MCP i Home Assistant | CLI, menu i lokalny panel webowy domyślnie powiązany z 127.0.0.1 ([kod][m4b-bind]) | CLI, menu i według README interfejs webowy na porcie 4747 dostępny w LAN-ie ([README][igm-webui]) | Brak, to skrypt | Strona z zakładkami na porcie 80 plus Portainer ([README][cf-ui]) | Panel dodatku Home Assistant |
| Najnowsze wydanie | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20. Ta strona porównuje 5.0.0 | 3.0.0-beta.10, 2026-12-04 | Brak wersjonowanych wydań | v1.10, 2024-07-17 | 2.0.10, 2026-11-17. Ta strona porównuje 2.0.6 |
| Połączenia wychodzące poza aplikacjami | Sprawdzanie aktualizacji, wykrywanie publicznego IP, kursy wymiany i salda on-chain ([uwagi](#cashpilot-notes)) | Wydania na GitHubie, do sprawdzania aktualizacji ([kod][m4b-updater]); Docker Hub i ghcr.io, do sprawdzania tagów obrazów ([kod][m4b-registry]); gdy uruchomisz sprawdzenie IP, `api.ipify.org`, `ifconfig.me` lub `icanhazip.com` po twój publiczny IP i `ip-api.com` przez zwykłe HTTP po oceny IP ([kod][m4b-ipscore]) | Wydania na GitHubie ([kod][igm-version]); `api.ipify.org`, `ifconfig.me` lub `icanhazip.com` po twój publiczny IP ([kod][igm-ifconfig]); `ip-api.com` przez zwykłe HTTP po oceny IP ([kod][igm-ipscore]). Zamkniętej binarki nie sprawdzono | Nic nie znaleziono | Nic nie znaleziono | Nic nie znaleziono |

### Uwagi do kolumny CashPilotClub { #cashpilot-notes }

- **Wiele proxy lub IP.** Od v1.69.0 CashPilotClub uruchamia dodatkowe kopie usługi już wdrożonej na workerze, każdą przez własne proxy. SOCKS5 i HTTP CONNECT przenoszą tylko TCP: tunel wypuszcza tylko TCP do portu proxy, więc przekaźniki UDP SOCKS5 są odrzucane. Węzeł wyjściowy Tailscale przenosi też UDP. Aplikacja zarobkowa dzieli przestrzeń nazw sieci z kontenerem tunelu ([kod][cp-proxy-deploy]). Ta przestrzeń nazw wypuszcza tylko loopback, tunel i własne połączenie tunelu z proxy: TCP do jego adresu i portu albo oznaczone pakiety tailscaled ([zapora tunelu][cp-tunnel-fw]). Od v3.2.1 kopia, która ma `NET_ADMIN`, `NET_RAW` lub `/dev/net/tun`, dostaje własną przestrzeń nazw w sieci wewnętrznej, z której jedynym wyjściem jest bramka. Bramka stosuje te reguły we własnej przestrzeni nazw, poza zasięgiem kopii ([izolowane tunele](proxies.md#copies-that-need-net_admin-or-net_raw)). Dlatego martwe proxy zatrzymuje aplikację zarobkową, zamiast dopuścić do wycieku jej ruchu ([jak to działa](proxies.md#how-it-works)). Usługa nie może działać przez proxy, gdy potrzebuje sieci hosta, publikowanych portów, GPU, urządzenia hosta innego niż `/dev/net/tun` albo `SYS_ADMIN`, albo gdy jej regulamin zabrania proxy lub kontenerów. Kopia nie może też współdzielić folderu hosta z oryginałem. Od v3.2.1 `NET_ADMIN`, `NET_RAW` i `/dev/net/tun` działają, gdy właściciel zaznaczy każde z nich; wcześniej każde było odrzucane. Usługa, której regulamin pozwala zawiesić konto (Honeygain), wcześniej działała, a teraz też wymaga zaznaczenia. Dlatego od v3.2.1 <!-- n:noproxy -->15<!-- /n --> z <!-- n:docker -->31<!-- /n --> aplikacji zarobkowych zarabia tylko z własnego IP serwera ([co nie może](proxies.md#what-cannot-run-through-a-proxy)).
- **Zarobki.** Niektóre kolektory potrzebują ciasteczka lub tokena skopiowanego z przeglądarki, a część z nich wygasa. Przewodnik każdej usługi mówi, które.
- **Dane logowania w spoczynku.** Domyślnie UI trzyma plik klucza szyfrowania w tym samym wolumenie danych co bazę danych ([kod][cp-fernet]). Od v3.1.0 `CASHPILOT_ENCRYPTION_KEY_FILE` przenosi klucz poza ten wolumen, na przykład do sekretu Dockera lub menedżera sekretów. UI odmawia wtedy uruchomienia z kluczem, który nie odszyfrowuje żadnych z zapisanych danych logowania ([przewodnik](encryption-key.md)). Dane logowania aplikacji zarobkowych trafiają do każdego workera jako zmienne środowiskowe kontenera, więc domyślnie są jawnym tekstem w konfiguracji Dockera tego workera (`docker inspect`). Od v3.1.0, z `CASHPILOT_EARNER_SECRETS=file`, worker trzyma hasła większości aplikacji zarobkowych z katalogu poza tą konfiguracją ([przewodnik](earner-secrets.md)).
- **Ustawienia kontenerów aplikacji zarobkowych.** Worker odbiera wszystkie uprawnienia (capabilities), a potem przywraca te, które katalog wymienia dla usługi. Ustawia `no-new-privileges` i limit pids oraz odrzuca kontenery uprzywilejowane ([kod][cp-hardening], [kod][cp-privileged], [domyślne zabezpieczenia](security-defaults.md)). Mysterium działa we własnej przestrzeni nazw sieci na bridge'u za barierą z `NET_ADMIN`, `SETUID` i `SETGID`, na obrazie przypiętym przez digest ([katalog][cp-myst]). Opcjonalne środowisko uruchomieniowe gVisor może dodać jądro w przestrzeni użytkownika ([środowiska uruchomieniowe](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **Gniazdo Dockera.** Od v1.71.0 worker nie ma gniazda. Trzyma je socket proxy: `drumsergio/cashpilot-socket-proxy` z polityką sockguard wbudowaną w obraz ([compose][cp-sock]). Zabezpieczeniem jest jego filtrowanie. Jego montowanie `:ro` nim nie jest, bo montowanie gniazda Unix tylko do odczytu nadal pozwala na pełne API Dockera. Worker dostaje przefiltrowaną kopię, która odrzuca kontenery uprzywilejowane, montowanie `/` lub gniazda oraz uprawnienia (capabilities) i urządzenia spoza katalogu ([socket proxy](security-defaults.md#docker-socket-proxy)). Aplikacja zarobkowa nigdy nie dostaje gniazda ([kod][cp-mounts]). Od sockguard 2.4.10 proxy montuje ścieżkę hosta z listy tylko jako nią samą, więc dowiązanie symboliczne podłożone w dozwolonym folderze nigdzie nie prowadzi, a od v4.0.2 `cashpilot-socket-proxy` przy starcie odrzuca zagnieżdżone ścieżki w `CASHPILOT_PROXY_BIND_MOUNTS` i `CASHPILOT_COMPOSE_DIR` ([szczegóły](security-defaults.md#docker-socket-proxy)). Listingi TrueNAS i Cosmos oraz worker Unraid zainstalowany przed szablonem z proxy nadal montują w workerze surowe gniazdo ([sklepy z aplikacjami](app-stores.md)).
- **Izolacja LAN.** Domyślnie włączona od v1.70.0, w nowych instalacjach i w zaktualizowanych instalacjach bez aplikacji zarobkowej na domyślnym bridge'u Dockera. Worker umieszcza aplikacje zarobkowe na własnym bridge'u i zapisuje dla niego tabelę zapory ([kod][cp-fence]). Tabela odrzuca zakresy prywatne, zakres tailnetu, metadane chmury, podsieci podłączone do hosta i sam host. Przy włączonym wykrywaniu publicznego IP odrzuca też publiczny IP domu ([izolacja](isolation.md#lan-isolation-by-default)). Zaktualizowana instalacja, której aplikacje zarobkowe już są na domyślnym bridge'u, zostaje tam, dopóki nie naciśniesz **Turn on isolation** (Włącz izolację). `CASHPILOT_ISOLATION=off` ją wyłącza. Przy ustawionym `CASHPILOT_CONTAINER_NETWORK` CashPilotClub nie zapisuje bariery dla tej sieci, a reguły zapory należą do ciebie. Na Podmanie nie ma bariery, a strona floty to pokazuje ([tryby](isolation.md#modes), [kod][cp-fence-mode]). Od 2.0.7 Mysterium też jest za barierą. Węzeł wdrożony w wersji do 2.0.6 włącznie zostaje w sieci hosta, dopóki nie wdrożysz go ponownie ([Mysterium za barierą](mysterium-fence.md)). Test pokazuje, do czego aplikacje zarobkowe mają dostęp ([test](isolation-check.md)).
- **Połączenia wychodzące.** Poza samymi aplikacjami CashPilotClub łączy się z:
    - wydaniami na GitHubie, raz dziennie, żeby sprawdzić aktualizacje (`CASHPILOT_UPDATE_CHECK=off` to wyłącza, [kod][cp-update]).
    - `api.ipify.org`, `ifconfig.me` lub `icanhazip.com` raz na godzinę z każdego workera, po jego publiczny IP (`CASHPILOT_EGRESS_DETECT=off` to wyłącza, [kod][cp-egress]).
    - CoinGecko i Frankfurter, po kursy wymiany ([kod][cp-rates]).
    - mempool.space, api.kaspa.org i publicznymi węzłami RPC Ethereum, Ethereum Classic, Polygon i Solany, po [salda on-chain](onchain.md).
    - iptoasn.com, po tabelę nazw sieci CashPilotClub, najwyżej raz w tygodniu, gdy worker ma włączoną [aktywność](activity.md#network-names-and-countries) lub sprawdzanie IP nie jest wyłączone ([kod][cp-ipgeo]).
    - GitHubem (raw.githubusercontent.com), check.torproject.org i spamhaus.org, po listy [jakości IP](ip-quality.md), najwyżej raz dziennie (lista Tor co 6 godzin). Żaden adres wyjściowy nie jest wysyłany. Settings → IP checks → Off (Ustawienia → Sprawdzanie IP → Wyłączone) to wyłącza.
    - proxycheck.io, api.ipapi.is i api.abuseipdb.com, tylko gdy właściciel przełączy sprawdzanie IP na tryb online. Każdy z nich dostaje adres wyjściowy, który sprawdza ([jakość IP](ip-quality.md#the-online-services)).
    - każdym dostawcą, dla kolektorów.

    Panel sam serwuje swoje czcionki i Chart.js, więc wyświetlenie strony nie łączy się z żadnym CDN.

W kodzie, który przeczytaliśmy, żaden z projektów nie wysyła telemetrii użytkowania. Zamkniętej binarki IGM nie dało się przeczytać.

Każdy z tych projektów przekazuje kontenerom dane logowania aplikacji jako zmienne środowiskowe, a InternetIncome część z nich także jako argumenty polecenia, więc na hoście, który uruchamia aplikacje, są one jawnym tekstem w konfiguracji kontenera Dockera (`Env` i `Args` w `docker inspect`), czytelnym dla każdego z dostępem do Dockera. Od v3.1.0 CashPilotClub może opcjonalnie trzymać hasła większości aplikacji zarobkowych z katalogu poza tą konfiguracją (zobacz uwagi do kolumny CashPilotClub). Wiersz „Dane logowania w spoczynku” opisuje tylko zapisaną kopię.

## Jak liczyliśmy { #how-we-counted }

- **CashPilotClub.** Usługi w katalogu ze statusem active lub beta i obrazem Dockera, bez mocy obliczeniowej GPU i pul wydobywczych. Liczba na tej stronie pochodzi z `cashpilot-tools-catalog generate-readme-tables`, a CI kończy się błędem, jeśli się rozjedzie.
- **money4band 5.0.0.** Jeden plik JSON na aplikację w `config/catalog/supported/`: 15. „35 apps” z README liczy też katalog społeczności, który jest domyślnie wyłączony ([konfiguracja][m4b-community]), aplikacje bez obrazu Dockera i aplikacje porzucone.
- **IGM.** Wpisy w `apps.json`: 20, wszystkie włączone. Kontener proxy, Watchtower i kontenery pomocnicze do odbierania nagród nie są liczone.
- **InternetIncome.** Każdy blok komentarza `# Starting ... container` w `internetIncome.sh`, poza blokami proxy i Watchtower: 26. Bloki Chrome i Firefox Ebesuchera to jedna aplikacja, podobnie EarnFM i EarnFM Fleetshare, które używają tego samego konta EarnFM. Blok rozszerzeń Depin uruchamia Grass i Gradient ([skrypt][ii-depin]), czyli dwie aplikacje. Łącznie 25. Tabela w README wymienia 30 aplikacji, niektóre tylko z linkiem do rejestracji.
- **CashFactory.** Usługi zarobkowe w `docker-compose.yml`: 11. Portainer, serwer WWW i dwa Watchtowery nie są liczone. Jedna usługa jest zakomentowana.
- **Dodatki HA.** Foldery dodatków z plikiem konfiguracyjnym: 10. Dziewięć używa `config.yaml`, a EarnFM używa `config.yml` ([EarnFM][ha-earnfm]).
- **Martwi dostawcy.** Dostawca liczy się jako martwy, gdy nasza strona [wycofanych usług](discontinued-services.md) wymienia go jako martwego. Pawns też się liczy: jego własna strona mówi, że nie oferuje już udostępniania przepustowości ([Pawns][pawns-end]). Każdą listę sprawdziliśmy 2026-12-09.

Nie sprawdzaliśmy, czy każda aplikacja z każdej listy nadal wypłaca.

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
