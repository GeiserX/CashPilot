---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **カテゴリー:** 帯域共有 | **ステータス:** 提供中
>
> **ウェブサイト:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

## 説明 { #description }

MystNodes(Mysterium Network)は、ブロックチェーン技術で構築された分散型の VPN・プロキシネットワークです。ユーザーに VPN、プロキシ、データスクレイピングのサービスを提供するノードを実行することで、MYST トークンを獲得します。NET_ADMIN、SETUID、SETGID のケーパビリティと TUN デバイスが必要で、フェンスで囲まれた収益アプリのブリッジ上にある独自のネットワーク名前空間内でそれらを使います。ノード管理用の Web UI を内蔵しています。住宅用回線と VPS 回線の両方で動作しますが、紹介ボーナスが支払われるのは住宅用 IP 上のノードだけです。

## 収益の目安 { #earning-estimates }

| 指標 | 値 |
|--------|-------|
| 月間の範囲 | $0〜$10(推定) |
| 単位 | デバイス |
| 最低支払額 | 5 MYST |
| 支払い頻度 | ノードの未決済残高が 5 MYST に達するたびにオンチェーンで自動決済 |
| 支払い方法 | 暗号資産 |

> 収益は MYST トークンです。住宅用 IP は収益が大幅に高くなります。管理用のノード WebUI はポート 4449 で、実行しているマシン上(127.0.0.1)にだけ公開されます。別のマシンからは、先に SSH トンネルを開いてから(`ssh -L 4449:127.0.0.1:4449 <host>` を実行し、`http://127.0.0.1:4449` を開きます)、またはリバースプロキシを前に置いてください(下の **WebUI address** を参照)。VPS も利用できます。重要: 初回実行後、ノードの WebUI または CLI で beneficiary(決済)ウォレットを mystnodes.com アカウントと一致するように設定してください。これによりオンチェーン収益がクラウドダッシュボードにリンクされます。

> **パブリック IP ごとに 1 つのノード。** Mysterium はパブリック IP アドレスごとにアクティブなノードを 1 つに厳しく制限しています。同じ IP 上の追加ノードはオフラインと表示され、収益は発生しません。同じネットワークで Docker ノードがすでに実行されている場合は、携帯電話で実行しないでください。追加ノードには別々のパブリック IP(デュアル WAN、別の場所など)を使ってください。フリートは、すでにノードがあるアドレスの背後に 2 つ目のノードがデプロイされる前に警告します。

> **ポート転送を推奨します。** 収益を最大化するため、ノードの UDP 範囲を転送してください。下の **Port forwarding** を参照してください。転送がないと、多くの VPN とプロキシのセッションが接続に失敗し、収入が減ります。ノードは CashPilotClub のフェンスで囲まれたブリッジ、または独自のネットワーク(`CASHPILOT_CONTAINER_NETWORK`)上で動作します。後者のファイアウォールルールは自分で用意してください([分離](../isolation.md)を参照)。`NET_ADMIN`、`SETUID`、`SETGID` のケーパビリティを使います。

## 出金 { #cashing-out }

押すボタンはありません。各ノードは未決済の 5 MYST を保有すると Polygon 上で自動的に決済し、約 21% が手数料(20% の Hermes 手数料と少額のトランザクション手数料)に充てられるため、決済ごとにおよそ 3.9 MYST が beneficiary ウォレットに届きます。各ノードの TequilAPI は /transactor/settle/history で決済を一覧表示します。MystNodes の "total earnings" の数値は過去 30 日間だけを対象としており、残高でも累計でもありません。MystNodes リワードプログラムのボーナス MYST は自動では決済されません。MystNodes ヘルプセンターによると、配布から 30 日以内に Rewards ページで受け取ってください。

## 要件 { #requirements }

| 要件 | 値 |
|-------------|-------|
| 住宅用 IP | 不要 |
| 最低帯域 | なし |
| GPU が必要 | いいえ |
| 最低ストレージ | なし |
| 対応プラットフォーム | Docker、Windows、Macos、Linux、Android、Browser-Extension |

## セットアップ手順 { #setup-instructions }

### 1. アカウントを作成する { #1-create-an-account }

[MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)で登録します。

<small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

### 2. 認証情報を取得する { #2-get-your-credentials }

ノード自体に認証情報は不要で、2 つの設定にはどちらも既定値があります。CashPilotClub は **Settings → Earnings collection**(設定 → 収益の収集)で、アカウントのメールアドレスとパスワードを使って MystNodes にログインします。残高と累計の数値は、ワーカーが読み取るノード自体から取得されます。

### 3. CashPilotClub でデプロイする { #3-deploy-with-cashpilot }

CashPilotClub の Web UI で **Catalog**(カタログ)を開き、**MystNodes** の行で **Add**(追加)をクリックするか、上部バーの **+ Add service**(+ サービスを追加)をクリックしてそこで選択します。どちらの欄にも機能する既定値があるため、そのまま **Deploy MystNodes**(MystNodes をデプロイ)をクリックできます。

## Docker 設定 { #docker-configuration }

- **イメージ:** `mysteriumnetwork/myst`
- **プラットフォーム:** linux/amd64、linux/arm64、linux/arm/v7

### 環境変数 { #environment-variables }

| 変数 | 既定値 | 動作 |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | ノードの WebUI(ポート 4449)を公開するホストアドレス。カンマ区切りで、スペースは入れません。 |
| `UDP_PORTS` | `23000:23029` | ノードがセッションに使う UDP ポートを `start:end` で指定します。同じ範囲を転送してください。32768 未満にします(*Port forwarding* を参照)。変更後に既定値へ戻すには、そのマシンからサービスを削除し(データボリュームは残ります)、再デプロイします。 |

### ポート転送 { #port-forwarding }

各セッションは最初にノードの UDP 範囲へ直接到達しようとし、できない場合は
ホールパンチングにフォールバックしますが、多くの購入者はこれに失敗します。ノードが使うのは
`UDP_PORTS` の範囲(既定は `23000:23029`)だけなので、その範囲を正確に
転送してください。ルーターに 1 つのルールを作成します。

| 欄 | 値 |
|---|---|
| プロトコル | UDP |
| 外部ポート | 23000-23029(使用する `UDP_PORTS`) |
| 内部ポート | 同じく 23000-23029 |
| 内部 IP | ノードを実行するマシンの LAN アドレス |

範囲を選ぶ前に、
[UDP ポートの範囲を選ぶ](../mysterium-fence.md#choosing-the-udp-port-range)を読んでください。
範囲内の 1 つのポートを別のプログラムが保持しているとノードは起動せず、
Linux のエフェメラルポート範囲内にある範囲はランダムに使われる可能性があります。
2.0.6 までにデプロイしたノードを移動しますか?
[Mysterium ノードをフェンスの内側へ移す](../mysterium-fence.md)に従ってください。

そのマシンに固定の LAN アドレス(DHCP 予約)を設定してください。さもないと、リースが
変わった後にルールが誤ったホストを指します。UPnP は機能しません。ノードは
LAN フェンスの内側にあり、ルーターへの通信が遮断されるため、ルーターに転送を
要求できないからです。範囲は手動で転送してください。DMZ は最後の手段です。ルーターの DMZ は
残りのすべての受信トラフィックをノードのホストへ送るため、そのマシン上のほかのサービスが
インターネットに公開される可能性があります。DMZ は、待ち受けるほかのサービスがない専用ホストか、
ノードの UDP 範囲外の受信トラフィックをブロックするホストファイアウォールがある場合にだけ使ってください。

ノードは CashPilotClub のフェンスで囲まれたブリッジ上で動作し、ワーカーはその範囲を
マシン上で 1:1 に公開します(`23000/udp` を `23000/udp` に、という具合です)。そのため、
ルーターでの転送は、ノードがホストのネットワークを共有していた場合と同じです。

範囲は 32768 未満にしてください。ポート 32768〜60999 は Linux のエフェメラル範囲で、マシン上のどのプログラム(DNS ルックアップ、ゲームクライアント、ブラウザー)も、それらの 1 つを短時間保持する可能性があります。ホストのネットワークでは、ノードは使用中のポートを単に飛ばしていましたが、Docker は範囲全体を公開するため、1 つのポートが使用中だとノードの起動に失敗します。その後、ワーカーは以前のノードを戻し、どのポートが使われていたかを示します。

各セッションは約 2 つのポートを使うため、既定の 30 ポートでは約 15 のセッションを
同時に処理できます。これはホームノードが受け取る数を上回ります。20〜30 ポートの範囲で
十分です。それより広くしてもコストが増えるだけで、何も解決しません。Docker の既定の
ユーザーランドプロキシでは、公開した各ポートが約 2.5 MB のメモリーを消費します(Docker は
ポートごとに 2 つの小さなプロキシプロセスを起動します。101 ポートでは約 250 MB でした)。
`"userland-proxy": false` では、そのようなプロセスはありません。どちらの場合も、
ポートが増えるごとにノードの起動と削除に時間がかかります。101 ポートでは起動に 3.7 秒、
削除に 7.1 秒、300 ポートでは 11.7 秒と 19.2 秒、1,000 ポートでは 51 秒と
84 秒でした。CashPilotClub が受け入れるのは最大 300 ポートの範囲です。それより広い範囲で
すでに実行中のノードは動き続けますが、範囲を狭くするまで再デプロイは拒否されます。
すべてのセッションが失敗するノードは、ポートが不足しているのではありません。
[UDP 送信元ポートを書き換えるルーター](#routers-that-rewrite-udp-source-ports)を参照してください。
既定値は 2.0.6 までは `56000:56100`、2.0.7 と 2.1.0 では
`56000:56029` で、どちらもエフェメラル範囲内でした。ノードは再デプロイ時に記録済みの
範囲を保持しますが、その範囲が 300 ポートより広い場合は例外です。移動するには、
`UDP_PORTS` に、既定値以外の 32768 未満の空いた範囲(例: `23100:23129`)を設定し、
ルーターの転送も一致するように変更して、再デプロイします。既定値と同じ値は
欄を変更していないものとして読まれるため、記録済みの範囲が残ります。既定値そのものを
使うには、そのマシンからサービスを削除し(データボリュームは残ります)、再デプロイしてください。

または、記録済みの範囲を保持したままホスト上で予約し、カーネルがそのポートを
ほかのプログラムに割り当てないようにしてから、ルーターに触れずに再デプロイします。
`56000:56100` の場合は、ノードを実行しているマシンで、まず
`sysctl net.ipv4.ip_local_reserved_ports` を読みます。すでに範囲が一覧にある場合は、
`56000-56100` をカンマ区切りで追加し、その一覧全体を下の両方のコマンドで使ってください。
さもないと、最初のコマンドが既存の予約を消してしまいます。

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

`/etc/sysctl.d/` 配下のファイルにより、再起動後も設定が保持されます。予約が止めるのは、
カーネルがそれらのポートを自動で割り当てることだけです。マシン上のプログラムが番号を指定して
その 1 つにバインドすれば、引き続きそのポートを取得でき、ノードの起動は以前と同様に失敗します。
ワーカーはホストの設定を読めません(独自のネットワークで動作し、そこには独自のコピーがあるためです)。
そのため、予約した後も範囲に関するフリートの警告は残ります。範囲を予約できたら、それでも再デプロイしてください。

**別の sysctl ファイルが起動時に予約を元に戻すことがあります。** ファイルは順番に読まれ、
最後に `net.ipv4.ip_local_reserved_ports` を設定したものが優先されます。並べ替えで後になる
`99-something.conf` などのファイルが別のプログラムのために同じ設定をしていると、
次回の再起動後に予約は消え、それを知らせるものは何もありません。これを設定しているすべてのファイルを探します。

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

最初の出力では、`reserved_ports` の行はすぐ上のヘッダーに属します。

結合した一覧全体を 1 つのファイルに入れ、それを設定しているその他すべてのファイル内の
行をコメントアウトし、次回の再起動後にもう一度 `sysctl net.ipv4.ip_local_reserved_ports`
を読んでください。ほかのファイルが、それを書き換えるパッケージやツールに属している場合、
編集は保持されません。代わりに、結合した一覧が最後に読まれるよう、自分のファイルには
並べ替えで後になる名前を付けてください。`systemd-sysctl`(上の最初のコマンド)では、
出力の最後のファイルが優先されます。`/etc/sysctl.conf` は `99-sysctl.conf` リンクを
通じてしか読まれないため、その後に並ぶ `zz-mysterium.conf` などの名前のファイルでも
上書きできます。systemd がない環境の `sysctl --system` では、すべてのディレクトリーの後に
`/etc/sysctl.conf` が読まれ、その後に並ぶファイル名はありません。そこに別の設定があれば、
その行に結合した一覧を入れてください。ツールが `/etc/sysctl.conf` 自体を書き換える場合は、
そのツール独自の設定で結合した一覧を指定してください。さもないと、次の書き換えで予約が消えます。

**`DOCKER-USER` の独自ファイアウォールがセッションを破棄する場合があります。** ノードが
CashPilotClub のブリッジ上にあると、UDP 範囲への顧客のパケットはホスト自体ではなく
コンテナへ転送されます。パケットは Docker の `DOCKER-USER` チェーンを通過します。
ここの末尾に、`-i <wan interface> -j DROP` のようにインターネットから来るものを
破棄するルールがあると、転送した範囲へのすべてのセッションがそこで破棄されます。
そのドロップのすぐ上に、独自のインターフェースと範囲を使うルールを、既存の拒否ルールより
下に追加し、それらが引き続き適用されるようにしてください。このルールはパケットを許可するのではなく
Docker 自身のルールへ戻すため、未公開ポートに対する Docker のフィルターは引き続き適用されます。
`sudo iptables -L DOCKER-USER --line-numbers` でドロップの位置を調べ、その番号に挿入します。
`cp-isolated` は CashPilotClub が作成するブリッジです。独自のネットワーク
(`CASHPILOT_CONTAINER_NETWORK`)では、そのネットワークのブリッジを使ってください。

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

パケットがこのチェーンに到達した時点で、Docker はすでに宛先を書き換えています。
そのため、`--dport` だけでは、別のホストポートをこの範囲内のポートに対応付けている
別のコンテナにも一致する可能性があります。`--ctorigdstport` マッチはパケットの送信先だった
ポートも確認し、`--ctstate DNAT` は Docker がそれを書き換えたこと(公開されたポートだけに
起こります)を確認します。ノードは範囲を 1:1 に公開してそれらのホストポートを保持するため、
一致するのはノード自身のセッションだけです。

次に、起動時にルールを読み込む場所(例: `netfilter-persistent` を使う場合は
`/etc/iptables/rules.v4`)に同じ順序で保存してください。さもないと再起動後に消えます。
保存したファイルをライブチェーン(`sudo iptables -S DOCKER-USER`)と照合してください。
両者がずれることがあるからです。次回の再起動後にもライブチェーンをもう一度確認してください。

ノード自身のチェックで確認できます。変更直後の時刻を控え、新しいセッションを待ち、
その時刻以降のログだけを読んでください。古い成功が今回の結果を証明しないようにするためです。

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

`All ports [...] are reachable` と表示されるはずです。この行が対象とするのは
角括弧内のポートなので、使用する範囲と比較してください。

**確認します。** いくつかのセッションの後、ノードを実行しているマシンで次を実行します。

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` は、購入者のパケットが転送を通じてノードに届いたことを
意味します。これはセッションが機能することを証明しません。それには、ノードの応答が
通知したポートから出ることも必要です。UDP 送信元ポートを書き換えるルーターは、
この行が `true` のままでもそれを破壊します
([UDP 送信元ポートを書き換えるルーター](#routers-that-rewrite-udp-source-ports)を参照)。
`Method:manual Success:false` の行だけがあり、それぞれの後に
`Method:holepunching` が続く場合は、転送が機能していないことを意味します。ノードの `/nat/type` は
転送が機能してもしなくても `prcone` を報告し続けるため、これを判断材料にしないでください。

CashPilotClub も 30 分ごとにこれを確認します。過去 6 時間に少なくとも 5 回の直接接続の失敗があり、
成功が 1 回もないノードは、転送すべき範囲とアドレスとともにダッシュボードの
**Needs fixing**(修正が必要)に一覧表示されます。セッションが直接接続されると、この項目は
自動で消えます。まだセッションがないノードはフラグが付きません。ダッシュボードの一覧は
1 時間ごと、または開いたときに再読み込みされます。

同じ 30 分ごとの巡回で、ワーカーはノード自体にも読み取り専用で Mysterium の監視ステータスと
最後に完了した 5 つのセッションを問い合わせます。監視ステータスが `failed` の場合、および
それら 5 つのセッションがそれぞれデータをまったく転送せずに約 1 分後に終了した場合に、
ノードを **Needs fixing**(修正が必要)に一覧表示します。`/dev/net/tun` や
`SETUID`/`SETGID` の欠落を除外した後は、どちらも次のセクションの問題を示します。

### UDP 送信元ポートを書き換えるルーター { #routers-that-rewrite-udp-source-ports }

**症状。** ノードはオンラインで、ポートチェックには `All ports [...] are reachable` と表示され、
ログにも `Method:manual Success:true` とあるのに、収益が発生しません。
すべてのセッションが約 60 秒後に、送受信とも 0 バイトで終了します。

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` は `{"status":"failed"}` を返し、
`/node/monitoring-agent-statuses` には `tun_device_problem` がなく `connect_fail` が表示されます。
ノードの STUN チェックは、正常な行が `full` を示すところで `NATType:restricted` を記録し
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`)、
Mysterium のディスカバリーはほとんどの購入者へのノードの提供を停止します。
`SETUID`/`SETGID` や `/dev/net/tun` の欠落もほぼ同じように見えるため、まず
[下のセクション](#running-but-not-earning-monitoring-failed-quality-0)でそれらを除外してください。

**原因。** マシンの前にあるルーターは、受信トラフィックで有効になるアドレス依存の
マッピングを使っています。外部ポート P に何も着信していない間は、P からの送信フローは
ポート番号を保持します。外部から P にパケットが 1 つでも到達すると、それ以降に P から
別のアドレスへ出るすべてのフローは、書き換えられた送信元ポートで出ていきます。
これは、パケットが何かに到達するかどうかに関係なく起こります。ホストのファイアウォールが
破棄するポートも影響を受けます。

すべての Mysterium セッションがまさにこれを行います。セッション前に、ノードのポート
チェックがエコーサーバーからセッションポートへパケットを 1 つ送らせるため、そのポートには
マークが付きます。次にノードがそのポートから購入者へ応答すると、ルーターが応答の送信元
ポートを書き換え、ノードが提示していないポートから来たため購入者のクライアントはそれを
破棄します。セッションは確立されますが、1 バイトも転送されずにタイムアウトします。
受信は全体を通じて機能するため、受信だけをテストするすべてのチェックに合格します。
`UDP_PORTS` の範囲を広げても役に立ちません。各セッションが使用前に自分のポートにマークを付けるからです。

これらのボックスの一部(ISP のルーター内蔵光回線終端装置であることが多い)は、送信 UDP ポートを
ペアでも予約します。ポート P をマッピングするときに P XOR 1(23000 と 23001、23002 と 23003)を
保持し、後でペアのもう一方のポートから出るフローはランダムなポートで出ていきます。
これは実在しますが、副次的なものです。これだけでは数パーセントのポートだけが書き換えられ、
広い範囲ではほとんどありませんでした。

**確認します。** 決定的なテストは、別のネットワークからポートへパケットを 1 つ送信し、
その後、同じポートから出るフローについてパブリック STUN サーバーにどのポートが見えるかを
尋ねることです。ノードは `UDP_PORTS` のすべてのポートを保持するため、自宅ネットワーク外の
2 台目のマシン(携帯電話のテザリング、VPS、知人の回線)と、ノードを停止した数分間が必要です。
CashPilotClub には、Python 3 以外に依存関係がない STUN 側の小さなスクリプトが同梱されています。
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py)。
Docker Engine を備えた Linux ホストで実行してください。Docker Desktop(macOS、Windows)は
すべてのコンテナの前に独自の NAT を置くため、ルーターの動作に関係なくすべてのポートを書き換えます。

1. ノードのマシンで、スクリプトとイメージを先に取得し、ルーターの状態が新しい間に
   ダウンロードが必要ないようにします。

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. `UDP_PORTS` 内から奇数のポートを 2 つ選び(例: `23011` と `23021`)、CashPilotClub の
   ダッシュボードの **Stop**(停止)でノードを停止します。単純な `docker stop` は意図した停止として
   記録されないため、テストの途中でワーカーがノードを再起動する可能性があります。奇数のポートを
   選ぶのは、スクリプトが各ペアの奇数ポートを最初にテストするためです。偶数のパートナーは
   2 番目で、下のペアリングの影響により、外部からのパケットがなくてもそちらが書き換えられる可能性があります。
3. 外部のマシンから、パブリックアドレスの `23021` にパケットを 1 つ送信します
   (`23011` には何も送信しません)。
   `echo x | nc -u -w1 <your public IP> 23021`。
   `nc` ではパケットが到着したかどうかはわかりません。確実にするには、送信している間に
   ノードのマシンで待ち受けます。
   `sudo tcpdump -ni any -c 1 udp port 23021`。何も表示されなければ、パケットが誤ったアドレスへ
   行ったか、転送がそのポートを対象としていません。この場合、両方のポートが `kept` を返しても
   何も証明しません。
4. 1 分以内に、ノードのマシンで、ホストのネットワーク上の両方のペアに対してスクリプトを実行します。

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. ダッシュボードの **Start**(開始)でノードを再起動します。

奇数の 2 つのポートだけを読みます。このマッピングを持つルーターでは、`23021` が
`REWRITTEN` を返し、`23011` が `kept` を返します。正常なルーターでは両方が番号を保持します。
`23011` も書き換えられる場合は、別の奇数のポート 2 つでステップ 2〜5 をもう一度実行します。
ステップ 3 の `nc` と `tcpdump` のコマンドに新しいポートを入れ、ステップ 4 の各 `--start` には
2 つのポートのそれぞれのすぐ下の偶数を指定してください。`UDP_PORTS` の範囲にこれらのポートが
含まれない場合も同じです。すべてのポートが書き換えられて返ってくる場合は、何かがすべてのポートを
書き換えています。下を参照してください。

受信パケットなしで実行すると、スクリプトは副次的なペアリングの影響だけを検出します。
その用途であれば、ノードの実行中にノードのネットワーク名前空間内でも機能します。

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

ポートもペアにするルーターでは、各ペアの偶数ポートが書き換えられて返ってきます。

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

正常な回線では、すべてのポートが独自の番号で返ってきます。すべてのポートが書き換えられて
返ってくる場合、スクリプトはそれを個別に報告します。それはすべてのポートを書き換える NAT
(対称 NAT、キャリアグレード NAT、VPN、Docker Desktop 独自の NAT)です。このテストは
転送のないポートだけを測定するため、`UDP_PORTS` の転送がノードに届くかどうかは示しません。
それを確認するのはノード自身のポートチェックです。キャリアグレード NAT の内側ではどの転送も
届きません。VPN の内側では、プロバイダーが UDP ポートをあなたに転送している場合だけ届きます。
スクリプトは、すべてのペアがテストされ、すべてのポートが番号を保持した場合に 0、
1 つが書き換えられた場合に 1、STUN サーバーが応答しなかった場合に 2、何も書き換えられなかったが
一部のペアを完全にはテストできなかった場合(ポートをバインドできない、応答がないなど)に 3 で
終了します。この場合、結果はペアリングについて何も示さないため、別の `--start` で実行し直してください。
`--start` と `--pairs` が実際のポートを指定していない場合は 4、マシンがソケットを開けなかった場合は 5 で
終了します。最初に Google の STUN サーバーを試し、Google が応答しない場合は Cloudflare のものを試します。
パブリック STUN サーバーへ少数のパケットを送るだけで、ノードには触れません。`--start` は
最初にテストするポートを選びます(既定は 34100)。ノードが保持する `UDP_PORTS` の外にしてください。

**ホスト自身の NAT を除外します。** コンテナのパケットはルーターに届く前に、ホスト上の Docker の
NAT も通過します。その NAT は、2 つのフローが競合するまれな場合を除き送信元ポートを保持しますが、
競合時には別のものを選び、正常なルーターでもスクリプトは `REWRITTEN` と報告します。ルーターの
書き換えは繰り返されますが、競合は繰り返されないため、スクリプトを 2 回実行してください
(上の決定的なテストはホストのネットワークで実行され、Docker の NAT をまったく通過しません)。
直接確認するには、実行から 1 分以内にホストの接続テーブルを調べます(ホスト上で root として、
`conntrack` ツールをインストールした状態で)。

```bash
conntrack -L -p udp --orig-port-src 34100
```

行の後半は、ホストが想定する応答です。その `dport=` がまだ `34100` なら、ホストはパケットを
独自のポートで送信しており、書き換えはその先のルーターで起こっています。異なる場合は、
ホストの NAT が変更したのであり、テストはルーターについて何も示しません。

**修正。** この種のルーターでは `UDP_PORTS` の範囲を広げても役に立ちません(*原因*を参照)。
有効な方法は次のとおりです。

1. **独自のルーターでブリッジモードにする。** ISP のボックスをブリッジモード(ISP によっては
   ONT モードや "router off" と呼ばれます)にし、送信元ポートを保持してエンドポイントとは
   独立してマッピングする独自のルーター(エンドポイント独立マッピングや "full cone" NAT と
   呼ばれることが多いもの)で NAT を行います。Linux ベースのルーターと OpenWrt のほとんどが
   これに対応しています。次に、代わりにそのルーターで `UDP_PORTS` を転送します。ISP のボックス自体に
   これらの名前の設定があれば、それをオンにするだけで十分な場合があります。コスト: 家全体が
   数分間オフラインになり、ISP の支援が必要な場合があります。

成功しなかった方法: ノードのポートチェックを飛ばすことです。ノードの `config-mainnet.toml` に
`traversal = "holepunching"` を設定すると、ノードは手動方式とそのポートチェックを飛ばし、
ホールパンチングにフォールバックします。影響を受けるノードで 90 分間実行したところ、
すべての設定交換で `Method:holepunching Success:true` が記録されましたが、購入者の応答確認は
一度もなく、セッションも開始されず、監視は失敗したままでした。試行は、ピア間でパケットが
交換される前の、NATS 経由のノードの設定応答の後に停止しました。そのため、原因の一部は購入者側に
ある可能性がありますが、まだ完全には説明されていません。私たちはこの方法を推奨しません。

変更後に決定的なテストをもう一度実行してください。受信パケットを受け取ったポートが番号を保持するようになれば、
Mysterium の監視は数時間以内にノードを再評価し、次のセッションでデータが転送され、
**Needs fixing**(修正が必要)の項目が自動で消えます。

### WebUI アドレス { #webui-address }

ノードは CashPilotClub のフェンスで囲まれたブリッジ上の独自のネットワーク名前空間で動作します。
WebUI はその名前空間内のすべてのアドレスで待ち受け、ワーカーは `UI_ADDRESS` の
ホストアドレスでポート 4449 を公開します。既定では `127.0.0.1` だけです。
マシン外からは到達できず、CashPilotClub もそれを必要としません。ワーカーはノードの残高と
累計を、コンテナ内にあるノード自身の Tequila API から読み取ります。

リバースプロキシを前に置くには、プロキシが接続する 1 つのアドレスを追加し、
`127.0.0.1` を先頭に保持します(例: `127.0.0.1,172.18.0.1`)。

- **同じマシン上の Docker 内のプロキシ:** プロキシの Docker ネットワークのゲートウェイ
  (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`)です。
  そのネットワーク上のコンテナだけが到達できます。ノードをデプロイする前にそのネットワークを
  作成してください。ホストにないアドレスへの公開を Docker は拒否し、デプロイに失敗します。
- **別のマシン上のプロキシ:** このマシンの LAN アドレスです。これにより LAN 上のどこからでも
  WebUI に到達できます。公開ポートは Docker の転送を通るため、ホストの `INPUT` ルールでは
  制限されません。`DOCKER-USER` チェーンのルールで制限するか、プロキシを同じマシンに置いてください。

`0.0.0.0` は絶対に使わないでください。マシンのすべてのアドレスで WebUI が公開されます。
Tequila API(4050)が公開されることはありません。WebUI はノード内からそれに到達します。

別のマシンから WebUI ページがいつまでも読み込まれ続ける場合、経路上の何か(NAT、ポート転送のない
ハイパーバイザー、ファイアウォール)がリクエストを通知なく破棄しています。ブラウザーは
タイムアウトまで待ちます。2 点を確認してください。1 つ目は、開いたアドレスで 4449 が公開されているか
です(`docker ps` にバインドが表示されます)。公開されていない場合、通常の LAN ではすぐに
"connection refused" と表示されますが、間に NAT やファイアウォールがあると、それが終わりのない
待機に変わります。2 つ目は、そこで 4449 が公開されている場合でも、経路上のファイアウォールが
それを破棄している可能性です。`DOCKER-USER` チェーンで許可するか、ハイパーバイザーで転送してください。
SSH トンネル(`ssh -L 4449:127.0.0.1:4449 <host>` を実行してから `http://127.0.0.1:4449` を開く)なら、
どちらも回避できます。

my.mystnodes.com の **Node settings**(ノード設定)ボタンは、ノードが報告するローカル IP にリンクします。
CashPilotClub のブリッジ上のノードでは、それは通常コンテナの内部アドレスなので、このボタンでは
WebUI を開けません。代わりに SSH トンネルを使ってください
([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535))。

デプロイフォームで設定し、そのマシンのノードを再デプロイします。各ワーカーが独自の値を保持します。
ループバックだけへ戻すには、`localhost` と入力します。フォームは事前入力された `127.0.0.1` を
未変更として扱い、そのマシンに記録されたアドレスを保持します。

### アクティビティページ { #activity-page }

ノードには独自のネットワーク名前空間があるため、[アクティビティ](../activity.md)ページは
ほかの収益アプリと同じようにそれを読み取ります。ノードが VPN 顧客のために転送するトラフィックは、
その名前空間内のカーネルによってルーティングされるため、そこには表示されません。

## トラブルシューティング { #troubleshooting }

### 「実行中だが収益がない」: 監視が失敗し、品質が 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**症状。** コンテナは起動しており、ログも正常に見えます。MystNodes から
*「現在、ステータスを一時的に追跡できません」* というメールが届きます。
ダッシュボードには品質スコアが表示されず、収益も横ばいのままです。

**原因。** ノードが VPN インターフェースを起動できていません。これには 2 つの原因があり、
外部からは同じに見えます。ノードは起動して登録し、ネットワークへの広告も続けますが、
トラフィックを転送しません。

1. **コンテナに `/dev/net/tun` がありません。** Mysterium はこれを通じて `wireguard` と
   `dvpn` を提供します。
2. **コンテナに `SETUID` と `SETGID` のケーパビリティがありません。** ノードは root で
   実行されますが、それでも `sudo ip ...` と `sudo iptables ...` を通じてインターフェースと
   ファイアウォールを設定します。sudo はその過程で uid と gid を切り替えますが、
   `--cap-drop ALL` で起動したコンテナでは、これら 2 つのケーパビリティを戻さない限り
   それができません。デバイスが正しく存在していても、ノードはそれを使えません。

**確認します。** ノード自体に問い合わせます。その Tequila API(4050)はホストに公開されていないため、
コンテナ内から問い合わせてください。

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

デバイスの欠落(原因 1)は次のように表示されます。

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

デバイスがありケーパビリティがない場合(原因 2)、ノードは `connect_fail` だけを報告します。

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

どちらの場合も `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` は
`{"status":"failed"}` を返します。

次に各原因を確認します。どちらのコマンドもコンテナ自身の制限内で実行されるため、
ノードが失敗するときとまったく同じ条件で失敗します。

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

原因 2 は、起動時とセッションを試みるたびにコンテナのログにも表示されます。

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**修正。** CashPilotClub がコンテナをデプロイした場合は、ワーカーも同じバージョンの
CashPilotClub v1.36.6 以降で、**ダッシュボードから Mysterium を再デプロイ**してください。
ダッシュボードの **Needs fixing**(修正が必要)には、ノードと **Redeploy**(再デプロイ)ボタンが
表示されます。カタログがデバイスとケーパビリティを宣言しており、再デプロイで両方が適用されます。
`mysterium-data` ボリュームは再利用されるため、ノードは識別情報を保持します。

先にマウントを確認してください。
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`。
`bind` と表示される場合、そのコンテナは CashPilotClub の外で作成または変更されており、
再デプロイすると別の識別情報を持つ `mysterium-data` ボリュームへ移ってしまいます。
そのコンテナには下の手動手順を使ってください。

CashPilotClub の外で作成したコンテナの場合は、デバイスと 3 つのケーパビリティを付けて
作り直します。コンテナが現在使用している**同じ**データディレクトリーまたはボリュームを
マウントしてください(`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`)。
別のものでは新しいノードの識別情報が始まります。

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

リバースプロキシがこのノードの WebUI に到達する場合は、接続先のアドレスごとに
`-p <address>:4449:4449` を追加してください。ワーカーのガードは CashPilotClub がデプロイした
ノードだけを対象とするため、この手作りのコンテナは起動せず作成だけを行い、再起動ポリシーも
ありません。ワーカーがフェンスを設置する前に Docker が起動しないようにするためです。
フェンスのホストルールがあるときだけ、初回と再起動のたびに起動してください(nftables バックエンド。
`iptables-legacy` の場合は、代わりに `sudo iptables-legacy -t mangle -S CP-IN | grep -q host` で
テストします)。

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

これは、ワーカーが行うのと同じように、テーブルの存在を確認するもので、中のすべてのルールを
確認するものではありません。ダッシュボードからの再デプロイではこのコンテナを引き継げません。
Docker ソケットプロキシの内側では、ワーカーは自分が起動していないコンテナを停止または削除
できないため、このコンテナを自分で削除するまで再デプロイは失敗します。ワーカーがデプロイする
ノードは `mysterium-data` ボリュームに識別情報を保持するため、そのボリュームにすでにこのノードの
データがある場合を除き、新しいノードになります。

反映されたことを確認します。

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**識別情報は安全です。** それはコンテナではなく、マウントしたデータディレクトリー
(`/var/lib/mysterium-node/keystore/`)にあるため、コンテナを作り直しても同じノードの識別情報と
蓄積された評価が保持されます。`docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
で確認してください(Tequila API はノード内でだけ待ち受けます)。アドレスが変わっていない必要があります。

**ホスト上**には `/dev/net/tun` が必要です(`ls -l /dev/net/tun`)。ない場合は、`modprobe tun` で
モジュールを読み込みます。

修正後、MystNodes 自身の監視がノードを再評価するには時間がかかります。ノード自身の
`monitoring-agent-statuses` ではなくダッシュボードで判断する場合は、数時間待ってください。

> **カタログでは修正済みです。** v1.5.1 以降は `/dev/net/tun`、v1.36.6 以降は
> `SETUID` と `SETGID` のケーパビリティを宣言しているため、CashPilotClub がデプロイする
> コンテナはこれらすべてを取得します。それより前にデプロイされたコンテナは、UI から
> 再デプロイするまで古い構成のままです。
