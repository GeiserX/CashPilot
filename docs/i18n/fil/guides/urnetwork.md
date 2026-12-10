---
source_hash: b7929b6eae57
---
# URnetwork { #urnetwork }

> **Kategorya:** Pagbabahagi ng bandwidth | **Status:** Aktibo
>
> **Website:** [ur.io](https://ur.io/c?bonus=1Q3G19)
>
> <small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

## Paglalarawan { #description }

Isang decentralized VPN at bandwidth-sharing network ang URnetwork. Kumikita ka sa pamamagitan ng pagbibigay ng bandwidth bilang community provider. Nag-a-authenticate ang provider container gamit ang email at password ng account mo (ang `auth-provide` subcommand ng binary), iniimbak ang session JWT sa `urnetwork-data` volume, at sinisimulang magbigay ng bandwidth nang walang manu-manong pagkuha ng token.

## Mga tantya ng kita { #earning-estimates }

| Sukatan | Halaga |
|--------|-------|
| Buwanang saklaw | $0 - $5 (tantya) |
| Bawat | device |
| Pinakamababang payout | Walang nakasaad |
| Dalas ng payout | Bawat epoch (lingguhan), kine-claim |
| Mga paraan ng pagbabayad | Crypto (SN25α sa Bittensor) |

> Gumagana sa VPS at residential. Binabayaran sa SN25α (Bittensor subnet 25) bawat lingguhang epoch mula 2026-10-06. Sinusuportahan ang proxy mode para sa multi-IP setup.

## Mga kailangan { #requirements }

| Kailangan | Halaga |
|-------------|-------|
| Residential IP | Hindi |
| Pinakamababang bandwidth | Wala |
| Kailangan ang GPU | Hindi |
| Pinakamababang storage | Wala |
| Mga suportadong platform | Docker, Windows, Macos, Linux |

## Mga tagubilin sa pag-setup { #setup-instructions }

### 1. Gumawa ng account { #1-create-an-account }

Mag-sign up sa [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

### 2. Kunin ang iyong mga credential { #2-get-your-credentials }

Nagla-log in ang provider gamit ang karaniwang URnetwork account mo: ang email at password na ginagamit mo sa [ur.io](https://ur.io). Kailangan ng account? Mag-sign up gamit ang [ur.io](https://ur.io/c?bonus=1Q3G19). Kung ginawa mo ang account gamit ang Google o Apple sign-in, magtakda muna ng password dito: walang browser ang headless provider na magagamit para sa SSO flow.

### 3. I-deploy gamit ang CashPilotClub { #3-deploy-with-cashpilot }

Sa web UI ng CashPilotClub, buksan ang **Catalog** at i-click ang **Add** sa row ng **URnetwork**, o i-click ang **+ Add service** sa itaas na bar at piliin ito roon. Ilagay ang iyong email at password at i-click ang **Deploy URnetwork**. Nag-a-authenticate ang provider sa unang pagsisimula (`Jwt written to /root/.urnetwork/jwt` sa log nito), pinapanatili ang session sa `urnetwork-data` volume, at sinisimulang magbigay ng bandwidth.

### 4. Tumanggap ng bayad { #4-get-paid }

Binabayaran ng URnetwork ang mga provider sa SN25α, ang token ng Bittensor subnet 25. Naiipon nang walang expiration ang Settlement v2 credit.

1. Mag-sign in sa [ur.io/app/account/earnings](https://ur.io/app/account/earnings). Para sa subscription ang pay.ur.io portal, hindi para sa payout.
2. I-link ang iyong Bittensor coldkey at magbigay ng pahintulot sa payout.
3. Maghintay ng awtomatikong payout o gamitin ang **Claim now** kapag ipinapakita ng pahina na kwalipikado ka na. Sasagutin ng URnetwork ang network fee sa dalawang opsyon.

Para direktang mag-claim, gumamit ng EVM gas key na may pondong TAO. Mapupunta ang SN25α sa iyong coldkey. [URnetwork settlement API](https://ur.io/docs/api/other)

> **Na-deploy mo na ba dati ang URnetwork at hindi ito kumita kailanman?** Humingi ang mga release ng CashPilotClub bago ang ayos na ito ng variable na `UR_AUTH_TOKEN` na hindi kailanman binasa ng provider binary, kaya tumakbo lang ang container nang walang authentication (issue #344). I-upgrade ang CashPilotClub, pagkatapos ay i-**Deploy** muli ang URnetwork mula sa katalogo gamit ang iyong email at password.

## Configuration ng Docker { #docker-configuration }

- **Image:** `bringyour/community-provider:g4-latest` (ang release channel na tinatawag ng [provider docs](https://docs.ur.io/provider) na pinakamatatag)
- **Mga platform:** linux/amd64, linux/arm64

### Mga environment variable { #environment-variables }

| Variable | Label | Kailangan | Secret | Paglalarawan |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Oo | Hindi | Ang email ng URnetwork account mo (login sa ur.io) |
| `UR_PASSWORD` | Password | Oo | Oo | Ang password ng URnetwork account mo (walang space); ginagamit ng `auth-provide`, nananatili ang session sa volume |
