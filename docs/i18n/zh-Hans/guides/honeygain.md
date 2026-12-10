---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **类别：** 带宽共享 | **状态：** 活跃
>
> **网站：** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

## 说明 { #description }

分享你未使用的互联网带宽，赚取被动收入。Honeygain 通过你的连接传输网络情报、内容分发和市场调研流量。它是最成熟的带宽共享平台之一，拥有超过 1200 万用户，已完成超过 100 万次付款。

## 收益估算 { #earning-estimates }

| 指标 | 数值 |
|--------|-------|
| 每月范围 | $0 - $5（估算） |
| 计量单位 | 每台设备 |
| 最低付款额 | $20 |
| 付款频率 | 按需申请 |
| 付款方式 | Paypal、加密货币 |

> 收益因地点而异。美国和欧洲 IP 的收益更高。每个账户最多 10 台设备。

## 提现 { #cashing-out }

最低 $20（20,000 积分）。有两种选择：通过 Tipalti 使用 PayPal，手续费约 15%；或者使用 JumpTask 积分，无手续费，付款进入 JumpTask 钱包。申请时需要提供通过电子邮件发送的 6 位数字验证码。首次 PayPal 付款会一直处于“waiting for details”状态，直到你通过他们发送的邮件链接在 Tipalti 注册。该链接只能使用一次，因此请在能一次完成整个流程且手机在身边时打开它：设置密码后，Tipalti 会要求你通过短信确认手机号码（验证码会在几分钟内过期），然后询问你的姓名、地址、国家、出生日期和 PayPal 地址。Tipalti 每笔付款收取 $2.02；请选择 USD，以避免其 1.9-3% 的货币兑换费。付款会在 2 个工作日内到账。你提出请求后，余额会立即从账户中扣除，即使付款仍在等待 Tipalti 处理。之后每次登录 Tipalti 都会发送新的短信验证码，除非你勾选将设备记住 30 天的选项。2026 年 10 月，Tipalti 没有要求西班牙的一位收款人填写税务表格。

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

容器使用你在 dashboard.honeygain.com 使用的邮箱和密码登录。CashPilotClub 的收益采集器在 **Settings → Earnings collection** 下使用相同的邮箱和密码。

### 3. 使用 CashPilotClub 部署 { #3-deploy-with-cashpilot }

在 CashPilotClub Web UI 中打开 **Catalog**，点击 **Honeygain** 行的 **Add**；或者点击顶栏中的 **+ Add service**，在那里选择它。输入你的邮箱和密码，然后点击 **Deploy Honeygain**。

## 当一个实例停止获得任务时 { #when-one-copy-stops-getting-work }

一个 Honeygain 实例可能连续几天保持连接，却几乎得不到流量，而你的其他实例仍在正常工作。它的容器仍在运行，日志看起来正常，余额也仍因其他实例而增长，因此没有其他迹象会显示这一问题。

如果你运行两个或更多实例，CashPilotClub 会比较每个实例发送的流量。当一个实例连续 12 小时发送的流量低于其他实例流量中位数的 5% 时，CashPilotClub 会通过铃铛和你的通知提醒你。在这些小时中的每一小时，中位数还必须达到至少每小时 10 MB，这样所有实例都处于安静时段时就不会触发警报。该实例再次传输流量后，警报会解除。CashPilotClub 不会自行重启该实例。请查看它的日志；如果停滞持续存在，请从仪表板重启它。

## Docker 配置 { #docker-configuration }

- **镜像：** `honeygain/honeygain`
- **平台：** linux/amd64、linux/arm64、linux/arm/v7

### 环境变量 { #environment-variables }

| 变量 | 标签 | 必填 | 机密 | 说明 |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | 是 | 否 | 你的 Honeygain 账户邮箱 |
| `HONEYGAIN_PASSWORD` | Password | 是 | 是 | 你的 Honeygain 账户密码 |
| `HONEYGAIN_DEVICE_NAME` | Device name | 否 | 否 | 你的 Honeygain 仪表板中显示的名称（默认：`cashpilot-{hostname}`） |
