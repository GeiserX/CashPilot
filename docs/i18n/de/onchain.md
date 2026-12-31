---
source_hash: 4eb0eb15c543
---
# On-Chain-Guthaben von Auszahlungsadressen { #on-chain-payout-balances }

Öffne **Payouts** (Auszahlungen), um das Guthaben einer öffentlichen Auszahlungsadresse zu sehen. Bitcoin verwendet
[mempool.space](https://mempool.space/docs/api/rest) und Kaspa verwendet
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon und Solana verwenden
öffentliche RPC-Nodes. CashPilotClub kann diese Adressen ohne Schlüssel lesen.

| Was du siehst | Was es bedeutet |
|---|---|
| Ein Betrag | Der Explorer hat ein Guthaben gemeldet. Ein gemeldetes Null erscheint als Null. Fahre mit der Maus über den Betrag, um die Quelle zu sehen. |
| Pending (Ausstehend) | Bei Bitcoin sieht der Explorer eine unbestätigte Änderung. Ein Plus bedeutet eingehende Mittel. Ein Minus bedeutet, dass Mittel ausgegeben werden. Der bestätigte Betrag wird separat angezeigt. |
| Could not check (Prüfung nicht möglich) | Der Explorer hat nicht geantwortet oder Daten geschickt, die CashPilotClub nicht lesen konnte. |
| Address not valid (Adresse ungültig) | Die Adresse hat eine Formatprüfung nicht bestanden. CashPilotClub hat die Anfrage übersprungen. |
| Private chain (Private Chain) | Um ein Monero-Guthaben zu lesen, braucht es deinen privaten View-Key. Prüfe das Guthaben in deiner Wallet. CashPilotClub fragt dich nie nach diesem Schlüssel. |
| Ein Strich | Für diese Zeile gibt es keine Adresse oder kein Lesemodul, oder die Abfrage ist aus. Hat eine Einstellung die Abfrage ausgeschaltet, fahre mit der Maus über den Strich, um zu sehen, welche. |

Der öffentliche Endpunkt von Kaspa meldet ein einziges Guthaben. Einen separaten ausstehenden
Betrag liefert er nicht.

Die On-Chain-Spalte zeigt das Guthaben der Adresse genau jetzt. Es kann
Überweisungen aus anderen Quellen enthalten. Das unbezahlte Guthaben des Pools zeigt, was der Pool
noch für dich hält. Eine OCEAN-Auszahlung über Lightning erscheint nicht im
On-Chain-Guthaben. Das Guthaben kann dir auch nicht sagen, welche Überweisungen von
deinem Pool kamen.

## Was an der Adresse eingegangen ist { #what-arrived-at-the-address }

Unter dem Guthaben zeigt jede Zeile außerdem, ob jemals etwas an der
Adresse eingegangen ist. Ein niedriges Guthaben beweist nichts: Genau so sieht es aus, wenn du dein Geld weiterbewegst.
Deshalb liest CashPilotClub stattdessen die eingehenden Überweisungen. Das beschreibt die Adresse.
Nur in einem Fall geht die Seite weiter und sagt, dass eine Auszahlung überfällig scheint (siehe
unten).

| Was du siehst | Was es bedeutet |
|---|---|
| Transfers have arrived (Überweisungen eingegangen) | Mindestens eine Überweisung mit Wert hat die Adresse erreicht. Das zeigt nicht, wer sie geschickt hat oder was sie wert ist. |
| Nothing received yet (Noch nichts empfangen) | Der Explorer hat die gesamte Historie der Adresse aufgelistet, und es ist nie etwas eingegangen. Das ist normal, bevor ein Dienst deine Mindestauszahlung erreicht, oder bei einem Dienst, der nur auf deine Anforderung hin auszahlt. |
| Receipts not checked (Eingänge nicht geprüft) | Der Explorer ist fehlgeschlagen, die Historie ist länger als eine Seite, eine Zahlung ist noch unbestätigt, oder kein Explorer kann für diese Chain antworten. Fahre mit der Maus darüber, um den Grund zu sehen. |

Bitcoin antwortet ohne Schlüssel. Ethereum und Polygon brauchen deinen eigenen
[Etherscan-API-Schlüssel](https://etherscan.io/apis) in `CASHPILOT_ETHERSCAN_API_KEY`,
weil öffentliche RPC-Nodes keine Überweisungen auflisten können. CashPilotClub liefert keinen gemeinsamen Schlüssel mit.
Etherscan sieht dann, welche Adressen du prüfst, verknüpft mit deinem Konto.

Auf Ethereum und Polygon liest CashPilotClub jede Liste, die Etherscan für die
Adresse führt: Token-Überweisungen (ERC-20, ERC-721 und ERC-1155), normale und interne
Transaktionen, Block-Belohnungen und, auf Ethereum, Uncle-Belohnungen und Validator-Abhebungen.
Eine Überweisung von der Adresse an sich selbst zählt nicht. Eine Gutschrift
listet kein Explorer: Ein Token-Contract kann einer Adresse Tokens geben, während der
Contract erstellt wird, ohne Überweisungsdatensatz. Kein Dienst zahlt auf diese Weise.

Kaspa zeigt nur "Transfers have arrived", wenn die Adresse ein Guthaben hält:
Seinem öffentlichen Explorer kann man nicht zutrauen, die vollständige Historie einer Adresse aufzulisten.
Solana bleibt ungeprüft: Eine Token-Auszahlung landet in einem separaten Token-Konto, das
die eigene Historie der Adresse nicht auflistet.

Ein leeres `CASHPILOT_ONCHAIN_URL_<CHAIN>` schaltet auch diese Prüfung für diese Chain
aus.

### Wenn eine Auszahlung überfällig scheint { #when-a-payout-looks-overdue }

Eine Zeile kann auch **payout looks overdue** (Auszahlung scheint überfällig) anzeigen. CashPilotClub zeigt das nur, wenn alle
vier dieser Bedingungen zutreffen:

- Der Dienst zahlt von selbst aus, sobald dein Guthaben ein Minimum überschreitet, und du kannst
  dieses Minimum nicht ändern. Derzeit ist nur OCEAN ein solcher Dienst. Ein Pool, bei dem du
  deine eigene Schwelle wählst, zeigt diese Warnung nie: Sein Guthaben kann über dem
  Minimum des Katalogs bleiben, während nichts fällig ist.
- An der Auszahlungsadresse ist nie etwas eingegangen, und der Explorer hat ihre
  gesamte Historie aufgelistet.
- Die zählenden Messungen umspannen mindestens 7 Kalendertage (UTC), gerechnet vom
  Datum der ersten Messung bis zum Datum der neuesten Messung. Das niedrigste Guthaben,
  das CashPilotClub an jedem Tag gelesen hat, lag über diesem Minimum. Dafür braucht es mindestens
  8 tägliche Messungen in Folge. Ein Tag genau auf dem Minimum zählt
  nicht. Die neueste Messung muss von heute oder gestern sein.
- Das Guthaben ist in diesen Tagen gewachsen. Ein Guthaben, das nur gleich bleibt,
  zeigt keine neuen Einnahmen, daher kann CashPilotClub nicht erkennen, ob eine Auszahlung fällig ist.

CashPilotClub zählt von der neuesten Messung rückwärts. Ein Tag ohne Messung, eine Messung
für eine andere Adresse, eine Messung in einer anderen Währung oder ein Rückgang des Guthabens
beendet die Zählung, und nichts vor diesem Punkt spielt eine Rolle. Das Guthaben wächst nur,
bis Geld abfließt, daher beginnt die Woche nach einem Rückgang von vorn. Nur die eigenen Messungen dieses Servers zählen:
Von Workern importierte Guthaben nicht. Messungen aus der Zeit, bevor CashPilotClub die Adresse
und das niedrigste Guthaben des Tages erfasst hat, zählen ebenfalls nicht, daher kann die Warnung
erst nach einer Woche neuer Messungen erscheinen. Dasselbe gilt, nachdem du eine
ältere Version von CashPilotClub auf denselben Daten ausgeführt und dann wieder aktualisiert hast: Die ältere Version
behält diese Aufzeichnungen nicht, daher vergisst CashPilotClub sie und beginnt die Woche von vorn.

Kurz bevor CashPilotClub die Warnung anzeigt, fragt es den Explorer erneut und umgeht dabei
seinen Cache. Eine Auszahlung, die vor wenigen Minuten eingegangen ist, entfernt die Warnung sofort,
und die Zeile zeigt diese neuere Antwort. Trifft eine neue Messung ein, während der Explorer
antwortet, nimmt CashPilotClub die Warnung bis zur nächsten Prüfung zurück. Kann die Seite
die Eingänge nicht aktualisieren, nimmt sie jede Warnung herunter, bis eine Prüfung gelingt.

Die Warnung gilt nicht, wenn du eine individuelle Auszahlungsvereinbarung mit dem
Dienst hast oder wenn er dich über Lightning auszahlt: Der Explorer sieht beides nicht. Andernfalls
bedeutet sie, dass eine Auszahlung fällig scheint und nicht eingegangen ist. Prüfe das Dashboard des Dienstes.

## Wähle, wohin die Abfrage geht { #choose-where-the-lookup-goes }

Jede Abfrage teilt deine öffentliche Auszahlungsadresse und die IP des UI-Servers mit dem
Explorer. Der Explorer kann Adressen verknüpfen, die du von derselben IP aus prüfst.

Setze die Basis-URL in der Umgebung des UI-Containers, wenn du einen eigenen Node betreibst.
Lass die Variable ungesetzt, um den Standard zu verwenden. Setze sie auf einen leeren Wert, um
die Abfrage für diese Chain auszuschalten.

Ein Compose-Override für den UI-Dienst könnte zum Beispiel Folgendes enthalten:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Verwende die Basis-URL der Esplora- oder Kaspa-API, wenn du Bitcoin oder Kaspa konfigurierst.
Der Bitcoin-Endpunkt liefert außerdem die Netzwerk-Difficulty und die Block-Belohnungen für die
[erwarteten Einnahmen](fleet.md#running-costs) eines Bitcoin-Pools. Diese Abfrage braucht ein
mempool-Backend (seine `/v1/mining`-API); ein einfacher Esplora-Server beantwortet nur die
Guthabenabfrage, und die Zeile des Pools zeigt dann keinen erwarteten Betrag.
Für Ethereum, Polygon und Solana setzt du die entsprechenden Variablen
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` oder
`CASHPILOT_ONCHAIN_URL_SOLANA` auf die RPC-URL eines Nodes. Verwende eine HTTP- oder HTTPS-URL
ohne Zugangsdaten, Query-String oder Fragment. Übernimm die Änderung, indem du
den UI-Container mit der neuen Umgebung neu erstellst.
