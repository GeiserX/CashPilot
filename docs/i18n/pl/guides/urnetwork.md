---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **Kategoria:** Udostępnianie przepustowości | **Stan:** Aktywna
>
> **Strona internetowa:** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

## Opis { #description }

URnetwork to zdecentralizowana sieć VPN i udostępniania przepustowości. Zarabiasz, udostępniając przepustowość jako dostawca społecznościowy. Kontener dostawcy uwierzytelnia się adresem e-mail i hasłem twojego konta (podpolecenie `auth-provide` programu), zapisuje sesyjny token JWT w wolumenie `urnetwork-data` i rozpoczyna świadczenie usługi, bez ręcznego wyodrębniania tokena.

## Szacowane zarobki { #earning-estimates }

| Wskaźnik | Wartość |
|--------|-------|
| Minimalna wypłata | Nie podano |
| Częstotliwość wypłat | Co epokę (tygodniowo), odbiór przez użytkownika |
| Metody płatności | Kryptowaluty (SN25α w Bittensor) |

> Działa na VPS i łączach domowych. Od 6 października 2026 wypłaty w SN25α (podsieć 25 Bittensor) za każdą tygodniową epokę. Obsługuje tryb proxy w konfiguracjach z wieloma adresami IP.

## Wymagania { #requirements }

| Wymaganie | Wartość |
|-------------|-------|
| Domowy adres IP | Nie |
| Minimalna przepustowość | Brak |
| Wymagane GPU | Nie |
| Minimalna przestrzeń dyskowa | Brak |
| Obsługiwane platformy | Docker, Windows, Macos, Linux, Android |

## Instrukcja konfiguracji { #setup-instructions }

### 1. Utwórz konto { #1-create-an-account }

Zarejestruj się w [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

### 2. Uzyskaj dane logowania { #2-get-your-credentials }

Dostawca loguje się adresem e-mail i hasłem twojego konta URnetwork. Nie masz konta? Zarejestruj się przez [URnetwork](https://ur.io/c?bonus=1Q3G19). Jeśli utworzyłeś konto przez logowanie Google lub Apple, najpierw ustaw dla niego hasło: dostawca działający bez interfejsu graficznego nie ma przeglądarki, w której mógłby przeprowadzić proces SSO.

### 3. Wdróż za pomocą CashPilotClub { #3-deploy-with-cashpilotclub }

W interfejsie webowym CashPilotClub otwórz **Catalog** (Katalog) i kliknij **Add** (Dodaj) w wierszu **URnetwork** albo kliknij **+ Add service** (+ Dodaj usługę) na górnym pasku i wybierz usługę tam. Wpisz adres e-mail i hasło, a następnie kliknij **Deploy URnetwork** (Wdróż URnetwork). Dostawca uwierzytelnia się przy pierwszym starcie (`Jwt written to /root/.urnetwork/jwt` w jego logu), przechowuje sesję w wolumenie `urnetwork-data` i rozpoczyna świadczenie usługi.

### 4. Odbierz wypłatę { #4-get-paid }

URnetwork płaci dostawcom w SN25α, tokenie podsieci 25 Bittensor. Naliczone środki Settlement v2 nie wygasają.

1. Zaloguj się na swoje konto URnetwork i otwórz **Earnings** (Zarobki). Portal subskrypcji obsługuje płatności za subskrypcje.
2. Połącz swój coldkey Bittensor i wyraź zgodę na wypłaty.
3. Poczekaj na automatyczną wypłatę albo użyj **Claim now** (Odbierz teraz), gdy strona pokaże, że spełniasz warunki. W obu przypadkach URnetwork pokrywa opłatę sieciową.

Aby odebrać wypłatę bezpośrednio, użyj klucza EVM do opłat gas zasilonego w TAO. SN25α trafia na twój coldkey. [API rozliczeń URnetwork](https://ur.io/docs/api/other)

> **Wdrożyłeś URnetwork wcześniej i nigdy nic nie zarobiło?** Wydania CashPilotClub sprzed tej poprawki prosiły o zmienną `UR_AUTH_TOKEN`, której program dostawcy nigdy nie odczytywał, więc kontener po prostu działał bez uwierzytelnienia (zgłoszenie #344). Zaktualizuj CashPilotClub, a następnie ponownie kliknij **Deploy** (Wdróż) dla URnetwork w katalogu, podając adres e-mail i hasło.

## Aplikacja na Androida { #android-app }

Aplikacja URnetwork na Androida zaczyna jako klient VPN z opcją **Provide mode** (Tryb udostępniania) ustawioną na **Never** (Nigdy). Samo zainstalowanie jej i zalogowanie się niczego nie udostępnia i nic nie zarabia, dopóki nie włączysz udostępniania:

1. Otwórz **Account > Settings > Provide mode** (Konto > Ustawienia > Tryb udostępniania) i wybierz **Always** (Zawsze). (**Auto** (Automatycznie) udostępnia publicznie tylko wtedy, gdy twój własny VPN jest połączony; **Network** (Sieć) udostępnia tylko twoim własnym urządzeniom). Bezpośrednio poniżej pozostaw opcję **Allow providing on cellular network** (Zezwalaj na udostępnianie w sieci komórkowej) wyłączoną, chyba że chcesz zużywać dane komórkowe.
2. W **Settings > General** (Ustawienia > Ogólne) włącz **Ignore battery optimizations** (Ignoruj optymalizację baterii), aby Android nie zatrzymywał udostępniania w tle.
3. Otwórz **Earnings** (Zarobki) i połącz portfel Bittensor, aby można było wysyłać wypłaty.

Włączenie opcji Provide mode (Tryb udostępniania) kieruje ruch innych osób przez twoje łącze.

## Konfiguracja Dockera { #docker-configuration }

- **Obraz:** `bringyour/community-provider:g4-latest` (kanał wydań, który [dokumentacja dostawcy](https://docs.ur.io/provider) określa jako najbardziej stabilny)
- **Platformy:** linux/amd64, linux/arm64

### Zmienne środowiskowe { #environment-variables }

| Zmienna | Etykieta | Wymagana | Sekret | Opis |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Tak | Nie | Adres e-mail twojego konta URnetwork |
| `UR_PASSWORD` | Password | Tak | Tak | Hasło twojego konta URnetwork (bez spacji); używane przez `auth-provide`, sesja pozostaje w wolumenie |
