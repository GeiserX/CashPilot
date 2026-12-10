---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Kategorya:** Pagbabahagi ng bandwidth | **Status:** Aktibo
>
> **Website:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

## Paglalarawan { #description }

Binabayaran ka ng Earn.fm para sa pagbabahagi ng iyong internet bandwidth. Nag-a-authenticate ito gamit ang isang UUID API key mula sa dashboard. Magaan na Docker image na may tuwirang deployment.

## Mga tantya ng kita { #earning-estimates }

| Sukatan | Halaga |
|--------|-------|
| Buwanang saklaw | $0 - $3 (tantya) |
| Bawat | device |
| Pinakamababang payout | $15 |
| Dalas ng payout | Kapag hiniling |
| Mga paraan ng pagbabayad | Crypto, Paypal, Giftcard, Bank |

> Medyo bago ang platform. Nagkakaiba-iba ang kita ayon sa lokasyon at available na bandwidth.

## Pag-cash out { #cashing-out }

Pinakamababa ang $15. Mga paraan: USDT sa BEP20 o Polygon ($1 na bayad) o TRC20 ($3 na bayad), PayPal, Amazon o Starbucks gift card mula $15, o bank wire mula $1,000 na may ibinabawas na transfer fee. Bago ang unang payout, pupunan mo ang isang billing profile (legal na pangalan at address), na ginagamit para sa mga resibo ng payout.

## Mga kailangan { #requirements }

| Kailangan | Halaga |
|-------------|-------|
| Residential IP | Mas gusto; pinapayagan ang VPS/datacenter |
| Mga device bawat IP | 1 |
| Pinakamababang bandwidth | Wala |
| Kailangan ang GPU | Hindi |
| Pinakamababang storage | Wala |
| Mga suportadong platform | Docker, Linux |

## Mga tagubilin sa pag-setup { #setup-instructions }

### 1. Gumawa ng account { #1-create-an-account }

Mag-sign up sa [Earn.fm](https://earn.fm/ref/GEISYB91).

<small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

### 2. Kunin ang iyong API key { #2-get-your-api-key }

Pagkatapos mag-sign up, pumunta sa [app.earn.fm](https://app.earn.fm) > Account Settings at kopyahin ang iyong UUID API key.

### 3. I-deploy gamit ang CashPilotClub { #3-deploy-with-cashpilot }

Sa web UI ng CashPilotClub, buksan ang **Catalog** at i-click ang **Add** sa row ng **Earn.fm**, o i-click ang **+ Add service** sa itaas na bar at piliin ito roon. I-paste ang iyong API key at i-click ang **Deploy Earn.fm**.

Pinapatakbo lang ng API key ang client. Para makita ang iyong balanse sa dashboard ng CashPilotClub, idagdag ang iyong Earn.fm email at password sa **Settings → Earnings collection**.

## Mga fleet operator (Fleetshare) { #fleet-operators-fleetshare }

Nag-aalok din ang Earn.fm ng supplier tier na tinatawag na **Fleetshare** para sa mas malalaking fleet. Hindi nakalista ang Fleetshare bilang serbisyo sa katalogo ng CashPilotClub: nangangailangan ito ng manu-manong approval ng team, online KYC at pirmadong supplier agreement, at gumagamit ang container image nito ng host networking at nagpu-pull ng Watchtower, na salungat sa mga default ng CashPilotClub sa network isolation at naka-pin na image. Tingnan ang [mga kailangan para sa Fleetshare](https://docs.fleetshare.ch/get-started/prerequisits/) kung direktang nagpapatakbo ka ng kwalipikadong fleet.

## Configuration ng Docker { #docker-configuration }

- **Image:** `earnfm/earnfm-client`
- **Mga platform:** linux/amd64, linux/arm64, linux/arm/v7

### Mga environment variable { #environment-variables }

| Variable | Label | Kailangan | Secret | Paglalarawan |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | Oo | Oo | UUID API key mula sa app.earn.fm > Account Settings |
