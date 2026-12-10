---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **カテゴリー:** 帯域共有 | **ステータス:** 提供中
>
> **ウェブサイト:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

## 説明 { #description }

Earn.fm は、インターネット帯域の共有に対して支払うサービスです。ダッシュボードの UUID API キーで認証します。簡単にデプロイできる軽量な Docker イメージです。

## 収益の目安 { #earning-estimates }

| 指標 | 値 |
|--------|-------|
| 月間の範囲 | $0〜$3(推定) |
| 単位 | デバイス |
| 最低支払額 | $15 |
| 支払い頻度 | リクエスト時 |
| 支払い方法 | 暗号資産、PayPal、ギフトカード、銀行 |

> 比較的新しいプラットフォームです。収益は地域と利用できる帯域によって異なります。

## 出金 { #cashing-out }

最低 $15 です。方法は、BEP20 または Polygon 上の USDT(手数料 $1)もしくは TRC20 上の USDT(手数料 $3)、PayPal、$15 からの Amazon または Starbucks ギフトカード、または送金手数料が差し引かれる $1,000 からの銀行送金です。初回の支払い前に、支払い領収書に使う請求先プロフィール(法定氏名と住所)を入力します。

## 要件 { #requirements }

| 要件 | 値 |
|-------------|-------|
| 住宅用 IP | 推奨。VPS・データセンターも利用可能 |
| IP ごとのデバイス数 | 1 |
| 最低帯域 | なし |
| GPU が必要 | いいえ |
| 最低ストレージ | なし |
| 対応プラットフォーム | Docker、Linux |

## セットアップ手順 { #setup-instructions }

### 1. アカウントを作成する { #1-create-an-account }

[Earn.fm](https://earn.fm/ref/GEISYB91)で登録します。

<small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

### 2. API キーを取得する { #2-get-your-api-key }

登録後、[app.earn.fm](https://app.earn.fm) > Account Settings に移動し、UUID API キーをコピーします。

### 3. CashPilotClub でデプロイする { #3-deploy-with-cashpilot }

CashPilotClub の Web UI で **Catalog**(カタログ)を開き、**Earn.fm** の行で **Add**(追加)をクリックするか、上部バーの **+ Add service**(+ サービスを追加)をクリックしてそこで選択します。API キーを貼り付け、**Deploy Earn.fm**(Earn.fm をデプロイ)をクリックしてください。

API キーはクライアントの実行にだけ使います。CashPilotClub のダッシュボードで残高を確認するには、**Settings → Earnings collection**(設定 → 収益の収集)に Earn.fm のメールアドレスとパスワードを追加してください。

## フリート運営者向け(Fleetshare) { #fleet-operators-fleetshare }

Earn.fm は、より大規模なフリート向けに **Fleetshare** というサプライヤー階層も提供しています。Fleetshare は CashPilotClub のカタログサービスとしては掲載されていません。チームによる手動承認、オンライン KYC、署名済みのサプライヤー契約が必要で、そのコンテナイメージはホストネットワークを使い、Watchtower を取得するため、CashPilotClub のネットワーク分離とイメージ固定の既定値と競合します。条件を満たすフリートを直接運用している場合は、[Fleetshare の前提条件](https://docs.fleetshare.ch/get-started/prerequisits/)を参照してください。

## Docker 設定 { #docker-configuration }

- **イメージ:** `earnfm/earnfm-client`
- **プラットフォーム:** linux/amd64、linux/arm64、linux/arm/v7

### 環境変数 { #environment-variables }

| 変数 | ラベル | 必須 | シークレット | 説明 |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | はい | はい | app.earn.fm > Account Settings の UUID API キー |
