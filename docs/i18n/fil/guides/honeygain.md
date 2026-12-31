---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **Kategorya:** Pagbabahagi ng bandwidth | **Status:** Aktibo
>
> **Website:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

> **Babala: maaaring i-suspend ng Honeygain ang iyong account at alisin ang iyong balanse.** Sinasabi ng [help centre](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) nito na isang automated system ang nagsu-suspend ng mga account, hindi sasabihin ng Honeygain kung anong aktibidad ang naging dahilan nito, at aalisin ang mga credit. Noong Nobyembre at Disyembre 2026, tatlong reviewer sa [Trustpilot](https://www.trustpilot.com/review/honeygain.com) ang nag-ulat ng suspensyon o pag-block nang mag-withdraw sila. Ni-block ng Honeygain ang sarili naming account nang walang babala noong 22 Disyembre 2026, at bukas pa rin ang [aming apela](../research/our-payouts.md#honeygain-account-suspension) noong 25 Disyembre. Dumating naman ang nauna naming tatlong payout.
>
> **Ang aming opinyon:** hindi namin inirerekomenda ang Honeygain. Naniniwala kaming dapat tingnan ng tao ang kaso bago mawala ang isang account at ang balanse nito. Kung gagamitin mo pa rin ito, magpatakbo ng isang device bawat IP address, huwag gumamit ng VPN o proxy, at mag-withdraw agad kapag naabot ang minimum. Tingnan ang [Kung na-suspend ang iyong account](#if-your-account-is-suspended).

## Paglalarawan { #description }

Ibahagi ang hindi mo ginagamit na internet bandwidth at kumita nang passive. Iniruruta ng Honeygain ang web intelligence, content delivery at market research traffic sa pamamagitan ng iyong koneksyon. Maaaring awtomatikong i-suspend ng Honeygain ang isang account at alisin ang mga credit na laman nito. Basahin ang gabay bago ka mag-sign up.

## Mga tantya ng kita { #earning-estimates }

| Sukatan | Halaga |
|--------|-------|
| Pinakamababang payout | $20 (Honeygain mode / PayPal); $0.50 sa pamamagitan ng JumpTask ($1 unang payout) |
| Dalas ng payout | Kapag hiniling |
| Mga paraan ng pagbabayad | Paypal, Giftcard, Crypto |

> Nagkakaiba-iba ayon sa lokasyon. Mas malaki ang kita ng mga IP sa US/EU. Pinakamaraming 10 device bawat account.

## Pag-cash out { #cashing-out }

Dalawang mode na may magkahiwalay na minimum. Sa Honeygain mode, $20 (20,000 credit) ang minimum, binabayaran sa PayPal sa pamamagitan ng Tipalti (mga 15% ang bayad) o inililipat sa JumpTask. Sa JumpTask mode, naiipon ang kita bilang fixed-rate na JumpTask credit (1,000 credit = $1.00) nang walang Honeygain transfer fee at puwedeng i-cash out sa GIFQ (`redeem.gifq.com`) bilang gift card, prepaid wallet, o crypto (Bitcoin, Ethereum, Tron, USDC) mula $0.50 ($1 para sa unang payout; mas mataas ang minimum ng ilang opsyon). Kailangan ng Honeygain payout request ng 6-digit na code na ipinapadala sa email. Mananatiling "waiting for details" ang unang PayPal payout hanggang mag-register ka sa Tipalti mula sa link na ipinapadala nila sa email. Isang beses lang gumagana ang link na iyon, kaya buksan ito kapag kaya mo nang tapusin nang tuloy-tuloy at hawak mo ang iyong phone: pagkatapos magtakda ng password, ipinapakumpirma ng Tipalti ang isang mobile number sa pamamagitan ng SMS (nag-e-expire ang mga code sa loob ng ilang minuto), pagkatapos hinihingi ang iyong pangalan, address, bansa at petsa ng kapanganakan, at ang iyong PayPal address. Sinisingil ng Tipalti ng $2.02 bawat bayad; pumili ng USD para maiwasan ang 1.9-3% na bayad nito sa currency conversion. Sumusunod ang bayad sa loob ng 2 business day. Umaalis ang balanse sa account mo sa sandaling humiling ka, kahit naghihintay pa ang payout sa Tipalti. Sa bawat susunod na Tipalti login, ipinapadala ang bagong SMS code maliban kung tini-tick mo ang opsyon na tandaan ang device nang 30 araw. Noong Oktubre 2026, hindi humingi ang Tipalti ng tax form mula sa isang tagatanggap ng bayad sa Spain.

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

Nagla-log in ang container gamit ang email at password ng iyong Honeygain account. Ginagamit ng earnings collector ng CashPilotClub ang parehong dalawa, sa **Settings → Earnings collection**.

### 3. I-deploy gamit ang CashPilotClub { #3-deploy-with-cashpilotclub }

Sa web UI ng CashPilotClub, buksan ang **Catalog** at i-click ang **Add** sa row ng **Honeygain**, o i-click ang **+ Add service** sa itaas na bar at piliin ito roon. Ilagay ang iyong email at password, pagkatapos i-click ang **Deploy Honeygain**.

## Kapag huminto nang makakuha ng trabaho ang isang kopya { #when-one-copy-stops-getting-work }

Maaaring manatiling konektado ang isang kopya ng Honeygain at halos walang traffic nang ilang araw habang patuloy na gumagana ang iba mong kopya. Tumatakbo ang container nito, normal ang hitsura ng log nito, at lumalaki pa rin ang balanse mo mula sa ibang kopya, kaya walang ibang nagpapakita nito.

Kung nagpapatakbo ka ng dalawa o higit pang kopya, hinahambing ng CashPilotClub ang traffic na ipinapadala ng bawat kopya. Kapag nagpadala ang isang kopya ng wala pang 5% ng median ng iba pang kopya nang 12 magkakasunod na oras, mag-aalerto sa iyo ang CashPilotClub sa bell at sa iyong mga notification. Dapat ding hindi bababa sa 10 MB bawat oras ang median sa bawat oras na iyon, kaya walang alerto kapag tahimik ang lahat ng kopya. Nawawala ang alerto kapag may traffic na ulit ang kopya. Hindi awtomatikong ni-re-restart ng CashPilotClub ang kopya. Tingnan ang mga log nito, at i-restart ito mula sa dashboard kapag nagtagal ang pagtigil.

## Kung na-suspend ang iyong account { #if-your-account-is-suspended }

Tumatanggap ng apela ang Honeygain. Nakalink ang form sa [pahina nito tungkol sa suspensyon](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) at sinasabi roon na sinisiyasat ang bawat apela nang isa-isa.

Kung nasa European Union ka, binibigyan ka rin ng [GDPR](https://eur-lex.europa.eu/eli/reg/2016/679/oj) ng mga karapatang magagamit mo nang nakasulat:

- Pinapayagan ka ng **Article 15** na humingi ng kopya ng personal data na hawak ng kumpanya tungkol sa iyo. Kung saklaw ng Article 22 ang desisyon, sakop din nito ang makabuluhang impormasyon tungkol sa logic na ginamit.
- Saklaw ng **Article 22** ang mga desisyong nakabatay lamang sa automated processing na may legal o katulad na malaking epekto sa iyo. May mga eksepsyon ito, halimbawa kapag kailangan ng kontrata ang desisyon. Sa ganoong kaso, maaari ka pa ring humingi ng taong titingin, magbigay ng iyong panig, at tutulan ang desisyon.

Nakadepende sa kaso kung maituturing na ganoong desisyon ang isang na-suspend na account. Wala kaming alam na awtoridad na nagpasya na tungkol sa mga suspensyon ng Honeygain. Sinasabi ng [privacy policy](https://www.honeygain.com/privacy-policy/) ng Honeygain na hindi ito gumagawa ng mga desisyong may legal na epekto batay lamang sa automated processing, at ang aktibidad na minarkahan ng mga algorithm nito ay dumadaan sa human review. Sinasabi naman ng help centre nito na awtomatikong sinu-suspend ng system ang account. Sinuri namin ang dalawang pahina noong 25 Disyembre 2026.

## Configuration ng Docker { #docker-configuration }

- **Image:** `honeygain/honeygain`
- **Mga platform:** linux/amd64, linux/arm64, linux/arm/v7

### Mga environment variable { #environment-variables }

| Variable | Label | Kailangan | Secret | Paglalarawan |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Oo | Hindi | Ang email ng Honeygain account mo |
| `HONEYGAIN_PASSWORD` | Password | Oo | Oo | Ang password ng Honeygain account mo |
| `HONEYGAIN_DEVICE_NAME` | Device name | Hindi | Hindi | Pangalang ipinapakita sa iyong Honeygain dashboard (default: `cashpilot-{hostname}`) |
