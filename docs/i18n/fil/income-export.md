---
source_hash: 8dce62a2140c
---
# Export ng kita para sa buwis { #income-export-for-taxes }

Buksan ang **Payouts** (Mga payout), hanapin ang **Income for taxes** (Kita para sa buwis), at pumili ng saklaw ng petsa, currency at format. Tumatakbo ang **This year** (Ngayong taon) hanggang ngayong araw, at sakop ng **Last year** (Nakaraang taon) ang nakaraang taon sa kalendaryo. Iwanang blangko ang mga petsa para i-export ang available na history hanggang ngayong araw. Gumagamit ang CashPilot ng mga petsang UTC at isinasama nito ang dalawang dulo ng saklaw.

May tatlong pagpipilian ang **Format**:

- **CashPilot CSV (all rows).** Bawat earned, accrued at payout na row, kasama ang mga column sa ibaba.
- **Koinly universal: payouts (cash basis).** Isang file na ini-import ng Koinly nang walang binabago. May isang row ito bawat kumpirmadong payout. Tingnan ang [File para sa Koinly](#koinly-file).
- **Koinly universal: earnings (accrual basis).** Parehong format ng Koinly, kung saan pinagsasama ang earned at accrued na kita bawat tapos nang buwan sa UTC.

Hindi payo sa buwis ang export na ito. Itinatala nito ang nakita ng CashPilot. Ang mga patakaran sa buwis kung saan ka naghahain ang nagpapasya kung ano ang dapat mong iulat at kailan.

Binubura ng CashPilot ang mga reading ng kita 400 araw pagkatapos itong maitala. Itinatago nito ang huling mas lumang reading ng bawat serbisyo, para masukat nito ang susunod na pagtaas. Ginagamit ng CSV ang natitirang history, kaya maaaring bahagi lang ng earned o accrued na kita nito ang laman ng isang nakaraang taon.

## Ang taunang paalala { #the-yearly-reminder }

Mula 1 Disyembre hanggang 31 Enero, pinapaalalahanan ng CashPilot ang mga may-ari na i-download ang export. Lumalabas ang paalala sa bell ng dashboard, kasama ang mga link sa export at sa pahinang ito. Matatanggap ito ng mga channel ng notification mo nang isang beses sa Disyembre at isang beses sa Enero, sa labas ng quiet hours na itinakda sa **Settings** > **Mga notification**. Ang default na quiet hours ay mula 21:00 hanggang 09:00. Lumalabas lang ang paalala kung may reading na higit sa zero o may kumpirmadong payout ang CashPilot para sa taong iyon.

- **Sa Disyembre**, sinasabi nitong malapit nang magsara ang taon. Taon sa kalendaryo ang binubuwisan ng karamihan ng mga bansa, kasama ang Spain.
- **Sa Enero**, kumpleto na ang taon. Ito rin ang huling buwan na naririto pa ang buong taon: binubura ang mga reading pagkatapos ng 400 araw, kaya nagsisimulang mawala ang mga unang araw ng taon sa unang bahagi ng Pebrero. Kadalasang mas huli ang paghahain, halimbawa Abril hanggang Hunyo sa Spain, kaya i-download ang taon sa Enero at itago ang file.

Ang **Dismiss** (Balewalain) sa Disyembre ay nagtatago rito hanggang 1 Enero, kung kailan lalabas itong muli nang isang beses para sa kumpletong taon. Ang **Dismiss** sa Enero ay nagtatago rito hanggang sa susunod na Disyembre.

## Pumili ng accounting basis { #choose-an-accounting-basis }

- **Cash basis.** Gamitin ang mga payout row. Itinatala ng mga ito ang perang ibinayad ng serbisyo. Ang mga kumpirmadong payout lang ang isinasama ng CashPilot.
- **Accrual basis.** Gamitin ang mga earned at accrued na row. Ipinapakita ng mga earned row ang credit na maaari mong i-withdraw ayon sa terms ng serbisyo. Ipinapakita ng mga accrued row ang hindi pa nababayarang credit sa pool na maaaring hindi kailanman bayaran ng pool.

Gumamit ng iisang basis para sa parehong kita. Ang pagdaragdag ng mga payout row sa mga earned at accrued na row ay maaaring magbilang sa parehong pera nang dalawang beses. Alamin kung aling basis ang angkop sa iyong paghahain.

## Mga column ng CSV { #csv-columns }

| Column | Ibig sabihin |
|---|---|
| date | Araw (UTC) ng mas huling reading o ng payout. Ginagamit ng payout ang petsang inilagay mo o ang araw na natukoy ito ng CashPilot. |
| period_start | Araw (UTC) ng naunang reading para sa serbisyo at pinagmulang ito. Blangko para sa mga payout. Kapag may puwang sa pagitan ng mga reading, sakop ng halaga ang buong pagitan. |
| kind | earned, accrued o payout. |
| service | ID ng serbisyo sa CashPilot. |
| coin | Code ng currency o token ayon sa pagkakatala ng CashPilot. |
| amount | Halaga sa currency o token na iyon. |
| usd_rate | Bilang ng US dollar bawat unit ng coin. |
| usd_value | Halagang tinaya sa US dollar. |
| local_currency | Fiat currency na pinili mo para sa export. |
| local_rate | Mga unit ng napili mong currency bawat US dollar. |
| local_value | Halagang tinaya sa napili mong currency. |
| method | Paraan ng payout, kung naitala. |

Ang blangkong pagtaya ay nangangahulugang hindi available ang rate. Nandoon pa rin ang katutubong halaga. Nilalaktawan ng CashPilot ang mga panloob na puntos gaya ng Grass points sa mga reading ng kita. Ang unang reading bawat pinagmulan ang nagbibigay ng panimulang balanse. Itinatala ng mga sumunod na row ang mga pagtaas, kaya maaaring magsimula ang CSV pagkatapos ng pinakalumang reading sa napiling saklaw.

Kung higit sa isang pinagmulan ang bumabasa sa iisang account, maaaring bilangin ng CSV ang kitang iyon nang higit sa isang beses.

Nagmumula ang USD rate sa mas huling reading o sa talaan ng payout. Kapag pinupunan ng CashPilot ang presyo ng isang reading, ginagamit nito ang presyo ng CoinGecko sa 00:00 UTC ng araw na iyon. Ginagamit ng CashPilot ang pinakabagong reference rate ng ECB sa araw ng row o bago nito para i-convert ang USD sa napili mong currency. Sakop nito ang mga weekend, holiday at mga araw na hindi pa nailalathala ng ECB ang rate nito. [Araw-araw na rate ng Frankfurter](https://frankfurter.dev/v1/)

Inililista ng Frankfurter ang mga currency na ito para sa export. [Mga suportadong currency](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR at ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD at ZAR.

Piliin ang USD kung wala sa listahang iyon ang iyong currency o kung hindi available ang Frankfurter.

## File para sa Koinly { #koinly-file }

Ginagamit ng dalawang format ng Koinly ang Universal template ng Koinly. Binabasa ng Koinly ang mga column ayon sa pangalan. [Universal template ng Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

Gawa-gawang halaga ang ginagamit ng halimbawa.

| Column | Ang isinusulat ng CashPilot |
|---|---|
| Date | Oras sa UTC bilang YYYY-MM-DD HH:mm:ss. Pinapanatili ng payout ang naitalang oras nito. Ang payout na manu-mano mong inilagay ay may 12:00:00. Ginagamit ng buwanang row ng kita ang huling araw ng buwan nito sa 00:00:00. |
| Sent Amount, Sent Currency | Blangko. Deposito ang kita, kaya ang panig na Received lang ang may laman. |
| Received Amount, Received Currency | Ang halaga, at ang coin ayon sa pagkakatala ng CashPilot. |
| Fee Amount, Fee Currency | Blangko. Hindi nagtatala ng mga fee ang CashPilot. |
| Net Worth Amount, Net Worth Currency | Ang value sa currency na pinili mo. Kung wala ang rate na iyon, nasa USD ang value. Parehong blangko ang mga ito kapag walang presyo ang coin, at gagamitin ng Koinly ang sarili nitong presyo. May value lang ang buwanang row kapag bawat reading dito ay may value sa parehong currency. |
| Tag | mining para sa mga serbisyong mining, reward para sa mga serbisyong DePIN, at other income para sa mga serbisyong bandwidth, storage at compute. Binibilang ng Koinly ang tatlong ito bilang kita. |
| Description | CashPilot, ang ID ng serbisyo, at ang paraan ng payout o ang buwang sakop ng row, mula sa una hanggang sa huling araw nito. |
| TxHash | Blangko. Hindi nagtatala ng mga transaction hash ang CashPilot. |

Pinepresyuhan ng Koinly ang tax report ayon sa bilang ng mga transaksyon sa isang tax year: hanggang 100, 1,000, 3,000 o 10,000. [Mga tax plan ng Koinly](https://support.koinly.io/en/articles/9856841-tax-plans) Dumarating ang mga reading ng kita nang mga isang beses sa isang araw para sa bawat serbisyo, kaya kung isang row bawat reading, aabot sa mga 3,650 row sa isang taon ang 10 serbisyo. Dahil dito, may isang row ang accrual file para sa bawat buwan, serbisyo, coin at kind: mga 120 row sa isang taon para sa 10 serbisyo. Nakukuha ng bawat reading ang value ng sarili nitong araw bago ito idagdag ng CashPilot sa buwan. Kapag may value ang bawat reading, pareho kung gayon ang kabuuang value ng buwan sa nasa CashPilot CSV. Ang kapalit ay ang petsa: nakikita ng Koinly na dumating ang mga coin sa huling araw ng buwan. Gamitin ang CashPilot CSV kung kailangan mong iulat ang bawat natanggap sa sarili nitong araw.

Buo at tapos nang mga buwan sa UTC lang ang laman ng accrual file, kaya karaniwang hindi nagbabago ang row ng isang buwan pagkatapos mo itong i-import:

- Inaayon ang saklaw sa mga gilid ng buwan. Iniuurong ang simula sa ika-1 ng buwan nito, at iniuusad ang dulo sa huling araw ng buwan nito.
- Hindi isinasama ang kasalukuyang buwan hangga't hindi ito natatapos, dahil nagbabago pa ang reading ngayong araw. Mag-export ulit pagkatapos ng buwan para maidagdag ito.
- Hindi rin isinasama ang isang buwan kung maaaring alisin ng pagbura pagkatapos ng 400 araw ang isa sa mga reading nito. Ipinapakita ng **Income for taxes** kung aling mga buwan ang laman ng file bago mo ito i-download.
- Inuulit ng mas huling export ang petsa, coin at halaga ng bawat row, kaya nilalaktawan ito ng Koinly bilang duplicate. [Duplicate detection ng Koinly](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Maaaring magkaroon ng value sa ibang pagkakataon ang blangkong Net Worth, kapag pinunan ng CashPilot ang nawawalang presyo. Pinapanatili ng Koinly ang row na una mong in-import.
- Maaari pa ring magbago ang isang tapos nang buwan. Kapag ipinares mo ang CashPilot Desktop, nagpapadala ito ng mga naunang reading, at maaaring punan ng CashPilot ang nawawalang presyo sa ibang pagkakataon. Pagkatapos mong magpares ng client, o kapag iba ang kabuuan ng isang buwan sa Koinly, i-download muna ang bagong export at tiyaking naglalaman pa rin ito ng buwang iyon (hindi isinasama ang mas lumang mga buwan na lampas na sa retention). Pagkatapos, permanenteng burahin sa Koinly ang mga CashPilot row ng buwang iyon bago mo i-import ang bagong file. Ang karaniwang pagbura ay nag-eekis lang ng row. Lalaktawan noon ng Koinly ang parehong row sa bagong file bilang duplicate, at mawawala ang kitang iyon. [Koinly: pagbura at permanenteng pagbura ng mga transaksyon](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Kung walang tapos nang buwan sa saklaw, tinatanggihan ng CashPilot ang export at sinasabi kung bakit.

May isang row ang cash file para sa bawat kumpirmadong payout. Karaniwang mas kaunti nang malaki ang mga payout kaysa sa mga reading, kaya pinakamababa ang bilang ng transaksyon sa cash basis. Gamitin ito kung pinapayagan ng iyong paghahain.

Kung muli kang gagawa ng payout na na-import mo na at permanenteng nabura ang row nito sa Koinly, i-import muli ang payout mula sa bagong export. Kung naroon pa ang row, ihambing ang buong mga row, kasama ang Description at Tag. Kung magkapareho ang mga ito, panatilihin o i-restore ang orihinal. Kung magkaiba, tiyaking kasama ang kapalit sa bagong export. Pagkatapos, permanenteng burahin ang lumang row sa Koinly bago i-import ang kapalit. Maaaring maharang pa rin ng ordinaryong pagbura ang pag-import ng kapalit kung valuation lang ang nagbago.

Iisang accounting basis ang ginagamit ng bawat Koinly file. Mga payout ang laman ng cash file, at mga kinita ang laman ng accrual file. Huwag i-import ang parehong file sa iisang Koinly account. Kung iisang provider account ang binabasa ng maraming source, suriin kung may kitang nabilang nang dalawang beses sa accrual file.

Bago i-import ang cash file, gamitin ang service ID sa column na Description upang hanapin ang mga payout sa mga wallet na sini-sync na ng Koinly. Itugma ang bawat payout sa sarili nitong na-sync na deposito. Ihambing ang petsa at oras sa UTC, coin at halaga. Kung hindi tiyak ang tugma, ipinapakita ito ng Koinly bilang transfer o iba ang halagang nadeposito, panatilihin ang CSV row at suriin ang mga tala bago mag-import.

Kung may Net Worth Amount sa CSV para sa katugmang payout, ihambing ang halagang iyon at ang currency nito sa worth ng na-sync na deposito. Kung iba o walang worth ang deposito at gusto mong gamitin ang valuation sa CSV, itakda ang worth ng buong deposito sa kabuuang halagang nasa CSV gamit ang currency na nakalagay roon. [Magtakda ng worth sa Koinly](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Bago alisin ang katugmang row sa CSV, lagyan ng tag ang na-sync na deposito sa Koinly at tiyaking lumalabas ito bilang kita. Pagkatapos, alisin lang ang mga katugmang row sa CSV. Kung na-import mo na ang payout sa Koinly, burahin doon ang dobleng CashPilot row.

Maaaring tanggihan ng Koinly ang tag sa fiat na deposito, gaya ng USD payout sa PayPal. Hindi na nito bibilangin ang row na iyon bilang kita. Tingnan ang income report ng Koinly, at kunin ang fiat na kita mula sa CashPilot CSV kung hindi ito isinama ng Koinly.

I-import ang file sa isang Koinly wallet bilang custom CSV file. Wala ka pang Koinly account? Maaari kang mag-sign up sa pamamagitan ng [referral link](https://koinly.io/?via=FFF185D5) ng CashPilot (wala itong gastos sa iyo; binabayaran ng Koinly ang proyekto ng komisyon sa mga bayad na plan) o dumiretso sa [koinly.io](https://koinly.io).

## Pag-import sa ibang tool { #import-into-another-tool }

I-convert ang CSV sa format ng tool bago mag-import. Piliin muna ang mga row para sa iyong accounting basis. Laktawan ang mga payout row para sa wallet na sini-sync na ng tool.

### rotki { #rotki }

Gamitin ang Generic Events na may ganitong mga header.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Itakda ang Type sa Income at ang Location sa external. Tinatanggap din ng rotki ang Deposit, Withdrawal, Loss, Spend at Staking kapag inilalarawan ng mga uring iyon ang isang event. I-map ang coin sa Currency, ang amount sa Amount at ang service sa Description. Gamitin ang asset identifier ng rotki kung saan iba ito sa code ng coin. I-convert ang date sa UTC Unix timestamp sa milliseconds. Iwanang blangko ang dalawang field ng fee. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

Pumili ng format ng Koinly sa **Format**. Tingnan ang [File para sa Koinly](#koinly-file). Kung gusto mong i-map nang manu-mano ang CashPilot CSV, gamitin ang mga kinakailangang column ng Universal template.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

I-format ang Date bilang YYYY-MM-DD HH:mm:ss sa UTC. Itakda ang Received Amount mula sa amount at ang Received Currency mula sa coin. Iwanang blangko ang dalawang field na Sent. Para sa mga alam na value, i-map ang local_value at local_currency sa opsyonal na Net Worth Amount at Net Worth Currency. Gamitin ang column na Tag para sa mining o reward kung saan angkop. Opsyonal ang Description at TxHash. [Universal template ng Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

Wala ka pang Koinly account? Maaari kang mag-sign up sa pamamagitan ng [referral link](https://koinly.io/?via=FFF185D5) ng CashPilot (wala itong gastos sa iyo; binabayaran ng Koinly ang proyekto ng komisyon sa mga bayad na plan) o dumiretso sa [koinly.io](https://koinly.io).

### CoinTracking { #cointracking }

I-convert ang mga income row sa regular na CSV format ng CoinTracking. Kailangan ng Custom Importer ang mga field ng trade sa magkabilang panig, at ang income row ay may buy side lang. [Mga kinakailangan ng CoinTracking Custom Importer](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Itakda ang Type sa Income o Mining ayon sa angkop. I-map ang amount sa Buy Amount, ang coin sa Buy Currency at ang service sa Comment. Iwanang blangko ang mga field na Sell. I-format ang Date bilang DD.MM.YYYY HH:MM:SS. Ang araw (UTC) ang ibinibigay ng export, kaya gamitin ang 00:00:00 para sa oras. Gamitin ang mga label ng type para sa wika ng iyong account. [Regular na CSV format ng CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

Wala ka pang CoinTracking account? Binibigyan ka ng signup link na ito ng 10% diskwento sa bawat bayad na plan: https://cointracking.info?ref=G962413. Referral link ito. Binabayaran ng CoinTracking ang proyektong CashPilot ng 20% ng ibinabayad mo, at hindi ka nito pinagbabayad nang mas malaki.
