---
source_hash: 07950ab5fb39
---
# 应用商店 { #app-stores }

你可以从多种家庭服务器系统的应用商店安装 CashPilot。
含有本地工作节点的软件包会安装仪表板（`drumsergio/cashpilot`）和工作节点
（`drumsergio/cashpilot-worker`），工作节点负责启动和停止服务
容器。Unraid 模板以及 CasaOS 和 Runtipi 软件包也会
安装 `docker-compose.yml` 中的 Docker socket 代理，所以它们的工作节点
从不持有原始的 Docker socket。TrueNAS 应用以及
CasaOS 应用商店中尚未合并的拉取请求里的软件包，仍然直接在工作节点中挂载 Docker
socket。

无论使用哪个商店，都请把仪表板留在你的 LAN 或 VPN 内。它可以指挥
工作节点，而工作节点在主机上驱动 Docker。如果工作节点自己持有
socket，那就相当于主机上的 root。

## 目前已上架 { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid 需要许可证。如果你还没有，可以通过我们的[推荐链接](https://unraid.net/pricing?via=b4de8c)购买。推荐链接：CashPilotClub 会获得许可证价格的 10%，不会让你多花任何钱。

在 Apps 标签页中搜索 **CashPilot**，并安装三个模板：
`cashpilot`（仪表板）、`cashpilot-socket-proxy` 和 `cashpilot-worker`。

请把代理的 **Policy** 文件夹保留为默认值
`/mnt/user/appdata/cashpilot-socket-proxy`。下面的命令、模板的
概述以及工作节点的更新步骤都使用该文件夹。如果换成其他文件夹，
代理将找不到策略，也不会提供 socket。

1. 在 Unraid 终端中写入代理的策略。命令位于
   `cashpilot-socket-proxy` 模板的概述中。它会根据工作节点镜像写入
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new`，
   并打印策略的指纹。如果命令失败，请在此停止。命令成功后，再把该文件移动到位。

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. 安装 `cashpilot-socket-proxy`。它是唯一挂载
   `/var/run/docker.sock`（只读）的容器，并且没有网络。
3. 安装 `cashpilot`，然后安装 `cashpilot-worker`。在两者上设置相同的
   `CASHPILOT_API_KEY`，并把指纹填入工作节点的
   **Proxy policy fingerprint**。工作节点和代理共享主机
   文件夹 `/var/run/cashpilot-docker`，代理在那里提供经过过滤的
   socket。

工作节点默认用隔离墙把它的收益应用与你的 LAN 隔开（**LAN isolation** 为
`auto`）。请把 **Settings**、**Docker**、**Preserve user defined networks** 设为
**Yes**，否则每次重启后收益应用都会一直停止，直到工作节点把它们
移回去。

在代理出现之前完成的安装，其工作节点仍使用原始 socket，因为
Community Applications 从不更改已安装的容器。要迁移它：

1. 停止 `cashpilot-worker`。
2. 为旧工作节点创建的内容打上标签，这样工作节点在代理之后仍能管理
   它们。以下命令使用原始 socket 运行一次后退出：

   将 `X.Y.Z` 替换为当前工作进程模板中显示的版本。

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. 编辑 `cashpilot-worker`：删除 **Docker Socket** 路径，并从当前
   模板添加 **Filtered socket** 路径、`DOCKER_HOST`、指纹以及
   `--label cashpilot.deployed-by=worker` 额外参数。或者删除该容器，
   并使用相同的 **Data** 文件夹重新安装模板。
   将 **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) 设置为生成策略时使用的同一 `X.Y.Z` 版本。
   将仪表板的 **Repository** 设置为 `drumsergio/cashpilot:X.Y.Z`。

https://github.com/GeiserX/CashPilot/tree/main/unraid 中的模板会将仪表板和工作进程固定在特定版本。已安装的容器会保留原有镜像标签。升级时，先停止工作进程，再从当前代理模板中获取目标版本的策略命令。

1. 再次运行策略命令。它会在写入新的候选文件之前，删除之前运行
   留下的任何候选文件。如果命令失败，请在此停止。
2. 比较这两个文件，并阅读有哪些变化：

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. 审阅 diff 之后，单独运行此命令，把新文件
   移动到位。

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   启用策略后，重启 `cashpilot-socket-proxy`。在同一次编辑中，将工作进程的 **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) 设置为目标版本，并将 **Proxy policy fingerprint** 设置为新指纹。将仪表板的 **Repository** (`drumsergio/cashpilot:X.Y.Z`) 设置为同一版本。

### TrueNAS SCALE { #truenas-scale }

CashPilot 位于 TrueNAS 的 **community** train（应用渠道）中。打开 Apps，再打开 Discover Apps，
然后搜索 **CashPilot**。

应用定义维护在
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot ，并固定
一个确切的镜像摘要。由 TrueNAS 自己的机器人把它更新到新版本，所以它可能
比最新的 CashPilot 落后几个版本。

### Umbrel { #umbrel }

在 umbrelOS 中添加 GeiserX 社区应用商店：打开 App Store，点击
**⋯** 菜单，选择 **Community App Stores**，然后粘贴
https://github.com/GeiserX/umbrel-app-store

然后从该商店安装 CashPilot。它只安装仪表板，
通过 Umbrel 的应用网关安装。首次打开时，请使用 Umbrel 显示的密码作为
CashPilot 设置令牌。然后设置你自己的 CashPilot
所有者密码。若要运行收益应用，请从机群页面连接独立 Linux 机器
或虚拟机上的工作节点。

## 等待审核 { #waiting-for-review }

### CasaOS { #casaos }

一个提交到 CasaOS 应用商店的拉取请求已经开启：
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

在它合并之前，请把它作为自定义应用安装：在 CasaOS 中选择 App Store，
然后选 Custom Install，再选 Import，并粘贴以下文件的内容：
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

它需要 CasaOS 0.4.5 或更高版本：从该版本起，它的应用管理器基于
Docker Compose 2.23，能从文件中读取 socket 代理的策略。
更早的版本会丢弃该策略，于是工作节点无法访问 Docker。

该文件固定了一个确切的版本。导入之前，请把两个镜像标签
（`drumsergio/cashpilot` 和 `drumsergio/cashpilot-worker`）都设为
https://github.com/GeiserX/CashPilot/releases 上的最新版本。文件中的代理策略
跟随 `main`；如果工作节点的状态页显示其策略
已过时，请重新导入该文件。

## 已准备，尚未提交 { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

软件包已在
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
准备好，但还没有进入 Runtipi 应用商店。要现在就使用它，请在 Runtipi 的
**Settings**、**App stores** 下添加 GeiserX 应用商店：
https://github.com/GeiserX/runtipi-appstore

其中的 CashPilot 应用会安装同样的 socket 代理。它保留了旧版本的服务名称
和数据文件夹，所以更新会就地替换它们。

## 其他系统 { #other-systems }

对于其他任何系统，请使用仓库中的 `docker-compose.yml`，做法见
[快速入门](getting-started.md)。
