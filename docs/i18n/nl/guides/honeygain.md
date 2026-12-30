---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **Categorie:** Bandbreedte delen | **Status:** Actief
>
> **Website:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

> **Waarschuwing: Honeygain kan je account opschorten en je saldo verwijderen.** Het [helpcentrum](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) zegt dat een geautomatiseerd systeem accounts opschort, dat Honeygain niet zegt welke activiteit dit veroorzaakte en dat de credits worden verwijderd. In november en december 2026 meldden drie [Trustpilot](https://www.trustpilot.com/review/honeygain.com)-beoordelaars een opschorting of blokkade toen ze wilden uitbetalen. Honeygain blokkeerde ons eigen account zonder waarschuwing op 22 december 2026, en [ons bezwaar](../research/our-payouts.md#honeygain-account-suspension) stond op 25 december nog open. Onze drie eerdere uitbetalingen zijn wel aangekomen.
>
> **Onze mening:** we raden Honeygain niet aan. Wij vinden dat een mens naar een geval moet kijken voordat een account en het saldo verloren gaan. Als je het toch gebruikt, draai dan één apparaat per IP-adres, gebruik geen VPN of proxy en laat uitbetalen zodra je het minimum bereikt. Zie [Als je account wordt opgeschort](#if-your-account-is-suspended).

## Beschrijving { #description }

Deel je ongebruikte internetbandbreedte en verdien passief inkomen. Honeygain leidt verkeer voor webintelligentie, contentlevering en marktonderzoek via jouw verbinding. Honeygain kan een account automatisch opschorten en de credits daarin verwijderen. Lees de gids voordat je je aanmeldt.

## Geschatte inkomsten { #earning-estimates }

| Kenmerk | Waarde |
|--------|-------|
| Minimale uitbetaling | $20 (Honeygain-modus / PayPal); $0,50 via JumpTask ($1 eerste uitbetaling) |
| Uitbetalingsfrequentie | Op aanvraag |
| Uitbetalingsmethoden | Paypal, cadeaubon, crypto |

> Verschilt per locatie. IP-adressen in de VS en de EU leveren meer op. Maximaal 10 apparaten per account.

## Uitbetalen { #cashing-out }

Twee modi met aparte minima. In de Honeygain-modus is het minimum $20 (20.000 credits), uitbetaald naar PayPal via Tipalti (ongeveer 15% kosten) of overgezet naar JumpTask. In de JumpTask-modus worden verdiensten opgebouwd als JumpTask-credits tegen een vaste koers (1.000 credits = $1,00) zonder Honeygain-overdrachtskosten en uitbetaald via GIFQ (`redeem.gifq.com`) als cadeaubonnen, prepaid-wallets of crypto (Bitcoin, Ethereum, Tron, USDC) vanaf $0,50 ($1 voor de eerste uitbetaling; sommige opties hanteren een hoger minimum). Voor een Honeygain-uitbetalingsaanvraag is een 6-cijferige code nodig die per e-mail wordt verzonden. De eerste PayPal-uitbetaling blijft op "waiting for details" staan totdat je je via de link in hun e-mail bij Tipalti registreert. Die link werkt maar één keer, dus open hem wanneer je de procedure in één keer kunt afmaken en je telefoon bij de hand hebt: nadat je een wachtwoord hebt ingesteld, moet je bij Tipalti een mobiel nummer per sms bevestigen (de codes verlopen binnen enkele minuten). Daarna worden je naam, adres, land, geboortedatum en PayPal-adres gevraagd. Tipalti rekent $2,02 per betaling; kies USD om zijn valutaconversiekosten van 1,9-3% te vermijden. De betaling volgt binnen 2 werkdagen. Het bedrag verdwijnt uit je account zodra je de opname aanvraagt, ook wanneer de uitbetaling nog op Tipalti wacht. Bij elke latere aanmelding bij Tipalti wordt een nieuwe sms-code verzonden, tenzij je de optie aanvinkt om het apparaat 30 dagen te onthouden. In oktober 2026 vroeg Tipalti een begunstigde in Spanje niet om een belastingformulier.

## Vereisten { #requirements }

| Vereiste | Waarde |
|-------------|-------|
| Residentieel IP-adres | Ja |
| Apparaten per IP-adres | 1 |
| Apparaten per account | 10 |
| Minimale bandbreedte | Geen |
| GPU vereist | Nee |
| Minimale opslag | Geen |
| Ondersteunde platforms | Docker, Windows, Macos, Linux, Android |

## Installatie-instructies { #setup-instructions }

### 1. Maak een account { #1-create-an-account }

Meld je aan bij [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

### 2. Haal je inloggegevens op { #2-get-your-credentials }

De container logt in met het e-mailadres en wachtwoord van je Honeygain-account. De collector voor inkomsten van CashPilotClub gebruikt dezelfde twee gegevens, onder **Settings → Earnings collection** (Instellingen → Inkomsten verzamelen).

### 3. Rol uit met CashPilotClub { #3-deploy-with-cashpilotclub }

Open in de web-UI van CashPilotClub **Catalog** (Catalogus) en klik op **Add** (Toevoegen) in de **Honeygain**-rij, of klik op **+ Add service** (+ Dienst toevoegen) in de bovenbalk en kies hem daar. Vul je e-mailadres en wachtwoord in en klik daarna op **Deploy Honeygain** (Honeygain uitrollen).

## Wanneer één kopie geen werk meer krijgt { #when-one-copy-stops-getting-work }

Een Honeygain-kopie kan dagenlang verbonden blijven en vrijwel geen verkeer krijgen, terwijl je andere kopieën gewoon blijven werken. Zijn container draait, zijn logboek ziet er normaal uit en je saldo groeit nog steeds door de andere kopieën, dus niets anders laat dit zien.

Als je twee of meer kopieën draait, vergelijkt CashPilotClub het verkeer dat elke kopie verzendt. Wanneer één kopie 12 uur achter elkaar minder dan 5% van de mediaan van de andere kopieën verzendt, waarschuwt CashPilotClub je via de bel en je meldingen. De mediaan moet in elk van die uren ook minstens 10 MB per uur bedragen, zodat een rustige periode voor alle kopieën geen waarschuwing veroorzaakt. De waarschuwing verdwijnt wanneer de kopie weer verkeer verwerkt. CashPilotClub herstart de kopie niet vanzelf. Bekijk zijn logboeken en herstart hem vanaf het dashboard als de onderbreking aanhoudt.

## Als je account wordt opgeschort { #if-your-account-is-suspended }

Honeygain accepteert bezwaren. Op de [pagina over opschorting](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) staat de link naar het formulier en wordt vermeld dat elk bezwaar per geval wordt onderzocht.

Als je in de Europese Unie woont, geeft de [AVG](https://eur-lex.europa.eu/eli/reg/2016/679/oj) je ook rechten die je schriftelijk kunt gebruiken:

- **Artikel 15** laat je een kopie opvragen van de persoonsgegevens die een bedrijf over je bewaart. Als artikel 22 op het besluit van toepassing is, omvat dat ook nuttige informatie over de onderliggende logica.
- **Artikel 22** gaat over besluiten die uitsluitend op geautomatiseerde verwerking berusten en waaraan rechtsgevolgen zijn verbonden of die je anderszins in aanmerkelijke mate treffen. Er zijn uitzonderingen, bijvoorbeeld wanneer een overeenkomst het besluit vereist. In dat geval kun je nog steeds vragen om menselijke tussenkomst, je standpunt kenbaar maken en het besluit aanvechten.

Of een opgeschort account onder een dergelijk besluit valt, hangt af van het geval. Wij kennen geen autoriteit die uitspraak heeft gedaan over opschortingen door Honeygain. Het [privacybeleid](https://www.honeygain.com/privacy-policy/) van Honeygain zegt dat het geen besluiten met rechtsgevolgen neemt die uitsluitend op geautomatiseerde verwerking berusten, en dat activiteit die door algoritmen wordt gemarkeerd naar een menselijke beoordeling gaat. Het helpcentrum zegt dat het systeem het account automatisch opschort. We hebben beide pagina’s op 25 december 2026 gecontroleerd.

## Docker-configuratie { #docker-configuration }

- **Image:** `honeygain/honeygain`
- **Platforms:** linux/amd64, linux/arm64, linux/arm/v7

### Omgevingsvariabelen { #environment-variables }

| Variabele | Label | Vereist | Geheim | Beschrijving |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Ja | Nee | Het e-mailadres van je Honeygain-account |
| `HONEYGAIN_PASSWORD` | Password | Ja | Ja | Het wachtwoord van je Honeygain-account |
| `HONEYGAIN_DEVICE_NAME` | Device name | Nee | Nee | Naam die in je Honeygain-dashboard wordt getoond (standaard: `cashpilot-{hostname}`) |
