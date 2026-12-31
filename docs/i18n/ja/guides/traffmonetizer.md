---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **カテゴリー:** 帯域共有 | **ステータス:** 提供中
>
> **ウェブサイト:** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

## 説明 { #description }

Traffmonetizer は、認証済みの企業と帯域を共有することで、インターネットトラフィックを収益化できるサービスです。その[利用規約](https://traffmonetizer.io/terms-of-service)では住宅用 IP のみが許可され、サーバー、VPN、プロキシは禁止されているため、VPS には適しません。コマンドライン引数で渡す簡単なトークン認証を使います。Raspberry Pi などのデバイス向けに ARM アーキテクチャーをサポートしています。

## 収益の目安 { #earning-estimates }

| 指標 | 値 |
|--------|-------|
| 最低支払額 | $10 |
| 支払い頻度 | リクエスト時 |
| 支払い方法 | 暗号資産、銀行 |

> 米国・欧州では収益が高くなります。実行する自宅の回線ごとに、独自の住宅用 IP が追加されます。利用規約では VPN とプロキシが禁止されているため、プロキシで IP を増やすことはできません。

> **1 つのパブリック IP でトラフィックを共有します。** 複数のデバイスが同じ住宅用 IP を使う場合、Traffmonetizer はそれらの間でトラフィックを分割します。その回線でデバイスを追加しても、合計収益は増えません。

## 出金 { #cashing-out }

最低 $10 です。PayPal は現在提供されていません。最初にプロフィールで支払い方法を 1 つ保存してください: Solana または TON 上の USDT(手数料が最安)、Arbitrum(手数料が安い)もしくは Tron TRC20(ネットワーク手数料が高い)、または $1,000 からの銀行振込です。最初に保存したアドレスはすぐに適用されます。後で変更するにはメールでの確認が必要です。初回の出金前に、ダッシュボードでメッセンジャーの連絡先(WhatsApp、Telegram、Skype)を求められる場合があります。リクエストでは整数ドルが支払われ、セントは残高に残ります。

## ドメインの移行(2026 年 11 月) { #domain-move-to-traffmonetizerio-november-2026 }

2026 年 11 月 2 日、旧ドメインが名前解決できなくなりました。レジストラがドメインを保留にしたためです。Traffmonetizer は Web サイト、ダッシュボード、API を新しいドメインに移し、11 月 3 日にメールで告知し、同じ日に新しい `traffmonetizer/cli_v2` イメージを公開しました。古いイメージのコンテナは `Status: [any ip] - disconnected` を記録し続け、何も稼ぎません。

移行前から Traffmonetizer を実行していた場合:

1. **VPS とサーバーからコンテナを削除してください。** Traffmonetizer を VPS やサーバーで実行しないでください。すでにそこで実行している場合は、CashPilotClub でコンテナを削除します。
2. **住宅用 IP のワーカーでのみ再デプロイしてください。** 住宅用 IP を持つ各ワーカーで CashPilotClub の Traffmonetizer の行を開き、何も変更せずに再デプロイします。デプロイにより新しいイメージが取得され、トークンとデバイス名は保持されます。その後、`docker logs cashpilot-traffmonetizer` に `connected` と表示されるはずです。現在のトークンはそのコンテナで引き続き使えます。
3. **収益コレクターのトークンが拒否されたら置き換えます。** 旧ダッシュボードからコピーしたトークンは新しい API から `401 Unauthorized` を受け取りましたが、新しいダッシュボードから取得した新しいトークンはすぐに機能しました。CashPilotClub が Traffmonetizer のトークンが拒否されたと報告したら、Traffmonetizer のダッシュボードにサインインし、セットアップのステップ 2 と同じように `authToken` をコピーして、**Settings → Earnings collection**(設定 → 収益の収集)に貼り付けてください。

アカウント、残高、デバイスはそのまま引き継がれました。旧ドメインの紹介リンクは機能しなくなりました。自分の Traffmonetizer 紹介リンクを共有している場合は、`?aff=<your code>` の部分はそのままにして、ドメインだけを現在のもの、つまり下の登録リンクと同じドメインに変えてください。

## 要件 { #requirements }

| 要件 | 値 |
|-------------|-------|
| 住宅用 IP | 必要(利用規約でサーバー、VPN、プロキシを禁止) |
| IP ごとのデバイス数 | 無制限 |
| 最低帯域 | なし |
| GPU が必要 | いいえ |
| 最低ストレージ | なし |
| 対応プラットフォーム | Docker、Windows、Macos、Android |

## セットアップ手順 { #setup-instructions }

### 1. アカウントを作成する { #1-create-an-account }

[Traffmonetizer](https://traffmonetizer.io/?aff=2111758)で登録します。

<small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

### 2. 認証情報を取得する { #2-get-your-credentials }

Traffmonetizer のダッシュボードにサインインし、F12 を押して **Application → Local Storage → Traffmonetizer ダッシュボードの項目** を開き、`authToken` の値をコピーします。CashPilotClub の収益コレクターは、**Settings → Earnings collection**(設定 → 収益の収集)で同じトークンを使います。

### 3. CashPilotClub でデプロイする { #3-deploy-with-cashpilotclub }

住宅用 IP のワーカーを選びます。CashPilotClub の Web UI で **Catalog**(カタログ)を開き、**Traffmonetizer** の行で **Add**(追加)をクリックするか、上部バーの **+ Add service**(+ サービスを追加)をクリックしてそこで選択します。トークンを貼り付け、**Deploy Traffmonetizer**(Traffmonetizer をデプロイ)をクリックしてください。

## Docker 設定 { #docker-configuration }

- **イメージ:** `traffmonetizer/cli_v2`
- **プラットフォーム:** linux/amd64、linux/arm64、linux/arm/v7。Docker Hub は、実際の ARM ビルドを含め、このイメージのすべてのタグに `linux/amd64` とラベル付けしています。そのため Docker は自動で適切なものを選べません。CashPilotClub は、ワーカーが報告するアーキテクチャーに応じて、64 ビット ARM ワーカーには `arm64v8`、32 ビットワーカーには `arm32v7` をデプロイします。Raspberry Pi で手動実行する場合は、`arm64v8`(または `arm32v7`)タグを明示的に指定してください。

### 環境変数 { #environment-variables }

| 変数 | ラベル | 必須 | シークレット | 説明 |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | はい | はい | 現在のダッシュボードについて、ブラウザーの Local Storage にある `authToken` の値 |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | いいえ | いいえ | デバイス管理用にダッシュボードに表示される名前(既定: `cashpilot-{hostname}`) |
| `HOME` | Data folder | いいえ | いいえ | エージェントがデータボリューム内でデバイス ID を保存する場所。変更しないでください(既定: `/var/lib/tm`) |

### デバイス ID { #device-id }

エージェントはデバイス ID を `$HOME/.config/traffmonetizer/cli_device_ids.json` に保存します。CashPilotClub は Traffmonetizer 自身の [Docker Hub ページ](https://hub.docker.com/r/traffmonetizer/cli_v2)と同じように `HOME=/var/lib/tm` を設定し、そこに `traffmonetizer-data` ボリュームをマウントします。そのため、デバイスはイメージの更新や再デプロイの後も ID を保ちます。ワーカー上の追加コピーはそれぞれ専用のボリューム(`traffmonetizer-data-2`、`-3`、...)と専用のデバイス ID を持ちます。コピーを削除すると、そのボリュームも削除されます。

ボリュームができる前にデプロイされたコピーは ID をコンテナ自体に保存していたため、更新のたびに新しいデバイスが登録されていました。アップグレード後の最初の再デプロイでボリュームが作られ、各コピーは一度だけ新しいデバイスとして登録されます。その後は ID を保ちます。一覧を整理したい場合は、Traffmonetizer のダッシュボードで古いオフラインのデバイスを削除してください。
