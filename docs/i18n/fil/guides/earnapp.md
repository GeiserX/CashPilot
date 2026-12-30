---
source_hash: ea0673c5d2ac
---
# EarnApp { #earnapp }

> **Kategorya:** Pagbabahagi ng bandwidth | **Status:** Aktibo
>
> **Website:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

!!! danger "Bawal sa EarnApp ang paraan ng pagpapatakbo rito ng CashPilotClub: basahin muna ito"

    Sinasabi ng help centre ng EarnApp: **"Mahigpit na ipinagbabawal ang pag-install ng EarnApp sa Virtual Machines
    (VM), Docker container, o hosting service."** Binabanggit nito ang **personal o home server** at
    **"anumang device na ginagamit para sa negosyo o pag-monetize"** bilang mga ipinagbabawal na environment, at sinasabi nito
    na ang parusa ay **tuluyang isasara ang account nang walang paunang abiso** at **kakanselahin ang anumang
    pending na bayad**.

    Nagde-deploy ang CashPilotClub ng bawat serbisyo bilang Docker container, karaniwan sa isang home
    server. **Ang pag-deploy ng EarnApp sa pamamagitan ng CashPilotClub ay nangangahulugang sadyang tinatanggap mo ang
    panganib na iyon.** Pinanatili ang gabay na ito para may batayan ang desisyon, hindi para
    itago ang panganib sa likod ng isang signup link.

    Sinusuportahan ng EarnApp ang mga karaniwang desktop, laptop, phone at Raspberry Pi sa pamamagitan ng
    sarili nitong installer. Kung gusto mong kumita rito, iyon ang daan na hindi naglalagay sa panganib
    sa iyong account at balanse, at hindi ito kayang pamahalaan ng CashPilotClub.

## Paglalarawan { #description }

Sa pamamagitan ng EarnApp ng Bright Data, maibebenta mo ang hindi mo ginagamit na bandwidth para sa passive income. Ang Bright Data ang pinakamalaking proxy network sa mundo, na ginagamit sa pangongolekta ng data ng mga kumpanyang nasa Fortune 500.

## Mga tantya ng kita { #earning-estimates }

| Sukatan | Halaga |
|--------|-------|
| Pinakamababang payout | $10 |
| Dalas ng payout | Kapag hiniling (available ang auto-redeem: PayPal $10 min, Wise $10 min, Amazon $50 min) |
| Mga paraan ng pagbabayad | Paypal, Amazon Giftcard, Wise |

> Lubos na nakadepende sa lokasyon. Pinakamalaki ang kita ng mga IP sa US/EU. Lumalaki ang kita ayon sa nagamit na bandwidth.

## Pag-cash out { #cashing-out }

I-on nang isang beses ang auto-redeem at magbabayad nang kusa ang EarnApp tuwing aabot ang balanse sa minimum ng paraan: PayPal $10, Wise $10, Amazon $50. Mula sa Bright Data Ltd ang mga PayPal payment. Noong Oktubre 2026, ang isang PayPal payment ay dumating na mga 2% mas mababa sa na-redeem na balanse.

## Mga kailangan { #requirements }

| Kailangan | Halaga |
|-------------|-------|
| Residential IP | Oo |
| Mga device bawat account | 15 |
| Pinakamababang bandwidth | Wala |
| Kailangan ang GPU | Hindi |
| Pinakamababang storage | Wala |
| Mga suportadong platform | Docker, Windows, Macos, Linux, Android |

## Mga tagubilin sa pag-setup { #setup-instructions }

### 1. Gumawa ng account { #1-create-an-account }

Mag-sign up sa [EarnApp](https://earnapp.com/i/TSMD9wSm).

<small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

### 2. Gumawa ng node UUID { #2-make-a-node-uuid }

Kailangan ng bawat device ng sarili nitong UUID: `sdk-node-` na sinusundan ng 32 lowercase hex character. Gumawa ng isa gamit ang:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Gumamit ng bagong UUID sa bawat makina. Itinuturing na isang device ang dalawang container na may parehong UUID.

### 3. I-deploy gamit ang CashPilotClub { #3-deploy-with-cashpilotclub }

Sa web UI ng CashPilotClub, buksan ang **Catalog** at i-click ang **Add** sa row ng **EarnApp**, o i-click ang **+ Add service** sa itaas na bar at piliin ito roon. I-paste ang UUID sa **Node UUID** at i-click ang **Deploy EarnApp**.

### 4. I-link ang device sa iyong account { #4-link-the-device-to-your-account }

Madaling palampasin ang hakbang na ito, at kawalan ng pera sa iyo kung palalampasin mo. Ang node na hindi kailanman na-link
ay tumatakbo pa rin at nagdadala pa rin ng traffic, pero iniikredito ng EarnApp ang kinikita nito sa device, hindi sa
iyo. Hindi gumagalaw ang balanse mo, kaya parang walang kinikita ang node.

Pagkatapos mong mag-deploy, ipinapakita ng CashPilotClub ang device link sa resulta ng deployment.
Makikita mo rin ito sa container log (`docker logs cashpilot-earnapp`).
May sariling UUID ang kopyang dumadaan sa proxy at tumatakbo ito bilang `cashpilot-earnapp-p<proxy id>`, kaya
nasa log ng container na iyon ang link nito (`docker logs cashpilot-earnapp-p<proxy id>`).
Itinatabi ng Docker ang bawat log mula sa pagsisimula ng container, kaya nandoon pa rin ang link
kahit wala na ang resulta ng deployment.
Buksan ang link nang isang beses para sa bawat device habang naka-sign in ka sa EarnApp. Dapat sabihin ng
pahina ang "Device successfully linked".

Para tingnan, buksan ang **Passive income** sa EarnApp dashboard. Dapat nasa
listahan ang bawat device na pinapatakbo mo. Kung may nawawala, hindi pa ito naka-link. Ayos lang ang huling pag-link: lilipat sa
iyong balanse ang kinita nito habang hindi pa naka-link kapag na-link mo na ito. Tumakbo nang hindi naka-link ang isa sa sarili naming node nang
95 araw, at ang pag-link dito ay nagdagdag nang sabay sa buong kita ng panahong iyon.

Mag-link muli tuwing magre-redeploy ka gamit ang bagong UUID. Walang kailangang gawin sa redeploy na nagpapanatili ng UUID.

## Configuration ng Docker { #docker-configuration }

- **Image:** `drumsergio/cashpilot-earnapp:1.665.73-r3`, sariling image ng CashPilotClub
- **Mga platform:** linux/amd64, linux/arm64, linux/arm/v7

Walang Bright Data code sa image. Sa unang pagsisimula, dina-download nito ang naka-pin na EarnApp build
mula sa CDN ng Bright Data, sinusuri ang sha256 nito at kinaka-cache ito sa `earnapp-data` volume, kaya
kailangang maabot ang CDN na iyon sa unang pagsisimula. Dapat ang `EARNAPP_UUID` ay `sdk-node-` na sinusundan ng 32
lowercase hex character, na siyang ipi-print ng `earnapp showid`. Kung lalabas ang `earnapp run`, i-re-restart ito ng
image sa loob ng parehong container at sasabihin nito iyon sa log: patuloy na tumatakbo ang mismong
container. Hindi kailanman nagbabalik ng memory ang EarnApp at lumalaki ito kasabay ng traffic nito, kaya i-re-restart din ng
image ang `earnapp run` kapag gumagamit na ito ng tatlong-kapat ng memory limit ng container: 192 MB
sa ilalim ng 256 MB na itinatakda ng CashPilotClub. Pinapanatili ng device na inilipat mula sa `fazalfarhan01/earnapp:lite` ang
UUID at volume nito.

Isang pagbubukod sa pin: ang CDN ng Bright Data ay nagpapanatili lang ng build na inihahain ng installer nito ngayon.
Kung wala na ang naka-pin na build at walang naka-cache na kopya sa volume, pinapatakbo ng image ang build na
itinatakda ng installer sa halip, na sinusuri lang laban sa sariling unsigned `.sha256` file ng CDN, at naglo-log
na ginawa nito iyon sa bawat pagsisimula. Sinusuri ang naka-cache na kopya ng naka-pin na build laban sa pin sa bawat pagsisimula. Tingnan ang seksyong Upgrades ng
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

Kung kailangan mo ng ibang image, ilagay ito sa **Advanced** box ng deploy form. Para sa `venatum/earnapp`,
ang `lite` tag lang ang gumagana: nagba-boot ang `venatum/earnapp` (`latest`) at `venatum/earnapp:debian` ng
systemd at nangangailangan ng privileged container, kaya tinatanggihan ang mga ito ng CashPilotClub, gaya ng pagtanggi nito sa anumang image
na nagba-boot ng init system.

### Mga environment variable { #environment-variables }

| Variable | Label | Kailangan | Secret | Paglalarawan |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Oo | Hindi | Ang EarnApp node ID mo: sdk-node- na sinusundan ng 32 lowercase hex character, gaya ng ipinapakita ng 'earnapp showid' |
