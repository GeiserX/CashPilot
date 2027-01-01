---
source_hash: db2bae11fa9c
---
# CashPilotClub とほかのツールの比較 { #how-cashpilot-compares }

このページでは、複数の不労所得アプリを Docker で動かすほかのオープンなプロジェクトと CashPilotClub を比較します。どのプロジェクトも 2026-12-09 に、最新のコミットとリリース、スター数、今も起動する終了済みのプロバイダーを確認しました。同じ日に、IGM と CashFactory のセルもすべて読み直しました。money4band と HA アドオンの列は、下に挙げたリリースを説明しており、これらは 2026-11-04 に読みました。CashPilotClub の列は 2026-11-28 に、InternetIncome の列は 2026-12-09 に読みました。ほかのプロジェクトについての各セルは、その根拠となるファイルに固定のコミットでリンクしているので、自分で確かめられます。セルが間違っているか古くなっている場合は、[issue を作成](https://github.com/GeiserX/CashPilot/issues)してください。

## 比較したプロジェクト { #projects-compared }

| プロジェクト | 確認したもの | 2026-12-09 時点のスター数 | ライセンス |
|---|---|---|---|
| [money4band][m4b-tree] | リリース 5.0.0、タグのコミット `af9d903`(2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | リリース 3.0.0-beta.10、タグのコミット `79f0193`(2026-12-04)と、そのクローズドなバイナリについての README の記述 | 245 | プロプライエタリ、[独自ライセンス v1.4][igm-license] |
| [InternetIncome][ii-tree] | `91c3389` 時点の `main`(2026-12-07) | 259 | LICENSE ファイルなし。[README][ii-license] は元のものの複製を認め、改変した複製の配布を禁じています |
| [CashFactory][cf-tree] | `0ff4bd0` 時点の `main`(2025-04-08) | 410 | [LICENSE][cf-license-file] ファイルは GPL-3.0 ですが、[README][cf-license] は改変した複製の配布を禁じています |
| [home-assistant-passive-income][ha-tree] (HA アドオン) | リリース 2.0.6、`bf4b9f4`(2026-11-03) | 106 | Unlicense |
| CashPilotClub | `main` 上の現在のカタログ。この列の数は生成されたものなので、カタログが変わるたびに変わります | 91 | GPL-3.0 |

確認した時点で、money4band には 2 つのコードラインがありました。既定のブランチ `main`(`3bfafb1`)には 4.x のコードがあり、リリース 5.0.0 は別の履歴からビルドされていました。その後、`main` は 5.x に移りました。現在は `de001e9`(2026-11-23)で、リリース 5.1.2 から 3 コミット後です。このページではリリース 5.0.0 を比較しています。

IGM の Web UI、フリート管理、インストーラーのバイナリはクローズドソースで、リポジトリにはありません。セルがそれらに依存する場合は「README の記述」と書き、README の該当行にリンクしています。IGM の列のそれ以外はすべて、リポジトリにあるシェルスクリプトと compose ファイルによるものです。

対象外としたもの: [earning-machine](https://github.com/jf-m/earning-machine) と [passiveMachine](https://github.com/Xpl0itU/passiveMachine) は 2024 年以降コミットがありません。GitHub で検索しても、複数のアプリを動かすもので保守されているものはほかに見つからず、単一のアプリのイメージだけでした。

## 要点 { #short-version }

- **InternetIncome、money4band、IGM、そして v1.69.0 以降の CashPilotClub は、プロキシを通じて多くの IP で稼げます。** 最初の 3 つは各アプリをプロキシごとに 1 つ動かし、プロキシは InternetIncome の主要な機能です。CashPilotClub は、ワーカーにすでにデプロイしたサービスの追加のコピーを、それぞれ SOCKS5、HTTP CONNECT、または Tailscale の出口ノードのプロキシを通じて動かします([プロキシ経由のコピー](proxies.md))。
- **InternetIncome は 25、IGM は 20、CashPilotClub のワーカーは <!-- n:docker -->31<!-- /n --> のアプリを起動します。** CashPilotClub が全体で追跡するサービスはより多く(<!-- n:live -->63<!-- /n -->)、自分では動かさないブラウザー拡張、デスクトップ、GPU のサービスも追跡しています。v1.64.0 以降は、指定した任意のイメージを[カスタムサービス](custom-services.md)として動かすこともできます。
- **money4band と IGM は毎日の報酬をあなたの代わりに受け取りますが、CashPilotClub は受け取りません。** money4band と IGM は、Watchtower でアプリのイメージを最新に保ちます。money4band では、Watchtower が Docker ソケットを持ちます。IGM では、IGM Guard が切り替えたあとはソケットプロキシを経由し、Guard がオフのときはソケットを持ちます。v3.2.1 以降、CashPilotClub には独自の毎日のチェックがあり、ソケットプロキシを通じて行います。新規インストールは自動で更新され、アップグレード済みのインストールはチェックがオフの状態で始まります。ダイジェストで固定したイメージは飛ばします。新しいビルドが失敗すると古いコンテナを再び起動し、それも失敗した場合はそのことを知らせます。
- **プロバイダーのアカウントから残高を読み取り、履歴を残すのは、ここでは CashPilotClub だけです。** money4band 5.0.0 が表示するのは、あなたのアカウントではなく、自身のカタログに基づく見積もりです。ほかのものは各プロバイダーのダッシュボードにリンクしています。
- **多くのサーバーに 1 つの UI を持つオープンソースのものは、ここでは CashPilotClub だけです。** IGM の README はフリート管理をうたっていますが、そのコードはクローズドなバイナリの中にあります。
- **CashPilotClub(v1.70.0 以降)と IGM(3.0.0-beta.10、2026-12-04 以降)は、既定で収益アプリのコンテナを LAN から切り離しますが、制限があります。** IGM では、この既定は新規インストールと、IGM のアプリがまだないインストールに適用されます。すでに IGM のアプリを動かしているインストールは、IGM Guard をオンにするまでオフのままです([リリースノート][igm-release]、[コード][igm-guard-mode])。CashPilotClub では、新規インストールと、Docker の既定のブリッジに収益アプリがないアップグレード済みのインストールでオンです。収益アプリがすでにそのブリッジにあるアップグレード済みのインストールでは、分離をオンにするまで収益アプリはそこにとどまります。また、`CASHPILOT_CONTAINER_NETWORK` で指定したネットワークには、CashPilotClub はフェンスを設けません([分離](isolation.md#modes))。2.0.7 以降は Mysterium もフェンスの内側で動きます。2.0.6 までにデプロイしたノードは、再デプロイするまで、フェンスなしでホストのネットワークにとどまります([フェンスの内側の Mysterium](mysterium-fence.md))。
- **ここにあるほかのプロジェクトはどれも、2026 年に帯域の共有を終了した IPRoyal Pawns を今も起動します([Pawns][pawns-end])。** 終了済みのプロバイダーを、IGM は今も 5、InternetIncome は 4、money4band 5.0.0 は 3(5.1.2 では 1)、CashFactory は 2、HA アドオンは 1 つ提供しています([下の表の行](#side-by-side))。CashPilotClub はカタログを保守しており、終了済みとしたプロバイダーをすべて非表示にし、そのデプロイを拒否します。そのほとんどについて、理由を[終了したサービス](discontinued-services.md)に載せています。毎週のチェックで、機能しなくなったプロバイダーのリンクを探します([ワークフロー][cp-liveness])。

## 横並びの比較 { #side-by-side }

CashPilotClub の列は、リリースではなく `main` 上の現在のカタログを説明しています。この列の数はカタログから生成されるので、リリースとリリースの間は、まだリリースされていないコードを説明していることがあります。この列の各セルは短く、詳細とコードへのリンクは[表の下の注記](#cashpilot-notes)にあります。ほかの列は、上の表のコミットを説明しています。

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | HA アドオン |
|---|---|---|---|---|---|---|
| 起動できるアプリ([数え方](#how-we-counted)を参照) | ワーカーが動かすものが <!-- n:docker -->31<!-- /n -->、加えて[カスタムイメージ](custom-services.md)。全体で追跡するのは <!-- n:live -->63<!-- /n --> | 15([カタログ][m4b-catalog])。README は 35 としていますが、これはコミュニティのアプリと廃止したアプリを[含みます][m4b-readme-35] | 20([apps.json][igm-apps]) | 25([スクリプト][ii-script]) | 11([compose ファイル][cf-compose]) | 10([アドオンのフォルダー][ha-tree]) |
| 今も起動する終了済みのプロバイダー([数え方](#how-we-counted)を参照) | なし。終了済み、故障中、または廃止としたプロバイダーは非表示になり、デプロイ時に拒否されます([コード][cp-undeployable]) | 15 のうち 3: IPRoyal Pawns、BearShare、PacketShare([カタログ][m4b-catalog])。リリース 5.1.2 は BearShare と PacketShare を廃止しましたが、Pawns は今も起動します([5.1.2][m4b-512-pawns]) | `apps.json` の 20 のうち 5: Pawns、Peer2Profit、SpeedShare、GagaNode、WizardGain([apps][igm-apps])。compose ファイルには BearShare と PacketShare の定義も残っており、全部で 7 です([compose][igm-bearshare]、[compose][igm-packetshare]) | 25 のうち 4: Pawns、PacketShare、Peer2Profit、WizardGain([スクリプト][ii-pawns]、[2][ii-packetshare]、[3][ii-p2p]、[4][ii-wizardgain])。Depin のブロックは、2025 年 8 月にノードの報酬が終了した Gradient にもログインします([スクリプト][ii-depin]) | 11 のうち 2: Pawns と Peer2Profit([compose][cf-dead]) | 10 のうち 1: Pawns([アドオン][ha-pawns]) |
| インストール方法 | Docker Compose: UI が 1 つと、各サーバーにワーカー([フリート](fleet.md)) | Python の CLI、または compose ファイルを書き出すビルド済みバイナリ([リリース][m4b-tree]) | `curl \| sh` のインストーラー([README][igm-install])がクローズドなバイナリをダウンロードし、同じリリースの SHA256SUMS ファイルとだけ照合します([インストーラー][igm-installer-sums]) | `sudo docker run` を呼ぶ 1,788 行の bash スクリプト 1 つ([スクリプト][ii-script]) | 静的な compose ファイルと、sudo で実行する `setup.sh`([セットアップ][cf-setup]) | Home Assistant のアドオンリポジトリ。Home Assistant OS または Supervised が必要 |
| 多くのサーバーを 1 つの画面で | あり([フリート](fleet.md)) | なし、デバイスごとに 1 つのスタック | README ではありとしているが、クローズドなバイナリの中([README][igm-features]) | なし | なし | なし |
| 多くのプロキシや IP | あり、SOCKS5、HTTP CONNECT、または Tailscale の出口ノードのプロキシ経由([プロキシ経由のコピー](proxies.md)、[注記](#cashpilot-notes)) | あり([README][m4b-features]、[コード][m4b-multiproxy]) | あり([README][igm-features]、[compose][igm-proxy]) | あり、主要な機能([README][ii-readme-top]) | なし | なし |
| 収益 | <!-- n:collectors -->21<!-- /n --> のコレクターがあなたのプロバイダーのアカウントから残高を読み取り、履歴を残します | アカウントのデータではなく、カタログの範囲からの見積もり([コード][m4b-earnings]) | スクリプトには見当たらない | なし | なし | なし |
| 支払い | 残高が減ったときに支払いを提案し、確認すると記録します([スキーマ][cp-payouts]) | なし | なし | なし | なし | なし |
| 毎日の報酬の受け取り | なし | あり、サイドカー([README][m4b-features]) | あり([README][igm-features]、[compose][igm-sidecars]) | なし | なし | なし |
| 保存時の認証情報 | UI のデータベースに暗号化(Fernet)して保存。v3.1.0 以降、鍵はデータフォルダーの外に、Docker のシークレットとして、またはシークレットマネージャーから置けます([注記](#cashpilot-notes)) | 暗号化(Fernet)。鍵ファイルはデータディレクトリにあります([コード][m4b-crypto]) | 暗号化(openssl による AES-256)。鍵ファイルは保管庫の隣にあります([コード][igm-encryptor]) | `properties.conf` に平文。一部のパスワードは `docker run` の引数として渡されます([スクリプト][ii-password-arg]) | `.env` に平文([ファイル][cf-env]) | アドオンのオプション。Supervisor が `/data/options.json` に保存します([HA のドキュメント][ha-options]) |
| 収益アプリのコンテナの設定 | カタログが付与するもの以外のケーパビリティを外す。`no-new-privileges`、pids の上限。特権は拒否([注記](#cashpilot-notes)) | 特権でないすべてのサービスに `no-new-privileges`([コード][m4b-nnp])。プロキシのコンテナは `NET_ADMIN` 付きの特権コンテナ([テンプレート][m4b-tun]) | アプリのサービスには何も設定なし。Mysterium には `NET_ADMIN`([compose][igm-hosting-myst])。プロキシのコンテナには `NET_ADMIN` と、`no-new-privileges` と pids の上限([compose][igm-proxy]) | Ebesucher は `seccomp=unconfined` で動きます([スクリプト][ii-seccomp])。プロキシのコンテナと Mysterium には `NET_ADMIN` | 設定なし | 特権、ホストネットワーク、Docker API へのアクセスを求めるアドオンはなし([設定の例][ha-config]) |
| Docker ソケットのマウント先 | ソケットプロキシ(すべての呼び出しにフィルターをかけます)と、古いインストールを移行するときに 1 回だけ動くコンテナ([注記](#cashpilot-notes)) | Watchtower([テンプレート][m4b-watchtower]) | IGM Guard がオンのとき(新規インストールの既定): 内部ネットワーク上のソケットプロキシ(sockguard)。Watchtower はこれを呼び出します([compose][igm-sockguard])。その切り替えに失敗すると、IGM はそのことを知らせ、Watchtower は生のソケットを持ち続けます([コード][igm-guard-switch])。Guard がオフのとき: Watchtower。生のソケットを持ちます([compose][igm-watchtower-raw])。Watchtower のルートファイルシステムは読み取り専用で、`no-new-privileges` を設定しています([compose][igm-watchtower]) | 再起動用のヘルパーコンテナ 4 つ([スクリプト][ii-sock-helper])と Watchtower([スクリプト][ii-watchtower]) | Portainer(すべてのインターフェースでポート 8000、9000、9443 に公開、[compose][cf-portainer])と、2 つの Watchtower([compose][cf-watchtower-ps]、[compose][cf-watchtower-efm]) | なし |
| イメージのタグ | ワーカーがデプロイできるカタログの収益アプリのイメージはすべて(<!-- n:docker -->31<!-- /n --> のうち <!-- n:digest_pinned -->31<!-- /n -->)ダイジェストで固定され、テストで確認しています([テスト][cp-pin-test])。[カスタムサービス](custom-services.md)では、ダイジェストなしのタグも使えます | 15 のアプリのイメージはすべて `:latest`([例][m4b-image])。プロキシのコンテナは v2.6.0、Watchtower は `:1` に固定 | ほとんどはタグなしなので、Docker は `latest` を使います([compose][igm-hosting])。いくつかのアプリは `apps.json` からタグを得ます。たとえば、すべてのプラットフォームでの EarnApp の `:alpine` や、Traffmonetizer の ARM 向けのタグです([apps][igm-apps]) | ほとんどが `:latest`([例][ii-seccomp])。EarnApp は `:lite`、Honeygain は amd64 でプロキシ経由のとき 0.6.6 に固定([スクリプト][ii-honeygain])、Traffmonetizer は ARM でアーキテクチャごとのタグ。Watchtower は `:nightly` | `:latest` またはタグなし。EarnApp だけ `:lite`([compose][cf-compose]) | アドオンごとに 1 つのバージョン。毎日の CI ジョブで更新([ワークフロー][ha-bump]、[例][ha-dockerfile]) |
| アプリのイメージの更新 | v3.2.1 以降、フリート、マシン、アプリごとに設定する毎日のチェック: オフ、通知のみ、自動更新。新規インストールは自動更新、アップグレード済みのインストールはオフで始まります。ダイジェストで固定したイメージは飛ばします。2 分以内に失敗した新しいコンテナは古いものに置き換えられ、古いものが起動しない場合はそのことが知らされます([イメージの更新](image-updates.md)、[コード][cp-image-updates]) | Watchtower([テンプレート][m4b-watchtower]) | 4 時間ごとに Watchtower([compose][igm-watchtower]) | オンにすれば 1 日 1 回 Watchtower([スクリプト][ii-watchtower]) | 2 つの Watchtower がそれぞれ 1 つのアプリだけを対象にします。PacketStream([compose][cf-watchtower-ps])と EarnFM([compose][cf-watchtower-efm])。ほかの 9 つのアプリは更新されません | Home Assistant のアドオンの更新 |
| LAN の分離 | Docker の新規インストールでは既定でオン。Podman では対象外([分離](isolation.md#lan-isolation-by-default)、[注記](#cashpilot-notes)) | 独自のブリッジのサブネット([設定][m4b-subnet])。LAN は遮断しません | IGM Guard。3.0.0-beta.10 以降、新規インストールでは既定でオン。ファイアウォールのテーブルが、プライベートの範囲、tailnet の範囲、リンクローカルのメタデータ、ホストへの通信を捨てます([コード][igm-guard])。すでに IGM のアプリを動かしているインストールは、オンにするまでオフのままです([コード][igm-guard-mode]、[リリースノート][igm-release]) | 見当たらない | 見当たらない | 見当たらない |
| ARM | arm64 の UI とワーカー。デプロイのたびにプラットフォームを確認します([ARM](arm.md)) | arm64 と armv7 のバイナリ([リリース][m4b-release]) | README では amd64 と arm64、制限付きで arm32 に対応するとしており、QEMU を設定します([README][igm-arch]) | amd64 専用のイメージには binfmt のエミュレーションが必要([README][ii-arm]) | README には Raspberry Pi では動かないとあります([README][cf-raspberry]) | アドオンごと。ProxyRack は amd64 のみ([設定][ha-proxyrack]) |
| UI | Web UI と、Desktop、Android、MCP、Home Assistant のクライアント | CLI、メニュー、既定で 127.0.0.1 にバインドされるローカルの Web ダッシュボード([コード][m4b-bind]) | CLI、メニュー、README によれば LAN から届くポート 4747 の Web UI([README][igm-webui]) | なし、スクリプトのみ | ポート 80 のブックマークページと Portainer([README][cf-ui]) | Home Assistant のアドオンのパネル |
| 最新のリリース | v3.6.0、2026-12-08 | 5.1.2、2026-11-20。このページでは 5.0.0 を比較しています | 3.0.0-beta.10、2026-12-04 | バージョン付きのリリースなし | v1.10、2024-07-17 | 2.0.10、2026-11-17。このページでは 2.0.6 を比較しています |
| アプリ以外の外部への通信 | 更新の確認、パブリック IP の確認、為替レート、オンチェーンの残高([注記](#cashpilot-notes)) | 更新の確認のために GitHub のリリース([コード][m4b-updater])。イメージのタグを確認するために Docker Hub と ghcr.io([コード][m4b-registry])。IP のチェックを実行したときは、パブリック IP のために `api.ipify.org`、`ifconfig.me`、または `icanhazip.com`、IP のスコアのために平文の HTTP で `ip-api.com`([コード][m4b-ipscore]) | GitHub のリリース([コード][igm-version])。パブリック IP のために `api.ipify.org`、`ifconfig.me`、または `icanhazip.com`([コード][igm-ifconfig])。IP のスコアのために平文の HTTP で `ip-api.com`([コード][igm-ipscore])。クローズドなバイナリは確認していません | 見当たらない | 見当たらない | 見当たらない |

### CashPilotClub の列についての注記 { #cashpilot-notes }

- **多くのプロキシや IP。** v1.69.0 以降、CashPilotClub はワーカーにデプロイ済みのサービスの追加のコピーを、それぞれ専用のプロキシ経由で動かします。SOCKS5 と HTTP CONNECT が運ぶのは TCP だけです。トンネルはプロキシのポートへの TCP しか外に出さないので、SOCKS5 の UDP リレーは捨てられます。Tailscale の出口ノードは UDP も運びます。収益アプリはトンネルのコンテナのネットワーク名前空間を共有します([コード][cp-proxy-deploy])。その名前空間が外に出すのは、ループバック、トンネル、トンネル自身のプロキシへの接続(そのアドレスとポートへの TCP、または tailscaled のマーク付きパケット)だけです([トンネルのファイアウォール][cp-tunnel-fw])。v3.2.1 以降、`NET_ADMIN`、`NET_RAW`、または `/dev/net/tun` を持つコピーは、内部ネットワーク上に専用の名前空間を持ち、その唯一の出口はゲートです。ゲートはこれらのルールを自身の名前空間で適用するので、コピーからは手が届きません([分離されたトンネル](proxies.md#copies-that-need-net_admin-or-net_raw))。そのため、プロキシが落ちると収益アプリは止まり、通信が漏れることはありません([仕組み](proxies.md#how-it-works))。ホストネットワーク、公開ポート、GPU、`/dev/net/tun` 以外のホストのデバイス、または `SYS_ADMIN` が必要なサービスや、規約でプロキシまたはコンテナを禁じているサービスは、プロキシ経由では動かせません。また、コピーは元のサービスとホストのフォルダーを共有できません。v3.2.1 以降、`NET_ADMIN`、`NET_RAW`、`/dev/net/tun` は、オーナーがそれぞれにチェックを入れると動きます。以前はそれぞれ拒否されていました。規約によってアカウントが停止されうるサービス(Honeygain)は以前は動いていましたが、今はこれにもチェックが必要です。そのため、v3.2.1 以降、<!-- n:docker -->31<!-- /n --> の収益アプリのうち <!-- n:noproxy -->15<!-- /n --> はサーバー自身の IP でしか稼げません([動かせないもの](proxies.md#what-cannot-run-through-a-proxy))。
- **収益。** ブラウザーからコピーした Cookie やトークンが必要なコレクターもあり、その一部は期限切れになります。どれがそうかは各サービスのガイドに書いてあります。
- **保存時の認証情報。** 既定では、UI は暗号化の鍵ファイルをデータベースと同じデータボリュームに置きます([コード][cp-fernet])。v3.1.0 以降、`CASHPILOT_ENCRYPTION_KEY_FILE` で鍵をそこから移せます。たとえば Docker のシークレットやシークレットマネージャーに移せます。その場合、保存されている認証情報をどれも復号できない鍵では、UI は起動を拒否します([ガイド](encryption-key.md))。収益アプリの認証情報はコンテナの環境変数として各ワーカーに届くので、既定では、そのワーカーの Docker の設定(`docker inspect`)では平文です。v3.1.0 以降、`CASHPILOT_EARNER_SECRETS=file` を設定すると、ワーカーはカタログのほとんどの収益アプリのパスワードをその設定に入れません([ガイド](earner-secrets.md))。
- **収益アプリのコンテナの設定。** ワーカーはすべてのケーパビリティを外し、カタログがそのサービスに挙げているものを戻します。`no-new-privileges` と pids の上限を設定し、特権コンテナを拒否します([コード][cp-hardening]、[コード][cp-privileged]、[セキュリティの既定値](security-defaults.md))。Mysterium は、フェンスで囲まれたブリッジ上の専用のネットワーク名前空間で、`NET_ADMIN`、`SETUID`、`SETGID` 付きで、ダイジェストで固定したイメージで動きます([カタログ][cp-myst])。オプションの gVisor ランタイムを使うと、ユーザー空間のカーネルを加えられます([ランタイム](security-defaults.md#container-runtimes-gvisor-where-it-works))。
- **Docker ソケット。** v1.71.0 以降、ワーカーはソケットを持ちません。ソケットを持つのはソケットプロキシです。sockguard のポリシーをイメージに組み込んだ `drumsergio/cashpilot-socket-proxy` です([compose][cp-sock])。制御になっているのはそのフィルタリングです。`:ro` のマウントは制御になりません。Unix ソケットを読み取り専用でバインドしても、Docker API のすべてが使えるからです。ワーカーはフィルターをかけたコピーを受け取り、これは特権コンテナ、`/` やソケットのバインド、カタログにないケーパビリティやデバイスを拒否します([ソケットプロキシ](security-defaults.md#docker-socket-proxy))。収益アプリがソケットを受け取ることはありません([コード][cp-mounts])。sockguard 2.4.10 以降、プロキシは一覧にあるホストのパスをそのパス自身としてしかバインドしないので、許可されたフォルダーに仕込まれたシンボリックリンクはどこにも通じません。また v4.0.2 以降、`cashpilot-socket-proxy` は、`CASHPILOT_PROXY_BIND_MOUNTS` と `CASHPILOT_COMPOSE_DIR` に入れ子のパスがあると起動時に拒否します([詳細](security-defaults.md#docker-socket-proxy))。TrueNAS と Cosmos の掲載版と、プロキシのテンプレートより前にインストールした Unraid のワーカーは、今もワーカーに生のソケットをマウントします([アプリストア](app-stores.md))。
- **LAN の分離。** v1.70.0 以降、新規インストールと、Docker の既定のブリッジに収益アプリがないアップグレード済みのインストールでは既定でオンです。ワーカーは収益アプリを専用のブリッジに置き、そのブリッジ用のファイアウォールのテーブルを書き込みます([コード][cp-fence])。このテーブルは、プライベートの範囲、tailnet の範囲、クラウドのメタデータ、ホストが接続しているサブネット、ホスト自身への通信を捨てます。パブリック IP の検出がオンなら、自宅のパブリック IP への通信も捨てます([分離](isolation.md#lan-isolation-by-default))。収益アプリがすでに既定のブリッジにあるアップグレード済みのインストールは、**Turn on isolation** (分離をオンにする)を押すまでそこにとどまります。`CASHPILOT_ISOLATION=off` でオフになります。`CASHPILOT_CONTAINER_NETWORK` を設定すると、CashPilotClub はそのネットワークにフェンスを書き込まず、ファイアウォールのルールはあなたが管理します。Podman ではフェンスはなく、フリートのページにそのことが表示されます([モード](isolation.md#modes)、[コード][cp-fence-mode])。2.0.7 以降は Mysterium もフェンスで囲まれます。2.0.6 までにデプロイしたノードは、再デプロイするまでホストのネットワークにとどまります([フェンスの内側の Mysterium](mysterium-fence.md))。チェックで収益アプリが何に届くかを確認できます([チェック](isolation-check.md))。
- **外部への通信。** アプリそのもののほかに、CashPilotClub は次の相手と通信します。
    - GitHub のリリース。1 日 1 回、更新の確認のため(`CASHPILOT_UPDATE_CHECK=off` で停止、[コード][cp-update])。
    - `api.ipify.org`、`ifconfig.me`、または `icanhazip.com`。各ワーカーから 1 時間に 1 回、パブリック IP のため(`CASHPILOT_EGRESS_DETECT=off` で停止、[コード][cp-egress])。
    - CoinGecko と Frankfurter。為替レートのため([コード][cp-rates])。
    - mempool.space、api.kaspa.org、公開の Ethereum、Ethereum Classic、Polygon、Solana の RPC ノード。[オンチェーンの残高](onchain.md)のため。
    - iptoasn.com。CashPilotClub のネットワーク名の表のため。多くても週に 1 回で、[アクティビティ](activity.md#network-names-and-countries)をオンにしたワーカーがあるか、IP チェックがオフでない間です([コード][cp-ipgeo])。
    - GitHub(raw.githubusercontent.com)、check.torproject.org、spamhaus.org。[IP の品質](ip-quality.md)の一覧のため。多くても 1 日 1 回です(Tor の一覧は 6 時間ごと)。一覧の配布元にはダウンロード元である UI 自身のアドレスが見えますが、調べる対象の出口 IP アドレスは送りません。Settings → IP checks → Off(設定 → IP チェック → オフ)で停止します。
    - proxycheck.io、api.ipapi.is、api.abuseipdb.com。オーナーが IP チェックをオンラインにしたときだけです。それぞれが、チェックする送信元 IP のアドレスを受け取ります([IP の品質](ip-quality.md#the-online-services))。
    - 各プロバイダー。コレクターのため。

    ダッシュボードはフォントと Chart.js を自身で配信するので、ページを表示しても CDN への通信はありません。

読んだコードの中で、利用状況のテレメトリーを送るプロジェクトはありません。IGM のクローズドなバイナリは読めませんでした。

ここにあるどのプロジェクトも、アプリの認証情報を環境変数としてコンテナに渡します。InternetIncome は一部をコマンドの引数としても渡します。そのため、アプリを動かすホストでは、認証情報は Docker のコンテナの設定(`docker inspect` の `Env` と `Args`)に平文で入っており、Docker にアクセスできる人なら誰でも読めます。v3.1.0 以降、CashPilotClub はオプションで、カタログのほとんどの収益アプリのパスワードをそこに入れないようにできます(CashPilotClub の注記を参照)。「保存時の認証情報」の行が説明しているのは、保存されたコピーだけです。

## 数え方 { #how-we-counted }

- **CashPilotClub。** カタログのサービスのうち、状態が active または beta で Docker イメージがあるもの。GPU コンピュートとマイニングプールは数えていません。このページの数は `cashpilot-tools-catalog generate-readme-tables` から来ており、ずれると CI が失敗します。
- **money4band 5.0.0。** `config/catalog/supported/` にあるアプリごとの JSON ファイル 1 つ: 15。README の「35 apps」には、既定でオフのコミュニティのカタログ([設定][m4b-community])、Docker イメージのないアプリ、廃止したアプリも含まれています。
- **IGM。** `apps.json` のエントリー: 20、すべて有効。プロキシのコンテナ、Watchtower、受け取り用のサイドカーは数えていません。
- **InternetIncome。** `internetIncome.sh` にある `# Starting ... container` のコメントブロックのうち、プロキシと Watchtower のブロックを除いたもの: 26。Ebesucher の Chrome と Firefox のブロックは 1 つのアプリで、同じ EarnFM のアカウントを使う EarnFM と EarnFM Fleetshare も 1 つです。Depin extensions のブロックは Grass と Gradient を起動するので([スクリプト][ii-depin])、2 つのアプリです。合計 25。README の表には 30 のアプリがありますが、一部は登録用のリンクだけです。
- **CashFactory。** `docker-compose.yml` にある収益を得るサービス: 11。Portainer、Web サーバー、2 つの Watchtower は数えていません。1 つのサービスはコメントアウトされています。
- **HA アドオン。** 設定ファイルのあるアドオンのフォルダー: 10。9 つは `config.yaml` を、EarnFM は `config.yml` を使っています([EarnFM][ha-earnfm])。
- **終了済みのプロバイダー。** [終了したサービス](discontinued-services.md)のページで終了済みとしているプロバイダーを、終了済みとして数えます。Pawns も数えます。Pawns 自身のページに、帯域の共有はもう提供していないとあるからです([Pawns][pawns-end])。各一覧は 2026-12-09 に確認しました。

各一覧の各アプリが今も支払いをしているかどうかは確認していません。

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
