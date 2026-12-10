---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **类别：** 带宽共享 | **状态：** 活跃
>
> **网站：** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

## 说明 { #description }

Repocket 让你通过共享未使用的互联网带宽赚取被动收入。住宅 IP 的收益最高；接受 VPS/数据中心 IP，但费率较低。Docker 容器使用你的账户邮箱和 Repocket 仪表板中的 API 密钥进行身份验证（而不是你的密码）。

## 收益估算 { #earning-estimates }

| 指标 | 数值 |
|--------|-------|
| 每月范围 | $0 - $4（估算） |
| 计量单位 | 每台设备 |
| 最低付款额 | $4（首次付款后为 $2） |
| 付款频率 | 按需申请 |
| 付款方式 | 礼品卡（Tremendous）、加密货币（Polygon 上的 USDT） |

> 住宅 IP 的收益更高。接受 VPS/数据中心 IP，但费率较低。

## 提现 { #cashing-out }

Repocket 按账户设置最低金额：2026 年 10 月，首次付款前为 $4，之后为 $2，远低于它过去宣传的 $20。方式包括：Tremendous（发送到你的邮箱）或 Polygon 上的 USDT。每次申请都需要在 2 小时内通过邮件中的链接确认，并且同一时间只能有一个待处理申请。2026 年 10 月，Repocket 以“Please, message support”为由拒绝了一笔 Tremendous 申请，而 Polygon 上的 USDT 申请则成功通过。

## 要求 { #requirements }

| 要求 | 数值 |
|-------------|-------|
| 住宅 IP | 是 |
| 每个账户的设备数 | Repocket 可能会施加限制。其条款没有规定固定上限。 |
| 最低带宽 | 无 |
| 需要 GPU | 否 |
| 最低存储空间 | 无 |
| 支持的平台 | Docker、Windows、Macos、Linux、Android |

## 设置说明 { #setup-instructions }

### 1. 创建账户 { #1-create-an-account }

在 [Repocket](https://link.repocket.com/b1zM) 注册。

<small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

### 2. 获取 API 密钥 { #2-get-your-api-key }

登录并打开 [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet)。复制 **Use this API key with Docker** 下显示的 **API key**。Docker 容器使用这个 API 密钥进行身份验证，而不是你的账户密码。

### 3. 使用 CashPilotClub 部署 { #3-deploy-with-cashpilot }

在 CashPilotClub Web UI 中打开 **Catalog**，点击 **Repocket** 行的 **Add**；或者点击顶栏中的 **+ Add service**，在那里选择它。输入你的账户邮箱和 API 密钥，然后点击 **Deploy Repocket**。该密钥是版本 4 UUID：八个十六进制字符，然后是三组各四个字符，最后是十二个字符，各组之间用连字符分隔。CashPilotClub 会在联系工作节点之前拒绝任何其他格式，因此误粘贴的密码绝不会到达容器。**Settings → Earnings collection** 下的收益采集器使用你的账户邮箱和密码单独登录；它不会配置容器。

### 恢复不断重启的容器 { #recover-a-container-that-keeps-restarting }

在 `RP_API_KEY` 中填入密码或任何其他错误值而启动的 Repocket 容器，会记录 403 `Access denined.` 错误（这个拼写来自 Repocket），然后退出，Docker 会将其重启。更改 CashPilotClub 镜像或重启容器都不会改变其环境，因此唯一的解决办法是新建容器：

1. 在仪表板上打开 Repocket，点击 **Remove**。不会丢失任何东西：Repocket 会在其服务端保留你的余额和设备。
2. 再次部署 Repocket，并输入 [Bandwidth sharing 页面](https://app.repocket.com/dashboard/share-internet)中的 API 密钥。CashPilotClub 现在会拒绝旧的记录值，因此重新部署不会将其带回来。
3. 一分钟后检查容器日志和重启次数，确认它已连接。

## Docker 配置 { #docker-configuration }

- **镜像：** `repocket/repocket`
- **平台：** linux/amd64、linux/arm64

### 环境变量 { #environment-variables }

| 变量 | 标签 | 必填 | 机密 | 说明 |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | 是 | 否 | 你的 Repocket 账户邮箱 |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | 是 | 是 | 你的 Repocket API 密钥，来自仪表板的 Bandwidth sharing 页面（不是你的账户密码） |
