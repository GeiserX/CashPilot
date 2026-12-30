---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **Kategoria:** Udostępnianie przepustowości | **Stan:** Aktywna
>
> **Strona internetowa:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

> **Ostrzeżenie: Honeygain może zawiesić twoje konto i usunąć saldo.** Jego [centrum pomocy](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) podaje, że konta zawiesza zautomatyzowany system, że Honeygain nie powie, jaka aktywność to spowodowała, oraz że kredyty zostają usunięte. W listopadzie i grudniu 2026 r. trzech recenzentów na [Trustpilot](https://www.trustpilot.com/review/honeygain.com) zgłosiło zawieszenie lub blokadę podczas próby wypłaty. Honeygain zablokował nasze własne konto bez ostrzeżenia 22 grudnia 2026 r., a [nasze odwołanie](../research/our-payouts.md#honeygain-account-suspension) było nadal otwarte 25 grudnia. Nasze trzy wcześniejsze wypłaty dotarły.
>
> **Nasza opinia:** nie polecamy Honeygain. Uważamy, że człowiek powinien przyjrzeć się sprawie, zanim konto i jego saldo przepadną. Jeśli mimo to z niego korzystasz, uruchamiaj jedno urządzenie na adres IP, nie używaj VPN ani proxy i wypłacaj, gdy tylko osiągniesz minimum. Zobacz [Jeśli twoje konto zostanie zawieszone](#if-your-account-is-suspended).

## Opis { #description }

Udostępniaj niewykorzystaną przepustowość internetu i uzyskuj dochód pasywny. Honeygain kieruje przez twoje łącze ruch związany z analizą danych internetowych, dostarczaniem treści i badaniami rynku. Honeygain może automatycznie zawiesić konto i usunąć zgromadzone na nim kredyty. Przeczytaj poradnik przed rejestracją.

## Szacowane zarobki { #earning-estimates }

| Wskaźnik | Wartość |
|--------|-------|
| Minimalna wypłata | 20 $ (tryb Honeygain / PayPal); 0,50 $ przez JumpTask (1 $ pierwsza wypłata) |
| Częstotliwość wypłat | Na żądanie |
| Metody płatności | PayPal, karty podarunkowe, kryptowaluty |

> Zarobki różnią się zależnie od lokalizacji. Dla adresów IP w USA i UE są wyższe. Maksymalnie 10 urządzeń na konto.

## Wypłaty { #cashing-out }

Dwa tryby z osobnymi minimami. W trybie Honeygain minimum wynosi 20 $ (20 000 kredytów), wypłacane na PayPal przez Tipalti (opłata około 15%) albo przekazywane do JumpTask. W trybie JumpTask zarobki naliczają się jako kredyty JumpTask po stałym kursie (1 000 kredytów = 1,00 $) bez opłaty transferowej Honeygain i wypłaca się je przez GIFQ (`redeem.gifq.com`) jako karty podarunkowe, portfele przedpłacone lub kryptowaluty (Bitcoin, Ethereum, Tron, USDC) od 0,50 $ (1 $ przy pierwszej wypłacie; niektóre opcje mają wyższe minimum). Wniosek o wypłatę z Honeygain wymaga 6-cyfrowego kodu wysłanego e-mailem. Pierwsza wypłata PayPal pozostaje w stanie „waiting for details” (oczekiwanie na dane), dopóki nie zarejestrujesz się w Tipalti przez otrzymany e-mailem link. Ten link działa tylko raz, więc otwórz go, gdy możesz zakończyć cały proces za jednym podejściem i masz pod ręką telefon: po ustawieniu hasła Tipalti wymaga potwierdzenia numeru telefonu komórkowego przez SMS (kody wygasają w ciągu kilku minut), a następnie prosi o imię i nazwisko, adres, kraj i datę urodzenia oraz adres PayPal. Tipalti pobiera 2,02 $ za płatność; wybierz USD, aby uniknąć opłaty za przewalutowanie wynoszącej 1,9–3%. Płatność następuje w ciągu 2 dni roboczych. Środki znikają z salda od razu po złożeniu wniosku, nawet gdy wypłata czeka na Tipalti. Każde kolejne logowanie do Tipalti powoduje wysłanie nowego kodu SMS, chyba że zaznaczysz opcję zapamiętania urządzenia na 30 dni. W październiku 2026 Tipalti nie poprosiło odbiorcy płatności w Hiszpanii o formularz podatkowy.

## Wymagania { #requirements }

| Wymaganie | Wartość |
|-------------|-------|
| Domowy adres IP | Tak |
| Urządzenia na IP | 1 |
| Urządzenia na konto | 10 |
| Minimalna przepustowość | Brak |
| Wymagane GPU | Nie |
| Minimalna przestrzeń dyskowa | Brak |
| Obsługiwane platformy | Docker, Windows, Macos, Linux, Android |

## Instrukcja konfiguracji { #setup-instructions }

### 1. Utwórz konto { #1-create-an-account }

Zarejestruj się w [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

### 2. Uzyskaj dane logowania { #2-get-your-credentials }

Kontener loguje się adresem e-mail i hasłem twojego konta Honeygain. Kolektor zarobków CashPilotClub używa tych samych danych w **Settings → Earnings collection** (Ustawienia → Zbieranie zarobków).

### 3. Wdróż za pomocą CashPilotClub { #3-deploy-with-cashpilotclub }

W interfejsie webowym CashPilotClub otwórz **Catalog** (Katalog) i kliknij **Add** (Dodaj) w wierszu **Honeygain** albo kliknij **+ Add service** (+ Dodaj usługę) na górnym pasku i wybierz usługę tam. Wpisz adres e-mail i hasło, a następnie kliknij **Deploy Honeygain** (Wdróż Honeygain).

## Gdy jedna kopia przestaje otrzymywać zadania { #when-one-copy-stops-getting-work }

Kopia Honeygain może pozostawać połączona i przez kilka dni otrzymywać prawie zerowy ruch, podczas gdy twoje pozostałe kopie nadal działają. Jej kontener działa, log wygląda normalnie, a saldo nadal rośnie dzięki pozostałym kopiom, więc nic innego nie zwraca na to uwagi.

Jeśli uruchamiasz dwie lub więcej kopii, CashPilotClub porównuje ruch wysyłany przez każdą z nich. Gdy jedna kopia wysyła mniej niż 5% mediany pozostałych kopii przez 12 godzin z rzędu, CashPilotClub ostrzega cię w dzwonku i powiadomieniach. Mediana musi też wynosić co najmniej 10 MB na godzinę w każdej z tych godzin, więc okres małego ruchu we wszystkich kopiach nie wywołuje alertu. Alert znika, gdy kopia znów przesyła ruch. CashPilotClub nie restartuje kopii samodzielnie. Sprawdź jej logi i zrestartuj ją z panelu, jeśli zatrzymanie ruchu się utrzymuje.

## Jeśli twoje konto zostanie zawieszone { #if-your-account-is-suspended }

Honeygain przyjmuje odwołania. Jego [strona o zawieszeniu konta](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) zawiera link do formularza i podaje, że każde odwołanie jest rozpatrywane indywidualnie.

Jeśli mieszkasz w Unii Europejskiej, [RODO](https://eur-lex.europa.eu/eli/reg/2016/679/oj) daje ci również prawa, z których możesz skorzystać na piśmie:

- **Artykuł 15** pozwala poprosić o kopię danych osobowych, które firma o tobie przechowuje. Jeśli do decyzji ma zastosowanie artykuł 22, obejmuje też istotne informacje o zasadach jej podejmowania.
- **Artykuł 22** dotyczy decyzji opierających się wyłącznie na zautomatyzowanym przetwarzaniu, które wywołują wobec ciebie skutki prawne lub w podobny sposób istotnie na ciebie wpływają. Przewiduje wyjątki, na przykład gdy decyzja jest niezbędna do wykonania umowy. W takim przypadku nadal możesz domagać się interwencji człowieka, przedstawić swoje stanowisko i zakwestionować decyzję.

To, czy zawieszone konto liczy się jako taka decyzja, zależy od konkretnej sprawy. Nie znamy żadnego organu, który wydałby rozstrzygnięcie w sprawie zawieszeń Honeygain. [Polityka prywatności](https://www.honeygain.com/privacy-policy/) Honeygain twierdzi, że firma nie podejmuje decyzji wywołujących skutki prawne wyłącznie na podstawie zautomatyzowanego przetwarzania, a aktywność oflagowana przez algorytmy trafia do weryfikacji przez człowieka. Jej centrum pomocy podaje, że system zawiesza konto automatycznie. Obie strony sprawdziliśmy 25 grudnia 2026 r.

## Konfiguracja Dockera { #docker-configuration }

- **Obraz:** `honeygain/honeygain`
- **Platformy:** linux/amd64, linux/arm64, linux/arm/v7

### Zmienne środowiskowe { #environment-variables }

| Zmienna | Etykieta | Wymagana | Sekret | Opis |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Tak | Nie | Adres e-mail twojego konta Honeygain |
| `HONEYGAIN_PASSWORD` | Password | Tak | Tak | Hasło twojego konta Honeygain |
| `HONEYGAIN_DEVICE_NAME` | Device name | Nie | Nie | Nazwa wyświetlana w panelu Honeygain (domyślnie: `cashpilot-{hostname}`) |
