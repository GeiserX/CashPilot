---
source_hash: d1a9cc40119b
---
# Traffmonetizer { #traffmonetizer }

> **Kategoria:** Udostępnianie przepustowości | **Stan:** Aktywna
>
> **Strona internetowa:** [traffmonetizer.io](https://traffmonetizer.io/?aff=2111758)
>
> <small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

## Opis { #description }

Traffmonetizer pozwala zarabiać na ruchu internetowym, udostępniając przepustowość zweryfikowanym firmom. Jego [regulamin](https://traffmonetizer.io/terms-of-service) zezwala wyłącznie na domowy adres IP i zabrania używania serwerów, VPN-ów oraz proxy, więc usługa nie nadaje się na VPS. Używa prostego uwierzytelniania tokenem przekazywanym w argumentach wiersza poleceń. Obsługuje architektury ARM dla Raspberry Pi i podobnych urządzeń.

## Szacowane zarobki { #earning-estimates }

| Wskaźnik | Wartość |
|--------|-------|
| Miesięczny zakres | 0–5 $ (szacunkowo) |
| Na | urządzenie |
| Minimalna wypłata | 10 $ |
| Częstotliwość wypłat | Na żądanie |
| Metody płatności | Kryptowaluty, bank |

> W USA i UE zarobki są wyższe. Każde domowe łącze, na którym uruchomisz usługę, dodaje własny domowy adres IP. Regulamin zabrania VPN-ów i proxy, więc proxy nie jest sposobem na dodawanie adresów IP.

> **Jeden publiczny adres IP dzieli ruch.** Gdy kilka urządzeń używa tego samego domowego adresu IP, Traffmonetizer dzieli ruch między nie. Dodawanie urządzeń na tym łączu nie zwiększa łącznych zarobków.

## Wypłaty { #cashing-out }

Minimum 10 $. PayPal nie jest już oferowany. Najpierw zapisz w profilu jedną metodę wypłaty: USDT w sieci Solana lub TON (najniższe opłaty), Arbitrum (niskie opłaty) albo Tron TRC20 (wysokie opłaty sieciowe), ewentualnie przelew bankowy od 1000 $. Pierwszy zapisany adres zaczyna obowiązywać od razu; jego późniejsza zmiana wymaga potwierdzenia e-mailem. Panel może poprosić o kontakt w komunikatorze (WhatsApp, Telegram lub Skype) przed pierwszą wypłatą. Wniosek obejmuje wypłatę pełnych dolarów, a centy pozostają w saldzie.

## Przeniesienie domeny na traffmonetizer.io (listopad 2026) { #domain-move-to-traffmonetizerio-november-2026 }

2 listopada 2026 domena traffmonetizer.com przestała się rozwiązywać: rejestrator wstrzymał domenę. Traffmonetizer przeniósł stronę internetową, panel i API na traffmonetizer.io, ogłosił to e-mailem 3 listopada i tego samego dnia opublikował nowy obraz `traffmonetizer/cli_v2`. Kontenery na starszym obrazie nadal zapisują w logach `Status: [any ip] - disconnected` i nic nie zarabiają.

Jeśli uruchamiałeś Traffmonetizer przed przeniesieniem:

1. **Usuń kontener z VPS-ów i serwerów.** Nie uruchamiaj Traffmonetizer na VPS ani serwerze. Jeśli już tam działa, usuń kontener w CashPilotClub.
2. **Wdróż ponownie tylko na workerach z domowym IP.** Na każdym workerze z domowym adresem IP otwórz wiersz Traffmonetizer w CashPilotClub i wdróż ponownie bez żadnych zmian. Wdrożenie pobierze nowy obraz i zachowa twój token oraz nazwę urządzenia. `docker logs cashpilot-traffmonetizer` powinno następnie pokazać `connected`. Obecny token nadal działa dla kontenera.
3. **Wymień token kolektora zarobków, jeśli zostanie odrzucony.** Token skopiowany wcześniej z app.traffmonetizer.com otrzymał od nowego API odpowiedź `401 Unauthorized`, a świeży token z nowego panelu zadziałał od razu. Jeśli CashPilotClub zgłasza odrzucenie twojego tokenu Traffmonetizer, zaloguj się na [app.traffmonetizer.io](https://app.traffmonetizer.io), skopiuj `authToken` zgodnie z krokiem 2 konfiguracji i wklej go w **Settings → Earnings collection** (Ustawienia → Zbieranie zarobków).

Konto, saldo i urządzenia zostały przeniesione bez zmian. Stare linki polecające przestają działać ze starą domeną; `https://traffmonetizer.io/?aff=<your code>` działa tak samo.

## Wymagania { #requirements }

| Wymaganie | Wartość |
|-------------|-------|
| Domowy adres IP | Tak (regulamin zabrania serwerów, VPN-ów i proxy) |
| Urządzenia na IP | Bez limitu |
| Minimalna przepustowość | Brak |
| Wymagane GPU | Nie |
| Minimalna przestrzeń dyskowa | Brak |
| Obsługiwane platformy | Docker, Windows, Macos, Android |

## Instrukcja konfiguracji { #setup-instructions }

### 1. Utwórz konto { #1-create-an-account }

Zarejestruj się w [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Link polecający: opiekun projektu CashPilotClub może otrzymać z niego prowizję.</small>

### 2. Uzyskaj dane logowania { #2-get-your-credentials }

Zaloguj się na [app.traffmonetizer.io](https://app.traffmonetizer.io), naciśnij F12, otwórz **Application → Local Storage → https://app.traffmonetizer.io** i skopiuj wartość `authToken`. Kolektor zarobków CashPilotClub używa tego samego tokenu w **Settings → Earnings collection** (Ustawienia → Zbieranie zarobków).

### 3. Wdróż za pomocą CashPilotClub { #3-deploy-with-cashpilot }

Wybierz workera z domowym adresem IP. W interfejsie webowym CashPilotClub otwórz **Catalog** (Katalog) i kliknij **Add** (Dodaj) w wierszu **Traffmonetizer** albo kliknij **+ Add service** (+ Dodaj usługę) na górnym pasku i wybierz usługę tam. Wklej token, a następnie kliknij **Deploy Traffmonetizer** (Wdróż Traffmonetizer).

## Konfiguracja Dockera { #docker-configuration }

- **Obraz:** `traffmonetizer/cli_v2`
- **Platformy:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub oznacza każdy tag tego obrazu jako `linux/amd64`, również rzeczywiste kompilacje ARM, więc Docker nie potrafi sam ich wybrać. CashPilotClub wdraża `arm64v8` na workerze ARM 64-bitowym, a `arm32v7` na 32-bitowym, kierując się architekturą zgłoszoną przez workera. Przy ręcznym uruchamianiu na Raspberry Pi jawnie użyj tagu `arm64v8` (lub `arm32v7`).

### Zmienne środowiskowe { #environment-variables }

| Zmienna | Etykieta | Wymagana | Sekret | Opis |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Tak | Tak | Wartość `authToken` w Local Storage twojej przeglądarki na app.traffmonetizer.io |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | Nie | Nie | Nazwa wyświetlana w panelu do zarządzania urządzeniem (domyślnie: `cashpilot-{hostname}`) |
