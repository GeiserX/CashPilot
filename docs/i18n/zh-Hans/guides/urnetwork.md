---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **类别：** 带宽共享 | **状态：** 活跃
>
> **网站：** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

## 说明 { #description }

URnetwork 是一个去中心化的 VPN 和带宽共享网络。你可以作为社区提供商提供带宽来赚取收益。提供商容器使用你的账户邮箱和密码进行身份验证（二进制程序的 `auth-provide` 子命令），将会话 JWT 存储在 `urnetwork-data` 卷中，然后开始提供服务，无需手动提取令牌。

## 收益估算 { #earning-estimates }

| 指标 | 数值 |
|--------|-------|
| 最低付款额 | 未说明 |
| 付款频率 | 每个周期（每周），需领取 |
| 付款方式 | 加密货币（Bittensor 上的 SN25α） |

> 可在 VPS 和住宅连接上运行。自 2026-10-06 起，按每周周期以 SN25α（Bittensor 子网 25）付款。支持用于多 IP 配置的代理模式。

## 要求 { #requirements }

| 要求 | 数值 |
|-------------|-------|
| 住宅 IP | 否 |
| 最低带宽 | 无 |
| 需要 GPU | 否 |
| 最低存储空间 | 无 |
| 支持的平台 | Docker、Windows、Macos、Linux、Android |

## 设置说明 { #setup-instructions }

### 1. 创建账户 { #1-create-an-account }

在 [URnetwork](https://ur.io/c?bonus=1Q3G19) 注册。

<small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

### 2. 获取凭据 { #2-get-your-credentials }

提供商使用你的 URnetwork 账户邮箱和密码登录。还没有账户？通过 [URnetwork](https://ur.io/c?bonus=1Q3G19) 注册。如果你使用 Google 或 Apple 登录创建了账户，请先为其设置密码：无头提供商没有浏览器，无法完成 SSO 流程。

### 3. 使用 CashPilotClub 部署 { #3-deploy-with-cashpilotclub }

在 CashPilotClub Web UI 中打开 **Catalog**，点击 **URnetwork** 行的 **Add**；或者点击顶栏中的 **+ Add service**，在那里选择它。输入你的邮箱和密码，然后点击 **Deploy URnetwork**。提供商在首次启动时进行身份验证（日志中显示 `Jwt written to /root/.urnetwork/jwt`），将会话保存在 `urnetwork-data` 卷中，然后开始提供服务。

### 4. 获得付款 { #4-get-paid }

URnetwork 以 Bittensor 子网 25 的代币 SN25α 向提供商付款。Settlement v2 积分会不断累积，不会过期。

1. 登录你的 URnetwork 账户并打开 **Earnings**（收益）。订阅门户处理订阅的付款。
2. 绑定你的 Bittensor coldkey，并授权接收付款。
3. 等待自动付款，或在页面显示你符合条件时使用 **Claim now**。两种方式的网络手续费均由 URnetwork 承担。

如需直接领取，请使用一个存有 TAO、可用于支付 EVM gas 的密钥。SN25α 会发送到你的 coldkey。[URnetwork 结算 API](https://ur.io/docs/api/other)

> **以前部署过 URnetwork，却从未赚到钱？** 此修复之前的 CashPilotClub 版本要求填写 `UR_AUTH_TOKEN` 变量，但提供商二进制程序从未读取过它，因此容器只是在未通过身份验证的状态下运行（问题 #344）。升级 CashPilotClub，然后使用你的邮箱和密码，从目录中再次 **Deploy** URnetwork。

## Android 应用 { #android-app }

URnetwork Android 应用初始时是一个 VPN 客户端，**Provide mode**（提供模式）设为 **Never**（从不）。在你开启提供功能之前，仅安装并登录该应用不会共享任何内容，也不会赚取任何收益：

1. 打开 **Account > Settings > Provide mode**，选择 **Always**（始终）。（**Auto** 仅在你自己的 VPN 处于连接状态时公开共享；**Network** 仅与你自己的设备共享。）在其正下方，除非你愿意消耗移动数据流量，否则请让 **Allow providing on cellular network**（允许通过蜂窝网络提供）保持关闭。
2. 在 **Settings > General** 下，开启 **Ignore battery optimizations**（忽略电池优化），以免 Android 停止后台共享。
3. 打开 **Earnings**（收益）并绑定一个 Bittensor 钱包，以便向你发送付款。

开启 Provide mode 后，其他人的流量会通过你的网络连接传输。

## Docker 配置 { #docker-configuration }

- **镜像：** `bringyour/community-provider:g4-latest`（[提供商文档](https://docs.ur.io/provider)称其为最稳定的发布通道）
- **平台：** linux/amd64、linux/arm64

### 环境变量 { #environment-variables }

| 变量 | 标签 | 必填 | 机密 | 说明 |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | 是 | 否 | 你的 URnetwork 账户邮箱 |
| `UR_PASSWORD` | Password | 是 | 是 | 你的 URnetwork 账户密码（不含空格）；供 `auth-provide` 使用，会话会持久保存在卷中 |
