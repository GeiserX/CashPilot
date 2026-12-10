---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Kategorya:** Pagbabahagi ng bandwidth | **Status:** Aktibo
>
> **Website:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

## Paglalarawan { #description }

Binibigyan ka ng Repocket ng paraan para kumita nang passive sa pamamagitan ng pagbabahagi ng hindi mo ginagamit na internet bandwidth. Pinakamalaki ang kita ng mga residential IP; tinatanggap ang mga VPS/datacenter IP sa mas mababang rate. Nag-a-authenticate ang Docker container gamit ang email ng account mo at isang API key mula sa Repocket dashboard (hindi ang iyong password).

## Mga tantya ng kita { #earning-estimates }

| Sukatan | Halaga |
|--------|-------|
| Buwanang saklaw | $0 - $4 (tantya) |
| Bawat | device |
| Pinakamababang payout | $4 ($2 pagkatapos ng unang payout) |
| Dalas ng payout | Kapag hiniling |
| Mga paraan ng pagbabayad | Gift card (Tremendous), Crypto (USDT sa Polygon) |

> Mas malaki ang kita ng mga residential IP. Tinatanggap ang mga VPS/datacenter IP pero sa mas mababang rate.

## Pag-cash out { #cashing-out }

Itinatakda ng Repocket ang minimum bawat account: $4 bago ang unang payout at $2 pagkatapos nito noong Oktubre 2026, mas mababa nang malaki sa $20 na dating iniaadvertise nito. Mga paraan: Tremendous (sa iyong email) o USDT sa Polygon. Bawat request ay kukumpirmahin mula sa link na ipinadala sa email sa loob ng 2 oras, at isang request lang ang maaaring pending nang sabay. Noong Oktubre 2026, tinanggihan ng Repocket ang isang Tremendous request na may "Please, message support", habang ang USDT sa Polygon ay natuloy.

## Mga kailangan { #requirements }

| Kailangan | Halaga |
|-------------|-------|
| Residential IP | Oo |
| Mga device bawat account | Maaaring magtakda ang Repocket ng mga limitasyon. Walang nakapirming cap sa mga terms nito. |
| Pinakamababang bandwidth | Wala |
| Kailangan ang GPU | Hindi |
| Pinakamababang storage | Wala |
| Mga suportadong platform | Docker, Windows, Macos, Linux, Android |

## Mga tagubilin sa pag-setup { #setup-instructions }

### 1. Gumawa ng account { #1-create-an-account }

Mag-sign up sa [Repocket](https://link.repocket.com/b1zM).

<small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

### 2. Kunin ang iyong API key { #2-get-your-api-key }

Mag-sign in at buksan ang [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). Kopyahin ang **API key** na ipinapakita sa ilalim ng **Use this API key with Docker**. Ang API key na ito, hindi ang password ng account mo, ang ginagamit ng Docker container para mag-authenticate.

### 3. I-deploy gamit ang CashPilotClub { #3-deploy-with-cashpilot }

Sa web UI ng CashPilotClub, buksan ang **Catalog** at i-click ang **Add** sa row ng **Repocket**, o i-click ang **+ Add service** sa itaas na bar at piliin ito roon. Ilagay ang email ng account mo at ang API key, pagkatapos i-click ang **Deploy Repocket**. Isang version 4 UUID ang key: walong hex character, pagkatapos tatlong grupo ng apat, pagkatapos labindalawa, na pinaghihiwalay ng mga hyphen. Tinatanggihan ng CashPilotClub ang anumang iba bago nito kontakin ang worker, kaya ang password na nailagay nang mali ay hindi kailanman umaabot sa container. Hiwalay na login ang earnings collector sa **Settings → Earnings collection** gamit ang email at password ng account mo; hindi nito kino-configure ang container.

### I-recover ang container na tuloy-tuloy ang restart { #recover-a-container-that-keeps-restarting }

Ang Repocket container na sinimulan na may password, o anumang ibang maling value, sa `RP_API_KEY` ay naglo-log ng 403 na error na `Access denined.` (ganyan ang pagkakasulat ng Repocket), lumalabas, at ni-re-restart ito ng Docker. Hindi ginalaw ng pagpapalit ng image ng CashPilotClub o pag-restart ng container ang environment nito, kaya bagong container lang ang paraan para maayos ito:

1. Buksan ang Repocket sa dashboard at i-click ang **Remove**. Walang mawawala: pinapanatili ng Repocket ang iyong balanse at mga device sa panig nito.
2. I-deploy muli ang Repocket at ilagay ang API key mula sa [Bandwidth sharing page](https://app.repocket.com/dashboard/share-internet). Tinatanggihan na ngayon ng CashPilotClub ang lumang naitalang value, kaya hindi ito maibabalik ng redeploy.
3. Tingnan ang mga log ng container at ang restart count pagkalipas ng isang minuto para tiyaking kumokonekta ito.

## Configuration ng Docker { #docker-configuration }

- **Image:** `repocket/repocket`
- **Mga platform:** linux/amd64, linux/arm64

### Mga environment variable { #environment-variables }

| Variable | Label | Kailangan | Secret | Paglalarawan |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Oo | Hindi | Ang email ng Repocket account mo |
| `RP_API_KEY` | API Key (UUIDv4, hindi ang password mo) | Oo | Oo | Ang iyong Repocket API key mula sa Bandwidth sharing page ng dashboard (hindi ang password ng account mo) |
