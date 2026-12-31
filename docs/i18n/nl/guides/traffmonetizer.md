---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **Categorie:** Bandbreedte delen | **Status:** Actief
>
> **Website:** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

## Beschrijving { #description }

Met Traffmonetizer verdien je geld met je internetverkeer door bandbreedte te delen met geverifieerde bedrijven. Zijn [voorwaarden](https://traffmonetizer.io/terms-of-service) staan alleen een residentieel IP-adres toe en verbieden servers, VPN's en proxy's, dus hoort hij niet op een VPS thuis. De authenticatie verloopt via een eenvoudig token dat als opdrachtregelargument wordt meegegeven. ARM-architecturen voor Raspberry Pi en vergelijkbare apparaten worden ondersteund.

## Geschatte inkomsten { #earning-estimates }

| Kenmerk | Waarde |
|--------|-------|
| Minimale uitbetaling | $10 |
| Uitbetalingsfrequentie | Op aanvraag |
| Uitbetalingsmethoden | Crypto, bank |

> Locaties in de VS en de EU leveren meer op. Elke thuisaansluiting waarop je hem draait, voegt zijn eigen residentiële IP-adres toe. De voorwaarden verbieden VPN's en proxy's, dus een proxy is geen manier om IP-adressen toe te voegen.

> **Eén openbaar IP-adres betekent gedeeld verkeer.** Wanneer meerdere apparaten hetzelfde residentiële IP-adres gebruiken, verdeelt Traffmonetizer het verkeer over die apparaten. Extra apparaten op die aansluiting verhogen de totale inkomsten niet.

## Uitbetalen { #cashing-out }

Minimaal $10. PayPal wordt niet langer aangeboden. Sla eerst één uitbetalingsmethode op in je profiel: USDT op Solana of TON (laagste kosten), Arbitrum (lage kosten) of Tron TRC20 (hoge netwerkkosten), of een bankoverschrijving vanaf $1.000. Het eerste adres dat je opslaat, gaat meteen gelden; voor later wijzigen is een bevestiging per e-mail nodig. Het dashboard kan vóór de eerste opname om een messengercontact (WhatsApp, Telegram of Skype) vragen. Een aanvraag keert hele dollars uit en de centen blijven op je saldo staan.

## Domeinverhuizing (november 2026) { #domain-move-to-traffmonetizerio-november-2026 }

Op 2 november 2026 werkte de DNS van het oude domein niet meer: de registrar had het domein on hold gezet. Traffmonetizer verhuisde de website, het dashboard en de API naar een nieuw domein, kondigde dat op 3 november per e-mail aan en publiceerde diezelfde dag een nieuwe `traffmonetizer/cli_v2`-image. Containers met de oudere image blijven `Status: [any ip] - disconnected` loggen en verdienen niets.

Draaide je Traffmonetizer al vóór de verhuizing:

1. **Verwijder de container van VPS'en en servers.** Draai Traffmonetizer niet op een VPS of server. Draait hij daar al, verwijder de container dan in CashPilotClub.
2. **Rol alleen opnieuw uit op workers met een residentiële verbinding.** Open op elke worker met een residentieel IP-adres de Traffmonetizer-rij in CashPilotClub en rol opnieuw uit zonder iets te wijzigen. Bij het uitrollen wordt de nieuwe image opgehaald en blijven je token en apparaatnaam behouden. `docker logs cashpilot-traffmonetizer` moet daarna `connected` tonen. Je huidige token blijft voor de container werken.
3. **Vervang het token van de collector voor inkomsten als dat wordt geweigerd.** Het token dat we van het oude dashboard hadden gekopieerd, kreeg `401 Unauthorized` van de nieuwe API, en een nieuw token van het nieuwe dashboard werkte meteen. Als CashPilotClub meldt dat je Traffmonetizer-token is geweigerd, log dan in op je Traffmonetizer-dashboard, kopieer `authToken` zoals in stap 2 van de installatie en plak het onder **Settings → Earnings collection** (Instellingen → Inkomsten verzamelen).

Het account, het saldo en de apparaten zijn ongewijzigd meeverhuisd. Doorverwijzingslinks op het oude domein werken niet meer. Deel je je eigen Traffmonetizer-doorverwijzingslink, houd dan je deel `?aff=<your code>` en verander alleen het domein in het huidige, hetzelfde domein als in de aanmeldlink hieronder.

## Vereisten { #requirements }

| Vereiste | Waarde |
|-------------|-------|
| Residentieel IP-adres | Ja (de voorwaarden verbieden servers, VPN's en proxy's) |
| Apparaten per IP-adres | Onbeperkt |
| Minimale bandbreedte | Geen |
| GPU vereist | Nee |
| Minimale opslag | Geen |
| Ondersteunde platforms | Docker, Windows, Macos, Android |

## Installatie-instructies { #setup-instructions }

### 1. Maak een account { #1-create-an-account }

Meld je aan bij [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

### 2. Haal je inloggegevens op { #2-get-your-credentials }

Log in op je Traffmonetizer-dashboard, druk op F12, open **Application → Local Storage → het item van het Traffmonetizer-dashboard** en kopieer de waarde van `authToken`. De collector voor inkomsten van CashPilotClub gebruikt hetzelfde token, onder **Settings → Earnings collection** (Instellingen → Inkomsten verzamelen).

### 3. Rol uit met CashPilotClub { #3-deploy-with-cashpilotclub }

Kies een worker met een residentieel IP-adres. Open in de web-UI van CashPilotClub **Catalog** (Catalogus) en klik op **Add** (Toevoegen) in de **Traffmonetizer**-rij, of klik op **+ Add service** (+ Dienst toevoegen) in de bovenbalk en kies hem daar. Plak je token en klik daarna op **Deploy Traffmonetizer** (Traffmonetizer uitrollen).

## Docker-configuratie { #docker-configuration }

- **Image:** `traffmonetizer/cli_v2`
- **Platforms:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub labelt elke tag van deze image als `linux/amd64`, ook de echte ARM-builds, dus Docker kan ze niet zelf kiezen. CashPilotClub rolt `arm64v8` uit op een 64-bit ARM-worker en `arm32v7` op een 32-bit-worker, op basis van de architectuur die de worker meldt. Gebruik bij een handmatige installatie op een Raspberry Pi expliciet de tag `arm64v8` (of `arm32v7`).

### Omgevingsvariabelen { #environment-variables }

| Variabele | Label | Vereist | Geheim | Beschrijving |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Ja | Ja | De waarde van `authToken` in de Local Storage van je browser op het huidige dashboard |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | Nee | Nee | Naam die in het dashboard wordt getoond voor apparaatbeheer (standaard: `cashpilot-{hostname}`) |
| `HOME` | Data folder | Nee | Nee | Waar de agent zijn apparaat-ID bewaart, in het datavolume. Laat dit zoals het is (standaard: `/var/lib/tm`) |

### Apparaat-ID { #device-id }

De agent bewaart zijn apparaat-ID in `$HOME/.config/traffmonetizer/cli_device_ids.json`. CashPilotClub stelt `HOME=/var/lib/tm` in en koppelt daar het volume `traffmonetizer-data`, zoals Traffmonetizers eigen [Docker Hub-pagina](https://hub.docker.com/r/traffmonetizer/cli_v2) dat doet, zodat het apparaat zijn ID behoudt bij image-updates en opnieuw uitrollen. Elke extra kopie op een worker krijgt een eigen volume (`traffmonetizer-data-2`, `-3`, ...) en een eigen apparaat-ID. Verwijder je een kopie, dan verdwijnt ook haar volume.

Kopieën die zijn uitgerold voordat het volume bestond, bewaarden de ID in de container zelf, dus elke update registreerde een nieuw apparaat. De eerste nieuwe uitrol na de upgrade maakt de volumes aan, en elke kopie registreert zich één keer als nieuw apparaat. Daarna behoudt ze haar ID. Verwijder de oude offline apparaten in het Traffmonetizer-dashboard als je een opgeruimde lijst wilt.
