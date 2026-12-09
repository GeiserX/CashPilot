---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Kategoria:** Udostępnianie przepustowości | **Stan:** Aktywna
>
> **Strona internetowa:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

## Opis { #description }

MystNodes (Mysterium Network) to zdecentralizowana sieć VPN i proxy oparta na technologii blockchain. Zarabiasz tokeny MYST, uruchamiając węzeł, który świadczy użytkownikom usługi VPN, proxy i pobierania danych. Wymaga uprawnień NET_ADMIN, SETUID i SETGID oraz urządzenia TUN, którego używa we własnej przestrzeni nazw sieci na moście aplikacji zarobkowej za barierą. Zawiera wbudowany interfejs webowy do zarządzania węzłem. Działa zarówno na łączach domowych, jak i VPS, ale bonus za polecenie jest wypłacany tylko dla węzłów z domowym adresem IP.

## Szacowane zarobki { #earning-estimates }

| Wskaźnik | Wartość |
|--------|-------|
| Miesięczny zakres | 0–10 $ (szacunkowo) |
| Na | urządzenie |
| Minimalna wypłata | 5 MYST |
| Częstotliwość wypłat | Automatyczne rozliczenie on-chain za każdym razem, gdy węzeł ma 5 MYST nierozliczonych środków |
| Metody płatności | Kryptowaluty |

> Zarobki w tokenach MYST. Na domowych adresach IP są znacznie wyższe. WebUI węzła do zarządzania jest dostępne na porcie 4449, publikowanym wyłącznie na maszynie, na której działa (127.0.0.1); z innej maszyny najpierw otwórz tunel SSH (`ssh -L 4449:127.0.0.1:4449 <host>`, a następnie przejdź do `http://127.0.0.1:4449`) albo postaw przed nim reverse proxy (zobacz **Adres WebUI** poniżej). VPS-y są akceptowane. Ważne: po pierwszym uruchomieniu ustaw przez WebUI lub CLI węzła portfel beneficjenta (rozliczeń) zgodny z twoim kontem mystnodes.com -- to połączy zarobki on-chain z panelem w chmurze.

> **Jeden węzeł na publiczny adres IP.** Mysterium ściśle wymusza jeden aktywny węzeł na publiczny adres IP. Dodatkowe węzły na tym samym adresie IP są widoczne jako offline i nic nie zarabiają. Nie uruchamiaj węzła na telefonie, jeśli węzeł Dockera już działa w tej samej sieci. Dla dodatkowych węzłów użyj osobnych publicznych adresów IP (np. podwójnego WAN lub różnych lokalizacji). Flota ostrzega przed wdrożeniem drugiego węzła za adresem, który już ma jeden.

> **Zalecane przekierowanie portów.** Przekieruj zakres UDP węzła, aby zmaksymalizować zarobki; zobacz **Przekierowanie portów** poniżej. Bez niego wiele sesji VPN i proxy nie może się połączyć, co zmniejsza dochód. Węzeł działa na moście CashPilotClub za barierą albo w twojej własnej sieci (`CASHPILOT_CONTAINER_NETWORK`), w której reguły zapory musisz zapewnić samodzielnie (zobacz [Izolacja](../isolation.md)), z uprawnieniami `NET_ADMIN`, `SETUID` i `SETGID`.

## Wypłaty { #cashing-out }

Nie ma przycisku do kliknięcia. Każdy węzeł samodzielnie dokonuje rozliczenia na Polygon, gdy ma 5 MYST nierozliczonych środków, a około 21% idzie na opłaty (20% opłaty Hermes plus niewielka opłata transakcyjna), więc przy każdym rozliczeniu do portfela beneficjenta trafia około 3,9 MYST. TequilAPI każdego węzła wymienia jego rozliczenia pod /transactor/settle/history. Wartość „total earnings” w MystNodes obejmuje wyłącznie ostatnie 30 dni; nie jest ani saldem, ani sumą całkowitą. Bonusowe MYST z programu nagród MystNodes nie rozlicza się samodzielnie: odbierz je na stronie Rewards w ciągu 30 dni od dystrybucji, zgodnie z centrum pomocy MystNodes.

## Wymagania { #requirements }

| Wymaganie | Wartość |
|-------------|-------|
| Domowy adres IP | Nie |
| Minimalna przepustowość | Brak |
| Wymagane GPU | Nie |
| Minimalna przestrzeń dyskowa | Brak |
| Obsługiwane platformy | Docker, Windows, Macos, Linux, Android, Browser-Extension |

## Instrukcja konfiguracji { #setup-instructions }

### 1. Utwórz konto { #1-create-an-account }

Zarejestruj się w [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE).

<small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

### 2. Uzyskaj dane logowania { #2-get-your-credentials }

Sam węzeł nie potrzebuje danych logowania, a oba jego ustawienia mają wartości domyślne. CashPilotClub loguje się do MystNodes adresem e-mail i hasłem twojego konta w **Settings → Earnings collection** (Ustawienia → Zbieranie zarobków); saldo i suma całkowita pochodzą z samego węzła, który odczytuje worker.

### 3. Wdróż za pomocą CashPilotClub { #3-deploy-with-cashpilot }

W interfejsie webowym CashPilotClub otwórz **Catalog** (Katalog) i kliknij **Add** (Dodaj) w wierszu **MystNodes** albo kliknij **+ Add service** (+ Dodaj usługę) na górnym pasku i wybierz usługę tam. Oba pola mają działające wartości domyślne, więc możesz po prostu kliknąć **Deploy MystNodes** (Wdróż MystNodes).

## Konfiguracja Dockera { #docker-configuration }

- **Obraz:** `mysteriumnetwork/myst`
- **Platformy:** linux/amd64, linux/arm64, linux/arm/v7

### Zmienne środowiskowe { #environment-variables }

| Zmienna | Domyślnie | Działanie |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | Adresy hosta, na których publikowane jest WebUI węzła (port 4449). Oddzielone przecinkami, bez spacji. |
| `UDP_PORTS` | `23000:23029` | Porty UDP używane przez węzeł do sesji, w formacie `start:end`. Przekieruj ten sam zakres. Zachowaj go poniżej 32768 (zobacz *Przekierowanie portów*). Aby po zmianie wrócić do wartości domyślnej, usuń usługę z tej maszyny (jej wolumen danych pozostanie) i wdróż ponownie. |

### Przekierowanie portów { #port-forwarding }

Każda sesja najpierw próbuje połączyć się z węzłem bezpośrednio w jego zakresie UDP,
a gdy to się nie udaje, przechodzi do hole punching, z którym wielu kupujących ma problem.
Węzeł używa wyłącznie zakresu w `UDP_PORTS` (domyślnie `23000:23029`), więc przekieruj dokładnie ten
zakres. Utwórz jedną regułę na routerze:

| Pole | Wartość |
|---|---|
| Protokół | UDP |
| Porty zewnętrzne | 23000-23029 (twój `UDP_PORTS`) |
| Porty wewnętrzne | takie same, 23000-23029 |
| Wewnętrzny adres IP | adres LAN maszyny, na której działa węzeł |

Przed wybraniem zakresu przeczytaj
[Wybór zakresu portów UDP](../mysterium-fence.md#choosing-the-udp-port-range):
jeden port zajęty przez inny program uniemożliwia uruchomienie węzła, a
zakres znajdujący się w zakresie portów efemerycznych Linuksa może zostać losowo zajęty. Przenosisz
węzeł wdrożony w wersji do 2.0.6 włącznie? Postępuj zgodnie z przewodnikiem
[Przenoszenie węzła Mysterium za barierę](../mysterium-fence.md).

Nadaj tej maszynie stały adres LAN (rezerwację DHCP), inaczej po zmianie dzierżawy reguła będzie wskazywać
na niewłaściwy host. UPnP nie działa: węzeł znajduje się za barierą LAN,
która odcina router, więc węzeł nie może poprosić go o przekierowanie.
Przekieruj zakres ręcznie. DMZ jest ostatecznością. DMZ routera kieruje
cały pozostały ruch przychodzący do hosta węzła, co może ujawnić w internecie inne usługi
na tej maszynie. Używaj DMZ wyłącznie na dedykowanym hoście bez innych
nasłuchujących usług albo z zaporą hosta blokującą ruch przychodzący spoza
zakresu UDP węzła.

Węzeł działa na moście CashPilotClub za barierą, a worker publikuje zakres
1:1 na maszynie (`23000/udp` na `23000/udp` i tak dalej), więc przekierowanie
na routerze wygląda tak samo jak wtedy, gdy węzeł współdzielił sieć hosta.

Zachowaj zakres poniżej 32768. Porty od 32768 do 60999 to zakres efemeryczny Linuksa: dowolny program na maszynie (zapytanie DNS, klient gry, przeglądarka) może na chwilę zająć jeden z nich. W sieci hosta węzeł po prostu pomijał zajęty port, ale Docker publikuje zakres jako całość, więc jeden zajęty port powoduje niepowodzenie startu węzła. Worker przywraca wtedy poprzedni węzeł i wskazuje, który port był zajęty.

Każda sesja zajmuje około dwóch portów, więc domyślne 30 portów obsługuje około 15
sesji jednocześnie, czyli więcej niż otrzymuje domowy węzeł. Zakres od 20 do 30 portów
wystarczy. Szerszy kosztuje więcej i niczego nie naprawia. Przy domyślnym
proxy userland Dockera każdy opublikowany port kosztuje około 2,5 MB pamięci (Docker
uruchamia dwa małe procesy proxy na port; dla 101 portów zmierzono około 250 MB);
przy `"userland-proxy": false` takich procesów nie ma. W obu przypadkach
start i usuwanie węzła trwają dłużej z każdym portem: 101 portów uruchamiało się 3,7 s i
usuwało 7,1 s, 300 odpowiednio 11,7 s i 19,2 s, a 1000 odpowiednio 51 s i
84 s. CashPilotClub akceptuje zakres najwyżej 300 portów. Węzeł, który już działa
z szerszym zakresem, nadal działa, ale jego ponowne wdrożenie zostanie odrzucone, dopóki
zakres nie zostanie zawężony. Jeśli wszystkie sesje węzła zawodzą, nie oznacza to braku portów; zobacz
[Routery, które zmieniają źródłowe porty UDP](#routers-that-rewrite-udp-source-ports).
Do wersji 2.0.6 włącznie wartością domyślną był `56000:56100`, a w wersjach 2.0.7 i 2.1.0 `56000:56029`, oba wewnątrz zakresu efemerycznego. Przy ponownym wdrożeniu węzeł zachowuje
zapisany zakres, chyba że jest on szerszy niż
300 portów. Aby go przenieść, ustaw `UDP_PORTS` na
wolny zakres poniżej 32768 inny niż domyślny, na przykład `23100:23129`, odpowiednio zmień
przekierowanie na routerze i wdróż ponownie. Wartość równa domyślnej jest odczytywana
jako pole pozostawione bez zmian, więc zapisany zakres pozostałby. Aby użyć
samej wartości domyślnej, usuń usługę z tej maszyny (jej wolumen danych pozostanie)
i wdróż ponownie.

Możesz też zachować zapisany zakres i zarezerwować go na hoście, aby jądro przestało
przydzielać jego porty innym programom, a następnie wdrożyć ponownie bez zmian na
routerze. Dla
`56000:56100` na maszynie z węzłem najpierw odczytaj
`sysctl net.ipv4.ip_local_reserved_ports`: jeśli zawiera już zakresy, dodaj
`56000-56100` do nich, oddzielając przecinkami, i użyj całej tej listy w obu
poniższych poleceniach, inaczej pierwsze usunie istniejące rezerwacje.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

Plik w `/etc/sysctl.d/` zachowuje rezerwację po restarcie. Rezerwacja tylko
powstrzymuje jądro przed samodzielnym przydzielaniem tych portów: program na maszynie,
który powiąże jeden z nich według numeru, nadal go zajmie, a start węzła nie powiedzie się jak
wcześniej. Worker nie może odczytać ustawienia hosta (działa we własnej sieci,
która ma własną kopię), więc ostrzeżenie Floty o zakresie pozostaje po jego
zarezerwowaniu; mimo to po rezerwacji wdróż ponownie.

**Inny plik sysctl może cofnąć rezerwację przy starcie.** Pliki są odczytywane
po kolei i obowiązuje ostatni, który ustawia `net.ipv4.ip_local_reserved_ports`. Jeśli
plik występujący później w kolejności, na przykład `99-something.conf`, również ustawia tę wartość dla innego
programu, twoja rezerwacja zniknie po następnym restarcie, bez żadnego komunikatu.
Znajdź każdy plik, który ją ustawia:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

W pierwszym wyniku linia `reserved_ports` należy do nagłówka bezpośrednio nad nią.

Umieść całą połączoną listę w jednym pliku, zakomentuj linię w każdym innym
pliku, który ją ustawia, i po następnym restarcie ponownie odczytaj `sysctl net.ipv4.ip_local_reserved_ports`.
Jeśli inny plik należy do pakietu lub narzędzia, które go nadpisuje, twoja zmiana się nie utrzyma:
zamiast tego nadaj swojemu plikowi nazwę występującą później w kolejności, aby połączona lista była odczytywana ostatnia.
W przypadku `systemd-sysctl` (pierwsze polecenie powyżej) wygrywa ostatni plik w jego wyniku;
odczytuje on `/etc/sysctl.conf` tylko przez link `99-sysctl.conf`, więc plik o nazwie
występującej po nim, na przykład `zz-mysterium.conf`, nadal go nadpisuje. W przypadku
`sysctl --system` bez systemd `/etc/sysctl.conf` jest odczytywany po wszystkich
katalogach i żadna nazwa pliku nie występuje po nim: jeśli drugie ustawienie znajduje się tam,
umieść połączoną listę w tej linii. Jeśli narzędzie nadpisuje sam plik `/etc/sysctl.conf`,
ustaw połączoną listę we własnych ustawieniach tego narzędzia, inaczej następne nadpisanie usunie
twoją rezerwację.

**Własna zapora w `DOCKER-USER` może odrzucać sesje.** Gdy węzeł znajduje się
na moście CashPilotClub, pakiety klientów do jego zakresu UDP są przekierowywane
do kontenera, a nie dostarczane bezpośrednio do hosta. Przechodzą przez łańcuch
`DOCKER-USER` Dockera. Jeśli twój łańcuch kończy się regułą odrzucającą ruch przychodzący
z internetu, na przykład `-i <wan interface> -j DROP`, każda sesja do
przekierowanego zakresu zostanie tam odrzucona. Dodaj regułę bezpośrednio nad tym odrzuceniem,
z własnym interfejsem i zakresem oraz poniżej wszystkich istniejących reguł odmowy,
aby nadal działały. Zwraca ona pakiet do własnych reguł Dockera,
zamiast go akceptować, więc filtr Dockera dla nieopublikowanych portów nadal
obowiązuje. Znajdź pozycję odrzucenia poleceniem
`sudo iptables -L DOCKER-USER --line-numbers` i wstaw regułę pod tym numerem. `cp-isolated` to mostek tworzony przez CashPilotClub; we
własnej sieci (`CASHPILOT_CONTAINER_NETWORK`) użyj mostka tej sieci:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

Docker zmienia już adres docelowy, zanim pakiet dotrze do tego
łańcucha, więc samo `--dport` dopasowałoby też inny kontener, który mapuje
inny port hosta na port z tego zakresu. Dopasowanie `--ctorigdstport` sprawdza
również port, do którego pakiet został wysłany, a `--ctstate DNAT` to, że Docker
go zmienił, co dotyczy wyłącznie opublikowanego portu. Węzeł publikuje swój zakres 1:1 i
zajmuje te porty hosta, więc dopasowywane są tylko jego własne sesje.

Następnie zapisz regułę tam, skąd system wczytuje reguły przy starcie (na przykład
`/etc/iptables/rules.v4` z `netfilter-persistent`), w tej samej kolejności, inaczej
zniknie po restarcie. Porównaj zapisany plik z aktywnym łańcuchem
(`sudo iptables -S DOCKER-USER`), ponieważ mogą się rozjechać, i po następnym restarcie
ponownie sprawdź aktywny łańcuch.

Własne sprawdzenie węzła to potwierdza. Zanotuj czas bezpośrednio po zmianie,
poczekaj na nową sesję, a następnie odczytaj tylko log od tego czasu, aby starszy
sukces nie mógł posłużyć za odpowiedź:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

Powinno pojawić się `All ports [...] are reachable`. Ta linia obejmuje porty w
nawiasach, więc porównaj je ze swoim zakresem.

**Sprawdź to.** Po kilku sesjach, na maszynie z węzłem:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` oznacza, że pakiety kupujących docierają do węzła przez
przekierowanie. Nie dowodzi to działania sesji: odpowiedzi węzła muszą również wychodzić
z portów, które ogłosił, a router zmieniający źródłowe porty UDP to uniemożliwia,
podczas gdy ta linia pozostaje `true` (zobacz
[Routery, które zmieniają źródłowe porty UDP](#routers-that-rewrite-udp-source-ports)).
Dopiero sytuacja, w której występują same linie `Method:manual Success:false` i po każdej
z nich następuje `Method:holepunching`, oznacza, że przekierowanie nie działa. `/nat/type` węzła nadal
zgłasza `prcone`, niezależnie od tego, czy przekierowanie działa, więc nie kieruj się tym.

CashPilotClub również to sprawdza, co 30 minut. Gdy węzeł miał co najmniej pięć
nieudanych połączeń bezpośrednich i ani jednego udanego w ciągu ostatnich 6 godzin,
panel wymienia go w **Needs fixing** (Wymaga naprawy) z zakresem i adresem do przekierowania.
Pozycja znika samodzielnie, gdy sesja połączy się bezpośrednio. Węzeł bez żadnych sesji nie jest oznaczany.
Panel odświeża swoją listę co godzinę lub po jego otwarciu.

W tej samej 30-minutowej kontroli worker również pyta sam węzeł, tylko do odczytu,
o stan monitorowania Mysterium i pięć ostatnio zakończonych sesji. Wymienia
węzeł w **Needs fixing** (Wymaga naprawy), gdy stan monitorowania to `failed`,
oraz gdy każda z tych pięciu sesji zakończyła się po około minucie bez przesłania danych.
Po wykluczeniu braku `/dev/net/tun` lub `SETUID`/`SETGID` oba wskazują na
problem opisany w następnej sekcji.

### Routery, które zmieniają źródłowe porty UDP { #routers-that-rewrite-udp-source-ports }

**Objaw.** Węzeł jest online, jego kontrola portów pokazuje
`All ports [...] are reachable`, a log zawiera `Method:manual Success:true`, mimo to nic nie zarabia.
Każda sesja kończy się po około 60 sekundach z 0 bajtów w obu kierunkach:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` odpowiada `{"status":"failed"}`,
`/node/monitoring-agent-statuses` pokazuje `connect_fail` bez
`tun_device_problem`, kontrola STUN węzła zapisuje `NATType:restricted`, podczas gdy
działająca linia pokazuje `full`
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`),
a wyszukiwanie Mysterium przestaje oferować węzeł większości kupujących. Brak
`SETUID`/`SETGID` lub `/dev/net/tun` wygląda bardzo podobnie; najpierw wyklucz te przyczyny
za pomocą [sekcji poniżej](#running-but-not-earning-monitoring-failed-quality-0).

**Przyczyna.** Router przed maszyną używa mapowania zależnego od adresu,
które włącza się po ruchu przychodzącym. Dopóki na zewnętrzny port P nic nie nadeszło,
przepływy wychodzące z P zachowują swój numer. Gdy dowolny pakiet
z zewnątrz dotrze do P, każdy późniejszy przepływ wychodzący z P do innego
adresu wychodzi ze zmienionym portem źródłowym. Dzieje się tak niezależnie od tego, czy
pakiet do czegokolwiek dotrze: dotyczy to również portów odrzucanych przez zaporę hosta.

Każda sesja Mysterium robi dokładnie to. Przed sesją kontrola portów węzła każe
serwerowi echo wysłać pakiet do portu sesji, więc ten port zostaje oznaczony.
Następnie węzeł odpowiada kupującemu z tego portu, router
zmienia źródłowy port odpowiedzi, a klient kupującego ją odrzuca, ponieważ
pochodzi z portu, którego węzeł nigdy nie zaoferował. Sesja zostaje nawiązana, nigdy nie przesyła
bajtu i przekracza limit czasu. Ruch przychodzący działa przez cały czas, więc każda kontrola, która
testuje wyłącznie ruch przychodzący, przechodzi. Szerszy zakres `UDP_PORTS` nie pomaga: każda sesja
oznacza własny port przed jego użyciem.

Niektóre z tych urządzeń (często terminal światłowodowy ISP z wbudowanym routerem) również
rezerwują wychodzące porty UDP parami: mapując port P, zajmują P XOR 1
(23000 i 23001, 23002 i 23003), a późniejszy przepływ z portu partnerskiego
wychodzi z losowym portem. To rzeczywiste, ale drugorzędne zjawisko. Samodzielnie zmieniało
tylko kilka procent portów, a w szerokim zakresie prawie żadnego.

**Potwierdź to.** Decydujący test polega na wysłaniu jednego pakietu do portu z
innej sieci, a następnie zapytaniu publicznego serwera STUN, który port widzi dla przepływu
wychodzącego z tego samego portu. Wymaga drugiej maszyny poza twoją siecią domową
(hotspota telefonu, VPS, łącza znajomego) i kilku minut z zatrzymanym węzłem,
ponieważ węzeł zajmuje każdy port w `UDP_PORTS`. CashPilotClub dostarcza
mały skrypt do części STUN, bez zależności poza Pythonem 3:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Uruchom go na hoście z Linuksem i Docker Engine: Docker Desktop (macOS, Windows) umieszcza
własny NAT przed każdym kontenerem, który zmienia każdy port niezależnie od działania
routera.

1. Na maszynie węzła najpierw pobierz skrypt i obraz, aby nic nie musiało się pobierać,
   gdy stan routera jest świeży:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. Wybierz dwa nieparzyste porty w `UDP_PORTS`, na przykład `23011` i `23021`, i zatrzymaj
   węzeł przyciskiem **Stop** (Zatrzymaj) w panelu CashPilotClub. Zwykłe `docker stop` nie jest
   rejestrowane jako zamierzone zatrzymanie, więc worker może ponownie uruchomić węzeł
   w środku testu. Porty nieparzyste, ponieważ skrypt najpierw testuje nieparzysty port
   każdej pary: jego parzysty partner jest drugi, a opisany poniżej efekt parowania
   może zmienić go bez pakietu z zewnątrz.
3. Z zewnętrznej maszyny wyślij jeden pakiet do `23021` na twój publiczny adres
   (i nic do `23011`):
   `echo x | nc -u -w1 <your public IP> 23021`.
   `nc` nie potrafi określić, czy pakiet dotarł. Aby mieć pewność, obserwuj go na
   maszynie węzła podczas wysyłania:
   `sudo tcpdump -ni any -c 1 udp port 23021`. Jeśli nic się nie pojawi, pakiet
   trafił pod zły adres albo przekierowanie nie obejmuje tego portu, a
   dwa porty, które oba zwrócą `kept`, niczego nie dowodzą.
4. W ciągu minuty na maszynie węzła uruchom skrypt dla obu par w
   sieci hosta:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Uruchom węzeł ponownie przyciskiem **Start** w panelu.

Odczytuj tylko dwa nieparzyste porty. Na routerze z takim mapowaniem `23021` zwróci
`REWRITTEN`, a `23011` zwróci `kept`. Na działającym routerze oba zachowują swój
numer. Jeśli `23011` również zostanie zmieniony, powtórz kroki od 2 do 5 z dwoma innymi
nieparzystymi portami: umieść nowy port w poleceniach `nc` i `tcpdump` z kroku 3 oraz
nadaj każdemu `--start` w kroku 4 parzysty numer bezpośrednio poniżej jednego z twoich dwóch
portów. Tak samo postępuj, gdy twój zakres `UDP_PORTS` nie zawiera tych portów. Jeśli każdy port zwraca zmieniony numer,
coś zmienia każdy port; zobacz poniżej.

Uruchomiony bez pakietu przychodzącego skrypt wykrywa tylko drugorzędny efekt parowania.
Nadal działa do tego w przestrzeni nazw sieci węzła z uruchomionym węzłem:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

Na routerze, który również paruje porty, parzysty port każdej pary zwraca zmieniony numer:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

Na działającym łączu każdy port zwraca własny numer. Gdy każdy port
zwraca zmieniony numer, skrypt zgłasza to osobno: jest to NAT, który
zmienia każdy port (NAT symetryczny, carrier-grade NAT, VPN albo własny NAT
Docker Desktop). Test mierzy wyłącznie porty bez przekierowania, więc nie określa,
czy twoje przekierowanie `UDP_PORTS` dociera do węzła: robi to własna kontrola portów węzła.
Za carrier-grade NAT żadne przekierowanie do niego nie dociera; za VPN tylko takie,
którego dostawca przekierowuje do ciebie porty UDP.
Skrypt kończy się kodem
0, gdy każda para została przetestowana i każdy port zachował swój numer, 1, gdy jeden został
zmieniony, 2, gdy żaden serwer STUN nie odpowiedział, i 3, gdy nic nie zostało zmienione,
ale niektórych par nie dało się przetestować w całości (port nie mógł się powiązać albo nie uzyskał
odpowiedzi), więc wynik nic nie mówi o parowaniu; uruchom go ponownie z
innym `--start`. Kończy się kodem 4, gdy `--start` i `--pairs` nie dają prawdziwych
portów, oraz 5, gdy maszyna nie mogła otworzyć gniazda. Najpierw próbuje serwera STUN Google, a gdy
Google nie odpowiada, serwera Cloudflare. Wysyła tylko kilka pakietów do publicznego serwera STUN; nie
dotyka węzła. `--start` wybiera pierwszy port do testu (domyślnie 34100);
zachowaj go poza `UDP_PORTS`, którego porty zajmuje węzeł.

**Wyklucz własny NAT hosta.** Pakiety kontenera przechodzą również przez NAT
Dockera na hoście, zanim dotrą do routera. Ten NAT zachowuje port źródłowy,
chyba że dwa przepływy na nim kolidują, co zdarza się rzadko, ale wtedy wybiera inny i
skrypt zgłasza `REWRITTEN` przy sprawnym routerze. Zmiana przez routera się powtarza,
a kolizja nie, więc uruchom skrypt dwa razy. (Decydujący test
powyżej działa w sieci hosta i w ogóle nie przechodzi przez NAT Dockera.)
Aby zobaczyć to bezpośrednio, sprawdź tabelę połączeń hosta w ciągu minuty od
uruchomienia (jako root na hoście, z zainstalowanym narzędziem `conntrack`):

```bash
conntrack -L -p udp --orig-port-src 34100
```

Druga połowa linii to odpowiedź oczekiwana przez hosta. Gdy jej
`dport=` nadal wynosi `34100`, host wysłał pakiet z własnego portu, a
zmiana nastąpiła dalej, na routerze. Gdy wartość się różni, NAT hosta ją
zmienił, a test nic nie mówi o routerze.

**Rozwiązanie.** Szerszy zakres `UDP_PORTS` nie pomaga na tym rodzaju routera (zobacz
*Przyczyna*). Działające metody:

1. **Tryb mostka z własnym routerem.** Przełącz urządzenie ISP w tryb mostka (niektórzy
   ISP nazywają go trybem ONT lub „router off”) i wykonuj NAT na własnym routerze,
   który zachowuje porty źródłowe i mapuje niezależnie od punktu końcowego (to, co
   często nazywa się mapowaniem niezależnym od punktu końcowego lub NAT-em „full cone”);
   robi tak większość routerów opartych na Linuksie i OpenWrt. Następnie przekieruj `UDP_PORTS` na swoim routerze.
   Jeśli samo urządzenie ISP ma ustawienie o jednej z tych nazw, jego włączenie może wystarczyć.
   Koszt: cały dom traci połączenie z internetem na kilka minut i może być potrzebna pomoc ISP.

Próbowano bez powodzenia: pominięcia kontroli portów węzła. Z
`traversal = "holepunching"` w `config-mainnet.toml` węzeł pomija metodę ręczną
i jej kontrolę portów oraz przechodzi do hole punching. Na dotkniętym problemem węźle
działało to przez 90 minut: każda wymiana konfiguracji zapisuwała
`Method:holepunching Success:true`, ale żaden kupujący nigdy nie potwierdził i nie rozpoczęła się
żadna sesja, a monitorowanie nadal zgłaszało niepowodzenie. Próby kończyły się po
odpowiedzi konfiguracyjnej węzła przez NATS, przed jakimkolwiek pakietem między partnerami,
więc część przyczyny może leżeć po stronie kupującego; nie zostało to jeszcze w pełni wyjaśnione.
Nie zalecamy tego.

Po zmianie ponownie przeprowadź decydujący test. Gdy port, który otrzymał pakiet
przychodzący, zachowa swój numer,
monitorowanie Mysterium ponownie oceni węzeł w ciągu kilku godzin, następne sesje
będą przesyłać dane, a pozycja **Needs fixing** (Wymaga naprawy) zniknie samodzielnie.

### Adres WebUI { #webui-address }

Węzeł działa we własnej przestrzeni nazw sieci na moście CashPilotClub za barierą. Jego
WebUI nasłuchuje na każdym adresie w tej przestrzeni, a worker publikuje
port 4449 na adresach hosta w `UI_ADDRESS`. Domyślnie jest to wyłącznie
`127.0.0.1`: nic spoza maszyny nie może się z nim połączyć, a CashPilotClub tego nie
potrzebuje. Worker odczytuje saldo i sumę całkowitą węzła z jego własnego Tequila API, wewnątrz kontenera.

Aby postawić przed nim reverse proxy, dodaj jeden adres, z którym łączy się proxy, i
zachowaj `127.0.0.1` jako pierwszy, na przykład `127.0.0.1,172.18.0.1`:

- **Proxy w Dockerze na tej samej maszynie:** brama sieci Dockera proxy
  (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Mogą się z nim połączyć tylko kontenery w tej sieci. Utwórz tę sieć przed wdrożeniem
  węzła: Docker odmawia publikacji na adresie, którego host nie ma, a wdrożenie kończy się niepowodzeniem.
- **Proxy na innej maszynie:** adres LAN tej maszyny. Wszystko w LAN będzie wtedy mogło
  połączyć się z WebUI. Opublikowany port przechodzi przez przekierowanie Dockera,
  więc reguła `INPUT` hosta go nie ogranicza; ogranicz go regułą w łańcuchu
  `DOCKER-USER` albo zachowaj proxy na tej samej maszynie.

Nigdy `0.0.0.0`: to publikuje WebUI na każdym adresie maszyny.
Tequila API (4050) nigdy nie jest publikowane; WebUI łączy się z nim z wnętrza
węzła.

Strona WebUI, która ładuje się bez końca z innej maszyny, oznacza, że coś na
ścieżce po cichu odrzuca żądanie: NAT, hiperwizor bez przekierowania portu albo
zapora. Przeglądarka czeka do przekroczenia limitu czasu. Sprawdź dwie rzeczy. Po pierwsze, czy
4449 jest opublikowany na adresie, który otworzyłeś (`docker ps` pokazuje powiązania)? Jeśli
nie, zwykły LAN od razu pokazuje „connection refused” (połączenie odrzucone), ale NAT lub
zapora po drodze zamienia to w niekończone oczekiwanie. Po drugie, jeśli 4449 jest tam
opublikowany, zapora na ścieżce nadal go odrzuca: zezwól na niego w łańcuchu
`DOCKER-USER` albo przekieruj go na hiperwizorze. Tunel SSH
(`ssh -L 4449:127.0.0.1:4449 <host>`, a następnie przejdź do `http://127.0.0.1:4449`)
omija oba problemy.

Przycisk **Node settings** (Ustawienia węzła) na my.mystnodes.com prowadzi do lokalnego adresu IP zgłaszanego przez węzeł.
Dla węzła na moście CashPilotClub jest to zwykle wewnętrzny adres kontenera,
więc przycisk nie może otworzyć WebUI. Zamiast niego użyj tunelu SSH
([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Ustaw adres w formularzu wdrożenia i wdróż ponownie węzeł tej maszyny; każdy worker przechowuje
własną wartość. Aby wrócić wyłącznie do loopback, wpisz `localhost`: formularz traktuje
wstępnie wypełnione `127.0.0.1` jako niezmienione i zachowuje adres zapisany dla tej
maszyny.

### Strona Aktywność { #activity-page }

Węzeł ma własną przestrzeń nazw sieci, więc strona [Aktywność](../activity.md)
odczytuje go jak każdą inną aplikację zarobkową. Ruch przekierowywany przez węzeł dla klientów
VPN jest kierowany przez jądro wewnątrz tej przestrzeni i nie pojawia się tam.

## Rozwiązywanie problemów { #troubleshooting }

### „Działa, ale nie zarabia”: monitorowanie nie powiodło się, jakość 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Objaw.** Kontener działa, a jego logi wyglądają na prawidłowe. MystNodes wysyła ci e-mail
*„tymczasowo nie możemy śledzić stanu tego węzła”*. Panel nie pokazuje oceny jakości,
a zarobki pozostają bez zmian.

**Przyczyna.** Węzeł nie może uruchomić swojego interfejsu VPN. Są dwa sposoby, na które do tego
dochodzi, a z zewnątrz wyglądają tak samo: węzeł nadal startuje, nadal się
rejestruje i ogłasza w sieci, ale nie przesyła ruchu.

1. **W kontenerze brakuje `/dev/net/tun`.** Mysterium obsługuje przez nie `wireguard`
   i `dvpn`.
2. **Kontenerowi brakuje uprawnień `SETUID` i `SETGID`.** Węzeł działa
   jako root i nadal konfiguruje interfejs oraz zaporę przez
   `sudo ip ...` i `sudo iptables ...`. sudo po drodze przełącza uid i gid,
   a kontener uruchomiony z `--cap-drop ALL` nie może tego zrobić, jeśli te dwa
   uprawnienia nie zostaną przywrócone. Urządzenie może być obecne i prawidłowe, a
   węzeł nadal nie może go używać.

**Potwierdź to.** Zapytaj sam węzeł. Jego Tequila API (4050) nie jest publikowane na
hoście, więc zapytaj z wnętrza kontenera:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Brak urządzenia (przyczyna 1) wygląda tak:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Przy obecnym urządzeniu i brakujących uprawnieniach (przyczyna 2) węzeł zgłasza
tylko `connect_fail`:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

W obu przypadkach `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` zwraca
`{"status":"failed"}`.

Następnie sprawdź każdą przyczynę. Oba polecenia działają w ramach ograniczeń kontenera, więc
zawodzą dokładnie wtedy, gdy węzeł:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

Przyczyna 2 pojawia się również w logu kontenera, przy starcie i przy każdej próbie
sesji:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Rozwiązanie.** Jeśli CashPilotClub wdrożył kontener, **wdróż Mysterium ponownie z
panelu** w CashPilotClub v1.36.6 lub nowszym, z workerem w tej samej wersji.
Panel wymienia węzeł w **Needs fixing** (Wymaga naprawy) z przyciskiem **Redeploy** (Wdróż ponownie).
Katalog deklaruje urządzenie i uprawnienia, ponowne wdrożenie stosuje oba,
a wolumen `mysterium-data` jest używany ponownie, więc węzeł zachowuje swoją tożsamość.

Najpierw sprawdź montowanie:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
Jeśli pokazuje `bind`, kontener został utworzony lub zmieniony poza CashPilotClub, a
ponowne wdrożenie przeniosłoby go na wolumen `mysterium-data`, który zawiera inną
tożsamość. Dla tego kontenera użyj poniższych kroków ręcznych.

W przypadku kontenera utworzonego poza CashPilotClub utwórz go ponownie z urządzeniem i
trzema uprawnieniami. Zamontuj **ten sam** katalog danych lub wolumen, którego kontener
używa obecnie (`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`); inny
uruchomi nową tożsamość węzła.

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

Jeśli reverse proxy łączy się z WebUI tego węzła, dodaj `-p <address>:4449:4449` dla
każdego adresu, z którym się łączy. Strażnik workera obejmuje tylko węzły wdrożone przez CashPilotClub,
więc ten ręcznie utworzony kontener jest tworzony, ale nie uruchamiany, i nie ma
polityki restartu: Docker nie może go uruchomić, zanim worker nie ustawi
bariery. Uruchamiaj go, teraz i po każdym restarcie, tylko gdy istnieje reguła hosta
bariery (backend nftables; przy `iptables-legacy` zamiast tego sprawdź
`sudo iptables-legacy -t mangle -S CP-IN | grep -q host`):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

To sprawdza obecność tabeli, a nie każdej reguły w niej, tak jak robi to worker.
Ponowne wdrożenie z panelu nie przejmuje tego kontenera: za proxy gniazda Dockera
worker nie może zatrzymać ani usunąć kontenera, którego nie uruchomił, więc ponowne
wdrożenie nie powiedzie się, dopóki sam go nie usuniesz. Węzeł wdrażany przez workera
zachowuje tożsamość na wolumenie `mysterium-data`, więc będzie to nowy węzeł, chyba że
ten wolumen zawiera już dane tego węzła.

Sprawdź, czy zmiany zadziałały:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**Twoja tożsamość jest bezpieczna.** Znajduje się w zamontowanym katalogu danych
(`/var/lib/mysterium-node/keystore/`), a nie w kontenerze, więc ponowne utworzenie
kontenera zachowuje tę samą tożsamość węzła i jej zgromadzoną reputację. Potwierdź
poleceniem `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
(Tequila API nasłuchuje tylko wewnątrz węzła); adres musi pozostać niezmieniony.

**Na hoście** musi istnieć `/dev/net/tun` (`ls -l /dev/net/tun`). Jeśli go nie ma,
załaduj moduł poleceniem `modprobe tun`.

Własne monitorowanie MystNodes potrzebuje pewnego czasu na ponowną ocenę węzła po naprawie. Odczekaj
kilka godzin, zanim ocenisz je na podstawie panelu zamiast własnego
`monitoring-agent-statuses` węzła.

> **Naprawione w katalogu.** Deklaruje `/dev/net/tun` od wersji v1.5.1, a
> uprawnienia `SETUID` i `SETGID` od v1.36.6, więc kontener wdrażany przez CashPilotClub
> otrzymuje to wszystko. Kontener wdrożony wcześniej zachowuje starą konfigurację,
> dopóki nie wdrożysz go ponownie z UI.
