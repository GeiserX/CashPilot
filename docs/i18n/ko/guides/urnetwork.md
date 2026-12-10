---
source_hash: b7929b6eae57
---
# URnetwork { #urnetwork }

> **카테고리:** 대역폭 공유 | **상태:** 활성
>
> **웹사이트:** [ur.io](https://ur.io/c?bonus=1Q3G19)
>
> <small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

## 설명 { #description }

URnetwork는 탈중앙화 VPN 및 대역폭 공유 네트워크입니다. 커뮤니티 제공자로서 대역폭을 제공해 수익을 얻습니다. 제공자 컨테이너는 계정 이메일과 비밀번호로 인증하고(바이너리의 `auth-provide` 하위 명령), 세션 JWT를 `urnetwork-data` 볼륨에 저장한 다음 제공을 시작하므로 토큰을 직접 추출할 필요가 없습니다.

## 수익 추정 { #earning-estimates }

| 지표 | 값 |
|--------|-------|
| 월 수익 범위 | $0 - $5 (추정) |
| 기준 | 기기 |
| 최소 지급액 | 명시되지 않음 |
| 지급 주기 | 에폭별(주간), 직접 청구 |
| 지급 방법 | 암호화폐(Bittensor의 SN25α) |

> VPS와 가정용 연결 모두에서 작동합니다. 2026-10-06부터 주간 에폭마다 SN25α(Bittensor 서브넷 25)로 지급합니다. 다중 IP 구성을 위한 프록시 모드를 지원합니다.

## 요구 사항 { #requirements }

| 요구 사항 | 값 |
|-------------|-------|
| 가정용 IP | 아니요 |
| 최소 대역폭 | 없음 |
| GPU 필요 | 아니요 |
| 최소 스토리지 | 없음 |
| 지원 플랫폼 | Docker, Windows, Macos, Linux |

## 설정 방법 { #setup-instructions }

### 1. 계정 만들기 { #1-create-an-account }

[URnetwork](https://ur.io/c?bonus=1Q3G19)에서 가입하세요.

<small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

### 2. 자격 증명 얻기 { #2-get-your-credentials }

제공자는 [ur.io](https://ur.io)에서 사용하는 일반 URnetwork 계정의 이메일과 비밀번호로 로그인합니다. 계정이 없습니까? [ur.io](https://ur.io/c?bonus=1Q3G19)에서 가입하세요. Google 또는 Apple 로그인으로 계정을 만들었다면 먼저 계정에 비밀번호를 설정하세요. 헤드리스 제공자에는 SSO 흐름을 실행할 브라우저가 없습니다.

### 3. CashPilotClub으로 배포하기 { #3-deploy-with-cashpilot }

CashPilotClub 웹 UI에서 **Catalog** (카탈로그)를 열고 **URnetwork** 행의 **Add** (추가)를 클릭하거나, 상단 표시줄의 **+ Add service** (+ 서비스 추가)를 클릭해 그곳에서 선택하세요. 이메일과 비밀번호를 입력하고 **Deploy URnetwork** (URnetwork 배포)를 클릭하세요. 제공자는 처음 시작할 때 인증하고(로그에 `Jwt written to /root/.urnetwork/jwt` 표시), 세션을 `urnetwork-data` 볼륨에 보관한 다음 제공을 시작합니다.

### 4. 지급받기 { #4-get-paid }

URnetwork는 Bittensor 서브넷 25의 토큰인 SN25α로 제공자에게 지급합니다. Settlement v2 크레딧은 만료 없이 누적됩니다.

1. [ur.io/app/account/earnings](https://ur.io/app/account/earnings)에 로그인하세요. pay.ur.io 포털은 지급이 아니라 구독용입니다.
2. Bittensor coldkey를 연결하고 지급에 동의하세요.
3. 자동 지급을 기다리거나 페이지에 지급 자격이 있다고 표시되면 **Claim now** (지금 청구)를 사용하세요. 두 방식 모두 네트워크 수수료는 URnetwork가 부담합니다.

직접 청구하려면 TAO가 충전된 EVM 가스 키를 사용하세요. SN25α는 coldkey로 들어옵니다. [URnetwork 정산 API](https://ur.io/docs/api/other)

> **이전에 URnetwork를 배포했는데 수익이 전혀 없었습니까?** 이 수정 이전의 CashPilotClub 릴리스는 제공자 바이너리가 읽은 적이 없는 `UR_AUTH_TOKEN` 변수를 요구했으므로 컨테이너가 인증 없이 실행되기만 했습니다(이슈 #344). CashPilotClub을 업그레이드한 다음 카탈로그에서 이메일과 비밀번호로 URnetwork를 다시 **Deploy** (배포)하세요.

## Docker 구성 { #docker-configuration }

- **이미지:** `bringyour/community-provider:g4-latest`([제공자 문서](https://docs.ur.io/provider)에서 가장 안정적인 릴리스 채널로 안내하는 채널)
- **플랫폼:** linux/amd64, linux/arm64

### 환경 변수 { #environment-variables }

| 변수 | 레이블 | 필수 | 비밀 값 | 설명 |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | 예 | 아니요 | URnetwork 계정 이메일(ur.io 로그인) |
| `UR_PASSWORD` | Password | 예 | 예 | URnetwork 계정 비밀번호(공백 없음). `auth-provide`가 사용하며 세션은 볼륨에 유지됨 |
