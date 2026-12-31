---
source_hash: 0aca8b8904ef
---
# アプリストア { #app-stores }

CashPilotClub は、いくつかのホームサーバー向けシステムのアプリストアからインストールできます。
ローカルワーカーを備えたパッケージは、ダッシュボード(`drumsergio/cashpilot`)と、サービスのコンテナを起動・停止する
ワーカー(`drumsergio/cashpilot-worker`)をインストールします。Unraid のテンプレート、Umbrel のアプリ、CasaOS と
Runtipi のパッケージは、`docker-compose.yml` の Docker ソケットプロキシもインストールするので、
そのワーカーが生の Docker ソケットを持つことはありません。TrueNAS のアプリ、Cosmos の掲載版、
CasaOS アプリストアへの未マージのプルリクエストにあるパッケージは、今もワーカーに Docker
ソケットを直接マウントします。

どのストアを使っても、ダッシュボードは LAN か VPN の中に置いてください。ダッシュボードは
ワーカーに命令でき、ワーカーはホストの Docker を操作します。ワーカー自身がソケットを持つ場合、
それはホストの root 権限と同じです。

## 現在掲載中 { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid にはライセンスが必要です。まだお持ちでない場合は、私たちの[紹介リンク](https://unraid.net/pricing?via=b4de8c)から購入できます。紹介リンクです。CashPilotClub が紹介料を受け取る場合がありますが、追加の費用はかかりません。

Apps タブで **CashPilot** を検索し、3 つのテンプレートをインストールします。
`cashpilot`(ダッシュボード)、`cashpilot-socket-proxy`、`cashpilot-worker` です。

1. `cashpilot-socket-proxy`（`drumsergio/cashpilot-socket-proxy`）をインストールします。`/var/run/docker.sock` を読み取り専用でマウントする唯一のコンテナで、ネットワークを持たず、sockguard ポリシーとそのダイジェストがイメージに組み込まれています。
2. `cashpilot`、次に `cashpilot-worker` をインストールします。両方に同じ `CASHPILOT_API_KEY` を設定します。ワーカーとプロキシはホストのフォルダー `/var/run/cashpilot-docker` を共有し、プロキシはそこでフィルター済みのソケットを提供し、`policy.digest` を書き込みます。

新規インストールでは、ワーカーは、デフォルトで収益アプリを LAN からフェンスで隔離します(**LAN isolation** は
`auto`)。**Settings**、**Docker**、**Preserve user defined networks** を
**Yes** に設定してください。そうしないと、再起動のたびに、ワーカーが元に戻すまで
収益アプリが停止したままになります。

プロキシ導入前のインストールでは、ワーカーは生のソケットを使い続けます。
Community Applications はインストール済みのコンテナを変更しないからです。移行するには:

1. `cashpilot-worker` を停止します。
2. 古いワーカーが作ったものにラベルを付け、プロキシ越しでもワーカーが管理できるようにします。
   これは生のソケットで 1 回だけ実行され、終了します。

   この例では、アップグレード前の移行に 3.x のワーカーを使います。
   4.0 のワーカーでもこの移行を実行できます。その `python -m app.owner_migrate`
   コマンドは `cashpilot migrate-owners` を呼び出します。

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

https://github.com/GeiserX/CashPilot/tree/main/unraid のテンプレートは、ダッシュボード、ソケットプロキシ、ワーカーを正確なリリースに固定します。インストール済みのコンテナは保存済みのイメージタグを保持します。アップグレード手順:

1. 最初にバックアップを取ります。[変更を加える前のバックアップ](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything)の手順に従ってください。自動バックアップはデータと同じディスクにあるので、このバックアップの代わりにはなりません。Unraid ではダッシュボードのコンテナ名は `cashpilot` です。バックアップのコマンドに `cashpilot-ui` とある箇所は、`cashpilot` と書いてください。`docker compose stop` を使うステップでは、代わりに **Docker** ページでコンテナを停止します。
2. `cashpilot-worker` を停止します。
3. ダッシュボードの **Repository**（`drumsergio/cashpilot:X.Y.Z`）を目的のバージョンにして **Apply** をクリックします。
4. `cashpilot-socket-proxy` を編集し、**Repository**（`drumsergio/cashpilot-socket-proxy:X.Y.Z`）を目的のバージョンにして **Apply** をクリックします。（3.x からアップグレードする場合は、**Post Arguments** の `serve --config /config/sockguard.yaml` も空にし、使われなくなった `/config` の **Policy** パスを削除します。`UPGRADING.md` を参照してください。）
5. `cashpilot-worker` を編集し、**Repository**（`drumsergio/cashpilot-worker:X.Y.Z`）を同じバージョンにして **Apply** をクリックします。
6. ほかのホストにもワーカーがある場合、バックアップの手順でそれらも停止しています。アップグレードして、もう一度起動してください: [各ワーカーとそのソケットプロキシをアップグレードする](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy)。

### TrueNAS SCALE { #truenas-scale }

CashPilotClub は TrueNAS の **community** トレインにあります。Apps を開き、次に Discover Apps を開いて、
**CashPilot** を検索してください。

アプリの定義は
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot)
で管理されており、正確なイメージダイジェストを固定しています。新しいリリースへの更新は TrueNAS 自身のボットが行うので、
最新の CashPilotClub から数リリース遅れていることがあります。

現在、そのワーカーはソケットプロキシなしで Docker ソケットを直接マウントします。
TrueNAS のカタログは、このアプリだけのためのプロキシを採用しませんでした
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861))。Docker ソケットを使うカタログ内のすべてのアプリに
共通する、1 つのソケットプロキシ設計を求めているためです。それができるまでは、
プロキシを使いたい場合は Docker Compose でインストールしてください
([はじめに](getting-started.md))。

### Cosmos { #cosmos }

CashPilotClub は、Cosmos ServApps マーケットに **CashPilot** という名前で掲載されています。
掲載内容はマーケット自身のリポジトリ
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot)
にあり、現在はほかのインストール方法より遅れています。

- `drumsergio/cashpilot:latest` と `drumsergio/cashpilot-worker:latest` を実行するので、
  インストールした時点でこれらのタグが指しているビルドが入ります。
- ソケットプロキシなしで、ワーカーに `/var/run/docker.sock` を直接マウントします。
  この場合、ワーカーはホストの root 権限を持ちます。

ソケットプロキシを追加し、イメージタグを固定するプルリクエストが、レビューを待っています
([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357))。
マージされるまでは、代わりに Docker Compose でインストールしてください
([はじめに](getting-started.md))。

### Umbrel { #umbrel }

umbrelOS に GeiserX のコミュニティアプリストアを追加します。App Store を開き、
**⋯** メニューをクリックして **Community App Stores** を選び、次の URL を貼り付けます。
https://github.com/GeiserX/umbrel-app-store

次に、そのストアから CashPilotClub をインストールします。ダッシュボード、Docker
ソケットプロキシ、`umbrel` という名前のワーカーがインストールされるので、Umbrel 自体に
収益アプリをデプロイできます。umbrelOS の Docker ソケットをマウントするのはプロキシだけで、読み取り専用です。
収益アプリは、LAN と Umbrel からフェンスで隔離されます。Umbrel は、アプリと一緒に
ワーカーも更新します。ほかのマシン上のワーカーは、フリートページから参加できます。

初回起動時は、Umbrel が表示するパスワードを CashPilotClub のセットアップトークンとして使います。
その後、CashPilotClub のオーナーのパスワードを自分で決めて設定します。

アプリをアンインストールする前に、ダッシュボードから収益アプリを 1 つずつすべて削除してください。
umbrelOS のアンインストールには収益アプリを削除できるステップがないため、
収益アプリは、フェンスを維持するワーカーがないまま動き続けてしまいます。
残ったものは、[CashPilotClub を完全に削除する](uninstall.md#umbrel)の手順で削除できます。

## レビュー待ち { #waiting-for-review }

### CasaOS { #casaos }

CasaOS アプリストアへのプルリクエストが提出されています。
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

マージされるまでは、カスタムアプリとしてインストールしてください。CasaOS で App Store、
次に Custom Install、次に Import を選び、次のファイルの内容を貼り付けます。
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

CasaOS 0.4.5 以降を使ってください。

このファイルは、ダッシュボード、ソケットプロキシ、ワーカーを同じ正確なリリースに
固定しています。3 つのタグは必ず揃えてください。プロキシのイメージには、
そのワーカー用のポリシーが含まれています。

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
