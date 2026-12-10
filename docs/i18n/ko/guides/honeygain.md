---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **카테고리:** 대역폭 공유 | **상태:** 활성
>
> **웹사이트:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

## 설명 { #description }

사용하지 않는 인터넷 대역폭을 공유해 패시브 인컴을 얻으세요. Honeygain은 웹 인텔리전스, 콘텐츠 전송, 시장 조사 트래픽을 사용자의 연결을 통해 라우팅합니다. 사용자가 1,200만 명이 넘고 100만 건이 넘는 지급을 완료한, 가장 오래되고 널리 자리 잡은 대역폭 공유 플랫폼 중 하나입니다.

## 수익 추정 { #earning-estimates }

| 지표 | 값 |
|--------|-------|
| 월 수익 범위 | $0 - $5 (추정) |
| 기준 | 기기 |
| 최소 지급액 | $20 |
| 지급 주기 | 요청 시 |
| 지급 방법 | Paypal, 암호화폐 |

> 위치에 따라 다릅니다. 미국/유럽 IP에서 더 많이 벌 수 있습니다. 계정당 최대 10대의 기기를 사용할 수 있습니다.

## 출금하기 { #cashing-out }

최소 출금액은 $20(20,000크레딧)입니다. 두 가지 방법이 있습니다. Tipalti를 통한 PayPal은 수수료가 약 15%이고, JumpTask 크레딧은 수수료 없이 JumpTask 지갑으로 지급됩니다. 출금을 요청하려면 이메일로 받은 6자리 코드가 필요합니다. 첫 PayPal 지급은 Tipalti가 이메일로 보낸 링크에서 가입할 때까지 "waiting for details"(세부 정보 대기 중) 상태로 남습니다. 그 링크는 한 번만 작동하므로, 휴대전화를 준비하고 한 번에 끝낼 수 있을 때 여세요. 비밀번호를 설정한 뒤 Tipalti는 SMS로 휴대전화 번호를 확인하게 하며(코드는 몇 분 안에 만료됨), 그다음 이름, 주소, 국가, 생년월일과 PayPal 주소를 묻습니다. Tipalti는 지급 건당 $2.02를 청구하므로, 1.9~3%의 통화 변환 수수료를 피하려면 USD를 선택하세요. 영업일 2일 이내에 지급됩니다. Tipalti에서 지급이 대기 중이더라도 요청하는 즉시 잔액이 계정에서 빠져나갑니다. 기기를 30일 동안 기억하는 옵션을 선택하지 않으면 이후 Tipalti에 로그인할 때마다 새 SMS 코드가 전송됩니다. 2026년 10월에는 Tipalti가 스페인의 수취인에게 세금 양식을 요구하지 않았습니다.

## 요구 사항 { #requirements }

| 요구 사항 | 값 |
|-------------|-------|
| 가정용 IP | 예 |
| IP당 기기 수 | 1 |
| 계정당 기기 수 | 10 |
| 최소 대역폭 | 없음 |
| GPU 필요 | 아니요 |
| 최소 스토리지 | 없음 |
| 지원 플랫폼 | Docker, Windows, Macos, Linux, Android |

## 설정 방법 { #setup-instructions }

### 1. 계정 만들기 { #1-create-an-account }

[Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)에서 가입하세요.

<small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

### 2. 자격 증명 얻기 { #2-get-your-credentials }

컨테이너는 dashboard.honeygain.com에서 사용하는 이메일과 비밀번호로 로그인합니다. CashPilotClub의 수익 수집기도 **Settings → Earnings collection** (설정 → 수익 수집)에서 같은 두 값을 사용합니다.

### 3. CashPilotClub으로 배포하기 { #3-deploy-with-cashpilot }

CashPilotClub 웹 UI에서 **Catalog** (카탈로그)를 열고 **Honeygain** 행의 **Add** (추가)를 클릭하거나, 상단 표시줄의 **+ Add service** (+ 서비스 추가)를 클릭해 그곳에서 선택하세요. 이메일과 비밀번호를 입력한 다음 **Deploy Honeygain** (Honeygain 배포)를 클릭하세요.

## 사본 하나에 작업 할당이 멈출 때 { #when-one-copy-stops-getting-work }

다른 사본은 계속 작동하는데 Honeygain 사본 하나가 연결된 채로 며칠 동안 트래픽을 거의 받지 못할 수 있습니다. 해당 컨테이너는 실행되고 로그도 정상으로 보이며, 다른 사본 덕분에 잔액도 계속 늘어나므로 다른 곳에는 문제가 나타나지 않습니다.

사본을 둘 이상 실행하면 CashPilotClub이 각 사본이 보내는 트래픽을 비교합니다. 한 사본이 보내는 트래픽이 12시간 연속으로 다른 사본들의 중앙값의 5% 미만이면 CashPilotClub이 알림 벨과 알림으로 알려 줍니다. 그 모든 시간 각각에서 중앙값도 시간당 최소 10 MB여야 하므로, 모든 사본이 조용한 시간에는 알림이 울리지 않습니다. 해당 사본이 다시 트래픽을 전송하면 알림이 해제됩니다. CashPilotClub이 사본을 자동으로 재시작하지는 않습니다. 로그를 살펴보고, 정체가 계속되면 대시보드에서 재시작하세요.

## Docker 구성 { #docker-configuration }

- **이미지:** `honeygain/honeygain`
- **플랫폼:** linux/amd64, linux/arm64, linux/arm/v7

### 환경 변수 { #environment-variables }

| 변수 | 레이블 | 필수 | 비밀 값 | 설명 |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | 예 | 아니요 | Honeygain 계정 이메일 |
| `HONEYGAIN_PASSWORD` | Password | 예 | 예 | Honeygain 계정 비밀번호 |
| `HONEYGAIN_DEVICE_NAME` | Device name | 아니요 | 아니요 | Honeygain 대시보드에 표시되는 이름(기본값: `cashpilot-{hostname}`) |
