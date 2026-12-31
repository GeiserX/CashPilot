---
source_hash: 4eb0eb15c543
---
# Mga on-chain na balanse ng payout { #on-chain-payout-balances }

Buksan ang **Payouts** (Mga payout) para makita ang balanse sa isang pampublikong payout address. Gumagamit ang Bitcoin ng
[mempool.space](https://mempool.space/docs/api/rest) at gumagamit ang Kaspa ng
[api.kaspa.org](https://api.kaspa.org/docs). Gumagamit ang Ethereum, Polygon at Solana ng mga
pampublikong RPC node. Kayang basahin ng CashPilotClub ang mga address na ito nang walang key.

| Ang nakikita mo | Ang ibig sabihin |
|---|---|
| Isang halaga | Nag-ulat ang explorer ng balanse. Lumalabas na zero ang iniulat na zero. Itapat ang cursor sa halaga para makita ang pinagmulan. |
| **Pending** (Nakabinbin) | Sa Bitcoin, may nakikitang hindi pa kumpirmadong pagbabago ang explorer. Ang plus ay nangangahulugang may paparating na pondo. Ang minus ay nangangahulugang ginagastos ang pondo. Hiwalay na ipinapakita ang kumpirmadong halaga. |
| **Could not check** (Hindi matingnan) | Hindi sumagot ang explorer o nagpadala ito ng data na hindi mabasa ng CashPilotClub. |
| **Address not valid** (Hindi valid ang address) | Pumalya ang address sa pagsusuri ng format. Nilaktawan ng CashPilotClub ang request. |
| **Private chain** (Pribadong chain) | Kailangan ng iyong private view key para mabasa ang balanse ng Monero. Tingnan ang balanse sa iyong wallet. Hindi kailanman hihingin sa iyo ng CashPilotClub ang key na ito. |
| Isang gitling | Walang address o reader para sa row na ito, o naka-off ang lookup. Kapag isang setting ang nag-off sa lookup, itapat ang cursor sa gitling para makita kung alin. |

Isang balanse lang ang iniuulat ng pampublikong endpoint ng Kaspa. Wala itong ibinibigay na hiwalay na pending
na halaga.

Ipinapakita ng on-chain column ang balanse sa address sa mismong sandaling ito. Maaari itong may kasamang
mga transfer mula sa ibang pinagmulan. Ipinapakita ng unpaid balance ng pool kung ano pa ang hawak ng pool
para sa iyo. Hindi lumalabas sa on-chain na balanse ang OCEAN payout sa pamamagitan ng Lightning. Hindi rin
masasabi ng balanse kung aling mga transfer ang nagmula sa iyong pool.

## Ano ang dumating sa address { #what-arrived-at-the-address }

Sa ilalim ng balanse, sinasabi rin ng bawat row kung may anumang dumating na kailanman sa
address. Walang pinatutunayan ang mababang balanse: ganoon talaga ang itsura kapag inililipat mo ang iyong pera.
Kaya binabasa ng CashPilotClub ang mga papasok na transfer sa halip. Inilalarawan nito ang address.
Sa iisang kaso lang lumalampas pa rito ang pahina at sinasabing mukhang atrasado ang isang payout (tingnan
sa ibaba).

| Ang nakikita mo | Ang ibig sabihin |
|---|---|
| **Transfers have arrived** (May mga dumating na transfer) | Hindi bababa sa isang transfer na may halaga ang nakarating sa address. Hindi nito ipinapakita kung sino ang nagpadala nito o kung magkano ang halaga nito. |
| **Nothing received yet** (Wala pang natatanggap) | Inilista ng explorer ang buong history ng address at wala kailanmang pumasok. Normal iyon bago maabot ng isang serbisyo ang iyong payout threshold, o para sa serbisyong nagbabayad lang kapag humiling ka. |
| **Receipts not checked** (Hindi natingnan ang mga natanggap) | Pumalya ang explorer, mas mahaba sa isang pahina ang history, hindi pa kumpirmado ang isang bayad, o walang explorer na makakasagot para sa chain na ito. Itapat ang cursor para makita kung bakit. |

Sumasagot ang Bitcoin nang walang key. Kailangan ng Ethereum at Polygon ang sarili mong
[Etherscan API key](https://etherscan.io/apis) sa `CASHPILOT_ETHERSCAN_API_KEY`,
dahil hindi kayang ilista ng mga pampublikong RPC node ang mga transfer. Walang kasamang shared key ang CashPilotClub.
Makikita noon ng Etherscan kung aling mga address ang tinitingnan mo, na naka-link sa iyong account.

Sa Ethereum at Polygon, binabasa ng CashPilotClub ang bawat listahang iniingatan ng Etherscan para sa
address: mga token transfer (ERC-20, ERC-721 at ERC-1155), mga karaniwan at internal na
transaksyon, mga block reward at, sa Ethereum, mga uncle reward at mga validator
withdrawal. Hindi binibilang ang transfer mula sa address papunta sa sarili nito. May isang credit
na walang explorer na naglilista: maaaring magbigay ang isang token contract ng mga token sa isang address habang
ginagawa pa ang contract, nang walang record ng transfer. Walang serbisyong nagbabayad sa ganoong paraan.

Ipinapakita lang ng Kaspa ang "Transfers have arrived" (May mga dumating na transfer), kapag may hawak na balanse ang address:
hindi mapagkakatiwalaan ang pampublikong explorer nito na ilista ang buong history ng isang address.
Nananatiling hindi natitingnan ang Solana: napupunta ang token payout sa isang hiwalay na token account na
hindi inililista ng sariling history ng address.

Ino-off din ng walang lamang `CASHPILOT_ONCHAIN_URL_<CHAIN>` ang pagsusuring ito para sa chain na
iyon.

### Kapag mukhang atrasado ang isang payout { #when-a-payout-looks-overdue }

Maaari ring sabihin ng isang row ang **payout looks overdue** (Mukhang atrasado ang payout). Ipinapakita lang ito ng CashPilotClub kapag totoo ang lahat ng
apat na ito:

- Kusang nagbabayad ang serbisyo kapag lumampas ang iyong balanse sa isang minimum, at hindi mo
  mababago ang minimum na iyon. Sa ngayon, OCEAN lang ang ganitong serbisyo. Hindi kailanman nagpapakita ng babalang ito ang pool na ikaw
  ang pumipili ng sarili mong threshold: maaaring manatili ang balanse nito sa itaas ng
  minimum ng katalogo habang walang dapat bayaran.
- Wala kailanmang dumating sa payout address, at inilista ng explorer ang buong
  history nito.
- Sumasaklaw ang mga kuwalipikadong reading sa hindi bababa sa 7 araw sa kalendaryo (UTC), sinusukat mula sa
  petsa ng unang reading hanggang sa petsa ng pinakabagong reading. Nasa itaas ng minimum na iyon ang pinakamababang balanseng
  nabasa ng CashPilotClub sa bawat petsa. Nangangailangan iyon ng hindi bababa sa
  8 magkakasunod na pang-araw-araw na reading. Hindi binibilang ang araw na eksaktong nasa minimum.
  Dapat mula ngayong araw o kahapon ang pinakabagong reading.
- Lumaki ang balanse sa mga araw na iyon. Walang ipinapakitang bagong kita ang balanseng nananatili lang kung nasaan ito,
  kaya hindi masasabi ng CashPilotClub kung may dapat nang bayarang payout.

Nagbibilang pabalik ang CashPilotClub mula sa pinakabagong reading. Tinatapos ang bilang ng araw na walang reading,
reading para sa ibang address, reading sa ibang currency, o pagbaba ng balanse,
at walang halaga ang anumang bago ang puntong iyon. Lumalaki lang ang balanse
hanggang may perang lumabas, kaya pagkatapos ng pagbaba ay nagsisimula ulit ang linggo. Ang sariling mga reading lang ng server na ito ang binibilang:
hindi binibilang ang mga balanseng in-import mula sa mga worker. Hindi rin binibilang ang mga reading mula bago naitala ng CashPilotClub
ang address at ang pinakamababang balanse ng araw, kaya lalabas lang ang babala
pagkatapos ng isang linggo ng mga bagong reading. Ganoon din pagkatapos mong magpatakbo ng
mas lumang CashPilotClub sa parehong data at saka mag-upgrade ulit: hindi iniingatan ng mas lumang bersyon
ang mga record na ito, kaya kinakalimutan ito ng CashPilotClub at sinisimulan ulit ang linggo.

Bago mismo ipakita ang babala, nagtatanong ulit ang CashPilotClub sa explorer at nilalaktawan
ang cache nito. Agad na inaalis ang babala ng payout na dumating ilang minuto pa lang ang nakalipas,
at ipinapakita ng row ang mas bagong sagot na iyon. Kung may bagong reading na dumating habang sumasagot
ang explorer, inaalis ng CashPilotClub ang babala hanggang sa susunod na pagsusuri. Kung hindi
ma-refresh ng pahina ang mga natanggap, ibinababa nito ang anumang babala hanggang may pagsusuring magtagumpay.

Hindi naaangkop ang babala kung may custom na kasunduan ka sa payout sa
serbisyo, o kung nagbabayad ito sa iyo sa pamamagitan ng Lightning: wala sa dalawa ang nakikita ng explorer. Kung hindi,
nangangahulugan itong mukhang dapat nang bayaran ang isang payout at hindi pa ito dumarating. Tingnan ang dashboard ng serbisyo.

## Piliin kung saan pupunta ang lookup { #choose-where-the-lookup-goes }

Ibinabahagi ng bawat lookup sa explorer ang iyong pampublikong payout address at ang IP ng server ng UI.
Kayang pag-ugnayin ng explorer ang mga address na tinitingnan mo mula sa parehong IP.

Itakda ang base URL sa environment ng container ng UI kung nagpapatakbo ka ng sarili mong node.
Huwag itakda ang variable para gamitin ang default. Itakda ito sa walang lamang value para i-off
ang lookup para sa chain na iyon.

Halimbawa, maaaring maglaman ang isang Compose override para sa serbisyo ng UI ng:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Gamitin ang base URL ng Esplora o Kaspa API kapag kino-configure ang Bitcoin o Kaspa.
Ibinibigay rin ng endpoint ng Bitcoin ang network difficulty at block rewards para sa
[inaasahang kita](fleet.md#running-costs) ng isang Bitcoin pool. Kailangan ng pagbasang iyon ang isang
mempool backend (ang `/v1/mining` API nito); ang purong Esplora server ay sumasagot lang sa
lookup ng balanse, at walang ipinapakitang inaasahang halaga ang row ng pool.
Para sa Ethereum, Polygon at Solana, itakda ang katumbas na mga variable na
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` o
`CASHPILOT_ONCHAIN_URL_SOLANA` sa RPC URL ng isang node. Gumamit ng HTTP o HTTPS URL
na walang credential, query string o fragment. Ilapat ang pagbabago sa pamamagitan ng
paggawang muli ng container ng UI gamit ang bagong environment.
