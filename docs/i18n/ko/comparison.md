---
source_hash: db2bae11fa9c
---
# CashPilotClub 비교 { #how-cashpilot-compares }

이 페이지는 여러 패시브 인컴 앱을 Docker에서 실행하는 다른 오픈 프로젝트들과 CashPilotClub을 비교합니다. 모든 프로젝트는 2026-12-09에 확인했습니다. 확인한 것은 최신 커밋과 릴리스, 스타 수, 그리고 아직 시작하는 종료된 제공업체입니다. 같은 날 IGM과 CashFactory의 모든 셀도 다시 읽었습니다. money4band 열과 HA 애드온 열은 아래에 적은 릴리스를 설명하며, 이 릴리스들은 2026-11-04에 읽었습니다. CashPilotClub 열은 2026-11-28에, InternetIncome 열은 2026-12-09에 읽었습니다. 다른 프로젝트에 관한 각 셀은 근거가 된 파일을 고정된 커밋 기준으로 링크하므로, 직접 확인할 수 있습니다. 셀이 틀렸거나 오래되었다면 [이슈를 열어](https://github.com/GeiserX/CashPilot/issues) 주십시오.

## 비교한 프로젝트 { #projects-compared }

| 프로젝트 | 확인한 대상 | 2026-12-09 기준 스타 수 | 라이선스 |
|---|---|---|---|
| [money4band][m4b-tree] | 릴리스 5.0.0, 태그 커밋 `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | 릴리스 3.0.0-beta.10, 태그 커밋 `79f0193` (2026-12-04), 그리고 비공개 바이너리에 관한 README의 주장 | 245 | 독점, [자체 라이선스 v1.4][igm-license] |
| [InternetIncome][ii-tree] | `91c3389`의 `main` (2026-12-07) | 259 | LICENSE 파일 없음. [README][ii-license]는 원본 복사를 허용하고 수정본 배포를 금지합니다 |
| [CashFactory][cf-tree] | `0ff4bd0`의 `main` (2025-04-08) | 410 | [LICENSE][cf-license-file] 파일은 GPL-3.0이지만, [README][cf-license]는 수정본 배포를 금지합니다 |
| [home-assistant-passive-income][ha-tree] (HA 애드온) | 릴리스 2.0.6, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | `main`의 현재 카탈로그: CashPilotClub 열의 수치는 자동으로 생성되므로, 카탈로그가 바뀔 때마다 함께 바뀝니다 | 91 | GPL-3.0 |

money4band에는 확인 당시 코드 계열이 두 개 있었습니다. 기본 브랜치 `main` (`3bfafb1`)에는 4.x 코드가 있었고, 릴리스 5.0.0은 별도의 히스토리에서 빌드되었습니다. 그 뒤 `main`은 5.x로 옮겨 갔습니다. 현재 `main`은 `de001e9` (2026-11-23)에 있으며, 릴리스 5.1.2 이후 커밋 세 개가 더 있습니다. 이 페이지는 릴리스 5.0.0을 비교합니다.

IGM의 웹 UI, 플릿 관리, 설치 바이너리는 비공개 소스이며 저장소에 없습니다. 셀이 이들에 의존하는 경우 "README의 주장"이라고 적고 README의 해당 줄을 링크합니다. IGM 열의 나머지는 모두 저장소의 셸 스크립트와 compose 파일에서 가져왔습니다.

제외한 프로젝트: [earning-machine](https://github.com/jf-m/earning-machine)과 [passiveMachine](https://github.com/Xpl0itU/passiveMachine)은 2024년 이후 커밋이 없습니다. GitHub 검색에서는 앱을 둘 이상 실행하면서 유지 관리되는 다른 프로젝트를 찾지 못했고, 단일 앱 이미지만 찾았습니다.

## 요약 { #short-version }

- **InternetIncome, money4band, IGM, 그리고 v1.69.0부터 CashPilotClub은 프록시를 통해 여러 IP에서 벌 수 있습니다.** 앞의 세 프로젝트는 프록시마다 각 앱을 한 번씩 실행하며, 프록시는 InternetIncome의 주요 기능입니다. CashPilotClub은 워커에 이미 배포된 서비스의 추가 사본을 실행하며, 각 사본은 SOCKS5, HTTP CONNECT 또는 Tailscale 출구 노드 프록시를 거칩니다([프록시 사본](proxies.md)).
- **InternetIncome은 25개, IGM은 20개, CashPilotClub의 워커는 <!-- n:docker -->31<!-- /n -->개의 앱을 시작합니다.** CashPilotClub은 실행하지 않는 브라우저 확장 프로그램, 데스크톱, GPU 서비스도 추적하므로 전체적으로 더 많은 서비스(<!-- n:live -->63<!-- /n -->)를 추적합니다. v1.64.0부터는 직접 지정한 어떤 이미지든 [사용자 지정 서비스](custom-services.md)로 실행할 수도 있습니다.
- **money4band와 IGM은 일일 보상을 대신 수령하고, CashPilotClub은 그렇지 않습니다.** money4band와 IGM은 Watchtower로 앱 이미지를 최신 상태로 유지합니다. money4band에서는 Watchtower가 Docker 소켓을 가집니다. IGM에서는 IGM Guard가 전환을 마치면 Watchtower가 소켓 프록시를 거치고, Guard가 꺼져 있으면 소켓을 직접 가집니다. v3.2.1부터 CashPilotClub은 소켓 프록시를 거치는 자체 일일 점검을 갖추고 있습니다. 새 설치는 스스로 업데이트하고, 업그레이드 설치는 점검이 꺼진 상태로 시작합니다. 다이제스트로 고정된 이미지는 건너뜁니다. 새 빌드가 실패하면 이전 컨테이너를 다시 시작하고, 그것마저 실패하면 알려 줍니다.
- **여기서 제공업체 계정에서 잔액을 읽고 기록을 남기는 것은 CashPilotClub뿐입니다.** money4band 5.0.0은 사용자 계정이 아니라 자체 카탈로그의 추정치를 보여 줍니다. 나머지는 각 제공업체의 대시보드로 연결합니다.
- **여기서 여러 서버를 하나의 UI로 다루는 오픈 소스 프로젝트는 CashPilotClub뿐입니다.** IGM의 README는 플릿 관리를 주장하지만, 그 코드는 비공개 바이너리 안에 있습니다.
- **CashPilotClub(v1.70.0부터)과 IGM(3.0.0-beta.10부터, 2026-12-04)은 기본적으로 수익 앱 컨테이너를 사용자의 LAN에서 떼어 놓으며, 여기에는 한계가 있습니다.** IGM에서 이 기본값은 새 설치와 아직 IGM 앱이 없는 설치에 적용됩니다. 이미 IGM 앱을 실행하는 설치는 IGM Guard를 켤 때까지 꺼진 상태로 있습니다([릴리스 노트][igm-release], [코드][igm-guard-mode]). CashPilotClub에서는 새 설치와, Docker 기본 브리지에 수익 앱이 없는 업그레이드 설치에서 켜집니다. 수익 앱이 이미 그 브리지에 있는 업그레이드 설치는 격리를 켤 때까지 수익 앱을 그대로 두며, `CASHPILOT_CONTAINER_NETWORK`에 지정한 네트워크에는 CashPilotClub이 차단벽을 치지 않습니다([격리](isolation.md#modes)). 2.0.7부터 Mysterium도 차단벽 뒤에서 실행됩니다. 2.0.6까지 배포된 노드는 재배포할 때까지 차단벽 없이 호스트 네트워크에 남습니다([차단벽 뒤의 Mysterium](mysterium-fence.md)).
- **여기 있는 다른 모든 프로젝트는 2026년에 대역폭 공유를 종료한 IPRoyal Pawns를 아직도 시작합니다([Pawns][pawns-end]).** 종료된 제공업체를 IGM은 아직 5개, InternetIncome은 4개, money4band 5.0.0은 3개(5.1.2에서는 1개), CashFactory는 2개, HA 애드온은 1개 제공합니다([아래 행](#side-by-side)). CashPilotClub은 카탈로그를 계속 관리합니다. 종료된 것으로 표시한 모든 제공업체를 숨기고 배포를 거부합니다. [중단된 서비스](discontinued-services.md)에 그 대부분의 이유가 나와 있습니다. 매주 실행되는 점검이 작동을 멈춘 제공업체 링크를 찾습니다([워크플로][cp-liveness]).

## 나란히 비교 { #side-by-side }

CashPilotClub 열은 릴리스가 아니라 `main`의 현재 카탈로그를 설명합니다. 이 열의 수치는 카탈로그에서 생성되므로, 릴리스와 릴리스 사이에는 아직 릴리스되지 않은 코드를 설명할 수 있습니다. 이 열의 각 셀은 짧으며, 세부 정보와 코드 링크는 [표 아래의 참고 사항](#cashpilot-notes)에 있습니다. 다른 열은 위 표의 커밋을 설명합니다.

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | HA 애드온 |
|---|---|---|---|---|---|---|
| 시작할 수 있는 앱([집계 방법](#how-we-counted) 참고) | 워커가 실행하는 <!-- n:docker -->31<!-- /n -->개와 [사용자 지정 이미지](custom-services.md). 전체 추적 <!-- n:live -->63<!-- /n -->개 | 15개 ([카탈로그][m4b-catalog]). README는 35개라고 하는데, 여기에는 커뮤니티 앱과 제외된 앱이 [포함됩니다][m4b-readme-35] | 20개 ([apps.json][igm-apps]) | 25개 ([스크립트][ii-script]) | 11개 ([compose 파일][cf-compose]) | 10개 ([애드온 폴더][ha-tree]) |
| 아직 시작하는 종료된 제공업체([집계 방법](#how-we-counted) 참고) | 없음. 종료, 고장 또는 제외로 표시된 제공업체는 숨겨지고 배포 시 거부됩니다([코드][cp-undeployable]) | 15개 중 3개: IPRoyal Pawns, BearShare, PacketShare ([카탈로그][m4b-catalog]). 릴리스 5.1.2는 BearShare와 PacketShare를 제외했고 Pawns는 아직 시작합니다([5.1.2][m4b-512-pawns]) | `apps.json`의 20개 중 5개: Pawns, Peer2Profit, SpeedShare, GagaNode, WizardGain ([앱][igm-apps]). compose 파일에는 BearShare와 PacketShare도 아직 정의되어 있어 모두 7개입니다([compose][igm-bearshare], [compose][igm-packetshare]) | 25개 중 4개: Pawns, PacketShare, Peer2Profit, WizardGain ([스크립트][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain]). Depin 블록은 2025년 8월에 노드 보상이 끝난 Gradient에도 로그인합니다([스크립트][ii-depin]) | 11개 중 2개: Pawns와 Peer2Profit ([compose][cf-dead]) | 10개 중 1개: Pawns ([애드온][ha-pawns]) |
| 설치 방법 | Docker Compose: UI 하나와 서버마다 워커 하나([플릿](fleet.md)) | compose 파일을 작성하는 Python CLI 또는 미리 빌드된 바이너리([릴리스][m4b-tree]) | 비공개 바이너리를 내려받는 `curl \| sh` 설치 프로그램([README][igm-install]). 같은 릴리스의 SHA256SUMS 파일로만 검증합니다([설치 프로그램][igm-installer-sums]) | `sudo docker run`을 호출하는 1,788줄짜리 bash 스크립트 하나([스크립트][ii-script]) | 정적 compose 파일과 sudo로 실행하는 `setup.sh` ([설정][cf-setup]) | Home Assistant 애드온 저장소. Home Assistant OS 또는 Supervised가 필요합니다 |
| 여러 서버, 하나의 화면 | 예([플릿](fleet.md)) | 아니요, 기기마다 스택 하나 | README는 예라고 주장하며, 비공개 바이너리 안에 있습니다([README][igm-features]) | 아니요 | 아니요 | 아니요 |
| 여러 프록시 또는 IP | 예, SOCKS5, HTTP CONNECT 또는 Tailscale 출구 노드 프록시를 거칩니다([프록시 사본](proxies.md), [참고 사항](#cashpilot-notes)) | 예([README][m4b-features], [코드][m4b-multiproxy]) | 예([README][igm-features], [compose][igm-proxy]) | 예, 주요 기능입니다([README][ii-readme-top]) | 아니요 | 아니요 |
| 수익 | <!-- n:collectors -->21<!-- /n -->개 수집기가 사용자의 제공업체 계정에서 잔액을 읽고 기록을 남깁니다 | 계정 데이터가 아니라 카탈로그 범위에서 나온 추정치([코드][m4b-earnings]) | 스크립트에서 찾지 못함 | 없음 | 없음 | 없음 |
| 지급 | 잔액이 줄면 지급을 제안하고, 확인하면 기록합니다([스키마][cp-payouts]) | 없음 | 없음 | 없음 | 없음 | 없음 |
| 일일 보상 수령 | 아니요 | 예, 사이드카([README][m4b-features]) | 예([README][igm-features], [compose][igm-sidecars]) | 아니요 | 아니요 | 아니요 |
| 저장된 자격 증명 | UI 데이터베이스에 암호화(Fernet). v3.1.0부터 키를 데이터 폴더 밖에, Docker secret으로 두거나 시크릿 관리자에서 가져올 수 있습니다([참고 사항](#cashpilot-notes)) | 암호화(Fernet). 키 파일은 데이터 디렉터리에 있습니다([코드][m4b-crypto]) | 암호화(openssl을 쓴 AES-256). 키 파일은 볼트 옆에 있습니다([코드][igm-encryptor]) | `properties.conf`에 평문. 일부 비밀번호는 `docker run` 인수로 전달됩니다([스크립트][ii-password-arg]) | `.env`에 평문([파일][cf-env]) | 애드온 옵션. Supervisor가 `/data/options.json`에 저장합니다([HA 문서][ha-options]) |
| 수익 앱 컨테이너 설정 | 카탈로그가 부여하는 것을 제외한 capability 제거, `no-new-privileges`, pids 제한, 특권 거부([참고 사항](#cashpilot-notes)) | 특권이 아닌 모든 서비스에 `no-new-privileges` ([코드][m4b-nnp]). 프록시 컨테이너는 `NET_ADMIN`을 가진 특권 컨테이너입니다([템플릿][m4b-tun]) | 앱 서비스에는 아무것도 설정하지 않음. Mysterium은 `NET_ADMIN`을 받습니다([compose][igm-hosting-myst]). 프록시 컨테이너는 `no-new-privileges`, pids 제한과 함께 `NET_ADMIN`을 받습니다([compose][igm-proxy]) | Ebesucher는 `seccomp=unconfined`로 실행됩니다([스크립트][ii-seccomp]). 프록시 컨테이너와 Mysterium은 `NET_ADMIN`을 받습니다 | 아무것도 설정하지 않음 | 특권, 호스트 네트워크, Docker API 접근을 요청하는 애드온이 없습니다([예시 설정][ha-config]) |
| Docker 소켓이 마운트되는 곳 | 모든 호출을 필터링하는 소켓 프록시와, 이전 설치를 옮길 때 한 번만 실행되는 컨테이너([참고 사항](#cashpilot-notes)) | Watchtower ([템플릿][m4b-watchtower]) | IGM Guard가 켜져 있으면(새 설치의 기본값): 내부 네트워크의 소켓 프록시(sockguard)이며, Watchtower가 이를 호출합니다([compose][igm-sockguard]). 이 전환이 실패하면 IGM이 그렇게 알리고 Watchtower는 원시 소켓을 유지합니다([코드][igm-guard-switch]). Guard가 꺼져 있으면: 원시 소켓을 가진 Watchtower ([compose][igm-watchtower-raw]). Watchtower의 루트 파일 시스템은 읽기 전용이며 `no-new-privileges`를 설정합니다([compose][igm-watchtower]) | 재시작 도우미 컨테이너 네 개([스크립트][ii-sock-helper])와 Watchtower ([스크립트][ii-watchtower]) | 모든 인터페이스의 포트 8000, 9000, 9443에 게시된 Portainer ([compose][cf-portainer]), 그리고 Watchtower 두 개([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | 없음 |
| 이미지 태그 | 워커가 배포할 수 있는 모든 카탈로그 수익 앱 이미지(<!-- n:docker -->31<!-- /n -->개 중 <!-- n:digest_pinned -->31<!-- /n -->개)가 다이제스트로 고정되며, 테스트가 이를 확인합니다([테스트][cp-pin-test]). [사용자 지정 서비스](custom-services.md)는 다이제스트 없는 태그를 쓸 수 있습니다 | 앱 이미지 15개 모두 `:latest` 사용([예시][m4b-image]). 프록시 컨테이너는 v2.6.0, Watchtower는 `:1`로 고정 | 대부분 태그가 없으므로 Docker가 `latest`를 사용합니다([compose][igm-hosting]). 일부 앱은 `apps.json`에서 태그를 받습니다. 예를 들어 모든 플랫폼에서 EarnApp의 `:alpine`, 그리고 Traffmonetizer의 ARM 태그입니다([앱][igm-apps]) | 대부분 `:latest` ([예시][ii-seccomp]). EarnApp은 `:lite`, Honeygain은 amd64에서 프록시를 거칠 때 0.6.6으로 고정([스크립트][ii-honeygain]), Traffmonetizer는 ARM에서 아키텍처별 태그, Watchtower는 `:nightly` | `:latest` 또는 태그 없음, EarnApp만 `:lite` ([compose][cf-compose]) | 애드온마다 버전 하나, 매일 실행되는 CI 작업이 올립니다([워크플로][ha-bump], [예시][ha-dockerfile]) |
| 앱 이미지 업데이트 | v3.2.1부터 플릿, 머신 또는 앱별로 설정하는 일일 점검: 끄기, 알림만 또는 자동 업데이트. 새 설치는 자동 업데이트로, 업그레이드 설치는 끄기로 시작합니다. 다이제스트로 고정된 이미지는 건너뜁니다. 새 컨테이너가 2분 안에 실패하면 이전 컨테이너로 교체되며, 이전 컨테이너가 시작되지 않으면 알려 줍니다([이미지 업데이트](image-updates.md), [코드][cp-image-updates]) | Watchtower ([템플릿][m4b-watchtower]) | 4시간마다 Watchtower ([compose][igm-watchtower]) | 켜면 하루에 한 번 Watchtower ([스크립트][ii-watchtower]) | Watchtower 두 개가 각각 앱 하나, PacketStream ([compose][cf-watchtower-ps])과 EarnFM ([compose][cf-watchtower-efm])만 맡습니다. 나머지 앱 9개는 업데이트되지 않습니다 | Home Assistant의 애드온 업데이트 |
| LAN 격리 | 새 Docker 설치에서 기본으로 켜지며, Podman에서는 아닙니다([격리](isolation.md#lan-isolation-by-default), [참고 사항](#cashpilot-notes)) | 자체 브리지 서브넷([설정][m4b-subnet]). LAN을 차단하지 않습니다 | IGM Guard. 3.0.0-beta.10부터 새 설치에서 기본으로 켜집니다. 방화벽 테이블이 사설 대역, tailnet 대역, 링크 로컬 메타데이터, 호스트로 가는 트래픽을 차단합니다([코드][igm-guard]). 이미 IGM 앱을 실행하는 설치는 직접 켤 때까지 꺼진 상태로 있습니다([코드][igm-guard-mode], [릴리스 노트][igm-release]) | 찾지 못함 | 찾지 못함 | 찾지 못함 |
| ARM | arm64 UI와 워커. 배포할 때마다 플랫폼을 확인합니다([ARM](arm.md)) | arm64 및 armv7 바이너리([릴리스][m4b-release]) | README는 amd64와 arm64, 제한이 있는 arm32를 주장하며, QEMU를 설정합니다([README][igm-arch]) | amd64 전용 이미지에는 binfmt 에뮬레이션이 필요합니다([README][ii-arm]) | README는 Raspberry Pi에서 작동하지 않는다고 합니다([README][cf-raspberry]) | 애드온마다 다름. ProxyRack은 amd64 전용입니다([설정][ha-proxyrack]) |
| UI | 웹 UI, 그리고 Desktop, Android, MCP, Home Assistant 클라이언트 | CLI, 메뉴, 기본적으로 127.0.0.1에 바인딩되는 로컬 웹 대시보드([코드][m4b-bind]) | CLI, 메뉴, 그리고 README에 따르면 LAN에서 접속할 수 있는 포트 4747의 웹 UI ([README][igm-webui]) | 없음, 스크립트 | 포트 80의 북마크 페이지와 Portainer ([README][cf-ui]) | Home Assistant 애드온 패널 |
| 최신 릴리스 | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20. 이 페이지는 5.0.0을 비교합니다 | 3.0.0-beta.10, 2026-12-04 | 버전이 붙은 릴리스 없음 | v1.10, 2024-07-17 | 2.0.10, 2026-11-17. 이 페이지는 2.0.6을 비교합니다 |
| 앱 외의 외부 호출 | 업데이트 확인, 공인 IP 조회, 환율, 온체인 잔액([참고 사항](#cashpilot-notes)) | 업데이트 확인용 GitHub 릴리스([코드][m4b-updater]). 이미지 태그 확인용 Docker Hub와 ghcr.io ([코드][m4b-registry]). IP 점검을 실행하면 공인 IP 확인용 `api.ipify.org`, `ifconfig.me` 또는 `icanhazip.com`, 그리고 IP 점수용으로 일반 HTTP를 쓰는 `ip-api.com` ([코드][m4b-ipscore]) | GitHub 릴리스([코드][igm-version]). 공인 IP 확인용 `api.ipify.org`, `ifconfig.me` 또는 `icanhazip.com` ([코드][igm-ifconfig]). IP 점수용으로 일반 HTTP를 쓰는 `ip-api.com` ([코드][igm-ipscore]). 비공개 바이너리는 확인하지 않았습니다 | 찾지 못함 | 찾지 못함 | 찾지 못함 |

### CashPilotClub 열에 대한 참고 사항 { #cashpilot-notes }

- **여러 프록시 또는 IP.** v1.69.0부터 CashPilotClub은 워커에 이미 배포된 서비스의 추가 사본을 실행하며, 각 사본은 자체 프록시를 거칩니다. SOCKS5와 HTTP CONNECT는 TCP만 전달합니다. 터널은 프록시 포트로 가는 TCP만 내보내므로 SOCKS5 UDP 릴레이는 버려집니다. Tailscale 출구 노드는 UDP도 전달합니다. 수익 앱은 터널 컨테이너의 네트워크 네임스페이스를 공유합니다([코드][cp-proxy-deploy]). 그 네임스페이스는 루프백, 터널, 그리고 터널 자신의 프록시 연결만 내보냅니다. 즉 프록시 주소와 포트로 가는 TCP, 또는 tailscaled가 표시한 패킷입니다([터널 방화벽][cp-tunnel-fw]). v3.2.1부터 `NET_ADMIN`, `NET_RAW` 또는 `/dev/net/tun`을 가진 사본은 내부 네트워크 위에 자체 네임스페이스를 받으며, 그 네임스페이스의 유일한 출구는 게이트입니다. 게이트는 그 규칙을 사본이 닿을 수 없는 게이트 자체의 네임스페이스에서 적용합니다([격리된 터널](proxies.md#copies-that-need-net_admin-or-net_raw)). 따라서 프록시가 죽으면 트래픽이 새지 않고 수익 앱이 멈춥니다([작동 방식](proxies.md#how-it-works)). 호스트 네트워킹, 게시된 포트, GPU, `/dev/net/tun` 외의 호스트 장치, 또는 `SYS_ADMIN`이 필요한 서비스나, 약관이 프록시 또는 컨테이너를 금지하는 서비스는 프록시를 거쳐 실행할 수 없습니다. 또한 사본은 원본과 호스트 폴더를 공유할 수 없습니다. v3.2.1부터 `NET_ADMIN`, `NET_RAW`, `/dev/net/tun`은 소유자가 각각에 체크하면 실행되며, 이전에는 각각 거부되었습니다. 약관에 따라 계정이 정지될 수 있는 서비스(Honeygain)는 이전에는 실행되었지만, 이제는 역시 체크가 필요합니다. 따라서 v3.2.1부터 수익 앱 <!-- n:docker -->31<!-- /n -->개 중 <!-- n:noproxy -->15<!-- /n -->개는 서버 자체 IP로만 수익을 냅니다([실행할 수 없는 경우](proxies.md#what-cannot-run-through-a-proxy)).
- **수익.** 일부 수집기는 브라우저에서 복사한 쿠키나 토큰이 필요하며, 그중 일부는 만료됩니다. 어느 것이 그런지는 각 서비스의 가이드에 나와 있습니다.
- **저장된 자격 증명.** 기본적으로 UI는 암호화 키 파일을 데이터베이스와 같은 데이터 볼륨에 둡니다([코드][cp-fernet]). v3.1.0부터 `CASHPILOT_ENCRYPTION_KEY_FILE`로 키를 그 볼륨 밖으로, 예를 들어 Docker secret이나 시크릿 관리자로 옮길 수 있습니다. 이 경우 UI는 저장된 자격 증명을 하나도 복호화하지 못하는 키로는 시작을 거부합니다([가이드](encryption-key.md)). 수익 앱 자격 증명은 컨테이너 환경 변수로 각 워커에 전달되므로, 기본적으로 그 워커의 Docker 설정(`docker inspect`)에 평문으로 남습니다. v3.1.0부터 `CASHPILOT_EARNER_SECRETS=file`을 설정하면, 워커는 대부분의 카탈로그 수익 앱 비밀번호를 그 설정 밖에 둡니다([가이드](earner-secrets.md)).
- **수익 앱 컨테이너 설정.** 워커는 모든 capability를 제거한 다음, 카탈로그가 그 서비스에 대해 나열한 것을 다시 추가합니다. `no-new-privileges`와 pids 제한을 설정하고, 특권 컨테이너를 거부합니다([코드][cp-hardening], [코드][cp-privileged], [보안 기본값](security-defaults.md)). Mysterium은 차단벽이 쳐진 브리지 위의 자체 네트워크 네임스페이스에서 `NET_ADMIN`, `SETUID`, `SETGID`와 함께, 다이제스트로 고정된 이미지로 실행됩니다([카탈로그][cp-myst]). 선택 사항인 gVisor 런타임은 사용자 공간 커널을 추가할 수 있습니다([런타임](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **Docker 소켓.** v1.71.0부터 워커에는 소켓이 없습니다. 소켓은 소켓 프록시가 가집니다. sockguard 정책이 이미지에 내장된 `drumsergio/cashpilot-socket-proxy`입니다([compose][cp-sock]). 통제 수단은 이 프록시의 필터링입니다. `:ro` 마운트는 통제 수단이 아닙니다. Unix 소켓을 읽기 전용으로 바인드해도 Docker API 전체를 쓸 수 있기 때문입니다. 워커는 특권 컨테이너, `/`나 소켓의 바인드, 카탈로그 밖의 capability나 장치를 거부하는 필터링된 사본을 받습니다([소켓 프록시](security-defaults.md#docker-socket-proxy)). 수익 앱은 소켓을 절대 받지 않습니다([코드][cp-mounts]). sockguard 2.4.10부터 프록시는 목록에 있는 호스트 경로를 그 경로 자체로만 바인드하므로, 허용된 폴더에 심은 심볼릭 링크는 아무 데로도 이어지지 않습니다. 또한 v4.0.2부터 `cashpilot-socket-proxy`는 시작할 때 `CASHPILOT_PROXY_BIND_MOUNTS`와 `CASHPILOT_COMPOSE_DIR`의 중첩된 경로를 거부합니다([세부 정보](security-defaults.md#docker-socket-proxy)). TrueNAS와 Cosmos 등록판, 그리고 프록시 템플릿 이전에 설치된 Unraid 워커는 여전히 워커에 원시 소켓을 마운트합니다([앱 스토어](app-stores.md)).
- **LAN 격리.** v1.70.0부터 새 설치와, Docker 기본 브리지에 수익 앱이 없는 업그레이드 설치에서 기본으로 켜집니다. 워커는 수익 앱을 자체 브리지에 두고, 그 브리지용 방화벽 테이블을 작성합니다([코드][cp-fence]). 이 테이블은 사설 대역, tailnet 대역, 클라우드 메타데이터, 호스트에 연결된 서브넷, 호스트 자체를 차단합니다. 공인 IP 감지가 켜져 있으면 집의 공인 IP도 차단합니다([격리](isolation.md#lan-isolation-by-default)). 수익 앱이 이미 기본 브리지에 있는 업그레이드 설치는 **Turn on isolation** (격리 켜기)을 누를 때까지 그대로 있습니다. `CASHPILOT_ISOLATION=off`는 격리를 끕니다. `CASHPILOT_CONTAINER_NETWORK`를 설정하면 CashPilotClub은 그 네트워크에 차단벽을 작성하지 않으며, 방화벽 규칙은 사용자가 관리합니다. Podman에서는 차단벽이 없으며, 플릿 페이지에 그렇게 표시됩니다([모드](isolation.md#modes), [코드][cp-fence-mode]). 2.0.7부터 Mysterium에도 차단벽이 쳐집니다. 2.0.6까지 배포된 노드는 재배포할 때까지 호스트 네트워크에 남습니다([차단벽 뒤의 Mysterium](mysterium-fence.md)). 점검 도구가 수익 앱이 닿을 수 있는 곳을 보여 줍니다([점검](isolation-check.md)).
- **외부 호출.** 앱 자체 외에 CashPilotClub은 다음을 호출합니다.
    - GitHub 릴리스. 하루에 한 번, 업데이트 확인용입니다(`CASHPILOT_UPDATE_CHECK=off`로 중지, [코드][cp-update]).
    - `api.ipify.org`, `ifconfig.me` 또는 `icanhazip.com`. 각 워커가 한 시간에 한 번, 공인 IP 확인용으로 호출합니다(`CASHPILOT_EGRESS_DETECT=off`로 중지, [코드][cp-egress]).
    - CoinGecko와 Frankfurter. 환율용입니다([코드][cp-rates]).
    - mempool.space, api.kaspa.org, 공개 Ethereum, Ethereum Classic, Polygon, Solana RPC 노드. [온체인 잔액](onchain.md)용입니다.
    - iptoasn.com. CashPilotClub의 네트워크 이름 테이블용이며, 최대 일주일에 한 번, [활동](activity.md#network-names-and-countries)을 켠 워커가 있거나 IP 점검이 꺼져 있지 않은 동안 호출합니다([코드][cp-ipgeo]).
    - GitHub (raw.githubusercontent.com), check.torproject.org, spamhaus.org. [IP 품질](ip-quality.md) 목록용이며, 최대 하루에 한 번 호출합니다(Tor 목록은 6시간마다). 출구 IP 주소는 전송하지 않습니다. Settings → IP checks → Off (설정 → IP 점검 → 끄기)로 중지합니다.
    - proxycheck.io, api.ipapi.is, api.abuseipdb.com. 소유자가 IP 점검을 온라인으로 설정한 경우에만 호출합니다. 각 서비스는 자신이 점검하는 출구 IP 주소를 받습니다([IP 품질](ip-quality.md#the-online-services)).
    - 각 제공업체. 수집기용입니다.

    대시보드는 글꼴과 Chart.js를 직접 제공하므로, 페이지를 볼 때 CDN을 호출하지 않습니다.

우리가 읽은 코드에서 사용 현황 원격 측정을 보내는 프로젝트는 없습니다. IGM의 비공개 바이너리는 읽을 수 없었습니다.

여기 있는 모든 프로젝트는 앱 자격 증명을 환경 변수로 컨테이너에 전달하며, InternetIncome은 일부를 명령 인수로도 전달합니다. 따라서 앱을 실행하는 호스트에서는 자격 증명이 Docker의 컨테이너 설정(`docker inspect`의 `Env`와 `Args`)에 평문으로 남으며, Docker에 접근할 수 있는 누구나 읽을 수 있습니다. v3.1.0부터 CashPilotClub은 선택적으로 대부분의 카탈로그 수익 앱 비밀번호를 그 설정 밖에 둘 수 있습니다(CashPilotClub 참고 사항 참고). "저장된 자격 증명" 행은 저장된 사본만 설명합니다.

## 집계 방법 { #how-we-counted }

- **CashPilotClub.** 카탈로그에서 상태가 active 또는 beta이고 Docker 이미지가 있는 서비스로, GPU 컴퓨팅과 채굴 풀은 세지 않습니다. 이 페이지의 숫자는 `cashpilot-tools-catalog generate-readme-tables`에서 나오며, 숫자가 어긋나면 CI가 실패합니다.
- **money4band 5.0.0.** `config/catalog/supported/`의 앱별 JSON 파일: 15개. README의 "35 apps"에는 기본적으로 꺼져 있는 커뮤니티 카탈로그([설정][m4b-community]), Docker 이미지가 없는 앱, 제외된 앱도 포함됩니다.
- **IGM.** `apps.json`의 항목: 20개, 모두 활성화. 프록시 컨테이너, Watchtower, 수령 사이드카는 세지 않습니다.
- **InternetIncome.** `internetIncome.sh`의 `# Starting ... container` 주석 블록 각각에서 프록시와 Watchtower 블록을 뺀 것: 26개. Ebesucher의 Chrome 블록과 Firefox 블록은 앱 하나이며, 같은 EarnFM 계정을 쓰는 EarnFM과 EarnFM Fleetshare도 앱 하나입니다. Depin extensions 블록은 Grass와 Gradient를 시작하므로([스크립트][ii-depin]) 앱 두 개입니다. 합계 25개. README 표에는 앱 30개가 나열되어 있으며, 일부는 가입 링크만 있습니다.
- **CashFactory.** `docker-compose.yml`의 수익 서비스: 11개. Portainer, 웹 서버, Watchtower 두 개는 세지 않습니다. 서비스 하나는 주석 처리되어 있습니다.
- **HA 애드온.** 설정 파일이 있는 애드온 폴더: 10개. 9개는 `config.yaml`을 쓰고 EarnFM은 `config.yml`을 씁니다([EarnFM][ha-earnfm]).
- **종료된 제공업체.** 우리의 [중단된 서비스](discontinued-services.md) 페이지에 종료된 것으로 나열된 제공업체를 종료된 것으로 셉니다. Pawns도 셉니다. 자체 페이지에서 더 이상 대역폭 공유를 제공하지 않는다고 밝히고 있습니다([Pawns][pawns-end]). 각 목록은 2026-12-09에 확인했습니다.

각 목록의 앱이 여전히 지급하는지는 확인하지 않았습니다.

[m4b-tree]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28
[m4b-release]: https://github.com/MRColorR/money4band/releases/tag/5.0.0
[m4b-catalog]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported
[m4b-readme-35]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L114-L116
[m4b-features]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L98-L102
[m4b-multiproxy]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/multiproxy.py
[m4b-earnings]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/apps/earnings.py#L36-L48
[m4b-crypto]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/core/crypto.py#L20-L22
[m4b-nnp]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/compose_builder.py#L459-L462
[m4b-tun]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L54-L67
[m4b-watchtower]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L78-L97
[m4b-image]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported/HONEYGAIN.json
[m4b-subnet]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L362
[m4b-community]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L375-L381
[m4b-bind]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/api/server.py#L613-L624
[m4b-updater]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/updater.py#L165-L168
[m4b-registry]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/checker.py#L15-L16
[m4b-ipscore]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/ip_scorer.py#L24-L30
[m4b-512-pawns]: https://github.com/MRColorR/money4band/blob/eebbdd410131e4b0fd4c9f9d49f84dc60e6a0e3d/config/catalog/supported/IPROYALPAWNS.json

[igm-tree]: https://github.com/XternA/income-generator/tree/79f019398b3c5aceecd9a4c00431a21986f7a7e5
[igm-license]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/LICENSE
[igm-apps]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/apps.json
[igm-features]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L28-L37
[igm-install]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L49
[igm-webui]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L79
[igm-arch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L126-L132
[igm-installer-sums]: https://github.com/XternA/income-generator/blob/662225aa9ca009a991d1c6247a369ef20adc6850/install.sh#L291-L302
[igm-proxy]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.proxy.yml#L1-L48
[igm-sidecars]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.service.yml
[igm-hosting]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml
[igm-hosting-myst]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L105-L116
[igm-watchtower]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L1-L40
[igm-encryptor]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/encryptor.sh#L15-L22
[igm-version]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/version.sh#L8
[igm-ifconfig]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/network.sh#L8-L15
[igm-release]: https://github.com/XternA/income-generator/releases/tag/3.0.0-beta.10
[igm-sockguard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L41-L73
[igm-watchtower-raw]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.watchtower-raw.yml
[igm-guard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L149-L185
[igm-guard-mode]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L289-L307
[igm-guard-switch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L404-L410
[igm-bearshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L186-L198
[igm-packetshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.single.yml#L57-L70
[igm-ipscore]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/ip/ip-score.sh#L94-L97

[ii-tree]: https://github.com/engageub/InternetIncome/tree/91c33890e8c93899e16f9e6bf82e75d9ff42a89b
[ii-license]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L142-L145
[ii-readme-top]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L1-L6
[ii-arm]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L81-L85
[ii-script]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh
[ii-sock-helper]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L538
[ii-seccomp]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L562
[ii-password-arg]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1056
[ii-depin]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1068-L1080
[ii-pawns]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1007-L1025
[ii-packetshare]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1049-L1067
[ii-p2p]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1120-L1138
[ii-wizardgain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1194-L1212
[ii-honeygain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1095-L1100
[ii-watchtower]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1439-L1445

[cf-tree]: https://github.com/OlivierGaland/CashFactory/tree/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94
[cf-license-file]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/LICENSE
[cf-license]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L50-L53
[cf-raspberry]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L61
[cf-ui]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L46-L47
[cf-compose]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml
[cf-portainer]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L28-L36
[cf-watchtower-ps]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L131-L145
[cf-watchtower-efm]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L254-L268
[cf-env]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/.env#L25-L26
[cf-dead]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L83-L115
[cf-setup]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/setup.sh#L12

[ha-tree]: https://github.com/bvlinsky/home-assistant-passive-income/tree/bf4b9f4558a06fef28154cde51d2aff087713b0e
[ha-config]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/config.yaml
[ha-proxyrack]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/proxyrack/config.yaml
[ha-dockerfile]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/Dockerfile#L1
[ha-bump]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/.github/workflows/update-addon-versions.yml#L5
[ha-pawns]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/pawns/config.yaml
[ha-earnfm]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/earnfm/config.yml
[ha-options]: https://developers.home-assistant.io/docs/add-ons/configuration#options--schema

[cp-payouts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L541-L557
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L51
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/orchestrator.py#L1534-L1541
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1977-L1978
[cp-mounts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1586-L1631
[cp-myst]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/services/bandwidth/mysterium.yml#L25-L27
[cp-pin-test]: https://github.com/GeiserX/CashPilot/blob/02664c39a36d04c1555bfda169f478323d6d48e3/tests/test_catalog_image_pins.py#L16-L46
[cp-sock]: https://github.com/GeiserX/CashPilot/blob/4e205e8f02b812ee9dc2d72e4b3f5622f2d4322b/docker-compose.yml#L146-L205
[cp-update]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/update_check.py#L46-L56
[cp-rates]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/exchange_rates.py#L125-L145
[cp-egress]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L373-L380
[cp-proxy-deploy]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/proxy_tunnel.py#L1145
[cp-tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/tunnel/cp-tunnel#L1-L27
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L103-L125
[cp-fence-mode]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L29-L52
[cp-ipgeo]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/ipgeo.py#L1-L40
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-undeployable]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/app/constants.py#L50-L54
[cp-liveness]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/.github/workflows/catalog-liveness.yml#L1-L10

[pawns-end]: https://pawns.app/llm-info/
