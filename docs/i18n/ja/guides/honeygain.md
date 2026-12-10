---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **カテゴリー:** 帯域共有 | **ステータス:** 提供中
>
> **ウェブサイト:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

## 説明 { #description }

未使用のインターネット帯域を共有して、不労所得を得ます。Honeygain は、Web インテリジェンス、コンテンツ配信、市場調査のトラフィックをあなたの回線経由で流します。1,200 万人以上のユーザーと 100 万件以上の支払い実績を持つ、最も確立された帯域共有プラットフォームの 1 つです。

## 収益の目安 { #earning-estimates }

| 指標 | 値 |
|--------|-------|
| 月間の範囲 | $0〜$5(推定) |
| 単位 | デバイス |
| 最低支払額 | $20 |
| 支払い頻度 | リクエスト時 |
| 支払い方法 | PayPal、暗号資産 |

> 地域によって異なります。米国・欧州の IP は収益が高くなります。1 アカウントあたり最大 10 台のデバイスです。

## 出金 { #cashing-out }

最低 $20(20,000 クレジット)です。選択肢は 2 つあります。Tipalti 経由の PayPal は手数料が約 15%、JumpTask クレジットは手数料なしで JumpTask ウォレットに支払われます。リクエストにはメールで送られる 6 桁のコードが必要です。最初の PayPal 支払いは、メールで届くリンクから Tipalti に登録するまで "waiting for details" のままです。そのリンクは 1 回しか使えないため、一度に手続きを完了でき、携帯電話を手元に用意できるときに開いてください。パスワードを設定した後、Tipalti は SMS で携帯電話番号の確認を求め(コードは数分で期限切れになります)、次に氏名、住所、国、生年月日、PayPal アドレスを尋ねます。Tipalti は支払いごとに $2.02 を請求します。1.9〜3% の通貨換算手数料を避けるため、USD を選んでください。支払いは 2 営業日以内に行われます。Tipalti での支払い待ちの間も、リクエストした時点で残高はアカウントから引き落とされます。以降の Tipalti ログインでは、デバイスを 30 日間記憶するオプションにチェックを入れない限り、毎回新しい SMS コードが送信されます。2026 年 10 月には、スペインの受取人に税務フォームは求められませんでした。

## 要件 { #requirements }

| 要件 | 値 |
|-------------|-------|
| 住宅用 IP | 必要 |
| IP ごとのデバイス数 | 1 |
| アカウントごとのデバイス数 | 10 |
| 最低帯域 | なし |
| GPU が必要 | いいえ |
| 最低ストレージ | なし |
| 対応プラットフォーム | Docker、Windows、Macos、Linux、Android |

## セットアップ手順 { #setup-instructions }

### 1. アカウントを作成する { #1-create-an-account }

[Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)で登録します。

<small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

### 2. 認証情報を取得する { #2-get-your-credentials }

コンテナは dashboard.honeygain.com で使うメールアドレスとパスワードでログインします。CashPilotClub の収益コレクターは、**Settings → Earnings collection**(設定 → 収益の収集)で同じ 2 つを使います。

### 3. CashPilotClub でデプロイする { #3-deploy-with-cashpilot }

CashPilotClub の Web UI で **Catalog**(カタログ)を開き、**Honeygain** の行で **Add**(追加)をクリックするか、上部バーの **+ Add service**(+ サービスを追加)をクリックしてそこで選択します。メールアドレスとパスワードを入力し、**Deploy Honeygain**(Honeygain をデプロイ)をクリックしてください。

## 1 つのコピーにトラフィックが割り当てられなくなった場合 { #when-one-copy-stops-getting-work }

Honeygain の 1 つのコピーが、接続されたまま数日間ほとんどトラフィックを受け取らなくなることがあります。その間もほかのコピーは動き続けます。そのコンテナは実行され、ログも正常に見え、ほかのコピーからの収益で残高も増えるため、ほかには何も表示されません。

2 つ以上のコピーを実行している場合、CashPilotClub は各コピーが送信するトラフィックを比較します。1 つのコピーが 12 時間連続で、ほかのコピーの中央値の 5% 未満のトラフィックしか送信しない場合、CashPilotClub はベルと通知で知らせます。その各時間で中央値も 10 MB/時間以上である必要があります。そのため、すべてのコピーのトラフィックが少ない時間帯にはアラートは出ません。そのコピーで再びトラフィックが流れると、アラートは解除されます。CashPilotClub はコピーを自動では再起動しません。ログを確認し、停滞が続く場合はダッシュボードから再起動してください。

## Docker 設定 { #docker-configuration }

- **イメージ:** `honeygain/honeygain`
- **プラットフォーム:** linux/amd64、linux/arm64、linux/arm/v7

### 環境変数 { #environment-variables }

| 変数 | ラベル | 必須 | シークレット | 説明 |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | はい | いいえ | Honeygain アカウントのメールアドレス |
| `HONEYGAIN_PASSWORD` | Password | はい | はい | Honeygain アカウントのパスワード |
| `HONEYGAIN_DEVICE_NAME` | Device name | いいえ | いいえ | Honeygain ダッシュボードに表示される名前(既定: `cashpilot-{hostname}`) |
