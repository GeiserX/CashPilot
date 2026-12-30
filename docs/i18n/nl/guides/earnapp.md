---
source_hash: ea0673c5d2ac
---
# EarnApp { #earnapp }

> **Categorie:** Bandbreedte delen | **Status:** Actief
>
> **Website:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

!!! danger "EarnApp verbiedt de manier waarop CashPilotClub het draait: lees dit eerst"

    Het helpcentrum van EarnApp vermeldt: **"EarnApp installeren op virtuele machines
    (VM's), in Docker-containers of op hostingdiensten is strikt verboden."** Het
    noemt **persoonlijke servers of thuisservers** en **"elk apparaat dat voor zakelijke
    doeleinden of het genereren van inkomsten wordt gebruikt"** als verboden omgevingen,
    en zegt dat de straf is dat je **account zonder voorafgaande kennisgeving wordt
    beëindigd** en dat alle **openstaande betalingen worden geannuleerd**.

    CashPilotClub rolt elke dienst uit als een Docker-container, meestal op een
    thuisserver. **EarnApp via CashPilotClub uitrollen betekent dat je dat risico bewust
    aanvaardt.** Deze handleiding blijft bestaan zodat je een geïnformeerde beslissing
    kunt nemen, niet om het risico achter een aanmeldlink te verbergen.

    EarnApp ondersteunt via zijn eigen installatieprogramma wel gewone desktops, laptops,
    telefoons en Raspberry Pi. Als je ermee wilt verdienen, is dat de weg die je account
    en saldo niet in gevaar brengt, en die installatie kan CashPilotClub niet beheren.

## Beschrijving { #description }

Met EarnApp van Bright Data verkoop je je ongebruikte bandbreedte voor passief inkomen. Bright Data is 's werelds grootste proxynetwerk en maakt gegevensverzameling voor Fortune 500-bedrijven mogelijk.

## Geschatte inkomsten { #earning-estimates }

| Kenmerk | Waarde |
|--------|-------|
| Minimale uitbetaling | $10 |
| Uitbetalingsfrequentie | Op aanvraag (automatisch inwisselen beschikbaar: PayPal minimaal $10, Wise minimaal $10, Amazon minimaal $50) |
| Uitbetalingsmethoden | Paypal, cadeaukaart van Amazon, Wise |

> Sterk afhankelijk van de locatie. IP-adressen in de VS en de EU leveren het meest op. De inkomsten schalen met de verbruikte bandbreedte.

## Uitbetalen { #cashing-out }

Schakel automatisch inwisselen één keer in en EarnApp betaalt vanzelf zodra het saldo het minimum van de methode bereikt: PayPal $10, Wise $10, Amazon $50. PayPal-betalingen komen van Bright Data Ltd. In oktober 2026 was een ontvangen PayPal-betaling ongeveer 2% lager dan het ingewisselde saldo.

## Vereisten { #requirements }

| Vereiste | Waarde |
|-------------|-------|
| Residentieel IP-adres | Ja |
| Apparaten per account | 15 |
| Minimale bandbreedte | Geen |
| GPU vereist | Nee |
| Minimale opslag | Geen |
| Ondersteunde platforms | Docker, Windows, Macos, Linux, Android |

## Installatie-instructies { #setup-instructions }

### 1. Maak een account { #1-create-an-account }

Meld je aan bij [EarnApp](https://earnapp.com/i/TSMD9wSm).

<small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

### 2. Maak een node-UUID { #2-make-a-node-uuid }

Elk apparaat heeft zijn eigen UUID nodig: `sdk-node-` gevolgd door 32 hexadecimale tekens in kleine letters. Maak er een met:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Gebruik op elke machine een nieuwe UUID. Twee containers met dezelfde UUID tellen als één apparaat.

### 3. Rol uit met CashPilotClub { #3-deploy-with-cashpilotclub }

Open in de web-UI van CashPilotClub **Catalog** (Catalogus) en klik op **Add** (Toevoegen) in de **EarnApp**-rij, of klik op **+ Add service** (+ Dienst toevoegen) in de bovenbalk en kies hem daar. Plak de UUID in **Node UUID** (Node-UUID) en klik op **Deploy EarnApp** (EarnApp uitrollen).

### 4. Koppel het apparaat aan je account { #4-link-the-device-to-your-account }

Deze stap is gemakkelijk over te slaan, en dat kost je geld. Een node die nooit wordt gekoppeld,
draait en verwerkt nog steeds verkeer, maar EarnApp schrijft zijn inkomsten toe aan het apparaat,
niet aan jou. Je saldo verandert niet, waardoor het lijkt alsof de node niets verdient.

Na het deployen toont CashPilotClub de apparaatlink in het resultaat van de deployment.
Je vindt hem ook in het logboek van de container (`docker logs cashpilot-earnapp`).
Een kopie achter een proxy heeft een eigen UUID en draait als `cashpilot-earnapp-p<proxy id>`, dus
de link daarvan staat in het logboek van die container (`docker logs cashpilot-earnapp-p<proxy id>`).
Docker bewaart elk logboek vanaf de start van de container, dus de link staat er nog
als het resultaat van de deployment weg is.
Open de link eenmalig voor elk apparaat terwijl je bij EarnApp bent aangemeld. Op de pagina moet
"Device successfully linked" staan.

Open **Passive income** (Passief inkomen) in het EarnApp-dashboard om dit te controleren. Elk apparaat dat
je draait, moet in de lijst staan. Ontbreekt er een, dan is die nog niet gekoppeld. Laat koppelen is geen
probleem: wat hij verdiende terwijl hij niet gekoppeld was, wordt aan je saldo toegevoegd zodra je hem
koppelt. Een van onze eigen nodes draaide 95 dagen zonder koppeling, en door hem te koppelen werden de
inkomsten over die hele periode in één keer toegevoegd.

Koppel opnieuw telkens wanneer je met een nieuwe UUID opnieuw uitrolt. Bij opnieuw uitrollen met dezelfde UUID hoef je niets te doen.

## Docker-configuratie { #docker-configuration }

- **Image:** `drumsergio/cashpilot-earnapp:1.665.73-r3`, de eigen image van CashPilotClub
- **Platforms:** linux/amd64, linux/arm64, linux/arm/v7

De image bevat geen code van Bright Data. Bij de eerste start downloadt hij de gepinde EarnApp-build
van de CDN van Bright Data, controleert hij de sha256 en slaat hij die op in de cache van het volume
`earnapp-data`, dus die CDN moet bij de eerste start bereikbaar zijn. `EARNAPP_UUID` moet bestaan uit
`sdk-node-` gevolgd door 32 hexadecimale tekens in kleine letters, zoals `earnapp showid` dat weergeeft.
Als `earnapp run` stopt, herstart de image het binnen dezelfde container en vermeldt hij dat in het
logboek: de container zelf blijft draaien. EarnApp geeft nooit geheugen terug en zijn geheugengebruik
groeit met het verkeer, dus herstart de image ook `earnapp run` zodra dit driekwart van de geheugenlimiet
van de container gebruikt: 192 MB bij de 256 MB die CashPilotClub instelt. Een apparaat dat is overgezet
van `fazalfarhan01/earnapp:lite` behoudt zijn UUID en volume.

Op de pin geldt één uitzondering: op de CDN van Bright Data blijft alleen de build staan die het installatieprogramma
die dag aanbiedt. Als de gepinde build verdwenen is en het volume geen kopie in de cache heeft, draait de image
in plaats daarvan de build die het installatieprogramma noemt. Die wordt alleen gecontroleerd tegen het eigen
niet-ondertekende `.sha256`-bestand van de CDN, en bij elke start wordt in het logboek vermeld dat dit is gebeurd.
Een kopie van de gepinde build in de cache wordt bij elke start tegen de pin gecontroleerd. Zie het onderdeel Upgrades van
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

Als je een andere image nodig hebt, zet die dan in het vak **Advanced** (Geavanceerd) van het uitrolformulier.
Voor `venatum/earnapp` werkt alleen de tag `lite`: `venatum/earnapp` (`latest`) en `venatum/earnapp:debian`
starten systemd en hebben een geprivilegieerde container nodig, dus weigert CashPilotClub ze, net zoals het
elke image weigert die een init-systeem start.

### Omgevingsvariabelen { #environment-variables }

| Variabele | Label | Vereist | Geheim | Beschrijving |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Ja | Nee | Je EarnApp-node-ID: sdk-node- gevolgd door 32 hexadecimale tekens in kleine letters, zoals 'earnapp showid' die weergeeft |
