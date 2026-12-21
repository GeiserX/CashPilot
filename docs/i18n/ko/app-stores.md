---
source_hash: 66d4fbfd102f
---
# 앱 스토어 { #app-stores }

여러 홈 서버 시스템의 앱 스토어에서 CashPilotClub을 설치할 수 있습니다.
로컬 워커가 포함된 패키지는 대시보드(`drumsergio/cashpilot`)와 워커
(`drumsergio/cashpilot-worker`)를 설치하며, 워커는 서비스 컨테이너를
시작하고 중지합니다. Unraid 템플릿과 CasaOS 패키지, Runtipi 패키지는
`docker-compose.yml`의 Docker 소켓 프록시도 함께 설치하므로, 그 워커는
원시 Docker 소켓을 절대 보유하지 않습니다. TrueNAS 앱과
CasaOS 앱 스토어에 열려 있는 풀 리퀘스트의 패키지는 여전히 워커에 Docker
소켓을 직접 마운트합니다.

어느 스토어를 쓰든 대시보드는 LAN이나 VPN 안에 두십시오. 대시보드는 워커에
명령할 수 있고, 워커는 호스트의 Docker를 조작합니다. 워커가 소켓을 직접 보유하는
경우, 이는 호스트의 root 권한과 같습니다.

## 현재 등록됨 { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid에는 라이선스가 필요합니다. 아직 없다면 저희 [추천 링크](https://unraid.net/pricing?via=b4de8c)를 통해 구입할 수 있습니다. 추천 링크: CashPilotClub이 라이선스 가격의 10%를 받으며, 사용자에게는 추가 비용이 없습니다.

Apps 탭에서 **CashPilotClub**을 검색하고 세 템플릿을 설치하십시오:
`cashpilot`(대시보드), `cashpilot-socket-proxy`, `cashpilot-worker`입니다.

1. `cashpilot-socket-proxy`(`drumsergio/cashpilot-socket-proxy`)를 설치합니다. `/var/run/docker.sock`을 읽기 전용으로 마운트하는 유일한 컨테이너이며, 네트워크가 없고 sockguard 정책과 그 다이제스트가 이미지에 내장되어 있습니다.
2. `cashpilot`을 설치한 다음 `cashpilot-worker`를 설치합니다. 두 곳에 같은 `CASHPILOT_API_KEY`를 설정합니다. worker와 프록시는 호스트 폴더 `/var/run/cashpilot-docker`를 공유하며, 프록시는 여기서 필터링된 소켓을 제공하고 `policy.digest`를 씁니다.

워커는 기본적으로 수익 앱을 LAN으로부터 차단벽으로 격리합니다(**LAN isolation**이
`auto`). **Settings**, **Docker**, **Preserve user defined networks**를
**Yes**로 설정하십시오. 그렇지 않으면 재부팅할 때마다 워커가 수익 앱을 다시 옮길 때까지
수익 앱이 중단된 상태로 남습니다.

프록시 도입 이전의 설치는 워커가 계속 원시 소켓을 사용합니다.
Community Applications는 설치된 컨테이너를 절대 변경하지 않기 때문입니다. 옮기려면:

1. `cashpilot-worker`를 중지하십시오.
2. 이전 워커가 만든 것에 레이블을 붙여, 워커가 프록시 뒤에서도 계속 관리할 수
   있게 하십시오. 이 명령은 원시 소켓으로 한 번 실행되고 종료됩니다:

   이 단계는 3.x 마이그레이터를 실행하므로 워커 태그 `3`(최신 3.x 릴리스)을 사용합니다. 4.x 워커 이미지에는 포함되어 있지 않습니다.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   이 명령은 옮기는 각 볼륨의 사본을 `<volume>-pre-isolation`으로 보관합니다.
   성공했는지 확인하십시오: 바로 다음에 실행한 `echo $?`가 `0`을 출력해야 합니다. 다른 값을
   출력하면 명령의 출력을 읽고 원인을 고친 다음 같은 명령을 다시
   실행하십시오. 각 단계는 `cashpilot-migrate`
   폴더에 기록되므로, 다시 실행하면 실패한 실행이 시작한 작업을 마무리합니다. 명령이
   `0`으로 종료될 때까지 프록시를 설치하지 마십시오.

   그런 다음 출력의 마지막 줄을 읽으십시오. *Migration complete*는
   워커가 프록시 뒤에서 모든 것을 관리할 수 있다는 뜻입니다. *Migration done, with N
   thing(s) left as they were*는 명령이 옮길 수 없는 것을 발견했다는 뜻입니다.
   예를 들어 워커가 배포하지 않은 컨테이너도 함께 사용하는 볼륨이나 네트워크가 그렇습니다.
   그 위의 줄들이 각 항목과 그것을 해제하는 명령을 알려 줍니다. 마지막 줄이
   *Migration complete*가 될 때까지 그 명령들과 마이그레이션을 다시 실행하십시오.
   그대로 둔 항목은 계속 작동하지만, 워커가 프록시 뒤에서 관리할 수는 없습니다.
3. 위와 같이 `cashpilot-socket-proxy`를 설치하십시오.
4. `cashpilot-worker`를 편집합니다. **Docker Socket** 경로를 제거하고, 현재 템플릿에서 **Filtered socket** 경로, `DOCKER_HOST`, 추가 매개변수 `--label cashpilot.deployed-by=worker`를 추가합니다. 또는 컨테이너를 제거하고 같은 **Data** 폴더로 템플릿을 다시 설치합니다. **Repository**(`drumsergio/cashpilot-worker:X.Y.Z`)를 프록시와 같은 `X.Y.Z` 버전으로 설정합니다. 대시보드의 **Repository**를 `drumsergio/cashpilot:X.Y.Z`로 설정합니다.

https://github.com/GeiserX/CashPilot/tree/main/unraid 의 템플릿은 대시보드, 소켓 프록시, worker를 정확한 릴리스로 고정합니다. 설치된 컨테이너는 저장된 이미지 태그를 유지합니다. 업그레이드하려면:

1. `cashpilot-worker`를 중지합니다.
2. `cashpilot-socket-proxy`를 편집하고 **Repository**(`drumsergio/cashpilot-socket-proxy:X.Y.Z`)를 대상 버전으로 설정한 뒤 **Apply**를 클릭합니다. 3.x에서 업그레이드하는 경우 **Post Arguments**(`serve --config /config/sockguard.yaml`)도 비우고 더 이상 쓰지 않는 `/config` **Policy** 경로를 제거합니다. 단계는 UPGRADING.md에 있습니다: https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. `cashpilot-worker`를 편집하고 **Repository**(`drumsergio/cashpilot-worker:X.Y.Z`)를 같은 버전으로 설정한 뒤 **Apply**를 클릭합니다.
4. 대시보드의 **Repository**(`drumsergio/cashpilot:X.Y.Z`)를 같은 버전으로 설정하고 **Apply**를 클릭합니다.

### TrueNAS SCALE { #truenas-scale }

CashPilotClub은 TrueNAS **community** 트레인에 있습니다. Apps를 열고 Discover Apps로
이동한 다음 **CashPilotClub**을 검색하십시오.

앱 정의는
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot 에서 관리되며
정확한 이미지 다이제스트를 고정합니다. TrueNAS 자체 봇이 이를 새 릴리스로 옮기므로,
최신 CashPilotClub보다 몇 릴리스 뒤처질 수 있습니다.

## 검토 대기 중 { #waiting-for-review }

### CasaOS { #casaos }

CasaOS 앱 스토어에 대한 풀 리퀘스트가 열려 있습니다:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

병합되기 전까지는 사용자 지정 앱으로 설치하십시오. CasaOS에서 App Store를 선택하고,
Custom Install, Import를 차례로 선택한 다음 아래 파일의 내용을 붙여 넣으십시오:
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

CasaOS 0.4.5 이상이 필요합니다. 그 릴리스부터 앱 관리자가 Docker Compose 2.23 위에서
작동하며, 이 버전은 파일에서 소켓 프록시의 정책을 읽습니다. 이전 버전은 정책을
버리므로, 그러면 워커가 Docker에 접근할 수 없습니다.

그 파일은 정확한 릴리스 하나를 고정합니다. 가져오기 전에 두 이미지 태그
(`drumsergio/cashpilot`와 `drumsergio/cashpilot-worker`)를
https://github.com/GeiserX/CashPilot/releases 의 최신 릴리스로 설정하십시오. 파일의
프록시 정책은 `main`을 따릅니다. 워커의 상태 페이지에 정책이 오래되었다고
표시되면 파일을 다시 가져오십시오.

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

Umbrel용 CashPilotClub 패키지는 Umbrel 앱 게이트웨이를 통해 대시보드를 설치합니다. 처음 열 때 Umbrel에 표시되는 비밀번호를 CashPilotClub 설정 토큰으로 사용하세요. CashPilotClub 소유자 비밀번호를 직접 정하세요. 서비스를 실행하려면 플릿 페이지에서 별도의 Linux 시스템 또는 가상 머신의 워커를 연결하세요.

## 준비됨, 아직 제출 전 { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

패키지는
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
에 준비되어 있지만 아직 Runtipi 앱 스토어에는 없습니다. 지금 사용하려면 Runtipi의
**Settings**, **App stores**에서 GeiserX 앱 스토어를 추가하십시오:
https://github.com/GeiserX/runtipi-appstore

그 스토어의 CashPilotClub 앱은 같은 소켓 프록시를 설치합니다. 이전 버전의 서비스 이름과
데이터 폴더를 유지하므로, 업데이트하면 이들을 그 자리에서 교체합니다.

## 그 밖의 시스템 { #other-systems }

그 밖의 시스템에서는 [시작하기](getting-started.md)에 나온 대로 저장소의
`docker-compose.yml`을 사용하십시오.
