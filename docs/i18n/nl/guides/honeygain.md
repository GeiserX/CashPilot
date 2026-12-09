---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Categorie:** Bandbreedte delen | **Status:** Actief
>
> **Website:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

## Beschrijving { #description }

Deel je ongebruikte internetbandbreedte en verdien passief inkomen. Honeygain leidt verkeer voor webintelligentie, contentlevering en marktonderzoek via jouw verbinding. Het is een van de meest gevestigde platforms voor bandbreedte delen, met meer dan 12 miljoen gebruikers en meer dan 1 miljoen voltooide uitbetalingen.

## Geschatte inkomsten { #earning-estimates }

| Kenmerk | Waarde |
|--------|-------|
| Maandelijks bereik | $0 - $5 (schatting) |
| Per | apparaat |
| Minimale uitbetaling | $20 |
| Uitbetalingsfrequentie | Op aanvraag |
| Uitbetalingsmethoden | Paypal, crypto |

> Verschilt per locatie. IP-adressen in de VS en de EU leveren meer op. Maximaal 10 apparaten per account.

## Uitbetalen { #cashing-out }

Minimaal $20 (20.000 credits). Er zijn twee opties: PayPal via Tipalti, met ongeveer 15% kosten, of JumpTask-credits zonder kosten, uitbetaald in een JumpTask-wallet. Voor een aanvraag is een 6-cijferige code nodig die per e-mail wordt verzonden. De eerste PayPal-uitbetaling blijft op "waiting for details" staan totdat je je via de link in hun e-mail bij Tipalti registreert. Die link werkt maar één keer, dus open hem wanneer je de procedure in één keer kunt afmaken en je telefoon bij de hand hebt: nadat je een wachtwoord hebt ingesteld, moet je bij Tipalti een mobiel nummer per sms bevestigen (de codes verlopen binnen enkele minuten). Daarna worden je naam, adres, land, geboortedatum en PayPal-adres gevraagd. Tipalti rekent $2,02 per betaling; kies USD om zijn valutaconversiekosten van 1,9-3% te vermijden. De betaling volgt binnen 2 werkdagen. Het bedrag verdwijnt uit je account zodra je de opname aanvraagt, ook wanneer de uitbetaling nog op Tipalti wacht. Bij elke latere aanmelding bij Tipalti wordt een nieuwe sms-code verzonden, tenzij je de optie aanvinkt om het apparaat 30 dagen te onthouden. In oktober 2026 vroeg Tipalti een begunstigde in Spanje niet om een belastingformulier.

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

De container logt in met het e-mailadres en wachtwoord die je op dashboard.honeygain.com gebruikt. De collector voor inkomsten van CashPilotClub gebruikt dezelfde twee gegevens, onder **Settings → Earnings collection** (Instellingen → Inkomsten verzamelen).

### 3. Rol uit met CashPilotClub { #3-deploy-with-cashpilot }

Open in de web-UI van CashPilotClub **Catalog** (Catalogus) en klik op **Add** (Toevoegen) in de **Honeygain**-rij, of klik op **+ Add service** (+ Dienst toevoegen) in de bovenbalk en kies hem daar. Vul je e-mailadres en wachtwoord in en klik daarna op **Deploy Honeygain** (Honeygain uitrollen).

## Wanneer één kopie geen werk meer krijgt { #when-one-copy-stops-getting-work }

Een Honeygain-kopie kan dagenlang verbonden blijven en vrijwel geen verkeer krijgen, terwijl je andere kopieën gewoon blijven werken. Zijn container draait, zijn logboek ziet er normaal uit en je saldo groeit nog steeds door de andere kopieën, dus niets anders laat dit zien.

Als je twee of meer kopieën draait, vergelijkt CashPilotClub het verkeer dat elke kopie verzendt. Wanneer één kopie 12 uur achter elkaar minder dan 5% van de mediaan van de andere kopieën verzendt, waarschuwt CashPilotClub je via de bel en je meldingen. De mediaan moet in elk van die uren ook minstens 10 MB per uur bedragen, zodat een rustige periode voor alle kopieën geen waarschuwing veroorzaakt. De waarschuwing verdwijnt wanneer de kopie weer verkeer verwerkt. CashPilotClub herstart de kopie niet vanzelf. Bekijk zijn logboeken en herstart hem vanaf het dashboard als de onderbreking aanhoudt.

## Docker-configuratie { #docker-configuration }

- **Image:** `honeygain/honeygain`
- **Platforms:** linux/amd64, linux/arm64, linux/arm/v7

### Omgevingsvariabelen { #environment-variables }

| Variabele | Label | Vereist | Geheim | Beschrijving |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Ja | Nee | Het e-mailadres van je Honeygain-account |
| `HONEYGAIN_PASSWORD` | Password | Ja | Ja | Het wachtwoord van je Honeygain-account |
| `HONEYGAIN_DEVICE_NAME` | Device name | Nee | Nee | Naam die in je Honeygain-dashboard wordt getoond (standaard: `cashpilot-{hostname}`) |
