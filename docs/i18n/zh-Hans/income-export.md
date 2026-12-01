---
source_hash: 8dce62a2140c
---
# 用于报税的收入导出 { #income-export-for-taxes }

打开 **Payouts** (付款)，找到 **Income for taxes** (用于报税的收入)，然后选择日期范围、货币和格式。**This year** (今年) 截至今天，**Last year** (去年) 涵盖上一个日历年。把日期留空，即可导出截至今天的全部可用历史。CashPilot 使用 UTC 日期，并包含范围的两端。

**Format** (格式) 有三个选项：

- **CashPilot CSV (all rows)** (CashPilot CSV（所有行）)。所有 earned、accrued 和 payout 行，包含下面列出的列。
- **Koinly universal: payouts (cash basis)** (Koinly 通用：付款（收付实现制）)。Koinly 可以直接导入的文件。每笔已确认的付款占一行。参见 [Koinly 文件](#koinly-file)。
- **Koinly universal: earnings (accrual basis)** (Koinly 通用：收益（权责发生制）)。同样的 Koinly 格式，已赚取和应计收入按已结束的 UTC 月份汇总。

此导出不是税务建议。它记录的是 CashPilot 所看到的内容。你申报所在地的税务规则决定你必须申报什么以及何时申报。

CashPilot 会在记录收益读数 400 天后删除它们。它会保留每个服务更早读数中的最后一条，以便计算下一次增加额。CSV 使用剩下的历史，所以过去某一年可能只包含其已赚取或应计收入的一部分。

## 年度提醒 { #the-yearly-reminder }

从 12 月 1 日到 1 月 31 日，CashPilot 会提醒所有者下载导出文件。提醒会显示在仪表板的铃铛中，并提供导出文件和本页的链接。你的通知渠道会在 12 月和 1 月各收到一次提醒，发送时间避开在 **设置** > **通知** 中设置的免打扰时段。默认的免打扰时段为 21:00 至次日 09:00。只有当 CashPilot 在该年有大于零的读数或已确认的付款时，才会显示提醒。

- **12 月**，它会提示这一年即将结束。大多数国家按日历年征税，西班牙也是其中之一。
- **1 月**，这一年已经完整。这也是整年的读数仍然全部保留的最后一个月：读数会在 400 天后删除，所以从 2 月初开始，这一年最初几天的读数会陆续被删除。申报通常更晚，例如西班牙是 4 月到 6 月，所以请在 1 月下载这一年的导出并保存好文件。

在 12 月点击 **Dismiss** (忽略)，会把它隐藏到 1 月 1 日，届时它会针对完整的一年再显示一次。在 1 月点击 **Dismiss** (忽略)，会把它隐藏到下一个 12 月。

## 选择会计基础 { #choose-an-accounting-basis }

- **收付实现制。** 使用 payout 行。它们记录服务已经付出的钱。CashPilot 只包含已确认的付款。
- **权责发生制。** 使用 earned 和 accrued 行。earned 行显示你可以按服务条款提取的额度。accrued 行显示矿池尚未支付、而且可能永远不会支付的额度。

对同一笔收入只使用一种基础。把 payout 行加到 earned 和 accrued 行上，可能会把同一笔钱计算两次。请确认你的申报适用哪种基础。

## CSV 列 { #csv-columns }

| 列 | 含义 |
|---|---|
| date | 较晚那条读数或付款的 UTC 日期。付款使用你输入的日期，或 CashPilot 检测到它的那一天。 |
| period_start | 该服务和来源上一条读数的 UTC 日期。付款行留空。两条读数之间有间隔，表示该金额涵盖整个区间。 |
| kind | earned、accrued 或 payout。 |
| service | CashPilot 服务 ID。 |
| coin | CashPilot 记录的货币或代币代码。 |
| amount | 以该货币或代币计的金额。 |
| usd_rate | 每单位 coin 对应的美元数。 |
| usd_value | 以美元计价的金额。 |
| local_currency | 你为导出选择的法币。 |
| local_rate | 每美元对应的所选货币单位数。 |
| local_value | 以你所选货币计价的金额。 |
| method | 付款方式（如有记录）。 |

估值为空表示当时没有汇率。原生金额仍然存在。CashPilot 会跳过收益读数中的内部积分，例如 Grass 积分。每个来源的第一条读数提供期初余额。后面的行记录增加额，所以 CSV 可能从所选范围内最早的读数之后才开始。

如果有多个来源读取同一个账户，CSV 可能会把这部分收入计算不止一次。

USD 汇率来自较晚那条读数或付款记录。当 CashPilot 为某条读数补填价格时，它使用 CoinGecko 在当天 00:00 UTC 的价格。CashPilot 使用该行日期当天或之前最近一次的欧洲央行（ECB）参考汇率，把 USD 换算为你选择的货币。这涵盖周末、节假日以及 ECB 尚未公布汇率的日子。[Frankfurter 每日汇率](https://frankfurter.dev/v1/)

Frankfurter 为导出列出了以下货币。[支持的货币](https://api.frankfurter.dev/v1/currencies)

- AUD、BRL、CAD、CHF、CNY、CZK、DKK、EUR、GBP、HKD、HUF、IDR、ILS、INR 和 ISK。
- JPY、KRW、MXN、MYR、NOK、NZD、PHP、PLN、RON、SEK、SGD、THB、TRY、USD 和 ZAR。

如果你的货币不在该列表中，或者 Frankfurter 不可用，请选择 USD。

## Koinly 文件 { #koinly-file }

两种 Koinly 格式都使用 Koinly 的 Universal 模板。Koinly 按名称读取各列。[Koinly Universal 模板](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

示例中的金额是虚构的。

| 列 | CashPilot 写入的内容 |
|---|---|
| Date | UTC 时间，格式为 YYYY-MM-DD HH:mm:ss。付款保留其记录的时间。你手动输入的付款显示为 12:00:00。每月收益行使用该月最后一天的 00:00:00。 |
| Sent Amount, Sent Currency | 留空。收入是一笔存入，所以只填写 Received 一侧。 |
| Received Amount, Received Currency | 金额，以及 CashPilot 记录的币种。 |
| Fee Amount, Fee Currency | 留空。CashPilot 不记录手续费。 |
| Net Worth Amount, Net Worth Currency | 以你所选货币计的价值。如果缺少该汇率，价值以 USD 计。当该币种没有价格时，两者都留空，Koinly 随后会使用它自己的价格。只有当月度行中的每条读数都有以同一货币计的价值时，该行才有价值。 |
| Tag | 挖矿服务为 mining，DePIN 服务为 reward，带宽、存储和算力服务为 other income。Koinly 把这三种都计为收入。 |
| Description | CashPilot、服务 ID，以及付款方式或该行涵盖的月份（从第一天到最后一天）。 |
| TxHash | 留空。CashPilot 不记录交易哈希。 |

Koinly 按一个纳税年度内的交易数量为税务报告定价：最多 100、1,000、3,000 或 10,000 笔。[Koinly 税务方案](https://support.koinly.io/en/articles/9856841-tax-plans) 每个服务大约每天产生一条收益读数，所以如果每条读数占一行，10 个服务一年约有 3,650 行。因此，权责发生制文件为每个月、服务、币种和类型各生成一行：10 个服务一年约 120 行。每条读数先按其当天的价值计价，然后 CashPilot 再把它加到该月。因此，当每条读数都有价值时，该月的总价值与 CashPilot CSV 中的相同。代价是日期：Koinly 看到的是这些币在该月最后一天到账。如果你必须按每笔收款各自的日期申报，请使用 CashPilot CSV。

权责发生制文件只包含完整、已结束的 UTC 月份，所以月度行在你导入后通常保持不变：

- 范围会对齐到月份边界。开始日期向前移到当月 1 日，结束日期向后移到当月最后一天。
- 当前月份在结束之前不会包含在内，因为今天的读数仍会变化。月份结束后再导出一次即可加入。
- 如果 400 天删除可能删掉某个月的某条读数，该月也不会包含在内。**Income for taxes** (用于报税的收入) 会在你下载之前显示文件包含哪些月份。
- 之后的导出会重复每行的日期、币种和金额，所以 Koinly 会把它当作重复项跳过。[Koinly 重复检测](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) 当 CashPilot 补填缺失的价格时，空的 Net Worth 之后可能会有值。Koinly 保留你最先导入的那一行。
- 已结束的月份仍可能变化。当你配对 CashPilot Desktop 时，它会发送更早的读数，而且 CashPilot 之后可能补填缺失的价格。在你配对客户端之后，或当某个月的总额与 Koinly 不一致时，先下载新的导出，并确认它仍然包含该月（超出保留期的较早月份不会包含在内）。然后在导入新文件之前，在 Koinly 中永久删除该月的 CashPilot 行。普通删除只会把一行划掉。Koinly 随后会把新文件中相同的行当作重复项跳过，这部分收入就会缺失。[Koinly：删除和永久删除交易](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

如果范围内没有已结束的月份，CashPilot 会拒绝导出并说明原因。

收付实现制文件为每笔已确认的付款生成一行。付款通常远少于读数，所以收付实现制能让交易数量保持最低。如果你的申报允许，请使用它。

如果重新创建一笔已经导入的付款，而 Koinly 中的原行已被永久删除，请从新导出的文件中重新导入该付款。如果原行仍在，请比较两行的全部内容，包括 Description 和 Tag 列。如果两行一致，请保留或恢复原行。如果两行有差异，请确认新导出的文件包含更正后的付款。然后在导入更正后的行之前，从 Koinly 永久删除旧行。如果只有估值改变，普通删除仍可能导致 Koinly 跳过更正后的行。

每个 Koinly 文件采用一种会计基础。收付实现制文件包含付款，权责发生制文件包含收益。请勿将两份文件都导入同一个 Koinly 账户。如果多个来源读取了同一个服务商账户，请检查权责发生制文件是否重复计算了收益。

导入收付实现制文件前，请根据 Description 列中的服务 ID 找出发往 Koinly 已同步钱包的付款。将每笔付款与一条独立的已同步存入记录核对。比较 UTC 日期和时间、币种及金额。如果匹配不确定、Koinly 将其显示为转账，或存入金额不同，请保留 CSV 行，并在导入前核对记录、处理差异。

如果 CSV 中匹配的付款有 Net Worth Amount，请将该金额和币种与已同步存入记录的估值核对。如果估值不同或缺失，而且你希望采用 CSV 中的估值，请用 CSV 指定的币种输入整笔存入的总价值。[在 Koinly 中设置估值](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

从 CSV 删除匹配的行之前，请在 Koinly 中给已同步的存入记录加上标签，并确认它显示为收入。然后只从 CSV 中删除匹配的行。如果已经将该笔付款导入 Koinly，请在 Koinly 中删除重复的 CashPilot 行。

Koinly 可能会拒绝给法币存入加标签，例如付款到 PayPal 的 USD。这时它不会把该行计为收入。请检查 Koinly 的收入报告，如果 Koinly 漏掉了法币收入，请从 CashPilot CSV 中获取。

把该文件作为自定义 CSV 文件导入 Koinly 钱包。还没有 Koinly 账户？你可以通过 CashPilot 的[推荐链接](https://koinly.io/?via=FFF185D5)注册（不会让你多花任何钱；Koinly 会就付费方案向本项目支付佣金），或直接前往 [koinly.io](https://koinly.io)。

## 导入到其他工具 { #import-into-another-tool }

导入之前，请把 CSV 转换为该工具的格式。先选出适用于你的会计基础的行。对于工具已经在同步的钱包，跳过 payout 行。

### rotki { #rotki }

使用 Generic Events，并采用以下表头。

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

把 Type 设为 Income，把 Location 设为 external。当 Deposit、Withdrawal、Loss、Spend 和 Staking 这些类型能描述某个事件时，rotki 也接受它们。把 coin 映射到 Currency，amount 映射到 Amount，service 映射到 Description。如果 rotki 的资产标识符与 coin 代码不同，请使用 rotki 的资产标识符。把 date 转换为以毫秒计的 UTC Unix 时间戳。两个手续费字段都留空。[rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

在 **Format** (格式) 中选择一种 Koinly 格式。参见 [Koinly 文件](#koinly-file)。如果要改为手动映射 CashPilot CSV，请使用 Universal 模板的必填列。

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

把 Date 格式化为 UTC 的 YYYY-MM-DD HH:mm:ss。用 amount 填 Received Amount，用 coin 填 Received Currency。两个 Sent 字段都留空。对于已知的值，把 local_value 和 local_currency 映射到可选的 Net Worth Amount 和 Net Worth Currency。在合适的情况下，用 Tag 列标注 mining 或 reward。Description 和 TxHash 是可选的。[Koinly Universal 模板](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

还没有 Koinly 账户？你可以通过 CashPilot 的[推荐链接](https://koinly.io/?via=FFF185D5)注册（不会让你多花任何钱；Koinly 会就付费方案向本项目支付佣金），或直接前往 [koinly.io](https://koinly.io)。

### CoinTracking { #cointracking }

把收入行转换为 CoinTracking 的常规 CSV 格式。Custom Importer 要求交易两边都有字段，而收入行只有买入一边。[CoinTracking Custom Importer 要求](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

根据情况把 Type 设为 Income 或 Mining。把 amount 映射到 Buy Amount，coin 映射到 Buy Currency，service 映射到 Comment。Sell 字段留空。把 Date 格式化为 DD.MM.YYYY HH:MM:SS。导出提供的是 UTC 日期，所以时间使用 00:00:00。请使用与你账户语言对应的类型标签。[CoinTracking 常规 CSV 格式](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

还没有 CoinTracking 账户？这个注册链接让你在每个付费方案上享受 10% 折扣：https://cointracking.info?ref=G962413 。这是一个推荐链接。CoinTracking 会把你所付金额的 20% 支付给 CashPilot 项目，而你不需要多付钱。
