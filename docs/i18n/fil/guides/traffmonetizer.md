---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **Kategorya:** Pagbabahagi ng bandwidth | **Status:** Aktibo
>
> **Website:** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

## Paglalarawan { #description }

Binibigyan ka ng Traffmonetizer ng paraan para kumita mula sa iyong internet traffic sa pamamagitan ng pagbabahagi ng bandwidth sa mga beripikadong negosyo. Pinapayagan lang ng mga [terms](https://traffmonetizer.io/terms-of-service) nito ang residential IP at ipinagbabawal ang mga server, VPN at proxy, kaya hindi ito dapat sa VPS. Gumagamit ito ng simpleng token-based authentication na ipinapasa sa mga command-line argument. Sinusuportahan nito ang mga ARM architecture para sa Raspberry Pi at katulad na device.

## Mga tantya ng kita { #earning-estimates }

| Sukatan | Halaga |
|--------|-------|
| Pinakamababang payout | $10 |
| Dalas ng payout | Kapag hiniling |
| Mga paraan ng pagbabayad | Crypto, Bank |

> Mas malaki ang kita sa mga lokasyon sa US/EU. Bawat home connection na pinagpapatakbuhan nito ay nagdadagdag ng sarili nitong residential IP. Ipinagbabawal ng mga terms ang VPN at proxy, kaya hindi paraan ang proxy para magdagdag ng IP.

> **Maghahati sa traffic ang mga device sa iisang pampublikong IP.** Kapag maraming device ang gumagamit ng parehong residential IP, hinahati ng Traffmonetizer ang traffic sa kanila. Hindi nadaragdagan ang kabuuang kita kapag nagdagdag ka ng mga device sa koneksyong iyon.

## Pag-cash out { #cashing-out }

Pinakamababa ang $10. Hindi na iniaalok ang PayPal. Mag-save muna ng isang paraan ng payout sa profile: USDT sa Solana o TON (pinakamababang bayad), Arbitrum (mababang bayad) o Tron TRC20 (malalaking network fee), o bank transfer mula $1,000. Ang unang address na ise-save mo ay agad na gagamitin; ang pagpapalit nito sa kalaunan ay nangangailangan ng kumpirmasyon sa email. Maaaring humingi ang dashboard ng messenger contact (WhatsApp, Telegram o Skype) bago ang unang withdrawal. Buong dolyar ang binabayaran sa isang request at nananatili sa balanse ang mga sentimo.

## Paglipat ng domain (Nobyembre 2026) { #domain-move-to-traffmonetizerio-november-2026 }

Noong 2 Nobyembre 2026, huminto sa pag-resolve ang lumang domain: inilagay ng registrar sa hold ang domain. Inilipat ng Traffmonetizer ang website, ang dashboard at ang API sa isang bagong domain, inanunsyo ito sa email noong 3 Nobyembre, at naglabas ng bagong `traffmonetizer/cli_v2` image sa parehong araw. Patuloy na nagla-log ng `Status: [any ip] - disconnected` ang mga container sa lumang image at wala silang kinikita.

Kung nagpatakbo ka ng Traffmonetizer bago ang paglipat:

1. **Alisin ang container mula sa mga VPS at server.** Huwag magpatakbo ng Traffmonetizer sa VPS o server. Kung tumatakbo na ito roon, alisin ang container sa CashPilotClub.
2. **Mag-redeploy lang sa mga residential worker.** Sa bawat worker na may residential IP, buksan ang row ng Traffmonetizer sa CashPilotClub at mag-deploy muli nang walang binabago. Kinukuha ng deploy ang bagong image at pinapanatili ang token at pangalan ng device mo. Dapat nang ipakita ng `docker logs cashpilot-traffmonetizer` ang `connected`. Patuloy na gagana ang kasalukuyang token mo para sa container.
3. **Palitan ang token ng earnings collector kung tinanggihan ito.** Nakakuha ng `401 Unauthorized` mula sa bagong API ang token na kinopya namin mula sa lumang dashboard, at gumana agad ang bagong token mula sa bagong dashboard. Kung iulat ng CashPilotClub na tinanggihan ang iyong Traffmonetizer token, mag-sign in sa iyong Traffmonetizer dashboard, kopyahin ang `authToken` gaya ng sa hakbang 2 ng setup, at i-paste ito sa ilalim ng **Settings → Earnings collection**.

Nailipat nang walang pagbabago ang account, balanse at mga device. Hindi na gumagana ang mga referral link sa lumang domain. Kung ibinabahagi mo ang sarili mong Traffmonetizer referral link, panatilihin ang iyong `?aff=<your code>` na bahagi at palitan lang ang domain ng kasalukuyan, ang parehong domain ng sign-up link sa ibaba.

## Mga kailangan { #requirements }

| Kailangan | Halaga |
|-------------|-------|
| Residential IP | Oo (ipinagbabawal ng mga terms ang mga server, VPN at proxy) |
| Mga device bawat IP | Walang limitasyon |
| Pinakamababang bandwidth | Wala |
| Kailangan ang GPU | Hindi |
| Pinakamababang storage | Wala |
| Mga suportadong platform | Docker, Windows, Macos, Android |

## Mga tagubilin sa pag-setup { #setup-instructions }

### 1. Gumawa ng account { #1-create-an-account }

Mag-sign up sa [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

### 2. Kunin ang iyong mga credential { #2-get-your-credentials }

Mag-sign in sa iyong Traffmonetizer dashboard, pindutin ang F12, buksan ang **Application → Local Storage → ang entry ng Traffmonetizer dashboard** at kopyahin ang value ng `authToken`. Ginagamit ng earnings collector ng CashPilotClub ang parehong token, sa **Settings → Earnings collection**.

### 3. I-deploy gamit ang CashPilotClub { #3-deploy-with-cashpilotclub }

Pumili ng worker na may residential IP. Sa web UI ng CashPilotClub, buksan ang **Catalog** at i-click ang **Add** sa row ng **Traffmonetizer**, o i-click ang **+ Add service** sa itaas na bar at piliin ito roon. I-paste ang iyong token, pagkatapos i-click ang **Deploy Traffmonetizer**.

## Configuration ng Docker { #docker-configuration }

- **Image:** `traffmonetizer/cli_v2`
- **Mga platform:** linux/amd64, linux/arm64, linux/arm/v7. Nilalagyan ng Docker Hub ng label na `linux/amd64` ang bawat tag ng image na ito, kabilang ang tunay na ARM build, kaya hindi sila mapipili ng Docker nang mag-isa. Nagde-deploy ang CashPilotClub ng `arm64v8` sa 64-bit ARM worker at `arm32v7` sa 32-bit, batay sa architecture na iniulat ng worker. Kapag pinapatakbo ito nang manu-mano sa Raspberry Pi, tahasang gamitin ang tag na `arm64v8` (o `arm32v7`).

### Mga environment variable { #environment-variables }

| Variable | Label | Kailangan | Secret | Paglalarawan |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Oo | Oo | Ang value ng `authToken` sa Local Storage ng iyong browser sa kasalukuyang dashboard |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | Hindi | Hindi | Pangalang ipinapakita sa dashboard para sa pamamahala ng device (default: `cashpilot-{hostname}`) |
| `HOME` | Data folder | Hindi | Hindi | Kung saan itinatabi ng agent ang device id nito, sa loob ng data volume. Hayaan ito kung ano ito (default: `/var/lib/tm`) |

### Device id { #device-id }

Itinatabi ng agent ang device id nito sa `$HOME/.config/traffmonetizer/cli_device_ids.json`. Itinatakda ng CashPilotClub ang `HOME=/var/lib/tm` at doon ini-mount ang `traffmonetizer-data` volume, gaya ng ginagawa ng sariling [Docker Hub page](https://hub.docker.com/r/traffmonetizer/cli_v2) ng Traffmonetizer, kaya napapanatili ng device ang id nito sa mga image update at redeploy. Bawat dagdag na kopya sa isang worker ay may sariling volume (`traffmonetizer-data-2`, `-3`, ...) at sariling device id. Kapag inalis ang isang kopya, naaalis din ang volume nito.

Itinabi ng mga kopyang na-deploy bago nagkaroon ng volume ang id sa mismong container, kaya bawat update ay nagrehistro ng bagong device. Ang unang redeploy pagkatapos ng upgrade ang gumagawa ng mga volume, at bawat kopya ay nagrerehistro bilang bagong device nang isang beses. Pagkatapos noon, napapanatili na nito ang id nito. Alisin ang mga lumang offline na device sa Traffmonetizer dashboard kung gusto mo ng maayos na listahan.
