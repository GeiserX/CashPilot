---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **카테고리:** 대역폭 공유 | **상태:** 활성
>
> **웹사이트:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

## 설명 { #description }

Repocket은 사용하지 않는 인터넷 대역폭을 공유해 패시브 인컴을 얻게 해 주는 서비스입니다. 가정용 IP에서 가장 많이 벌 수 있으며, VPS/데이터 센터 IP도 더 낮은 요율로 허용됩니다. Docker 컨테이너는 계정 이메일과 Repocket 대시보드의 API 키로 인증하며, 비밀번호는 사용하지 않습니다.

## 수익 추정 { #earning-estimates }

| 지표 | 값 |
|--------|-------|
| 월 수익 범위 | $0 - $4 (추정) |
| 기준 | 기기 |
| 최소 지급액 | $4(첫 지급 후에는 $2) |
| 지급 주기 | 요청 시 |
| 지급 방법 | 기프트 카드(Tremendous), 암호화폐(Polygon 네트워크의 USDT) |

> 가정용 IP에서 더 많이 벌 수 있습니다. VPS/데이터 센터 IP도 허용되지만 요율이 더 낮습니다.

## 출금하기 { #cashing-out }

Repocket은 계정별로 최소 금액을 설정합니다. 2026년 10월 기준으로 첫 지급 전에는 $4, 이후에는 $2로, 예전에 광고하던 $20보다 훨씬 낮습니다. 지급 방법은 Tremendous(이메일로 수령) 또는 Polygon 네트워크의 USDT입니다. 각 요청은 2시간 이내에 이메일로 받은 링크에서 확인해야 하며, 한 번에 하나의 요청만 대기 상태로 둘 수 있습니다. 2026년 10월에는 Repocket이 Tremendous 요청을 "Please, message support"(지원팀에 메시지를 보내 주세요)라는 메시지와 함께 거부했지만, Polygon 네트워크의 USDT는 처리되었습니다.

## 요구 사항 { #requirements }

| 요구 사항 | 값 |
|-------------|-------|
| 가정용 IP | 예 |
| 계정당 기기 수 | Repocket이 제한을 둘 수 있습니다. 약관에는 고정된 상한이 없습니다. |
| 최소 대역폭 | 없음 |
| GPU 필요 | 아니요 |
| 최소 스토리지 | 없음 |
| 지원 플랫폼 | Docker, Windows, Macos, Linux, Android |

## 설정 방법 { #setup-instructions }

### 1. 계정 만들기 { #1-create-an-account }

[Repocket](https://link.repocket.com/b1zM)에서 가입하세요.

<small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

### 2. API 키 얻기 { #2-get-your-api-key }

로그인하고 [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet)을 여세요. **Use this API key with Docker** (Docker에서 이 API 키 사용) 아래에 표시된 **API key** (API 키)를 복사하세요. Docker 컨테이너는 계정 비밀번호가 아니라 이 API 키로 인증합니다.

### 3. CashPilotClub으로 배포하기 { #3-deploy-with-cashpilot }

CashPilotClub 웹 UI에서 **Catalog** (카탈로그)를 열고 **Repocket** 행의 **Add** (추가)를 클릭하거나, 상단 표시줄의 **+ Add service** (+ 서비스 추가)를 클릭해 그곳에서 선택하세요. 계정 이메일과 API 키를 입력한 다음 **Deploy Repocket** (Repocket 배포)를 클릭하세요. 키는 버전 4 UUID로, 16진수 8자, 4자 그룹 세 개, 12자가 하이픈으로 구분된 형식입니다. CashPilotClub은 워커에 연결하기 전에 다른 형식을 거부하므로, 실수로 비밀번호를 붙여 넣어도 컨테이너에 전달되지 않습니다. **Settings → Earnings collection** (설정 → 수익 수집)의 수익 수집기는 계정 이메일과 비밀번호로 로그인하는 별도 설정이며 컨테이너를 구성하지는 않습니다.

### 계속 재시작되는 컨테이너 복구하기 { #recover-a-container-that-keeps-restarting }

`RP_API_KEY`에 비밀번호나 다른 잘못된 값을 넣어 시작한 Repocket 컨테이너는 403 `Access denined.` 오류(철자도 Repocket의 원문 그대로임)를 기록하고 종료되며, Docker가 이를 재시작합니다. CashPilotClub 이미지를 바꾸거나 컨테이너를 재시작해도 환경은 바뀌지 않으므로, 새 컨테이너를 만드는 것만이 해결 방법입니다.

1. 대시보드에서 Repocket을 열고 **Remove** (제거)를 클릭하세요. 아무것도 잃지 않습니다. Repocket이 잔액과 기기를 자체 서버에 보관합니다.
2. Repocket을 다시 배포하고 [Bandwidth sharing 페이지](https://app.repocket.com/dashboard/share-internet)의 API 키를 입력하세요. 이제 CashPilotClub이 기록된 이전 값을 거부하므로 재배포로 그 값이 되돌아오지 않습니다.
3. 1분 후 컨테이너의 로그와 재시작 횟수를 확인해 연결되는지 확인하세요.

## Docker 구성 { #docker-configuration }

- **이미지:** `repocket/repocket`
- **플랫폼:** linux/amd64, linux/arm64

### 환경 변수 { #environment-variables }

| 변수 | 레이블 | 필수 | 비밀 값 | 설명 |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | 예 | 아니요 | Repocket 계정 이메일 |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | 예 | 예 | 대시보드의 Bandwidth sharing 페이지에 있는 Repocket API 키(계정 비밀번호 아님) |
