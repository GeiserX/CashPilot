# Income export for taxes

Open **Payouts**, find **Income for taxes**, and select a date range, a currency and a format. **This year** runs through today, and **Last year** covers the previous calendar year. Leave the dates blank to export the available history through today. CashPilot uses UTC dates and includes both ends of the range.

**Format** has three choices:

- **CashPilot CSV (all rows).** Every earned, accrued and payout row, with the columns below.
- **Koinly universal: payouts (cash basis).** A file that Koinly imports as it is. It has one row per confirmed payout. See [Koinly file](#koinly-file).
- **Koinly universal: earnings (accrual basis).** The same Koinly format, with earned and accrued income summed per finished UTC month.

This export is not tax advice. It records what CashPilot saw. The tax rules where you file decide what you must report and when.

CashPilot deletes earnings readings 400 days after recording them. It keeps each service's last older reading, so it can measure the next increase. The CSV uses the history that remains, so a past year can contain only part of its earned or accrued income.

## The yearly reminder

From 1 December to 31 January, CashPilot reminds owners to download the
export. It shows in the dashboard bell, with a link to the export and to this
page. Your notification channels get it once in December and once in January,
outside the quiet hours set in **Settings** > **Notifications**. The default
quiet hours are 21:00 to 09:00. The reminder appears only if CashPilot has a
reading above zero or a confirmed payout for that year.

- **In December** it says the year is about to close. Most countries tax the
  calendar year, Spain among them.
- **In January** the year is complete. It is also the last month the whole
  year is still here: readings are deleted after 400 days, so the first days of
  the year start to go in early February. Filing often comes later, for
  example April to June in Spain, so download the year in January and keep the
  file.

**Dismiss** in December hides it until 1 January, when it shows once more for
the complete year. **Dismiss** in January hides it until next December.

## Choose an accounting basis

- **Cash basis.** Use payout rows. They record money that the service paid out. CashPilot includes only confirmed payouts.
- **Accrual basis.** Use earned and accrued rows. Earned rows show credit that you can withdraw on the service's terms. Accrued rows show unpaid pool credit that the pool may never pay.

Use one basis for the same income. Adding payout rows to the earned and accrued rows can count the same money twice. Check which basis applies to your filing.

## CSV columns

| Column | Meaning |
|---|---|
| date | UTC day of the later reading or the payout. A payout uses the date you entered or the day CashPilot detected it. |
| period_start | UTC day of the previous reading for this service and source. Blank for payouts. A gap between readings means the amount covers the whole interval. |
| kind | earned, accrued or payout. |
| service | CashPilot service ID. |
| coin | Currency or token code as recorded by CashPilot. |
| amount | Amount in that currency or token. |
| usd_rate | Number of US dollars per unit of coin. |
| usd_value | Amount valued in US dollars. |
| local_currency | Fiat currency you selected for the export. |
| local_rate | Units of your selected currency per US dollar. |
| local_value | Amount valued in your selected currency. |
| method | Payout method, if recorded. |

A blank valuation means the rate was unavailable. The native amount is still present. CashPilot skips internal points such as Grass points in earnings readings. The first reading per source provides an opening balance. Later rows record increases, so the CSV can begin after the oldest reading in the selected range.

If more than one source reads the same account, the CSV can count that income more than once.

The USD rate comes from the later reading or from the payout record. When CashPilot backfills a reading's price, it uses CoinGecko's price at 00:00 UTC for that day. CashPilot uses the most recent ECB reference rate on or before the row's day to convert USD to your selected currency. This covers weekends, holidays and days when the ECB has yet to publish its rate. [Frankfurter daily rates](https://frankfurter.dev/v1/)

Frankfurter lists these currencies for the export. [Supported currencies](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR and ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD and ZAR.

Choose USD if your currency is outside that list or Frankfurter is unavailable.

## Koinly file

The two Koinly formats use Koinly's Universal template. Koinly reads the columns by name. [Koinly Universal template](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

The example uses invented amounts.

| Column | What CashPilot writes |
|---|---|
| Date | UTC time as YYYY-MM-DD HH:mm:ss. A payout keeps its recorded time. A payout that you entered by hand reads 12:00:00. A monthly earnings row uses the last day of its month at 00:00:00. |
| Sent Amount, Sent Currency | Blank. Income is a deposit, so only the Received side is filled. |
| Received Amount, Received Currency | The amount, and the coin as CashPilot recorded it. |
| Fee Amount, Fee Currency | Blank. CashPilot does not record fees. |
| Net Worth Amount, Net Worth Currency | The value in the currency you selected. If that rate is missing, the value is in USD. Both are blank when the coin had no price, and Koinly then uses its own price. A monthly row has a value only when every reading in it has a value in the same currency. |
| Tag | mining for mining services, reward for DePIN services, and other income for bandwidth, storage and compute services. Koinly counts all three as income. |
| Description | CashPilot, the service ID, and the payout method or the month that the row covers, from its first to its last day. |
| TxHash | Blank. CashPilot does not record transaction hashes. |

Koinly prices a tax report by the number of transactions in a tax year: up to 100, 1,000, 3,000 or 10,000. [Koinly tax plans](https://support.koinly.io/en/articles/9856841-tax-plans) Earnings readings arrive about once a day for each service, so one row per reading puts 10 services at about 3,650 rows a year. For this reason, the accrual file has one row for each month, service, coin and kind: about 120 rows a year for 10 services. Each reading gets the value of its own day before CashPilot adds it to the month. When every reading has a value, the month's total value is therefore the same as in the CashPilot CSV. The cost is the date: Koinly sees the coins arrive on the last day of the month. Use the CashPilot CSV if you must report each receipt on its own day.

The accrual file holds whole, finished UTC months only, so a month row normally stays the same after you import it:

- The range snaps to month edges. The start moves back to the 1st of its month, and the end moves forward to the last day of its month.
- The current month is left out until it ends, because today's reading still changes. Export again after the month ends to add it.
- A month is also left out if the 400-day deletion can remove one of its readings. **Income for taxes** shows which months the file holds before you download it.
- A later export repeats each row's date, coin and amount, so Koinly skips it as a duplicate. [Koinly duplicate detection](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) A blank Net Worth can get a value later, when CashPilot fills a missing price. Koinly keeps the row that you imported first.
- A finished month can still change. When you pair CashPilot Desktop, it sends earlier readings, and CashPilot can fill a missing price later. After you pair a client, or when a month's total differs from Koinly, download the new export first and confirm it still contains that month (older months past retention are left out). Then permanently delete that month's CashPilot rows in Koinly before you import the new file. A normal delete only crosses a row out. Koinly then skips the same row in the new file as a duplicate, and that income is missing. [Koinly: deleting and permanently deleting transactions](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

If the range holds no finished month, CashPilot refuses the export and says why.

The cash file has one row for each confirmed payout. Payouts are usually far fewer than readings, so the cash basis keeps the transaction count lowest. Use it if your filing allows it.

If you recreate a payout you already imported and its Koinly row was permanently deleted, import the payout again from the new export. Otherwise, compare the full rows, including Description and Tag. If they match, keep or restore the original. If they differ, confirm the replacement is in the new export. Then permanently delete the old Koinly row before importing the replacement. An ordinary delete can still block a replacement that changes only the valuation.

Each Koinly file uses one accounting basis. The cash file contains payouts, and the accrual file contains earnings. Do not import both files into the same Koinly account. If several sources read the same provider account, check the accrual file for double-counted income.

Before importing the cash file, use the service ID in the Description column to find payouts whose receiving wallet Koinly already syncs. Match each payout to a distinct synced deposit. Compare the date and time in UTC, the coin, and the amount. If the match is uncertain, Koinly shows a transfer, or the deposited amount differs, keep the CSV row and reconcile the records before importing.

If a matched payout has a Net Worth Amount in the CSV, compare that amount and currency with the synced deposit's worth. If the deposit's worth differs or is missing and you want to use the CSV valuation, enter the total worth of the deposit in the currency shown in the CSV. [Set the worth in Koinly](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Before removing a matched row from the CSV, tag the synced deposit in Koinly and check that it appears as income. Then remove only the matched rows from the CSV. If you already imported that payout into Koinly, delete the duplicate CashPilot row there.

Koinly may refuse a tag on a fiat deposit, such as a USD payout to PayPal. It then does not count that row as income. Check Koinly's income report, and take fiat income from the CashPilot CSV if Koinly leaves it out.

Import the file into a Koinly wallet as a custom CSV file. No Koinly account yet? You can sign up through the CashPilot [referral link](https://koinly.io/?via=FFF185D5) (it costs you nothing; Koinly pays the project a commission on paid plans) or go directly to [koinly.io](https://koinly.io).

## Import into another tool

Convert the CSV to the tool's format before importing. Choose the rows for your accounting basis first. Skip payout rows for a wallet the tool already syncs.

### rotki

Use Generic Events with these headers.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Set Type to Income and Location to external. rotki also accepts Deposit, Withdrawal, Loss, Spend and Staking when those types describe an event. Map coin to Currency, amount to Amount and service to Description. Use rotki's asset identifier where it differs from the coin code. Convert date to a UTC Unix timestamp in milliseconds. Leave both fee fields blank. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly

Choose a Koinly format in **Format**. See [Koinly file](#koinly-file). To map the CashPilot CSV by hand instead, use the Universal template's required columns.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Format Date as YYYY-MM-DD HH:mm:ss in UTC. Set Received Amount from amount and Received Currency from coin. Leave both Sent fields blank. For known values, map local_value and local_currency to the optional Net Worth Amount and Net Worth Currency. Use the Tag column for mining or reward where appropriate. Description and TxHash are optional. [Koinly Universal template](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

No Koinly account yet? You can sign up through the CashPilot [referral link](https://koinly.io/?via=FFF185D5) (it costs you nothing; Koinly pays the project a commission on paid plans) or go directly to [koinly.io](https://koinly.io).

### CoinTracking

Convert income rows to CoinTracking's regular CSV format. The Custom Importer requires trade fields on both sides, and an income row has only a buy side. [CoinTracking Custom Importer requirements](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Set Type to Income or Mining as appropriate. Map amount to Buy Amount, coin to Buy Currency and service to Comment. Leave the Sell fields blank. Format Date as DD.MM.YYYY HH:MM:SS. The export provides the UTC day, so use 00:00:00 for the time. Use the type labels for your account language. [CoinTracking regular CSV format](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

No CoinTracking account yet? This signup link gives you 10% off every paid plan: https://cointracking.info?ref=G962413. It is a referral link. CoinTracking pays the CashPilot project 20% of what you pay, and it does not cost you more.
