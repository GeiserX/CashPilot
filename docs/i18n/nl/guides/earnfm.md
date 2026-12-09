---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Categorie:** Bandbreedte delen | **Status:** Actief
>
> **Website:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

## Beschrijving { #description }

Earn.fm betaalt je voor het delen van je internetbandbreedte. De authenticatie verloopt via een UUID-API-sleutel uit het dashboard. Lichtgewicht Docker-image met een eenvoudige uitrol.

## Geschatte inkomsten { #earning-estimates }

| Kenmerk | Waarde |
|--------|-------|
| Maandelijks bereik | $0 - $3 (schatting) |
| Per | apparaat |
| Minimale uitbetaling | $15 |
| Uitbetalingsfrequentie | Op aanvraag |
| Uitbetalingsmethoden | Crypto, Paypal, cadeaukaart, bank |

> Relatief nieuw platform. De inkomsten verschillen naar locatie en beschikbare bandbreedte.

## Uitbetalen { #cashing-out }

Minimaal $15. Methoden: USDT op BEP20 of Polygon ($1 kosten) of TRC20 ($3 kosten), PayPal, cadeaukaarten van Amazon of Starbucks vanaf $15, of een bankoverschrijving vanaf $1.000 waarbij de overschrijvingskosten worden afgetrokken. Voor de eerste uitbetaling vul je een facturatieprofiel in (officiële naam en adres), dat voor de uitbetalingsbewijzen wordt gebruikt.

## Vereisten { #requirements }

| Vereiste | Waarde |
|-------------|-------|
| Residentieel IP-adres | Voorkeur; VPS/datacenter toegestaan |
| Apparaten per IP-adres | 1 |
| Minimale bandbreedte | Geen |
| GPU vereist | Nee |
| Minimale opslag | Geen |
| Ondersteunde platforms | Docker, Linux |

## Installatie-instructies { #setup-instructions }

### 1. Maak een account { #1-create-an-account }

Meld je aan bij [Earn.fm](https://earn.fm/ref/GEISYB91).

<small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

### 2. Haal je API-sleutel op { #2-get-your-api-key }

Ga na het aanmelden naar [app.earn.fm](https://app.earn.fm) > **Account Settings** (Accountinstellingen) en kopieer je UUID-API-sleutel.

### 3. Rol uit met CashPilotClub { #3-deploy-with-cashpilot }

Open in de web-UI van CashPilotClub **Catalog** (Catalogus) en klik op **Add** (Toevoegen) in de **Earn.fm**-rij, of klik op **+ Add service** (+ Dienst toevoegen) in de bovenbalk en kies hem daar. Plak je API-sleutel en klik op **Deploy Earn.fm** (Earn.fm uitrollen).

De API-sleutel dient alleen om de client te draaien. Om je saldo op het dashboard van CashPilotClub te zien, vul je het e-mailadres en wachtwoord van Earn.fm in onder **Settings → Earnings collection** (Instellingen → Inkomsten verzamelen).

## Vlootbeheerders (Fleetshare) { #fleet-operators-fleetshare }

Earn.fm biedt voor grotere vloten ook een leveranciersvariant met de naam **Fleetshare**. Fleetshare is niet als dienst in de catalogus van CashPilotClub vermeld: hiervoor zijn handmatige goedkeuring door het team, online KYC en een ondertekende leveranciersovereenkomst vereist, en zijn containerimage gebruikt het netwerk van de host en haalt Watchtower op, wat conflicteert met de standaardinstellingen van CashPilotClub voor netwerkisolatie en gepinde images. Bekijk de [Fleetshare-vereisten](https://docs.fleetshare.ch/get-started/prerequisits/) als je zelf een kwalificerende vloot beheert.

## Docker-configuratie { #docker-configuration }

- **Image:** `earnfm/earnfm-client`
- **Platforms:** linux/amd64, linux/arm64, linux/arm/v7

### Omgevingsvariabelen { #environment-variables }

| Variabele | Label | Vereist | Geheim | Beschrijving |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | Ja | Ja | UUID-API-sleutel uit app.earn.fm > Account Settings |
