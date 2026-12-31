---
source_hash: 0aca8b8904ef
---
# 앱 스토어 { #app-stores }

여러 홈 서버 시스템의 앱 스토어에서 CashPilotClub을 설치할 수 있습니다.
로컬 워커가 포함된 패키지는 대시보드(`drumsergio/cashpilot`)와 워커
(`drumsergio/cashpilot-worker`)를 설치하며, 워커는 서비스 컨테이너를
시작하고 중지합니다. Unraid 템플릿, Umbrel 앱, 그리고 CasaOS 패키지와 Runtipi 패키지는
`docker-compose.yml`의 Docker 소켓 프록시도 함께 설치하므로, 그 워커는
원시 Docker 소켓을 절대 보유하지 않습니다. TrueNAS 앱, Cosmos 등록 항목,
CasaOS 앱 스토어에 열려 있는 풀 리퀘스트의 패키지는 여전히 워커에 Docker
소켓을 직접 마운트합니다.

어느 스토어를 쓰든 대시보드는 LAN이나 VPN 안에 두십시오. 대시보드는 워커에
명령할 수 있고, 워커는 호스트의 Docker를 조작합니다. 워커가 소켓을 직접 보유하는
경우, 이는 호스트의 root 권한과 같습니다.

## 현재 등록됨 { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid에는 라이선스가 필요합니다. 아직 없다면 저희 [추천 링크](https://unraid.net/pricing?via=b4de8c)를 통해 구입할 수 있습니다. 추천 링크: CashPilotClub이 수수료를 받을 수 있으며, 사용자에게 추가 비용은 발생하지 않습니다.

Apps 탭에서 **CashPilot**을 검색하고 세 템플릿을 설치하십시오:
`cashpilot`(대시보드), `cashpilot-socket-proxy`, `cashpilot-worker`입니다.

1. `cashpilot-socket-proxy`(`drumsergio/cashpilot-socket-proxy`)를 설치합니다. `/var/run/docker.sock`을 읽기 전용으로 마운트하는 유일한 컨테이너이며, 네트워크가 없고 sockguard 정책과 그 다이제스트가 이미지에 내장되어 있습니다.
2. `cashpilot`을 설치한 다음 `cashpilot-worker`를 설치합니다. 두 곳에 같은 `CASHPILOT_API_KEY`를 설정합니다. 워커와 프록시는 호스트 폴더 `/var/run/cashpilot-docker`를 공유하며, 프록시는 여기서 필터링된 소켓을 제공하고 `policy.digest`를 씁니다.

새로 설치한 경우 워커는 기본적으로 수익 앱을 LAN으로부터 차단벽으로 격리합니다(**LAN isolation**이
`auto`). **Settings**, **Docker**, **Preserve user defined networks**를
**Yes**로 설정하십시오. 그렇지 않으면 재부팅할 때마다 워커가 수익 앱을 다시 옮길 때까지
수익 앱이 중단된 상태로 남습니다.

프록시 도입 이전의 설치는 워커가 계속 원시 소켓을 사용합니다.
Community Applications는 설치된 컨테이너를 절대 변경하지 않기 때문입니다. 옮기려면:

1. `cashpilot-worker`를 중지하십시오.
2. 이전 워커가 만든 것에 레이블을 붙여, 워커가 프록시 뒤에서도 계속 관리할 수
   있게 하십시오. 이 명령은 원시 소켓으로 한 번 실행되고 종료됩니다:

   이 예시는 업그레이드 전 마이그레이션에 3.x 워커를 사용합니다.
   4.0 워커도 이 마이그레이션을 실행합니다. 4.0 워커의 `python -m app.owner_migrate`
   명령은 `cashpilot migrate-owners`를 호출합니다.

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

https://github.com/GeiserX/CashPilot/tree/main/unraid 의 템플릿은 대시보드, 소켓 프록시, 워커를 정확한 릴리스로 고정합니다. 설치된 컨테이너는 저장된 이미지 태그를 유지합니다. 업그레이드하려면:

1. 먼저 백업합니다. [변경하기 전에 백업하기](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything)를 따르십시오. 자동 백업은 데이터와 같은 디스크에 있으므로 이 백업을 대신하지 못합니다. Unraid에서는 대시보드 컨테이너의 이름이 `cashpilot`입니다. 백업 명령에 `cashpilot-ui`라고 나오면 `cashpilot`으로 바꿔 쓰십시오. `docker compose stop`을 사용하는 단계에서는 대신 **Docker** 페이지에서 컨테이너를 중지하십시오.
2. `cashpilot-worker`를 중지합니다.
3. 대시보드의 **Repository**(`drumsergio/cashpilot:X.Y.Z`)를 대상 버전으로 설정하고 **Apply**를 클릭합니다.
4. `cashpilot-socket-proxy`를 편집하고 **Repository**(`drumsergio/cashpilot-socket-proxy:X.Y.Z`)를 대상 버전으로 설정한 뒤 **Apply**를 클릭합니다. (3.x에서 업그레이드하는 경우 **Post Arguments** `serve --config /config/sockguard.yaml`도 비우고 더 이상 쓰지 않는 `/config` **Policy** 경로를 제거합니다. `UPGRADING.md`를 참조하십시오.)
5. `cashpilot-worker`를 편집하고 **Repository**(`drumsergio/cashpilot-worker:X.Y.Z`)를 같은 버전으로 설정한 뒤 **Apply**를 클릭합니다.
6. 다른 호스트에도 워커가 있다면 백업 과정에서 그 워커들도 중지되었습니다. 업그레이드하고 다시 시작하십시오: [각 워커와 소켓 프록시 업그레이드](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub은 TrueNAS **community** 트레인에 있습니다. Apps를 열고 Discover Apps로
이동한 다음 **CashPilot**을 검색하십시오.

앱 정의는
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot)에서 관리되며
정확한 이미지 다이제스트를 고정합니다. TrueNAS 자체 봇이 이를 새 릴리스로 옮기므로,
최신 CashPilotClub보다 몇 릴리스 뒤처질 수 있습니다.

현재 이 앱의 워커는 소켓 프록시 없이 Docker 소켓을 직접 마운트합니다. TrueNAS
카탈로그는 이 앱 하나만을 위한 프록시를 거절했습니다
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)). 카탈로그에서 Docker 소켓을
사용하는 모든 앱에 하나의 소켓 프록시 설계를 적용하기를 원하기 때문입니다. 그것이 마련될 때까지
프록시를 원한다면 Docker Compose로 설치하십시오
([시작하기](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub은 Cosmos ServApps 마켓에 **CashPilot**이라는 이름으로 있습니다.
등록 항목은 마켓 자체 저장소인
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot)에 있으며,
현재 저희의 다른 설치 방법보다 뒤처져 있습니다:

- `drumsergio/cashpilot:latest`와 `drumsergio/cashpilot-worker:latest`를 실행하므로,
  설치 시점에 그 태그가 가리키는 빌드가 그대로 설치됩니다.
- 소켓 프록시 없이 워커에 `/var/run/docker.sock`을 직접 마운트합니다.
  이 경우 워커는 호스트의 root 권한을 가집니다.

소켓 프록시를 추가하고 이미지 태그를 고정하는 풀 리퀘스트가 검토를 기다리고
있습니다([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
병합되기 전까지는 대신 Docker Compose로 설치하십시오
([시작하기](getting-started.md)).

### Umbrel { #umbrel }

umbrelOS에 GeiserX 커뮤니티 앱 스토어를 추가하십시오. App Store를 열고
**⋯** 메뉴를 클릭한 다음 **Community App Stores**를 선택하고 아래 주소를 붙여 넣으십시오:
https://github.com/GeiserX/umbrel-app-store

그런 다음 그 스토어에서 CashPilotClub을 설치하십시오. 대시보드, Docker 소켓 프록시,
그리고 `umbrel`이라는 이름의 워커가 설치되므로 Umbrel 자체에 수익 앱을 배포할 수
있습니다. 프록시만 umbrelOS의 Docker 소켓을 읽기 전용으로 마운트하며, 수익 앱은
차단벽으로 LAN과 Umbrel로부터 격리됩니다. Umbrel은 워커를 앱과 함께
업데이트합니다. 다른 머신의 워커는 플릿 페이지에서 연결할 수 있습니다.

처음 열 때 Umbrel에 표시되는 비밀번호를 CashPilotClub 설정 토큰으로 사용하십시오.
그런 다음 CashPilotClub 소유자 비밀번호를 직접 정하십시오.

앱을 제거하기 전에 대시보드에서 각 수익 앱을 제거하십시오.
umbrelOS는 수익 앱을 제거할 수 있는 단계 없이 앱을 제거하므로, 수익 앱은
차단벽을 유지해 주는 워커 없이 계속 실행됩니다.
[CashPilotClub 완전히 제거하기](uninstall.md#umbrel)를 따르면 남아 있는 수익 앱이 제거됩니다.

## 검토 대기 중 { #waiting-for-review }

### CasaOS { #casaos }

CasaOS 앱 스토어에 대한 풀 리퀘스트가 열려 있습니다:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

병합되기 전까지는 사용자 지정 앱으로 설치하십시오. CasaOS에서 App Store를 선택하고,
Custom Install, Import를 차례로 선택한 다음 아래 파일의 내용을 붙여 넣으십시오:
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

CasaOS 0.4.5 이상을 사용하십시오.

그 파일은 대시보드, 소켓 프록시, 워커를 정확히 같은 릴리스로 고정합니다.
세 태그를 모두 똑같이 맞춰 두십시오. 프록시 이미지에는 해당 워커용 정책이
포함되어 있습니다.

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
