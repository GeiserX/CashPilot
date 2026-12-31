---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **カテゴリー:** 帯域共有 | **ステータス:** 提供中
>
> **ウェブサイト:** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

## 説明 { #description }

URnetwork は、分散型の VPN・帯域共有ネットワークです。コミュニティープロバイダーとして帯域を提供することで収益を得ます。プロバイダーコンテナはアカウントのメールアドレスとパスワードで認証し(バイナリの `auth-provide` サブコマンド)、セッション JWT を `urnetwork-data` ボリュームに保存して提供を開始します。手動でトークンを抽出する必要はありません。

## 収益の目安 { #earning-estimates }

| 指標 | 値 |
|--------|-------|
| 最低支払額 | 記載なし |
| 支払い頻度 | エポックごと(毎週)、受け取り手続きが必要 |
| 支払い方法 | 暗号資産(Bittensor 上の SN25α) |

> VPS と住宅用回線の両方で動作します。2026-10-06 以降、週ごとのエポックに対して SN25α(Bittensor サブネット 25)で支払われます。複数 IP のセットアップ向けにプロキシモードをサポートしています。

## 要件 { #requirements }

| 要件 | 値 |
|-------------|-------|
| 住宅用 IP | 不要 |
| 最低帯域 | なし |
| GPU が必要 | いいえ |
| 最低ストレージ | なし |
| 対応プラットフォーム | Docker、Windows、Macos、Linux、Android |

## セットアップ手順 { #setup-instructions }

### 1. アカウントを作成する { #1-create-an-account }

[URnetwork](https://ur.io/c?bonus=1Q3G19)で登録します。

<small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

### 2. 認証情報を取得する { #2-get-your-credentials }

プロバイダーは、URnetwork アカウントのメールアドレスとパスワードでサインインします。アカウントが必要ですか? [URnetwork](https://ur.io/c?bonus=1Q3G19)で登録してください。Google または Apple のサインインでアカウントを作成した場合は、先にパスワードを設定してください。ヘッドレスのプロバイダーには SSO フローを実行するブラウザーがありません。

### 3. CashPilotClub でデプロイする { #3-deploy-with-cashpilotclub }

CashPilotClub の Web UI で **Catalog**(カタログ)を開き、**URnetwork** の行で **Add**(追加)をクリックするか、上部バーの **+ Add service**(+ サービスを追加)をクリックしてそこで選択します。メールアドレスとパスワードを入力し、**Deploy URnetwork**(URnetwork をデプロイ)をクリックしてください。プロバイダーは初回起動時に認証し(ログに `Jwt written to /root/.urnetwork/jwt` と表示)、セッションを `urnetwork-data` ボリュームに保持して提供を開始します。

### 4. 支払いを受け取る { #4-get-paid }

URnetwork はプロバイダーに Bittensor サブネット 25 のトークンである SN25α で支払います。Settlement v2 のクレジットは有効期限なく蓄積されます。

1. URnetwork アカウントにサインインし、**Earnings**(収益)を開きます。サブスクリプションポータルはサブスクリプションの支払いを扱います。
2. Bittensor coldkey をリンクし、支払いへの同意を行います。
3. 自動支払いを待つか、ページで受け取り資格があると表示されたら **Claim now**(今すぐ受け取る)を使います。どちらの場合もネットワーク手数料は URnetwork が負担します。

直接受け取るには、TAO が入った EVM ガスキーを使います。SN25α は coldkey に送られます。[URnetwork settlement API](https://ur.io/docs/api/other)

> **以前に URnetwork をデプロイしたのに、一度も収益が発生しませんでしたか?** この修正前の CashPilotClub リリースは、プロバイダーのバイナリが一度も読み取ったことのない `UR_AUTH_TOKEN` 変数を求めていたため、コンテナは認証されないまま実行されていました(issue #344)。CashPilotClub を更新し、メールアドレスとパスワードを使ってカタログから URnetwork をもう一度 **Deploy**(デプロイ)してください。

## Android アプリ { #android-app }

URnetwork の Android アプリは、**Provide mode**(提供モード)が **Never**(しない)に設定された VPN クライアントとして起動します。インストールしてサインインしただけでは、提供を有効にするまで何も共有されず、収益も発生しません。

1. **Account > Settings > Provide mode**(アカウント > 設定 > 提供モード)を開き、**Always**(常時)を選択します。(**Auto**(自動)は自分の VPN が接続されている間だけ公開で共有し、**Network**(ネットワーク)は自分のデバイスとだけ共有します。)そのすぐ下にある **Allow providing on cellular network**(モバイル回線での提供を許可)は、モバイルデータを消費してもよい場合を除き、オフのままにしてください。
2. **Settings > General**(設定 > 一般)で **Ignore battery optimizations**(バッテリーの最適化を無視)をオンにし、Android がバックグラウンドでの共有を停止しないようにします。
3. **Earnings**(収益)を開き、支払いを送金してもらえるように Bittensor ウォレットをリンクします。

Provide mode(提供モード)をオンにすると、他の人のトラフィックがあなたの接続を経由するようになります。

## Docker 設定 { #docker-configuration }

- **イメージ:** `bringyour/community-provider:g4-latest`([プロバイダーのドキュメント](https://docs.ur.io/provider)で最も安定しているとされているリリースチャネル)
- **プラットフォーム:** linux/amd64、linux/arm64

### 環境変数 { #environment-variables }

| 変数 | ラベル | 必須 | シークレット | 説明 |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | はい | いいえ | URnetwork アカウントのメールアドレス |
| `UR_PASSWORD` | Password | はい | はい | URnetwork アカウントのパスワード(スペースなし)。`auth-provide` が使用し、セッションはボリュームに保持されます |
