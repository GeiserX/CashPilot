---
source_hash: 8dce62a2140c
---
# 税金用の収入エクスポート { #income-export-for-taxes }

**Payouts** (支払い)を開き、**Income for taxes** (税金用の収入)を見つけて、期間、通貨、形式を選びます。**This year** (今年)は今日までで、**Last year** (昨年)は前の暦年全体です。日付を空のままにすると、今日までの利用できる履歴をエクスポートします。CashPilot は UTC の日付を使い、期間の両端を含めます。

**Format** (形式)には 3 つの選択肢があります。

- **CashPilot CSV (all rows)** (CashPilot CSV、全行)。earned、accrued、payout のすべての行を、下の列で出力します。
- **Koinly universal: payouts (cash basis)** (Koinly universal: 支払い、現金主義)。Koinly がそのままインポートできるファイルです。確認済みの支払い 1 件につき 1 行です。[Koinly ファイル](#koinly-file)を参照してください。
- **Koinly universal: earnings (accrual basis)** (Koinly universal: 収益、発生主義)。同じ Koinly の形式で、稼いだ収入と発生した収入を、終わった UTC の月ごとに合計します。

このエクスポートは税務上の助言ではありません。CashPilot が確認した内容を記録したものです。何をいつ申告しなければならないかは、あなたが申告する国や地域の税法で決まります。

CashPilot は収益の読み取り値を、記録してから 400 日後に削除します。次の増加分を測れるように、各サービスについて、それより古い読み取り値のうち最後のものは残します。CSV は残っている履歴を使うので、過去の年には、稼いだ収入や発生した収入の一部しか含まれないことがあります。

## 年ごとのリマインダー { #the-yearly-reminder }

12 月 1 日から 1 月 31 日まで、CashPilot はオーナーにエクスポートのダウンロードを促します。リマインダーはダッシュボードのベルに表示され、エクスポートとこのページへのリンクが付いています。通知チャネルには 12 月と 1 月に 1 回ずつ、**設定** > **通知** で設定した通知を控える時間帯を避けて送られます。この時間帯の初期設定は 21:00 から翌朝 09:00 までです。その年にゼロを超える記録または確定済みの支払いがある場合にだけ、リマインダーを表示します。

- **12 月**には、年が終わろうとしていることを伝えます。ほとんどの国は暦年に課税しており、スペインもその 1 つです。
- **1 月**には、その年はすでに終わっています。1 月は、その年全体がまだ残っている最後の月でもあります。読み取り値は 400 日後に削除されるので、その年の最初の数日分は 2 月上旬から消え始めます。申告はもっと後になることが多く、たとえばスペインでは 4 月から 6 月です。そのため、1 月にその年の分をダウンロードし、ファイルを保管してください。

12 月に **Dismiss** (閉じる)を押すと、1 月 1 日まで非表示になります。1 月 1 日には、終わった年の分としてもう一度表示されます。1 月に **Dismiss** (閉じる)を押すと、次の 12 月まで非表示になります。

## 会計の基準を選ぶ { #choose-an-accounting-basis }

- **現金主義。** payout の行を使います。これはサービスが支払ったお金を記録します。CashPilot が含めるのは確認済みの支払いだけです。
- **発生主義。** earned と accrued の行を使います。earned の行は、サービスの条件に従って出金できるクレジットを示します。accrued の行は、プールが支払わない可能性もある未払いのプールのクレジットを示します。

同じ収入には 1 つの基準を使ってください。earned と accrued の行に payout の行を加えると、同じお金を 2 回数えることがあります。あなたの申告にどの基準が当てはまるかを確認してください。

## CSV の列 { #csv-columns }

| 列 | 意味 |
|---|---|
| date | 後の読み取り値または支払いの UTC の日。支払いでは、あなたが入力した日付か、CashPilot がそれを検出した日を使います。 |
| period_start | このサービスと出典の 1 つ前の読み取り値の UTC の日。支払いでは空です。読み取り値の間に間隔がある場合、金額はその間隔全体を対象にしています。 |
| kind | earned、accrued、payout のいずれか。 |
| service | CashPilot のサービス ID。 |
| coin | CashPilot が記録した通貨またはトークンのコード。 |
| amount | その通貨またはトークンでの金額。 |
| usd_rate | coin 1 単位あたりの米ドルの数。 |
| usd_value | 米ドルで評価した金額。 |
| local_currency | エクスポートで選んだ法定通貨。 |
| local_rate | 1 米ドルあたりの、選んだ通貨の単位数。 |
| local_value | 選んだ通貨で評価した金額。 |
| method | 記録されている場合の支払い方法。 |

評価額が空なのは、レートが手に入らなかったことを意味します。元の通貨での金額は残っています。CashPilot は、収益の読み取り値に含まれる Grass ポイントのような内部ポイントを飛ばします。出典ごとの最初の読み取り値が期首残高になります。それ以降の行は増加分を記録するので、CSV は選んだ期間の最も古い読み取り値より後から始まることがあります。

複数の出典が同じアカウントを読み取る場合、CSV がその収入を 2 回以上数えることがあります。

USD のレートは、後の読み取り値か支払いの記録から取ります。CashPilot が読み取り値の価格を後から補うときは、その日の 00:00 UTC の CoinGecko の価格を使います。USD を選んだ通貨に換算するには、その行の日付以前で最も新しい ECB の参照レートを使います。これで週末、祝日、ECB がまだレートを公表していない日にも対応できます。[Frankfurter の日次レート](https://frankfurter.dev/v1/)

Frankfurter がエクスポート用に提供している通貨は次のとおりです。[対応通貨](https://api.frankfurter.dev/v1/currencies)

- AUD、BRL、CAD、CHF、CNY、CZK、DKK、EUR、GBP、HKD、HUF、IDR、ILS、INR、ISK。
- JPY、KRW、MXN、MYR、NOK、NZD、PHP、PLN、RON、SEK、SGD、THB、TRY、USD、ZAR。

あなたの通貨がこの一覧にない場合や、Frankfurter が使えない場合は、USD を選んでください。

## Koinly ファイル { #koinly-file }

2 つの Koinly の形式は、Koinly の Universal テンプレートを使います。Koinly は列を名前で読み取ります。[Koinly Universal テンプレート](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

この例の金額は架空のものです。

| 列 | CashPilot が書き込む内容 |
|---|---|
| Date | YYYY-MM-DD HH:mm:ss 形式の UTC の時刻。支払いは記録された時刻をそのまま使います。あなたが手で入力した支払いは 12:00:00 になります。月ごとの収益の行は、その月の最終日の 00:00:00 を使います。 |
| Sent Amount, Sent Currency | 空。収入は入金なので、Received の側だけを埋めます。 |
| Received Amount, Received Currency | 金額と、CashPilot が記録したとおりの coin。 |
| Fee Amount, Fee Currency | 空。CashPilot は手数料を記録しません。 |
| Net Worth Amount, Net Worth Currency | 選んだ通貨での評価額。そのレートがない場合、評価額は USD になります。coin に価格がなかった場合はどちらも空で、Koinly は自身の価格を使います。月ごとの行に評価額が入るのは、その行に含まれるすべての読み取り値に、同じ通貨での評価額がある場合だけです。 |
| Tag | マイニングのサービスには mining、DePIN のサービスには reward、帯域、ストレージ、コンピュートのサービスには other income。Koinly はこの 3 つをすべて収入として数えます。 |
| Description | CashPilot、サービス ID、そして支払い方法か、その行が対象とする月(初日から最終日まで)。 |
| TxHash | 空。CashPilot はトランザクションハッシュを記録しません。 |

Koinly は税務レポートの料金を、1 課税年度のトランザクション数で決めます。上限は 100、1,000、3,000、10,000 件です。[Koinly の税務プラン](https://support.koinly.io/en/articles/9856841-tax-plans) 収益の読み取り値はサービスごとにおよそ 1 日 1 回届くので、読み取り値 1 つにつき 1 行にすると、10 サービスで年に約 3,650 行になります。そのため、発生主義のファイルは、月、サービス、coin、kind の組み合わせごとに 1 行にしています。10 サービスで年に約 120 行です。各読み取り値は、CashPilot が月に合算する前に、それぞれの日の評価額を受け取ります。そのため、すべての読み取り値に評価額がある場合、その月の評価額の合計は CashPilot CSV と同じになります。その代わりに日付が変わります。Koinly からは、coin が月の最終日に届いたように見えます。受け取りをそれぞれの日ごとに申告しなければならない場合は、CashPilot CSV を使ってください。

発生主義のファイルには、終わった UTC の月が丸ごと含まれるだけなので、月の行は通常、インポートした後も変わりません。

- 期間は月の境目に合わせられます。開始はその月の 1 日まで戻り、終了はその月の最終日まで進みます。
- 今日の読み取り値はまだ変わるため、当月はその月が終わるまで含まれません。月が終わった後にもう一度エクスポートすると追加されます。
- 400 日後の削除でその月の読み取り値のどれかが消える可能性がある場合も、その月は含まれません。**Income for taxes** (税金用の収入)では、ダウンロードする前に、ファイルにどの月が含まれるかが表示されます。
- 後のエクスポートでは、各行の日付、coin、金額が同じになるので、Koinly は重複として飛ばします。[Koinly の重複検出](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) 空の Net Worth は、CashPilot がない価格を補ったときに、後から評価額が入ることがあります。Koinly は最初にインポートした行を残します。
- 終わった月でも変わることがあります。CashPilot Desktop をペアリングすると、それ以前の読み取り値が送られてきます。また、CashPilot がない価格を後から補うこともあります。クライアントをペアリングした後や、月の合計が Koinly と違う場合は、まず新しいエクスポートをダウンロードし、その月がまだ含まれていることを確認してください(保持期間を過ぎた古い月は含まれません)。そのうえで、新しいファイルをインポートする前に、Koinly でその月の CashPilot の行を完全に削除してください。通常の削除では行に取り消し線が付くだけです。その場合、Koinly は新しいファイルの同じ行を重複として飛ばし、その収入が欠けてしまいます。[Koinly: トランザクションの削除と完全な削除](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

期間に終わった月が 1 つもない場合、CashPilot はエクスポートを断り、その理由を表示します。

現金主義のファイルは、確認済みの支払い 1 件につき 1 行です。支払いは通常、読み取り値よりはるかに少ないので、現金主義ではトランザクション数が最も少なくなります。あなたの申告で認められる場合は、こちらを使ってください。

インポート済みの支払いを登録し直す際に、以前の Koinly の行が完全に削除済みなら、新しいエクスポートからその支払いを再インポートします。元の行が残っていれば、Description と Tag を含む行全体を比較します。一致する場合は元の行を残すか復元します。異なる場合は、修正後の支払いが新しいエクスポートに含まれていることを確認します。修正後の行をインポートする前に、Koinly で古い行を完全に削除します。評価額だけが変わった場合、通常の削除では修正後の行をインポートできないことがあります。

Koinly ファイルはそれぞれ 1 つの会計基準に従います。現金主義のファイルには支払いが、発生主義のファイルには収益が入ります。両方のファイルを同じ Koinly アカウントにインポートしないでください。複数のソースが同じプロバイダーのアカウントを読み取っている場合は、発生主義のファイルで収益が二重計上されていないか確認します。

現金主義のファイルをインポートする前に、Description 列のサービス ID を使い、Koinly がすでに同期しているウォレットへの支払いを探します。各支払いを別々の同期済み入金と照合します。UTC の日付と時刻、通貨、金額を確認します。一致が確かでない場合、Koinly で送金として表示される場合、または入金額が異なる場合は、CSV の行を残してインポート前に記録を照合し直します。

一致した支払いの CSV に Net Worth Amount が入っている場合は、その金額と通貨を同期済みの入金の評価額と比較します。評価額が異なるか未設定で、CSV の評価額を使いたい場合は、CSV の通貨で入金全体の評価額を入力します。[Koinly で評価額を設定する](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

一致した行を CSV から除く前に、Koinly で同期済みの入金にタグを付け、収入として表示されることを確認します。そのうえで、一致した行だけを CSV から除きます。支払いをすでに Koinly にインポートしている場合は、重複する CashPilot の行を Koinly で削除します。

Koinly は、PayPal への USD の支払いのような法定通貨の入金に対するタグを受け付けないことがあります。その場合、その行は収入として数えられません。Koinly の収入レポートを確認し、Koinly が法定通貨の収入を含めていない場合は、CashPilot CSV から取ってください。

ファイルは、カスタム CSV ファイルとして Koinly のウォレットにインポートします。まだ Koinly のアカウントがない場合は、CashPilot の[紹介リンク](https://koinly.io/?via=FFF185D5)から登録するか(あなたに費用はかかりません。有料プランでは、Koinly がこのプロジェクトに手数料を支払います)、直接 [koinly.io](https://koinly.io) にアクセスしてください。

## ほかのツールにインポートする { #import-into-another-tool }

インポートする前に、CSV をそのツールの形式に変換してください。まず、会計の基準に合った行を選びます。ツールがすでに同期しているウォレットの payout の行は飛ばしてください。

### rotki { #rotki }

次のヘッダーで Generic Events を使います。

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Type を Income に、Location を external に設定します。rotki は、それぞれの種類がイベントに当てはまる場合、Deposit、Withdrawal、Loss、Spend、Staking も受け付けます。coin を Currency に、amount を Amount に、service を Description に対応させます。rotki のアセット識別子が coin のコードと違う場合は、そちらを使ってください。date をミリ秒単位の UTC の Unix タイムスタンプに変換します。2 つの手数料の欄は空のままにします。[rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

**Format** (形式)で Koinly の形式を選んでください。[Koinly ファイル](#koinly-file)を参照してください。代わりに CashPilot CSV を手で対応させる場合は、Universal テンプレートの必須の列を使います。

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Date は UTC で YYYY-MM-DD HH:mm:ss の形式にします。Received Amount には amount を、Received Currency には coin を設定します。2 つの Sent の欄は空のままにします。値がわかっている場合は、local_value と local_currency を任意の Net Worth Amount と Net Worth Currency に対応させます。必要に応じて、Tag の列に mining または reward を使います。Description と TxHash は任意です。[Koinly Universal テンプレート](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

まだ Koinly のアカウントがない場合は、CashPilot の[紹介リンク](https://koinly.io/?via=FFF185D5)から登録するか(あなたに費用はかかりません。有料プランでは、Koinly がこのプロジェクトに手数料を支払います)、直接 [koinly.io](https://koinly.io) にアクセスしてください。

### CoinTracking { #cointracking }

収入の行を CoinTracking の通常の CSV 形式に変換します。Custom Importer は両側に取引の欄を必要としますが、収入の行には購入側しかありません。[CoinTracking Custom Importer の要件](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Type は場合に応じて Income または Mining に設定します。amount を Buy Amount に、coin を Buy Currency に、service を Comment に対応させます。Sell の欄は空のままにします。Date は DD.MM.YYYY HH:MM:SS の形式にします。エクスポートには UTC の日しかないので、時刻には 00:00:00 を使ってください。種類のラベルは、あなたのアカウントの言語のものを使います。[CoinTracking の通常の CSV 形式](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

まだ CoinTracking のアカウントがない場合は、この登録リンクですべての有料プランが 10% 割引になります:
https://cointracking.info?ref=G962413
これは紹介リンクです。CoinTracking は、あなたが支払う額の 20% を CashPilot プロジェクトに支払います。あなたの支払う額が増えることはありません。
