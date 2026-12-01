---
source_hash: 8dce62a2140c
---
# 세금 신고용 소득 내보내기 { #income-export-for-taxes }

**Payouts** (지급)을 열고 **Income for taxes** (세금 신고용 소득)를 찾은 다음, 기간, 통화, 형식을 선택하십시오. **This year** (올해)는 오늘까지이고, **Last year** (작년)는 직전 역년 전체입니다. 날짜를 비워 두면 오늘까지 남아 있는 기록 전체를 내보냅니다. CashPilot은 UTC 날짜를 사용하며 기간의 시작일과 종료일을 모두 포함합니다.

**Format** (형식)에는 세 가지 선택지가 있습니다:

- **CashPilot CSV (all rows)** (CashPilot CSV(모든 행)). 모든 earned, accrued, payout 행이 아래 열과 함께 들어 있습니다.
- **Koinly universal: payouts (cash basis)** (Koinly 유니버설: 지급(현금주의)). Koinly가 그대로 가져오는 파일입니다. 확인된 지급마다 한 행이 있습니다. [Koinly 파일](#koinly-file)을 참조하십시오.
- **Koinly universal: earnings (accrual basis)** (Koinly 유니버설: 수익(발생주의)). 같은 Koinly 형식이지만, 적립 소득과 발생 소득을 완료된 UTC 월별로 합산합니다.

이 내보내기는 세무 조언이 아닙니다. CashPilot이 확인한 내용을 기록할 뿐입니다. 무엇을 언제 신고해야 하는지는 신고하는 곳의 세법이 정합니다.

CashPilot은 수익 측정값을 기록한 지 400일이 지나면 삭제합니다. 다음 증가분을 측정할 수 있도록, 서비스별로 그보다 오래된 측정값 중 마지막 것은 남겨 둡니다. CSV는 남아 있는 기록을 사용하므로, 지난 연도에는 그해의 적립 소득이나 발생 소득 중 일부만 들어 있을 수 있습니다.

## 연간 리마인더 { #the-yearly-reminder }

12월 1일부터 1월 31일까지 CashPilot은 소유자에게 내보내기 파일을 다운로드하라고 알립니다. 알림은 대시보드 벨에 표시되며, 내보내기와 이 페이지로 가는 링크가 함께 제공됩니다. 알림 채널로는 12월과 1월에 각각 한 번, **설정** > **알림**에서 설정한 방해 금지 시간을 피해 전송됩니다. 기본 방해 금지 시간은 21:00부터 다음 날 09:00까지입니다. 해당 연도에 0보다 큰 기록이나 확정된 지급이 있을 때만 알림이 표시됩니다.

- **12월에는** 한 해가 곧 마감된다고 알려 줍니다. 대부분의 국가는 역년을 기준으로 과세하며, 스페인도 그중 하나입니다.
- **1월에는** 한 해가 완결된 상태입니다. 1월은 그해 전체 기록이 아직 남아 있는 마지막 달이기도 합니다. 측정값은 400일이 지나면 삭제되므로, 2월 초부터 그해 첫날들의 기록이 사라지기 시작합니다. 신고는 그보다 늦은 경우가 많으므로(예: 스페인은 4월~6월), 1월에 그해를 내려받아 파일을 보관하십시오.

12월에 **Dismiss** (닫기)를 누르면 1월 1일까지 숨겨지며, 1월 1일에 완결된 한 해에 대해 한 번 더 표시됩니다. 1월에 **Dismiss** (닫기)를 누르면 다음 12월까지 숨겨집니다.

## 회계 기준 선택하기 { #choose-an-accounting-basis }

- **현금주의.** payout 행을 사용하십시오. 이 행은 서비스가 지급한 돈을 기록합니다. CashPilot은 확인된 지급만 포함합니다.
- **발생주의.** earned 행과 accrued 행을 사용하십시오. earned 행은 서비스 약관에 따라 인출할 수 있는 적립액을 보여 줍니다. accrued 행은 풀이 끝내 지급하지 않을 수도 있는 미지급 풀 적립액을 보여 줍니다.

같은 소득에는 한 가지 기준만 사용하십시오. earned 행과 accrued 행에 payout 행을 더하면 같은 돈을 두 번 셀 수 있습니다. 신고에 어느 기준이 적용되는지 확인하십시오.

## CSV 열 { #csv-columns }

| 열 | 의미 |
|---|---|
| date | 나중 측정값 또는 지급의 UTC 날짜. 지급은 직접 입력한 날짜나 CashPilot이 지급을 감지한 날을 사용합니다. |
| period_start | 이 서비스와 출처의 이전 측정값의 UTC 날짜. 지급에서는 비어 있습니다. 측정값 사이에 간격이 있으면 금액이 그 간격 전체를 포함한다는 뜻입니다. |
| kind | earned, accrued 또는 payout. |
| service | CashPilot 서비스 ID. |
| coin | CashPilot이 기록한 통화 또는 토큰 코드. |
| amount | 그 통화 또는 토큰으로 된 금액. |
| usd_rate | coin 1단위당 미국 달러 수. |
| usd_value | 미국 달러로 평가한 금액. |
| local_currency | 내보내기에 선택한 법정 화폐. |
| local_rate | 미국 달러 1달러당 선택한 통화의 단위 수. |
| local_value | 선택한 통화로 평가한 금액. |
| method | 기록된 경우 지급 방법. |

평가액이 비어 있으면 환율을 구할 수 없었다는 뜻입니다. 원래 통화 금액은 그대로 있습니다. CashPilot은 수익 측정값에서 Grass 포인트 같은 내부 포인트를 건너뜁니다. 출처별 첫 측정값은 기초 잔액이 됩니다. 이후 행은 증가분을 기록하므로, CSV는 선택한 기간의 가장 오래된 측정값 이후부터 시작할 수 있습니다.

둘 이상의 출처가 같은 계정을 읽으면 CSV가 그 소득을 여러 번 셀 수 있습니다.

USD 환율은 나중 측정값이나 지급 기록에서 가져옵니다. CashPilot이 측정값의 가격을 소급해 채울 때는 그날 00:00 UTC의 CoinGecko 가격을 사용합니다. USD를 선택한 통화로 환산할 때 CashPilot은 행의 날짜 당일 또는 그 이전의 가장 최근 ECB 기준 환율을 사용합니다. 이는 주말, 공휴일, 그리고 ECB가 아직 환율을 발표하지 않은 날에도 적용됩니다. [Frankfurter 일별 환율](https://frankfurter.dev/v1/)

Frankfurter는 내보내기에 사용할 수 있는 다음 통화를 제공합니다. [지원 통화](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR, ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD, ZAR.

사용하는 통화가 이 목록에 없거나 Frankfurter를 사용할 수 없으면 USD를 선택하십시오.

## Koinly 파일 { #koinly-file }

두 Koinly 형식은 Koinly의 Universal 템플릿을 사용합니다. Koinly는 열을 이름으로 읽습니다. [Koinly Universal 템플릿](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

예시의 금액은 지어낸 것입니다.

| 열 | CashPilot이 쓰는 내용 |
|---|---|
| Date | YYYY-MM-DD HH:mm:ss 형식의 UTC 시각. 지급은 기록된 시각을 유지합니다. 직접 입력한 지급은 12:00:00으로 표시됩니다. 월별 수익 행은 해당 월의 마지막 날 00:00:00을 사용합니다. |
| Sent Amount, Sent Currency | 비어 있음. 소득은 입금이므로 Received 쪽만 채워집니다. |
| Received Amount, Received Currency | 금액, 그리고 CashPilot이 기록한 코인. |
| Fee Amount, Fee Currency | 비어 있음. CashPilot은 수수료를 기록하지 않습니다. |
| Net Worth Amount, Net Worth Currency | 선택한 통화로 된 가치. 그 환율이 없으면 가치는 USD로 표시됩니다. 코인에 가격이 없었으면 둘 다 비어 있으며, 이 경우 Koinly가 자체 가격을 사용합니다. 월별 행은 그 안의 모든 측정값이 같은 통화로 된 가치를 가질 때만 가치가 있습니다. |
| Tag | 채굴 서비스에는 mining, DePIN 서비스에는 reward, 대역폭·스토리지·컴퓨팅 서비스에는 other income. Koinly는 세 가지 모두를 소득으로 계산합니다. |
| Description | CashPilot, 서비스 ID, 그리고 지급 방법 또는 그 행이 다루는 월(첫날부터 마지막 날까지). |
| TxHash | 비어 있음. CashPilot은 트랜잭션 해시를 기록하지 않습니다. |

Koinly는 세금 보고서 가격을 과세 연도의 거래 수에 따라 매깁니다: 최대 100, 1,000, 3,000 또는 10,000건. [Koinly 세금 요금제](https://support.koinly.io/en/articles/9856841-tax-plans) 수익 측정값은 서비스마다 하루에 약 한 번 들어오므로, 측정값마다 한 행을 쓰면 서비스 10개에 연간 약 3,650행이 됩니다. 이 때문에 발생주의 파일은 월, 서비스, 코인, 종류마다 한 행을 둡니다: 서비스 10개에 연간 약 120행입니다. 각 측정값은 CashPilot이 월에 합산하기 전에 자기 날짜의 가치를 받습니다. 따라서 모든 측정값에 가치가 있으면 그 월의 총 가치는 CashPilot CSV와 같습니다. 대가는 날짜입니다: Koinly는 코인이 그 월의 마지막 날에 들어온 것으로 봅니다. 받은 금액을 각각 받은 날짜에 신고해야 한다면 CashPilot CSV를 사용하십시오.

발생주의 파일에는 완료된 UTC 월 전체만 들어 있으므로, 월 행은 가져온 뒤에도 보통 바뀌지 않습니다:

- 기간은 월 경계에 맞춰집니다. 시작일은 그 달의 1일로 당겨지고, 종료일은 그 달의 마지막 날로 늦춰집니다.
- 현재 월은 끝날 때까지 제외됩니다. 오늘의 측정값이 아직 바뀌기 때문입니다. 월이 끝난 뒤 다시 내보내면 그 월이 추가됩니다.
- 400일 삭제로 측정값 중 하나가 제거될 수 있는 월도 제외됩니다. **Income for taxes** (세금 신고용 소득)는 내려받기 전에 파일에 어떤 월이 들어 있는지 보여 줍니다.
- 나중에 내보낸 파일도 각 행의 날짜, 코인, 금액을 그대로 반복하므로, Koinly는 그 행을 중복으로 건너뜁니다. [Koinly 중복 감지](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) 비어 있던 Net Worth는 CashPilot이 누락된 가격을 채우면 나중에 값이 생길 수 있습니다. Koinly는 먼저 가져온 행을 유지합니다.
- 완료된 월도 바뀔 수 있습니다. CashPilot Desktop을 페어링하면 Desktop이 이전 측정값을 보내고, CashPilot이 누락된 가격을 나중에 채울 수 있습니다. 클라이언트를 페어링한 뒤나 어떤 월의 합계가 Koinly와 다를 때는, 먼저 새 내보내기를 내려받아 그 월이 아직 들어 있는지 확인하십시오(보존 기간이 지난 오래된 월은 제외됩니다). 그런 다음 새 파일을 가져오기 전에 Koinly에서 그 월의 CashPilot 행을 영구 삭제하십시오. 일반 삭제는 행에 취소선만 긋습니다. 그러면 Koinly가 새 파일의 같은 행을 중복으로 건너뛰어 그 소득이 빠집니다. [Koinly: 거래 삭제 및 영구 삭제](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

기간에 완료된 월이 없으면 CashPilot은 내보내기를 거부하고 이유를 알려 줍니다.

현금주의 파일에는 확인된 지급마다 한 행이 있습니다. 지급은 보통 측정값보다 훨씬 적으므로, 현금주의를 쓰면 거래 수가 가장 적습니다. 신고에서 허용된다면 이 기준을 사용하십시오.

이미 가져온 지급을 다시 등록할 때 Koinly에서 기존 행이 영구 삭제되었다면 새 내보내기 파일에서 해당 지급을 다시 가져오세요. 기존 행이 남아 있다면 Description과 Tag를 포함해 두 행 전체를 비교하세요. 두 행이 같으면 원래 행을 유지하거나 복원하세요. 다른 점이 있으면 새 내보내기 파일에 수정된 지급이 있는지 확인하세요. 그런 다음 수정된 행을 가져오기 전에 Koinly에서 이전 행을 영구 삭제하세요. 평가액만 바뀐 경우 일반 삭제로는 수정된 행을 가져오지 못할 수 있습니다.

각 Koinly 파일은 하나의 회계 기준을 따릅니다. 현금주의 파일에는 지급 내역이, 발생주의 파일에는 수익이 들어 있습니다. 두 파일을 같은 Koinly 계정에 모두 가져오지 마세요. 여러 소스가 같은 서비스 제공업체의 계정을 읽는다면 발생주의 파일에서 수익을 두 번 집계했는지 확인하세요.

현금주의 파일을 가져오기 전에 Description 열의 서비스 ID를 사용해 Koinly가 이미 동기화하는 지갑으로 들어온 지급을 찾으세요. 각 지급을 서로 다른 동기화된 입금과 대조하세요. UTC 날짜와 시간, 코인, 금액을 확인하세요. 일치 여부가 확실하지 않거나 Koinly에서 이체로 표시되거나 입금액이 다르면 CSV 행을 남겨 두고 가져오기 전에 기록을 다시 대조하세요.

일치하는 지급의 CSV에 Net Worth Amount가 있으면 해당 금액과 통화를 동기화된 입금의 평가액과 비교하세요. 평가액이 다르거나 비어 있고 CSV의 평가액을 사용하려면 CSV에 표시된 통화로 입금 전체의 평가액을 입력하세요. [Koinly에서 평가액 설정하기](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

일치하는 행을 CSV에서 제거하기 전에 Koinly에서 동기화된 입금에 태그를 붙이고 수익으로 표시되는지 확인하세요. 그런 다음 일치하는 행만 CSV에서 제거하세요. 해당 지급을 이미 Koinly로 가져왔다면 중복된 CashPilot 행을 Koinly에서 삭제하세요.

Koinly는 PayPal로 받은 USD 지급 같은 법정 화폐 입금에 대해 태그를 거부할 수 있습니다. 그러면 그 행을 소득으로 계산하지 않습니다. Koinly의 소득 보고서를 확인하고, Koinly가 법정 화폐 소득을 빠뜨리면 그 소득은 CashPilot CSV에서 가져오십시오.

파일을 Koinly 지갑에 사용자 지정 CSV 파일로 가져오십시오. 아직 Koinly 계정이 없습니까? CashPilot [추천 링크](https://koinly.io/?via=FFF185D5)를 통해 가입할 수 있습니다(사용자에게는 비용이 들지 않으며, 유료 요금제에 대해 Koinly가 프로젝트에 수수료를 지급합니다). 또는 [koinly.io](https://koinly.io)로 바로 이동할 수도 있습니다.

## 다른 도구로 가져오기 { #import-into-another-tool }

가져오기 전에 CSV를 해당 도구의 형식으로 변환하십시오. 먼저 회계 기준에 맞는 행을 고르십시오. 도구가 이미 동기화하는 지갑의 payout 행은 건너뛰십시오.

### rotki { #rotki }

다음 헤더로 Generic Events를 사용하십시오.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Type은 Income으로, Location은 external로 설정하십시오. rotki는 이벤트를 설명하는 데 맞는 경우 Deposit, Withdrawal, Loss, Spend, Staking도 받아들입니다. coin은 Currency에, amount는 Amount에, service는 Description에 대응시키십시오. coin 코드와 다른 경우 rotki의 자산 식별자를 사용하십시오. date는 밀리초 단위의 UTC Unix 타임스탬프로 변환하십시오. 두 수수료 필드는 비워 두십시오. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

**Format** (형식)에서 Koinly 형식을 선택하십시오. [Koinly 파일](#koinly-file)을 참조하십시오. 대신 CashPilot CSV를 직접 대응시키려면 Universal 템플릿의 필수 열을 사용하십시오.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Date는 UTC 기준 YYYY-MM-DD HH:mm:ss 형식으로 쓰십시오. Received Amount는 amount에서, Received Currency는 coin에서 설정하십시오. 두 Sent 필드는 비워 두십시오. 값을 아는 경우 local_value와 local_currency를 선택 열인 Net Worth Amount와 Net Worth Currency에 대응시키십시오. 적절한 경우 Tag 열에 mining 또는 reward를 사용하십시오. Description과 TxHash는 선택 사항입니다. [Koinly Universal 템플릿](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

아직 Koinly 계정이 없습니까? CashPilot [추천 링크](https://koinly.io/?via=FFF185D5)를 통해 가입할 수 있습니다(사용자에게는 비용이 들지 않으며, 유료 요금제에 대해 Koinly가 프로젝트에 수수료를 지급합니다). 또는 [koinly.io](https://koinly.io)로 바로 이동할 수도 있습니다.

### CoinTracking { #cointracking }

소득 행을 CoinTracking의 일반 CSV 형식으로 변환하십시오. Custom Importer는 양쪽 모두에 거래 필드를 요구하는데, 소득 행에는 매수 쪽만 있습니다. [CoinTracking Custom Importer 요구 사항](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Type은 상황에 맞게 Income 또는 Mining으로 설정하십시오. amount는 Buy Amount에, coin은 Buy Currency에, service는 Comment에 대응시키십시오. Sell 필드는 비워 두십시오. Date는 DD.MM.YYYY HH:MM:SS 형식으로 쓰십시오. 내보내기는 UTC 날짜만 제공하므로 시간에는 00:00:00을 사용하십시오. 계정 언어에 맞는 유형 레이블을 사용하십시오. [CoinTracking 일반 CSV 형식](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

아직 CoinTracking 계정이 없습니까? 이 가입 링크를 쓰면 모든 유료 요금제가 10% 할인됩니다: https://cointracking.info?ref=G962413 이 링크는 추천 링크입니다. CoinTracking은 사용자가 지불하는 금액의 20%를 CashPilot 프로젝트에 지급하며, 사용자가 더 많이 내지는 않습니다.
