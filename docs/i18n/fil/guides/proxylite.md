---
source_hash: 2613f24ce585
---
# ProxyLite { #proxylite }

> **Kategorya:** Pagbabahagi ng bandwidth | **Status:** Aktibo
>
> **Website:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

## Paglalarawan { #description }

Binibigyan ka ng ProxyLite ng kita mula sa iyong internet traffic sa pamamagitan ng pagbabahagi ng bandwidth sa mga beripikadong organisasyon. Gumagana sa residential at VPS/datacenter connection. Simpleng setup na nangangailangan lang ng user ID mula sa dashboard.

## Mga tantya ng kita { #earning-estimates }

| Sukatan | Halaga |
|--------|-------|
| Pinakamababang payout | — |
| Dalas ng payout | Kapag hiniling |
| Mga paraan ng pagbabayad | Sberbank, load sa telepono (Russia at ilang bansa lamang sa CIS), YooMoney, Visa/Mastercard/Belcard (BY) |

> Suriin ang Withdrawals bago mag-deploy. Iisang account ang batayan ng listahan. Walang PayPal o crypto sa account na iyon. Hindi pa kumpirmado ang minimum. Load sa telepono — Russia at ilang bansa lamang sa CIS.

> Mas malaki ang kita ng mga residential IP. Tinatanggap ang mga VPS/datacenter connection sa mas mababang rate.

## Mga kailangan { #requirements }

| Kailangan | Halaga |
|-------------|-------|
| Residential IP | Hindi |
| Pinakamababang bandwidth | Wala |
| Kailangan ang GPU | Hindi |
| Pinakamababang storage | Wala |
| Mga suportadong platform | Docker, Windows, Linux |

## Mga tagubilin sa pag-setup { #setup-instructions }

### 1. Gumawa ng account { #1-create-an-account }

Mag-sign up sa [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Buksan ang link, pagkatapos mag-sign in gamit ang Google o VK sa site sa parehong browser window bago i-install ang app, para manatili ang referral.

<small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

### 2. Kunin ang iyong mga credential { #2-get-your-credentials }

Pagkatapos mag-sign up sa hakbang 1, makikita ang iyong User ID sa iyong ProxyLite dashboard. Isang numeric ID ito (hal. `521465`).

### 3. I-deploy gamit ang CashPilotClub { #3-deploy-with-cashpilotclub }

Sa web UI ng CashPilotClub, buksan ang **Catalog** at i-click ang **Add** sa row ng **ProxyLite**, o i-click ang **+ Add service** sa itaas na bar at piliin ito roon. I-paste ang iyong User ID, pagkatapos i-click ang **Deploy ProxyLite**.

## Configuration ng Docker { #docker-configuration }

- **Image:** `proxylite/proxyservice`
- **Mga platform:** linux/amd64

### Mga environment variable { #environment-variables }

| Variable | Label | Kailangan | Secret | Paglalarawan |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Oo | Hindi | Ang ID ng ProxyLite account mo (ipinapakita sa iyong ProxyLite dashboard pagkatapos ng pagpaparehistro) |
