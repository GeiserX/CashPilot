---
source_hash: 83dc46050e22
---
# ProxyLite { #proxylite }

> **Kategoria:** Udostępnianie przepustowości | **Stan:** Aktywna
>
> **Strona internetowa:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

## Opis { #description }

ProxyLite pozwala zarabiać na ruchu internetowym przez udostępnianie przepustowości zweryfikowanym organizacjom. Działa zarówno na łączach domowych, jak i na łączach VPS/centrów danych. Konfiguracja jest prosta i wymaga tylko identyfikatora użytkownika z panelu.

## Szacowane zarobki { #earning-estimates }

| Wskaźnik | Wartość |
|--------|-------|
| Minimalna wypłata | 1 000 monet (10 RUB); białoruskie karty 30 000 monet (300 RUB) |
| Częstotliwość wypłat | Na żądanie |
| Metody płatności | Sberbank, doładowanie telefonu (Rosja i wybrane kraje WNP), YooMoney, Visa/Mastercard/Belcard (BY) |

> Przed wdrożeniem sprawdź opcje wypłaty. Na naszym koncie (sprawdzonym 2026-12-31, 100 monet = 1 RUB) pojawiły się tylko cztery opcje: Sberbank (min. 1 000 monet / 10 RUB, 0% prowizji, tylko obywatele Federacji Rosyjskiej), doładowania telefonu dla Rosji, Białorusi, Kazachstanu i wybranych krajów WNP (min. 1 000 monet / 10 RUB; 3 000 monet / 30 RUB w niektórych krajach WNP, 0% prowizji), YooMoney (min. 1 000 monet / 10 RUB, 0% prowizji, dostępne dla obywateli wszystkich krajów) oraz białoruskie karty Visa/MasterCard/Belcard (min. 30 000 monet / 300 RUB, 0% prowizji lub 1,5 BYN w bankach innych niż BNB i BSB, przeliczane na BYN). Publiczna strona główna ProxyLite nadal reklamuje PayPal, kryptowaluty (Bitcoin) i Payeer, a FAQ wspomina o QIWI, ale żadna z tych opcji nie pojawiła się na naszym koncie.

> Na domowych adresach IP zarobki są wyższe. Łącza VPS/centrów danych są akceptowane przy niższych stawkach.

## Wymagania { #requirements }

| Wymaganie | Wartość |
|-------------|-------|
| Domowy adres IP | Nie |
| Minimalna przepustowość | Brak |
| Wymagane GPU | Nie |
| Minimalna przestrzeń dyskowa | Brak |
| Obsługiwane platformy | Docker, Windows, Linux |

## Instrukcja konfiguracji { #setup-instructions }

### 1. Utwórz konto { #1-create-an-account }

Zarejestruj się w [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Otwórz link, a następnie przed zainstalowaniem aplikacji zaloguj się na stronie przez Google lub VK w tym samym oknie przeglądarki, aby zachować przypisanie polecenia.

<small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

### 2. Uzyskaj dane logowania { #2-get-your-credentials }

Po rejestracji w kroku 1 twój User ID jest widoczny w twoim panelu ProxyLite. Jest to identyfikator numeryczny (np. `521465`).

### 3. Wdróż za pomocą CashPilotClub { #3-deploy-with-cashpilotclub }

W interfejsie webowym CashPilotClub otwórz **Catalog** (Katalog) i kliknij **Add** (Dodaj) w wierszu **ProxyLite** albo kliknij **+ Add service** (+ Dodaj usługę) na górnym pasku i wybierz usługę tam. Wklej User ID, a następnie kliknij **Deploy ProxyLite** (Wdróż ProxyLite).

## Konfiguracja Dockera { #docker-configuration }

- **Obraz:** `proxylite/proxyservice`
- **Platformy:** linux/amd64

### Zmienne środowiskowe { #environment-variables }

| Zmienna | Etykieta | Wymagana | Sekret | Opis |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Tak | Nie | Identyfikator twojego konta ProxyLite (widoczny po rejestracji w twoim panelu ProxyLite) |
