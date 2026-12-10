---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **카테고리:** 대역폭 공유 | **상태:** 활성
>
> **웹사이트:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

## 설명 { #description }

MystNodes(Mysterium Network)는 블록체인 기술로 구축된 탈중앙화 VPN 및 프록시 네트워크입니다. 사용자에게 VPN, 프록시, 데이터 스크래핑 서비스를 제공하는 노드를 실행해 MYST 토큰을 얻습니다. NET_ADMIN, SETUID, SETGID capability와 TUN 장치가 필요하며, 이를 차단벽이 쳐진 수익 앱 브리지의 자체 네트워크 네임스페이스 안에서 사용합니다. 노드 관리용 웹 UI가 내장되어 있습니다. 가정용 연결과 VPS 연결 모두에서 작동하지만 추천 보너스는 가정용 IP의 노드에만 지급됩니다.

## 수익 추정 { #earning-estimates }

| 지표 | 값 |
|--------|-------|
| 월 수익 범위 | $0 - $10 (추정) |
| 기준 | 기기 |
| 최소 지급액 | 5 MYST |
| 지급 주기 | 노드에 미정산 MYST가 5 MYST 있을 때마다 자동 온체인 정산 |
| 지급 방법 | 암호화폐 |

> 수익은 MYST 토큰으로 지급됩니다. 가정용 IP에서 훨씬 더 많이 벌 수 있습니다. 관리용 노드 WebUI는 포트 4449를 사용하며 실행 중인 머신(127.0.0.1)에만 게시됩니다. 다른 머신에서 접근하려면 먼저 SSH 터널을 열고(`ssh -L 4449:127.0.0.1:4449 <host>` 다음 `http://127.0.0.1:4449`로 이동), 리버스 프록시를 앞에 두는 방법도 있습니다(아래 **WebUI 주소** 참고). VPS도 허용됩니다. 중요: 처음 실행한 후 노드 WebUI나 CLI에서 수취(정산) 지갑을 mystnodes.com 계정과 일치하도록 설정하세요. 그래야 온체인 수익이 클라우드 대시보드에 연결됩니다.

> **공인 IP당 노드 하나.** Mysterium은 공인 IP 주소당 활성 노드 하나를 엄격히 적용합니다. 같은 IP의 추가 노드는 오프라인으로 표시되고 아무것도 벌지 못합니다. 같은 네트워크에서 Docker 노드가 이미 실행 중이라면 휴대전화에서 실행하지 마세요. 추가 노드에는 별도의 공인 IP(예: 듀얼 WAN, 다른 위치)를 사용하세요. 이미 노드가 있는 주소 뒤에 두 번째 노드를 배포하기 전에 플릿이 경고합니다.

> **포트 포워딩 권장.** 수익을 최대화하려면 노드의 UDP 범위를 포워딩하세요. 아래 **포트 포워딩**을 참고하세요. 포워딩이 없으면 많은 VPN과 프록시 세션이 연결에 실패해 수입이 줄어듭니다. 노드는 `NET_ADMIN`, `SETUID`, `SETGID` capability와 함께 CashPilotClub의 차단벽이 쳐진 브리지나 사용자 자체 네트워크(`CASHPILOT_CONTAINER_NETWORK`)에서 실행되며, 자체 네트워크에서는 방화벽 규칙을 직접 마련해야 합니다([격리](../isolation.md) 참고).

## 출금하기 { #cashing-out }

누를 버튼은 없습니다. 각 노드는 미정산 MYST가 5 MYST가 되면 Polygon에서 스스로 정산하며, 수수료로 약 21%(Hermes 수수료 20%와 적은 트랜잭션 수수료)가 들므로 정산할 때마다 수취 지갑에는 대략 3.9 MYST가 들어옵니다. 각 노드의 TequilAPI는 /transactor/settle/history에서 정산 내역을 보여 줍니다. MystNodes의 "total earnings"(총수익) 수치는 최근 30일만 집계한 것으로, 잔액도 누적 총액도 아닙니다. MystNodes 리워드 프로그램의 보너스 MYST는 자동으로 정산되지 않습니다. MystNodes 고객 센터에 따르면 분배 후 30일 이내에 Rewards 페이지에서 청구해야 합니다.

## 요구 사항 { #requirements }

| 요구 사항 | 값 |
|-------------|-------|
| 가정용 IP | 아니요 |
| 최소 대역폭 | 없음 |
| GPU 필요 | 아니요 |
| 최소 스토리지 | 없음 |
| 지원 플랫폼 | Docker, Windows, Macos, Linux, Android, 브라우저 확장 프로그램 |

## 설정 방법 { #setup-instructions }

### 1. 계정 만들기 { #1-create-an-account }

[MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)에서 가입하세요.

<small>추천 링크: CashPilotClub 관리자가 이 링크로 수수료를 받을 수 있습니다.</small>

### 2. 자격 증명 얻기 { #2-get-your-credentials }

노드 자체에는 자격 증명이 필요 없고 두 설정 모두 기본값이 있습니다. CashPilotClub은 **Settings → Earnings collection** (설정 → 수익 수집)에서 계정 이메일과 비밀번호로 MystNodes에 로그인합니다. 잔액과 누적 수치는 워커가 노드 자체에서 읽어 옵니다.

### 3. CashPilotClub으로 배포하기 { #3-deploy-with-cashpilot }

CashPilotClub 웹 UI에서 **Catalog** (카탈로그)를 열고 **MystNodes** 행의 **Add** (추가)를 클릭하거나, 상단 표시줄의 **+ Add service** (+ 서비스 추가)를 클릭해 그곳에서 선택하세요. 두 필드 모두 작동하는 기본값이 있으므로 그대로 **Deploy MystNodes** (MystNodes 배포)를 클릭하면 됩니다.

## Docker 구성 { #docker-configuration }

- **이미지:** `mysteriumnetwork/myst`
- **플랫폼:** linux/amd64, linux/arm64, linux/arm/v7

### 환경 변수 { #environment-variables }

| 변수 | 기본값 | 하는 일 |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | 노드 WebUI(포트 4449)가 게시되는 호스트 주소. 쉼표로 구분하며 공백은 없습니다. |
| `UDP_PORTS` | `23000:23029` | 노드가 세션에 사용하는 UDP 포트로, `start:end` 형식입니다. 같은 범위를 포워딩하세요. 32768 미만으로 유지하세요(*포트 포워딩* 참고). 변경 후 기본값으로 되돌리려면 해당 머신에서 서비스를 제거한 다음(데이터 볼륨은 유지됨) 다시 배포하세요. |

### 포트 포워딩 { #port-forwarding }

각 세션은 먼저 노드의 UDP 범위로 직접 연결을 시도하고, 실패하면 홀 펀칭으로 대체하는데 많은 구매자가 이에 실패합니다. 노드는 `UDP_PORTS`의 범위(기본값 `23000:23029`)만 사용하므로 정확히 그 범위를 포워딩하세요. 라우터에 규칙 하나를 만드세요:

| 필드 | 값 |
|---|---|
| 프로토콜 | UDP |
| 외부 포트 | 23000-23029(사용자의 `UDP_PORTS`) |
| 내부 포트 | 동일하게 23000-23029 |
| 내부 IP | 노드를 실행하는 머신의 LAN 주소 |

범위를 고르기 전에
[UDP 포트 범위 선택하기](../mysterium-fence.md#choosing-the-udp-port-range)를 읽으세요.
범위 안의 포트 하나를 다른 프로그램이 사용하고 있으면 노드가 시작되지 않으며,
Linux의 임시 포트 범위 안에 있는 범위는 무작위로 할당될 수 있습니다.
2.0.6까지 배포된 노드를 옮기나요?
[Mysterium 노드를 차단벽 뒤로 옮기기](../mysterium-fence.md)를 따르세요.

해당 머신에 고정 LAN 주소(DHCP 예약)를 지정하세요. 그렇지 않으면 임대가 바뀐 뒤 규칙이 잘못된 호스트를 가리키게 됩니다. UPnP는 작동하지 않습니다. 노드는 라우터를 차단하는 LAN 차단벽 뒤에 있으므로 라우터에 포워딩을 요청할 수 없습니다. 범위를 직접 포워딩하세요. DMZ는 최후의 수단입니다. 라우터 DMZ는 나머지 모든 인바운드 트래픽을 노드 호스트로 보내므로 해당 머신의 다른 서비스가 인터넷에 노출될 수 있습니다. 수신 대기 중인 다른 서비스가 없는 전용 호스트나 노드의 UDP 범위 밖 인바운드 트래픽을 차단하는 호스트 방화벽이 있는 호스트에서만 DMZ를 사용하세요.

노드는 CashPilotClub의 차단벽이 쳐진 브리지에서 실행되며, 워커는 머신에 범위를 1:1로 게시합니다(`23000/udp`를 `23000/udp`로 게시하는 식). 따라서 라우터의 포워딩은 노드가 호스트 네트워크를 공유할 때와 같습니다.

범위를 32768 미만으로 유지하세요. 포트 32768~60999는 Linux의 임시 포트 범위로, 머신의 어떤 프로그램이든(DNS 조회, 게임 클라이언트, 브라우저) 잠시 이 중 하나를 점유할 수 있습니다. 호스트 네트워크에서는 노드가 점유된 포트를 건너뛰기만 했지만, Docker는 범위 전체를 게시하므로 포트 하나가 점유되어 있어도 노드 시작이 실패합니다. 그러면 워커가 이전 노드를 복원하고 어느 포트가 점유되어 있었는지 알려 줍니다.

각 세션은 포트를 약 두 개 사용하므로 기본 30개 포트로 약 15개 세션을 동시에 처리할 수 있으며, 이는 가정용 노드에 할당되는 양보다 많습니다. 포트 20~30개 범위면 충분합니다. 더 넓혀도 자원만 더 쓸 뿐 해결되는 것은 없습니다. Docker의 기본 userland proxy에서는 게시된 포트마다 약 2.5 MB의 메모리가 듭니다(Docker가 포트마다 작은 프록시 프로세스 두 개를 시작하며, 101개 포트에서 약 250 MB가 측정됨). `"userland-proxy": false`이면 이런 프로세스가 없습니다. 어느 쪽이든 포트가 늘수록 노드 시작과 제거에 더 오래 걸립니다. 101개 포트는 시작에 3.7초, 제거에 7.1초가 걸렸고, 300개는 11.7초와 19.2초, 1,000개는 51초와 84초가 걸렸습니다. CashPilotClub은 최대 300개 포트 범위를 허용합니다. 더 넓은 범위로 이미 실행 중인 노드는 계속 실행되지만, 범위를 좁힐 때까지 재배포는 거부됩니다. 모든 세션이 실패하는 노드는 포트가 부족한 것이 아닙니다. [UDP 소스 포트를 다시 쓰는 라우터](#routers-that-rewrite-udp-source-ports)를 참고하세요. 기본값은 2.0.6까지 `56000:56100`이었고 2.0.7과 2.1.0에서는 `56000:56029`였으며, 둘 다 임시 포트 범위 안에 있습니다. 노드는 기록된 범위가 300개 포트보다 넓지 않은 한 재배포 후에도 기록된 범위를 유지합니다. 범위를 옮기려면 `UDP_PORTS`를 기본값이 아닌 32768 미만의 비어 있는 범위(예: `23100:23129`)로 설정하고, 라우터 포워딩을 그에 맞춰 바꾼 다음 재배포하세요. 기본값과 같은 값은 필드를 그대로 둔 것으로 처리되므로 기록된 범위가 유지됩니다. 기본값 자체를 사용하려면 해당 머신에서 서비스를 제거한 다음(데이터 볼륨은 유지됨) 다시 배포하세요.

또는 기록된 범위를 유지한 채 호스트에서 예약해 커널이 그 포트를 다른 프로그램에 할당하지 않게 한 다음, 라우터는 건드리지 않고 재배포할 수 있습니다. `56000:56100`의 경우 노드를 실행하는 머신에서 먼저 `sysctl net.ipv4.ip_local_reserved_ports`를 읽으세요. 이미 범위가 나열되어 있다면 `56000-56100`을 쉼표로 구분해 추가하고, 아래 두 명령 모두에 그 전체 목록을 사용하세요. 그렇지 않으면 첫 명령이 기존 예약을 삭제합니다.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

`/etc/sysctl.d/` 아래의 파일이 재부팅 후에도 설정을 유지합니다. 예약은 커널이 그 포트를 자체적으로 할당하는 것만 막습니다. 머신의 프로그램이 번호를 지정해 그중 하나에 바인드하면 여전히 포트를 점유하며 노드 시작은 이전과 같이 실패합니다. 워커는 호스트 설정을 읽을 수 없습니다(자체 복사본이 있는 자체 네트워크에서 실행되므로). 따라서 예약한 후에도 범위에 관한 플릿 경고는 남습니다. 범위를 예약했다면 그래도 재배포하세요.

**다른 sysctl 파일이 부팅 시 예약을 취소할 수 있습니다.** 파일은 순서대로 읽히며 `net.ipv4.ip_local_reserved_ports`를 마지막으로 설정한 파일이 적용됩니다. `99-something.conf`처럼 나중에 정렬되는 파일이 다른 프로그램을 위해 이를 설정한다면, 아무 안내 없이 다음 재부팅 후 예약이 사라집니다. 이를 설정하는 모든 파일을 찾으세요:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

첫 번째 출력에서 `reserved_ports` 줄은 바로 위의 헤더에 속합니다.

결합한 전체 목록을 한 파일에 넣고, 이를 설정하는 다른 모든 파일에서는 해당 줄을 주석 처리한 다음, 다음 재부팅 후 `sysctl net.ipv4.ip_local_reserved_ports`를 다시 읽으세요. 다른 파일이 이를 다시 쓰는 패키지나 도구에 속한다면 편집 내용이 유지되지 않습니다. 대신 결합한 목록이 마지막에 읽히도록 파일 이름이 그 파일보다 뒤에 정렬되게 지으세요. `systemd-sysctl`(위의 첫 명령)에서는 출력의 마지막 파일이 적용됩니다. `/etc/sysctl.conf`는 `99-sysctl.conf` 링크를 통해서만 읽으므로 `zz-mysterium.conf`처럼 그보다 뒤에 정렬되는 이름의 파일도 이를 재정의합니다. systemd 없이 `sysctl --system`을 사용하면 `/etc/sysctl.conf`가 모든 디렉터리 다음에 읽히며 그 뒤에 정렬되는 파일 이름은 없습니다. 다른 설정이 그 파일에 있다면 결합한 목록을 그 줄에 넣으세요. 도구가 `/etc/sysctl.conf` 자체를 다시 쓴다면 그 도구 자체 설정에서 결합한 목록을 지정하세요. 그렇지 않으면 다음에 다시 쓸 때 예약이 삭제됩니다.

**`DOCKER-USER`에 직접 만든 방화벽이 세션을 버릴 수 있습니다.** 노드가 CashPilotClub 브리지에 있으면 UDP 범위로 오는 고객 패킷은 호스트 자체가 아니라 컨테이너로 전달됩니다. 이 패킷은 Docker의 `DOCKER-USER` 체인을 통과합니다. 체인이 `-i <wan interface> -j DROP`처럼 인터넷에서 들어오는 것을 버리는 규칙으로 끝난다면 포워딩된 범위로 가는 모든 세션이 그곳에서 버려집니다. 기존 거부 규칙이 계속 적용되도록 그 아래에는 두되, 버리는 규칙 바로 위에 자체 인터페이스와 범위를 사용한 규칙을 추가하세요. 이 규칙은 패킷을 수락하지 않고 Docker 자체 규칙으로 되돌리므로 게시되지 않은 포트에 대한 Docker 필터도 계속 적용됩니다. `sudo iptables -L DOCKER-USER --line-numbers`로 버리는 규칙의 위치를 찾고 그 번호에 삽입하세요. `cp-isolated`는 CashPilotClub이 만드는 브리지입니다. 자체 네트워크(`CASHPILOT_CONTAINER_NETWORK`)에서는 그 네트워크의 브리지를 사용하세요:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

패킷이 이 체인에 도달할 때 Docker가 이미 목적지를 다시 썼으므로, `--dport`만으로는 다른 호스트 포트를 이 범위의 포트에 매핑한 다른 컨테이너도 일치할 수 있습니다. `--ctorigdstport` 일치 조건은 패킷이 원래 전송된 포트도 확인하고, `--ctstate DNAT`는 게시된 포트에서만 일어나는 Docker의 재작성을 확인합니다. 노드는 자체 범위를 1:1로 게시하고 그 호스트 포트를 점유하므로 노드 자체 세션만 일치합니다.

그런 다음 부팅 시 규칙을 읽어 오는 곳(예: `netfilter-persistent`를 쓰는 `/etc/iptables/rules.v4`)에 같은 순서로 저장하세요. 그렇지 않으면 재부팅 후 사라집니다. 저장된 파일과 실제 체인(`sudo iptables -S DOCKER-USER`)이 서로 달라질 수 있으므로 대조하고, 다음 재부팅 후 실제 체인도 다시 확인하세요.

노드 자체 점검으로 이를 확인할 수 있습니다. 변경 직후의 시간을 기록하고 새 세션을 기다린 다음 그 시간 이후의 로그만 읽어 이전 성공 기록이 대신 답하지 않게 하세요:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

`All ports [...] are reachable`이 표시되어야 합니다. 이 줄은 대괄호 안의 포트를 의미하므로 범위와 비교하세요.

**확인하세요.** 세션이 몇 번 지난 후 노드를 실행하는 머신에서 다음을 실행하세요:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true`는 구매자의 패킷이 포워딩을 통해 노드에 도달한다는 뜻입니다. 세션이 작동한다는 증거는 아닙니다. 노드의 응답이 광고한 포트에서 나가야 하는데, UDP 소스 포트를 다시 쓰는 라우터는 이 줄이 `true`로 남아 있어도 이를 망가뜨립니다([UDP 소스 포트를 다시 쓰는 라우터](#routers-that-rewrite-udp-source-ports) 참고). `Method:manual Success:false` 줄만 있고 각 줄 뒤에 `Method:holepunching`이 따라오는 경우에만 포워딩이 작동하지 않는다는 뜻입니다. 노드의 `/nat/type`은 포워딩 작동 여부와 상관없이 계속 `prcone`을 보고하므로 이를 기준으로 삼지 마세요.

CashPilotClub도 30분마다 이를 점검합니다. 최근 6시간 동안 직접 연결이 최소 다섯 번 실패하고 성공이 한 번도 없었던 노드는 대시보드의 **Needs fixing** (수정 필요) 아래에 포워딩할 범위와 주소와 함께 표시됩니다. 세션이 직접 연결되면 항목이 자동으로 사라집니다. 아직 세션이 없는 노드는 표시되지 않습니다. 대시보드는 1시간마다 또는 열 때 목록을 새로 고칩니다.

같은 30분 주기 점검에서 워커는 노드 자체에 Mysterium 모니터링 상태와 마지막으로 완료된 세션 다섯 개를 읽기 전용으로 요청합니다. 모니터링 상태가 `failed`이거나 그 다섯 세션이 각각 데이터를 전혀 전송하지 않은 채 약 1분 후 끝났을 때 노드를 **Needs fixing** (수정 필요) 아래에 표시합니다. `/dev/net/tun`이나 `SETUID`/`SETGID` 누락 가능성을 배제했다면 두 경우 모두 다음 섹션의 문제를 가리킵니다.

### UDP 소스 포트를 다시 쓰는 라우터 { #routers-that-rewrite-udp-source-ports }

**증상.** 노드가 온라인이고 포트 점검에 `All ports [...] are reachable`이 표시되며 로그에 `Method:manual Success:true`가 나타나는데도 아무것도 벌지 못합니다. 모든 세션이 약 60초 후 양방향 모두 0바이트로 끝납니다:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status`는 `{"status":"failed"}`로 응답하고, `/node/monitoring-agent-statuses`는 `tun_device_problem` 없이 `connect_fail`을 보여 주며, 노드의 STUN 점검은 정상일 때 `full`이 나오는 자리에 `NATType:restricted`를 기록합니다(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`). Mysterium의 디스커버리는 대부분의 구매자에게 노드 제공을 중단합니다. `SETUID`/`SETGID`나 `/dev/net/tun`이 없을 때도 거의 같아 보이므로 먼저 [아래 섹션](#running-but-not-earning-monitoring-failed-quality-0)으로 이를 배제하세요.

**원인.** 머신 앞의 라우터가 인바운드 트래픽 후에 켜지는 주소 종속 매핑을 사용합니다. 외부 포트 P로 아무것도 들어오지 않은 동안에는 P에서 나가는 흐름이 포트 번호를 유지합니다. 외부에서 P로 패킷이 하나라도 도착하면, 이후 P에서 다른 주소로 나가는 모든 흐름은 소스 포트가 바뀐 채 나갑니다. 패킷이 실제 대상에 도달하는지와 무관하게 일어나며, 호스트 방화벽이 버리는 포트도 영향을 받습니다.

모든 Mysterium 세션이 바로 이 동작을 합니다. 세션 전에 노드의 포트 점검이 에코 서버에서 세션 포트로 패킷을 들여보내므로 이제 그 포트가 표시됩니다. 노드가 그 포트에서 구매자에게 응답하면 라우터가 응답의 소스 포트를 다시 쓰고, 구매자 클라이언트는 노드가 제안하지 않은 포트에서 왔으므로 이를 버립니다. 세션은 설정되지만 한 바이트도 전송하지 못하고 시간이 초과됩니다. 인바운드는 계속 작동하므로 인바운드만 테스트하는 모든 점검은 통과합니다. `UDP_PORTS` 범위를 넓혀도 도움이 되지 않습니다. 각 세션이 사용하기 전에 자체 포트를 표시하기 때문입니다.

이런 장비 중 일부(흔히 라우터가 내장된 ISP 광단말 장치)는 나가는 UDP 포트를 쌍으로 예약하기도 합니다. 포트 P를 매핑할 때 P XOR 1도 점유하고(23000과 23001, 23002와 23003), 나중에 짝 포트에서 나가는 흐름은 무작위 포트로 나갑니다. 이는 실제 현상이지만 부차적입니다. 이것만으로는 포트의 몇 퍼센트만 바뀌었고 넓은 범위에서는 거의 바뀌지 않았습니다.

**확인하기.** 결정적인 테스트는 다른 네트워크에서 포트로 패킷 하나를 들여보낸 다음, 같은 포트에서 나가는 흐름을 공용 STUN 서버가 어떤 포트로 보는지 묻는 것입니다. 노드가 `UDP_PORTS`의 모든 포트를 점유하므로 노드를 몇 분간 멈추고, 홈 네트워크 밖의 두 번째 머신(휴대전화 핫스팟, VPS, 지인의 회선)이 필요합니다. CashPilotClub에는 Python 3 외에 의존성이 없는 STUN 측 테스트용 작은 스크립트가 포함되어 있습니다: [`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py). Docker Engine이 있는 Linux 호스트에서 실행하세요. Docker Desktop(macOS, Windows)은 모든 컨테이너 앞에 자체 NAT을 두어 라우터 동작과 무관하게 모든 포트를 다시 씁니다.

1. 라우터 상태가 새로 만들어진 동안 내려받을 것이 없도록 노드 머신에서 스크립트와 이미지를 먼저 받으세요:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. `UDP_PORTS`에서 홀수 포트 두 개(예: `23011`과 `23021`)를 고르고 CashPilotClub 대시보드의 **Stop** (중지)으로 노드를 멈추세요. 단순한 `docker stop`은 사용자가 의도한 중지로 기록되지 않으므로 테스트 도중 워커가 노드를 다시 시작할 수 있습니다. 홀수 포트를 고르는 이유는 스크립트가 각 쌍의 홀수 포트를 먼저 테스트하기 때문입니다. 짝수 짝 포트는 두 번째로 테스트하며 아래의 쌍 효과로 외부 패킷 없이도 그 포트가 바뀔 수 있습니다.
3. 외부 머신에서 공인 주소의 `23021`로 패킷 하나를 보내세요(`23011`에는 아무것도 보내지 않음): `echo x | nc -u -w1 <your public IP> 23021`. `nc`는 패킷 도착 여부를 알 수 없습니다. 확실히 하려면 보내는 동안 노드 머신에서 `sudo tcpdump -ni any -c 1 udp port 23021`로 확인하세요. 아무것도 나타나지 않으면 패킷이 잘못된 주소로 갔거나 포워딩이 그 포트를 포함하지 않는 것이며, 두 포트가 모두 `kept`로 나와도 아무것도 증명하지 못합니다.
4. 1분 이내에 노드 머신에서 호스트 네트워크의 두 쌍 모두에 대해 스크립트를 실행하세요:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. 대시보드의 **Start** (시작)로 노드를 다시 시작하세요.

두 홀수 포트만 읽으세요. 이런 매핑을 쓰는 라우터에서는 `23021`이 `REWRITTEN`으로, `23011`이 `kept`로 돌아옵니다. 정상 라우터에서는 둘 다 번호를 유지합니다. `23011`도 바뀌었다면 다른 홀수 포트 두 개로 2~5단계를 다시 실행하세요. 3단계의 `nc`와 `tcpdump` 명령에는 새 포트를 넣고, 4단계의 각 `--start`에는 두 포트 각각의 바로 아래 짝수를 지정하세요. `UDP_PORTS` 범위에 이 포트들이 없을 때도 마찬가지입니다. 모든 포트가 바뀌어 돌아온다면 모든 포트를 다시 쓰는 무언가가 있는 것이니 아래를 참고하세요.

인바운드 패킷 없이 실행하면 스크립트는 부차적인 쌍 효과만 찾습니다. 그 용도라면 노드가 실행 중인 상태로 노드의 네트워크 네임스페이스 안에서도 작동합니다:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

포트도 쌍으로 묶는 라우터에서는 각 쌍의 짝수 포트가 바뀌어 돌아옵니다:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

정상 회선에서는 모든 포트가 자체 번호로 돌아옵니다. 모든 포트가 바뀌어 돌아오면 스크립트가 이를 별도로 알려 줍니다. 이는 모든 포트를 다시 쓰는 NAT(대칭형 NAT, 캐리어급 NAT, VPN 또는 Docker Desktop 자체 NAT)입니다. 이 테스트는 포워딩이 없는 포트만 측정하므로 `UDP_PORTS` 포워딩이 노드에 도달하는지는 알려 주지 않습니다. 그것은 노드 자체 포트 점검이 알려 줍니다. 캐리어급 NAT 뒤에서는 어떤 포워딩도 도달하지 않으며, VPN 뒤에서는 제공업체가 UDP 포트를 사용자에게 포워딩하는 경우에만 도달합니다. 스크립트는 모든 쌍을 테스트하고 모든 포트가 번호를 유지하면 0으로, 하나라도 바뀌면 1로, 응답한 STUN 서버가 없으면 2로 종료합니다. 바뀐 것은 없지만 일부 쌍을 완전히 테스트하지 못한 경우(바인드되지 않았거나 응답을 받지 못한 포트)에는 3으로 종료하므로 결과가 쌍 효과를 설명하지 못하며, 다른 `--start`로 다시 실행해야 합니다. `--start`와 `--pairs`가 유효한 포트를 지정하지 않으면 4로, 머신이 소켓을 열지 못하면 5로 종료합니다. Google의 STUN 서버를 먼저 시도하고 Google이 응답하지 않으면 Cloudflare를 시도합니다. 공용 STUN 서버에 패킷 몇 개만 보낼 뿐 노드는 건드리지 않습니다. `--start`는 테스트할 첫 포트를 고릅니다(기본값 34100). 노드가 `UDP_PORTS`의 포트를 점유하므로 그 범위 밖으로 지정하세요.

**호스트 자체 NAT 배제하기.** 컨테이너 패킷도 라우터에 도달하기 전에 호스트의 Docker NAT를 통과합니다. 이 NAT은 두 흐름이 같은 포트에서 충돌하지 않는 한 소스 포트를 유지합니다. 충돌은 드물지만, 그러면 다른 포트를 선택하므로 라우터가 정상이어도 스크립트가 `REWRITTEN`을 보고합니다. 라우터의 재작성은 반복되지만 충돌은 반복되지 않으므로 스크립트를 두 번 실행하세요. 위의 결정적인 테스트는 호스트 네트워크에서 실행되며 Docker NAT를 전혀 통과하지 않습니다. 이를 직접 보려면 실행 후 1분 이내에 호스트의 연결 테이블을 확인하세요(호스트에서 root로, `conntrack` 도구 설치 필요):

```bash
conntrack -L -p udp --orig-port-src 34100
```

줄의 후반부는 호스트가 예상하는 응답입니다. 그 `dport=`가 여전히 `34100`이면 호스트가 자체 포트로 패킷을 내보냈고 재작성은 그다음인 라우터에서 일어난 것입니다. 다르면 호스트 NAT이 변경한 것이며 테스트는 라우터에 관해 아무것도 말해 주지 않습니다.

**해결 방법.** 이런 종류의 라우터에서는 `UDP_PORTS` 범위를 넓혀도 도움이 되지 않습니다(*원인* 참고). 효과가 있는 방법은 다음과 같습니다:

1. **자체 라우터와 브리지 모드.** ISP 장비를 브리지 모드로 전환하고(일부 ISP는 ONT 모드 또는 "라우터 끄기"라고 부름), 소스 포트를 유지하고 엔드포인트와 독립적으로 매핑하는(흔히 엔드포인트 독립 매핑 또는 "풀 콘" NAT이라고 부름) 자체 라우터에서 NAT을 수행하세요. 대부분의 Linux 기반 라우터와 OpenWrt가 이에 해당합니다. 그런 다음 자체 라우터에서 `UDP_PORTS`를 포워딩하세요. ISP 장비 자체에 이런 이름의 설정이 있다면 켜는 것만으로 충분할 수도 있습니다. 비용: 집 전체 네트워크가 몇 분간 오프라인이 되며 ISP의 도움이 필요할 수 있습니다.

효과가 없었던 시도: 노드의 포트 점검 건너뛰기. 노드의 `config-mainnet.toml`에 `traversal = "holepunching"`을 설정하면 노드가 수동 방식과 포트 점검을 건너뛰고 홀 펀칭으로 대체합니다. 영향받은 노드에서 90분간 실행했을 때 모든 구성 교환에 `Method:holepunching Success:true`가 기록되었지만 구매자가 응답한 적이 없고 세션도 시작되지 않았으며 모니터링도 실패 상태로 남았습니다. 시도는 NATS를 통한 노드의 구성 응답 후, 피어 간 패킷이 오가기 전에 멈췄으므로 원인의 일부가 구매자 쪽에 있을 수도 있지만 아직 완전히 설명되지 않았습니다. 권장하지 않습니다.

변경 후 결정적인 테스트를 다시 실행하세요. 인바운드 패킷을 받은 포트가 번호를 유지하게 되면 Mysterium 모니터링이 몇 시간 안에 노드 점수를 다시 매기고 다음 세션이 데이터를 전송하며 **Needs fixing** (수정 필요) 항목이 자동으로 사라집니다.

### WebUI 주소 { #webui-address }

노드는 CashPilotClub의 차단벽이 쳐진 브리지에서 자체 네트워크 네임스페이스로 실행됩니다. WebUI는 그 네임스페이스 안의 모든 주소에서 수신 대기하며, 워커는 `UI_ADDRESS`의 호스트 주소에 포트 4449를 게시합니다. 기본값은 `127.0.0.1`뿐입니다. 머신 밖에서는 접근할 수 없으며 CashPilotClub에도 필요하지 않습니다. 워커는 컨테이너 안에서 노드 자체 Tequila API를 통해 노드의 잔액과 누적 수익을 읽습니다.

리버스 프록시를 앞에 두려면 프록시가 연결하는 주소 하나를 추가하고 `127.0.0.1`을 첫 번째로 유지하세요(예: `127.0.0.1,172.18.0.1`).

- **같은 머신의 Docker에 있는 프록시:** 프록시 Docker 네트워크의 게이트웨이(`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`). 그 네트워크의 컨테이너만 접근할 수 있습니다. 노드를 배포하기 전에 그 네트워크를 만드세요. Docker는 호스트에 없는 주소에 게시하기를 거부하며 배포가 실패합니다.
- **다른 머신에 있는 프록시:** 이 머신의 LAN 주소. 그러면 LAN의 모든 기기가 WebUI에 접근할 수 있습니다. 게시된 포트는 Docker 포워딩을 통과하므로 호스트 `INPUT` 규칙으로 제한되지 않습니다. `DOCKER-USER` 체인의 규칙으로 제한하거나 프록시를 같은 머신에 두세요.

`0.0.0.0`은 절대 사용하지 마세요. 머신의 모든 주소에 WebUI가 게시됩니다. Tequila API(4050)는 절대 게시되지 않으며 WebUI는 노드 내부에서 여기에 접근합니다.

다른 머신에서 WebUI 페이지가 계속 로딩만 된다면 경로상의 무언가가 요청을 조용히 버리는 것입니다. NAT, 포트 포워딩이 없는 하이퍼바이저 또는 방화벽일 수 있습니다. 브라우저는 시간이 초과될 때까지 기다립니다. 두 가지를 확인하세요. 첫째, 4449가 연 주소에 게시되어 있습니까(`docker ps`에 바인딩이 표시됨)? 게시되어 있지 않으면 일반 LAN에서는 즉시 "connection refused"가 나타나지만, 사이에 NAT이나 방화벽이 있으면 끝없는 대기로 바뀝니다. 둘째, 그 주소에 4449가 게시되어 있는데도 경로상의 방화벽이 버리는 것일 수 있습니다. `DOCKER-USER` 체인에서 허용하거나 하이퍼바이저에서 포워딩하세요. SSH 터널(`ssh -L 4449:127.0.0.1:4449 <host>` 다음 `http://127.0.0.1:4449`로 이동)은 두 문제를 모두 피합니다.

my.mystnodes.com의 **Node settings** (노드 설정) 버튼은 노드가 보고하는 로컬 IP로 연결됩니다. CashPilotClub 브리지의 노드에서는 보통 컨테이너 내부 주소이므로 버튼으로 WebUI를 열 수 없습니다. 대신 SSH 터널을 사용하세요([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

배포 양식에서 설정하고 해당 머신의 노드를 재배포하세요. 각 워커는 자체 값을 유지합니다. 루프백만으로 되돌리려면 `localhost`를 입력하세요. 미리 채워진 `127.0.0.1`은 변경하지 않은 것으로 처리되어 그 머신에 기록된 주소가 유지됩니다.

### 활동 페이지 { #activity-page }

노드에는 자체 네트워크 네임스페이스가 있으므로 [활동](../activity.md) 페이지는 다른 수익 앱처럼 이를 읽습니다. 노드가 VPN 고객을 위해 전달하는 트래픽은 그 네임스페이스 안에서 커널이 라우팅하며 여기에는 나타나지 않습니다.

## 문제 해결 { #troubleshooting }

### "실행 중이지만 수익이 없음": 모니터링 실패, 품질 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**증상.** 컨테이너가 실행 중이고 로그도 정상으로 보입니다. MystNodes에서 *"일시적으로 상태를 추적할 수 없습니다"*라는 이메일이 옵니다. 대시보드에 품질 점수가 표시되지 않고 수익도 변하지 않습니다.

**원인.** 노드가 VPN 인터페이스를 띄우지 못합니다. 두 가지 경우가 있으며 외부에서는 같아 보입니다. 노드는 여전히 시작하고 등록하고 네트워크에 스스로를 알리지만 트래픽을 전송하지 못합니다.

1. **컨테이너에 `/dev/net/tun`이 없습니다.** Mysterium은 이를 통해 `wireguard`와 `dvpn`을 제공합니다.
2. **컨테이너에 `SETUID`와 `SETGID` capability가 없습니다.** 노드는 root로 실행되지만 여전히 `sudo ip ...`와 `sudo iptables ...`로 인터페이스와 방화벽을 구성합니다. sudo는 그 과정에서 uid와 gid를 전환하며, `--cap-drop ALL`로 시작한 컨테이너는 이 두 capability를 다시 추가하지 않으면 그렇게 할 수 없습니다. 장치가 있고 정상이어도 노드가 이를 사용하지 못할 수 있습니다.

**확인하기.** 노드 자체에 물어보세요. Tequila API(4050)는 호스트에 게시되지 않으므로 컨테이너 안에서 요청하세요:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

장치가 없는 경우(원인 1)는 다음과 같이 보입니다:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

장치는 있지만 capability가 없는 경우(원인 2)에는 노드가 `connect_fail`만 보고합니다:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

두 경우 모두 `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status`가 `{"status":"failed"}`를 반환합니다.

그다음 각 원인을 확인하세요. 두 명령 모두 컨테이너 자체 제한 안에서 실행되므로 노드가 실패할 때 정확히 같이 실패합니다:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

원인 2는 시작할 때와 세션을 시도할 때마다 컨테이너 로그에도 나타납니다:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**해결 방법.** CashPilotClub이 컨테이너를 배포했다면 CashPilotClub v1.36.6 이상에서 **대시보드에서 Mysterium을 재배포**하세요. 워커도 같은 버전이어야 합니다. 대시보드는 **Needs fixing** (수정 필요) 아래에 노드와 **Redeploy** (재배포) 버튼을 표시합니다. 카탈로그가 장치와 capability를 선언하고 재배포가 둘 다 적용하며, `mysterium-data` 볼륨을 재사용하므로 노드 신원이 유지됩니다.

먼저 마운트를 확인하세요: `docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`. `bind`라고 표시되면 컨테이너가 CashPilotClub 밖에서 생성되거나 변경된 것이며, 재배포하면 다른 신원이 들어 있는 `mysterium-data` 볼륨으로 옮겨집니다. 그 컨테이너에는 아래 수동 단계를 사용하세요.

CashPilotClub 밖에서 만든 컨테이너는 장치와 세 capability를 갖춰 다시 만드세요. 컨테이너가 현재 사용하는 **같은** 데이터 디렉터리나 볼륨을 마운트하세요(`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`). 다른 것을 마운트하면 새 노드 신원이 시작됩니다.

```bash
docker create --name cashpilot-mysterium \
  --network cashpilot-isolated --restart no --runtime runc \
  -p 127.0.0.1:4449:4449 -p 23000-23029:23000-23029/udp \
  --cap-drop ALL --cap-add NET_ADMIN --cap-add SETUID --cap-add SETGID \
  --device /dev/net/tun \
  --security-opt no-new-privileges:true \
  -v /path/to/your/myst/data:/var/lib/mysterium-node \
  mysteriumnetwork/myst:1.39.9-alpine \
  --ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 \
  --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 \
  --udp.ports=23000:23029 \
  service --agreed-terms-and-conditions
```

리버스 프록시가 이 노드의 WebUI에 접근한다면 프록시가 연결하는 각 주소에 `-p <address>:4449:4449`를 추가하세요. 워커의 보호는 CashPilotClub이 배포한 노드에만 적용되므로, 이 수동 컨테이너는 시작되지 않은 채 생성되며 재시작 정책도 없습니다. 워커가 차단벽을 설치하기 전에 Docker가 이를 시작해서는 안 됩니다. 지금과 재부팅할 때마다 차단벽의 호스트 규칙이 있을 때만 시작하세요(nftables 백엔드; `iptables-legacy` 백엔드에서는 대신 `sudo iptables-legacy -t mangle -S CP-IN | grep -q host`로 테스트):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

이것은 워커처럼 모든 규칙이 아니라 테이블이 있는지만 확인합니다. 대시보드에서 재배포해도 이 컨테이너를 인수하지 않습니다. Docker 소켓 프록시 뒤의 워커는 자신이 시작하지 않은 컨테이너를 중지하거나 제거할 수 없으므로, 이 컨테이너를 직접 제거할 때까지 재배포가 실패합니다. 워커가 배포하는 노드는 `mysterium-data` 볼륨에 신원을 보관하므로, 그 볼륨에 이미 이 노드의 데이터가 있지 않다면 새 노드가 됩니다.

적용되었는지 확인하세요:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**신원은 안전합니다.** 신원은 컨테이너가 아니라 마운트된 데이터 디렉터리(`/var/lib/mysterium-node/keystore/`)에 있으므로, 컨테이너를 다시 만들어도 같은 노드 신원과 누적된 평판이 유지됩니다. `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`로 확인하세요(Tequila API는 노드 내부에서만 수신 대기). 주소가 바뀌지 않아야 합니다.

**호스트에서는** `/dev/net/tun`이 있어야 합니다(`ls -l /dev/net/tun`). 없다면 `modprobe tun`으로 모듈을 로드하세요.

수정 후 MystNodes 자체 모니터링이 노드 점수를 다시 매기는 데는 시간이 걸립니다. 노드 자체 `monitoring-agent-statuses`가 아닌 대시보드를 기준으로 판단하기 전에 몇 시간을 기다리세요.

> **카탈로그에서 수정되었습니다.** v1.5.1부터 `/dev/net/tun`을, v1.36.6부터 `SETUID`와 `SETGID` capability를 선언했으므로 CashPilotClub이 배포하는 컨테이너는 이를 모두 받습니다. 그전에 배포된 컨테이너는 UI에서 재배포할 때까지 이전 형태를 유지합니다.
