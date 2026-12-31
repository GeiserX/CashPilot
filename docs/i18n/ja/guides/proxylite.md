---
source_hash: 83dc46050e22
---
# ProxyLite { #proxylite }

> **カテゴリー:** 帯域共有 | **ステータス:** 提供中
>
> **ウェブサイト:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

## 説明 { #description }

ProxyLite は、認証済みの組織と帯域を共有することで、インターネットトラフィックを収益化します。住宅用回線と VPS・データセンター回線の両方で動作します。ダッシュボードのユーザー ID だけでできる簡単なセットアップです。

## 収益の目安 { #earning-estimates }

| 指標 | 値 |
|--------|-------|
| 最低支払額 | 1,000コイン（10 RUB）、ベラルーシ発行カードは30,000コイン（300 RUB） |
| 支払い頻度 | リクエスト時 |
| 支払い方法 | Sberbank, 携帯電話へのチャージ (ロシアおよび一部のCIS諸国), YooMoney, Visa/Mastercard/Belcard (BY) |

> 導入前に出金方法を確認してください。当方のアカウント（2026-12-31 確認、100コイン = 1 RUB）に表示されたのは4つの方法のみです：Sberbank（最低 1,000コイン / 10 RUB、手数料 0%、ロシア連邦市民のみ）、ロシア・ベラルーシ・カザフスタンおよび一部のCIS諸国向けの携帯電話へのチャージ（最低 1,000コイン / 10 RUB、一部のCIS諸国では 3,000コイン / 30 RUB、手数料 0%）、YooMoney（最低 1,000コイン / 10 RUB、手数料 0%、すべての国の市民が利用可能）、ベラルーシ発行 Visa/MasterCard/Belcard カード（最低 30,000コイン / 300 RUB、手数料 0%、BNB・BSB 以外の銀行は 1.5 BYN、BYN に換算）。ProxyLite の公開ホームページには PayPal、暗号資産（Bitcoin）、Payeer が掲載され、FAQ には QIWI の記載もありますが、いずれも当方のアカウントには表示されませんでした。

> 住宅用 IP は収益が高くなります。VPS・データセンター回線も、より低いレートで利用できます。

## 要件 { #requirements }

| 要件 | 値 |
|-------------|-------|
| 住宅用 IP | 不要 |
| 最低帯域 | なし |
| GPU が必要 | いいえ |
| 最低ストレージ | なし |
| 対応プラットフォーム | Docker、Windows、Linux |

## セットアップ手順 { #setup-instructions }

### 1. アカウントを作成する { #1-create-an-account }

[ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)で登録します。アプリをインストールする前にリンクを開き、紹介が保持されるよう、同じブラウザーウィンドウでサイトに Google または VK でサインインしてください。

<small>紹介リンク: CashPilotClub のメンテナーはこのリンクから手数料を得る場合があります。</small>

### 2. 認証情報を取得する { #2-get-your-credentials }

ステップ 1 で登録すると、ProxyLite のダッシュボードにユーザー ID が表示されます。これは数値の ID です(例: `521465`)。

### 3. CashPilotClub でデプロイする { #3-deploy-with-cashpilotclub }

CashPilotClub の Web UI で **Catalog**(カタログ)を開き、**ProxyLite** の行で **Add**(追加)をクリックするか、上部バーの **+ Add service**(+ サービスを追加)をクリックしてそこで選択します。ユーザー ID を貼り付け、**Deploy ProxyLite**(ProxyLite をデプロイ)をクリックしてください。

## Docker 設定 { #docker-configuration }

- **イメージ:** `proxylite/proxyservice`
- **プラットフォーム:** linux/amd64

### 環境変数 { #environment-variables }

| 変数 | ラベル | 必須 | シークレット | 説明 |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | はい | いいえ | ProxyLite アカウントの ID(登録後に ProxyLite のダッシュボードに表示されます) |
