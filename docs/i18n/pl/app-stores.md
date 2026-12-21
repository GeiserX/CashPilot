---
source_hash: 66d4fbfd102f
---
# Sklepy z aplikacjami { #app-stores }

CashPilotClub możesz zainstalować ze sklepu z aplikacjami kilku systemów dla serwerów domowych.
Pakiety z lokalnym workerem instalują panel (`drumsergio/cashpilot`) i workera
(`drumsergio/cashpilot-worker`), który uruchamia i zatrzymuje kontenery
usług. Szablony Unraid oraz pakiety CasaOS i Runtipi instalują też
socket proxy Dockera z `docker-compose.yml`, więc ich worker
nigdy nie trzyma surowego gniazda Dockera. Aplikacja TrueNAS i
pakiet w otwartym pull requeście do sklepu CasaOS nadal montują gniazdo
Dockera bezpośrednio w workerze.

Niezależnie od sklepu, trzymaj panel w swojej sieci LAN lub VPN. Panel może wydawać polecenia
workerowi, a worker steruje Dockerem na hoście. Tam, gdzie worker sam trzyma
gniazdo, oznacza to uprawnienia roota na hoście.

## Dostępne już dziś { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid wymaga licencji. Jeśli jeszcze jej nie masz, możesz ją kupić przez nasz [link polecający](https://unraid.net/pricing?via=b4de8c). Link polecający: CashPilotClub otrzymuje 10% ceny licencji, bez dodatkowych kosztów dla ciebie.

Wyszukaj **CashPilotClub** w zakładce Apps i zainstaluj trzy szablony:
`cashpilot` (panel), `cashpilot-socket-proxy` i `cashpilot-worker`.

1. Zainstaluj `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). To jedyny kontener, który montuje `/var/run/docker.sock`, tylko do odczytu, nie ma sieci i ma politykę sockguard wraz z jej skrótem wbudowaną w obraz.
2. Zainstaluj `cashpilot`, a potem `cashpilot-worker`. Ustaw ten sam `CASHPILOT_API_KEY` w obu. Worker i proxy współdzielą folder hosta `/var/run/cashpilot-docker`, w którym proxy udostępnia filtrowany socket i zapisuje `policy.digest`.

Worker domyślnie odgradza barierą swoje aplikacje zarobkowe od twojej sieci LAN (**LAN isolation** ma wartość
`auto`). Ustaw **Settings**, **Docker**, **Preserve user defined networks** na
**Yes**, inaczej po każdym restarcie aplikacje zarobkowe pozostaną wyłączone, dopóki worker
ich nie przeniesie z powrotem.

Instalacja sprzed proxy zostawia swojego workera na surowym gnieździe, ponieważ
Community Applications nigdy nie zmienia zainstalowanego kontenera. Aby go przenieść:

1. Zatrzymaj `cashpilot-worker`.
2. Oznacz etykietami to, co utworzył stary worker, aby worker nadal mógł tym zarządzać
   za proxy. To polecenie uruchamia się raz z surowym gniazdem i kończy działanie:

   Ten krok uruchamia narzędzie migracji z 3.x, więc używa tagu workera `3` (najnowsze wydanie 3.x). Obrazy workera 4.x go nie zawierają.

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

1. Zatrzymaj `cashpilot-worker`.
2. Edytuj `cashpilot-socket-proxy`, ustaw **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) na wersję docelową i kliknij **Apply**. Jeśli aktualizujesz z 3.x, wyczyść też **Post Arguments** (`serve --config /config/sockguard.yaml`) i usuń nieużywaną ścieżkę `/config` **Policy**. Kroki są w UPGRADING.md: https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. Edytuj `cashpilot-worker`, ustaw **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) na tę samą wersję i kliknij **Apply**.
4. Ustaw **Repository** panelu (`drumsergio/cashpilot:X.Y.Z`) na tę samą wersję i kliknij **Apply**.

### TrueNAS SCALE { #truenas-scale }

CashPilotClub jest w pociągu **community** TrueNAS. Otwórz Apps, potem Discover Apps,
i wyszukaj **CashPilotClub**.

Definicja aplikacji jest utrzymywana w
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot i przypina
dokładny digest obrazu. Własne boty TrueNAS przenoszą ją na nowe wydania, więc może
być kilka wydań za najnowszym CashPilotClub.

## Czeka na przegląd { #waiting-for-review }

### CasaOS { #casaos }

Pull request do sklepu z aplikacjami CasaOS jest otwarty:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Dopóki nie zostanie scalony, zainstaluj CashPilotClub jako własną aplikację: w CasaOS wybierz App Store,
potem Custom Install, potem Import, i wklej zawartość
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Wymaga to CasaOS 0.4.5 lub nowszego: od tego wydania jego menedżer aplikacji opiera się na
Docker Compose 2.23, który czyta z pliku politykę socket proxy.
Starsze wersje ją pomijają i worker nie może wtedy połączyć się z Dockerem.

Ten plik przypina dokładne wydanie. Zanim go zaimportujesz, ustaw oba tagi obrazów
(`drumsergio/cashpilot` i `drumsergio/cashpilot-worker`) na najnowsze
wydanie z https://github.com/GeiserX/CashPilot/releases. Polityka proxy
w pliku śledzi `main`; jeśli strona stanu workera mówi, że jego polityka jest
nieaktualna, zaimportuj plik ponownie.

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

Pakiet CashPilotClub dla Umbrel instaluje panel przez bramę aplikacji Umbrel. Przy pierwszym uruchomieniu użyj hasła pokazanego przez Umbrel jako tokena konfiguracji CashPilotClub. Wybierz własne hasło właściciela CashPilotClub. Aby uruchomić usługi, połącz na stronie Flota workera z osobnego komputera z Linuksem lub maszyny wirtualnej.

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
