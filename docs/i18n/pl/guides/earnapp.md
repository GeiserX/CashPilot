---
source_hash: ef8f60532293
---
# EarnApp { #earnapp }

> **Kategoria:** Udostępnianie przepustowości | **Stan:** Aktywna
>
> **Strona internetowa:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

!!! danger "EarnApp zabrania sposobu, w jaki uruchamia go CashPilotClub: przeczytaj to najpierw"

    Centrum pomocy EarnApp informuje: **„Instalowanie EarnApp na maszynach wirtualnych
    (VM), w kontenerach Dockera lub w usługach hostingowych jest surowo zabronione.”** Wymienia
    **osobiste lub domowe serwery** oraz **„każde urządzenie używane do celów biznesowych
    lub zarobkowych”** jako zabronione środowiska i podaje, że karą jest
    **zamknięcie konta bez wcześniejszego powiadomienia** oraz **anulowanie wszystkich oczekujących
    płatności**.

    CashPilotClub wdraża każdą usługę jako kontener Dockera, zwykle na domowym
    serwerze. **Wdrożenie EarnApp przez CashPilotClub oznacza świadome zaakceptowanie tego
    ryzyka.** Ten przewodnik pozostaje dostępny, aby decyzja była świadoma, a nie po to, aby
    ukryć ryzyko za linkiem rejestracyjnym.

    EarnApp obsługuje zwykłe komputery stacjonarne, laptopy, telefony i Raspberry Pi przez
    własny instalator. Jeśli chcesz zarabiać za pomocą EarnApp, ta metoda nie naraża konta ani salda,
    a CashPilotClub nie może nią zarządzać.

## Opis { #description }

EarnApp od Bright Data pozwala sprzedawać niewykorzystaną przepustowość w zamian za dochód pasywny. Bright Data to największa na świecie sieć proxy, obsługująca zbieranie danych dla firm z listy Fortune 500.

## Szacowane zarobki { #earning-estimates }

| Wskaźnik | Wartość |
|--------|-------|
| Minimalna wypłata | 10 $ |
| Częstotliwość wypłat | Na żądanie (dostępna automatyczna wypłata: PayPal min. 10 $, Wise min. 10 $, Amazon min. 50 $) |
| Metody płatności | PayPal, karta podarunkowa Amazon, Wise |

> Zarobki silnie zależą od lokalizacji. Dla adresów IP w USA i UE są najwyższe. Zarobki rosną wraz z wykorzystaną przepustowością.

## Wypłaty { #cashing-out }

Włącz automatyczną wypłatę raz, a EarnApp będzie płacić samodzielnie, ilekroć saldo osiągnie minimum danej metody: PayPal 10 $, Wise 10 $, Amazon 50 $. Płatności PayPal pochodzą od Bright Data Ltd. W październiku 2026 płatność PayPal była o około 2% niższa od wypłaconego salda.

## Wymagania { #requirements }

| Wymaganie | Wartość |
|-------------|-------|
| Domowy adres IP | Tak |
| Urządzenia na konto | 15 |
| Minimalna przepustowość | Brak |
| Wymagane GPU | Nie |
| Minimalna przestrzeń dyskowa | Brak |
| Obsługiwane platformy | Docker, Windows, Macos, Linux, Android |

## Instrukcja konfiguracji { #setup-instructions }

### 1. Utwórz konto { #1-create-an-account }

Zarejestruj się w [EarnApp](https://earnapp.com/i/TSMD9wSm).

<small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

### 2. Utwórz UUID węzła { #2-make-a-node-uuid }

Każde urządzenie potrzebuje własnego UUID: `sdk-node-`, a po nim 32 małych znaków szesnastkowych. Utwórz go poleceniem:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Użyj nowego UUID na każdej maszynie. Dwa kontenery z tym samym UUID są liczone jako jedno urządzenie.

### 3. Wdróż za pomocą CashPilotClub { #3-deploy-with-cashpilotclub }

W interfejsie webowym CashPilotClub otwórz **Catalog** (Katalog) i kliknij **Add** (Dodaj) w wierszu **EarnApp** albo kliknij **+ Add service** (+ Dodaj usługę) na górnym pasku i wybierz usługę tam. Wklej UUID w pole **Node UUID** i kliknij **Deploy EarnApp** (Wdróż EarnApp).

### 4. Połącz urządzenie ze swoim kontem { #4-link-the-device-to-your-account }

Ten krok łatwo pominąć, a kosztuje cię to pieniądze. Węzeł, który nigdy nie zostanie połączony,
nadal działa i przesyła ruch, ale EarnApp przypisuje jego zarobki urządzeniu, a nie
tobie. Twoje saldo nie rośnie, więc wygląda to tak, jakby węzeł nic nie zarabiał.

Po wdrożeniu CashPilotClub pokazuje link urządzenia w wyniku wdrożenia.
Znajdziesz go też w logu kontenera (`docker logs cashpilot-earnapp`).
Kopia za proxy ma własny UUID i działa jako `cashpilot-earnapp-p<proxy id>`, więc
jej link jest w logu tego kontenera (`docker logs cashpilot-earnapp-p<proxy id>`).
Docker przechowuje każdy log od startu kontenera, więc link nadal tam jest,
gdy wynik wdrożenia już zniknie.
Otwórz link raz dla każdego urządzenia, będąc zalogowanym do EarnApp. Strona powinna
pokazać „Device successfully linked” (Urządzenie zostało połączone).

Aby sprawdzić połączenie, otwórz **Passive income** (Dochód pasywny) w panelu EarnApp. Każde uruchamiane urządzenie powinno znajdować się na
liście. Jeśli któregoś brakuje, nie zostało jeszcze połączone. Późniejsze połączenie nie stanowi problemu: zarobki z okresu
przed połączeniem trafiają do twojego salda w momencie połączenia. Jeden z naszych własnych węzłów działał niepołączony przez
95 dni, a jego połączenie dodało naraz zarobki z całego tego okresu.

Połącz ponownie po każdym ponownym wdrożeniu z nowym UUID. Ponowne wdrożenie z zachowanym UUID nie wymaga żadnych działań.

## Konfiguracja Dockera { #docker-configuration }

- **Obraz:** `drumsergio/cashpilot-earnapp:1.665.73-r5`, własny obraz CashPilotClub
- **Platformy:** linux/amd64, linux/arm64, linux/arm/v7

Obraz nie zawiera kodu Bright Data. Przy pierwszym starcie pobiera przypiętą kompilację EarnApp
z CDN Bright Data, sprawdza jej sumę sha256 i zapisuje ją w pamięci podręcznej w wolumenie `earnapp-data`, więc
pierwszy start wymaga dostępu do tego CDN. `EARNAPP_UUID` musi składać się z `sdk-node-` i następujących po nim 32
małych znaków szesnastkowych, jak w wyniku polecenia `earnapp showid`. Jeśli `earnapp run` zakończy działanie,
obraz uruchamia je ponownie w tym samym kontenerze i odnotowuje to w logu: sam kontener
nadal działa. EarnApp nigdy nie zwalnia pamięci i jej zużycie rośnie wraz z ruchem, więc obraz
restartuje też `earnapp run`, gdy proces zużyje trzy czwarte limitu pamięci kontenera: 192 MB
przy limicie 256 MB ustawionym przez CashPilotClub. Urządzenie przeniesione z `fazalfarhan01/earnapp:lite` zachowuje swój
UUID i wolumen.

Jest jeden wyjątek od przypięcia: CDN Bright Data przechowuje tylko kompilację, którą jego instalator oferuje danego dnia.
Jeśli przypięta kompilacja zniknęła, a wolumen nie ma jej kopii w pamięci podręcznej, obraz uruchamia zamiast niej kompilację wskazaną przez
instalator, sprawdzając ją wyłącznie na podstawie niepodpisanego pliku `.sha256` z samego CDN, i odnotowuje
ten fakt przy każdym starcie. Kopia przypiętej kompilacji w pamięci podręcznej jest sprawdzana z przypiętą sumą przy każdym starcie. Zobacz sekcję Upgrades na stronie
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

Jeśli potrzebujesz innego obrazu, wpisz go w polu **Advanced** (Zaawansowane) formularza wdrożenia. Dla `venatum/earnapp`
działa tylko tag `lite`: `venatum/earnapp` (`latest`) i `venatum/earnapp:debian` uruchamiają
systemd i wymagają kontenera uprzywilejowanego, więc CashPilotClub je odrzuca, tak jak odrzuca każdy obraz,
który uruchamia system init.

### Zmienne środowiskowe { #environment-variables }

| Zmienna | Etykieta | Wymagana | Sekret | Opis |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Tak | Nie | Identyfikator twojego węzła EarnApp: sdk-node- i następujące po nim 32 małe znaki szesnastkowe, jak w wyniku polecenia 'earnapp showid' |
