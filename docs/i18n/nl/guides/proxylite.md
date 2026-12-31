---
source_hash: 83dc46050e22
---
# ProxyLite { #proxylite }

> **Categorie:** Bandbreedte delen | **Status:** Actief
>
> **Website:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

## Beschrijving { #description }

Met ProxyLite kun je geld verdienen met je internetverkeer door bandbreedte te delen met geverifieerde organisaties. Werkt op zowel residentiële als VPS-/datacenterverbindingen. Eenvoudige installatie waarvoor alleen een gebruikers-ID uit het dashboard nodig is.

## Geschatte inkomsten { #earning-estimates }

| Kenmerk | Waarde |
|--------|-------|
| Minimale uitbetaling | 1.000 munten (10 RUB); Belarussische kaarten 30.000 munten (300 RUB) |
| Uitbetalingsfrequentie | Op aanvraag |
| Uitbetalingsmethoden | Sberbank, beltegoed (Rusland en enkele GOS-landen), YooMoney, Visa/Mastercard/Belcard (BY) |

> Controleer de uitbetalingsopties vóór installatie. Ons account (gecontroleerd op 2026-12-31, 100 munten = 1 RUB) toonde slechts vier opties: Sberbank (min. 1.000 munten / 10 RUB, 0% kosten, alleen burgers van de Russische Federatie), beltegoed voor Rusland, Belarus, Kazachstan en enkele GOS-landen (min. 1.000 munten / 10 RUB; 3.000 munten / 30 RUB in sommige GOS-landen, 0% kosten), YooMoney (min. 1.000 munten / 10 RUB, 0% kosten, beschikbaar voor burgers van alle landen) en Belarussische Visa/MasterCard/Belcard-kaarten (min. 30.000 munten / 300 RUB, 0% kosten of 1,5 BYN voor andere banken dan BNB en BSB, omgerekend naar BYN). De openbare startpagina van ProxyLite adverteert nog steeds met PayPal, crypto (Bitcoin) en Payeer en de FAQ noemt QIWI, maar geen van die opties verscheen in ons account.

> Residentiële IP-adressen leveren meer op. VPS-/datacenterverbindingen worden tegen lagere tarieven geaccepteerd.

## Vereisten { #requirements }

| Vereiste | Waarde |
|-------------|-------|
| Residentieel IP-adres | Nee |
| Minimale bandbreedte | Geen |
| GPU vereist | Nee |
| Minimale opslag | Geen |
| Ondersteunde platforms | Docker, Windows, Linux |

## Installatie-instructies { #setup-instructions }

### 1. Maak een account { #1-create-an-account }

Meld je aan bij [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Open de link en log vervolgens in hetzelfde browservenster op de site in met Google of VK voordat je de app installeert, zodat de doorverwijzing behouden blijft.

<small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

### 2. Haal je inloggegevens op { #2-get-your-credentials }

Nadat je je in stap 1 hebt aangemeld, is je **User ID** (Gebruikers-ID) zichtbaar in je ProxyLite-dashboard. Het is een numerieke ID (bijvoorbeeld `521465`).

### 3. Rol uit met CashPilotClub { #3-deploy-with-cashpilotclub }

Open in de web-UI van CashPilotClub **Catalog** (Catalogus) en klik op **Add** (Toevoegen) in de **ProxyLite**-rij, of klik op **+ Add service** (+ Dienst toevoegen) in de bovenbalk en kies hem daar. Plak je **User ID** (Gebruikers-ID) en klik daarna op **Deploy ProxyLite** (ProxyLite uitrollen).

## Docker-configuratie { #docker-configuration }

- **Image:** `proxylite/proxyservice`
- **Platforms:** linux/amd64

### Omgevingsvariabelen { #environment-variables }

| Variabele | Label | Vereist | Geheim | Beschrijving |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Ja | Nee | Je ProxyLite-account-ID (na registratie te zien in je ProxyLite-dashboard) |
