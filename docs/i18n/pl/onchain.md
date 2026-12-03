---
source_hash: 47c31afd6ef6
---
# Salda wypłat on-chain { #on-chain-payout-balances }

Otwórz **Payouts** (Wypłaty), aby zobaczyć saldo publicznego adresu wypłat. Bitcoin korzysta z
[mempool.space](https://mempool.space/docs/api/rest), a Kaspa z
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon i Solana korzystają z
publicznych węzłów RPC. CashPilot może odczytać te adresy bez klucza.

| Co widzisz | Co to oznacza |
|---|---|
| Kwota | Eksplorator zgłosił saldo. Zgłoszone zero pojawia się jako zero. Najedź kursorem na kwotę, aby zobaczyć źródło. |
| **Pending** (Oczekujące) | W Bitcoinie eksplorator widzi niepotwierdzoną zmianę. Plus oznacza, że środki napływają. Minus oznacza, że środki są wydawane. Potwierdzona kwota jest pokazana osobno. |
| **Could not check** (Nie udało się sprawdzić) | Eksplorator nie odpowiedział albo wysłał dane, których CashPilot nie potrafił odczytać. |
| **Address not valid** (Nieprawidłowy adres) | Adres nie przeszedł kontroli formatu. CashPilot pominął zapytanie. |
| **Private chain** (Prywatny łańcuch) | Odczyt salda Monero wymaga twojego prywatnego klucza podglądu (view key). Sprawdź saldo w swoim portfelu. CashPilot nigdy nie prosi cię o ten klucz. |
| Kreska | Dla tego wiersza nie ma adresu ani czytnika albo sprawdzanie jest wyłączone. Gdy wyłącza je jakieś ustawienie, najedź kursorem na kreskę, aby zobaczyć które. |

Publiczny punkt końcowy Kaspy zgłasza jedno saldo. Nie podaje osobnej kwoty
oczekującej.

Kolumna on-chain pokazuje saldo adresu w tej chwili. Może obejmować
przelewy z innych źródeł. Niewypłacone saldo puli pokazuje, co pula
wciąż trzyma dla ciebie. Wypłata OCEAN przez Lightning nie pojawia się w
saldzie on-chain. Saldo nie powie ci też, które przelewy przyszły z
twojej puli.

## Co dotarło na adres { #what-arrived-at-the-address }

Pod saldem każdy wiersz mówi też, czy na adres kiedykolwiek cokolwiek dotarło.
Niskie saldo niczego nie dowodzi: tak właśnie wygląda przenoszenie twoich pieniędzy.
Dlatego CashPilot zamiast tego odczytuje przychodzące przelewy. To opisuje adres.
Nie rozstrzyga, czy usługa jest ci winna wypłatę.

| Co widzisz | Co to oznacza |
|---|---|
| **Transfers have arrived** (Przelewy dotarły) | Co najmniej jeden przelew o jakiejś wartości dotarł na adres. Nie pokazuje, kto go wysłał ani ile jest wart. |
| **Nothing received yet** (Jeszcze nic nie otrzymano) | Eksplorator wylistował całą historię adresu i nic nigdy nie wpłynęło. To normalne, zanim usługa osiągnie twój próg wypłaty, albo w przypadku usługi, która płaci tylko na twoje żądanie. |
| **Receipts not checked** (Wpływy niesprawdzone) | Eksplorator zawiódł, historia jest dłuższa niż jedna strona, płatność jest wciąż niepotwierdzona albo żaden eksplorator nie może odpowiedzieć dla tego łańcucha. Najedź kursorem, aby zobaczyć dlaczego. |

Bitcoin odpowiada bez klucza. Ethereum i Polygon wymagają twojego własnego
[klucza API Etherscan](https://etherscan.io/apis) w `CASHPILOT_ETHERSCAN_API_KEY`,
ponieważ publiczne węzły RPC nie potrafią wylistować przelewów. CashPilot nie dostarcza wspólnego klucza.
Etherscan widzi wtedy, które adresy sprawdzasz, w powiązaniu z twoim kontem.

W Ethereum i Polygonie CashPilot odczytuje każdą listę, którą Etherscan prowadzi dla
adresu: transfery tokenów (ERC-20, ERC-721 i ERC-1155), zwykłe i wewnętrzne
transakcje, nagrody za blok oraz, w Ethereum, nagrody za bloki wujków (uncle) i wypłaty
środków walidatorów. Przelew z adresu na ten sam adres się nie liczy. Jednego uznania
nie wylistuje żaden eksplorator: kontrakt tokena może przyznać tokeny adresowi podczas
tworzenia kontraktu, bez zapisu przelewu. Żadna usługa nie płaci w ten sposób.

Kaspa pokazuje tylko **Transfers have arrived** (Przelewy dotarły), gdy adres ma saldo:
jej publicznemu eksploratorowi nie można ufać, że wylistuje pełną historię adresu.
Solana pozostaje niesprawdzona: wypłata w tokenach trafia na osobne konto tokenów,
którego własna historia adresu nie wylistowuje.

Pusta zmienna `CASHPILOT_ONCHAIN_URL_<CHAIN>` wyłącza też to sprawdzanie dla tego
łańcucha.

## Wybierz, dokąd trafia zapytanie { #choose-where-the-lookup-goes }

Każde zapytanie udostępnia eksploratorowi twój publiczny adres wypłat i IP serwera UI.
Eksplorator może powiązać adresy, które sprawdzasz z tego samego IP.

Jeśli prowadzisz własny węzeł, ustaw bazowy URL w środowisku kontenera UI.
Zostaw zmienną nieustawioną, aby użyć domyślnego. Ustaw ją na pustą wartość, aby wyłączyć
sprawdzanie dla tego łańcucha.

Na przykład nadpisanie Compose dla usługi UI mogłoby zawierać:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Przy konfiguracji Bitcoina lub Kaspy użyj bazowego URL-a API Esplora lub Kaspa.
Punkt końcowy Bitcoina podaje też trudność sieci i nagrody za blok potrzebne do
[oczekiwanych zarobków](fleet.md#running-costs) puli bitcoinowej. Ten odczyt wymaga
backendu mempool (jego API `/v1/mining`); zwykły serwer Esplora odpowiada tylko na
zapytanie o saldo, a wiersz puli nie pokazuje wtedy oczekiwanej kwoty.
Dla Ethereum, Polygon i Solany ustaw odpowiednie zmienne
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` lub
`CASHPILOT_ONCHAIN_URL_SOLANA` na URL RPC węzła. Użyj URL-a HTTP lub HTTPS
bez danych logowania, parametrów zapytania i fragmentu. Zastosuj zmianę,
tworząc kontener UI od nowa z nowym środowiskiem.
