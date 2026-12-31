---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **カテゴリー:** 帯域共有 | **ステータス:** 提供中
>
> **ウェブサイト:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

> **警告: Honeygain はアカウントを停止し、残高を削除することがあります。** 同社の[ヘルプセンター](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended)には、自動システムがアカウントを停止すること、原因となったアクティビティを Honeygain は開示しないこと、クレジットが削除されることが記載されています。2026 年 11 月と 12 月には、[Trustpilot](https://www.trustpilot.com/review/honeygain.com) の 3 人のレビュアーが、出金時にアカウントを停止またはブロックされたと報告しました。Honeygain は 2026 年 12 月 22 日に警告なしで私たちのアカウントもブロックし、[異議申し立て](../research/our-payouts.md#honeygain-account-suspension)は 12 月 25 日時点でも未解決でした。以前の 3 回の支払いは届いています。
>
> **私たちの見解:** Honeygain はおすすめしません。アカウントと残高が失われる前に、人間が事案を確認すべきだと考えます。それでも利用する場合は、1 つの IP アドレスにつき 1 台のデバイスのみを実行し、VPN やプロキシを使わず、最低出金額に達したらすぐに出金してください。[アカウントが停止された場合](#if-your-account-is-suspended)を参照してください。

## 説明 { #description }

未使用のインターネット帯域を共有して、不労所得を得ます。Honeygain は、Web インテリジェンス、コンテンツ配信、市場調査のトラフィックをあなたの回線経由で流します。Honeygain はアカウントを自動的に停止し、中のクレジットを削除することがあります。登録する前にこのガイドをお読みください。

## 収益の目安 { #earning-estimates }

| 指標 | 値 |
|--------|-------|
| 最低支払額 | $20（Honeygain モード / PayPal）、JumpTask 経由は $0.50（初回支払いは $1） |
| 支払い頻度 | リクエスト時 |
| 支払い方法 | PayPal、ギフトカード、暗号資産 |

> 地域によって異なります。米国・欧州の IP は収益が高くなります。1 アカウントあたり最大 10 台のデバイスです。

## 出金 { #cashing-out }

最低額が異なる 2 つのモードがあります。Honeygain モードでは最低 $20（20,000 クレジット）で、Tipalti 経由の PayPal（手数料約 15%）または JumpTask への転送で支払われます。JumpTask モードでは、Honeygain の転送手数料なしで固定レートの JumpTask クレジット（1,000 クレジット = $1.00）として蓄積され、GIFQ（`redeem.gifq.com`）を通じてギフトカード、プリペイドウォレット、または暗号資産（Bitcoin、Ethereum、Tron、USDC）として $0.50 から出金できます（初回支払いは $1。一部の選択肢では最低額が高くなります）。Honeygain の支払いリクエストにはメールで送られる 6 桁のコードが必要です。最初の PayPal 支払いは、メールで届くリンクから Tipalti に登録するまで "waiting for details" のままです。そのリンクは 1 回しか使えないため、一度に手続きを完了でき、携帯電話を手元に用意できるときに開いてください。パスワードを設定した後、Tipalti は SMS で携帯電話番号の確認を求め(コードは数分で期限切れになります)、次に氏名、住所、国、生年月日、PayPal アドレスを尋ねます。Tipalti は支払いごとに $2.02 を請求します。1.9〜3% の通貨換算手数料を避けるため、USD を選んでください。支払いは 2 営業日以内に行われます。Tipalti での支払い待ちの間も、リクエストした時点で残高はアカウントから引き落とされます。以降の Tipalti ログインでは、デバイスを 30 日間記憶するオプションにチェックを入れない限り、毎回新しい SMS コードが送信されます。2026 年 10 月には、スペインの受取人に税務フォームは求められませんでした。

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

コンテナは Honeygain アカウントのメールアドレスとパスワードでログインします。CashPilotClub の収益コレクターは、**Settings → Earnings collection**(設定 → 収益の収集)で同じ 2 つを使います。

### 3. CashPilotClub でデプロイする { #3-deploy-with-cashpilotclub }

CashPilotClub の Web UI で **Catalog**(カタログ)を開き、**Honeygain** の行で **Add**(追加)をクリックするか、上部バーの **+ Add service**(+ サービスを追加)をクリックしてそこで選択します。メールアドレスとパスワードを入力し、**Deploy Honeygain**(Honeygain をデプロイ)をクリックしてください。

## 1 つのコピーにトラフィックが割り当てられなくなった場合 { #when-one-copy-stops-getting-work }

Honeygain の 1 つのコピーが、接続されたまま数日間ほとんどトラフィックを受け取らなくなることがあります。その間もほかのコピーは動き続けます。そのコンテナは実行され、ログも正常に見え、ほかのコピーからの収益で残高も増えるため、ほかには何も表示されません。

2 つ以上のコピーを実行している場合、CashPilotClub は各コピーが送信するトラフィックを比較します。1 つのコピーが 12 時間連続で、ほかのコピーの中央値の 5% 未満のトラフィックしか送信しない場合、CashPilotClub はベルと通知で知らせます。その各時間で中央値も 10 MB/時間以上である必要があります。そのため、すべてのコピーのトラフィックが少ない時間帯にはアラートは出ません。そのコピーで再びトラフィックが流れると、アラートは解除されます。CashPilotClub はコピーを自動では再起動しません。ログを確認し、停滞が続く場合はダッシュボードから再起動してください。

## アカウントが停止された場合 { #if-your-account-is-suspended }

Honeygain は異議申し立てを受け付けています。[アカウント停止に関するページ](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended)にフォームへのリンクがあり、各異議申し立てを個別に調査すると記載されています。

欧州連合（EU）にお住まいの場合、[GDPR](https://eur-lex.europa.eu/eli/reg/2016/679/oj) により書面で行使できる権利もあります:

- **第 15 条**により、企業が保有するあなたの個人データのコピーを求めることができます。その決定に第 22 条が適用される場合、関与するロジックに関する有意義な情報も対象になります。
- **第 22 条**は、法的効果または同様に重大な影響をあなたに及ぼす、自動処理のみに基づく決定を対象としています。契約の履行にその決定が必要な場合などには例外があります。その場合でも、人間の介入を求め、自分の見解を述べ、決定に異議を唱えることができます。

アカウント停止がそのような決定に該当するかどうかは事案によって異なります。Honeygain の停止措置について判断を下した当局は把握していません。Honeygain の[プライバシーポリシー](https://www.honeygain.com/privacy-policy/)では、自動処理のみに基づいて法的効果のある決定を行うことはなく、アルゴリズムが検出したアクティビティは人間による審査に回されると記載されています。一方、ヘルプセンターではシステムが自動的にアカウントを停止すると記載されています。両ページとも 2026 年 12 月 25 日に確認しました。

## Docker 設定 { #docker-configuration }

- **イメージ:** `honeygain/honeygain`
- **プラットフォーム:** linux/amd64、linux/arm64、linux/arm/v7

### 環境変数 { #environment-variables }

| 変数 | ラベル | 必須 | シークレット | 説明 |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | はい | いいえ | Honeygain アカウントのメールアドレス |
| `HONEYGAIN_PASSWORD` | Password | はい | はい | Honeygain アカウントのパスワード |
| `HONEYGAIN_DEVICE_NAME` | Device name | いいえ | いいえ | Honeygain ダッシュボードに表示される名前(既定: `cashpilot-{hostname}`) |
