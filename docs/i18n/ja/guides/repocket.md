---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **カテゴリー:** 帯域共有 | **ステータス:** 提供中
>
> **ウェブサイト:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

## 説明 { #description }

Repocket は、未使用のインターネット帯域を共有して不労所得を得られるサービスです。住宅用 IP が最も収益が高く、VPS・データセンター IP もより低いレートで利用できます。Docker コンテナは、アカウントのメールアドレスと Repocket ダッシュボードの API キー(パスワードではありません)で認証します。

## 収益の目安 { #earning-estimates }

| 指標 | 値 |
|--------|-------|
| 月間の範囲 | $0〜$4(推定) |
| 単位 | デバイス |
| 最低支払額 | $4(初回の支払い後は $2) |
| 支払い頻度 | リクエスト時 |
| 支払い方法 | ギフトカード(Tremendous)、暗号資産(Polygon 上の USDT) |

> 住宅用 IP は収益が高くなります。VPS・データセンター IP も利用できますが、レートは低くなります。

## 出金 { #cashing-out }

Repocket はアカウントごとに最低額を設定します。2026 年 10 月には初回の支払い前が $4、支払い後が $2 で、以前に宣伝していた $20 を大きく下回っています。方法は Tremendous(メールアドレス宛て)または Polygon 上の USDT です。各リクエストは 2 時間以内にメールで届くリンクから確認し、同時に保留できるリクエストは 1 つだけです。2026 年 10 月には、Repocket は Tremendous のリクエストを "Please, message support" として拒否しましたが、Polygon 上の USDT は処理されました。

## 要件 { #requirements }

| 要件 | 値 |
|-------------|-------|
| 住宅用 IP | 必要 |
| アカウントごとのデバイス数 | Repocket が制限を設ける場合があります。利用規約に固定の上限はありません。 |
| 最低帯域 | なし |
| GPU が必要 | いいえ |
| 最低ストレージ | なし |
| 対応プラットフォーム | Docker、Windows、Macos、Linux、Android |

## セットアップ手順 { #setup-instructions }

### 1. アカウントを作成する { #1-create-an-account }

[Repocket](https://link.repocket.com/b1zM)で登録します。

<small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

### 2. API キーを取得する { #2-get-your-api-key }

サインインして [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet)を開きます。**Use this API key with Docker** の下に表示される **API key** をコピーしてください。Docker コンテナの認証に使うのは、アカウントのパスワードではなく、この API キーです。

### 3. CashPilotClub でデプロイする { #3-deploy-with-cashpilot }

CashPilotClub の Web UI で **Catalog**(カタログ)を開き、**Repocket** の行で **Add**(追加)をクリックするか、上部バーの **+ Add service**(+ サービスを追加)をクリックしてそこで選択します。アカウントのメールアドレスと API キーを入力し、**Deploy Repocket**(Repocket をデプロイ)をクリックしてください。キーはバージョン 4 の UUID で、8 文字の 16 進数、4 文字のグループ 3 つ、12 文字の 16 進数がハイフンで区切られた形式です。CashPilotClub はワーカーに接続する前にそれ以外の形式を拒否するため、誤って貼り付けたパスワードがコンテナに届くことはありません。**Settings → Earnings collection**(設定 → 収益の収集)にある収益コレクターは、アカウントのメールアドレスとパスワードによる別のログインで、コンテナを設定するものではありません。

### 再起動を繰り返すコンテナを復旧する { #recover-a-container-that-keeps-restarting }

`RP_API_KEY` にパスワードやその他の誤った値を指定して起動した Repocket コンテナは、403 の `Access denined.` エラー(この綴りは Repocket のものです)を記録して終了し、Docker が再起動します。CashPilotClub のイメージを変更したりコンテナを再起動したりしても環境は変わらないため、唯一の解決策は新しいコンテナです。

1. ダッシュボードで Repocket を開き、**Remove**(削除)をクリックします。何も失われません。Repocket は残高とデバイスを自社側に保持しています。
2. Repocket を再デプロイし、[Bandwidth sharing ページ](https://app.repocket.com/dashboard/share-internet)の API キーを入力します。CashPilotClub は古い記録済みの値を拒否するようになったため、再デプロイでそれが復活することはありません。
3. 1 分後にコンテナのログと再起動回数を確認し、接続できていることを確かめます。

## Docker 設定 { #docker-configuration }

- **イメージ:** `repocket/repocket`
- **プラットフォーム:** linux/amd64、linux/arm64

### 環境変数 { #environment-variables }

| 変数 | ラベル | 必須 | シークレット | 説明 |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | はい | いいえ | Repocket アカウントのメールアドレス |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | はい | はい | ダッシュボードの Bandwidth sharing ページにある Repocket API キー(アカウントのパスワードではありません) |
