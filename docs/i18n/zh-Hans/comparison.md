---
source_hash: db2bae11fa9c
---
# CashPilotClub 与同类项目的比较 { #how-cashpilot-compares }

本页把 CashPilotClub 与其他在 Docker 中运行多个被动收入应用的开源项目进行比较。我们在 2026-12-09 检查了每个项目：它的最新提交和版本、星标数，以及它仍会启动的已失效提供商。当天我们还重新核对了 IGM 和 CashFactory 的每个单元格。money4band 和 HA 加载项两列描述的是下文列出的版本，我们在 2026-11-04 核对了它们。CashPilotClub 一列核对于 2026-11-28，InternetIncome 一列核对于 2026-12-09。关于其他项目的每个单元格都链接到其信息来源文件，并固定在某个提交上，方便你自己核对。如果某个单元格有误或已过时，请[提交 issue](https://github.com/GeiserX/CashPilot/issues)。

## 参与比较的项目 { #projects-compared }

| 项目 | 我们检查的内容 | 2026-12-09 的星标数 | 许可证 |
|---|---|---|---|
| [money4band][m4b-tree] | 版本 5.0.0，标签提交 `af9d903`（2026-07-25） | 476 | GPL-3.0 |
| [income-generator][igm-tree]（IGM） | 版本 3.0.0-beta.10，标签提交 `79f0193`（2026-12-04），外加 README 中关于其闭源二进制文件的说法 | 245 | 专有，[自有许可证 v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` 位于 `91c3389`（2026-12-07） | 259 | 没有 LICENSE 文件。[README][ii-license] 允许复制原版，禁止分发修改后的副本 |
| [CashFactory][cf-tree] | `main` 位于 `0ff4bd0`（2025-04-08） | 410 | [LICENSE][cf-license-file] 文件是 GPL-3.0，但 [README][cf-license] 禁止分发修改后的副本 |
| [home-assistant-passive-income][ha-tree]（HA 加载项） | 版本 2.0.6，`bf4b9f4`（2026-11-03） | 106 | Unlicense |
| CashPilotClub | `main` 上的当前目录：它这一列中的计数是自动生成的，所以会随每次目录变更而变化 | 91 | GPL-3.0 |

我们检查时，money4band 有两条代码线。它的默认分支 `main`（`3bfafb1`）当时是 4.x 代码，而版本 5.0.0 构建自一段单独的历史。此后 `main` 已转到 5.x。它现在位于 `de001e9`（2026-11-23），比版本 5.1.2 晚三个提交。本页比较的是版本 5.0.0。

IGM 的 Web UI、机群管理和安装程序二进制文件都是闭源的，不在它的仓库中。凡是依赖这些内容的单元格，都会注明“README 声称”，并链接到 README 中的对应行。IGM 一列中的其他内容都来自仓库里的 shell 脚本和 compose 文件。

未纳入比较：[earning-machine](https://github.com/jf-m/earning-machine) 和 [passiveMachine](https://github.com/Xpl0itU/passiveMachine) 自 2024 年以来没有任何提交。GitHub 搜索没有找到其他仍在维护、能运行不止一个应用的项目，只有单应用镜像。

## 简短版本 { #short-version }

- **InternetIncome、money4band、IGM，以及自 v1.69.0 起的 CashPilotClub，都能通过代理在多个 IP 上赚钱。** 前三者为每个代理运行一次每个应用，代理也是 InternetIncome 的主要功能。CashPilotClub 为工作节点上已部署的服务运行额外副本，每个副本都经由一个 SOCKS5、HTTP CONNECT 或 Tailscale 出口节点代理（[代理副本](proxies.md)）。
- **InternetIncome 能启动 25 个应用，IGM 能启动 20 个，CashPilotClub 的工作节点能启动 <!-- n:docker -->31<!-- /n --> 个。** CashPilotClub 跟踪的服务总数更多（<!-- n:live -->63<!-- /n --> 个），因为它还跟踪自己不运行的浏览器扩展、桌面和 GPU 服务。自 v1.64.0 起，它还能把你指定的任何镜像作为[自定义服务](custom-services.md)运行。
- **money4band 和 IGM 会替你领取每日奖励，CashPilotClub 不会。** money4band 和 IGM 用 Watchtower 让应用镜像保持最新。在 money4band 中，Watchtower 持有 Docker socket。在 IGM 中，IGM Guard 完成切换后，Watchtower 经由 socket 代理访问；Guard 关闭时，它持有 socket。自 v3.2.1 起，CashPilotClub 有自己的每日检查，经由它的 socket 代理进行。新安装会自行更新，升级安装则以关闭该检查的状态开始。它会跳过按摘要固定的镜像。新构建失败时，它会重新启动旧容器；如果这也失败，它会告诉你。
- **CashPilotClub 是这里唯一一个从你的提供商账户读取余额并保留历史记录的项目。** money4band 5.0.0 显示的是来自它自己目录的估算值，而不是你的账户数据。其他项目则链接到各提供商的仪表板。
- **CashPilotClub 是这里唯一一个用一个 UI 管理多台服务器的开源项目。** IGM 的 README 声称有机群管理，但那部分代码在它的闭源二进制文件中。
- **CashPilotClub（自 v1.70.0 起）和 IGM（自 3.0.0-beta.10 起，2026-12-04）默认让收益应用容器无法访问你的 LAN，但有一些限制。** 在 IGM 中，该默认设置适用于新安装以及尚无任何 IGM 应用的安装。已在运行 IGM 应用的安装会保持关闭，直到你开启 IGM Guard（[版本说明][igm-release]、[代码][igm-guard-mode]）。在 CashPilotClub 中，它对新安装以及没有任何收益应用位于 Docker 默认网桥上的升级安装开启。如果升级安装的收益应用已经位于该网桥上，它们会一直留在那里，直到你开启隔离；而你在 `CASHPILOT_CONTAINER_NETWORK` 中指定的网络不会获得 CashPilotClub 的隔离墙（[隔离](isolation.md#modes)）。自 2.0.7 起，Mysterium 也在隔离墙之后运行；通过 2.0.6 及更早版本部署的节点会留在主机网络上，不受隔离墙保护，直到你重新部署它（[隔离墙之后的 Mysterium](mysterium-fence.md)）。
- **这里的其他每个项目仍会启动 IPRoyal Pawns，而它已在 2026 年终止带宽共享（[Pawns][pawns-end]）。** IGM 仍提供 5 个已失效的提供商，InternetIncome 有 4 个，money4band 5.0.0 有 3 个（5.1.2 中为 1 个），CashFactory 有 2 个，HA 加载项有 1 个（[见下方对应行](#side-by-side)）。CashPilotClub 持续维护自己的目录：它会隐藏每个被它标记为已失效的提供商，并拒绝部署。[已停止的服务](discontinued-services.md)给出了其中大多数的原因。每周一次的检查会查找已失灵的提供商链接（[工作流][cp-liveness]）。

## 逐项对比 { #side-by-side }

CashPilotClub 一列描述的是 `main` 上的当前目录，而不是某个版本：它的计数由目录生成，所以在两个版本之间，这些计数可能描述的是尚未发布的代码。这一列的每个单元格都很简短，[表格下方的说明](#cashpilot-notes)给出了细节和代码链接。其他列描述的是上表中的提交。

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | HA 加载项 |
|---|---|---|---|---|---|---|
| 能启动的应用（见[我们如何计数](#how-we-counted)） | 工作节点运行 <!-- n:docker -->31<!-- /n --> 个，另加[自定义镜像](custom-services.md)；总共跟踪 <!-- n:live -->63<!-- /n --> 个 | 15 个（[目录][m4b-catalog]）。README 说是 35 个，这个数字[包括][m4b-readme-35]社区应用和已弃用的应用 | 20 个（[apps.json][igm-apps]） | 25 个（[脚本][ii-script]） | 11 个（[compose 文件][cf-compose]） | 10 个（[加载项文件夹][ha-tree]） |
| 仍会启动的已失效提供商（见[我们如何计数](#how-we-counted)） | 无。被标记为已失效、已损坏或已弃用的提供商会被隐藏，部署时会被拒绝（[代码][cp-undeployable]） | 15 个中的 3 个：IPRoyal Pawns、BearShare 和 PacketShare（[目录][m4b-catalog]）。版本 5.1.2 弃用了 BearShare 和 PacketShare，但仍会启动 Pawns（[5.1.2][m4b-512-pawns]） | `apps.json` 中 20 个里的 5 个：Pawns、Peer2Profit、SpeedShare、GagaNode 和 WizardGain（[apps][igm-apps]）。它的 compose 文件还仍然定义了 BearShare 和 PacketShare，总共 7 个（[compose][igm-bearshare]、[compose][igm-packetshare]） | 25 个中的 4 个：Pawns、PacketShare、Peer2Profit 和 WizardGain（[脚本][ii-pawns]、[2][ii-packetshare]、[3][ii-p2p]、[4][ii-wizardgain]）。它的 Depin 块还会登录 Gradient，而 Gradient 的节点奖励已在 2025 年 8 月终止（[脚本][ii-depin]） | 11 个中的 2 个：Pawns 和 Peer2Profit（[compose][cf-dead]） | 10 个中的 1 个：Pawns（[加载项][ha-pawns]） |
| 安装方式 | Docker Compose：一个 UI，外加每台服务器上一个工作节点（[机群](fleet.md)） | Python CLI，或一个会写出 compose 文件的预构建二进制文件（[版本][m4b-tree]） | `curl \| sh` 安装程序（[README][igm-install]），它会下载一个闭源二进制文件，只用同一版本中的 SHA256SUMS 文件进行校验（[安装程序][igm-installer-sums]） | 一个 1,788 行的 bash 脚本，调用 `sudo docker run`（[脚本][ii-script]） | 一个静态 compose 文件，外加用 sudo 运行的 `setup.sh`（[设置][cf-setup]） | 一个 Home Assistant 加载项仓库；需要 Home Assistant OS 或 Supervised |
| 多台服务器，一个视图 | 是（[机群](fleet.md)） | 否，每台设备一个堆栈 | README 声称是，在闭源二进制文件中（[README][igm-features]） | 否 | 否 | 否 |
| 多个代理或 IP | 是，通过 SOCKS5、HTTP CONNECT 或 Tailscale 出口节点代理（[代理副本](proxies.md)、[说明](#cashpilot-notes)） | 是（[README][m4b-features]、[代码][m4b-multiproxy]） | 是（[README][igm-features]、[compose][igm-proxy]） | 是，这是它的主要功能（[README][ii-readme-top]） | 否 | 否 |
| 收益 | <!-- n:collectors -->21<!-- /n --> 个采集器从你的提供商账户读取余额并保留历史记录 | 基于目录范围的估算值，而不是账户数据（[代码][m4b-earnings]） | 在脚本中未发现 | 无 | 无 | 无 |
| 付款 | 余额下降时提议记录一笔付款，并在你确认后记录它（[schema][cp-payouts]） | 无 | 无 | 无 | 无 | 无 |
| 领取每日奖励 | 否 | 是，通过边车容器（[README][m4b-features]） | 是（[README][igm-features]、[compose][igm-sidecars]） | 否 | 否 | 否 |
| 静态存储的凭据 | 在 UI 的数据库中加密（Fernet）。自 v3.1.0 起，密钥可以放在数据文件夹之外，作为 Docker secret 或来自密钥管理器（[说明](#cashpilot-notes)） | 加密（Fernet）；密钥文件位于数据目录中（[代码][m4b-crypto]） | 加密（用 openssl 进行 AES-256）；密钥文件就在保险库旁边（[代码][igm-encryptor]） | 在 `properties.conf` 中是明文；有些密码作为 `docker run` 参数传递（[脚本][ii-password-arg]） | 在 `.env` 中是明文（[文件][cf-env]） | 加载项选项，由 Supervisor 存储在 `/data/options.json` 中（[HA 文档][ha-options]） |
| 收益应用容器设置 | 移除 capability，目录授予的除外；`no-new-privileges`，进程数（pids）限制；拒绝特权模式（[说明](#cashpilot-notes)） | 每个非特权服务都设置了 `no-new-privileges`（[代码][m4b-nnp]）；代理容器是特权容器，带 `NET_ADMIN`（[模板][m4b-tun]） | 应用服务上什么都没设置；Mysterium 获得 `NET_ADMIN`（[compose][igm-hosting-myst]）；代理容器获得 `NET_ADMIN`，带 `no-new-privileges` 和进程数限制（[compose][igm-proxy]） | Ebesucher 以 `seccomp=unconfined` 运行（[脚本][ii-seccomp]）；代理容器和 Mysterium 获得 `NET_ADMIN` | 什么都没设置 | 没有任何加载项要求特权模式、主机网络或 Docker API 访问（[示例配置][ha-config]） |
| Docker socket 挂载到 | socket 代理（它会过滤每一次调用），以及在你迁移较旧的安装时一个只运行一次的容器（[说明](#cashpilot-notes)） | Watchtower（[模板][m4b-watchtower]） | IGM Guard 开启时（新安装的默认设置）：内部网络上的一个 socket 代理（sockguard），由 Watchtower 调用（[compose][igm-sockguard]）。如果该切换失败，IGM 会说明这一点，Watchtower 则继续持有原始 socket（[代码][igm-guard-switch]）。Guard 关闭时：Watchtower，挂载的是原始 socket（[compose][igm-watchtower-raw]）。Watchtower 的根文件系统是只读的，并设置了 `no-new-privileges`（[compose][igm-watchtower]） | 四个重启辅助容器（[脚本][ii-sock-helper]）和 Watchtower（[脚本][ii-watchtower]） | Portainer，在所有网络接口上发布 8000、9000 和 9443 端口（[compose][cf-portainer]），以及两个 Watchtower（[compose][cf-watchtower-ps]、[compose][cf-watchtower-efm]） | 无 |
| 镜像标签 | 工作节点能部署的每个目录内收益应用镜像（<!-- n:docker -->31<!-- /n --> 个中的 <!-- n:digest_pinned -->31<!-- /n --> 个）都按摘要固定，并由一项测试检查（[测试][cp-pin-test]）。[自定义服务](custom-services.md)可以使用不带摘要的标签 | 所有 15 个应用镜像都使用 `:latest`（[示例][m4b-image]）；代理容器固定为 v2.6.0，Watchtower 固定为 `:1` | 大多没有标签，所以 Docker 使用 `latest`（[compose][igm-hosting]）。少数应用从 `apps.json` 获得标签，例如 EarnApp 在所有平台上的 `:alpine` 和 Traffmonetizer 的 ARM 标签（[apps][igm-apps]） | 大多是 `:latest`（[示例][ii-seccomp]）；EarnApp 为 `:lite`，在 amd64 上通过代理运行时 Honeygain 固定为 0.6.6（[脚本][ii-honeygain]），Traffmonetizer 在 ARM 上使用按架构区分的标签；Watchtower 为 `:nightly` | `:latest` 或没有标签，EarnApp 的 `:lite` 除外（[compose][cf-compose]） | 每个加载项一个版本，由每日 CI 任务更新（[工作流][ha-bump]、[示例][ha-dockerfile]） |
| 应用镜像更新 | 自 v3.2.1 起，每日检查一次，你可以按机群、机器或应用设置：关闭、仅通知或自动更新。新安装从自动更新开始，升级安装从关闭开始。按摘要固定的镜像会被跳过。新容器如果在 2 分钟内失败，会被旧容器替换；如果旧容器无法启动，会告诉你（[镜像更新](image-updates.md)、[代码][cp-image-updates]） | Watchtower（[模板][m4b-watchtower]） | Watchtower，每 4 小时一次（[compose][igm-watchtower]） | Watchtower，每天一次，如果你开启的话（[脚本][ii-watchtower]） | 两个 Watchtower，各自只负责一个应用：PacketStream（[compose][cf-watchtower-ps]）和 EarnFM（[compose][cf-watchtower-efm]）；其他 9 个应用不会更新 | Home Assistant 的加载项更新 |
| LAN 隔离 | 对新的 Docker 安装默认开启，在 Podman 上则不会（[隔离](isolation.md#lan-isolation-by-default)、[说明](#cashpilot-notes)） | 自有网桥子网（[配置][m4b-subnet]），但它不会阻止访问 LAN | IGM Guard，自 3.0.0-beta.10 起对新安装默认开启。一个防火墙表会丢弃发往私有地址段、tailnet 地址段、链路本地元数据以及主机的流量（[代码][igm-guard]）。已在运行 IGM 应用的安装会保持关闭，直到你开启它（[代码][igm-guard-mode]、[版本说明][igm-release]） | 未发现 | 未发现 | 未发现 |
| ARM | arm64 的 UI 和工作节点，每次部署前都会检查平台（[ARM](arm.md)） | arm64 和 armv7 二进制文件（[版本][m4b-release]） | README 声称支持 amd64 和 arm64，有限支持 arm32，并会设置 QEMU（[README][igm-arch]） | 对只有 amd64 的镜像需要 binfmt 模拟（[README][ii-arm]） | README 说它不能在 Raspberry Pi 上运行（[README][cf-raspberry]） | 因加载项而异；ProxyRack 只支持 amd64（[配置][ha-proxyrack]） |
| UI | Web UI，另有 Desktop、Android、MCP 和 Home Assistant 客户端 | CLI、菜单，以及一个默认绑定到 127.0.0.1 的本地 Web 仪表板（[代码][m4b-bind]） | CLI、菜单，以及据 README 所说一个在 4747 端口、可从 LAN 访问的 Web UI（[README][igm-webui]） | 无，只是一个脚本 | 80 端口上的一个书签页面，外加 Portainer（[README][cf-ui]） | Home Assistant 加载项面板 |
| 最新版本 | v3.6.0，2026-12-08 | 5.1.2，2026-11-20。本页比较的是 5.0.0 | 3.0.0-beta.10，2026-12-04 | 没有带版本号的发布 | v1.10，2024-07-17 | 2.0.10，2026-11-17。本页比较的是 2.0.6 |
| 应用之外的对外调用 | 更新检查、公网 IP 查询、汇率和链上余额（[说明](#cashpilot-notes)） | 访问 GitHub releases 进行更新检查（[代码][m4b-updater]）；访问 Docker Hub 和 ghcr.io 检查镜像标签（[代码][m4b-registry]）；在你运行 IP 检查时，访问 `api.ipify.org`、`ifconfig.me` 或 `icanhazip.com` 获取你的公网 IP，并通过明文 HTTP 访问 `ip-api.com` 获取 IP 评分（[代码][m4b-ipscore]） | 访问 GitHub releases（[代码][igm-version]）；访问 `api.ipify.org`、`ifconfig.me` 或 `icanhazip.com` 获取你的公网 IP（[代码][igm-ifconfig]）；通过明文 HTTP 访问 `ip-api.com` 获取 IP 评分（[代码][igm-ipscore]）。闭源二进制文件未经检查 | 未发现 | 未发现 | 未发现 |

### 关于 CashPilotClub 一列的说明 { #cashpilot-notes }

- **多个代理或 IP。** 自 v1.69.0 起，CashPilotClub 会为已部署在工作节点上的服务运行额外副本，每个副本都经由自己的代理。SOCKS5 和 HTTP CONNECT 只承载 TCP：隧道只放行发往代理端口的 TCP，所以 SOCKS5 的 UDP 中继会被丢弃。Tailscale 出口节点也承载 UDP。收益应用与一个隧道容器共享网络命名空间（[代码][cp-proxy-deploy]）。该命名空间只放行回环、隧道以及隧道自身到代理的连接：发往其地址和端口的 TCP，或 tailscaled 标记的数据包（[隧道防火墙][cp-tunnel-fw]）。自 v3.2.1 起，持有 `NET_ADMIN`、`NET_RAW` 或 `/dev/net/tun` 的副本会在一个内部网络上获得自己的命名空间，其唯一出口是一道网关。网关在它自己的命名空间中应用这些规则，副本无法触及（[隔离的隧道](proxies.md#copies-that-need-net_admin-or-net_raw)）。所以代理失效时，收益应用会停止，而不会泄漏流量（[工作原理](proxies.md#how-it-works)）。如果服务需要主机网络、发布端口、GPU、`/dev/net/tun` 以外的主机设备或 `SYS_ADMIN`，或者其条款禁止使用代理或容器，它就无法通过代理运行。副本也不能与原服务共享主机文件夹。自 v3.2.1 起，`NET_ADMIN`、`NET_RAW` 和 `/dev/net/tun` 在所有者逐项勾选后即可运行；此前每一项都会被拒绝。条款可能导致账户被暂停的服务（Honeygain）以前可以直接运行，现在也需要勾选。所以自 v3.2.1 起，<!-- n:docker -->31<!-- /n --> 个收益应用中有 <!-- n:noproxy -->15<!-- /n --> 个只能用服务器自己的 IP 赚取收益（[无法通过代理运行的服务](proxies.md#what-cannot-run-through-a-proxy)）。
- **收益。** 有些采集器需要从你的浏览器复制的 cookie 或令牌，其中一些会过期。各服务的指南会说明是哪些。
- **静态存储的凭据。** 默认情况下，UI 把加密密钥文件放在与数据库相同的数据卷中（[代码][cp-fernet]）。自 v3.1.0 起，`CASHPILOT_ENCRYPTION_KEY_FILE` 可以把密钥移出该数据卷，例如移到 Docker secret 或密钥管理器中。此时，如果密钥无法解密任何已存储的凭据，UI 会拒绝启动（[指南](encryption-key.md)）。收益应用的凭据以容器环境变量的形式到达每个工作节点，所以默认情况下它们在该工作节点的 Docker 配置中是明文（`docker inspect`）。自 v3.1.0 起，设置 `CASHPILOT_EARNER_SECRETS=file` 后，工作节点会把大多数目录内收益应用的密码排除在该配置之外（[指南](earner-secrets.md)）。
- **收益应用容器设置。** 工作节点移除所有 capability，然后加回目录为该服务列出的那些。它设置 `no-new-privileges` 和进程数（pids）限制，并拒绝特权容器（[代码][cp-hardening]、[代码][cp-privileged]、[安全默认设置](security-defaults.md)）。Mysterium 在隔离网桥上的自有网络命名空间中运行，带 `NET_ADMIN`、`SETUID` 和 `SETGID`，使用按摘要固定的镜像（[目录][cp-myst]）。可选的 gVisor 运行时可以再加一层用户空间内核（[运行时](security-defaults.md#container-runtimes-gvisor-where-it-works)）。
- **Docker socket。** 自 v1.71.0 起，工作节点不再持有 socket。socket 由 socket 代理持有：`drumsergio/cashpilot-socket-proxy`，sockguard 策略已内置在镜像中（[compose][cp-sock]）。起控制作用的是它的过滤。它的 `:ro` 挂载则不起作用，因为对 Unix socket 的只读绑定仍然允许使用完整的 Docker API。工作节点获得一个经过过滤的副本，它拒绝特权容器、对 `/` 或 socket 的绑定，以及目录之外的 capability 或设备（[socket 代理](security-defaults.md#docker-socket-proxy)）。收益应用从不获得 socket（[代码][cp-mounts]）。自 sockguard 2.4.10 起，代理只按列出的主机路径本身进行绑定，所以在允许的文件夹中放置的符号链接不会通向任何地方；自 v4.0.2 起，`cashpilot-socket-proxy` 会在启动时拒绝 `CASHPILOT_PROXY_BIND_MOUNTS` 和 `CASHPILOT_COMPOSE_DIR` 中的嵌套路径（[详情](security-defaults.md#docker-socket-proxy)）。TrueNAS 和 Cosmos 的应用条目，以及在代理模板出现之前安装的 Unraid 工作节点，仍会把原始 socket 挂载到工作节点中（[应用商店](app-stores.md)）。
- **LAN 隔离。** 自 v1.70.0 起，对新安装以及没有任何收益应用位于 Docker 默认网桥上的升级安装默认开启。工作节点把收益应用放到它自己的网桥上，并为该网桥写入一个防火墙表（[代码][cp-fence]）。该表丢弃发往私有地址段、tailnet 地址段、云元数据、主机已连接的子网以及主机本身的流量。开启公网 IP 检测时，它还会丢弃发往家庭公网 IP 的流量（[隔离](isolation.md#lan-isolation-by-default)）。收益应用已经位于默认网桥上的升级安装会一直留在那里，直到你按下 **Turn on isolation** (开启隔离)。`CASHPILOT_ISOLATION=off` 会关闭它。设置了 `CASHPILOT_CONTAINER_NETWORK` 时，CashPilotClub 不为该网络写入隔离墙，防火墙规则由你负责。在 Podman 上没有隔离墙，机群页面会注明这一点（[模式](isolation.md#modes)、[代码][cp-fence-mode]）。自 2.0.7 起，Mysterium 也受隔离墙保护。通过 2.0.6 及更早版本部署的节点会留在主机网络上，直到你重新部署它（[隔离墙之后的 Mysterium](mysterium-fence.md)）。有一项检查可以显示收益应用能访问到什么（[检查](isolation-check.md)）。
- **对外调用。** 除应用本身之外，CashPilotClub 会访问：
    - GitHub releases，每天一次，用于更新检查（`CASHPILOT_UPDATE_CHECK=off` 可停止，[代码][cp-update]）。
    - `api.ipify.org`、`ifconfig.me` 或 `icanhazip.com`，每个工作节点每小时一次，以获取其公网 IP（`CASHPILOT_EGRESS_DETECT=off` 可停止，[代码][cp-egress]）。
    - CoinGecko 和 Frankfurter，用于汇率（[代码][cp-rates]）。
    - mempool.space、api.kaspa.org 以及公共的 Ethereum、Ethereum Classic、Polygon 和 Solana RPC 节点，用于[链上余额](onchain.md)。
    - iptoasn.com，用于 CashPilotClub 的网络名称表，最多每周一次，在有工作节点开启了[活动](activity.md#network-names-and-countries)或 IP 检查未关闭时访问（[代码][cp-ipgeo]）。
    - GitHub (raw.githubusercontent.com)、check.torproject.org 和 spamhaus.org，用于 [IP 质量](ip-quality.md)列表，最多每天一次（Tor 列表每 6 小时一次）。不会发送任何出口 IP 地址。设置 → IP 检查 → 关闭 可停止这些访问。
    - proxycheck.io、api.ipapi.is 和 api.abuseipdb.com，仅在所有者把 IP 检查设为在线时访问。每个服务都会收到它所检查的出口 IP 地址（[IP 质量](ip-quality.md#the-online-services)）。
    - 各提供商，用于采集器。

    仪表板自行提供字体和 Chart.js，所以浏览页面时不会访问任何 CDN。

在我们读过的代码中，没有任何项目发送使用情况遥测数据。IGM 的闭源二进制文件无法读取。

这里的每个项目都以环境变量的形式把应用凭据传给容器，InternetIncome 还把其中一些作为命令参数传递，所以在运行这些应用的主机上，它们在 Docker 的容器配置中是明文（`docker inspect` 中的 `Env` 和 `Args`），任何拥有 Docker 访问权限的人都能读取。自 v3.1.0 起，CashPilotClub 可以选择把大多数目录内收益应用的密码排除在该配置之外（见 CashPilotClub 的说明）。“静态存储的凭据”一行只描述存储下来的那份副本。

## 我们如何计数 { #how-we-counted }

- **CashPilotClub。** 目录中状态为 active 或 beta 且带有 Docker 镜像的服务，不计 GPU 算力和矿池。本页上的数字来自 `cashpilot-tools-catalog generate-readme-tables`，如果它出现偏差，CI 会失败。
- **money4band 5.0.0。** `config/catalog/supported/` 中每个应用一个 JSON 文件：15 个。README 中的“35 apps”还计入了默认关闭的社区目录（[配置][m4b-community]）、没有 Docker 镜像的应用以及已弃用的应用。
- **IGM。** `apps.json` 中的条目：20 个，全部启用。代理容器、Watchtower 和领取奖励的边车容器不计入。
- **InternetIncome。** `internetIncome.sh` 中每个 `# Starting ... container` 注释块，代理和 Watchtower 的块除外：26 个。Ebesucher 的 Chrome 和 Firefox 块算一个应用，EarnFM 和 EarnFM Fleetshare 也算一个，因为它们使用同一个 EarnFM 账户。Depin 扩展块会启动 Grass 和 Gradient（[脚本][ii-depin]），算两个应用。总计 25 个。README 的表格列出了 30 个应用，其中一些只有注册链接。
- **CashFactory。** `docker-compose.yml` 中的赚钱服务：11 个。Portainer、Web 服务器和两个 Watchtower 不计入。有一个服务被注释掉了。
- **HA 加载项。** 带有配置文件的加载项文件夹：10 个。其中九个使用 `config.yaml`，EarnFM 使用 `config.yml`（[EarnFM][ha-earnfm]）。
- **已失效的提供商。** 如果我们的[已停止的服务](discontinued-services.md)页面把某个提供商列为已失效，它就算作已失效。Pawns 也计入：它自己的页面说它不再提供带宽共享（[Pawns][pawns-end]）。我们在 2026-12-09 检查了每个列表。

我们没有检查每个列表上的每个应用是否仍在付款。

[m4b-tree]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28
[m4b-release]: https://github.com/MRColorR/money4band/releases/tag/5.0.0
[m4b-catalog]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported
[m4b-readme-35]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L114-L116
[m4b-features]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L98-L102
[m4b-multiproxy]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/multiproxy.py
[m4b-earnings]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/apps/earnings.py#L36-L48
[m4b-crypto]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/core/crypto.py#L20-L22
[m4b-nnp]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/compose_builder.py#L459-L462
[m4b-tun]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L54-L67
[m4b-watchtower]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L78-L97
[m4b-image]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported/HONEYGAIN.json
[m4b-subnet]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L362
[m4b-community]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L375-L381
[m4b-bind]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/api/server.py#L613-L624
[m4b-updater]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/updater.py#L165-L168
[m4b-registry]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/checker.py#L15-L16
[m4b-ipscore]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/ip_scorer.py#L24-L30
[m4b-512-pawns]: https://github.com/MRColorR/money4band/blob/eebbdd410131e4b0fd4c9f9d49f84dc60e6a0e3d/config/catalog/supported/IPROYALPAWNS.json

[igm-tree]: https://github.com/XternA/income-generator/tree/79f019398b3c5aceecd9a4c00431a21986f7a7e5
[igm-license]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/LICENSE
[igm-apps]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/apps.json
[igm-features]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L28-L37
[igm-install]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L49
[igm-webui]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L79
[igm-arch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L126-L132
[igm-installer-sums]: https://github.com/XternA/income-generator/blob/662225aa9ca009a991d1c6247a369ef20adc6850/install.sh#L291-L302
[igm-proxy]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.proxy.yml#L1-L48
[igm-sidecars]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.service.yml
[igm-hosting]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml
[igm-hosting-myst]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L105-L116
[igm-watchtower]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L1-L40
[igm-encryptor]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/encryptor.sh#L15-L22
[igm-version]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/version.sh#L8
[igm-ifconfig]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/network.sh#L8-L15
[igm-release]: https://github.com/XternA/income-generator/releases/tag/3.0.0-beta.10
[igm-sockguard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L41-L73
[igm-watchtower-raw]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.watchtower-raw.yml
[igm-guard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L149-L185
[igm-guard-mode]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L289-L307
[igm-guard-switch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L404-L410
[igm-bearshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L186-L198
[igm-packetshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.single.yml#L57-L70
[igm-ipscore]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/ip/ip-score.sh#L94-L97

[ii-tree]: https://github.com/engageub/InternetIncome/tree/91c33890e8c93899e16f9e6bf82e75d9ff42a89b
[ii-license]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L142-L145
[ii-readme-top]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L1-L6
[ii-arm]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L81-L85
[ii-script]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh
[ii-sock-helper]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L538
[ii-seccomp]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L562
[ii-password-arg]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1056
[ii-depin]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1068-L1080
[ii-pawns]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1007-L1025
[ii-packetshare]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1049-L1067
[ii-p2p]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1120-L1138
[ii-wizardgain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1194-L1212
[ii-honeygain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1095-L1100
[ii-watchtower]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1439-L1445

[cf-tree]: https://github.com/OlivierGaland/CashFactory/tree/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94
[cf-license-file]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/LICENSE
[cf-license]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L50-L53
[cf-raspberry]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L61
[cf-ui]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L46-L47
[cf-compose]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml
[cf-portainer]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L28-L36
[cf-watchtower-ps]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L131-L145
[cf-watchtower-efm]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L254-L268
[cf-env]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/.env#L25-L26
[cf-dead]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L83-L115
[cf-setup]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/setup.sh#L12

[ha-tree]: https://github.com/bvlinsky/home-assistant-passive-income/tree/bf4b9f4558a06fef28154cde51d2aff087713b0e
[ha-config]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/config.yaml
[ha-proxyrack]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/proxyrack/config.yaml
[ha-dockerfile]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/Dockerfile#L1
[ha-bump]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/.github/workflows/update-addon-versions.yml#L5
[ha-pawns]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/pawns/config.yaml
[ha-earnfm]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/earnfm/config.yml
[ha-options]: https://developers.home-assistant.io/docs/add-ons/configuration#options--schema

[cp-payouts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L541-L557
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L51
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/orchestrator.py#L1534-L1541
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1977-L1978
[cp-mounts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1586-L1631
[cp-myst]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/services/bandwidth/mysterium.yml#L25-L27
[cp-pin-test]: https://github.com/GeiserX/CashPilot/blob/02664c39a36d04c1555bfda169f478323d6d48e3/tests/test_catalog_image_pins.py#L16-L46
[cp-sock]: https://github.com/GeiserX/CashPilot/blob/4e205e8f02b812ee9dc2d72e4b3f5622f2d4322b/docker-compose.yml#L146-L205
[cp-update]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/update_check.py#L46-L56
[cp-rates]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/exchange_rates.py#L125-L145
[cp-egress]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L373-L380
[cp-proxy-deploy]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/proxy_tunnel.py#L1145
[cp-tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/tunnel/cp-tunnel#L1-L27
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L103-L125
[cp-fence-mode]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L29-L52
[cp-ipgeo]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/ipgeo.py#L1-L40
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-undeployable]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/app/constants.py#L50-L54
[cp-liveness]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/.github/workflows/catalog-liveness.yml#L1-L10

[pawns-end]: https://pawns.app/llm-info/
