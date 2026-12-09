---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Kategoria:** Udostępnianie przepustowości | **Stan:** Aktywna
>
> **Strona internetowa:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

## Opis { #description }

Udostępniaj niewykorzystaną przepustowość internetu i uzyskuj dochód pasywny. Honeygain kieruje przez twoje łącze ruch związany z analizą danych internetowych, dostarczaniem treści i badaniami rynku. To jedna z najbardziej uznanych platform udostępniania przepustowości, z ponad 12 mln użytkowników i ponad 1 mln zrealizowanych wypłat.

## Szacowane zarobki { #earning-estimates }

| Wskaźnik | Wartość |
|--------|-------|
| Miesięczny zakres | 0–5 $ (szacunkowo) |
| Na | urządzenie |
| Minimalna wypłata | 20 $ |
| Częstotliwość wypłat | Na żądanie |
| Metody płatności | PayPal, kryptowaluty |

> Zarobki różnią się zależnie od lokalizacji. Dla adresów IP w USA i UE są wyższe. Maksymalnie 10 urządzeń na konto.

## Wypłaty { #cashing-out }

Minimum 20 $ (20 000 kredytów). Dostępne są dwie opcje: PayPal przez Tipalti z opłatą około 15% albo kredyty JumpTask bez opłaty, wypłacane do portfela JumpTask. Wniosek wymaga 6-cyfrowego kodu wysłanego e-mailem. Pierwsza wypłata PayPal pozostaje w stanie „waiting for details” (oczekiwanie na dane), dopóki nie zarejestrujesz się w Tipalti przez otrzymany e-mailem link. Ten link działa tylko raz, więc otwórz go, gdy możesz zakończyć cały proces za jednym podejściem i masz pod ręką telefon: po ustawieniu hasła Tipalti wymaga potwierdzenia numeru telefonu komórkowego przez SMS (kody wygasają w ciągu kilku minut), a następnie prosi o imię i nazwisko, adres, kraj i datę urodzenia oraz adres PayPal. Tipalti pobiera 2,02 $ za płatność; wybierz USD, aby uniknąć opłaty za przewalutowanie wynoszącej 1,9–3%. Płatność następuje w ciągu 2 dni roboczych. Środki znikają z salda od razu po złożeniu wniosku, nawet gdy wypłata czeka na Tipalti. Każde kolejne logowanie do Tipalti powoduje wysłanie nowego kodu SMS, chyba że zaznaczysz opcję zapamiętania urządzenia na 30 dni. W październiku 2026 Tipalti nie poprosiło odbiorcy płatności w Hiszpanii o formularz podatkowy.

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

Kontener loguje się adresem e-mail i hasłem, których używasz na dashboard.honeygain.com. Kolektor zarobków CashPilotClub używa tych samych danych w **Settings → Earnings collection** (Ustawienia → Zbieranie zarobków).

### 3. Wdróż za pomocą CashPilotClub { #3-deploy-with-cashpilot }

W interfejsie webowym CashPilotClub otwórz **Catalog** (Katalog) i kliknij **Add** (Dodaj) w wierszu **Honeygain** albo kliknij **+ Add service** (+ Dodaj usługę) na górnym pasku i wybierz usługę tam. Wpisz adres e-mail i hasło, a następnie kliknij **Deploy Honeygain** (Wdróż Honeygain).

## Gdy jedna kopia przestaje otrzymywać zadania { #when-one-copy-stops-getting-work }

Kopia Honeygain może pozostawać połączona i przez kilka dni otrzymywać prawie zerowy ruch, podczas gdy twoje pozostałe kopie nadal działają. Jej kontener działa, log wygląda normalnie, a saldo nadal rośnie dzięki pozostałym kopiom, więc nic innego nie zwraca na to uwagi.

Jeśli uruchamiasz dwie lub więcej kopii, CashPilotClub porównuje ruch wysyłany przez każdą z nich. Gdy jedna kopia wysyła mniej niż 5% mediany pozostałych kopii przez 12 godzin z rzędu, CashPilotClub ostrzega cię w dzwonku i powiadomieniach. Mediana musi też wynosić co najmniej 10 MB na godzinę w każdej z tych godzin, więc okres małego ruchu we wszystkich kopiach nie wywołuje alertu. Alert znika, gdy kopia znów przesyła ruch. CashPilotClub nie restartuje kopii samodzielnie. Sprawdź jej logi i zrestartuj ją z panelu, jeśli zatrzymanie ruchu się utrzymuje.

## Konfiguracja Dockera { #docker-configuration }

- **Obraz:** `honeygain/honeygain`
- **Platformy:** linux/amd64, linux/arm64, linux/arm/v7

### Zmienne środowiskowe { #environment-variables }

| Zmienna | Etykieta | Wymagana | Sekret | Opis |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Tak | Nie | Adres e-mail twojego konta Honeygain |
| `HONEYGAIN_PASSWORD` | Password | Tak | Tak | Hasło twojego konta Honeygain |
| `HONEYGAIN_DEVICE_NAME` | Device name | Nie | Nie | Nazwa wyświetlana w panelu Honeygain (domyślnie: `cashpilot-{hostname}`) |
