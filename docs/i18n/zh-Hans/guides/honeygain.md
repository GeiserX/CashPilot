---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **类别：** 带宽共享 | **状态：** 活跃
>
> **网站：** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

> **警告：Honeygain 可能会停用你的账户并清空余额。** 其[帮助中心](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended)称，自动系统会停用账户，Honeygain 不会说明是哪项活动导致的，并且积分会被清除。2026 年 11 月和 12 月，[Trustpilot](https://www.trustpilot.com/review/honeygain.com) 上有三位评论者报告称在提现时账户被停用或封禁。Honeygain 于 2026 年 12 月 22 日在未发出警告的情况下封禁了我们自己的账户，[我们的申诉](../research/our-payouts.md#honeygain-account-suspension)在 12 月 25 日仍处于开启状态。我们此前的三次付款均已到账。
>
> **我们的看法：** 我们不推荐 Honeygain。我们认为在账户和余额丢失之前，应该由人工审查相关情况。如果你仍决定使用，请每个 IP 地址只运行一台设备，不要使用 VPN 或代理，并在达到最低提现额后立即提现。请参阅[如果你的账户被停用](#if-your-account-is-suspended)。

## 说明 { #description }

分享你未使用的互联网带宽，赚取被动收入。Honeygain 通过你的连接传输网络情报、内容分发和市场调研流量。Honeygain 可能会自动停用账户并清除其中的积分。注册前请先阅读本指南。

## 收益估算 { #earning-estimates }

| 指标 | 数值 |
|--------|-------|
| 最低付款额 | $20（Honeygain 模式 / PayPal）；通过 JumpTask 为 $0.50（首次付款 $1） |
| 付款频率 | 按需申请 |
| 付款方式 | Paypal、礼品卡、加密货币 |

> 收益因地点而异。美国和欧洲 IP 的收益更高。每个账户最多 10 台设备。

## 提现 { #cashing-out }

两种模式对应不同的最低额度。在 Honeygain 模式下，最低为 $20（20,000 积分），可通过 Tipalti 支付到 PayPal（手续费约 15%）或转入 JumpTask。在 JumpTask 模式下，收益按固定汇率累计为 JumpTask 积分（1,000 积分 = $1.00），无 Honeygain 转账手续费，可通过 GIFQ（`redeem.gifq.com`）兑换为礼品卡、预付钱包或加密货币（Bitcoin、Ethereum、Tron、USDC），最低 $0.50 起（首次付款为 $1；部分选项的最低额度更高）。Honeygain 付款申请需要提供通过电子邮件发送的 6 位数字验证码。首次 PayPal 付款会一直处于“waiting for details”状态，直到你通过他们发送的邮件链接在 Tipalti 注册。该链接只能使用一次，因此请在能一次完成整个流程且手机在身边时打开它：设置密码后，Tipalti 会要求你通过短信确认手机号码（验证码会在几分钟内过期），然后询问你的姓名、地址、国家、出生日期和 PayPal 地址。Tipalti 每笔付款收取 $2.02；请选择 USD，以避免其 1.9-3% 的货币兑换费。付款会在 2 个工作日内到账。你提出请求后，余额会立即从账户中扣除，即使付款仍在等待 Tipalti 处理。之后每次登录 Tipalti 都会发送新的短信验证码，除非你勾选将设备记住 30 天的选项。2026 年 10 月，Tipalti 没有要求西班牙的一位收款人填写税务表格。

## 要求 { #requirements }

| 要求 | 数值 |
|-------------|-------|
| 住宅 IP | 是 |
| 每个 IP 的设备数 | 1 |
| 每个账户的设备数 | 10 |
| 最低带宽 | 无 |
| 需要 GPU | 否 |
| 最低存储空间 | 无 |
| 支持的平台 | Docker、Windows、Macos、Linux、Android |

## 设置说明 { #setup-instructions }

### 1. 创建账户 { #1-create-an-account }

在 [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014) 注册。

<small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

### 2. 获取凭据 { #2-get-your-credentials }

容器使用你的 Honeygain 账户邮箱和密码登录。CashPilotClub 的收益采集器在 **Settings → Earnings collection** 下使用相同的邮箱和密码。

### 3. 使用 CashPilotClub 部署 { #3-deploy-with-cashpilotclub }

在 CashPilotClub Web UI 中打开 **Catalog**，点击 **Honeygain** 行的 **Add**；或者点击顶栏中的 **+ Add service**，在那里选择它。输入你的邮箱和密码，然后点击 **Deploy Honeygain**。

## 当一个实例停止获得任务时 { #when-one-copy-stops-getting-work }

一个 Honeygain 实例可能连续几天保持连接，却几乎得不到流量，而你的其他实例仍在正常工作。它的容器仍在运行，日志看起来正常，余额也仍因其他实例而增长，因此没有其他迹象会显示这一问题。

如果你运行两个或更多实例，CashPilotClub 会比较每个实例发送的流量。当一个实例连续 12 小时发送的流量低于其他实例流量中位数的 5% 时，CashPilotClub 会通过铃铛和你的通知提醒你。在这些小时中的每一小时，中位数还必须达到至少每小时 10 MB，这样所有实例都处于安静时段时就不会触发警报。该实例再次传输流量后，警报会解除。CashPilotClub 不会自行重启该实例。请查看它的日志；如果停滞持续存在，请从仪表板重启它。

## 如果你的账户被停用 { #if-your-account-is-suspended }

Honeygain 接受申诉。其[账户停用说明页面](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended)提供了申诉表单链接，并称每项申诉都会逐案调查。

如果你位于欧盟，[GDPR](https://eur-lex.europa.eu/eli/reg/2016/679/oj) 还赋予你可以通过书面方式行使的权利：

- **第 15 条**允许你索取公司所持有的关于你的个人数据副本。如果第 22 条适用于该决定，这也涵盖有关所涉逻辑的有意义信息。
- **第 22 条**涵盖仅基于自动化处理作出、对你产生法律效力或类似重大影响的决定。它包含例外情况，例如合同需要该决定时。在这种情况下，你仍然可以要求人工介入、表达你的观点并对决定提出异议。

被停用的账户是否属于此类决定取决于具体情况。我们尚不清楚有任何监管机构就 Honeygain 的停用做法作出裁决。Honeygain 的[隐私政策](https://www.honeygain.com/privacy-policy/)称，其不会仅基于自动化处理作出具有法律效力的决定，其算法标记的活动会交由人工审查。其帮助中心则称系统会自动停用账户。我们在 2026 年 12 月 25 日核对了这两个页面。

## Docker 配置 { #docker-configuration }

- **镜像：** `honeygain/honeygain`
- **平台：** linux/amd64、linux/arm64、linux/arm/v7

### 环境变量 { #environment-variables }

| 变量 | 标签 | 必填 | 机密 | 说明 |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | 是 | 否 | 你的 Honeygain 账户邮箱 |
| `HONEYGAIN_PASSWORD` | Password | 是 | 是 | 你的 Honeygain 账户密码 |
| `HONEYGAIN_DEVICE_NAME` | Device name | 否 | 否 | 你的 Honeygain 仪表板中显示的名称（默认：`cashpilot-{hostname}`） |
