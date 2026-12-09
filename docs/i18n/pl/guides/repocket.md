---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Kategoria:** Udostępnianie przepustowości | **Stan:** Aktywna
>
> **Strona internetowa:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

## Opis { #description }

Repocket pozwala uzyskiwać dochód pasywny przez udostępnianie niewykorzystanej przepustowości internetu. Na domowych adresach IP zarobki są najwyższe; adresy IP VPS/centrów danych są akceptowane przy niższych stawkach. Kontener Dockera uwierzytelnia się adresem e-mail twojego konta i kluczem API z panelu Repocket (nie twoim hasłem).

## Szacowane zarobki { #earning-estimates }

| Wskaźnik | Wartość |
|--------|-------|
| Miesięczny zakres | 0–4 $ (szacunkowo) |
| Na | urządzenie |
| Minimalna wypłata | 4 $ (2 $ po pierwszej wypłacie) |
| Częstotliwość wypłat | Na żądanie |
| Metody płatności | Karta podarunkowa (Tremendous), kryptowaluty (USDT w sieci Polygon) |

> Na domowych adresach IP zarobki są wyższe. Adresy IP VPS/centrów danych są akceptowane, ale przy niższych stawkach.

## Wypłaty { #cashing-out }

Repocket ustawia minimum dla każdego konta: w październiku 2026 wynosiło ono 4 $ przed pierwszą wypłatą i 2 $ po niej, znacznie poniżej wcześniej reklamowanych 20 $. Metody: Tremendous (na twój adres e-mail) lub USDT w sieci Polygon. Każdy wniosek potwierdza się przez link wysłany e-mailem w ciągu 2 godzin, a jednocześnie może oczekiwać tylko jeden wniosek. W październiku 2026 Repocket odrzucił wniosek Tremendous z komunikatem „Please, message support” (Skontaktuj się z pomocą techniczną), podczas gdy wypłata USDT w sieci Polygon przeszła.

## Wymagania { #requirements }

| Wymaganie | Wartość |
|-------------|-------|
| Domowy adres IP | Tak |
| Urządzenia na konto | Repocket może nakładać limity. Jego regulamin nie podaje stałego limitu. |
| Minimalna przepustowość | Brak |
| Wymagane GPU | Nie |
| Minimalna przestrzeń dyskowa | Brak |
| Obsługiwane platformy | Docker, Windows, Macos, Linux, Android |

## Instrukcja konfiguracji { #setup-instructions }

### 1. Utwórz konto { #1-create-an-account }

Zarejestruj się w [Repocket](https://link.repocket.com/b1zM).

<small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

### 2. Uzyskaj klucz API { #2-get-your-api-key }

Zaloguj się i otwórz [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet) (Udostępnianie przepustowości). Skopiuj **API key** (Klucz API) widoczny pod **Use this API key with Docker** (Użyj tego klucza API z Dockerem). Kontener Dockera używa do uwierzytelnienia tego klucza API, a nie hasła do twojego konta.

### 3. Wdróż za pomocą CashPilotClub { #3-deploy-with-cashpilot }

W interfejsie webowym CashPilotClub otwórz **Catalog** (Katalog) i kliknij **Add** (Dodaj) w wierszu **Repocket** albo kliknij **+ Add service** (+ Dodaj usługę) na górnym pasku i wybierz usługę tam. Wpisz adres e-mail konta i klucz API, a następnie kliknij **Deploy Repocket** (Wdróż Repocket). Klucz jest UUID w wersji 4: osiem znaków szesnastkowych, potem trzy grupy po cztery znaki i na końcu dwanaście, oddzielone łącznikami. CashPilotClub odrzuca każdą inną wartość przed skontaktowaniem się z workerem, więc hasło wklejone przez pomyłkę nigdy nie trafia do kontenera. Kolektor zarobków w **Settings → Earnings collection** (Ustawienia → Zbieranie zarobków) to osobne logowanie adresem e-mail i hasłem konta; nie konfiguruje ono kontenera.

### Odzyskiwanie kontenera, który wciąż się restartuje { #recover-a-container-that-keeps-restarting }

Kontener Repocket uruchomiony z hasłem lub inną błędną wartością w `RP_API_KEY` zapisuje w logu błąd 403 `Access denined.` (taką pisownię stosuje Repocket), kończy działanie, a Docker go restartuje. Zmiana obrazu CashPilotClub ani restart kontenera nie zmienia jego środowiska, więc jedynym wyjściem jest nowy kontener:

1. Otwórz Repocket w panelu i kliknij **Remove** (Usuń). Nic nie przepada: Repocket przechowuje twoje saldo i urządzenia po swojej stronie.
2. Wdróż Repocket ponownie i wpisz klucz API ze [strony Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). CashPilotClub odrzuca teraz starą zapisaną wartość, więc ponowne wdrożenie nie może jej przywrócić.
3. Po minucie sprawdź logi kontenera i licznik restartów, aby potwierdzić, że się łączy.

## Konfiguracja Dockera { #docker-configuration }

- **Obraz:** `repocket/repocket`
- **Platformy:** linux/amd64, linux/arm64

### Zmienne środowiskowe { #environment-variables }

| Zmienna | Etykieta | Wymagana | Sekret | Opis |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Tak | Nie | Adres e-mail twojego konta Repocket |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | Tak | Tak | Twój klucz API Repocket ze strony Bandwidth sharing w panelu (nie hasło do twojego konta) |
