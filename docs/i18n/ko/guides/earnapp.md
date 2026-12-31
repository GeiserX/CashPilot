---
source_hash: ef8f60532293
---
# EarnApp { #earnapp }

> **카테고리:** 대역폭 공유 | **상태:** 활성
>
> **웹사이트:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

!!! danger "EarnApp은 CashPilotClub이 실행하는 방식을 금지합니다. 먼저 읽으세요"

    EarnApp 고객 센터는 다음과 같이 명시합니다. **"가상 머신(VM), Docker 컨테이너 또는 호스팅 서비스에 EarnApp을 설치하는 것은 엄격히 금지됩니다."** 또한 **개인용 또는 가정용 서버**와 **"사업 또는 수익 창출 목적으로 사용하는 모든 기기"**를 금지 환경으로 지정하며, 위반 시 **사전 통지 없이 계정이 해지**되고 **보류 중인 지급이 취소**된다고 밝힙니다.

    CashPilotClub은 모든 서비스를 보통 가정용 서버의 Docker 컨테이너로 배포합니다. **CashPilotClub을 통해 EarnApp을 배포한다는 것은 그 위험을 알고 받아들이는 것을 뜻합니다.** 이 가이드는 위험을 가입 링크 뒤에 숨기려는 것이 아니라 사용자가 정보를 바탕으로 결정할 수 있도록 유지됩니다.

    EarnApp은 자체 설치 프로그램을 통해 일반 데스크톱, 노트북, 휴대전화, Raspberry Pi를 지원합니다. EarnApp으로 수익을 얻으려면 이 방법이 계정과 잔액을 위험에 빠뜨리지 않는 방법이며, CashPilotClub이 관리할 수는 없습니다.

## 설명 { #description }

Bright Data의 EarnApp은 사용하지 않는 대역폭을 판매해 패시브 인컴을 얻게 해 줍니다. Bright Data는 Fortune 500 기업의 데이터 수집을 지원하는 세계 최대 프록시 네트워크입니다.

## 수익 추정 { #earning-estimates }

| 지표 | 값 |
|--------|-------|
| 최소 지급액 | $10 |
| 지급 주기 | 요청 시(자동 교환 사용 가능: PayPal 최소 $10, Wise 최소 $10, Amazon 최소 $50) |
| 지급 방법 | Paypal, Amazon 기프트 카드, Wise |

> 위치에 따라 크게 달라집니다. 미국/유럽 IP에서 가장 많이 벌 수 있습니다. 수익은 소비된 대역폭에 따라 늘어납니다.

## 출금하기 { #cashing-out }

자동 교환을 한 번 켜 두면 잔액이 방법별 최소 금액에 도달할 때마다 EarnApp이 자동으로 지급합니다. PayPal $10, Wise $10, Amazon $50입니다. PayPal 지급은 Bright Data Ltd.에서 입금됩니다. 2026년 10월에는 PayPal 지급액이 교환한 잔액보다 약 2% 적게 입금되었습니다.

## 요구 사항 { #requirements }

| 요구 사항 | 값 |
|-------------|-------|
| 가정용 IP | 예 |
| 계정당 기기 수 | 15 |
| 최소 대역폭 | 없음 |
| GPU 필요 | 아니요 |
| 최소 스토리지 | 없음 |
| 지원 플랫폼 | Docker, Windows, Macos, Linux, Android |

## 설정 방법 { #setup-instructions }

### 1. 계정 만들기 { #1-create-an-account }

[EarnApp](https://earnapp.com/i/TSMD9wSm)에서 가입하세요.

<small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

### 2. 노드 UUID 만들기 { #2-make-a-node-uuid }

각 기기에는 고유한 UUID가 필요합니다. `sdk-node-` 뒤에 소문자 16진수 32자를 붙인 형식입니다. 다음 명령으로 만드세요:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

각 머신마다 새 UUID를 사용하세요. 같은 UUID를 쓰는 컨테이너 두 개는 기기 하나로 계산됩니다.

### 3. CashPilotClub으로 배포하기 { #3-deploy-with-cashpilotclub }

CashPilotClub 웹 UI에서 **Catalog** (카탈로그)를 열고 **EarnApp** 행의 **Add** (추가)를 클릭하거나, 상단 표시줄의 **+ Add service** (+ 서비스 추가)를 클릭해 그곳에서 선택하세요. **Node UUID** (노드 UUID)에 UUID를 붙여 넣고 **Deploy EarnApp** (EarnApp 배포)를 클릭하세요.

### 4. 기기를 계정에 연결하기 { #4-link-the-device-to-your-account }

이 단계는 놓치기 쉽고, 놓치면 수익을 잃습니다. 연결하지 않은 노드도 실행되고 트래픽도 전송하지만, EarnApp은 그 수익을 사용자가 아니라 기기에 적립합니다. 잔액이 변하지 않으므로 노드가 아무것도 벌지 못하는 것처럼 보입니다.

배포한 후 CashPilotClub은 배포 결과에 기기 링크를 표시합니다.
컨테이너 로그에서도 찾을 수 있습니다(`docker logs cashpilot-earnapp`).
프록시를 거치는 복사본은 자체 UUID를 가지며 `cashpilot-earnapp-p<proxy id>`로 실행되므로
그 링크는 해당 컨테이너의 로그에 있습니다(`docker logs cashpilot-earnapp-p<proxy id>`).
Docker는 컨테이너가 시작된 때부터 각 로그를 보관하므로 배포 결과가 사라진 뒤에도
링크는 그대로 남아 있습니다.
EarnApp에 로그인한 상태로 각 기기마다 링크를 한 번씩 여세요. 페이지에
"Device successfully linked"(기기가 성공적으로 연결됨)라고 표시되어야 합니다.

확인하려면 EarnApp 대시보드에서 **Passive income** (패시브 인컴)을 여세요. 실행 중인 모든 기기가 목록에 있어야 합니다. 하나라도 없다면 아직 연결되지 않은 것입니다. 나중에 연결해도 괜찮습니다. 연결되지 않은 동안 번 수익은 연결할 때 잔액으로 옮겨집니다. 저희 노드 중 하나는 95일 동안 연결되지 않은 채 실행되었는데, 연결하자 그 전체 기간의 수익이 한 번에 추가되었습니다.

새 UUID로 재배포할 때마다 다시 연결하세요. UUID를 유지한 채 재배포한다면 아무것도 할 필요가 없습니다.

## Docker 구성 { #docker-configuration }

- **이미지:** `drumsergio/cashpilot-earnapp:1.665.73-r5`, CashPilotClub 자체 이미지
- **플랫폼:** linux/amd64, linux/arm64, linux/arm/v7

이미지에는 Bright Data 코드가 들어 있지 않습니다. 처음 시작할 때 Bright Data의 CDN에서 고정된 EarnApp 빌드를 내려받고 sha256을 확인한 다음 `earnapp-data` 볼륨에 캐시하므로, 첫 시작에는 해당 CDN에 연결할 수 있어야 합니다. `EARNAPP_UUID`는 `earnapp showid`가 출력하는 형식처럼 `sdk-node-` 뒤에 소문자 16진수 32자가 와야 합니다. `earnapp run`이 종료되면 이미지가 같은 컨테이너 안에서 이를 재시작하고 로그에 그 사실을 기록하며, 컨테이너 자체는 계속 실행됩니다. EarnApp은 메모리를 반환하지 않고 트래픽에 따라 사용량이 늘어나므로, 이미지는 컨테이너 메모리 제한의 4분의 3을 사용하면 `earnapp run`도 재시작합니다. CashPilotClub이 설정한 256 MB 기준으로는 192 MB입니다. `fazalfarhan01/earnapp:lite`에서 옮겨 온 기기는 UUID와 볼륨을 유지합니다.

고정에는 한 가지 예외가 있습니다. Bright Data의 CDN은 설치 프로그램이 현재 제공하는 빌드만 보관합니다. 고정된 빌드가 사라지고 볼륨에 캐시된 사본도 없으면, 이미지는 대신 설치 프로그램이 지정하는 빌드를 실행하며 CDN 자체의 서명되지 않은 `.sha256` 파일로만 확인하고, 시작할 때마다 그렇게 했다는 로그를 남깁니다. 고정된 빌드의 캐시된 사본은 시작할 때마다 고정값과 대조해 확인합니다. 다음 문서의 Upgrades 섹션을 참고하세요.
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

다른 이미지가 필요하면 배포 양식의 **Advanced** (고급) 상자에 입력하세요. `venatum/earnapp`은 `lite` 태그만 작동합니다. `venatum/earnapp`(`latest`)과 `venatum/earnapp:debian`은 systemd를 시작하고 특권 컨테이너가 필요하므로, CashPilotClub은 init 시스템을 시작하는 다른 모든 이미지와 마찬가지로 이들을 거부합니다.

### 환경 변수 { #environment-variables }

| 변수 | 레이블 | 필수 | 비밀 값 | 설명 |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | 예 | 아니요 | EarnApp 노드 ID: 'earnapp showid'가 출력하는 대로 sdk-node- 뒤에 소문자 16진수 32자 |
