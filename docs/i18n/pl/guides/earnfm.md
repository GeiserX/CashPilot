---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Kategoria:** Udostępnianie przepustowości | **Stan:** Aktywna
>
> **Strona internetowa:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

## Opis { #description }

Earn.fm płaci za udostępnianie przepustowości twojego internetu. Uwierzytelnianie odbywa się kluczem API UUID z panelu. Lekki obraz Dockera z prostym wdrażaniem.

## Szacowane zarobki { #earning-estimates }

| Wskaźnik | Wartość |
|--------|-------|
| Miesięczny zakres | 0–3 $ (szacunkowo) |
| Na | urządzenie |
| Minimalna wypłata | 15 $ |
| Częstotliwość wypłat | Na żądanie |
| Metody płatności | Kryptowaluty, PayPal, karty podarunkowe, bank |

> Stosunkowo nowa platforma. Zarobki zależą od lokalizacji i dostępnej przepustowości.

## Wypłaty { #cashing-out }

Minimum 15 $. Metody: USDT w sieci BEP20 lub Polygon (opłata 1 $) albo TRC20 (opłata 3 $), PayPal, karty podarunkowe Amazon lub Starbucks od 15 $, ewentualnie przelew bankowy od 1000 $ z potrąconymi opłatami za transfer. Przed pierwszą wypłatą wypełniasz profil rozliczeniowy (imię i nazwisko oraz adres zgodne z dokumentami), używany na potwierdzeniach wypłat.

## Wymagania { #requirements }

| Wymaganie | Wartość |
|-------------|-------|
| Domowy adres IP | Preferowany; VPS/centra danych dozwolone |
| Urządzenia na IP | 1 |
| Minimalna przepustowość | Brak |
| Wymagane GPU | Nie |
| Minimalna przestrzeń dyskowa | Brak |
| Obsługiwane platformy | Docker, Linux |

## Instrukcja konfiguracji { #setup-instructions }

### 1. Utwórz konto { #1-create-an-account }

Zarejestruj się w [Earn.fm](https://earn.fm/ref/GEISYB91).

<small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

### 2. Uzyskaj klucz API { #2-get-your-api-key }

Po rejestracji przejdź do [app.earn.fm](https://app.earn.fm) > Account Settings i skopiuj swój klucz API UUID.

### 3. Wdróż za pomocą CashPilotClub { #3-deploy-with-cashpilot }

W interfejsie webowym CashPilotClub otwórz **Catalog** (Katalog) i kliknij **Add** (Dodaj) w wierszu **Earn.fm** albo kliknij **+ Add service** (+ Dodaj usługę) na górnym pasku i wybierz usługę tam. Wklej klucz API i kliknij **Deploy Earn.fm** (Wdróż Earn.fm).

Klucz API służy wyłącznie do uruchomienia klienta. Aby zobaczyć saldo w panelu CashPilotClub, dodaj adres e-mail i hasło Earn.fm w **Settings → Earnings collection** (Ustawienia → Zbieranie zarobków).

## Operatorzy flot (Fleetshare) { #fleet-operators-fleetshare }

Earn.fm oferuje również poziom dostawcy o nazwie **Fleetshare** dla większych flot. Fleetshare nie jest wymieniony jako usługa w katalogu CashPilotClub: wymaga ręcznej akceptacji przez zespół, weryfikacji KYC online i podpisanej umowy z dostawcą, a jego obraz kontenera używa sieci hosta i pobiera Watchtower, co jest sprzeczne z domyślnymi zasadami izolacji sieci i przypinania obrazów CashPilotClub. Jeśli prowadzisz bezpośrednio flotę spełniającą warunki, zobacz [wymagania wstępne Fleetshare](https://docs.fleetshare.ch/get-started/prerequisits/).

## Konfiguracja Dockera { #docker-configuration }

- **Obraz:** `earnfm/earnfm-client`
- **Platformy:** linux/amd64, linux/arm64, linux/arm/v7

### Zmienne środowiskowe { #environment-variables }

| Zmienna | Etykieta | Wymagana | Sekret | Opis |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | Tak | Tak | Klucz API UUID z app.earn.fm > Account Settings |
