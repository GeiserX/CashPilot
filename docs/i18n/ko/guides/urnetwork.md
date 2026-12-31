---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **카테고리:** 대역폭 공유 | **상태:** 활성
>
> **웹사이트:** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

## 설명 { #description }

URnetwork는 탈중앙화 VPN 및 대역폭 공유 네트워크입니다. 커뮤니티 제공자로서 대역폭을 제공해 수익을 얻습니다. 제공자 컨테이너는 계정 이메일과 비밀번호로 인증하고(바이너리의 `auth-provide` 하위 명령), 세션 JWT를 `urnetwork-data` 볼륨에 저장한 다음 제공을 시작하므로 토큰을 직접 추출할 필요가 없습니다.

## 수익 추정 { #earning-estimates }

| 지표 | 값 |
|--------|-------|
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
| 지원 플랫폼 | Docker, Windows, Macos, Linux, Android |

## 설정 방법 { #setup-instructions }

### 1. 계정 만들기 { #1-create-an-account }

[URnetwork](https://ur.io/c?bonus=1Q3G19)에서 가입하세요.

<small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

### 2. 자격 증명 얻기 { #2-get-your-credentials }

제공자는 URnetwork 계정의 이메일과 비밀번호로 로그인합니다. 계정이 없습니까? [URnetwork](https://ur.io/c?bonus=1Q3G19)에서 가입하세요. Google 또는 Apple 로그인으로 계정을 만들었다면 먼저 계정에 비밀번호를 설정하세요. 헤드리스 제공자에는 SSO 흐름을 실행할 브라우저가 없습니다.

### 3. CashPilotClub으로 배포하기 { #3-deploy-with-cashpilotclub }

CashPilotClub 웹 UI에서 **Catalog** (카탈로그)를 열고 **URnetwork** 행의 **Add** (추가)를 클릭하거나, 상단 표시줄의 **+ Add service** (+ 서비스 추가)를 클릭해 그곳에서 선택하세요. 이메일과 비밀번호를 입력하고 **Deploy URnetwork** (URnetwork 배포)를 클릭하세요. 제공자는 처음 시작할 때 인증하고(로그에 `Jwt written to /root/.urnetwork/jwt` 표시), 세션을 `urnetwork-data` 볼륨에 보관한 다음 제공을 시작합니다.

### 4. 지급받기 { #4-get-paid }

URnetwork는 Bittensor 서브넷 25의 토큰인 SN25α로 제공자에게 지급합니다. Settlement v2 크레딧은 만료 없이 누적됩니다.

1. URnetwork 계정에 로그인하고 **Earnings** (수익)를 여세요. 구독 포털은 구독 결제를 처리합니다.
2. Bittensor coldkey를 연결하고 지급에 동의하세요.
3. 자동 지급을 기다리거나 페이지에 지급 자격이 있다고 표시되면 **Claim now** (지금 청구)를 사용하세요. 두 방식 모두 네트워크 수수료는 URnetwork가 부담합니다.

직접 청구하려면 TAO가 충전된 EVM 가스 키를 사용하세요. SN25α는 coldkey로 들어옵니다. [URnetwork 정산 API](https://ur.io/docs/api/other)

> **이전에 URnetwork를 배포했는데 수익이 전혀 없었습니까?** 이 수정 이전의 CashPilotClub 릴리스는 제공자 바이너리가 읽은 적이 없는 `UR_AUTH_TOKEN` 변수를 요구했으므로 컨테이너가 인증 없이 실행되기만 했습니다(이슈 #344). CashPilotClub을 업그레이드한 다음 카탈로그에서 이메일과 비밀번호로 URnetwork를 다시 **Deploy** (배포)하세요.

## Android 앱 { #android-app }

URnetwork Android 앱은 처음에 **Provide mode** (제공 모드)가 **Never** (안 함)로 설정된 VPN 클라이언트로 시작합니다. 앱을 설치하고 로그인하더라도 제공을 켜기 전까지는 아무것도 공유되지 않고 수익도 발생하지 않습니다.

1. **Account > Settings > Provide mode** (계정 > 설정 > 제공 모드)를 열고 **Always** (항상)를 선택하세요. (**Auto** (자동)는 본인의 VPN이 연결되어 있는 동안에만 공개적으로 공유하고, **Network** (네트워크)는 본인의 기기와만 공유합니다.) 바로 아래에 있는 **Allow providing on cellular network** (셀룰러 네트워크에서 제공 허용)는 모바일 데이터를 사용하려는 경우가 아니라면 꺼 두세요.
2. **Settings > General** (설정 > 일반)에서 **Ignore battery optimizations** (배터리 최적화 무시)를 켜서 Android가 백그라운드 공유를 중지하지 않도록 하세요.
3. **Earnings** (수익)를 열고 Bittensor 지갑을 연결해 지급금을 받을 수 있도록 하세요.

Provide mode를 켜면 다른 사람의 트래픽이 사용자의 연결을 통해 라우팅됩니다.

## Docker 구성 { #docker-configuration }

- **이미지:** `bringyour/community-provider:g4-latest`([제공자 문서](https://docs.ur.io/provider)에서 가장 안정적인 릴리스 채널로 안내하는 채널)
- **플랫폼:** linux/amd64, linux/arm64

### 환경 변수 { #environment-variables }

| 변수 | 레이블 | 필수 | 비밀 값 | 설명 |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | 예 | 아니요 | URnetwork 계정 이메일 |
| `UR_PASSWORD` | Password | 예 | 예 | URnetwork 계정 비밀번호(공백 없음). `auth-provide`가 사용하며 세션은 볼륨에 유지됨 |
