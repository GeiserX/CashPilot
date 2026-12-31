---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **类别：** 带宽共享 | **状态：** 活跃
>
> **网站：** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

## 说明 { #description }

Traffmonetizer 让你通过与经过验证的企业共享带宽，将自己的互联网流量变现。其[条款](https://traffmonetizer.io/terms-of-service)只允许使用住宅 IP，禁止服务器、VPN 和代理，因此不应在 VPS 上运行。它使用通过命令行参数传入的简单令牌身份验证。支持适用于 Raspberry Pi 及类似设备的 ARM 架构。

## 收益估算 { #earning-estimates }

| 指标 | 数值 |
|--------|-------|
| 最低付款额 | $10 |
| 付款频率 | 按需申请 |
| 付款方式 | 加密货币、银行转账 |

> 美国和欧洲地区的收益更高。每增加一条运行它的家庭连接，就会增加一个独立的住宅 IP。条款禁止 VPN 和代理，因此不能用代理来增加 IP。

> **一个公网 IP 共享流量。** 多台设备使用同一个住宅 IP 时，Traffmonetizer 会在它们之间分配流量。在该连接上增加设备不会提高总收益。

## 提现 { #cashing-out }

最低 $10。不再提供 PayPal。请先在个人资料中保存一种付款方式：Solana 或 TON 上的 USDT（手续费最低）、Arbitrum（手续费较低）或 Tron TRC20（网络手续费较高），或者 $1,000 起的银行转账。首次保存的地址会立即生效；之后更改地址需要通过电子邮件确认。首次提现前，仪表板可能会要求提供即时通讯联系方式（WhatsApp、Telegram 或 Skype）。每次申请只支付整数美元，美分部分会留在余额中。

## 域名迁移（2026 年 11 月） { #domain-move-to-traffmonetizerio-november-2026 }

2026 年 11 月 2 日，旧域名停止解析：注册商冻结了该域名。Traffmonetizer 将网站、仪表板和 API 迁移到一个新域名，于 11 月 3 日通过电子邮件宣布，并在同一天发布了新的 `traffmonetizer/cli_v2` 镜像。使用旧镜像的容器会持续记录 `Status: [any ip] - disconnected`，不会产生任何收益。

如果你在迁移前运行过 Traffmonetizer：

1. **从 VPS 和服务器上删除容器。** 不要在 VPS 或服务器上运行 Traffmonetizer。如果它已经在那里运行，请在 CashPilotClub 中删除该容器。
2. **仅在住宅工作节点上重新部署。** 在每个具有住宅 IP 的工作节点上，打开 CashPilotClub 中的 Traffmonetizer 行，不做任何更改，直接重新部署。部署会拉取新镜像，并保留你的令牌和设备名称。随后，`docker logs cashpilot-traffmonetizer` 应显示 `connected`。你当前的令牌仍可继续供容器使用。
3. **如果收益采集器的令牌被拒绝，请更换它。** 我们从旧仪表板复制的令牌从新 API 收到 `401 Unauthorized`，而从新仪表板获取的新令牌立即可用。如果 CashPilotClub 报告你的 Traffmonetizer 令牌被拒绝，请登录你的 Traffmonetizer 仪表板，按设置第 2 步复制 `authToken`，然后粘贴到 **Settings → Earnings collection** 下。

账户、余额和设备都已原样迁移。旧域名上的推荐链接已失效。如果你分享自己的 Traffmonetizer 推荐链接，请保留你的 `?aff=<your code>` 部分，只把域名改为当前域名，也就是下方注册链接使用的域名。

## 要求 { #requirements }

| 要求 | 数值 |
|-------------|-------|
| 住宅 IP | 是（条款禁止服务器、VPN 和代理） |
| 每个 IP 的设备数 | 无限制 |
| 最低带宽 | 无 |
| 需要 GPU | 否 |
| 最低存储空间 | 无 |
| 支持的平台 | Docker、Windows、Macos、Android |

## 设置说明 { #setup-instructions }

### 1. 创建账户 { #1-create-an-account }

在 [Traffmonetizer](https://traffmonetizer.io/?aff=2111758) 注册。

<small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

### 2. 获取凭据 { #2-get-your-credentials }

登录你的 Traffmonetizer 仪表板，按 F12，打开 **Application → Local Storage → Traffmonetizer 仪表板的条目**，复制 `authToken` 的值。CashPilotClub 的收益采集器在 **Settings → Earnings collection** 下使用同一个令牌。

### 3. 使用 CashPilotClub 部署 { #3-deploy-with-cashpilotclub }

选择具有住宅 IP 的工作节点。在 CashPilotClub Web UI 中打开 **Catalog**，点击 **Traffmonetizer** 行的 **Add**；或者点击顶栏中的 **+ Add service**，在那里选择它。粘贴你的令牌，然后点击 **Deploy Traffmonetizer**。

## Docker 配置 { #docker-configuration }

- **镜像：** `traffmonetizer/cli_v2`
- **平台：** linux/amd64、linux/arm64、linux/arm/v7。Docker Hub 将此镜像的每个标签都标为 `linux/amd64`，包括真正的 ARM 构建，因此 Docker 无法自行选择它们。CashPilotClub 会根据工作节点报告的架构，在 64 位 ARM 工作节点上部署 `arm64v8`，在 32 位工作节点上部署 `arm32v7`。如果在 Raspberry Pi 上手动运行，请明确使用 `arm64v8`（或 `arm32v7`）标签。

### 环境变量 { #environment-variables }

| 变量 | 标签 | 必填 | 机密 | 说明 |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | 是 | 是 | 当前仪表板在你浏览器 Local Storage 中的 `authToken` 值 |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | 否 | 否 | 仪表板中显示的设备管理名称（默认：`cashpilot-{hostname}`） |
| `HOME` | Data folder | 否 | 否 | 代理在数据卷中保存设备 ID 的位置。保持不变（默认：`/var/lib/tm`） |

### 设备 ID { #device-id }

代理把设备 ID 保存在 `$HOME/.config/traffmonetizer/cli_device_ids.json` 中。CashPilotClub 设置 `HOME=/var/lib/tm` 并在那里挂载 `traffmonetizer-data` 卷，与 Traffmonetizer 自己的 [Docker Hub 页面](https://hub.docker.com/r/traffmonetizer/cli_v2)的做法相同，因此设备在镜像更新和重新部署后仍保留其 ID。工作节点上的每个额外副本都有自己的卷（`traffmonetizer-data-2`、`-3`、...）和自己的设备 ID。移除副本会同时移除它的卷。

在该卷出现之前部署的副本把 ID 保存在容器本身中，因此每次更新都会注册一台新设备。升级后的第一次重新部署会创建这些卷，每个副本会作为新设备注册一次。之后它会保留自己的 ID。如果你想让列表保持整洁，请在 Traffmonetizer 仪表板中移除旧的离线设备。
