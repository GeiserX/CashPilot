---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Kategorya:** Pagbabahagi ng bandwidth | **Status:** Aktibo
>
> **Website:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

## Paglalarawan { #description }

Ibahagi ang hindi mo ginagamit na internet bandwidth at kumita nang passive. Iniruruta ng Honeygain ang web intelligence, content delivery at market research traffic sa pamamagitan ng iyong koneksyon. Isa ito sa mga pinakamatagal nang bandwidth-sharing platform na may 12M+ na user at mahigit 1M na payout ang nakumpleto.

## Mga tantya ng kita { #earning-estimates }

| Sukatan | Halaga |
|--------|-------|
| Buwanang saklaw | $0 - $5 (tantya) |
| Bawat | device |
| Pinakamababang payout | $20 |
| Dalas ng payout | Kapag hiniling |
| Mga paraan ng pagbabayad | Paypal, Crypto |

> Nagkakaiba-iba ayon sa lokasyon. Mas malaki ang kita ng mga IP sa US/EU. Pinakamaraming 10 device bawat account.

## Pag-cash out { #cashing-out }

Pinakamababa ang $20 (20,000 credit). Dalawang opsyon: PayPal sa pamamagitan ng Tipalti, mga 15% ang bayad, o JumpTask credit nang walang bayad, na binabayaran sa isang JumpTask wallet. Kailangan ng request ng 6-digit na code na ipinapadala sa email. Mananatiling "waiting for details" ang unang PayPal payout hanggang mag-register ka sa Tipalti mula sa link na ipinapadala nila sa email. Isang beses lang gumagana ang link na iyon, kaya buksan ito kapag kaya mo nang tapusin nang tuloy-tuloy at hawak mo ang iyong phone: pagkatapos magtakda ng password, ipinapakumpirma ng Tipalti ang isang mobile number sa pamamagitan ng SMS (nag-e-expire ang mga code sa loob ng ilang minuto), pagkatapos hinihingi ang iyong pangalan, address, bansa at petsa ng kapanganakan, at ang iyong PayPal address. Sinisingil ng Tipalti ng $2.02 bawat bayad; pumili ng USD para maiwasan ang 1.9-3% na bayad nito sa currency conversion. Sumusunod ang bayad sa loob ng 2 business day. Umaalis ang balanse sa account mo sa sandaling humiling ka, kahit naghihintay pa ang payout sa Tipalti. Sa bawat susunod na Tipalti login, ipinapadala ang bagong SMS code maliban kung tini-tick mo ang opsyon na tandaan ang device nang 30 araw. Noong Oktubre 2026, hindi humingi ang Tipalti ng tax form mula sa isang tagatanggap ng bayad sa Spain.

## Mga kailangan { #requirements }

| Kailangan | Halaga |
|-------------|-------|
| Residential IP | Oo |
| Mga device bawat IP | 1 |
| Mga device bawat account | 10 |
| Pinakamababang bandwidth | Wala |
| Kailangan ang GPU | Hindi |
| Pinakamababang storage | Wala |
| Mga suportadong platform | Docker, Windows, Macos, Linux, Android |

## Mga tagubilin sa pag-setup { #setup-instructions }

### 1. Gumawa ng account { #1-create-an-account }

Mag-sign up sa [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

### 2. Kunin ang iyong mga credential { #2-get-your-credentials }

Nagla-log in ang container gamit ang email at password na ginagamit mo sa dashboard.honeygain.com. Ginagamit ng earnings collector ng CashPilotClub ang parehong dalawa, sa **Settings → Earnings collection**.

### 3. I-deploy gamit ang CashPilotClub { #3-deploy-with-cashpilot }

Sa web UI ng CashPilotClub, buksan ang **Catalog** at i-click ang **Add** sa row ng **Honeygain**, o i-click ang **+ Add service** sa itaas na bar at piliin ito roon. Ilagay ang iyong email at password, pagkatapos i-click ang **Deploy Honeygain**.

## Kapag huminto nang makakuha ng trabaho ang isang kopya { #when-one-copy-stops-getting-work }

Maaaring manatiling konektado ang isang kopya ng Honeygain at halos walang traffic nang ilang araw habang patuloy na gumagana ang iba mong kopya. Tumatakbo ang container nito, normal ang hitsura ng log nito, at lumalaki pa rin ang balanse mo mula sa ibang kopya, kaya walang ibang nagpapakita nito.

Kung nagpapatakbo ka ng dalawa o higit pang kopya, hinahambing ng CashPilotClub ang traffic na ipinapadala ng bawat kopya. Kapag nagpadala ang isang kopya ng wala pang 5% ng median ng iba pang kopya nang 12 magkakasunod na oras, mag-aalerto sa iyo ang CashPilotClub sa bell at sa iyong mga notification. Dapat ding hindi bababa sa 10 MB bawat oras ang median sa bawat oras na iyon, kaya walang alerto kapag tahimik ang lahat ng kopya. Nawawala ang alerto kapag may traffic na ulit ang kopya. Hindi awtomatikong ni-re-restart ng CashPilotClub ang kopya. Tingnan ang mga log nito, at i-restart ito mula sa dashboard kapag nagtagal ang pagtigil.

## Configuration ng Docker { #docker-configuration }

- **Image:** `honeygain/honeygain`
- **Mga platform:** linux/amd64, linux/arm64, linux/arm/v7

### Mga environment variable { #environment-variables }

| Variable | Label | Kailangan | Secret | Paglalarawan |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Oo | Hindi | Ang email ng Honeygain account mo |
| `HONEYGAIN_PASSWORD` | Password | Oo | Oo | Ang password ng Honeygain account mo |
| `HONEYGAIN_DEVICE_NAME` | Device name | Hindi | Hindi | Pangalang ipinapakita sa iyong Honeygain dashboard (default: `cashpilot-{hostname}`) |
