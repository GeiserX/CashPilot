---
source_hash: 83dc46050e22
---
# ProxyLite { #proxylite }

> **카테고리:** 대역폭 공유 | **상태:** 활성
>
> **웹사이트:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

## 설명 { #description }

ProxyLite는 검증된 조직과 대역폭을 공유해 인터넷 트래픽으로 수익을 얻게 해 주는 서비스입니다. 가정용 연결과 VPS/데이터 센터 연결 모두에서 작동합니다. 대시보드의 사용자 ID만 있으면 되는 간단한 설정입니다.

## 수익 추정 { #earning-estimates }

| 지표 | 값 |
|--------|-------|
| 최소 지급액 | 1,000코인(10 RUB); 벨라루스 카드 30,000코인(300 RUB) |
| 지급 주기 | 요청 시 |
| 지급 방법 | Sberbank, 휴대폰 충전 (러시아 및 일부 CIS 국가), YooMoney, Visa/Mastercard/Belcard (BY) |

> 배포 전에 출금 옵션을 확인하세요. 당사 계정(2026-12-31 확인, 100코인 = 1 RUB)에는 네 가지 옵션만 표시되었습니다: Sberbank(최소 1,000코인 / 10 RUB, 수수료 0%, 러시아 연방 시민 전용), 러시아·벨라루스·카자흐스탄 및 일부 CIS 국가 휴대폰 충전(최소 1,000코인 / 10 RUB, 일부 CIS 국가는 3,000코인 / 30 RUB, 수수료 0%), YooMoney(최소 1,000코인 / 10 RUB, 수수료 0%, 모든 국가 시민 이용 가능), 벨라루스 Visa/MasterCard/Belcard 카드(최소 30,000코인 / 300 RUB, 수수료 0%, BNB·BSB 외 은행은 1.5 BYN, BYN으로 환전). ProxyLite 공개 홈페이지에는 여전히 PayPal, 암호화폐(Bitcoin), Payeer가 표시되고 FAQ에는 QIWI가 언급되어 있지만 당사 계정에는 어느 것도 나타나지 않았습니다.

> 가정용 IP에서 더 많이 벌 수 있습니다. VPS/데이터 센터 연결도 더 낮은 요율로 허용됩니다.

## 요구 사항 { #requirements }

| 요구 사항 | 값 |
|-------------|-------|
| 가정용 IP | 아니요 |
| 최소 대역폭 | 없음 |
| GPU 필요 | 아니요 |
| 최소 스토리지 | 없음 |
| 지원 플랫폼 | Docker, Windows, Linux |

## 설정 방법 { #setup-instructions }

### 1. 계정 만들기 { #1-create-an-account }

[ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)에서 가입하세요. 앱을 설치하기 전에 링크를 연 다음 같은 브라우저 창의 사이트에서 Google 또는 VK로 로그인해야 추천이 유지됩니다.

<small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

### 2. 자격 증명 얻기 { #2-get-your-credentials }

1단계에서 가입한 후 ProxyLite 대시보드에서 User ID를 확인할 수 있습니다. 숫자로 된 ID입니다(예: `521465`).

### 3. CashPilotClub으로 배포하기 { #3-deploy-with-cashpilotclub }

CashPilotClub 웹 UI에서 **Catalog** (카탈로그)를 열고 **ProxyLite** 행의 **Add** (추가)를 클릭하거나, 상단 표시줄의 **+ Add service** (+ 서비스 추가)를 클릭해 그곳에서 선택하세요. User ID를 붙여 넣은 다음 **Deploy ProxyLite** (ProxyLite 배포)를 클릭하세요.

## Docker 구성 { #docker-configuration }

- **이미지:** `proxylite/proxyservice`
- **플랫폼:** linux/amd64

### 환경 변수 { #environment-variables }

| 변수 | 레이블 | 필수 | 비밀 값 | 설명 |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | 예 | 아니요 | ProxyLite 계정 ID(가입 후 ProxyLite 대시보드에 표시) |
