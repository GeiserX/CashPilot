---
source_hash: ea0673c5d2ac
---
# EarnApp { #earnapp }

> **类别：** 带宽共享 | **状态：** 活跃
>
> **网站：** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

!!! danger "EarnApp 禁止 CashPilotClub 的运行方式：请先阅读"

    EarnApp 的帮助中心明确指出：**“严禁在虚拟机（VM）、Docker
    容器或托管服务上安装 EarnApp。”** 它将
    **个人或家庭服务器**以及**“任何用于商业或
    变现目的的设备”**列为禁止环境，并表示处罚是
    **账户被终止，恕不另行通知**，且所有**待处理
    付款均被取消**。

    CashPilotClub 将每项服务都部署为 Docker 容器，通常部署在家庭
    服务器上。**通过 CashPilotClub 部署 EarnApp 意味着你在知情的情况下接受
    这一风险。** 保留本指南是为了让你在知情的情况下作出决定，而不是让
    风险隐藏在注册链接背后。

    EarnApp 通过自己的安装程序支持普通台式机、笔记本电脑、手机和 Raspberry Pi。
    如果你想用它赚取收益，这条途径不会让你的账户和余额面临风险，
    但 CashPilotClub 无法对其进行管理。

## 说明 { #description }

Bright Data 的 EarnApp 让你出售未使用的带宽来赚取被动收入。Bright Data 是全球最大的代理网络，为《财富》500 强企业的数据采集提供支持。

## 收益估算 { #earning-estimates }

| 指标 | 数值 |
|--------|-------|
| 最低付款额 | $10 |
| 付款频率 | 按需申请（可自动兑换：PayPal 最低 $10、Wise 最低 $10、Amazon 最低 $50） |
| 付款方式 | Paypal、Amazon 礼品卡、Wise |

> 高度依赖地点。美国和欧洲 IP 的收益最高。收益随消耗的带宽而增长。

## 提现 { #cashing-out }

只需开启一次自动兑换，此后每当余额达到所选方式的最低金额，EarnApp 就会自动付款：PayPal $10、Wise $10、Amazon $50。PayPal 付款来自 Bright Data Ltd。2026 年 10 月，一笔 PayPal 付款的到账金额比兑换的余额低约 2%。

## 要求 { #requirements }

| 要求 | 数值 |
|-------------|-------|
| 住宅 IP | 是 |
| 每个账户的设备数 | 15 |
| 最低带宽 | 无 |
| 需要 GPU | 否 |
| 最低存储空间 | 无 |
| 支持的平台 | Docker、Windows、Macos、Linux、Android |

## 设置说明 { #setup-instructions }

### 1. 创建账户 { #1-create-an-account }

在 [EarnApp](https://earnapp.com/i/TSMD9wSm) 注册。

<small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

### 2. 生成节点 UUID { #2-make-a-node-uuid }

每台设备都需要自己的 UUID：`sdk-node-` 后接 32 个小写十六进制字符。用以下命令生成一个：

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

在每台机器上使用新的 UUID。两个使用相同 UUID 的容器会被计为一台设备。

### 3. 使用 CashPilotClub 部署 { #3-deploy-with-cashpilotclub }

在 CashPilotClub Web UI 中打开 **Catalog**，点击 **EarnApp** 行的 **Add**；或者点击顶栏中的 **+ Add service**，在那里选择它。将 UUID 粘贴到 **Node UUID**，然后点击 **Deploy EarnApp**。

### 4. 将设备关联到你的账户 { #4-link-the-device-to-your-account }

这一步很容易被忽略，而一旦忽略就会让你损失收益。从未关联的节点
仍会运行并传输流量，但 EarnApp 会把它赚到的收益记到设备上，而不是记到
你名下。你的余额不会变化，所以看起来就像节点没有赚到钱。

部署后，CashPilotClub 会在部署结果中显示设备链接。
你也可以在容器日志中找到它（`docker logs cashpilot-earnapp`）。
通过代理运行的副本有自己的 UUID，并以 `cashpilot-earnapp-p<proxy id>` 运行，因此
它的链接在该容器的日志中（`docker logs cashpilot-earnapp-p<proxy id>`）。
Docker 会保留容器启动以来的每条日志，因此部署结果消失后
链接仍然在那里。
登录 EarnApp 后，为每台设备打开一次该链接。页面应显示
“Device successfully linked”。

要检查关联情况，请打开 EarnApp 仪表板中的 **Passive income**。你运行的每台设备都应
出现在列表中。如果缺少某台设备，说明它尚未关联。晚些再关联也没有问题：它在未关联期间
赚到的收益会在关联时转入你的余额。我们自己的一个节点曾在未关联状态下运行了
95 天，关联后，整个期间的收益一次性全部加入了余额。

每次使用新 UUID 重新部署后，都要再次关联。保留 UUID 的重新部署无需执行任何操作。

## Docker 配置 { #docker-configuration }

- **镜像：** `drumsergio/cashpilot-earnapp:1.665.73-r3`，CashPilotClub 自有镜像
- **平台：** linux/amd64、linux/arm64、linux/arm/v7

该镜像不包含 Bright Data 代码。首次启动时，它会从 Bright Data 的 CDN 下载固定版本的
EarnApp 构建，检查其 sha256，并将其缓存到 `earnapp-data` 卷中，因此
首次启动需要能够访问该 CDN。`EARNAPP_UUID` 必须是 `sdk-node-` 后接 32 个
小写十六进制字符，也就是 `earnapp showid` 打印的格式。如果 `earnapp run` 退出，
镜像会在同一个容器内重启它，并在日志中说明这一点：容器本身会继续运行。
EarnApp 从不归还内存，其占用会随流量增长，因此该镜像还会在
`earnapp run` 的内存用量达到容器内存上限的四分之三时重启它：在 CashPilotClub 设置的
256 MB 上限下，这个阈值是 192 MB。从 `fazalfarhan01/earnapp:lite` 迁移的设备会保留其
UUID 和卷。

固定版本有一个例外：Bright Data 的 CDN 只保留其安装程序当前提供的构建。
如果固定构建已被删除，且卷中没有缓存副本，镜像会改为运行安装程序
指定的构建，只根据 CDN 自己未签名的 `.sha256` 文件进行检查，并在
每次启动时记录它这样做了。固定构建的缓存副本会在每次启动时根据固定值进行检查。请参阅
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md 的 Upgrades 部分。

如果你需要另一个镜像，请在部署表单的 **Advanced** 框中填写。对于 `venatum/earnapp`，
只有 `lite` 标签可用：`venatum/earnapp`（`latest`）和 `venatum/earnapp:debian` 会启动
systemd，需要特权容器，因此 CashPilotClub 会拒绝它们，正如它拒绝任何
启动 init 系统的镜像一样。

### 环境变量 { #environment-variables }

| 变量 | 标签 | 必填 | 机密 | 说明 |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | 是 | 否 | 你的 EarnApp 节点 ID：sdk-node- 后接 32 个小写十六进制字符，格式与 'earnapp showid' 打印的一致 |
