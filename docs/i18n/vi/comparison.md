---
source_hash: db2bae11fa9c
---
# CashPilotClub so với các công cụ khác { #how-cashpilot-compares }

Trang này so sánh CashPilotClub với các dự án mở khác chạy nhiều ứng dụng thu nhập thụ động trong Docker. Chúng tôi đã kiểm tra mọi dự án vào ngày 2026-12-09: commit và bản phát hành mới nhất, số sao, và các nhà cung cấp đã ngừng hoạt động mà nó vẫn khởi động. Cùng ngày đó, chúng tôi cũng đọc lại mọi ô của IGM và CashFactory. Các cột money4band và HA add-ons mô tả những bản phát hành nêu bên dưới, mà chúng tôi đã đọc vào ngày 2026-11-04. Chúng tôi đọc cột của CashPilotClub vào ngày 2026-11-28, và cột của InternetIncome vào ngày 2026-12-09. Mỗi ô về một dự án khác đều liên kết tới file mà nó lấy thông tin, ở một commit cố định, để bạn có thể tự kiểm tra. Nếu một ô sai hoặc đã lỗi thời, vui lòng [mở một issue](https://github.com/GeiserX/CashPilot/issues).

## Các dự án được so sánh { #projects-compared }

| Dự án | Những gì chúng tôi đã kiểm tra | Số sao ngày 2026-12-09 | Giấy phép |
|---|---|---|---|
| [money4band][m4b-tree] | Bản phát hành 5.0.0, commit của tag `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | Bản phát hành 3.0.0-beta.10, commit của tag `79f0193` (2026-12-04), cùng các tuyên bố trong README về binary đóng của nó | 245 | Độc quyền, [giấy phép riêng v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` tại `91c3389` (2026-12-07) | 259 | Không có file LICENSE. [README][ii-license] cho phép sao chép bản gốc và cấm phân phối các bản đã sửa đổi |
| [CashFactory][cf-tree] | `main` tại `0ff4bd0` (2025-04-08) | 410 | File [LICENSE][cf-license-file] là GPL-3.0, nhưng [README][cf-license] cấm phân phối các bản đã sửa đổi |
| [home-assistant-passive-income][ha-tree] (HA add-ons) | Bản phát hành 2.0.6, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | Danh mục hiện tại trên `main`: các con số trong cột của nó được tạo tự động, nên chúng thay đổi theo mỗi lần danh mục thay đổi | 91 | GPL-3.0 |

money4band có hai dòng mã vào thời điểm chúng tôi kiểm tra. Nhánh mặc định `main` (`3bfafb1`) của nó khi đó chứa mã 4.x, và bản phát hành 5.0.0 được xây dựng từ một lịch sử riêng. Từ đó đến nay, `main` đã chuyển sang 5.x. Nhánh này hiện ở `de001e9` (2026-11-23), sau bản phát hành 5.1.2 ba commit. Trang này so sánh bản phát hành 5.0.0.

Giao diện web, tính năng quản lý đội máy và binary cài đặt của IGM là mã nguồn đóng và không có trong kho mã của nó. Ở những ô phụ thuộc vào chúng, ô đó ghi "README tuyên bố" và liên kết tới dòng README tương ứng. Mọi thứ khác trong cột của IGM đến từ các script shell và file compose trong kho mã.

Không đưa vào: [earning-machine](https://github.com/jf-m/earning-machine) và [passiveMachine](https://github.com/Xpl0itU/passiveMachine) không có commit nào từ năm 2024. Một lần tìm kiếm trên GitHub không thấy dự án nào khác còn được duy trì chạy nhiều hơn một ứng dụng, chỉ có các image cho một ứng dụng duy nhất.

## Tóm tắt { #short-version }

- **InternetIncome, money4band, IGM và, từ v1.69.0, CashPilotClub có thể kiếm tiền trên nhiều IP qua proxy.** Ba dự án đầu chạy mỗi ứng dụng một lần cho mỗi proxy, và proxy là tính năng chính của InternetIncome. CashPilotClub chạy thêm các bản sao của một dịch vụ đã được triển khai trên một worker, mỗi bản đi qua một proxy SOCKS5, HTTP CONNECT hoặc exit node của Tailscale ([bản sao qua proxy](proxies.md)).
- **InternetIncome khởi động 25 ứng dụng, IGM khởi động 20 và worker của CashPilotClub khởi động <!-- n:docker -->31<!-- /n -->.** CashPilotClub theo dõi tổng cộng nhiều dịch vụ hơn (<!-- n:live -->63<!-- /n -->) vì nó còn theo dõi các dịch vụ dạng tiện ích trình duyệt, ứng dụng máy tính và GPU mà nó không chạy. Từ v1.64.0, nó cũng có thể chạy bất kỳ image nào bạn chỉ định dưới dạng [dịch vụ tùy chỉnh](custom-services.md).
- **money4band và IGM nhận phần thưởng hằng ngày thay bạn, còn CashPilotClub thì không.** money4band và IGM giữ image của ứng dụng luôn mới bằng Watchtower. Trong money4band, Watchtower nắm giữ Docker socket. Trong IGM, nó đi qua một socket proxy sau khi IGM Guard đã chuyển nó sang đó, và nắm giữ socket khi Guard tắt. Từ v3.2.1, CashPilotClub có bước kiểm tra hằng ngày của riêng nó, thông qua socket proxy của nó. Các bản cài mới tự cập nhật, còn các bản cài được nâng cấp bắt đầu với bước kiểm tra này bị tắt. Nó bỏ qua các image được ghim theo digest. Khi một bản build mới bị lỗi, nó khởi động lại container cũ, và báo cho bạn nếu việc đó cũng thất bại.
- **CashPilotClub là dự án duy nhất ở đây đọc số dư từ tài khoản nhà cung cấp của bạn và lưu lịch sử.** money4band 5.0.0 hiển thị ước tính từ danh mục của chính nó, không phải từ tài khoản của bạn. Các dự án khác liên kết tới bảng điều khiển của từng nhà cung cấp.
- **CashPilotClub là dự án mã nguồn mở duy nhất ở đây có một UI cho nhiều máy chủ.** README của IGM tuyên bố có quản lý đội máy, nhưng mã đó nằm trong binary đóng của nó.
- **CashPilotClub (từ v1.70.0) và IGM (từ 3.0.0-beta.10, 2026-12-04) mặc định giữ các container của ứng dụng kiếm tiền tách khỏi LAN của bạn, với một số giới hạn.** Trong IGM, mặc định này áp dụng cho các bản cài mới và các bản cài chưa có ứng dụng IGM nào. Một bản cài đã chạy ứng dụng IGM vẫn ở chế độ tắt cho đến khi bạn bật IGM Guard ([ghi chú phát hành][igm-release], [mã][igm-guard-mode]). Trong CashPilotClub, tính năng này được bật cho các bản cài mới và các bản cài được nâng cấp không có ứng dụng kiếm tiền nào trên bridge mặc định của Docker. Một bản cài được nâng cấp có ứng dụng kiếm tiền đã nằm trên bridge đó sẽ giữ chúng ở đó cho đến khi bạn bật cách ly, và một mạng bạn chỉ định trong `CASHPILOT_CONTAINER_NETWORK` không nhận hàng rào nào từ CashPilotClub ([cách ly](isolation.md#modes)). Từ 2.0.7, Mysterium cũng chạy sau hàng rào; một nút được triển khai bằng 2.0.6 trở về trước vẫn ở trên mạng của máy chủ, không có hàng rào, cho đến khi bạn triển khai lại nó ([Mysterium sau hàng rào](mysterium-fence.md)).
- **Mọi dự án khác ở đây vẫn khởi động IPRoyal Pawns, vốn đã chấm dứt chia sẻ băng thông trong năm 2026 ([Pawns][pawns-end]).** IGM vẫn cung cấp 5 nhà cung cấp đã ngừng hoạt động, InternetIncome 4, money4band 5.0.0 3 (1 trong 5.1.2), CashFactory 2 và HA add-ons 1 ([hàng bên dưới](#side-by-side)). CashPilotClub duy trì danh mục thường xuyên: nó ẩn mọi nhà cung cấp mà nó đánh dấu là đã ngừng hoạt động và từ chối triển khai chúng. [Các dịch vụ đã ngừng](discontinued-services.md) nêu lý do cho phần lớn trong số đó. Một bước kiểm tra hằng tuần tìm các liên kết nhà cung cấp không còn hoạt động ([workflow][cp-liveness]).

## So sánh song song { #side-by-side }

Cột của CashPilotClub mô tả danh mục hiện tại trên `main`, không phải một bản phát hành: các con số của cột này được tạo từ danh mục, nên giữa các bản phát hành, chúng có thể mô tả mã chưa được phát hành. Mỗi ô của cột này đều ngắn, còn [phần ghi chú dưới bảng](#cashpilot-notes) chứa chi tiết và các liên kết tới mã. Các cột khác mô tả các commit trong bảng ở trên.

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | HA add-ons |
|---|---|---|---|---|---|---|
| Số ứng dụng nó có thể khởi động (xem [cách chúng tôi đếm](#how-we-counted)) | <!-- n:docker -->31<!-- /n --> do worker chạy, cộng thêm [image tùy chỉnh](custom-services.md); tổng cộng theo dõi <!-- n:live -->63<!-- /n --> | 15 ([danh mục][m4b-catalog]). README ghi 35, con số này [bao gồm][m4b-readme-35] các ứng dụng cộng đồng và các ứng dụng đã bị bỏ | 20 ([apps.json][igm-apps]) | 25 ([script][ii-script]) | 11 ([file compose][cf-compose]) | 10 ([các thư mục add-on][ha-tree]) |
| Các nhà cung cấp đã ngừng hoạt động mà nó vẫn khởi động (xem [cách chúng tôi đếm](#how-we-counted)) | Không có. Một nhà cung cấp được đánh dấu là đã ngừng hoạt động, bị hỏng hoặc đã bị bỏ sẽ bị ẩn và bị từ chối khi triển khai ([mã][cp-undeployable]) | 3 trong số 15: IPRoyal Pawns, BearShare và PacketShare ([danh mục][m4b-catalog]). Bản phát hành 5.1.2 đã bỏ BearShare và PacketShare và vẫn khởi động Pawns ([5.1.2][m4b-512-pawns]) | 5 trong số 20 mục trong `apps.json`: Pawns, Peer2Profit, SpeedShare, GagaNode và WizardGain ([apps][igm-apps]). Các file compose của nó cũng vẫn định nghĩa BearShare và PacketShare, tổng cộng 7 ([compose][igm-bearshare], [compose][igm-packetshare]) | 4 trong số 25: Pawns, PacketShare, Peer2Profit và WizardGain ([script][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain]). Khối Depin của nó cũng đăng nhập vào Gradient, nơi phần thưởng cho nút đã chấm dứt vào tháng 8 năm 2025 ([script][ii-depin]) | 2 trong số 11: Pawns và Peer2Profit ([compose][cf-dead]) | 1 trong số 10: Pawns ([add-on][ha-pawns]) |
| Cách cài đặt | Docker Compose: một UI, cộng một worker trên mỗi máy chủ ([đội máy](fleet.md)) | Python CLI hoặc một binary dựng sẵn ghi ra file compose ([bản phát hành][m4b-tree]) | Trình cài đặt `curl \| sh` ([README][igm-install]) tải về một binary đóng, chỉ được kiểm tra bằng file SHA256SUMS từ cùng bản phát hành ([trình cài đặt][igm-installer-sums]) | Một script bash dài 1.788 dòng gọi `sudo docker run` ([script][ii-script]) | Một file compose tĩnh cộng `setup.sh` chạy bằng sudo ([setup][cf-setup]) | Một kho add-on của Home Assistant; cần Home Assistant OS hoặc Supervised |
| Nhiều máy chủ, một chế độ xem | Có ([đội máy](fleet.md)) | Không, mỗi thiết bị một stack | README tuyên bố có, trong binary đóng ([README][igm-features]) | Không | Không | Không |
| Nhiều proxy hoặc IP | Có, qua proxy SOCKS5, HTTP CONNECT hoặc exit node của Tailscale ([bản sao qua proxy](proxies.md), [ghi chú](#cashpilot-notes)) | Có ([README][m4b-features], [mã][m4b-multiproxy]) | Có ([README][igm-features], [compose][igm-proxy]) | Có, đây là tính năng chính của nó ([README][ii-readme-top]) | Không | Không |
| Thu nhập | <!-- n:collectors -->21<!-- /n --> bộ thu thập đọc số dư từ tài khoản nhà cung cấp của bạn và lưu lịch sử | Ước tính từ các khoảng trong danh mục, không phải dữ liệu tài khoản ([mã][m4b-earnings]) | Không tìm thấy trong các script | Không có | Không có | Không có |
| Khoản thanh toán | Đề xuất một khoản thanh toán khi số dư giảm, và ghi nhận nó khi bạn xác nhận ([schema][cp-payouts]) | Không có | Không có | Không có | Không có | Không có |
| Tự nhận phần thưởng hằng ngày | Không | Có, bằng sidecar ([README][m4b-features]) | Có ([README][igm-features], [compose][igm-sidecars]) | Không | Không | Không |
| Thông tin đăng nhập khi lưu trữ | Mã hóa (Fernet) trong cơ sở dữ liệu của UI. Từ v3.1.0, khóa có thể nằm ngoài thư mục dữ liệu, dưới dạng một Docker secret hoặc lấy từ một trình quản lý bí mật ([ghi chú](#cashpilot-notes)) | Mã hóa (Fernet); file khóa nằm trong thư mục dữ liệu ([mã][m4b-crypto]) | Mã hóa (AES-256 bằng openssl); file khóa nằm cạnh kho lưu trữ ([mã][igm-encryptor]) | Văn bản thuần trong `properties.conf`; một số mật khẩu được truyền dưới dạng đối số của `docker run` ([script][ii-password-arg]) | Văn bản thuần trong `.env` ([file][cf-env]) | Tùy chọn của add-on, được Supervisor lưu trong `/data/options.json` ([tài liệu HA][ha-options]) |
| Thiết lập container của ứng dụng kiếm tiền | Loại bỏ capability, trừ những capability mà danh mục cấp; `no-new-privileges`, giới hạn pids; từ chối chế độ privileged ([ghi chú](#cashpilot-notes)) | `no-new-privileges` trên mọi dịch vụ không privileged ([mã][m4b-nnp]); container proxy chạy privileged với `NET_ADMIN` ([template][m4b-tun]) | Không đặt gì cho các dịch vụ ứng dụng; Mysterium nhận `NET_ADMIN` ([compose][igm-hosting-myst]); container proxy nhận `NET_ADMIN`, với `no-new-privileges` và giới hạn pids ([compose][igm-proxy]) | Ebesucher chạy với `seccomp=unconfined` ([script][ii-seccomp]); các container proxy và Mysterium nhận `NET_ADMIN` | Không đặt gì | Không add-on nào yêu cầu quyền privileged, mạng của máy chủ hay quyền truy cập Docker API ([cấu hình ví dụ][ha-config]) |
| Docker socket được mount vào | Socket proxy, vốn lọc mọi lệnh gọi, và một container chạy một lần khi bạn chuyển một bản cài cũ hơn ([ghi chú](#cashpilot-notes)) | Watchtower ([template][m4b-watchtower]) | Khi IGM Guard bật, là mặc định cho các bản cài mới: một socket proxy (sockguard) trên một mạng nội bộ, được Watchtower gọi tới ([compose][igm-sockguard]). Nếu việc chuyển đổi đó thất bại, IGM báo cho biết và Watchtower giữ socket thô ([mã][igm-guard-switch]). Khi Guard tắt: Watchtower, với socket thô ([compose][igm-watchtower-raw]). Hệ thống file gốc của Watchtower là chỉ đọc và nó đặt `no-new-privileges` ([compose][igm-watchtower]) | Bốn container trợ giúp khởi động lại ([script][ii-sock-helper]) và Watchtower ([script][ii-watchtower]) | Portainer, công bố trên các cổng 8000, 9000 và 9443 trên mọi giao diện mạng ([compose][cf-portainer]), và hai Watchtower ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | Không có |
| Tag của image | Mọi image ứng dụng kiếm tiền trong danh mục mà worker có thể triển khai (<!-- n:digest_pinned -->31<!-- /n --> trong số <!-- n:docker -->31<!-- /n -->) đều được ghim theo digest, và được một bài kiểm thử kiểm tra ([kiểm thử][cp-pin-test]). Một [dịch vụ tùy chỉnh](custom-services.md) có thể dùng tag không kèm digest | Cả 15 image ứng dụng đều dùng `:latest` ([ví dụ][m4b-image]); container proxy ghim vào v2.6.0, Watchtower vào `:1` | Phần lớn không có tag, nên Docker dùng `latest` ([compose][igm-hosting]). Một vài ứng dụng nhận tag từ `apps.json`, chẳng hạn `:alpine` của EarnApp trên mọi nền tảng và các tag ARM của Traffmonetizer ([apps][igm-apps]) | Phần lớn là `:latest` ([ví dụ][ii-seccomp]); EarnApp `:lite`, Honeygain ghim vào 0.6.6 khi chạy qua proxy trên amd64 ([script][ii-honeygain]), Traffmonetizer dùng tag theo kiến trúc trên ARM; Watchtower `:nightly` | `:latest` hoặc không có tag, trừ EarnApp `:lite` ([compose][cf-compose]) | Mỗi add-on một phiên bản, được một job CI hằng ngày nâng lên ([workflow][ha-bump], [ví dụ][ha-dockerfile]) |
| Cập nhật image ứng dụng | Từ v3.2.1, một bước kiểm tra hằng ngày mà bạn đặt theo đội máy, máy hoặc ứng dụng: tắt, chỉ thông báo hoặc tự động cập nhật. Các bản cài mới bắt đầu ở chế độ tự động cập nhật, các bản cài được nâng cấp ở chế độ tắt. Các image được ghim theo digest bị bỏ qua. Một container mới bị lỗi trong vòng 2 phút sẽ được thay bằng container cũ, và bạn được báo nếu container cũ không khởi động được ([cập nhật image](image-updates.md), [mã][cp-image-updates]) | Watchtower ([template][m4b-watchtower]) | Watchtower mỗi 4 giờ ([compose][igm-watchtower]) | Watchtower mỗi ngày một lần, nếu bạn bật nó ([script][ii-watchtower]) | Hai Watchtower, mỗi cái chỉ giới hạn cho một ứng dụng, PacketStream ([compose][cf-watchtower-ps]) và EarnFM ([compose][cf-watchtower-efm]); 9 ứng dụng còn lại không được cập nhật | Cập nhật add-on của Home Assistant |
| Cách ly LAN | Bật mặc định cho các bản cài Docker mới, không áp dụng trên Podman ([cách ly](isolation.md#lan-isolation-by-default), [ghi chú](#cashpilot-notes)) | Subnet bridge riêng ([cấu hình][m4b-subnet]), không chặn LAN | IGM Guard, bật mặc định cho các bản cài mới từ 3.0.0-beta.10. Một bảng tường lửa loại bỏ các dải địa chỉ riêng, dải tailnet, metadata link-local và lưu lượng tới máy chủ ([mã][igm-guard]). Một bản cài đã chạy ứng dụng IGM vẫn ở chế độ tắt cho đến khi bạn bật nó ([mã][igm-guard-mode], [ghi chú phát hành][igm-release]) | Không tìm thấy | Không tìm thấy | Không tìm thấy |
| ARM | UI và worker arm64, có kiểm tra nền tảng trước mỗi lần triển khai ([ARM](arm.md)) | Binary arm64 và armv7 ([bản phát hành][m4b-release]) | README tuyên bố hỗ trợ amd64 và arm64, arm32 có giới hạn, và thiết lập QEMU ([README][igm-arch]) | Cần giả lập binfmt cho các image chỉ có amd64 ([README][ii-arm]) | README ghi rằng nó không chạy trên Raspberry Pi ([README][cf-raspberry]) | Tùy từng add-on; ProxyRack chỉ có amd64 ([cấu hình][ha-proxyrack]) |
| UI | Giao diện web, cùng các client Desktop, Android, MCP và Home Assistant | CLI, menu và một bảng điều khiển web cục bộ mặc định bind vào 127.0.0.1 ([mã][m4b-bind]) | CLI, menu, và theo README là một giao diện web trên cổng 4747 truy cập được từ LAN ([README][igm-webui]) | Không có, chỉ là một script | Một trang dấu trang trên cổng 80 cộng Portainer ([README][cf-ui]) | Bảng add-on của Home Assistant |
| Bản phát hành mới nhất | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20. Trang này so sánh 5.0.0 | 3.0.0-beta.10, 2026-12-04 | Không có bản phát hành theo phiên bản | v1.10, 2024-07-17 | 2.0.10, 2026-11-17. Trang này so sánh 2.0.6 |
| Các lệnh gọi ra ngoài ngoài các ứng dụng | Kiểm tra cập nhật, tra cứu IP công khai, tỷ giá và số dư on-chain ([ghi chú](#cashpilot-notes)) | Bản phát hành trên GitHub, để kiểm tra cập nhật ([mã][m4b-updater]); Docker Hub và ghcr.io, để kiểm tra tag image ([mã][m4b-registry]); khi bạn chạy kiểm tra IP, `api.ipify.org`, `ifconfig.me` hoặc `icanhazip.com` để lấy IP công khai của bạn và `ip-api.com` qua HTTP thường để lấy điểm IP ([mã][m4b-ipscore]) | Bản phát hành trên GitHub ([mã][igm-version]); `api.ipify.org`, `ifconfig.me` hoặc `icanhazip.com` để lấy IP công khai của bạn ([mã][igm-ifconfig]); `ip-api.com` qua HTTP thường để lấy điểm IP ([mã][igm-ipscore]). Binary đóng chưa được kiểm tra | Không tìm thấy | Không tìm thấy | Không tìm thấy |

### Ghi chú về cột của CashPilotClub { #cashpilot-notes }

- **Nhiều proxy hoặc IP.** Từ v1.69.0, CashPilotClub chạy thêm các bản sao của một dịch vụ đã triển khai trên một worker, mỗi bản đi qua proxy riêng của nó. SOCKS5 và HTTP CONNECT chỉ mang TCP: đường hầm chỉ cho TCP tới cổng của proxy đi ra, nên các relay UDP của SOCKS5 bị loại bỏ. Một exit node của Tailscale mang được cả UDP. Ứng dụng kiếm tiền dùng chung network namespace của một container đường hầm ([mã][cp-proxy-deploy]). Namespace đó chỉ cho loopback, đường hầm và kết nối riêng của đường hầm tới proxy đi ra: TCP tới địa chỉ và cổng của proxy, hoặc các gói đã đánh dấu của tailscaled ([tường lửa đường hầm][cp-tunnel-fw]). Từ v3.2.1, một bản sao có `NET_ADMIN`, `NET_RAW` hoặc `/dev/net/tun` sẽ nhận một namespace riêng trên một mạng nội bộ, nơi lối ra duy nhất là một cổng kiểm soát. Cổng kiểm soát áp dụng các quy tắc đó trong namespace riêng của nó, ngoài tầm với của bản sao ([đường hầm cách ly](proxies.md#copies-that-need-net_admin-or-net_raw)). Vì vậy một proxy chết sẽ làm ứng dụng kiếm tiền dừng thay vì để lưu lượng của nó rò rỉ ra ngoài ([cách hoạt động](proxies.md#how-it-works)). Một dịch vụ không thể chạy qua proxy khi nó cần mạng của máy chủ, cổng được công bố, GPU, một thiết bị của máy chủ khác `/dev/net/tun`, hoặc `SYS_ADMIN`, hoặc khi điều khoản của nó cấm proxy hoặc container. Một bản sao cũng không thể dùng chung một thư mục của máy chủ với bản gốc. Từ v3.2.1, `NET_ADMIN`, `NET_RAW` và `/dev/net/tun` chạy được sau khi chủ sở hữu đánh dấu chọn từng mục; trước đó, mỗi mục đều bị từ chối. Một dịch vụ có điều khoản có thể đình chỉ tài khoản (Honeygain) trước đây vẫn chạy được, giờ cũng cần một dấu chọn. Vì vậy từ v3.2.1, <!-- n:noproxy -->15<!-- /n --> trong số <!-- n:docker -->31<!-- /n --> ứng dụng kiếm tiền chỉ kiếm tiền từ IP riêng của máy chủ ([những gì không thể](proxies.md#what-cannot-run-through-a-proxy)).
- **Thu nhập.** Một số bộ thu thập cần cookie hoặc token sao chép từ trình duyệt của bạn, và một số trong đó sẽ hết hạn. Hướng dẫn của từng dịch vụ cho biết là những bộ nào.
- **Thông tin đăng nhập khi lưu trữ.** Theo mặc định, UI giữ file khóa mã hóa trong cùng volume dữ liệu với cơ sở dữ liệu ([mã][cp-fernet]). Từ v3.1.0, `CASHPILOT_ENCRYPTION_KEY_FILE` chuyển khóa ra khỏi volume đó, ví dụ sang một Docker secret hoặc một trình quản lý bí mật. Khi đó UI từ chối khởi động với một khóa không giải mã được bất kỳ thông tin đăng nhập nào đã lưu ([hướng dẫn](encryption-key.md)). Thông tin đăng nhập của ứng dụng kiếm tiền đến mỗi worker dưới dạng biến môi trường của container, nên theo mặc định chúng là văn bản thuần trong cấu hình Docker của worker đó (`docker inspect`). Từ v3.1.0, với `CASHPILOT_EARNER_SECRETS=file`, worker giữ mật khẩu của phần lớn các ứng dụng kiếm tiền trong danh mục bên ngoài cấu hình đó ([hướng dẫn](earner-secrets.md)).
- **Thiết lập container của ứng dụng kiếm tiền.** Worker loại bỏ mọi capability, rồi thêm lại những gì danh mục liệt kê cho dịch vụ. Nó đặt `no-new-privileges` và một giới hạn pids, và từ chối các container privileged ([mã][cp-hardening], [mã][cp-privileged], [mặc định bảo mật](security-defaults.md)). Mysterium chạy trong network namespace riêng trên bridge có hàng rào với `NET_ADMIN`, `SETUID` và `SETGID`, trên một image được ghim theo digest ([danh mục][cp-myst]). Một runtime gVisor tùy chọn có thể thêm một kernel chạy trong không gian người dùng ([runtime](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **Docker socket.** Từ v1.71.0, worker không có socket. Socket proxy giữ nó: `drumsergio/cashpilot-socket-proxy` với chính sách sockguard được tích hợp sẵn trong image ([compose][cp-sock]). Việc lọc của nó mới là biện pháp kiểm soát. Mount `:ro` của nó thì không, vì một bind chỉ đọc của Unix socket vẫn cho phép toàn bộ Docker API. Worker nhận một bản đã lọc, từ chối các container privileged, các bind của `/` hoặc của socket, và các capability hay thiết bị nằm ngoài danh mục ([socket proxy](security-defaults.md#docker-socket-proxy)). Một ứng dụng kiếm tiền không bao giờ nhận socket ([mã][cp-mounts]). Từ sockguard 2.4.10, proxy chỉ bind một đường dẫn máy chủ có trong danh sách đúng như chính đường dẫn đó, nên một symlink được cài vào một thư mục được phép sẽ không dẫn tới đâu cả, và từ v4.0.2, `cashpilot-socket-proxy` từ chối các đường dẫn lồng nhau trong `CASHPILOT_PROXY_BIND_MOUNTS` và `CASHPILOT_COMPOSE_DIR` khi khởi động ([chi tiết](security-defaults.md#docker-socket-proxy)). Các bản niêm yết TrueNAS và Cosmos, và một worker Unraid được cài trước template proxy, vẫn gắn socket thô vào worker ([kho ứng dụng](app-stores.md)).
- **Cách ly LAN.** Bật mặc định từ v1.70.0, cho các bản cài mới và các bản cài được nâng cấp không có ứng dụng kiếm tiền nào trên bridge mặc định của Docker. Worker đưa các ứng dụng kiếm tiền lên bridge riêng của nó và ghi một bảng tường lửa cho bridge đó ([mã][cp-fence]). Bảng này loại bỏ các dải địa chỉ riêng, dải tailnet, metadata đám mây, các subnet mà máy chủ kết nối và chính máy chủ. Khi bật phát hiện IP công khai, nó cũng loại bỏ IP công khai của gia đình ([cách ly](isolation.md#lan-isolation-by-default)). Một bản cài được nâng cấp có ứng dụng kiếm tiền đã nằm trên bridge mặc định sẽ ở lại đó cho đến khi bạn nhấn **Turn on isolation** (Bật cách ly). `CASHPILOT_ISOLATION=off` tắt tính năng này. Khi đặt `CASHPILOT_CONTAINER_NETWORK`, CashPilotClub không ghi hàng rào nào cho mạng đó, và các quy tắc tường lửa là của bạn. Trên Podman không có hàng rào, và trang đội máy có ghi rõ điều đó ([chế độ](isolation.md#modes), [mã][cp-fence-mode]). Từ 2.0.7, Mysterium cũng có hàng rào. Một nút được triển khai bằng 2.0.6 trở về trước vẫn ở trên mạng của máy chủ cho đến khi bạn triển khai lại nó ([Mysterium sau hàng rào](mysterium-fence.md)). Một bước kiểm tra cho thấy các ứng dụng kiếm tiền có thể truy cập những gì ([kiểm tra](isolation-check.md)).
- **Lệnh gọi ra ngoài.** Ngoài chính các ứng dụng, CashPilotClub gọi tới:
    - Bản phát hành trên GitHub, mỗi ngày một lần, để kiểm tra cập nhật (`CASHPILOT_UPDATE_CHECK=off` dừng việc này, [mã][cp-update]).
    - `api.ipify.org`, `ifconfig.me` hoặc `icanhazip.com` mỗi giờ một lần từ mỗi worker, để lấy IP công khai của nó (`CASHPILOT_EGRESS_DETECT=off` dừng việc này, [mã][cp-egress]).
    - CoinGecko và Frankfurter, cho tỷ giá ([mã][cp-rates]).
    - mempool.space, api.kaspa.org và các nút RPC công khai của Ethereum, Ethereum Classic, Polygon và Solana, cho [số dư on-chain](onchain.md).
    - iptoasn.com, cho bảng tên mạng của CashPilotClub, nhiều nhất mỗi tuần một lần, khi có một worker bật [hoạt động](activity.md#network-names-and-countries) hoặc kiểm tra IP không ở chế độ tắt ([mã][cp-ipgeo]).
    - GitHub (raw.githubusercontent.com), check.torproject.org và spamhaus.org, cho các danh sách [chất lượng IP](ip-quality.md), nhiều nhất mỗi ngày một lần (danh sách Tor mỗi 6 giờ). Không có địa chỉ đầu ra nào được gửi đi. Cài đặt → Kiểm tra IP → Tắt sẽ dừng các lệnh gọi này.
    - proxycheck.io, api.ipapi.is và api.abuseipdb.com, chỉ khi chủ sở hữu chuyển kiểm tra IP sang chế độ trực tuyến. Mỗi dịch vụ nhận địa chỉ đầu ra mà nó kiểm tra ([chất lượng IP](ip-quality.md#the-online-services)).
    - Từng nhà cung cấp, cho các bộ thu thập.

    Bảng điều khiển tự phục vụ phông chữ và Chart.js của nó, nên một lượt xem trang không gọi tới CDN nào.

Không dự án nào gửi dữ liệu đo lường sử dụng trong phần mã chúng tôi đã đọc. Binary đóng của IGM không đọc được.

Mọi dự án ở đây đều truyền thông tin đăng nhập của ứng dụng cho container dưới dạng biến môi trường, và InternetIncome còn truyền một số dưới dạng đối số lệnh, nên trên máy chủ chạy các ứng dụng, chúng là văn bản thuần trong cấu hình container của Docker (`Env` và `Args` trong `docker inspect`), bất kỳ ai có quyền truy cập Docker đều đọc được. Từ v3.1.0, CashPilotClub có thể tùy chọn giữ mật khẩu của phần lớn các ứng dụng kiếm tiền trong danh mục ra khỏi cấu hình đó (xem phần ghi chú về CashPilotClub). Hàng "Thông tin đăng nhập khi lưu trữ" chỉ mô tả bản sao được lưu trữ.

## Cách chúng tôi đếm { #how-we-counted }

- **CashPilotClub.** Các dịch vụ trong danh mục có trạng thái active hoặc beta và có image Docker, không tính điện toán GPU hay các pool đào coin. Con số trên trang này đến từ `cashpilot-tools-catalog generate-readme-tables`, và CI báo lỗi nếu nó bị lệch.
- **money4band 5.0.0.** Mỗi ứng dụng một file JSON trong `config/catalog/supported/`: 15. Con số "35 apps" trong README còn tính cả danh mục cộng đồng, vốn tắt theo mặc định ([cấu hình][m4b-community]), các ứng dụng không có image Docker, và các ứng dụng đã bị bỏ.
- **IGM.** Các mục trong `apps.json`: 20, tất cả đều được bật. Container proxy, Watchtower và các sidecar nhận thưởng không được tính.
- **InternetIncome.** Mỗi khối chú thích `# Starting ... container` trong `internetIncome.sh`, trừ các khối proxy và Watchtower: 26. Các khối Chrome và Firefox của Ebesucher là một ứng dụng, EarnFM và EarnFM Fleetshare cũng vậy, vì chúng dùng cùng một tài khoản EarnFM. Khối tiện ích Depin khởi động Grass và Gradient ([script][ii-depin]), tức hai ứng dụng. Tổng cộng 25. Bảng trong README liệt kê 30 ứng dụng, một số chỉ có liên kết đăng ký.
- **CashFactory.** Các dịch vụ kiếm tiền trong `docker-compose.yml`: 11. Portainer, máy chủ web và hai Watchtower không được tính. Một dịch vụ bị chú thích bỏ.
- **HA add-ons.** Các thư mục add-on có file cấu hình: 10. Chín thư mục dùng `config.yaml` và EarnFM dùng `config.yml` ([EarnFM][ha-earnfm]).
- **Các nhà cung cấp đã ngừng hoạt động.** Một nhà cung cấp được tính là đã ngừng hoạt động khi trang [các dịch vụ đã ngừng](discontinued-services.md) của chúng tôi liệt kê như vậy. Pawns cũng được tính: trang của chính họ nói rằng họ không còn cung cấp chia sẻ băng thông ([Pawns][pawns-end]). Chúng tôi đã kiểm tra từng danh sách vào ngày 2026-12-09.

Chúng tôi không kiểm tra xem mỗi ứng dụng trong mỗi danh sách có còn trả tiền hay không.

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
