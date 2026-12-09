---
source_hash: b7929b6eae57
---
# URnetwork { #urnetwork }

> **Categorie:** Bandbreedte delen | **Status:** Actief
>
> **Website:** [ur.io](https://ur.io/c?bonus=1Q3G19)
>
> <small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

## Beschrijving { #description }

URnetwork is een gedecentraliseerd netwerk voor VPN en bandbreedte delen. Je verdient door als aanbieder in de community bandbreedte te leveren. De providercontainer authenticeert zich met het e-mailadres en wachtwoord van je account (het subcommando `auth-provide` van het programma), slaat de sessie-JWT op in het volume `urnetwork-data` en begint met leveren, zonder dat je handmatig een token hoeft op te halen.

## Geschatte inkomsten { #earning-estimates }

| Kenmerk | Waarde |
|--------|-------|
| Maandelijks bereik | $0 - $5 (schatting) |
| Per | apparaat |
| Minimale uitbetaling | Niet vermeld |
| Uitbetalingsfrequentie | Per epoch (wekelijks), te claimen |
| Uitbetalingsmethoden | Crypto (SN25α op Bittensor) |

> Werkt op zowel VPS'en als residentiële aansluitingen. Sinds 6 oktober 2026 wordt per wekelijkse epoch uitbetaald in SN25α (Bittensor-subnet 25). Ondersteunt proxy-modus voor opstellingen met meerdere IP-adressen.

## Vereisten { #requirements }

| Vereiste | Waarde |
|-------------|-------|
| Residentieel IP-adres | Nee |
| Minimale bandbreedte | Geen |
| GPU vereist | Nee |
| Minimale opslag | Geen |
| Ondersteunde platforms | Docker, Windows, Macos, Linux |

## Installatie-instructies { #setup-instructions }

### 1. Maak een account { #1-create-an-account }

Meld je aan bij [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

### 2. Haal je inloggegevens op { #2-get-your-credentials }

De provider logt in met je gewone URnetwork-account: het e-mailadres en wachtwoord die je op [ur.io](https://ur.io) gebruikt. Nog geen account? Meld je aan via [ur.io](https://ur.io/c?bonus=1Q3G19). Heb je het account met Google- of Apple-aanmelding gemaakt, stel er dan eerst een wachtwoord op in: de headless provider heeft geen browser om een SSO-stroom in uit te voeren.

### 3. Rol uit met CashPilotClub { #3-deploy-with-cashpilot }

Open in de web-UI van CashPilotClub **Catalog** (Catalogus) en klik op **Add** (Toevoegen) in de **URnetwork**-rij, of klik op **+ Add service** (+ Dienst toevoegen) in de bovenbalk en kies hem daar. Vul je e-mailadres en wachtwoord in en klik op **Deploy URnetwork** (URnetwork uitrollen). De provider authenticeert bij de eerste start (`Jwt written to /root/.urnetwork/jwt` in zijn logboek), bewaart de sessie in het volume `urnetwork-data` en begint met leveren.

### 4. Word uitbetaald { #4-get-paid }

URnetwork betaalt providers in SN25α, de token van Bittensor-subnet 25. Settlement v2-tegoeden worden opgebouwd en verlopen niet.

1. Log in op [ur.io/app/account/earnings](https://ur.io/app/account/earnings). Het portaal pay.ur.io is voor abonnementen, niet voor uitbetalingen.
2. Koppel je Bittensor-coldkey en geef toestemming voor uitbetalingen.
3. Wacht op een automatische uitbetaling of gebruik **Claim now** (Nu claimen) wanneer de pagina aangeeft dat je daarvoor in aanmerking komt. URnetwork betaalt de netwerkkosten voor beide opties.

Wil je rechtstreeks claimen, gebruik dan een EVM-gassleutel met TAO erop. SN25α gaat naar je coldkey. [URnetwork-settlement-API](https://ur.io/docs/api/other)

> **Heb je URnetwork al eerder uitgerold en nooit iets verdiend?** Releases van CashPilotClub van vóór deze oplossing vroegen om een variabele `UR_AUTH_TOKEN` die het providerprogramma nooit heeft gelezen, waardoor de container gewoon zonder authenticatie draaide (issue #344). Werk CashPilotClub bij en rol URnetwork daarna opnieuw uit vanuit de catalogus met je e-mailadres en wachtwoord.

## Docker-configuratie { #docker-configuration }

- **Image:** `bringyour/community-provider:g4-latest` (het releasekanaal dat de [documentatie voor providers](https://docs.ur.io/provider) als het stabielst aanmerkt)
- **Platforms:** linux/amd64, linux/arm64

### Omgevingsvariabelen { #environment-variables }

| Variabele | Label | Vereist | Geheim | Beschrijving |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Ja | Nee | Het e-mailadres van je URnetwork-account (aanmelding bij ur.io) |
| `UR_PASSWORD` | Password | Ja | Ja | Het wachtwoord van je URnetwork-account (zonder spaties); gebruikt door `auth-provide`, de sessie blijft in het volume bewaard |
