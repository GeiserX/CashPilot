---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **카테고리:** 대역폭 공유 | **상태:** 활성
>
> **웹사이트:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

## 설명 { #description }

Earn.fm은 인터넷 대역폭을 공유하면 지급하는 서비스입니다. 대시보드의 UUID API 키로 인증합니다. 배포가 간단한 가벼운 Docker 이미지입니다.

## 수익 추정 { #earning-estimates }

| 지표 | 값 |
|--------|-------|
| 월 수익 범위 | $0 - $3 (추정) |
| 기준 | 기기 |
| 최소 지급액 | $15 |
| 지급 주기 | 요청 시 |
| 지급 방법 | 암호화폐, Paypal, 기프트 카드, 은행 |

> 비교적 새로운 플랫폼입니다. 수익은 위치와 사용 가능한 대역폭에 따라 달라집니다.

## 출금하기 { #cashing-out }

최소 출금액은 $15입니다. 지급 방법은 BEP20 또는 Polygon 네트워크의 USDT(수수료 $1), TRC20(수수료 $3), PayPal, $15부터 가능한 Amazon 또는 Starbucks 기프트 카드, 송금 수수료를 차감하고 $1,000부터 가능한 은행 송금입니다. 첫 지급 전에 지급 영수증에 사용할 청구 프로필(법적 이름과 주소)을 작성합니다.

## 요구 사항 { #requirements }

| 요구 사항 | 값 |
|-------------|-------|
| 가정용 IP | 권장. VPS/데이터 센터도 허용 |
| IP당 기기 수 | 1 |
| 최소 대역폭 | 없음 |
| GPU 필요 | 아니요 |
| 최소 스토리지 | 없음 |
| 지원 플랫폼 | Docker, Linux |

## 설정 방법 { #setup-instructions }

### 1. 계정 만들기 { #1-create-an-account }

[Earn.fm](https://earn.fm/ref/GEISYB91)에서 가입하세요.

<small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

### 2. API 키 얻기 { #2-get-your-api-key }

가입한 후 [app.earn.fm](https://app.earn.fm) > Account Settings로 이동해 UUID API 키를 복사하세요.

### 3. CashPilotClub으로 배포하기 { #3-deploy-with-cashpilot }

CashPilotClub 웹 UI에서 **Catalog** (카탈로그)를 열고 **Earn.fm** 행의 **Add** (추가)를 클릭하거나, 상단 표시줄의 **+ Add service** (+ 서비스 추가)를 클릭해 그곳에서 선택하세요. API 키를 붙여 넣고 **Deploy Earn.fm** (Earn.fm 배포)를 클릭하세요.

API 키는 클라이언트를 실행하는 데만 사용됩니다. CashPilotClub 대시보드에서 잔액을 보려면 **Settings → Earnings collection** (설정 → 수익 수집)에 Earn.fm 이메일과 비밀번호를 추가하세요.

## 플릿 운영자(Fleetshare) { #fleet-operators-fleetshare }

Earn.fm은 더 큰 규모의 플릿을 위해 **Fleetshare**라는 공급자 등급도 제공합니다. Fleetshare는 CashPilotClub 카탈로그 서비스로 등록되어 있지 않습니다. 팀의 직접 승인, 온라인 KYC, 서명한 공급자 계약이 필요하고, 컨테이너 이미지가 호스트 네트워킹을 사용하며 Watchtower를 가져오므로 CashPilotClub의 네트워크 격리 및 이미지 고정 기본값과 충돌하기 때문입니다. 자격을 갖춘 플릿을 직접 운영한다면 [Fleetshare 사전 요구 사항](https://docs.fleetshare.ch/get-started/prerequisits/)을 참고하세요.

## Docker 구성 { #docker-configuration }

- **이미지:** `earnfm/earnfm-client`
- **플랫폼:** linux/amd64, linux/arm64, linux/arm/v7

### 환경 변수 { #environment-variables }

| 변수 | 레이블 | 필수 | 비밀 값 | 설명 |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | 예 | 예 | app.earn.fm > Account Settings의 UUID API 키 |
