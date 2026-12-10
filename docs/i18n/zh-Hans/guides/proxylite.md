---
source_hash: b9821f4054b3
---
# ProxyLite { #proxylite }

> **类别：** 带宽共享 | **状态：** 活跃
>
> **网站：** [proxylite.ru](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

## 说明 { #description }

ProxyLite 通过与经过验证的组织共享带宽，将你的互联网流量变现。可在住宅连接以及 VPS/数据中心连接上运行。设置简单，只需要仪表板中的用户 ID。提供可观的 15% 终身推荐佣金。

## 收益估算 { #earning-estimates }

| 指标 | 数值 |
|--------|-------|
| 每月范围 | $0 - $3（估算） |
| 计量单位 | 每台设备 |
| 最低付款额 | $5 |
| 付款频率 | 按需申请 |
| 付款方式 | 加密货币、Paypal |

> 住宅 IP 的收益更高。接受 VPS/数据中心连接，但费率较低。

## 要求 { #requirements }

| 要求 | 数值 |
|-------------|-------|
| 住宅 IP | 否 |
| 最低带宽 | 无 |
| 需要 GPU | 否 |
| 最低存储空间 | 无 |
| 支持的平台 | Docker、Windows、Linux |

## 设置说明 { #setup-instructions }

### 1. 创建账户 { #1-create-an-account }

在 [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ) 注册。打开链接后，先在同一个浏览器窗口中通过网站上的 Google 或 VK 登录，再安装应用，以保留推荐关系。

<small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

### 2. 获取凭据 { #2-get-your-credentials }

完成第 1 步的注册后，你的 User ID 会显示在 `lk.proxylite.ru` 的仪表板中。它是一个数字 ID（例如 `521465`）。

### 3. 使用 CashPilotClub 部署 { #3-deploy-with-cashpilot }

在 CashPilotClub Web UI 中打开 **Catalog**，点击 **ProxyLite** 行的 **Add**；或者点击顶栏中的 **+ Add service**，在那里选择它。粘贴你的 User ID，然后点击 **Deploy ProxyLite**。

## Docker 配置 { #docker-configuration }

- **镜像：** `proxylite/proxyservice`
- **平台：** linux/amd64

### 环境变量 { #environment-variables }

| 变量 | 标签 | 必填 | 机密 | 说明 |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | 是 | 否 | 你的 ProxyLite 账户 ID（注册后在 lk.proxylite.ru 的仪表板中查找） |
