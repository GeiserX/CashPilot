---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **类别：** 带宽共享 | **状态：** 活跃
>
> **网站：** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

## 说明 { #description }

Earn.fm 为共享互联网带宽向你付款。使用仪表板中的 UUID API 密钥进行身份验证。Docker 镜像轻量，部署简单直接。

## 收益估算 { #earning-estimates }

| 指标 | 数值 |
|--------|-------|
| 每月范围 | $0 - $3（估算） |
| 计量单位 | 每台设备 |
| 最低付款额 | $15 |
| 付款频率 | 按需申请 |
| 付款方式 | 加密货币、Paypal、礼品卡、银行转账 |

> 相对较新的平台。收益因地点和可用带宽而异。

## 提现 { #cashing-out }

最低 $15。方式包括：BEP20 或 Polygon 上的 USDT（手续费 $1）或 TRC20 上的 USDT（手续费 $3）；PayPal；$15 起的 Amazon 或 Starbucks 礼品卡；或者 $1,000 起的银行电汇，转账手续费会从中扣除。首次付款前，你需要填写账单资料（法定姓名和地址），用于付款收据。

## 要求 { #requirements }

| 要求 | 数值 |
|-------------|-------|
| 住宅 IP | 首选；允许 VPS/数据中心 |
| 每个 IP 的设备数 | 1 |
| 最低带宽 | 无 |
| 需要 GPU | 否 |
| 最低存储空间 | 无 |
| 支持的平台 | Docker、Linux |

## 设置说明 { #setup-instructions }

### 1. 创建账户 { #1-create-an-account }

在 [Earn.fm](https://earn.fm/ref/GEISYB91) 注册。

<small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

### 2. 获取 API 密钥 { #2-get-your-api-key }

注册后，前往 [app.earn.fm](https://app.earn.fm) > Account Settings，复制你的 UUID API 密钥。

### 3. 使用 CashPilotClub 部署 { #3-deploy-with-cashpilot }

在 CashPilotClub Web UI 中打开 **Catalog**，点击 **Earn.fm** 行的 **Add**；或者点击顶栏中的 **+ Add service**，在那里选择它。粘贴你的 API 密钥，然后点击 **Deploy Earn.fm**。

API 密钥只用于运行客户端。要在 CashPilotClub 仪表板上查看余额，请在 **Settings → Earnings collection** 下添加你的 Earn.fm 邮箱和密码。

## 机群运营者（Fleetshare） { #fleet-operators-fleetshare }

Earn.fm 还为大型机群提供名为 **Fleetshare** 的供应商层级。Fleetshare 未作为 CashPilotClub 目录服务列出：它需要团队人工批准、在线 KYC 和签署供应商协议，而且其容器镜像使用主机网络并拉取 Watchtower，这与 CashPilotClub 的网络隔离和固定镜像默认设置相冲突。如果你直接运营符合条件的机群，请参阅 [Fleetshare 前提条件](https://docs.fleetshare.ch/get-started/prerequisits/)。

## Docker 配置 { #docker-configuration }

- **镜像：** `earnfm/earnfm-client`
- **平台：** linux/amd64、linux/arm64、linux/arm/v7

### 环境变量 { #environment-variables }

| 变量 | 标签 | 必填 | 机密 | 说明 |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | 是 | 是 | 来自 app.earn.fm > Account Settings 的 UUID API 密钥 |
