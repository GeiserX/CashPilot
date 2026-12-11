---
source_hash: 4eb0eb15c543
---
# On-chain saldi van uitbetalingen { #on-chain-payout-balances }

Open **Payouts** (Uitbetalingen) om het saldo op een openbaar uitbetalingsadres te zien. Bitcoin gebruikt
[mempool.space](https://mempool.space/docs/api/rest) en Kaspa gebruikt
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon en Solana gebruiken
openbare RPC-nodes. CashPilotClub kan deze adressen zonder sleutel lezen.

| Wat je ziet | Wat het betekent |
|---|---|
| Een bedrag | De explorer meldde een saldo. Een gemeld nul verschijnt als nul. Beweeg de muis over het bedrag om de bron te zien. |
| **Pending** (In behandeling) | Op Bitcoin ziet de explorer een onbevestigde wijziging. Een plus betekent dat er geld binnenkomt. Een min betekent dat er geld wordt uitgegeven. Het bevestigde bedrag staat er apart bij. |
| **Could not check** (Kon niet controleren) | De explorer antwoordde niet of stuurde gegevens die CashPilotClub niet kon lezen. |
| **Address not valid** (Adres niet geldig) | Het adres slaagde niet voor een formaatcontrole. CashPilotClub sloeg het verzoek over. |
| **Private chain** (Privéchain) | Om een Monero-saldo te lezen is je privé-view key nodig. Controleer het saldo in je wallet. CashPilotClub vraagt je nooit om deze sleutel. |
| Een streepje | Er is geen adres of lezer voor deze rij, of het opzoeken staat uit. Als een instelling het opzoeken uitzet, beweeg dan de muis over het streepje om te zien welke. |

Het openbare endpoint van Kaspa meldt één saldo. Het geeft geen apart bedrag
dat nog in behandeling is.

De on-chain kolom toont het saldo op het adres op dit moment. Daar kunnen
overboekingen uit andere bronnen in zitten. Het onbetaalde saldo van de pool toont wat de pool
nog voor je vasthoudt. Een OCEAN-uitbetaling via Lightning verschijnt niet in het
on-chain saldo. Het saldo kan je ook niet vertellen welke overboekingen van
je pool kwamen.

## Wat er op het adres is binnengekomen { #what-arrived-at-the-address }

Onder het saldo staat bij elke rij ook of er ooit iets op het adres is
binnengekomen. Een laag saldo bewijst niets: zo ziet het eruit als je je geld verplaatst.
Daarom leest CashPilotClub in plaats daarvan de inkomende overboekingen. Dit beschrijft het adres.
Alleen in één geval gaat de pagina verder en zegt ze dat een uitbetaling achterstallig lijkt (zie
hieronder).

| Wat je ziet | Wat het betekent |
|---|---|
| **Transfers have arrived** (Overboekingen binnengekomen) | Minstens één overboeking met waarde heeft het adres bereikt. Het toont niet wie die stuurde of wat die waard is. |
| **Nothing received yet** (Nog niets ontvangen) | De explorer gaf de hele geschiedenis van het adres weer en er kwam nooit iets binnen. Dat is normaal voordat een dienst je minimale uitbetaling bereikt, of bij een dienst die alleen uitbetaalt als je erom vraagt. |
| **Receipts not checked** (Ontvangsten niet gecontroleerd) | De explorer faalde, de geschiedenis is langer dan één pagina, een betaling is nog onbevestigd, of geen enkele explorer kan antwoorden voor deze chain. Beweeg de muis erover om te zien waarom. |

Bitcoin antwoordt zonder sleutel. Ethereum en Polygon hebben je eigen
[Etherscan-API-sleutel](https://etherscan.io/apis) nodig in `CASHPILOT_ETHERSCAN_API_KEY`,
omdat openbare RPC-nodes geen overboekingen kunnen opsommen. CashPilotClub levert geen gedeelde sleutel mee.
Etherscan ziet dan welke adressen je controleert, gekoppeld aan je account.

Op Ethereum en Polygon leest CashPilotClub elke lijst die Etherscan voor het
adres bijhoudt: tokenoverboekingen (ERC-20, ERC-721 en ERC-1155), gewone en interne
transacties, blokbeloningen en, op Ethereum, uncle-beloningen en validator-opnames.
Een overboeking van het adres naar zichzelf telt niet. Eén bijschrijving staat in
geen enkele explorer: een tokencontract kan tokens aan een adres geven terwijl het
contract wordt aangemaakt, zonder overboekingsrecord. Geen enkele dienst betaalt op die manier.

Kaspa toont alleen "Transfers have arrived" (Overboekingen binnengekomen), als het adres een saldo heeft:
de openbare explorer ervan is niet betrouwbaar genoeg om de volledige geschiedenis van een adres te geven.
Solana blijft ongecontroleerd: een tokenuitbetaling komt terecht in een apart tokenaccount dat
niet in de eigen geschiedenis van het adres staat.

Een lege `CASHPILOT_ONCHAIN_URL_<CHAIN>` zet deze controle voor die chain
ook uit.

### Wanneer een uitbetaling achterstallig lijkt { #when-a-payout-looks-overdue }

Een rij kan ook **payout looks overdue** (uitbetaling lijkt achterstallig) melden. CashPilotClub toont dit alleen als
aan alle vier deze voorwaarden is voldaan:

- De dienst betaalt vanzelf uit zodra je saldo een minimum overschrijdt, en je kunt dat minimum
  niet wijzigen. Op dit moment is alleen OCEAN zo'n dienst. Een pool waar je je
  eigen drempel kiest, toont deze waarschuwing nooit: het saldo daarvan kan boven het
  minimum van de catalogus blijven terwijl er niets verschuldigd is.
- Er is nooit iets op het uitbetalingsadres binnengekomen, en de explorer gaf de hele
  geschiedenis ervan weer.
- Gedurende minstens 7 kalenderdagen (UTC), tot en met de nieuwste meting, lag het laagste saldo
  dat CashPilotClub elke dag las boven dat minimum. Dat zijn 8 dagelijkse metingen op
  rij: de eerste start de telling. Een dag precies op het minimum telt
  niet mee. De nieuwste meting moet van vandaag of gisteren zijn.
- Het saldo groeide in die dagen. Een saldo dat alleen gelijk blijft, toont
  geen nieuwe inkomsten, dus CashPilotClub kan niet zeggen of een uitbetaling verschuldigd is.

CashPilotClub telt terug vanaf de nieuwste meting. Een dag zonder meting, een meting
voor een ander adres, een meting in een andere valuta of een daling van het saldo
beëindigt de telling, en niets vóór dat punt telt mee. Het saldo groeit alleen
tot er geld vertrekt, dus na een daling begint de week opnieuw. Alleen de eigen metingen van deze server tellen:
saldi die van workers zijn geïmporteerd niet. Metingen van voordat CashPilotClub het adres
en het laagste saldo van de dag vastlegde, tellen ook niet, dus de waarschuwing
kan pas verschijnen na een week nieuwe metingen. Hetzelfde geldt als je een
oudere CashPilotClub op dezelfde gegevens draait en daarna weer upgradet: de oudere versie
bewaart deze records niet, dus CashPilotClub vergeet ze en begint de week opnieuw.

Vlak voordat CashPilotClub de waarschuwing toont, vraagt het de explorer opnieuw en slaat het
zijn cache over. Een uitbetaling die een paar minuten geleden binnenkwam, haalt de waarschuwing meteen weg,
en de rij toont dat nieuwere antwoord. Als er een nieuwe meting binnenkomt terwijl de explorer
antwoordt, laat CashPilotClub de waarschuwing vallen tot de volgende controle. Als de pagina de
ontvangsten niet kan vernieuwen, haalt ze elke waarschuwing weg tot een controle slaagt.

De waarschuwing geldt niet als je een aangepaste uitbetalingsafspraak met de
dienst hebt, of als die je via Lightning uitbetaalt: de explorer ziet geen van beide. Anders
betekent ze dat een uitbetaling verschuldigd lijkt en niet is binnengekomen. Controleer het dashboard van de dienst.

## Kies waar het opzoeken heen gaat { #choose-where-the-lookup-goes }

Elke opzoeking deelt je openbare uitbetalingsadres en het IP-adres van de UI-server met de
explorer. De explorer kan adressen die je vanaf hetzelfde IP-adres controleert aan elkaar koppelen.

Stel de basis-URL in de omgeving van de UI-container in als je je eigen node draait.
Laat de variabele weg om de standaard te gebruiken. Geef hem een lege waarde om
het opzoeken voor die chain uit te zetten.

Een Compose-override voor de UI-dienst kan bijvoorbeeld dit bevatten:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Gebruik de basis-URL van de Esplora- of Kaspa-API wanneer je Bitcoin of Kaspa instelt.
Het Bitcoin-endpoint geeft ook de netwerkmoeilijkheid en de blokbeloningen voor de
[verwachte inkomsten](fleet.md#running-costs) van een Bitcoin-pool. Die lezing heeft een
mempool-backend nodig (de API `/v1/mining`); een gewone Esplora-server beantwoordt alleen het
opzoeken van het saldo, en de rij van de pool toont dan geen verwacht bedrag.
Stel voor Ethereum, Polygon en Solana de bijbehorende variabelen
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` of
`CASHPILOT_ONCHAIN_URL_SOLANA` in op de RPC-URL van een node. Gebruik een HTTP- of HTTPS-URL
zonder inloggegevens, querystring of fragment. Pas de wijziging toe door
de UI-container opnieuw te maken met de nieuwe omgeving.
