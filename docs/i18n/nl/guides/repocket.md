---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Categorie:** Bandbreedte delen | **Status:** Actief
>
> **Website:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

## Beschrijving { #description }

Met Repocket verdien je passief inkomen door je ongebruikte internetbandbreedte te delen. Residentiële IP-adressen leveren het meest op; IP-adressen van VPS'en en datacenters worden tegen lagere tarieven geaccepteerd. De Docker-container authenticeert met het e-mailadres van je account en een API-sleutel uit het Repocket-dashboard (niet met je wachtwoord).

## Geschatte inkomsten { #earning-estimates }

| Kenmerk | Waarde |
|--------|-------|
| Maandelijks bereik | $0 - $4 (schatting) |
| Per | apparaat |
| Minimale uitbetaling | $4 ($2 na de eerste uitbetaling) |
| Uitbetalingsfrequentie | Op aanvraag |
| Uitbetalingsmethoden | Cadeaukaart (Tremendous), crypto (USDT op Polygon) |

> Residentiële IP-adressen leveren meer op. IP-adressen van VPS'en en datacenters worden geaccepteerd, maar tegen lagere tarieven.

## Uitbetalen { #cashing-out }

Repocket stelt het minimum per account in: $4 voor de eerste uitbetaling en $2 erna in oktober 2026, ver onder de $20 die het vroeger adverteerde. Methoden: Tremendous (naar je e-mailadres) of USDT op Polygon. Elke aanvraag bevestig je binnen 2 uur via een link die je per e-mail ontvangt en er kan maar één aanvraag tegelijk in behandeling zijn. In oktober 2026 weigerde Repocket een Tremendous-aanvraag met "Please, message support", terwijl USDT op Polygon wel doorging.

## Vereisten { #requirements }

| Vereiste | Waarde |
|-------------|-------|
| Residentieel IP-adres | Ja |
| Apparaten per account | Repocket kan limieten opleggen. Zijn voorwaarden noemen geen vaste bovengrens. |
| Minimale bandbreedte | Geen |
| GPU vereist | Nee |
| Minimale opslag | Geen |
| Ondersteunde platforms | Docker, Windows, Macos, Linux, Android |

## Installatie-instructies { #setup-instructions }

### 1. Maak een account { #1-create-an-account }

Meld je aan bij [Repocket](https://link.repocket.com/b1zM).

<small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

### 2. Haal je API-sleutel op { #2-get-your-api-key }

Log in en open [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet) (Bandbreedte delen). Kopieer de **API key** (API-sleutel) die onder **Use this API key with Docker** (Gebruik deze API-sleutel met Docker) staat. De Docker-container gebruikt deze API-sleutel en niet je accountwachtwoord om te authenticeren.

### 3. Rol uit met CashPilotClub { #3-deploy-with-cashpilot }

Open in de web-UI van CashPilotClub **Catalog** (Catalogus) en klik op **Add** (Toevoegen) in de **Repocket**-rij, of klik op **+ Add service** (+ Dienst toevoegen) in de bovenbalk en kies hem daar. Vul het e-mailadres van je account en de API-sleutel in en klik daarna op **Deploy Repocket** (Repocket uitrollen). De sleutel is een UUID versie 4: acht hexadecimale tekens, daarna drie groepen van vier en daarna twaalf, gescheiden door koppeltekens. CashPilotClub weigert alles anders voordat het contact opneemt met de worker, zodat een per ongeluk geplakt wachtwoord nooit de container bereikt. De collector voor inkomsten onder **Settings → Earnings collection** (Instellingen → Inkomsten verzamelen) is een afzonderlijke aanmelding met het e-mailadres en wachtwoord van je account; die configureert de container niet.

### Een container herstellen die steeds opnieuw start { #recover-a-container-that-keeps-restarting }

Een Repocket-container die met een wachtwoord of een andere onjuiste waarde in `RP_API_KEY` is gestart, logt een 403-fout `Access denined.` (die typefout is van Repocket), stopt en wordt door Docker opnieuw gestart. De CashPilotClub-image wijzigen of de container herstarten verandert zijn omgeving niet, dus de enige uitweg is een nieuwe container:

1. Open Repocket op het dashboard en klik op **Remove** (Verwijderen). Er gaat niets verloren: Repocket bewaart je saldo en apparaten aan zijn kant.
2. Rol Repocket opnieuw uit en vul de API-sleutel in van de [Bandwidth sharing-pagina](https://app.repocket.com/dashboard/share-internet). CashPilotClub wijst de oude opgeslagen waarde nu af, dus opnieuw uitrollen kan die niet terugbrengen.
3. Controleer na een minuut de logboeken en het aantal herstarts van de container om te bevestigen dat hij verbinding maakt.

## Docker-configuratie { #docker-configuration }

- **Image:** `repocket/repocket`
- **Platforms:** linux/amd64, linux/arm64

### Omgevingsvariabelen { #environment-variables }

| Variabele | Label | Vereist | Geheim | Beschrijving |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Ja | Nee | Het e-mailadres van je Repocket-account |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | Ja | Ja | Je Repocket-API-sleutel van de Bandwidth sharing-pagina van het dashboard (niet je accountwachtwoord) |
