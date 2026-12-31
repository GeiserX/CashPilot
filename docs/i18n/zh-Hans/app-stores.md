---
source_hash: 0aca8b8904ef
---
# 应用商店 { #app-stores }

你可以从多种家庭服务器系统的应用商店安装 CashPilotClub。
含有本地工作节点的软件包会安装仪表板（`drumsergio/cashpilot`）和工作节点
（`drumsergio/cashpilot-worker`），工作节点负责启动和停止服务
容器。Unraid 模板、Umbrel 应用以及 CasaOS 和 Runtipi 软件包也会
安装 `docker-compose.yml` 中的 Docker socket 代理，所以它们的工作节点
从不持有原始的 Docker socket。TrueNAS 应用、Cosmos 上架条目以及
CasaOS 应用商店中尚未合并的拉取请求里的软件包，仍然直接在工作节点中挂载 Docker
socket。

无论使用哪个商店，都请把仪表板留在你的 LAN 或 VPN 内。它可以指挥
工作节点，而工作节点在主机上驱动 Docker。如果工作节点自己持有
socket，那就相当于主机上的 root。

## 目前已上架 { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid 需要许可证。如果你还没有，可以通过我们的[推荐链接](https://unraid.net/pricing?via=b4de8c)购买。推荐链接：CashPilotClub 可能会获得佣金，你无需支付额外费用。

在 Apps 标签页中搜索 **CashPilot**，并安装三个模板：
`cashpilot`（仪表板）、`cashpilot-socket-proxy` 和 `cashpilot-worker`。

1. 安装 `cashpilot-socket-proxy`（`drumsergio/cashpilot-socket-proxy`）。它是唯一挂载 `/var/run/docker.sock` 的容器，只读挂载，没有网络，镜像内置了 sockguard 策略及其摘要。
2. 先安装 `cashpilot`，再安装 `cashpilot-worker`。两者设置相同的 `CASHPILOT_API_KEY`。工作节点和代理共享主机文件夹 `/var/run/cashpilot-docker`，代理在这里提供过滤后的 socket 并写入 `policy.digest`。

在全新安装中，工作节点默认用隔离墙把它的收益应用与你的 LAN 隔开（**LAN isolation** 为
`auto`）。请把 **Settings**、**Docker**、**Preserve user defined networks** 设为
**Yes**，否则每次重启后收益应用都会一直停止，直到工作节点把它们
移回去。

在代理出现之前完成的安装，其工作节点仍使用原始 socket，因为
Community Applications 从不更改已安装的容器。要迁移它：

1. 停止 `cashpilot-worker`。
2. 为旧工作节点创建的内容打上标签，这样工作节点在代理之后仍能管理
   它们。以下命令使用原始 socket 运行一次后退出：

   此示例在升级之前使用 3.x 工作节点进行迁移。
   4.0 工作节点也能运行此迁移。它的 `python -m app.owner_migrate`
   命令会调用 `cashpilot migrate-owners`。

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   它会为它移动的每个卷保留一份副本，名为 `<volume>-pre-isolation`。
   检查它是否成功：紧接着运行 `echo $?`，必须打印 `0`。如果
   打印其他内容，请阅读命令的输出，修复原因，然后再次运行
   同一命令。每一步都记录在 `cashpilot-migrate`
   文件夹中，所以重新运行会完成失败那次运行已开始的工作。在命令以 `0` 退出之前，
   不要安装代理。

   然后阅读其输出的最后一行。*Migration complete* 表示
   工作节点可以在代理之后管理所有内容。*Migration done, with N
   thing(s) left as they were* 表示命令发现了它无法
   迁移的内容，例如某个卷或网络还被一个并非由工作节点
   部署的容器使用。它上面的几行会列出每一项以及释放它的
   命令。运行这些命令，再次运行迁移，直到最后一行
   显示 *Migration complete*。保持原样的内容仍能正常工作，但
   工作节点无法在代理之后管理它。
3. 按上文所述安装 `cashpilot-socket-proxy`。
4. 编辑 `cashpilot-worker`：删除 **Docker Socket** 路径，并从当前模板添加 **Filtered socket** 路径、`DOCKER_HOST` 和额外参数 `--label cashpilot.deployed-by=worker`。或者删除容器，用相同的 **Data** 文件夹重新安装模板。把 **Repository**（`drumsergio/cashpilot-worker:X.Y.Z`）设为与代理相同的 `X.Y.Z` 版本。把仪表板的 **Repository** 设为 `drumsergio/cashpilot:X.Y.Z`。

https://github.com/GeiserX/CashPilot/tree/main/unraid 中的模板把仪表板、socket 代理和工作节点固定到一个确切的版本。已安装的容器保留其保存的镜像标签。升级步骤：

1. 先备份。请按照[更改任何内容之前先备份](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything)操作。自动备份与数据位于同一块磁盘上，所以不能代替这次备份。在 Unraid 上，仪表板容器名为 `cashpilot`：备份命令中写 `cashpilot-ui` 的地方，请改写为 `cashpilot`。如果某个步骤使用 `docker compose stop`，请改为在 **Docker** 页面停止容器。
2. 停止 `cashpilot-worker`。
3. 把仪表板的 **Repository**（`drumsergio/cashpilot:X.Y.Z`）设为目标版本并点击 **Apply**。
4. 编辑 `cashpilot-socket-proxy`，把 **Repository**（`drumsergio/cashpilot-socket-proxy:X.Y.Z`）设为目标版本，然后点击 **Apply**。（如果从 3.x 升级，还要清空 **Post Arguments** `serve --config /config/sockguard.yaml`，并删除不再使用的 `/config` **Policy** 路径；见 `UPGRADING.md`。）
5. 编辑 `cashpilot-worker`，把 **Repository**（`drumsergio/cashpilot-worker:X.Y.Z`）设为相同版本，然后点击 **Apply**。
6. 如果你在其他主机上还有工作节点，备份步骤也已将它们停止。请升级并重新启动它们：[升级每个工作节点及其套接字代理](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy)。

### TrueNAS SCALE { #truenas-scale }

CashPilotClub 位于 TrueNAS 的 **community** train（应用渠道）中。打开 Apps，再打开 Discover Apps，
然后搜索 **CashPilot**。

应用定义维护在
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot)，并固定
一个确切的镜像摘要。由 TrueNAS 自己的机器人把它更新到新版本，所以它可能
比最新的 CashPilotClub 落后几个版本。

目前它的工作节点直接挂载 Docker socket，没有 socket 代理。
TrueNAS 应用目录拒绝了只为这一个应用添加代理
（[truenas/apps#6861](https://github.com/truenas/apps/pull/6861)）：它希望应用目录中所有使用 Docker socket 的应用
采用同一种 socket 代理设计。在这种设计出现之前，
如果你想要代理，请用 Docker Compose 安装
（[快速入门](getting-started.md)）。

### Cosmos { #cosmos }

CashPilotClub 在 Cosmos ServApps 市场中的名称是 **CashPilot**。
该上架条目位于市场自己的仓库
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot) 中，
目前落后于我们的其他安装方式：

- 它运行 `drumsergio/cashpilot:latest` 和 `drumsergio/cashpilot-worker:latest`，
  所以安装时得到的是这些标签当时指向的构建版本。
- 它直接在工作节点中挂载 `/var/run/docker.sock`，没有 socket
  代理。在这种情况下，工作节点拥有主机上的 root 权限。

一个添加 socket 代理并固定镜像标签的拉取请求正在等待
审核（[cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)）。
在它合并之前，请改用 Docker Compose 安装
（[快速入门](getting-started.md)）。

### Umbrel { #umbrel }

在 umbrelOS 中添加 GeiserX 社区应用商店：打开 App Store，点击
**⋯** 菜单，选择 **Community App Stores**，然后粘贴
https://github.com/GeiserX/umbrel-app-store

然后从该商店安装 CashPilotClub。它会安装仪表板、Docker
socket 代理和一个名为 `umbrel` 的工作节点，所以你可以直接在
Umbrel 上部署收益应用。只有代理会挂载 umbrelOS 的 Docker socket，且为只读；
收益应用被隔离墙与你的 LAN 和 Umbrel 隔开。Umbrel 会把
工作节点与应用一起更新。其他机器上的工作节点可以从
机群页面加入。

首次打开时，请使用 Umbrel 显示的密码作为 CashPilotClub
设置令牌。然后设置你自己的 CashPilotClub 所有者密码。

卸载应用之前，请先从仪表板移除每个收益应用。
umbrelOS 卸载应用时没有可以移除收益应用的步骤，所以
它们会继续运行，却没有了维持其隔离墙的工作节点。
[彻底移除 CashPilotClub](uninstall.md#umbrel) 会移除所有遗留的收益应用。

## 等待审核 { #waiting-for-review }

### CasaOS { #casaos }

一个提交到 CasaOS 应用商店的拉取请求已经开启：
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

在它合并之前，请把它作为自定义应用安装：在 CasaOS 中选择 App Store，
然后选 Custom Install，再选 Import，并粘贴以下文件的内容：
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

请使用 CasaOS 0.4.5 或更高版本。

该文件把仪表板、socket 代理和工作节点固定到同一个确切的
版本。请让这三个标签保持一致。代理镜像包含适用于
该工作节点的策略。

## 已准备，尚未提交 { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

软件包已在
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
准备好，但还没有进入 Runtipi 应用商店。要现在就使用它，请在 Runtipi 的
**Settings**、**App stores** 下添加 GeiserX 应用商店：
https://github.com/GeiserX/runtipi-appstore

其中的 CashPilotClub 应用会安装同样的 socket 代理。它保留了旧版本的服务名称
和数据文件夹，所以更新会就地替换它们。

## 其他系统 { #other-systems }

对于其他任何系统，请使用仓库中的 `docker-compose.yml`，做法见
[快速入门](getting-started.md)。
