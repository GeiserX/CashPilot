---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **Categorie:** Bandbreedte delen | **Status:** Actief
>
> **Website:** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

## Beschrijving { #description }

URnetwork is een gedecentraliseerd netwerk voor VPN en bandbreedte delen. Je verdient door als aanbieder in de community bandbreedte te leveren. De providercontainer authenticeert zich met het e-mailadres en wachtwoord van je account (het subcommando `auth-provide` van het programma), slaat de sessie-JWT op in het volume `urnetwork-data` en begint met leveren, zonder dat je handmatig een token hoeft op te halen.

## Geschatte inkomsten { #earning-estimates }

| Kenmerk | Waarde |
|--------|-------|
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
| Ondersteunde platforms | Docker, Windows, Macos, Linux, Android |

## Installatie-instructies { #setup-instructions }

### 1. Maak een account { #1-create-an-account }

Meld je aan bij [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

### 2. Haal je inloggegevens op { #2-get-your-credentials }

De provider logt in met het e-mailadres en wachtwoord van je URnetwork-account. Nog geen account? Meld je aan via [URnetwork](https://ur.io/c?bonus=1Q3G19). Heb je het account met Google- of Apple-aanmelding gemaakt, stel er dan eerst een wachtwoord op in: de headless provider heeft geen browser om een SSO-stroom in uit te voeren.

### 3. Rol uit met CashPilotClub { #3-deploy-with-cashpilotclub }

Open in de web-UI van CashPilotClub **Catalog** (Catalogus) en klik op **Add** (Toevoegen) in de **URnetwork**-rij, of klik op **+ Add service** (+ Dienst toevoegen) in de bovenbalk en kies hem daar. Vul je e-mailadres en wachtwoord in en klik op **Deploy URnetwork** (URnetwork uitrollen). De provider authenticeert bij de eerste start (`Jwt written to /root/.urnetwork/jwt` in zijn logboek), bewaart de sessie in het volume `urnetwork-data` en begint met leveren.

### 4. Word uitbetaald { #4-get-paid }

URnetwork betaalt providers in SN25α, de token van Bittensor-subnet 25. Settlement v2-tegoeden worden opgebouwd en verlopen niet.

1. Log in op je URnetwork-account en open **Earnings** (Inkomsten). Het abonnementsportaal regelt de betalingen voor abonnementen.
2. Koppel je Bittensor-coldkey en geef toestemming voor uitbetalingen.
3. Wacht op een automatische uitbetaling of gebruik **Claim now** (Nu claimen) wanneer de pagina aangeeft dat je daarvoor in aanmerking komt. URnetwork betaalt de netwerkkosten voor beide opties.

Wil je rechtstreeks claimen, gebruik dan een EVM-gassleutel met TAO erop. SN25α gaat naar je coldkey. [URnetwork-settlement-API](https://ur.io/docs/api/other)

> **Heb je URnetwork al eerder uitgerold en nooit iets verdiend?** Releases van CashPilotClub van vóór deze oplossing vroegen om een variabele `UR_AUTH_TOKEN` die het providerprogramma nooit heeft gelezen, waardoor de container gewoon zonder authenticatie draaide (issue #344). Werk CashPilotClub bij en rol URnetwork daarna opnieuw uit vanuit de catalogus met je e-mailadres en wachtwoord.

## Android-app { #android-app }

De Android-app van URnetwork start als VPN-client met **Provide mode** (Levermodus) ingesteld op **Never** (Nooit). Met alleen installeren en inloggen deel je niets en verdien je niets, totdat je het leveren inschakelt:

1. Open **Account > Settings > Provide mode** (Account > Instellingen > Levermodus) en kies **Always** (Altijd). (**Auto** (Automatisch) deelt alleen openbaar zolang je eigen VPN verbonden is; **Network** (Netwerk) deelt alleen met je eigen apparaten.) Laat direct daaronder **Allow providing on cellular network** (Leveren via mobiel netwerk toestaan) uitgeschakeld, tenzij je mobiele data wilt verbruiken.
2. Schakel onder **Settings > General** (Instellingen > Algemeen) **Ignore battery optimizations** (Batterijoptimalisaties negeren) in, zodat Android het delen op de achtergrond niet stopt.
3. Open **Earnings** (Inkomsten) en koppel een Bittensor-wallet, zodat uitbetalingen kunnen worden verzonden.

Als je Provide mode inschakelt, wordt verkeer van andere mensen via jouw verbinding geleid.

## Docker-configuratie { #docker-configuration }

- **Image:** `bringyour/community-provider:g4-latest` (het releasekanaal dat de [documentatie voor providers](https://docs.ur.io/provider) als het stabielst aanmerkt)
- **Platforms:** linux/amd64, linux/arm64

### Omgevingsvariabelen { #environment-variables }

| Variabele | Label | Vereist | Geheim | Beschrijving |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Ja | Nee | Het e-mailadres van je URnetwork-account |
| `UR_PASSWORD` | Password | Ja | Ja | Het wachtwoord van je URnetwork-account (zonder spaties); gebruikt door `auth-provide`, de sessie blijft in het volume bewaard |
