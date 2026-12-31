---
source_hash: 52ef696e0271
---
# Czekające pieniądze: przypomnienia, zanim stracisz zarobki { #money-waiting-reminders-before-you-lose-earnings }

Niektórzy dostawcy odbierają pieniądze, które leżą zbyt długo. Saldo może wygasnąć po
miesiącach bez aktywności. Okno na odebranie środków może się zamknąć. Dostawca może zablokować
konto, przestać płacić albo zamknąć działalność, gdy twoje saldo wciąż u niego leży.
CashPilotClub już odczytuje większość tego, czego potrzebuje, żeby to przewidzieć.
Panel **Money waiting** (Czekające pieniądze) na stronie głównej pokazuje, co zrobić i do kiedy, a
twoje kanały powiadomień dostają push przed każdym terminem. Przypomnienie ze stałą
datą, takie jak okno na odebranie środków, pojawia się też w dzwonku panelu.

CashPilotClub nigdy niczego za ciebie nie odbiera ani nie wypłaca. Każde przypomnienie prowadzi
do własnej strony dostawcy i tam działasz. Są dwa wyjątki, oba tylko tam,
gdzie pozwalają na to warunki dostawcy, i oba opisane na stronie
[Codzienne nagrody](daily-rewards.md): nagroda, którą właściciel odbiera w panelu Daily
rewards (Codzienne nagrody), oraz nagroda, którą CashPilotClub odbiera samodzielnie, gdy właściciel włączy
automatyczne odbieranie dla tej usługi.

## O czym przypomina { #what-it-reminds-you-about }

**Zasady z warunków samego dostawcy.** Każda zasada cytuje warunki dostawcy
lub jego stronę pomocy oraz datę, kiedy ktoś ostatnio ją przeczytał. Otwiera ją link **Source** (Źródło)
w menu **More** (Więcej) danego wiersza.

| Usługa | Przypomnienie | Kiedy |
|---|---|---|
| Grass | Odbierz swoje USDC ze Stage 2 | Do 21 stycznia 2027: Grass zamyka odbiór 22 stycznia 2027 i zatrzymuje to, czego nie odebrano. |
| MystNodes | Odbierz nagrody z ostatniego miesiąca | W ciągu 30 dni od każdej miesięcznej dystrybucji |
| Honeygain | Wypłać saldo | 24 miesiące po tym, jak pierwszy raz osiągnęło $20 |
| Honeygain | Utrzymuj udostępnianie na urządzeniu albo zrób wypłatę | 6 miesięcy po ostatniej aktywności lub wypłacie |
| Bitping | Wypłać saldo | 12 miesięcy po ostatniej wypłacie |
| Salad | Zdobądź trochę Reward Points albo wydaj saldo | 12 miesięcy po tym, jak saldo ostatnio wzrosło. Wydanie jego części tego nie resetuje. |

**Wypłata.** CashPilotClub informuje cię, gdy saldo osiągnie minimum dostawcy.
Dotyczy to każdej usługi, z której zbiera dane, poza usługami, które
wypłacają same. Saldo musi być też warte co najmniej $5, żeby dostawca
z minimum 5 centów nie nękał cię od pierwszego centa. Gdy minimum dostawcy
jest wyższe, obowiązuje minimum dostawcy. Gdy CashPilotClub nie potrafi
przeliczyć minimum lub salda, nic nie pokazuje. Nigdy nie zgaduje, że
możesz wypłacić.

**Wygasanie danych logowania.** Dostajesz push, zanim zapisany token lub ciasteczko wygaśnie.
CashPilotClub używa daty wygaśnięcia, którą podaje sam token lub ciasteczko. Gdy żadnej
nie podaje, CashPilotClub przyjmuje typowy czas życia tego rodzaju danych logowania, liczony
od dnia, w którym je zapisałeś. Właściciele widzą to już w **Needs attention** (Wymaga uwagi),
z przyciskiem **Renew** (Odnów), więc panel tego nie powtarza. Przypomnienia o danych logowania
z API dostają tylko właściciele, tak samo jak przy kontroli kondycji danych logowania.
Dane logowania odrzucone przez dostawcę są już w dzwonku i już wysłane jako push,
więc nie są wysyłane ponownie.

**Twój roczny eksport dochodów.** Od 1 do 31 stycznia właściciele otrzymują przypomnienie o pobraniu eksportu dochodów za poprzedni rok kalendarzowy, jeśli CashPilotClub zarejestrował dochód za ten rok.
[Eksport dochodów do podatków](income-export.md#the-yearly-reminder) wyjaśnia, kiedy go pobrać.

## Których usług dotyczy { #which-services-it-covers }

Przypomnienie dotyczy usługi, z której korzystasz: wdrożonej, ustawionej przez ciebie
jako zewnętrzna w **Settings** (Ustawienia) – robi to zapisanie jej danych logowania – albo aplikacji, którą zgłasza telefon. Usługa, którą usunąłeś,
nadal się liczy, dopóki ma saldo, ponieważ zegary braku aktywności zaczynają biec,
gdy usługa przestaje działać. Własne usługi i wycofane usługi nie dostają przypomnień.

## W dzwonku { #in-the-bell }

Dzwonek pokazuje dwa rodzaje przypomnień:

- **Terminy.** Zasada z katalogu ze stałą datą, taka jak odbiór w Grass,
  jest widoczna od pierwszego ostrzeżenia, dopóki data nie minie. Widzi ją każdy, kto może oglądać
  panel. **Done** (Zrobione) tam działa tak samo jak **Done** (Zrobione) w Money waiting (Czekające pieniądze):
  ukrywa przypomnienie dla całego gospodarstwa domowego. **Snooze** (Odłóż) i **Mute** (Wycisz) w Money
  waiting (Czekające pieniądze) ukrywają je też w dzwonku.
- **Twój eksport dochodów.** Tylko dla właścicieli, ponieważ tylko właściciele mogą pobrać
  eksport. **Dismiss** (Odrzuć) ukrywa je do następnego stycznia.

Zegary aktywności, miesięczne okna i wypłaty zostają tylko w Money waiting (Czekające pieniądze). Są
inne dla każdej instalacji i często wracają, więc zapełniłyby
dzwonek.

## Daty i „lub wcześniej” { #dates-and-or-earlier }

Zegary aktywności liczą od tego, co zarejestrował CashPilotClub:

- ostatniego wzrostu salda,
- ostatniej wypłaty,
- albo pierwszego odczytu równego minimum lub wyższego.

Czasem zegar zaczął biec przed pierwszym odczytem CashPilotClub. Wtedy prawdziwy
termin może być wcześniejszy, niż CashPilotClub widzi, a wiersz mówi
„do 3 października 2027 lub wcześniej”.

CashPilotClub usuwa historię zarobków po 400 dniach, a zegar Honeygain
biegnie przez 730 dni. Dlatego CashPilotClub zapisuje początek każdego zegara, gdy pierwszy raz
go zobaczy, i trzyma go, nawet gdy historia, z której wynika, już zniknie. Wypłata resetuje
zegar, z wyjątkiem dostawców, którzy liczą tylko zarabianie. Salad jest jednym z nich:
wypłata, która zostawia saldo, nie resetuje jego 12 miesięcy.

Dostawca rzadko podaje, o której godzinie i w jakiej strefie czasowej kończy się data. Dlatego
termin stałej daty przypada dzień przed nią, a ostrzeżenia liczą do tego dnia. W samym
dniu tej daty przypomnienie mówi, że to ostatni dzień i okno może być
już zamknięte. Znika dzień później, ponieważ pieniądze już przepadły.
Zaległy zegar zostaje i mówi, że dostawca mógł już spisać te
pieniądze na straty. Zostaje, dopóki nie oznaczysz go jako zrobiony lub go nie wyciszysz, albo dopóki wypłata
go nie zresetuje.

## Co możesz zrobić z przypomnieniem { #what-you-can-do-with-a-reminder }

Właściciele i edytorzy widzą przyciski. Przeglądający widzą tylko przypomnienia. Tylko właściciele
mogą działać na przypomnieniu o danych logowania.

- **Done** (Zrobione) albo, przy wypłacie, **Requested** (Zlecone) ukrywa to przypomnienie. Miesięczne
  okno wraca w następnym miesiącu. Wypłata wraca raz po 14 dniach, jeśli
  saldo nadal tam jest, i pyta, czy wypłata dotarła. To mieści się
  w 60-dniowym oknie na reklamację, które daje większość dostawców.
- **Snooze** (Odłóż) ukrywa je na dzień lub tydzień i wstrzymuje jego pushe. Odłożenie nigdy
  nie trwa dłużej niż do ostatniego ostrzeżenia przed terminem.
- **Mute** (Wycisz), a potem **This reminder** (To przypomnienie), wycisza jedno przypomnienie. **Mute** (Wycisz),
  a potem **All** (Wszystkie) i nazwa usługi, wycisza wszystkie przypomnienia tej usługi. Przykład:
  Honeygain w trybie JumpTask, gdzie stałe saldo jest normalne. Wyciszone
  przypomnienia są wymienione na dole panelu oraz w **Settings** (Ustawienia) >
  **Notifications** (Powiadomienia), każde z przyciskiem **Unmute** (Wyłącz wyciszenie).

Na komputerze wszystkie akcje są w jednej linii pod przypomnieniem. Na telefonie
**Snooze** (Odłóż) i **Mute** (Wycisz) przenoszą się do **More** (Więcej). Pod przypomnieniem link podaje
zasadę dostawcy i jego stronę, na przykład „Claim rules on
help.mystnodes.com, checked 24 Nov 2026” (Zasady odbioru na help.mystnodes.com, sprawdzone 24 listopada 2026). Otwiera on własną stronę dostawcy
z tą zasadą, a data mówi, kiedy ostatnio ją sprawdziliśmy.

Te wybory są wspólne dla całego gospodarstwa domowego. Gdy jedna osoba oznaczy przypomnienie jako zrobione,
jest ono zrobione dla wszystkich. Każdy wybór jest zapisywany w dzienniku audytu z imieniem
osoby, która go dokonała.

## Pushe { #pushes }

Przypomnienia trafiają do kanałów ustawionych dla alertów: ntfy, webhooka lub Telegrama
([konfiguracja](configuration.md)). Gdy żaden kanał nie jest ustawiony, panel jest jedynym
miejscem, w którym się pojawiają.

- Jeden push na ostrzeżenie i jeden w dniu terminu. Na przykład Grass wysyła pushe 60,
  30, 7 i 1 dzień przed 21 stycznia 2027, swoim ostatnim bezpiecznym dniem, potem 21 stycznia, a potem
  22 stycznia, w samym dniu tej daty, żeby powiedzieć, że odbiór może być już zamknięty.
  Przypomnienie zobaczone pierwszy raz 5 dni przed dniem terminu wysyła jeden push, gdy zostało 5 dni.
- Pushe czekają na koniec godzin ciszy, które trwają od 21:00 do 09:00, chyba że
  zmienisz je w **Settings** (Ustawienia) > **Notifications** (Powiadomienia)
  ([co robi każda opcja](configuration.md#notifications)). CashPilotClub używa strefy czasowej
  pierwszego właściciela z **Settings** (Ustawienia), potem `TZ` kontenera, potem UTC.
  Podczas pierwszego sprawdzenia po zakończeniu godzin ciszy CashPilotClub wysyła aktualne ostrzeżenie, jeśli przypomnienie jest nadal aktywne. Jeśli godziny ciszy kończą się po upływie terminu o ustalonej dacie, CashPilotClub usuwa przypomnienie bez wysłania oczekującego powiadomienia push.
- Gdy naraz należy się więcej niż 3 pushe, dostajesz zamiast nich jedno podsumowanie. Dzieje się
  tak w dniu aktualizacji, gdy wszystkie salda powyżej minimum pojawiają się
  jednocześnie.
- Push zawiera usługę, co zrobić, co możesz stracić, datę i
  link dostawcy. Nigdy nie zawiera salda, adresu, identyfikatora urządzenia ani
  nazwy workera. Tematy ntfy mogą być publiczne.
- Treść webhooka zawiera `kind: "obligation"`, więc Home Assistant i podobne
  narzędzia mogą ją odpowiednio kierować. Roczne przypomnienie o eksporcie dochodów zawiera
  `kind: "reminder"`.

## Dla współtwórców katalogu { #for-catalog-contributors }

Zasady żyją w pliku YAML każdej usługi, pod `obligations:`.
`services/_schema.yml` dokumentuje pola. Dodawaj zasadę tylko wtedy, gdy
własne warunki lub dokumentacja dostawcy ją podają i gdy CashPilotClub widzi sygnał, od którego
zależy. Link zasady musi być we własnej domenie usługi, ponieważ fałszywe
strony do odbierania środków istnieją właśnie dla tych usług. CI kończy się błędem przy nieprawidłowej zasadzie
oraz przy zasadzie z datą, która minęła ponad 30 dni temu.
