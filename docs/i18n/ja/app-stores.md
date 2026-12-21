---
source_hash: 66d4fbfd102f
---
# アプリストア { #app-stores }

CashPilotClub は、いくつかのホームサーバー向けシステムのアプリストアからインストールできます。
ローカルワーカーを備えたパッケージは、ダッシュボード(`drumsergio/cashpilot`)と、サービスのコンテナを起動・停止する
ワーカー(`drumsergio/cashpilot-worker`)をインストールします。Unraid のテンプレートと、CasaOS と
Runtipi のパッケージも、`docker-compose.yml` の Docker ソケットプロキシをインストールするので、
そのワーカーが生の Docker ソケットを持つことはありません。TrueNAS のアプリと、
CasaOS アプリストアへの未マージのプルリクエストにあるパッケージは、今もワーカーに Docker
ソケットを直接マウントします。

どのストアを使っても、ダッシュボードは LAN か VPN の中に置いてください。ダッシュボードは
ワーカーに命令でき、ワーカーはホストの Docker を操作します。ワーカー自身がソケットを持つ場合、
それはホストの root 権限と同じです。

## 現在掲載中 { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid にはライセンスが必要です。まだお持ちでない場合は、私たちの[紹介リンク](https://unraid.net/pricing?via=b4de8c)から購入できます。紹介リンクです。CashPilotClub がライセンス価格の 10% を受け取りますが、あなたの費用は増えません。

Apps タブで **CashPilotClub** を検索し、3 つのテンプレートをインストールします。
`cashpilot`(ダッシュボード)、`cashpilot-socket-proxy`、`cashpilot-worker` です。

1. `cashpilot-socket-proxy`（`drumsergio/cashpilot-socket-proxy`）をインストールします。`/var/run/docker.sock` を読み取り専用でマウントする唯一のコンテナで、ネットワークを持たず、sockguard ポリシーとそのダイジェストがイメージに組み込まれています。
2. `cashpilot`、次に `cashpilot-worker` をインストールします。両方に同じ `CASHPILOT_API_KEY` を設定します。worker とプロキシはホストのフォルダー `/var/run/cashpilot-docker` を共有し、プロキシはそこでフィルター済みのソケットを提供し、`policy.digest` を書き込みます。

ワーカーは、デフォルトで収益アプリを LAN からフェンスで隔離します(**LAN isolation** は
`auto`)。**Settings**、**Docker**、**Preserve user defined networks** を
**Yes** に設定してください。そうしないと、再起動のたびに、ワーカーが元に戻すまで
収益アプリが停止したままになります。

プロキシ導入前のインストールでは、ワーカーは生のソケットを使い続けます。
Community Applications はインストール済みのコンテナを変更しないからです。移行するには:

1. `cashpilot-worker` を停止します。
2. 古いワーカーが作ったものにラベルを付け、プロキシ越しでもワーカーが管理できるようにします。
   これは生のソケットで 1 回だけ実行され、終了します。

   この手順は 3.x の移行ツールを実行するため、ワーカーのタグ `3`（最新の 3.x リリース）を使います。4.x のワーカーイメージには含まれていません。

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   移動する各ボリュームのコピーを `<volume>-pre-isolation` として残します。
   成功したか確認してください。直後に実行した `echo $?` が `0` と表示する必要があります。
   それ以外が表示されたら、コマンドの出力を読み、原因を直して、同じコマンドを
   もう一度実行してください。各ステップは `cashpilot-migrate`
   フォルダーに記録されるので、再実行すると、失敗した実行が始めた作業を最後まで終えます。
   コマンドが `0` で終了するまで、プロキシをインストールしないでください。

   次に、出力の最後の行を読みます。*Migration complete* は、ワーカーがプロキシ越しに
   すべてを管理できることを意味します。*Migration done, with N
   thing(s) left as they were* は、コマンドが移動できないものを見つけたことを意味します。
   たとえば、ワーカーがデプロイしていないコンテナも使っているボリュームやネットワークです。
   その上の行に、それぞれの名前と、それを解放するコマンドが示されます。それらのコマンドと
   移行をもう一度実行し、最後の行が *Migration complete* になるまで繰り返してください。
   そのままにしたものは動き続けますが、ワーカーはプロキシ越しにはそれを管理できません。
3. 上と同じように `cashpilot-socket-proxy` をインストールします。
4. `cashpilot-worker` を編集します。**Docker Socket** のパスを削除し、現在のテンプレートから **Filtered socket** のパス、`DOCKER_HOST`、追加パラメーター `--label cashpilot.deployed-by=worker` を追加します。または、コンテナを削除し、同じ **Data** フォルダーでテンプレートを再インストールします。**Repository**（`drumsergio/cashpilot-worker:X.Y.Z`）をプロキシと同じ `X.Y.Z` バージョンにします。ダッシュボードの **Repository** を `drumsergio/cashpilot:X.Y.Z` にします。

https://github.com/GeiserX/CashPilot/tree/main/unraid のテンプレートは、ダッシュボード、ソケットプロキシ、worker を正確なリリースに固定します。インストール済みのコンテナは保存済みのイメージタグを保持します。アップグレード手順:

1. `cashpilot-worker` を停止します。
2. `cashpilot-socket-proxy` を編集し、**Repository**（`drumsergio/cashpilot-socket-proxy:X.Y.Z`）を目的のバージョンにして **Apply** をクリックします。3.x からアップグレードする場合は、**Post Arguments**（`serve --config /config/sockguard.yaml`）も空にし、使われなくなった `/config` の **Policy** パスを削除します。手順は UPGRADING.md にあります: https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. `cashpilot-worker` を編集し、**Repository**（`drumsergio/cashpilot-worker:X.Y.Z`）を同じバージョンにして **Apply** をクリックします。
4. ダッシュボードの **Repository**（`drumsergio/cashpilot:X.Y.Z`）を同じバージョンにして **Apply** をクリックします。

### TrueNAS SCALE { #truenas-scale }

CashPilotClub は TrueNAS の **community** トレインにあります。Apps を開き、次に Discover Apps を開いて、
**CashPilotClub** を検索してください。

アプリの定義は
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot
で管理されており、正確なイメージダイジェストを固定しています。新しいリリースへの更新は TrueNAS 自身のボットが行うので、
最新の CashPilotClub から数リリース遅れていることがあります。

## レビュー待ち { #waiting-for-review }

### CasaOS { #casaos }

CasaOS アプリストアへのプルリクエストが提出されています。
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

マージされるまでは、カスタムアプリとしてインストールしてください。CasaOS で App Store、
次に Custom Install、次に Import を選び、次のファイルの内容を貼り付けます。
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

CasaOS 0.4.5 以降が必要です。このリリースから、アプリマネージャーが Docker Compose 2.23 をもとに
作られており、ファイルからソケットプロキシのポリシーを読み込めます。
それより古いものはポリシーを捨ててしまい、ワーカーが Docker に接続できなくなります。

このファイルは正確なリリースを固定しています。インポートする前に、2 つのイメージタグ
(`drumsergio/cashpilot` と `drumsergio/cashpilot-worker`)を、次のページにある最新の
リリースに設定してください。
https://github.com/GeiserX/CashPilot/releases
ファイル内のプロキシのポリシーは `main` に従います。ワーカーの状態ページにポリシーが
古いと表示されたら、ファイルをもう一度インポートしてください。

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

Umbrel 向けの CashPilotClub パッケージは、Umbrel のアプリゲートウェイ経由でダッシュボードをインストールします。初回起動時は Umbrel が表示するパスワードを CashPilotClub のセットアップトークンとして使います。その後、CashPilotClub の所有者パスワードを設定します。サービスを動かすには、フリートページから別の Linux マシンまたは仮想マシン上のワーカーに接続します。

## 準備済み、未提出 { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

パッケージは
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
に用意してありますが、まだ Runtipi のアプリストアには入っていません。今使うには、Runtipi の
**Settings**、**App stores** で GeiserX のアプリストアを追加してください。
https://github.com/GeiserX/runtipi-appstore

その CashPilotClub アプリは、同じソケットプロキシをインストールします。以前のバージョンと同じ
サービス名とデータフォルダーを使うので、更新すると以前のバージョンがその場で置き換えられます。

## その他のシステム { #other-systems }

ほかのシステムでは、[はじめに](getting-started.md)のとおり、リポジトリの `docker-compose.yml` を使ってください。
