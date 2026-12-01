---
source_hash: 8dce62a2140c
---
# Eksport dochodów do celów podatkowych { #income-export-for-taxes }

Otwórz **Payouts** (Wypłaty), znajdź **Income for taxes** (Dochody do celów podatkowych) i wybierz zakres dat, walutę i format. **This year** (Ten rok) obejmuje okres do dzisiaj, a **Last year** (Zeszły rok) poprzedni rok kalendarzowy. Zostaw daty puste, aby wyeksportować dostępną historię do dzisiaj. CashPilot używa dat UTC i uwzględnia oba końce zakresu.

**Format** (Format) ma trzy opcje:

- **CashPilot CSV (all rows)** (CashPilot CSV (wszystkie wiersze)). Każdy wiersz zarobiony, naliczony i wypłaty, z kolumnami opisanymi poniżej.
- **Koinly universal: payouts (cash basis)** (Koinly universal: wypłaty (metoda kasowa)). Plik, który Koinly importuje bez zmian. Ma jeden wiersz na każdą potwierdzoną wypłatę. Zobacz [Plik Koinly](#koinly-file).
- **Koinly universal: earnings (accrual basis)** (Koinly universal: zarobki (metoda memoriałowa)). Ten sam format Koinly, z dochodem zarobionym i naliczonym zsumowanym dla każdego zakończonego miesiąca UTC.

Ten eksport nie jest poradą podatkową. Zapisuje to, co widział CashPilot. To przepisy podatkowe w miejscu, w którym składasz zeznanie, decydują, co i kiedy musisz zgłosić.

CashPilot usuwa odczyty zarobków 400 dni po ich zapisaniu. Zachowuje ostatni starszy odczyt każdej usługi, aby móc zmierzyć kolejny wzrost. CSV korzysta z historii, która została, więc miniony rok może zawierać tylko część dochodu zarobionego lub naliczonego.

## Coroczne przypomnienie { #the-yearly-reminder }

Od 1 grudnia do 31 stycznia CashPilot przypomina właścicielom o pobraniu eksportu. Przypomnienie pojawia się pod ikoną dzwonka na panelu, z linkami do eksportu i tej strony. Kanały powiadomień otrzymują je raz w grudniu i raz w styczniu, poza godzinami ciszy ustawionymi w **Ustawienia** > **Powiadomienia**. Domyślne godziny ciszy to od 21:00 do 09:00. Przypomnienie pojawia się tylko wtedy, gdy w danym roku CashPilot ma odczyt większy od zera lub potwierdzoną wypłatę.

- **W grudniu** informuje, że rok dobiega końca. Większość krajów opodatkowuje rok kalendarzowy, w tym Hiszpania.
- **W styczniu** rok jest kompletny. To także ostatni miesiąc, w którym cały rok jest jeszcze dostępny: odczyty są usuwane po 400 dniach, więc pierwsze dni roku zaczynają znikać na początku lutego. Zeznanie składa się często później, na przykład w Hiszpanii od kwietnia do czerwca, więc pobierz rok w styczniu i zachowaj plik.

**Dismiss** (Odrzuć) w grudniu ukrywa je do 1 stycznia, kiedy pojawia się jeszcze raz dla kompletnego roku. **Dismiss** (Odrzuć) w styczniu ukrywa je do następnego grudnia.

## Wybierz metodę ewidencji { #choose-an-accounting-basis }

- **Metoda kasowa.** Używaj wierszy wypłat. Zapisują pieniądze, które usługa wypłaciła. CashPilot uwzględnia tylko potwierdzone wypłaty.
- **Metoda memoriałowa.** Używaj wierszy zarobionych i naliczonych. Wiersze zarobione pokazują środki, które możesz wypłacić na warunkach usługi. Wiersze naliczone pokazują niewypłacone środki w puli, których pula może nigdy nie wypłacić.

Dla tego samego dochodu stosuj jedną metodę. Dodanie wierszy wypłat do wierszy zarobionych i naliczonych może policzyć te same pieniądze dwa razy. Sprawdź, która metoda dotyczy twojego zeznania.

## Kolumny CSV { #csv-columns }

| Kolumna | Znaczenie |
|---|---|
| date | Dzień UTC późniejszego odczytu lub wypłaty. Wypłata ma datę, którą wpisałeś, albo dzień, w którym CashPilot ją wykrył. |
| period_start | Dzień UTC poprzedniego odczytu dla tej usługi i źródła. Puste dla wypłat. Luka między odczytami oznacza, że kwota obejmuje cały ten okres. |
| kind | earned, accrued lub payout. |
| service | Identyfikator usługi w CashPilot. |
| coin | Kod waluty lub tokena zapisany przez CashPilot. |
| amount | Kwota w tej walucie lub tokenie. |
| usd_rate | Liczba dolarów amerykańskich za jednostkę coin. |
| usd_value | Kwota wyceniona w dolarach amerykańskich. |
| local_currency | Waluta fiat wybrana do eksportu. |
| local_rate | Liczba jednostek wybranej waluty za jednego dolara amerykańskiego. |
| local_value | Kwota wyceniona w wybranej walucie. |
| method | Metoda wypłaty, jeśli została zapisana. |

Pusta wycena oznacza, że kurs był niedostępny. Kwota w walucie natywnej nadal jest podana. CashPilot pomija w odczytach zarobków wewnętrzne punkty, takie jak punkty Grass. Pierwszy odczyt dla każdego źródła daje saldo otwarcia. Kolejne wiersze zapisują wzrosty, więc CSV może zaczynać się po najstarszym odczycie w wybranym zakresie.

Jeśli to samo konto odczytuje więcej niż jedno źródło, CSV może policzyć ten dochód więcej niż raz.

Kurs USD pochodzi z późniejszego odczytu lub z zapisu wypłaty. Gdy CashPilot uzupełnia cenę odczytu wstecz, używa ceny CoinGecko z godziny 00:00 UTC tego dnia. Do przeliczenia USD na wybraną walutę CashPilot używa najnowszego kursu referencyjnego EBC z dnia wiersza lub wcześniejszego. Obejmuje to weekendy, święta i dni, w których EBC jeszcze nie opublikował kursu. [Dzienne kursy Frankfurter](https://frankfurter.dev/v1/)

Frankfurter udostępnia do eksportu te waluty. [Obsługiwane waluty](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR i ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD i ZAR.

Wybierz USD, jeśli twojej waluty nie ma na tej liście albo Frankfurter jest niedostępny.

## Plik Koinly { #koinly-file }

Oba formaty Koinly używają szablonu Universal Koinly. Koinly odczytuje kolumny po nazwie. [Szablon Universal w Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

Przykład używa zmyślonych kwot.

| Kolumna | Co zapisuje CashPilot |
|---|---|
| Date | Czas UTC w formacie YYYY-MM-DD HH:mm:ss. Wypłata zachowuje zapisany czas. Wypłata wpisana ręcznie ma 12:00:00. Miesięczny wiersz zarobków używa ostatniego dnia swojego miesiąca o 00:00:00. |
| Sent Amount, Sent Currency | Puste. Dochód to wpłata, więc wypełniona jest tylko strona Received. |
| Received Amount, Received Currency | Kwota oraz coin w postaci, w jakiej zapisał go CashPilot. |
| Fee Amount, Fee Currency | Puste. CashPilot nie zapisuje opłat. |
| Net Worth Amount, Net Worth Currency | Wartość w wybranej walucie. Jeśli brakuje tego kursu, wartość jest w USD. Oba pola są puste, gdy coin nie miał ceny, a Koinly używa wtedy własnej ceny. Wiersz miesięczny ma wartość tylko wtedy, gdy każdy odczyt w nim ma wartość w tej samej walucie. |
| Tag | mining dla usług kopania, reward dla usług DePIN oraz other income dla usług przepustowości, przestrzeni dyskowej i mocy obliczeniowej. Koinly liczy wszystkie trzy jako dochód. |
| Description | CashPilot, identyfikator usługi oraz metoda wypłaty albo miesiąc, który obejmuje wiersz, od jego pierwszego do ostatniego dnia. |
| TxHash | Puste. CashPilot nie zapisuje hashy transakcji. |

Koinly wycenia raport podatkowy według liczby transakcji w roku podatkowym: do 100, 1000, 3000 lub 10 000. [Plany podatkowe Koinly](https://support.koinly.io/en/articles/9856841-tax-plans) Odczyty zarobków przychodzą mniej więcej raz dziennie dla każdej usługi, więc jeden wiersz na odczyt daje dla 10 usług około 3650 wierszy rocznie. Dlatego plik memoriałowy ma jeden wiersz na każdy miesiąc, usługę, coin i rodzaj: około 120 wierszy rocznie dla 10 usług. Każdy odczyt dostaje wartość ze swojego dnia, zanim CashPilot doda go do miesiąca. Gdy każdy odczyt ma wartość, łączna wartość miesiąca jest więc taka sama jak w CashPilot CSV. Ceną jest data: Koinly widzi, że coiny wpływają ostatniego dnia miesiąca. Użyj CashPilot CSV, jeśli musisz zgłosić każdy wpływ w jego własnym dniu.

Plik memoriałowy zawiera tylko pełne, zakończone miesiące UTC, więc wiersz miesiąca zwykle nie zmienia się po imporcie:

- Zakres jest dociągany do granic miesięcy. Początek przesuwa się wstecz na 1. dzień swojego miesiąca, a koniec do przodu na ostatni dzień swojego miesiąca.
- Bieżący miesiąc jest pomijany do jego końca, bo dzisiejszy odczyt wciąż się zmienia. Po zakończeniu miesiąca wyeksportuj ponownie, aby go dodać.
- Miesiąc jest pomijany także wtedy, gdy usuwanie po 400 dniach może usunąć jeden z jego odczytów. **Income for taxes** (Dochody do celów podatkowych) pokazuje, które miesiące zawiera plik, zanim go pobierzesz.
- Późniejszy eksport powtarza datę, coin i kwotę każdego wiersza, więc Koinly pomija go jako duplikat. [Wykrywanie duplikatów w Koinly](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Puste Net Worth może później dostać wartość, gdy CashPilot uzupełni brakującą cenę. Koinly zachowuje wiersz, który zaimportowałeś jako pierwszy.
- Zakończony miesiąc wciąż może się zmienić. Gdy sparujesz CashPilot Desktop, wysyła on wcześniejsze odczyty, a CashPilot może później uzupełnić brakującą cenę. Po sparowaniu klienta albo gdy suma miesiąca różni się od tej w Koinly, najpierw pobierz nowy eksport i potwierdź, że nadal zawiera ten miesiąc (starsze miesiące poza okresem przechowywania są pomijane). Następnie trwale usuń wiersze CashPilot z tego miesiąca w Koinly, zanim zaimportujesz nowy plik. Zwykłe usunięcie tylko przekreśla wiersz. Koinly pomija wtedy ten sam wiersz w nowym pliku jako duplikat i tego dochodu brakuje. [Koinly: usuwanie i trwałe usuwanie transakcji](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Jeśli zakres nie zawiera żadnego zakończonego miesiąca, CashPilot odmawia eksportu i podaje powód.

Plik kasowy ma jeden wiersz na każdą potwierdzoną wypłatę. Wypłat jest zwykle znacznie mniej niż odczytów, więc metoda kasowa daje najmniejszą liczbę transakcji. Używaj jej, jeśli pozwala na to twoje zeznanie.

Jeśli ponownie dodajesz zaimportowaną wcześniej wypłatę, a jej wiersz w Koinly został trwale usunięty, ponownie zaimportuj wypłatę z nowego eksportu. W pozostałych przypadkach porównaj całe wiersze, w tym kolumny Description i Tag. Jeśli są identyczne, zachowaj lub przywróć oryginalny wiersz. Jeśli się różnią, upewnij się, że poprawiona wypłata znajduje się w nowym eksporcie. Przed jej zaimportowaniem trwale usuń stary wiersz z Koinly. Zwykłe usunięcie może zablokować import, gdy zmieniła się tylko wycena.

Każdy plik Koinly korzysta z jednej metody księgowania. Plik dla metody kasowej zawiera wypłaty, a plik dla metody memoriałowej zawiera przychody. Nie importuj obu plików na to samo konto Koinly. Jeśli kilka źródeł odczytuje to samo konto u dostawcy, sprawdź, czy plik dla metody memoriałowej nie zlicza dwukrotnie tych samych przychodów.

Przed importem pliku dla metody kasowej użyj identyfikatora usługi w kolumnie Description, aby znaleźć wypłaty do portfeli, które Koinly już synchronizuje. Dopasuj każdą wypłatę do osobnej zsynchronizowanej wpłaty. Porównaj datę i godzinę w UTC, walutę i kwotę. Jeśli dopasowanie jest niepewne, Koinly pokazuje transfer lub kwota wpłaty się różni, zachowaj wiersz CSV i uzgodnij transakcje przed importem.

Jeśli plik CSV zawiera Net Worth Amount dla pasującej wypłaty, porównaj tę kwotę i jej walutę z wartością zsynchronizowanej wpłaty. Jeśli wartość jest inna lub jej brakuje i chcesz użyć wyceny z pliku CSV, wpisz łączną wartość wpłaty w walucie podanej w pliku CSV. [Ustawianie wartości w Koinly](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Przed usunięciem pasującego wiersza z pliku CSV oznacz zsynchronizowaną wpłatę tagiem w Koinly i sprawdź, czy pojawia się jako przychód. Następnie usuń z pliku CSV tylko pasujące wiersze. Jeśli ta wypłata została już zaimportowana do Koinly, usuń tam zduplikowany wiersz CashPilot.

Koinly może odrzucić tag przy wpłacie fiat, takiej jak wypłata w USD na PayPal. Wtedy nie liczy tego wiersza jako dochodu. Sprawdź raport dochodów w Koinly i weź dochód fiat z CashPilot CSV, jeśli Koinly go pomija.

Zaimportuj plik do portfela Koinly jako własny plik CSV. Nie masz jeszcze konta Koinly? Możesz zarejestrować się przez [link polecający](https://koinly.io/?via=FFF185D5) CashPilot (nic cię to nie kosztuje; Koinly płaci projektowi prowizję od płatnych planów) albo wejść bezpośrednio na [koinly.io](https://koinly.io).

## Import do innego narzędzia { #import-into-another-tool }

Przed importem przekonwertuj CSV do formatu narzędzia. Najpierw wybierz wiersze dla swojej metody ewidencji. Pomiń wiersze wypłat dla portfela, który narzędzie już synchronizuje.

### rotki { #rotki }

Użyj Generic Events z tymi nagłówkami.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Ustaw Type na Income, a Location na external. rotki przyjmuje też Deposit, Withdrawal, Loss, Spend i Staking, gdy te typy opisują zdarzenie. Przypisz coin do Currency, amount do Amount, a service do Description. Używaj identyfikatora zasobu rotki tam, gdzie różni się od kodu coin. Przekonwertuj date na uniksowy znacznik czasu UTC w milisekundach. Oba pola opłat zostaw puste. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

Wybierz format Koinly w **Format** (Format). Zobacz [Plik Koinly](#koinly-file). Aby zamiast tego ręcznie zmapować CashPilot CSV, użyj wymaganych kolumn szablonu Universal.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Sformatuj Date jako YYYY-MM-DD HH:mm:ss w UTC. Ustaw Received Amount z amount, a Received Currency z coin. Oba pola Sent zostaw puste. Dla znanych wartości przypisz local_value i local_currency do opcjonalnych Net Worth Amount i Net Worth Currency. W kolumnie Tag użyj mining lub reward, gdy to pasuje. Description i TxHash są opcjonalne. [Szablon Universal w Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

Nie masz jeszcze konta Koinly? Możesz zarejestrować się przez [link polecający](https://koinly.io/?via=FFF185D5) CashPilot (nic cię to nie kosztuje; Koinly płaci projektowi prowizję od płatnych planów) albo wejść bezpośrednio na [koinly.io](https://koinly.io).

### CoinTracking { #cointracking }

Przekonwertuj wiersze dochodów do zwykłego formatu CSV CoinTracking. Custom Importer wymaga pól transakcji po obu stronach, a wiersz dochodu ma tylko stronę kupna. [Wymagania Custom Importer w CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Ustaw Type na Income lub Mining, zależnie od przypadku. Przypisz amount do Buy Amount, coin do Buy Currency, a service do Comment. Pola Sell zostaw puste. Sformatuj Date jako DD.MM.YYYY HH:MM:SS. Eksport podaje dzień UTC, więc jako godzinę użyj 00:00:00. Używaj etykiet typów w języku swojego konta. [Zwykły format CSV CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

Nie masz jeszcze konta CoinTracking? Ten link rejestracyjny daje 10% zniżki na każdy płatny plan: https://cointracking.info?ref=G962413. To link polecający. CoinTracking płaci projektowi CashPilot 20% tego, co zapłacisz, a ciebie nie kosztuje to więcej.
