---
source_hash: 4eb0eb15c543
---
# Salda wypłat on-chain { #on-chain-payout-balances }

Otwórz **Payouts** (Wypłaty), aby zobaczyć saldo publicznego adresu wypłat. Bitcoin korzysta z
[mempool.space](https://mempool.space/docs/api/rest), a Kaspa z
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon i Solana korzystają z
publicznych węzłów RPC. CashPilotClub może odczytać te adresy bez klucza.

| Co widzisz | Co to oznacza |
|---|---|
| Kwota | Eksplorator zgłosił saldo. Zgłoszone zero pojawia się jako zero. Najedź kursorem na kwotę, aby zobaczyć źródło. |
| **Pending** (Oczekujące) | W Bitcoinie eksplorator widzi niepotwierdzoną zmianę. Plus oznacza, że środki napływają. Minus oznacza, że środki są wydawane. Potwierdzona kwota jest pokazana osobno. |
| **Could not check** (Nie udało się sprawdzić) | Eksplorator nie odpowiedział albo wysłał dane, których CashPilotClub nie potrafił odczytać. |
| **Address not valid** (Nieprawidłowy adres) | Adres nie przeszedł kontroli formatu. CashPilotClub pominął zapytanie. |
| **Private chain** (Prywatny łańcuch) | Odczyt salda Monero wymaga twojego prywatnego klucza podglądu (view key). Sprawdź saldo w swoim portfelu. CashPilotClub nigdy nie prosi cię o ten klucz. |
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
Dlatego CashPilotClub zamiast tego odczytuje przychodzące przelewy. To opisuje adres.
Tylko w jednym przypadku strona idzie dalej i mówi, że wypłata wygląda na zaległą
(zobacz niżej).

| Co widzisz | Co to oznacza |
|---|---|
| **Transfers have arrived** (Przelewy dotarły) | Co najmniej jeden przelew o jakiejś wartości dotarł na adres. Nie pokazuje, kto go wysłał ani ile jest wart. |
| **Nothing received yet** (Jeszcze nic nie otrzymano) | Eksplorator wylistował całą historię adresu i nic nigdy nie wpłynęło. To normalne, zanim usługa osiągnie twój próg wypłaty, albo w przypadku usługi, która płaci tylko na twoje żądanie. |
| **Receipts not checked** (Wpływy niesprawdzone) | Eksplorator zawiódł, historia jest dłuższa niż jedna strona, płatność jest wciąż niepotwierdzona albo żaden eksplorator nie może odpowiedzieć dla tego łańcucha. Najedź kursorem, aby zobaczyć dlaczego. |

Bitcoin odpowiada bez klucza. Ethereum i Polygon wymagają twojego własnego
[klucza API Etherscan](https://etherscan.io/apis) w `CASHPILOT_ETHERSCAN_API_KEY`,
ponieważ publiczne węzły RPC nie potrafią wylistować przelewów. CashPilotClub nie dostarcza wspólnego klucza.
Etherscan widzi wtedy, które adresy sprawdzasz, w powiązaniu z twoim kontem.

W Ethereum i Polygonie CashPilotClub odczytuje każdą listę, którą Etherscan prowadzi dla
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

### Gdy wypłata wygląda na zaległą { #when-a-payout-looks-overdue }

Wiersz może też pokazać **payout looks overdue** (wypłata wygląda na zaległą). CashPilotClub pokazuje to tylko wtedy,
gdy spełnione są wszystkie cztery poniższe warunki:

- Usługa płaci sama, gdy twoje saldo przekroczy minimum, i nie możesz
  zmienić tego minimum. Obecnie jedyną taką usługą jest OCEAN. Pula, w której sam wybierasz
  próg, nigdy nie pokazuje tego ostrzeżenia: jej saldo może pozostawać powyżej
  minimum z katalogu, choć nic nie jest należne.
- Na adres wypłat nigdy nic nie dotarło, a eksplorator wylistował całą
  jego historię.
- Kwalifikujące się odczyty obejmują co najmniej 7 dni kalendarzowych UTC, licząc od
  daty pierwszego odczytu do daty najnowszego odczytu. Najniższe saldo,
  jakie CashPilotClub odczytał każdego dnia, było powyżej tego minimum. Wymaga to co najmniej
  8 dziennych odczytów z rzędu. Dzień dokładnie na poziomie minimum się nie
  liczy. Najnowszy odczyt musi pochodzić z dzisiaj lub z wczoraj.
- Saldo rosło w tych dniach. Saldo, które tylko stoi w miejscu,
  nie pokazuje nowych zarobków, więc CashPilotClub nie może ocenić, czy wypłata jest należna.

CashPilotClub liczy wstecz od najnowszego odczytu. Dzień bez odczytu, odczyt
dla innego adresu, odczyt w innej walucie albo spadek salda
kończy liczenie i nic sprzed tego momentu nie ma znaczenia. Saldo tylko rośnie,
dopóki pieniądze nie odpłyną, więc po spadku tydzień zaczyna się od nowa. Liczą się tylko własne odczyty tego serwera:
salda zaimportowane z workerów się nie liczą. Odczyty sprzed chwili, gdy CashPilotClub zaczął zapisywać
adres i najniższe saldo dnia, też się nie liczą, więc ostrzeżenie
może się pojawić dopiero po tygodniu nowych odczytów. To samo dotyczy sytuacji, gdy uruchomisz
starszy CashPilotClub na tych samych danych, a potem znów zaktualizujesz: starsza wersja
nie przechowuje tych zapisów, więc CashPilotClub o nich zapomina i zaczyna tydzień od nowa.

Tuż przed pokazaniem ostrzeżenia CashPilotClub ponownie pyta eksplorator i pomija
swoją pamięć podręczną. Wypłata, która dotarła kilka minut temu, od razu usuwa ostrzeżenie,
a wiersz pokazuje tę nowszą odpowiedź. Jeśli nowy odczyt pojawi się, gdy eksplorator
odpowiada, CashPilotClub wycofuje ostrzeżenie do następnego sprawdzenia. Jeśli strona nie może
odświeżyć wpływów, zdejmuje każde ostrzeżenie, dopóki sprawdzenie się nie powiedzie.

Ostrzeżenie nie ma zastosowania, jeśli masz z usługą indywidualną umowę o wypłatach
albo jeśli płaci ci przez Lightning: eksplorator nie widzi ani jednego, ani drugiego. W przeciwnym razie
oznacza, że wypłata wygląda na należną i nie dotarła. Sprawdź panel usługi.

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
