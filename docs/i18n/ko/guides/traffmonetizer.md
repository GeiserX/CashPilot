---
source_hash: d1a9cc40119b
---
# Traffmonetizer { #traffmonetizer }

> **카테고리:** 대역폭 공유 | **상태:** 활성
>
> **웹사이트:** [traffmonetizer.io](https://traffmonetizer.io/?aff=2111758)
>
> <small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

## 설명 { #description }

Traffmonetizer는 검증된 기업과 대역폭을 공유해 인터넷 트래픽으로 수익을 얻게 해 주는 서비스입니다. 이 서비스의 [약관](https://traffmonetizer.io/terms-of-service)은 가정용 IP만 허용하고 서버, VPN, 프록시를 금지하므로 VPS에서 실행해서는 안 됩니다. 명령줄 인수로 전달하는 간단한 토큰 기반 인증을 사용합니다. Raspberry Pi와 유사한 기기를 위한 ARM 아키텍처를 지원합니다.

## 수익 추정 { #earning-estimates }

| 지표 | 값 |
|--------|-------|
| 월 수익 범위 | $0 - $4 (추정) |
| 기준 | 기기 |
| 최소 지급액 | $10 |
| 지급 주기 | 요청 시 |
| 지급 방법 | 암호화폐, 은행 |

> 미국/유럽 지역에서 더 많이 벌 수 있습니다. 실행하는 각 가정용 연결마다 별도의 가정용 IP가 추가됩니다. 약관은 VPN과 프록시를 금지하므로 프록시로 IP를 늘릴 수는 없습니다.

> **공인 IP 하나는 트래픽을 공유합니다.** 여러 기기가 같은 가정용 IP를 사용하면 Traffmonetizer가 그 사이에서 트래픽을 나눕니다. 해당 연결에 기기를 추가해도 총수익은 늘어나지 않습니다.

## 출금하기 { #cashing-out }

최소 출금액은 $10입니다. PayPal은 더 이상 제공되지 않습니다. 먼저 프로필에 지급 방법을 하나 저장하세요. Solana 또는 TON 네트워크의 USDT(수수료 최저), Arbitrum(낮은 수수료) 또는 Tron TRC20(높은 네트워크 수수료), $1,000부터 가능한 은행 송금 중에서 고를 수 있습니다. 처음 저장한 주소는 즉시 적용되며, 나중에 변경하려면 이메일 확인이 필요합니다. 첫 출금 전에 대시보드에서 메신저 연락처(WhatsApp, Telegram 또는 Skype)를 요구할 수 있습니다. 출금 요청은 정수 달러 단위로 지급되며 센트는 잔액에 남습니다.

## traffmonetizer.io로 도메인 이전(2026년 11월) { #domain-move-to-traffmonetizerio-november-2026 }

2026년 11월 2일에 등록 대행업체가 도메인을 보류 상태로 전환하면서 traffmonetizer.com의 이름 확인이 중단되었습니다. Traffmonetizer는 웹사이트, 대시보드, API를 traffmonetizer.io로 옮겼고, 11월 3일에 이메일로 이를 공지했으며, 같은 날 새 `traffmonetizer/cli_v2` 이미지를 게시했습니다. 이전 이미지를 쓰는 컨테이너는 계속 `Status: [any ip] - disconnected`를 기록하고 수익을 전혀 얻지 못합니다.

이전 전에 Traffmonetizer를 실행했다면:

1. **VPS와 서버에서 컨테이너를 제거하세요.** Traffmonetizer를 VPS나 서버에서 실행하지 마세요. 이미 실행 중이라면 CashPilotClub에서 컨테이너를 제거하세요.
2. **가정용 워커에만 재배포하세요.** 가정용 IP가 있는 각 워커에서 CashPilotClub의 Traffmonetizer 행을 열고, 아무것도 바꾸지 않은 채 다시 배포하세요. 배포 시 새 이미지를 가져오며 토큰과 기기 이름은 유지됩니다. 그다음 `docker logs cashpilot-traffmonetizer`에 `connected`가 표시되어야 합니다. 기존 토큰은 컨테이너에서 계속 사용할 수 있습니다.
3. **수익 수집기 토큰이 거부되면 교체하세요.** app.traffmonetizer.com에서 복사해 둔 토큰은 새 API에서 `401 Unauthorized`를 받았지만, 새 대시보드에서 새로 받은 토큰은 즉시 작동했습니다. CashPilotClub이 Traffmonetizer 토큰을 거부했다고 알리면 [app.traffmonetizer.io](https://app.traffmonetizer.io)에 로그인하고, 설정 2단계와 같은 방법으로 `authToken`을 복사해 **Settings → Earnings collection** (설정 → 수익 수집)에 붙여 넣으세요.

계정, 잔액, 기기는 변경 없이 이전되었습니다. 이전 추천 링크는 이전 도메인과 함께 작동을 멈춥니다. `https://traffmonetizer.io/?aff=<your code>`는 같은 방식으로 작동합니다.

## 요구 사항 { #requirements }

| 요구 사항 | 값 |
|-------------|-------|
| 가정용 IP | 예(약관에서 서버, VPN, 프록시 금지) |
| IP당 기기 수 | 무제한 |
| 최소 대역폭 | 없음 |
| GPU 필요 | 아니요 |
| 최소 스토리지 | 없음 |
| 지원 플랫폼 | Docker, Windows, Macos, Android |

## 설정 방법 { #setup-instructions }

### 1. 계정 만들기 { #1-create-an-account }

[Traffmonetizer](https://traffmonetizer.io/?aff=2111758)에서 가입하세요.

<small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

### 2. 자격 증명 얻기 { #2-get-your-credentials }

[app.traffmonetizer.io](https://app.traffmonetizer.io)에 로그인하고 F12를 누른 다음 **Application → Local Storage → https://app.traffmonetizer.io**를 열어 `authToken` 값을 복사하세요. CashPilotClub의 수익 수집기도 **Settings → Earnings collection** (설정 → 수익 수집)에서 같은 토큰을 사용합니다.

### 3. CashPilotClub으로 배포하기 { #3-deploy-with-cashpilot }

가정용 IP가 있는 워커를 선택하세요. CashPilotClub 웹 UI에서 **Catalog** (카탈로그)를 열고 **Traffmonetizer** 행의 **Add** (추가)를 클릭하거나, 상단 표시줄의 **+ Add service** (+ 서비스 추가)를 클릭해 그곳에서 선택하세요. 토큰을 붙여 넣은 다음 **Deploy Traffmonetizer** (Traffmonetizer 배포)를 클릭하세요.

## Docker 구성 { #docker-configuration }

- **이미지:** `traffmonetizer/cli_v2`
- **플랫폼:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub는 실제 ARM 빌드를 포함해 이 이미지의 모든 태그에 `linux/amd64`라고 표시하므로 Docker가 스스로 ARM 빌드를 고를 수 없습니다. CashPilotClub은 워커가 보고하는 아키텍처에 따라 64비트 ARM 워커에는 `arm64v8`을, 32비트 ARM 워커에는 `arm32v7`을 배포합니다. Raspberry Pi에서 직접 실행할 때는 `arm64v8`(또는 `arm32v7`) 태그를 명시하세요.

### 환경 변수 { #environment-variables }

| 변수 | 레이블 | 필수 | 비밀 값 | 설명 |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | 예 | 예 | app.traffmonetizer.io에서 브라우저 Local Storage에 있는 `authToken` 값 |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | 아니요 | 아니요 | 기기 관리를 위해 대시보드에 표시되는 이름(기본값: `cashpilot-{hostname}`) |
