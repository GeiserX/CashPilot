---
source_hash: 0aca8b8904ef
---
# Sklepy z aplikacjami { #app-stores }

CashPilotClub możesz zainstalować ze sklepu z aplikacjami kilku systemów dla serwerów domowych.
Pakiety z lokalnym workerem instalują panel (`drumsergio/cashpilot`) i workera
(`drumsergio/cashpilot-worker`), który uruchamia i zatrzymuje kontenery
usług. Szablony Unraid, aplikacja Umbrel oraz pakiety CasaOS i Runtipi instalują też
socket proxy Dockera z `docker-compose.yml`, więc ich worker
nigdy nie trzyma surowego gniazda Dockera. Aplikacja TrueNAS, pozycja w Cosmos i
pakiet w otwartym pull requeście do sklepu CasaOS nadal montują gniazdo
Dockera bezpośrednio w workerze.

Niezależnie od sklepu, trzymaj panel w swojej sieci LAN lub VPN. Panel może wydawać polecenia
workerowi, a worker steruje Dockerem na hoście. Tam, gdzie worker sam trzyma
gniazdo, oznacza to uprawnienia roota na hoście.

## Dostępne już dziś { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid wymaga licencji. Jeśli jeszcze jej nie masz, możesz ją kupić przez nasz [link polecający](https://unraid.net/pricing?via=b4de8c). Link polecający: CashPilotClub może otrzymać prowizję bez dodatkowych kosztów dla Ciebie.

Wyszukaj **CashPilot** w zakładce Apps i zainstaluj trzy szablony:
`cashpilot` (panel), `cashpilot-socket-proxy` i `cashpilot-worker`.

1. Zainstaluj `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). To jedyny kontener, który montuje `/var/run/docker.sock`, tylko do odczytu, nie ma sieci i ma politykę sockguard wraz z jej skrótem wbudowaną w obraz.
2. Zainstaluj `cashpilot`, a potem `cashpilot-worker`. Ustaw ten sam `CASHPILOT_API_KEY` w obu. Worker i proxy współdzielą folder hosta `/var/run/cashpilot-docker`, w którym proxy udostępnia filtrowany socket i zapisuje `policy.digest`.

W nowej instalacji worker domyślnie odgradza barierą swoje aplikacje zarobkowe od twojej sieci LAN (**LAN isolation** ma wartość
`auto`). Ustaw **Settings**, **Docker**, **Preserve user defined networks** na
**Yes**, inaczej po każdym restarcie aplikacje zarobkowe pozostaną wyłączone, dopóki worker
ich nie przeniesie z powrotem.

Instalacja sprzed proxy zostawia swojego workera na surowym gnieździe, ponieważ
Community Applications nigdy nie zmienia zainstalowanego kontenera. Aby go przenieść:

1. Zatrzymaj `cashpilot-worker`.
2. Oznacz etykietami to, co utworzył stary worker, aby worker nadal mógł tym zarządzać
   za proxy. To polecenie uruchamia się raz z surowym gniazdem i kończy działanie:

   Ten przykład używa workera 3.x do migracji przed aktualizacją.
   Worker 4.0 również wykonuje tę migrację. Jego polecenie `python -m app.owner_migrate`
   wywołuje `cashpilot migrate-owners`.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Zachowuje kopię każdego przenoszonego woluminu jako `<volume>-pre-isolation`.
   Sprawdź, czy się powiodło: `echo $?` uruchomione zaraz po nim musi wypisać `0`. Jeśli
   wypisze cokolwiek innego, przeczytaj wynik polecenia, usuń przyczynę i uruchom
   to samo polecenie ponownie. Każdy krok jest zapisywany w folderze
   `cashpilot-migrate`, więc ponowne uruchomienie dokończy to, co zaczęło nieudane uruchomienie. Nie instaluj
   proxy, dopóki polecenie nie zakończy się kodem `0`.

   Następnie przeczytaj ostatni wiersz jego wyniku. *Migration complete* oznacza, że
   worker może zarządzać wszystkim za proxy. *Migration done, with N
   thing(s) left as they were* oznacza, że polecenie znalazło coś, czego nie mogło
   przenieść, na przykład wolumin lub sieć, z których korzysta też kontener niewdrożony
   przez workera. Wiersze nad nim wymieniają każdy taki element i polecenie, które
   go zwalnia. Uruchom te polecenia i ponownie migrację, aż ostatni wiersz
   będzie brzmiał *Migration complete*. Element pozostawiony bez zmian nadal działa, ale
   worker nie może nim zarządzać za proxy.
3. Zainstaluj `cashpilot-socket-proxy` jak wyżej.
4. Edytuj `cashpilot-worker`: usuń ścieżkę **Docker Socket** i dodaj z bieżącego szablonu ścieżkę **Filtered socket**, `DOCKER_HOST` oraz dodatkowy parametr `--label cashpilot.deployed-by=worker`. Albo usuń kontener i zainstaluj szablon ponownie z tym samym folderem **Data**. Ustaw **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) na tę samą wersję `X.Y.Z` co proxy. Ustaw **Repository** panelu na `drumsergio/cashpilot:X.Y.Z`.

Szablony z https://github.com/GeiserX/CashPilot/tree/main/unraid przypinają panel, socket proxy i workera do dokładnego wydania. Zainstalowane kontenery zachowują zapisane tagi obrazów. Aby zaktualizować:

1. Najpierw zrób kopię zapasową. Postępuj zgodnie z sekcją [Zrób kopię zapasową, zanim cokolwiek zmienisz](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). Automatyczna kopia zapasowa jest na tym samym dysku co dane, więc nie zastępuje tej kopii. W Unraid kontener panelu nazywa się `cashpilot`: tam, gdzie polecenie kopii zapasowej zawiera `cashpilot-ui`, wpisz `cashpilot`. Tam, gdzie krok używa `docker compose stop`, zatrzymaj zamiast tego kontenery na stronie **Docker**.
2. Zatrzymaj `cashpilot-worker`.
3. Ustaw **Repository** panelu (`drumsergio/cashpilot:X.Y.Z`) na wersję docelową i kliknij **Apply**.
4. Edytuj `cashpilot-socket-proxy`, ustaw **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) na wersję docelową i kliknij **Apply**. (Jeśli aktualizujesz z 3.x, wyczyść też **Post Arguments** `serve --config /config/sockguard.yaml` i usuń nieużywaną ścieżkę `/config` **Policy**; zobacz `UPGRADING.md`.)
5. Edytuj `cashpilot-worker`, ustaw **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) na tę samą wersję i kliknij **Apply**.
6. Jeśli masz workery na innych hostach, kopia zapasowa zatrzymała także je. Zaktualizuj je i uruchom ponownie: [Zaktualizuj każdego workera i jego proxy gniazda](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub jest w pociągu **community** TrueNAS. Otwórz Apps, potem Discover Apps,
i wyszukaj **CashPilot**.

Definicja aplikacji jest utrzymywana w
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) i przypina
dokładny digest obrazu. Własne boty TrueNAS przenoszą ją na nowe wydania, więc może
być kilka wydań za najnowszym CashPilotClub.

Obecnie jej worker montuje gniazdo Dockera bezpośrednio, bez socket proxy.
Katalog TrueNAS odrzucił proxy dla tej jednej aplikacji
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): chce jednego rozwiązania socket proxy
dla wszystkich aplikacji w katalogu, które używają gniazda Dockera. Dopóki ono nie powstanie,
zainstaluj przez Docker Compose, jeśli chcesz mieć proxy
([Pierwsze kroki](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub jest w sklepie Cosmos ServApps pod nazwą **CashPilot**.
Pozycja znajduje się we własnym repozytorium tego sklepu, w
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
i obecnie pozostaje w tyle za naszymi innymi sposobami instalacji:

- Uruchamia `drumsergio/cashpilot:latest` i `drumsergio/cashpilot-worker:latest`,
  więc instalacja dostaje tę kompilację, na którą te tagi akurat wskazują.
- Montuje `/var/run/docker.sock` bezpośrednio w workerze, bez socket
  proxy. Worker ma tam uprawnienia roota na hoście.

Pull request, który dodaje socket proxy i przypina tagi obrazów, czeka
na przegląd ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Dopóki nie zostanie scalony, zainstaluj zamiast tego przez Docker Compose
([Pierwsze kroki](getting-started.md)).

### Umbrel { #umbrel }

Dodaj społecznościowy sklep z aplikacjami GeiserX w umbrelOS: otwórz App Store, kliknij
menu **⋯**, wybierz **Community App Stores** i wklej
https://github.com/GeiserX/umbrel-app-store

Następnie zainstaluj CashPilotClub z tego sklepu. Instaluje on panel, socket proxy
Dockera i workera o nazwie `umbrel`, więc możesz wdrażać aplikacje zarobkowe na
samym Umbrelu. Tylko proxy montuje gniazdo Dockera systemu umbrelOS, tylko do odczytu, a
aplikacje zarobkowe są odgrodzone barierą od twojej sieci LAN i od Umbrela. Umbrel aktualizuje
workera razem z aplikacją. Workery na innych maszynach mogą dołączyć ze strony
Flota.

Przy pierwszym uruchomieniu użyj hasła pokazanego przez Umbrel jako tokena konfiguracji
CashPilotClub. Następnie wybierz własne hasło właściciela CashPilotClub.

Zanim odinstalujesz aplikację, usuń z panelu każdą aplikację zarobkową.
umbrelOS odinstalowuje aplikację bez kroku, który mógłby usunąć aplikacje zarobkowe, więc
działałyby one dalej bez workera, który utrzymuje ich barierę.
[Całkowite usunięcie CashPilotClub](uninstall.md#umbrel) usuwa wszystkie, które pozostały.

## Czeka na przegląd { #waiting-for-review }

### CasaOS { #casaos }

Pull request do sklepu z aplikacjami CasaOS jest otwarty:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Dopóki nie zostanie scalony, zainstaluj CashPilotClub jako własną aplikację: w CasaOS wybierz App Store,
potem Custom Install, potem Import, i wklej zawartość
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Użyj CasaOS 0.4.5 lub nowszego.

Plik przypina panel, socket proxy i workera do tego samego dokładnego
wydania. Utrzymuj wszystkie trzy tagi zgodne ze sobą. Obraz proxy zawiera politykę
dla tego workera.

## Przygotowane, jeszcze niezgłoszone { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Pakiet jest gotowy w
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
ale jeszcze nie ma go w sklepie z aplikacjami Runtipi. Aby użyć go już teraz, dodaj sklep
z aplikacjami GeiserX w Runtipi, w **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Jego aplikacja CashPilotClub instaluje to samo socket proxy. Zachowuje nazwy usług
i foldery danych swoich starszych wersji, więc aktualizacja zastępuje je na miejscu.

## Inne systemy { #other-systems }

W każdym innym systemie użyj `docker-compose.yml` z repozytorium, jak w
[Pierwszych krokach](getting-started.md).
