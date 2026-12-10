---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **类别：** 带宽共享 | **状态：** 活跃
>
> **网站：** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

## 说明 { #description }

MystNodes（Mysterium Network）是一个基于区块链技术构建的去中心化 VPN 和代理网络。你通过运行节点，为用户提供 VPN、代理和数据抓取服务，赚取 MYST 代币。它需要 NET_ADMIN、SETUID 和 SETGID capability 以及一个 TUN 设备，并在隔离收益应用网桥上自己的网络命名空间中使用它们。内置用于节点管理的 Web UI。可在住宅连接和 VPS 连接上运行，但推荐奖励只支付给使用住宅 IP 的节点。

## 收益估算 { #earning-estimates }

| 指标 | 数值 |
|--------|-------|
| 每月范围 | $0 - $10（估算） |
| 计量单位 | 每台设备 |
| 最低付款额 | 5 MYST |
| 付款频率 | 每当节点持有 5 MYST 未结算余额时，自动进行链上结算 |
| 付款方式 | 加密货币 |

> 收益以 MYST 代币支付。住宅 IP 的收益明显更高。用于管理的节点 WebUI 使用 4449 端口，仅发布到它所在机器的本机地址（127.0.0.1）；从另一台机器访问时，请先建立 SSH 隧道（`ssh -L 4449:127.0.0.1:4449 <host>`，然后浏览 `http://127.0.0.1:4449`），或者在前面放置反向代理（见下面的 **WebUI address**）。接受 VPS。重要：首次运行后，请通过节点 WebUI 或 CLI 设置你的受益人（结算）钱包，使其与你的 mystnodes.com 账户一致——这会将链上收益关联到你的云端仪表板。

> **每个公网 IP 一个节点。** Mysterium 严格执行每个公网 IP 地址只能有一个活跃节点。同一 IP 上的其他节点会显示为离线，且没有收益。如果同一网络上已经有 Docker 节点在运行，请不要在手机上运行。其他节点请使用不同的公网 IP（例如双 WAN、不同地点）。在一个已有节点的地址后部署第二个节点之前，Fleet 会发出警告。

> **建议进行端口转发。** 转发节点的 UDP 端口范围以最大化收益；见下面的 **Port forwarding**。没有端口转发时，许多 VPN 和代理会话无法连接，会减少收入。节点运行在 CashPilotClub 的隔离网桥上，或者你自己的网络上（`CASHPILOT_CONTAINER_NETWORK`），后者需要你自行提供防火墙规则（见[网络隔离](../isolation.md)），并具有 `NET_ADMIN`、`SETUID` 和 `SETGID` capability。

## 提现 { #cashing-out }

无需点击任何按钮。每个节点在持有 5 MYST 未结算余额时会自行在 Polygon 上结算，约 21% 会用于手续费（20% 的 Hermes 手续费加少量交易手续费），因此每次结算约有 3.9 MYST 到达受益人钱包。每个节点的 TequilAPI 都会在 /transactor/settle/history 列出其结算记录。MystNodes 上的“total earnings”（总收益）数字仅涵盖最近 30 天；它既不是余额，也不是历史总收益。MystNodes 奖励计划发放的奖励 MYST 不会自动结算：根据 MystNodes 帮助中心的说明，请在发放后 30 天内到 Rewards 页面领取。

## 要求 { #requirements }

| 要求 | 数值 |
|-------------|-------|
| 住宅 IP | 否 |
| 最低带宽 | 无 |
| 需要 GPU | 否 |
| 最低存储空间 | 无 |
| 支持的平台 | Docker、Windows、Macos、Linux、Android、Browser-Extension |

## 设置说明 { #setup-instructions }

### 1. 创建账户 { #1-create-an-account }

在 [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE) 注册。

<small>推荐链接：CashPilotClub 维护者可能会从中获得佣金。</small>

### 2. 获取凭据 { #2-get-your-credentials }

节点本身不需要凭据，它的两项设置都有默认值。CashPilotClub 在 **Settings → Earnings collection** 下使用你的账户邮箱和密码登录 MystNodes；余额和历史总收益数字来自节点本身，由工作节点读取。

### 3. 使用 CashPilotClub 部署 { #3-deploy-with-cashpilot }

在 CashPilotClub Web UI 中打开 **Catalog**，点击 **MystNodes** 行的 **Add**；或者点击顶栏中的 **+ Add service**，在那里选择它。两个字段都有可用的默认值，因此你可以直接点击 **Deploy MystNodes**。

## Docker 配置 { #docker-configuration }

- **镜像：** `mysteriumnetwork/myst`
- **平台：** linux/amd64、linux/arm64、linux/arm/v7

### 环境变量 { #environment-variables }

| 变量 | 默认值 | 作用 |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | 节点 WebUI（4449 端口）发布到的主机地址。以逗号分隔，不含空格。 |
| `UDP_PORTS` | `23000:23029` | 节点用于会话的 UDP 端口，格式为 `start:end`。请转发相同的范围。保持在 32768 以下（见*端口转发*）。更改后如需恢复默认值，请从该机器上删除服务（其数据卷会保留），然后重新部署。 |

### 端口转发 { #port-forwarding }

每个会话都会先尝试通过节点的 UDP 端口范围直接连接节点，
失败时回退到打洞，而许多买方无法成功打洞。节点只使用
`UDP_PORTS` 中的范围（默认 `23000:23029`），因此请准确转发该
范围。在路由器上创建一条规则：

| 字段 | 数值 |
|---|---|
| 协议 | UDP |
| 外部端口 | 23000-23029（你的 `UDP_PORTS`） |
| 内部端口 | 相同，23000-23029 |
| 内部 IP | 运行节点的机器的 LAN 地址 |

选择范围之前，请阅读
[选择 UDP 端口范围](../mysterium-fence.md#choosing-the-udp-port-range)：
范围内只要有一个端口被另一个程序占用，节点就无法启动；而
Linux 临时端口范围内的端口可能被随机占用。要迁移通过 2.0.6 部署的节点？请按照
[将你的 Mysterium 节点移到隔离墙之后](../mysterium-fence.md)操作。

请为那台机器设置固定的 LAN 地址（DHCP 保留），否则租约变化后，规则会指向
错误的主机。UPnP 不起作用：节点位于
LAN 隔离墙之后，隔离墙会拦截到路由器的访问，因此它无法请求路由器进行
转发。请手动转发该范围。DMZ 是最后的选择。路由器 DMZ 会将
所有剩余的入站流量发送到节点主机，可能使该机器上的其他服务暴露到
互联网。只有没有其他监听服务的专用主机，或具有可阻止
节点 UDP 范围之外入站流量的主机防火墙时，才使用 DMZ。

节点运行在 CashPilotClub 的隔离网桥上，工作节点会在机器上按
1:1 发布该范围（`23000/udp` 到 `23000/udp`，依此类推），因此
路由器上的转发与节点共享主机网络时相同。

请将范围保持在 32768 以下。32768 到 60999 端口是 Linux 的临时端口范围：机器上的任何程序（DNS 查询、游戏客户端、浏览器）都可能短暂占用其中一个。在主机网络上，节点只会跳过被占用的端口，但 Docker 会将整个范围作为一个整体发布，因此只要一个端口被占用，节点就会启动失败。随后，工作节点会恢复之前的节点，并指出哪个端口被占用。

每个会话大约占用两个端口，因此默认的 30 个端口可同时承载约 15 个
会话，超出一个家庭节点通常会获得的会话数。20 到 30 个端口的范围
已经足够。更大的范围成本更高，也不能解决任何问题。使用 Docker 默认的
userland proxy 时，每个发布的端口约占用 2.5 MB 内存（Docker
会为每个端口启动两个小型代理进程；实测 101 个端口约占用 250 MB）；
使用 `"userland-proxy": false` 时则没有这些进程。无论采用哪种方式，
节点的启动和删除时间都会随端口数增加：101 个端口启动需要 3.7 秒，
删除需要 7.1 秒；300 个端口分别需要 11.7 秒和 19.2 秒；1,000 个端口需要 51 秒和
84 秒。CashPilotClub 接受最多 300 个端口的范围。已经使用更大范围运行的
节点会继续运行，但在缩小范围之前，重新部署会被拒绝。
会话全部失败的节点并不是缺少端口；请参阅
[重写 UDP 源端口的路由器](#routers-that-rewrite-udp-source-ports)。
在 2.0.6 及更早版本中，默认值是 `56000:56100`；在 2.0.7 和 2.1.0 中是
`56000:56029`，两者都位于临时端口范围内。重新部署时，节点会保留
记录中的范围，除非该范围超过
300 个端口。要更改它，请将 `UDP_PORTS` 设置为
32768 以下、非默认值的空闲范围，例如 `23100:23129`，相应修改
路由器转发，然后重新部署。等于默认值的输入会被视为
字段保持原样，因此记录的范围不会改变。如需使用
默认值本身，请从该机器上删除服务（其数据卷会保留），
然后重新部署。

也可以保留记录中的范围并在主机上保留它，使内核停止
将这些端口分配给其他程序，然后重新部署，无需改动
路由器。对于
`56000:56100`，在运行节点的机器上，先读取
`sysctl net.ipv4.ip_local_reserved_ports`：如果它已经列出了范围，请将
`56000-56100` 添加到其中，以逗号分隔，并在下面的两条
命令中都使用完整列表，否则第一条命令会丢弃已有的保留项。

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

`/etc/sysctl.d/` 下的文件会让该设置在重启后保留。保留项只能
阻止内核自行分配这些端口：机器上的程序仍然可以按端口号绑定
其中一个，节点仍会像以前一样启动失败。工作节点无法读取主机的设置
（它运行在自己的网络上，那里有独立的副本），因此保留该范围后，
Fleet 关于该范围的警告仍会存在；范围保留完成后，仍请继续重新部署。

**另一个 sysctl 文件可能会在启动时撤销该保留项。** 系统会按顺序读取
这些文件，最后设置 `net.ipv4.ip_local_reserved_ports` 的文件生效。如果
排序靠后的文件（例如 `99-something.conf`）也为另一个
程序设置了它，你的保留项会在下次重启后消失，而且不会给出任何提示。
查找每一个设置它的文件：

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

在第一段输出中，`reserved_ports` 行属于它正上方的标头。

请将完整合并列表放在一个文件中，注释掉其他每个
文件中设置它的行，并在下次重启后再次读取 `sysctl net.ipv4.ip_local_reserved_ports`。
如果另一个文件属于某个软件包或会重写它的工具，你的修改就不会持久：
请改为给你的文件取一个排序靠后的名称，让合并列表最后被读取。
使用 `systemd-sysctl`（上面的第一条命令）时，其输出中的最后一个文件生效；
它只通过 `99-sysctl.conf` 链接读取 `/etc/sysctl.conf`，因此名称排在
该链接之后的文件（例如 `zz-mysterium.conf`）仍会覆盖它。使用
`sysctl --system` 且没有 systemd 时，系统会在所有目录之后读取
`/etc/sysctl.conf`，没有文件名能排在它之后：如果另一个设置项在那里，
请将合并列表放在那一行。如果某个工具会重写 `/etc/sysctl.conf` 本身，
请在该工具自己的设置中配置合并列表，否则下次重写会丢弃
你的保留项。

**你在 `DOCKER-USER` 中自行设置的防火墙可能会丢弃会话。** 节点位于
CashPilotClub 的网桥上后，发往其 UDP 范围的客户数据包会被转发
到容器，而不再交付给主机本身。它们会经过 Docker 的
`DOCKER-USER` 链。如果你的链末尾有一条丢弃互联网入站流量的规则，
例如 `-i <wan interface> -j DROP`，发往所转发范围的每个会话都会在那里被丢弃。
请在该丢弃规则的正上方、已有任何拒绝规则的下方添加一条规则，
使用你自己的接口和范围，使已有拒绝规则继续生效。它将数据包交回
Docker 自己的规则，而不是直接接受，因此 Docker 针对未发布端口的过滤器
仍然适用。用 `sudo iptables -L DOCKER-USER --line-numbers` 找到丢弃规则的位置，
并在该编号处插入。`cp-isolated` 是 CashPilotClub 创建的网桥；在
你自己的网络上（`CASHPILOT_CONTAINER_NETWORK`），请使用该网络的网桥：

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

数据包到达此链时，Docker 已经重写了目标地址，因此仅使用
`--dport` 还会匹配另一个将其他主机端口映射到此范围内端口的容器。
`--ctorigdstport` 匹配还会检查数据包原本发送到的端口，
而 `--ctstate DNAT` 会检查 Docker 是否重写过它，只有已发布的端口才有此状态。
节点按 1:1 发布其范围并占用这些主机端口，因此只有它自己的会话会匹配。

然后，将规则保存到系统启动时加载规则的位置（例如使用
`netfilter-persistent` 时的 `/etc/iptables/rules.v4`），并保持相同的顺序，
否则重启后规则就会消失。请将保存的文件与实时链
（`sudo iptables -S DOCKER-USER`）核对，因为两者可能不一致，并在下次重启后
再次检查实时链。

节点自己的检查可以确认这一点。修改后立即记录时间，
等待新会话出现，然后只读取该时间之后的日志，以免将较早的
成功记录当作本次检查的结果：

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

它应显示 `All ports [...] are reachable`。该行只涵盖方括号中的端口，
因此请将它们与你的范围进行比较。

**检查它。** 经过几个会话后，在运行节点的机器上执行：

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` 表示买方的数据包通过转发到达了节点。
它不能证明会话正常工作：这还需要节点从其通告的端口发出
应答，而重写 UDP 源端口的路由器会破坏这一点，即使此行仍为
`true`（见[重写 UDP 源端口的路由器](#routers-that-rewrite-udp-source-ports)）。
只有每行后面都跟着 `Method:holepunching` 的
`Method:manual Success:false` 行，才表示转发不起作用。无论转发是否有效，
节点的 `/nat/type` 都会继续报告 `prcone`，因此不要以它为准。

CashPilotClub 也会每 30 分钟检查一次。当一个节点在过去 6 小时内至少有
五次直接连接失败且没有一次成功时，仪表板会将它列在
**Needs fixing** 下，并显示需要转发的范围和地址。一旦有会话直接连接成功，
该条目就会自行消失。还没有任何会话的节点不会被标记。仪表板每小时
重新加载一次列表，或在你打开它时重新加载。

在同一轮 30 分钟检查中，工作节点还会以只读方式询问节点本身，
获取 Mysterium 的监控状态和最近完成的五个会话。当监控状态为
`failed` 时，以及当这五个会话都在约一分钟后结束且没有传输任何数据时，
它会将节点列在 **Needs fixing** 下。排除缺失的 `/dev/net/tun` 或
`SETUID`/`SETGID` 后，这两种情况都指向下一节中的问题。

### 重写 UDP 源端口的路由器 { #routers-that-rewrite-udp-source-ports }

**症状。** 节点在线，其端口检查显示
`All ports [...] are reachable`，日志显示 `Method:manual Success:true`，但它没有
任何收益。每个会话都在约 60 秒后结束，双向均为 0 字节：

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` 返回 `{"status":"failed"}`，
`/node/monitoring-agent-statuses` 显示 `connect_fail`，但没有
`tun_device_problem`；节点的 STUN 检查记录 `NATType:restricted`，而
正常行会显示 `full`
（`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`），
并且 Mysterium 的 discovery 会停止向大多数买方提供该节点。缺少
`SETUID`/`SETGID` 或 `/dev/net/tun` 时看起来也很相似；请先通过
[下面一节](#running-but-not-earning-monitoring-failed-quality-0)排除这些原因。

**原因。** 机器前方的路由器使用一种地址相关
映射，它会在出现入站流量后启用。在外部端口 P 尚未收到任何入站流量时，
从 P 发出的出站流量会保留其端口号。一旦有来自外部的任何数据包
到达 P，之后从 P 发往不同地址的每个出站流都会以重写后的源端口离开。
无论该数据包是否到达任何服务都会如此：被主机防火墙丢弃的端口
也会受到影响。

每个 Mysterium 会话都会恰好触发这一过程。会话开始前，节点的端口
检查会让 echo 服务器向会话端口发送一个入站数据包，因此该端口
现在被标记。随后节点从该端口应答买方，路由器
重写应答的源端口，而买方客户端会丢弃它，因为它来自
节点从未提供过的端口。会话已经建立，却从未传输一个字节，
最后超时。入站始终正常，因此每个只测试入站的检查都会通过。
更大的 `UDP_PORTS` 范围无济于事：每个会话都会在使用自己的端口之前
先标记它。

其中一些设备（通常是内置路由器的 ISP 光纤盒）还会成对
保留出站 UDP 端口：当它们映射端口 P 时，会同时占用 P XOR 1
（23000 和 23001、23002 和 23003），之后从配对端口发出的流量
会以随机端口离开。这确实存在，但属于次要问题。它单独发生时只会重写
百分之几的端口，在较大的范围内几乎没有影响。

**确认它。** 决定性测试是：从另一个网络向一个端口发送一个入站数据包，
然后询问公共 STUN 服务器，它看到从同一个端口发出的流量使用哪个端口。
这需要家庭网络之外的第二台机器（手机热点、VPS、朋友的线路），
并让节点停止几分钟，因为节点会占用 `UDP_PORTS` 中的每个端口。
CashPilotClub 附带了一个用于 STUN 部分的小脚本，除 Python 3 外没有依赖：
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py)。
请在安装了 Docker Engine 的 Linux 主机上运行它：Docker Desktop（macOS、Windows）
会在每个容器前面放置自己的 NAT，无论路由器如何，它都会重写每个端口。

1. 在节点所在机器上，先获取脚本和镜像，这样在路由器状态仍然新鲜时
   无需下载任何内容：

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. 在 `UDP_PORTS` 中选择两个奇数端口，例如 `23011` 和 `23021`，然后
   通过 CashPilotClub 仪表板上的 **Stop** 停止节点。直接执行 `docker stop`
   不会被记录为你有意停止，因此工作节点可能会在测试过程中再次启动节点。
   选择奇数端口，是因为脚本会先测试每对中的奇数端口：
   它的偶数配对端口排在第二个，而下述配对效应可能会在
   没有外部数据包的情况下重写该端口。
3. 从外部机器向你的公网地址的 `23021` 发送一个数据包
   （不要向 `23011` 发送任何内容）：
   `echo x | nc -u -w1 <your public IP> 23021`。
   `nc` 无法判断数据包是否到达。要确认这一点，请在发送时
   在节点所在机器上监听它：
   `sudo tcpdump -ni any -c 1 udp port 23021`。如果没有显示任何内容，说明数据包
   发到了错误地址，或转发没有覆盖该端口；此时两个端口都返回
   `kept` 也不能证明任何东西。
4. 在一分钟内，在节点所在机器上，针对两对端口在主机网络上运行脚本：

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. 通过仪表板上的 **Start** 再次启动节点。

只读取两个奇数端口的结果。在具有这种映射的路由器上，`23021` 会返回
`REWRITTEN`，而 `23011` 会返回 `kept`。在正常路由器上，两者都会保留自己的
端口号。如果 `23011` 也被重写，请用另外两个奇数端口重新执行第 2 至 5 步：
将新端口放入第 3 步的 `nc` 和 `tcpdump` 命令中，并将第 4 步的每个
`--start` 设为两个端口之一紧邻下方的偶数。如果你的 `UDP_PORTS` 范围
不包含这些端口，也同样处理。如果每个端口都返回被重写，说明有某种机制在重写
每个端口；见下文。

不在之前发送入站数据包而运行脚本时，它只能发现次要的配对
效应。它仍可用于检查这一点，在节点运行时进入节点的网络命名空间：

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

在还会配对端口的路由器上，每对中的偶数端口会返回被重写：

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

在正常线路上，每个端口都会以自己的端口号返回。当每个端口都返回
被重写时，脚本会单独说明：这是重写每个端口的 NAT
（对称 NAT、运营商级 NAT、VPN，或 Docker
Desktop 自己的 NAT）。该测试只测量没有转发的端口，因此它不会
说明你的 `UDP_PORTS` 转发是否能到达节点：节点自己的
端口检查才能说明这一点。在运营商级 NAT 之后，任何转发都无法到达节点；
在 VPN 之后，只有提供商向你转发 UDP 端口时才可以。
脚本在每对端口都经过测试且每个端口都保留其端口号时以
0 退出；有一个端口被重写时以 1 退出；没有 STUN 服务器应答时以 2 退出；
没有端口被重写但有些端口对无法完整测试时（端口无法绑定或未收到
应答）以 3 退出，因此结果不能说明配对情况；请使用另一个
`--start` 再运行一次。当 `--start` 和 `--pairs` 不能给出有效端口时，
它以 4 退出；当机器无法打开 socket 时，以 5 退出。它会先尝试 Google 的 STUN
服务器，Google 不应答时再尝试 Cloudflare 的服务器。它只向公共 STUN
服务器发送少量数据包；不会接触节点。`--start` 选择要测试的第一个端口
（默认 34100）；请让它位于 `UDP_PORTS` 之外，因为节点会占用该范围内的端口。

**排除主机自己的 NAT。** 容器的数据包在到达路由器之前也会经过主机上
Docker 的 NAT。该 NAT 会保留源端口，除非两个流量在此发生冲突，
这种情况很少见；但发生冲突时，它会选择另一个端口，即使路由器正常，
脚本也会报告 `REWRITTEN`。路由器的重写会重复发生，冲突则不会，
因此请运行脚本两次。（上面的决定性测试在主机网络上运行，
完全不经过 Docker 的 NAT。）要直接查看它，请在运行后的一分钟内
查看主机的连接表（在主机上以 root 身份执行，并安装 `conntrack` 工具）：

```bash
conntrack -L -p udp --orig-port-src 34100
```

该行的后半部分是主机预期收到的应答。当其中的 `dport=` 仍为
`34100` 时，说明主机使用自己的端口发出了数据包，重写发生在
它之后的路由器上。当它不同时，说明主机的 NAT 更改了端口，
该测试无法说明路由器的任何情况。

**修复。** 更大的 `UDP_PORTS` 范围在这种路由器上没有帮助（见*原因*）。
有效的方法：

1. **使用自己的路由器并启用桥接模式。** 将 ISP 设备设为桥接模式（有些
   ISP 称之为 ONT 模式或“router off”），并在一台自己的路由器上执行 NAT，
   该路由器应保留源端口，并采用独立于端点的映射（通常称为
   endpoint-independent mapping 或“full cone”NAT）；大多数基于 Linux 的
   路由器和 OpenWrt 都能做到。然后改为在自己的路由器上转发 `UDP_PORTS`。
   如果 ISP 设备本身有以上某个名称的设置，开启它可能就足够了。
   代价：整个家庭网络会离线几分钟，而且可能需要 ISP 协助。

曾尝试但没有成功的方法：跳过节点的端口检查。在节点的
`config-mainnet.toml` 中设置 `traversal = "holepunching"` 后，节点会
跳过手动方式及其端口检查，并回退到打洞。在一个受影响的节点上，
它运行了 90 分钟：每次配置交换都记录 `Method:holepunching Success:true`，
但没有买方确认，也没有会话开始，监控一直处于失败状态。
这些尝试在节点通过 NATS 回复配置之后、对等方之间出现任何数据包之前
就停止了，因此部分原因可能在买方一侧；目前尚未完全解释清楚。
我们不推荐这种方法。

更改后，请再次运行决定性测试。一旦收到过入站数据包的端口
保留了自己的端口号，Mysterium 的监控就会在几小时内重新为节点评分，
后续会话会传输数据，**Needs fixing** 条目也会自行消失。

### WebUI 地址 { #webui-address }

节点在 CashPilotClub 隔离网桥上自己的网络命名空间中运行。它的
WebUI 监听该命名空间内的每个地址，工作节点会将 4449 端口发布到
`UI_ADDRESS` 中的主机地址。默认只有 `127.0.0.1`：机器之外的任何设备
都无法访问它，而 CashPilotClub 也不需要访问它。工作节点从节点自己的
Tequila API 读取节点的余额和历史总收益，该 API 位于容器内部。

要在前面放置反向代理，请添加代理连接所使用的那一个地址，
并将 `127.0.0.1` 保持在最前面，例如 `127.0.0.1,172.18.0.1`：

- **代理位于同一台机器上的 Docker 中：** 使用代理所在 Docker 网络的网关
  （`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`）。
  只有该网络上的容器才能访问它。请在部署节点之前创建该网络：
  如果主机没有某个地址，Docker 会拒绝在该地址上发布端口，部署也会失败。
- **代理位于另一台机器上：** 使用这台机器的 LAN 地址。这样 LAN 上的任何设备
  都可以访问 WebUI。已发布端口会经过 Docker 的转发，因此主机
  `INPUT` 规则不会限制它；请在 `DOCKER-USER` 链中用规则限制它，
  或者让代理留在同一台机器上。

绝不要使用 `0.0.0.0`：那会将 WebUI 发布到机器的每个地址。
Tequila API（4050）从不发布；WebUI 从节点内部访问它。

如果从另一台机器打开 WebUI 页面后一直加载，说明路径上的某个环节
静默丢弃了请求：NAT、没有端口转发的 hypervisor，或防火墙。
浏览器会一直等待，直到超时。请检查两件事。第一，4449 是否发布在
你打开的地址上（`docker ps` 会显示绑定）？如果没有，普通 LAN 会立即
显示“connection refused”，但中间的 NAT 或防火墙会将其变成无尽等待。
第二，如果 4449 已发布在那里，路径上的防火墙仍会丢弃它：请在
`DOCKER-USER` 链中允许它，或在 hypervisor 上转发它。SSH 隧道
（`ssh -L 4449:127.0.0.1:4449 <host>`，然后浏览 `http://127.0.0.1:4449`）
可以同时避开这两个问题。

my.mystnodes.com 上的 **Node settings** 按钮链接到节点报告的本地 IP。
对于 CashPilotClub 网桥上的节点，这通常是容器的内部地址，
因此该按钮无法打开 WebUI。请改用 SSH 隧道
（[mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)）。

在部署表单中设置它，然后重新部署该机器的节点；每个工作节点都会保留
自己的值。要恢复为仅回环地址，请输入 `localhost`：表单会将预填的
`127.0.0.1` 视为未改动，并保留为该机器记录的地址。

### Activity 页面 { #activity-page }

节点有自己的网络命名空间，因此 [Activity](../activity.md) 页面会像读取
任何其他收益应用一样读取它。节点为 VPN 客户转发的流量由内核在
该命名空间内路由，不会出现在那里。

## 故障排除 { #troubleshooting }

### “Running but not earning”：监控失败，质量为 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**症状。** 容器正在运行，日志看起来正常。MystNodes 给你发来电子邮件：
*“we're temporarily unable to track its status”*。仪表板没有显示质量
评分，收益也保持不变。

**原因。** 节点无法启动其 VPN 接口。发生这种情况有两种原因，
从外部看起来相同：节点仍会启动、注册并向网络通告自己，
但不传输任何流量。

1. **容器中缺少 `/dev/net/tun`。** Mysterium 通过它提供 `wireguard`
   和 `dvpn` 服务。
2. **容器缺少 `SETUID` 和 `SETGID` capability。** 节点以 root 身份运行，
   仍通过 `sudo ip ...` 和 `sudo iptables ...` 配置其接口和防火墙。
   sudo 在此过程中会切换 uid 和 gid，而以 `--cap-drop ALL` 启动的容器
   无法做到这一点，除非将这两个 capability 加回来。设备可能存在且正常，
   但节点仍然无法使用它。

**确认它。** 询问节点本身。它的 Tequila API（4050）没有发布到主机，
因此请从容器内部询问：

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

缺少设备（原因 1）时，结果如下：

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

设备存在但缺少 capability（原因 2）时，节点只报告
`connect_fail`：

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

在这两种情况下，`docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` 都会返回
`{"status":"failed"}`。

然后分别检查每个原因。两条命令都在容器自己的限制内运行，因此
它们恰好在节点失败的情况下失败：

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

原因 2 也会显示在容器日志中，出现在启动时和每次尝试建立会话时：

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**修复。** 如果容器由 CashPilotClub 部署，请在 CashPilotClub v1.36.6 或更高版本上
**从仪表板重新部署 Mysterium**，工作节点也要使用相同版本。
仪表板会将节点列在 **Needs fixing** 下，并提供 **Redeploy** 按钮。
目录声明了该设备和这些 capability，重新部署会同时应用它们，
并复用 `mysterium-data` 卷，因此节点会保留其身份。

请先检查挂载：
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`。
如果显示 `bind`，说明该容器是在 CashPilotClub 之外创建或修改的，
重新部署会将它移到 `mysterium-data` 卷，而该卷持有不同的身份。
对于这种容器，请使用下面的手动步骤。

对于在 CashPilotClub 之外创建的容器，请使用该设备和
三个 capability 重新创建它。挂载容器当前使用的**相同**数据目录或卷
（`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`）；
使用不同的目录或卷会启动一个新的节点身份。

```bash
docker create --name cashpilot-mysterium \
  --network cashpilot-isolated --restart no --runtime runc \
  -p 127.0.0.1:4449:4449 -p 23000-23029:23000-23029/udp \
  --cap-drop ALL --cap-add NET_ADMIN --cap-add SETUID --cap-add SETGID \
  --device /dev/net/tun \
  --security-opt no-new-privileges:true \
  -v /path/to/your/myst/data:/var/lib/mysterium-node \
  mysteriumnetwork/myst:1.39.9-alpine \
  --ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 \
  --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 \
  --udp.ports=23000:23029 \
  service --agreed-terms-and-conditions
```

如果反向代理需要访问此节点的 WebUI，请为代理连接的每个地址添加一条
`-p <address>:4449:4449`。工作节点的保护只覆盖 CashPilotClub 部署的节点，
因此这个手工容器只创建而不启动，也不设置重启策略：在工作节点
放好隔离墙之前，Docker 绝不应启动它。无论现在还是每次重启后，
都只有在隔离墙的主机规则存在时才启动它（nftables 后端；
对于 `iptables-legacy` 后端，请改为测试
`sudo iptables-legacy -t mangle -S CP-IN | grep -q host`）：

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

与工作节点不同，这只检查表是否存在，而不检查其中的每条规则。
从仪表板重新部署不会接管此容器：在 Docker socket 代理之后，
工作节点无法停止或删除并非由它启动的容器，因此在你自己删除此容器之前，
重新部署会失败。工作节点部署的节点会将其身份保存在 `mysterium-data`
卷上，因此除非该卷已经保存此节点的数据，否则它会是一个新节点。

验证设置已生效：

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**你的身份是安全的。** 它保存在挂载的数据目录
（`/var/lib/mysterium-node/keystore/`）中，而不是容器中，因此重新创建
容器会保留相同的节点身份及其累积的声誉。请用
`docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
确认（Tequila API 只在节点内部监听）；地址必须保持不变。

**在主机上**，`/dev/net/tun` 必须存在（`ls -l /dev/net/tun`）。如果不存在，
请用 `modprobe tun` 加载模块。

修复后，MystNodes 自己的监控需要一段时间才能重新为节点评分。
请等待几个小时，再根据仪表板而不是节点自己的
`monitoring-agent-statuses` 判断结果。

> **已在目录中修复。** 自 v1.5.1 起，目录声明了 `/dev/net/tun`；自
> v1.36.6 起，又声明了 `SETUID` 和 `SETGID` capability，因此 CashPilotClub
> 部署的容器会获得所有这些配置。在此之前部署的容器会保留旧配置，
> 直到你从 UI 重新部署它。
