---
source_hash: 4eb0eb15c543
---
# 链上付款余额 { #on-chain-payout-balances }

打开 **Payouts** (付款) 即可查看某个公开付款地址上的余额。Bitcoin 使用
[mempool.space](https://mempool.space/docs/api/rest)，Kaspa 使用
[api.kaspa.org](https://api.kaspa.org/docs)。Ethereum、Polygon 和 Solana 使用
公共 RPC 节点。CashPilotClub 无需密钥即可读取这些地址。

| 你看到的内容 | 含义 |
|---|---|
| 一个金额 | 区块浏览器报告了余额。报告为零时显示为零。把鼠标悬停在金额上可以查看来源。 |
| **Pending** (待确认) | 在 Bitcoin 上，区块浏览器看到了一笔未确认的变动。加号表示资金正在转入。减号表示资金正在被花出。已确认的金额单独显示。 |
| **Could not check** (无法检查) | 区块浏览器没有响应，或者发送了 CashPilotClub 无法读取的数据。 |
| **Address not valid** (地址无效) | 地址未通过格式检查。CashPilotClub 跳过了这次请求。 |
| **Private chain** (隐私链) | 读取 Monero 余额需要你的私有查看密钥（view key）。请在你的钱包中查看余额。CashPilotClub 从不向你索要这个密钥。 |
| 一条短横线 | 这一行没有地址或读取器，或者查询已关闭。当某个设置关闭了查询时，把鼠标悬停在短横线上可以看到是哪一个设置。 |

Kaspa 的公共端点只报告一个余额。它不单独提供待确认
金额。

链上列显示的是该地址当前的余额。它可能包含
来自其他来源的转账。矿池的未付余额显示的是矿池
仍为你保留的金额。通过 Lightning 进行的 OCEAN 付款不会出现在
链上余额中。余额也无法告诉你哪些转账来自
你的矿池。

## 地址收到了什么 { #what-arrived-at-the-address }

在余额下方，每一行还会说明该地址是否曾经收到过任何转入。
余额低并不能证明什么：你把资金转走后，看起来就是这样。
因此 CashPilotClub 改为读取转入的转账。这描述的是该地址。
只有在一种情况下，页面会更进一步，说明某笔付款似乎逾期（见
下文）。

| 你看到的内容 | 含义 |
|---|---|
| **Transfers have arrived** (已有转入) | 至少有一笔有价值的转账到达了该地址。它不显示是谁发送的，也不显示价值多少。 |
| **Nothing received yet** (尚未收到转入) | 区块浏览器列出了该地址的完整历史，其中从未有任何转入。在服务达到你的最低付款额之前，或者对于只在你提出请求时才付款的服务，这很正常。 |
| **Receipts not checked** (未检查收款) | 区块浏览器出错、历史超过一页、某笔付款仍未确认，或者没有区块浏览器能为该链提供答案。把鼠标悬停在上面可以查看原因。 |

Bitcoin 无需密钥即可查询。Ethereum 和 Polygon 需要你自己的
[Etherscan API 密钥](https://etherscan.io/apis)，设置在 `CASHPILOT_ETHERSCAN_API_KEY` 中，
因为公共 RPC 节点无法列出转账。CashPilotClub 不附带共享密钥。
这样一来，Etherscan 会看到你检查了哪些地址，并与你的账户关联。

在 Ethereum 和 Polygon 上，CashPilotClub 会读取 Etherscan 为该地址保存的每一份列表：
代币转账（ERC-20、ERC-721 和 ERC-1155）、普通交易和内部
交易、区块奖励，以及在 Ethereum 上的叔块奖励和验证者
提款。从该地址转给其自身的转账不计入。有一种入账
没有任何区块浏览器会列出：代币合约可能在创建过程中把代币发给某个地址，
而不留下转账记录。没有任何服务以这种方式付款。

Kaspa 只在地址持有余额时显示 **Transfers have arrived** (已有转入)：
它的公共区块浏览器无法可靠地列出某个地址的完整历史。
Solana 保持未检查状态：代币付款会落入一个单独的代币账户，
而该地址自己的历史不会列出这个账户。

把 `CASHPILOT_ONCHAIN_URL_<CHAIN>` 设为空值，也会关闭该链的
这项检查。

### 付款似乎逾期时 { #when-a-payout-looks-overdue }

一行还可能显示 **payout looks overdue** (付款似乎逾期)。只有当以下
四项全部成立时，CashPilotClub 才会显示它：

- 你的余额超过某个最低付款额后，服务会自动付款，而且你无法
  更改这个最低付款额。目前只有 OCEAN 是这样的服务。由你自己选择
  付款阈值的矿池从不显示这条警告：它的余额可能一直高于目录中的最低付款额，而实际上并没有到期的付款。
- 付款地址从未收到过任何转入，并且区块浏览器列出了它的
  完整历史。
- 符合条件的读数至少跨越 7 个日历日（UTC），从第一个读数的日期
  算到最新读数的日期。CashPilotClub 在每个日期读取到的
  最低余额都高于该最低付款额。这至少需要连续 8 个每日读数。
  恰好等于最低付款额的那一天不
  计入。最新读数必须来自今天或昨天。
- 在这些日子里余额有所增长。余额如果只是保持不变，
  就表明没有新的收益，因此 CashPilotClub 无法判断是否有到期的付款。

CashPilotClub 从最新读数开始往回计数。某一天没有读数、读数
属于另一个地址、读数使用另一种货币，或者余额下降，都会
结束计数，在那之前的一切都无关紧要。在资金转出之前，余额只会增长，所以余额下降后，这一周会重新开始计算。只有这台服务器自己的读数才算数：
从工作节点导入的余额不算。在 CashPilotClub 开始记录
地址和当天最低余额之前的读数也不算，所以这条警告
只有在积累了一周的新读数后才可能出现。如果你在同一份数据上运行了
较旧的 CashPilotClub，然后再次升级，情况也一样：旧版本
不会保留这些记录，所以 CashPilotClub 会忘记它们，并重新开始计算这一周。

就在显示警告之前，CashPilotClub 会再次询问区块浏览器，并跳过
它的缓存。几分钟前到达的付款会立即消除警告，
该行会显示这个更新的结果。如果在区块浏览器作答期间有新的读数
到达，CashPilotClub 会撤下警告，直到下一次检查。如果页面无法
刷新收款情况，它会撤下所有警告，直到某次检查成功。

如果你与该服务有自定义的付款协议，或者它通过 Lightning
向你付款，这条警告就不适用：区块浏览器两者都看不到。否则，
它表示某笔付款看起来已到期但尚未到达。请查看该服务的仪表板。

## 选择查询发往何处 { #choose-where-the-lookup-goes }

每次查询都会把你的公开付款地址和 UI 服务器的 IP 共享给
区块浏览器。区块浏览器可以把你从同一个 IP 查询的地址关联起来。

如果你运行自己的节点，请在 UI 容器的环境中设置基础 URL。
不设置该变量则使用默认值。把它设为空值则关闭
该链的查询。

例如，UI 服务的 Compose 覆盖文件可以包含：

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

配置 Bitcoin 或 Kaspa 时，请使用 Esplora 或 Kaspa API 的基础 URL。
Bitcoin 端点还会为 Bitcoin 矿池的
[预期收益](fleet.md#running-costs)提供全网难度和区块奖励。这项读取需要
mempool 后端（它的 `/v1/mining` API）；普通的 Esplora 服务器只响应
余额查询，此时该矿池的行不显示预期金额。
对于 Ethereum、Polygon 和 Solana，请把相应的变量
`CASHPILOT_ONCHAIN_URL_ETHEREUM`、`CASHPILOT_ONCHAIN_URL_POLYGON` 或
`CASHPILOT_ONCHAIN_URL_SOLANA` 设为某个节点的 RPC URL。请使用 HTTP 或 HTTPS URL，
且不带凭据、查询字符串或片段。用新的环境重建 UI 容器
即可应用更改。
