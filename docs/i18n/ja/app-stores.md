---
source_hash: 07950ab5fb39
---
# アプリストア { #app-stores }

CashPilot は、いくつかのホームサーバー向けシステムのアプリストアからインストールできます。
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

Apps タブで **CashPilot** を検索し、3 つのテンプレートをインストールします。
`cashpilot`(ダッシュボード)、`cashpilot-socket-proxy`、`cashpilot-worker` です。

プロキシの **Policy** フォルダーは、デフォルトの
`/mnt/user/appdata/cashpilot-socket-proxy` のままにしてください。以下のコマンド、テンプレートの
概要、ワーカーの更新手順は、すべてこのフォルダーを使います。別のフォルダーでは、
プロキシはポリシーを見つけられず、ソケットを提供しません。

1. Unraid のターミナルから、プロキシのポリシーを書き出します。コマンドは
   `cashpilot-socket-proxy` テンプレートの概要にあります。このコマンドは、ワーカーのイメージから
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` を書き出し、
   ポリシーのフィンガープリントを表示します。コマンドが失敗したら、
   ここで中止してください。成功したら、ファイルを所定の場所に移動します。

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. `cashpilot-socket-proxy` をインストールします。これは
   `/var/run/docker.sock` をマウントする唯一のコンテナで、読み取り専用でマウントし、ネットワークを持ちません。
3. `cashpilot`、次に `cashpilot-worker` をインストールします。両方に同じ
   `CASHPILOT_API_KEY` を設定し、フィンガープリントをワーカーの
   **Proxy policy fingerprint** に入力してください。ワーカーとプロキシはホストの
   フォルダー `/var/run/cashpilot-docker` を共有し、プロキシはそこでフィルタリングされた
   ソケットを提供します。

ワーカーは、デフォルトで収益アプリを LAN からフェンスで隔離します(**LAN isolation** は
`auto`)。**Settings**、**Docker**、**Preserve user defined networks** を
**Yes** に設定してください。そうしないと、再起動のたびに、ワーカーが元に戻すまで
収益アプリが停止したままになります。

プロキシ導入前のインストールでは、ワーカーは生のソケットを使い続けます。
Community Applications はインストール済みのコンテナを変更しないからです。移行するには:

1. `cashpilot-worker` を停止します。
2. 古いワーカーが作ったものにラベルを付け、プロキシ越しでもワーカーが管理できるようにします。
   これは生のソケットで 1 回だけ実行され、終了します。

   `X.Y.Z` を現在のワーカーテンプレートに記載されたバージョンに置き換えます。

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. `cashpilot-worker` を編集します。**Docker Socket** パスを削除し、現在のテンプレートから
   **Filtered socket** パス、`DOCKER_HOST`、フィンガープリント、
   `--label cashpilot.deployed-by=worker` の追加パラメーターを追加してください。
   または、コンテナを削除し、同じ **Data** フォルダーでテンプレートをもう一度インストールしてください。
   **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) に、ポリシーの生成に使ったものと同じ `X.Y.Z` を設定します。
   ダッシュボードの **Repository** は `drumsergio/cashpilot:X.Y.Z` に設定します。

https://github.com/GeiserX/CashPilot/tree/main/unraid のテンプレートは、ダッシュボードとワーカーを特定のリリースに固定します。インストール済みのコンテナは、保存済みのイメージタグを保持します。アップグレードするには、先にワーカーを停止し、現在のプロキシテンプレートから対象バージョン用のポリシーコマンドを取得します。

1. ポリシーのコマンドをもう一度実行します。このコマンドは、新しい候補を書き出す前に、
   以前の実行で残った候補を削除します。コマンドが失敗したら、ここで中止してください。
2. 2 つのファイルを比較し、何が変わるかを読みます。

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. 差分を確認したら、このコマンドを別に実行して、新しいファイルを所定の場所に
   移動します。

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   ポリシーを適用したら、`cashpilot-socket-proxy` を再起動します。ワーカーの **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) を対象バージョンに、**Proxy policy fingerprint** を新しいフィンガープリントに設定し、一度に適用します。ダッシュボードの **Repository** (`drumsergio/cashpilot:X.Y.Z`) にも同じバージョンを設定します。

### TrueNAS SCALE { #truenas-scale }

CashPilot は TrueNAS の **community** トレインにあります。Apps を開き、次に Discover Apps を開いて、
**CashPilot** を検索してください。

アプリの定義は
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot
で管理されており、正確なイメージダイジェストを固定しています。新しいリリースへの更新は TrueNAS 自身のボットが行うので、
最新の CashPilot から数リリース遅れていることがあります。

### Umbrel { #umbrel }

umbrelOS で GeiserX のコミュニティアプリストアを追加します。App Store を開き、
**⋯** メニューをクリックして **Community App Stores** を選び、次の URL を貼り付けてください。
https://github.com/GeiserX/umbrel-app-store

次に、そのストアから CashPilot をインストールします。インストールされるのはダッシュボードのみで、
Umbrel のアプリゲートウェイ経由でインストールされます。初回起動時は Umbrel が表示するパスワードを
CashPilot のセットアップトークンとして使います。その後、CashPilot のオーナーパスワードを自分で設定します。
収益アプリを動かすには、フリートページから別の Linux マシンまたは仮想マシン上のワーカーに接続します。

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

## 準備済み、未提出 { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

パッケージは
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
に用意してありますが、まだ Runtipi のアプリストアには入っていません。今使うには、Runtipi の
**Settings**、**App stores** で GeiserX のアプリストアを追加してください。
https://github.com/GeiserX/runtipi-appstore

その CashPilot アプリは、同じソケットプロキシをインストールします。以前のバージョンと同じ
サービス名とデータフォルダーを使うので、更新すると以前のバージョンがその場で置き換えられます。

## その他のシステム { #other-systems }

ほかのシステムでは、[はじめに](getting-started.md)のとおり、リポジトリの `docker-compose.yml` を使ってください。
