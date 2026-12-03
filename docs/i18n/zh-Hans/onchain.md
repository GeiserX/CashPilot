---
source_hash: 47c31afd6ef6
---
# 链上付款余额 { #on-chain-payout-balances }

打开 **Payouts** (付款) 即可查看某个公开付款地址上的余额。Bitcoin 使用
[mempool.space](https://mempool.space/docs/api/rest)，Kaspa 使用
[api.kaspa.org](https://api.kaspa.org/docs)。Ethereum、Polygon 和 Solana 使用
公共 RPC 节点。CashPilot 无需密钥即可读取这些地址。

| 你看到的内容 | 含义 |
|---|---|
| 一个金额 | 区块浏览器报告了余额。报告为零时显示为零。把鼠标悬停在金额上可以查看来源。 |
| **Pending** (待确认) | 在 Bitcoin 上，区块浏览器看到了一笔未确认的变动。加号表示资金正在转入。减号表示资金正在被花出。已确认的金额单独显示。 |
| **Could not check** (无法检查) | 区块浏览器没有响应，或者发送了 CashPilot 无法读取的数据。 |
| **Address not valid** (地址无效) | 地址未通过格式检查。CashPilot 跳过了这次请求。 |
| **Private chain** (隐私链) | 读取 Monero 余额需要你的私有查看密钥（view key）。请在你的钱包中查看余额。CashPilot 从不向你索要这个密钥。 |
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
因此 CashPilot 改为读取转入的转账。这描述的是该地址。
它并不判断某个服务是否欠你一笔付款。

| 你看到的内容 | 含义 |
|---|---|
| **Transfers have arrived** (已有转入) | 至少有一笔有价值的转账到达了该地址。它不显示是谁发送的，也不显示价值多少。 |
| **Nothing received yet** (尚未收到转入) | 区块浏览器列出了该地址的完整历史，其中从未有任何转入。在服务达到你的最低付款额之前，或者对于只在你提出请求时才付款的服务，这很正常。 |
| **Receipts not checked** (未检查收款) | 区块浏览器出错、历史超过一页、某笔付款仍未确认，或者没有区块浏览器能为该链提供答案。把鼠标悬停在上面可以查看原因。 |

Bitcoin 无需密钥即可查询。Ethereum 和 Polygon 需要你自己的
[Etherscan API 密钥](https://etherscan.io/apis)，设置在 `CASHPILOT_ETHERSCAN_API_KEY` 中，
因为公共 RPC 节点无法列出转账。CashPilot 不附带共享密钥。
这样一来，Etherscan 会看到你检查了哪些地址，并与你的账户关联。

在 Ethereum 和 Polygon 上，CashPilot 会读取 Etherscan 为该地址保存的每一份列表：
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
