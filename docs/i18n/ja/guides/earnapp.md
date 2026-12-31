---
source_hash: ef8f60532293
---
# EarnApp { #earnapp }

> **カテゴリー:** 帯域共有 | **ステータス:** 提供中
>
> **ウェブサイト:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

!!! danger "EarnApp は CashPilotClub が実行する方法を禁止しています。最初にお読みください"

    EarnApp のヘルプセンターには、**「仮想マシン(VM)、Docker
    コンテナ、ホスティングサービスへの EarnApp のインストールは固く禁止されています。」**
    と記載されています。また、**個人または自宅のサーバー**と、
    **「事業または収益化を目的として使われるあらゆるデバイス」**を禁止環境として挙げ、
    違反した場合の罰則は、**アカウントが予告なく停止**され、**未払いの
    支払いがキャンセルされる**ことだとしています。

    CashPilotClub はすべてのサービスを Docker コンテナとしてデプロイします。通常はホーム
    サーバー上です。**CashPilotClub を通じて EarnApp をデプロイすることは、そのリスクを
    承知の上で受け入れることを意味します。** このガイドは、リスクを登録リンクの背後に
    隠すためではなく、十分に理解した上で判断できるように残しています。

    EarnApp は独自のインストーラーを通じて、通常のデスクトップ、ノート PC、携帯電話、
    Raspberry Pi をサポートしています。これで収益を得たい場合は、その方法ならアカウントと
    残高を危険にさらすことはありませんが、CashPilotClub では管理できません。

## 説明 { #description }

Bright Data の EarnApp は、未使用の帯域を売って不労所得を得られるサービスです。Bright Data は世界最大のプロキシネットワークで、Fortune 500 企業のデータ収集を支えています。

## 収益の目安 { #earning-estimates }

| 指標 | 値 |
|--------|-------|
| 最低支払額 | $10 |
| 支払い頻度 | リクエスト時(自動換金あり: PayPal は最低 $10、Wise は最低 $10、Amazon は最低 $50) |
| 支払い方法 | PayPal、Amazon ギフトカード、Wise |

> 地域に大きく左右されます。米国・欧州の IP が最も収益が高くなります。収益は消費された帯域に応じて増えます。

## 出金 { #cashing-out }

自動換金を一度オンにすれば、残高が各方法の最低額に達するたびに EarnApp が自動で支払います。PayPal は $10、Wise は $10、Amazon は $50 です。PayPal の支払いは Bright Data Ltd. から届きます。2026 年 10 月には、PayPal の支払いが換金した残高より約 2% 少ない額で届きました。

## 要件 { #requirements }

| 要件 | 値 |
|-------------|-------|
| 住宅用 IP | 必要 |
| アカウントごとのデバイス数 | 15 |
| 最低帯域 | なし |
| GPU が必要 | いいえ |
| 最低ストレージ | なし |
| 対応プラットフォーム | Docker、Windows、Macos、Linux、Android |

## セットアップ手順 { #setup-instructions }

### 1. アカウントを作成する { #1-create-an-account }

[EarnApp](https://earnapp.com/i/TSMD9wSm)で登録します。

<small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

### 2. ノード UUID を作成する { #2-make-a-node-uuid }

各デバイスには独自の UUID が必要です。`sdk-node-` の後に 32 文字の小文字の 16 進数を付けます。次のコマンドで作成します。

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

マシンごとに新しい UUID を使ってください。同じ UUID を持つ 2 つのコンテナは 1 台のデバイスとして数えられます。

### 3. CashPilotClub でデプロイする { #3-deploy-with-cashpilotclub }

CashPilotClub の Web UI で **Catalog**(カタログ)を開き、**EarnApp** の行で **Add**(追加)をクリックするか、上部バーの **+ Add service**(+ サービスを追加)をクリックしてそこで選択します。**Node UUID** に UUID を貼り付け、**Deploy EarnApp**(EarnApp をデプロイ)をクリックしてください。

### 4. デバイスをアカウントにリンクする { #4-link-the-device-to-your-account }

このステップは見落としやすく、見落とすと収益を逃します。リンクされなかったノードは
実行されてトラフィックも流しますが、EarnApp はその収益をあなたではなくデバイスに
計上します。残高が変わらないため、ノードが何も稼いでいないように見えます。

デプロイ後、CashPilotClub はデプロイ結果にデバイスのリンクを表示します。
コンテナのログでも確認できます(`docker logs cashpilot-earnapp`)。
プロキシ経由のコピーは独自の UUID を持ち、`cashpilot-earnapp-p<proxy id>` として動くため、
そのリンクはそのコンテナのログにあります(`docker logs cashpilot-earnapp-p<proxy id>`)。
Docker はコンテナの起動時からの各ログを保持するため、デプロイ結果が消えた後も
リンクはそこに残ります。
EarnApp にサインインした状態で、デバイスごとにリンクを 1 回開きます。ページに
"Device successfully linked" と表示されるはずです。

確認するには、EarnApp ダッシュボードで **Passive income**(不労所得)を開きます。実行している
すべてのデバイスが一覧にあるはずです。1 つでも欠けていれば、まだリンクされていません。
後でリンクしても問題ありません。リンクされていない間に得た収益は、リンクしたときに残高へ
移ります。私たち自身のノードの 1 つは 95 日間リンクされないまま実行されていましたが、
リンクするとその期間全体の収益が一度に加算されました。

新しい UUID で再デプロイしたときは、必ず再度リンクしてください。UUID を保持する再デプロイでは何も必要ありません。

## Docker 設定 { #docker-configuration }

- **イメージ:** `drumsergio/cashpilot-earnapp:1.665.73-r5`。CashPilotClub 独自のイメージです
- **プラットフォーム:** linux/amd64、linux/arm64、linux/arm/v7

このイメージには Bright Data のコードは含まれていません。初回起動時に Bright Data の CDN から
固定された EarnApp ビルドをダウンロードし、その sha256 を確認して `earnapp-data` ボリュームに
キャッシュするため、初回起動ではその CDN に到達できる必要があります。`EARNAPP_UUID` は
`sdk-node-` の後に 32 文字の小文字の 16 進数を付けた、`earnapp showid` が出力する形式に
する必要があります。`earnapp run` が終了すると、イメージは同じコンテナ内でそれを再起動し、
ログにその旨を記録します。コンテナ自体は実行され続けます。EarnApp はメモリーを返さず、
トラフィックとともに使用量が増えるため、イメージはコンテナのメモリー制限の 4 分の 3、
つまり CashPilotClub が設定する 256 MB のうち 192 MB に達すると `earnapp run` も再起動します。
`fazalfarhan01/earnapp:lite` から移行したデバイスは UUID とボリュームを保持します。

固定には 1 つ例外があります。Bright Data の CDN は、その日にインストーラーが提供するビルドだけを保持しています。
固定されたビルドがなくなり、ボリュームにキャッシュもない場合、イメージは代わりにインストーラーが指定する
ビルドを実行します。この場合は CDN 自身の署名されていない `.sha256` ファイルとの照合だけを行い、
起動のたびにその旨をログに記録します。固定されたビルドのキャッシュがある場合は、起動のたびに固定値と照合されます。
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md の Upgrades セクションを参照してください。

別のイメージが必要な場合は、デプロイフォームの **Advanced**(詳細)欄に指定してください。
`venatum/earnapp` では `lite` タグだけが動作します。`venatum/earnapp`(`latest`)と
`venatum/earnapp:debian` は systemd を起動して特権コンテナを必要とするため、CashPilotClub は
init システムを起動するどのイメージと同様に、これらを拒否します。

### 環境変数 { #environment-variables }

| 変数 | ラベル | 必須 | シークレット | 説明 |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | はい | いいえ | EarnApp ノード ID。'earnapp showid' が出力するように、sdk-node- の後に 32 文字の小文字の 16 進数を付けます |
