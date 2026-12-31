---
source_hash: 0aca8b8904ef
---
# Kho ứng dụng { #app-stores }

Bạn có thể cài CashPilotClub từ kho ứng dụng của một số hệ điều hành cho máy chủ gia đình.
Các gói có worker cục bộ cài bảng điều khiển (`drumsergio/cashpilot`) và worker
(`drumsergio/cashpilot-worker`), thành phần khởi động và dừng các container
của dịch vụ. Các template Unraid, ứng dụng Umbrel và các gói CasaOS và Runtipi cũng cài thêm
Docker socket proxy từ `docker-compose.yml`, nên worker của chúng
không bao giờ giữ Docker socket gốc. Ứng dụng TrueNAS, mục Cosmos và
gói trong pull request đang mở tới kho ứng dụng CasaOS vẫn mount Docker
socket trực tiếp vào worker.

Dù bạn dùng kho nào, hãy giữ bảng điều khiển trong LAN hoặc VPN của bạn. Nó có thể ra lệnh cho
worker, và worker điều khiển Docker trên máy chủ. Ở nơi worker tự giữ
socket, điều đó tương đương quyền root trên máy chủ.

## Đang có hôm nay { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid cần giấy phép. Nếu bạn chưa có, bạn có thể mua qua [liên kết giới thiệu](https://unraid.net/pricing?via=b4de8c) của chúng tôi. Liên kết giới thiệu: CashPilotClub có thể nhận hoa hồng mà bạn không phải trả thêm phí.

Tìm **CashPilot** trong thẻ Apps và cài ba template:
`cashpilot` (bảng điều khiển), `cashpilot-socket-proxy` và `cashpilot-worker`.

1. Cài `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Đây là container duy nhất gắn `/var/run/docker.sock`, chỉ đọc, không có mạng, và có sẵn chính sách sockguard cùng digest của nó trong image.
2. Cài `cashpilot`, rồi `cashpilot-worker`. Đặt cùng một `CASHPILOT_API_KEY` cho cả hai. Worker và proxy dùng chung thư mục máy chủ `/var/run/cashpilot-docker`, nơi proxy cung cấp socket đã lọc và ghi `policy.digest`.

Trên bản cài mới, theo mặc định, worker dựng hàng rào ngăn các ứng dụng kiếm tiền của nó khỏi LAN của bạn (**LAN isolation** là
`auto`). Hãy đặt **Settings**, **Docker**, **Preserve user defined networks** thành
**Yes**, nếu không các ứng dụng kiếm tiền sẽ ngừng hoạt động sau mỗi lần khởi động lại cho đến khi worker chuyển
chúng trở lại.

Một bản cài từ trước khi có proxy vẫn giữ worker của nó trên socket gốc, vì
Community Applications không bao giờ thay đổi một container đã cài. Để chuyển nó:

1. Dừng `cashpilot-worker`.
2. Gắn nhãn những gì worker cũ đã tạo, để worker vẫn quản lý được chúng phía sau
   proxy. Lệnh này chạy một lần với socket gốc rồi thoát:

   Ví dụ này dùng worker 3.x để di chuyển trước khi nâng cấp.
   Worker 4.0 cũng chạy được quá trình di chuyển này. Lệnh `python -m app.owner_migrate`
   của nó gọi `cashpilot migrate-owners`.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Nó giữ một bản sao của mỗi volume mà nó di chuyển dưới tên `<volume>-pre-isolation`.
   Hãy kiểm tra rằng lệnh đã thành công: `echo $?` ngay sau đó phải in ra `0`. Nếu nó
   in ra bất kỳ giá trị nào khác, hãy đọc đầu ra của lệnh, khắc phục nguyên nhân và chạy lại
   đúng lệnh đó. Mỗi bước được ghi lại trong thư mục `cashpilot-migrate`,
   nên lần chạy lại sẽ hoàn tất những gì lần chạy thất bại đã bắt đầu. Đừng cài
   proxy cho đến khi lệnh thoát với `0`.

   Sau đó hãy đọc dòng cuối cùng trong đầu ra của nó. *Migration complete* nghĩa là
   worker có thể quản lý mọi thứ phía sau proxy. *Migration done, with N
   thing(s) left as they were* nghĩa là lệnh đã tìm thấy thứ mà nó không thể
   di chuyển, chẳng hạn một volume hoặc mạng mà một container không do worker
   triển khai cũng đang dùng. Các dòng phía trên nêu tên từng thứ và lệnh
   giải phóng nó. Hãy chạy các lệnh đó và chạy lại quá trình di chuyển, cho đến khi dòng cuối
   là *Migration complete*. Thứ bạn để nguyên vẫn hoạt động, nhưng
   worker không thể quản lý nó phía sau proxy.
3. Cài `cashpilot-socket-proxy` như trên.
4. Sửa `cashpilot-worker`: xóa đường dẫn **Docker Socket**, rồi thêm từ mẫu hiện tại đường dẫn **Filtered socket**, `DOCKER_HOST` và tham số bổ sung `--label cashpilot.deployed-by=worker`. Hoặc xóa container và cài lại mẫu với cùng thư mục **Data**. Đặt **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) về cùng phiên bản `X.Y.Z` với proxy. Đặt **Repository** của bảng điều khiển thành `drumsergio/cashpilot:X.Y.Z`.

Các mẫu tại https://github.com/GeiserX/CashPilot/tree/main/unraid ghim bảng điều khiển, socket proxy và worker vào một bản phát hành chính xác. Các container đã cài giữ nguyên tag image đã lưu. Để nâng cấp:

1. Sao lưu trước tiên. Làm theo [Sao lưu trước khi thay đổi bất cứ điều gì](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). Bản sao lưu tự động nằm trên cùng ổ đĩa với dữ liệu, nên nó không thay thế được bản sao lưu này. Trên Unraid, container của bảng điều khiển có tên `cashpilot`: ở chỗ lệnh sao lưu ghi `cashpilot-ui`, hãy viết `cashpilot`. Ở bước nào dùng `docker compose stop`, hãy dừng các container trên trang **Docker** thay cho lệnh đó.
2. Dừng `cashpilot-worker`.
3. Đặt **Repository** của bảng điều khiển (`drumsergio/cashpilot:X.Y.Z`) về phiên bản đích và bấm **Apply**.
4. Sửa `cashpilot-socket-proxy`, đặt **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) về phiên bản đích, rồi bấm **Apply**. (Nếu nâng cấp từ 3.x, hãy xóa cả **Post Arguments** `serve --config /config/sockguard.yaml` và bỏ đường dẫn `/config` **Policy** không còn dùng; xem `UPGRADING.md`.)
5. Sửa `cashpilot-worker`, đặt **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) về cùng phiên bản, rồi bấm **Apply**.
6. Nếu bạn có worker trên các máy khác, bước sao lưu cũng đã dừng chúng. Hãy nâng cấp và khởi động lại chúng: [Nâng cấp từng worker và socket proxy của nó](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub có trong train **community** của TrueNAS. Mở Apps, rồi Discover Apps,
và tìm **CashPilot**.

Định nghĩa ứng dụng được duy trì tại
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) và ghim
một digest image chính xác. Các bot của chính TrueNAS chuyển nó sang các bản phát hành mới, nên nó có thể
chậm vài bản so với CashPilotClub mới nhất.

Hiện nay worker của nó mount Docker socket trực tiếp, không có socket proxy. Danh mục
TrueNAS đã từ chối một proxy dành cho riêng ứng dụng này
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): họ muốn một thiết kế socket proxy chung
cho mọi ứng dụng trong danh mục có dùng Docker socket. Cho đến khi có thiết kế đó,
hãy cài bằng Docker Compose nếu bạn muốn có proxy
([Bắt đầu](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub có trong chợ ServApps của Cosmos dưới tên **CashPilot**.
Mục này nằm trong kho mã riêng của chợ, tại
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
và hiện nay nó đi sau các cách cài khác của chúng tôi:

- Nó chạy `drumsergio/cashpilot:latest` và `drumsergio/cashpilot-worker:latest`,
  nên một bản cài sẽ nhận bất kỳ bản dựng nào mà các tag đó trỏ tới vào lúc ấy.
- Nó mount `/var/run/docker.sock` trực tiếp vào worker, không có socket
  proxy. Ở đó worker có quyền root trên máy chủ.

Một pull request bổ sung socket proxy và ghim các tag image đang chờ
duyệt ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Cho đến khi nó được merge, hãy cài bằng Docker Compose
thay thế ([Bắt đầu](getting-started.md)).

### Umbrel { #umbrel }

Thêm kho ứng dụng cộng đồng GeiserX trong umbrelOS: mở App Store, bấm
menu **⋯**, chọn **Community App Stores**, và dán
https://github.com/GeiserX/umbrel-app-store

Sau đó cài CashPilotClub từ kho đó. Nó cài bảng điều khiển, Docker
socket proxy và một worker tên `umbrel`, nên bạn có thể triển khai các ứng dụng kiếm tiền ngay trên
chính máy Umbrel. Chỉ proxy mount Docker socket của umbrelOS, chỉ đọc, và
các ứng dụng kiếm tiền được hàng rào ngăn khỏi LAN của bạn và máy Umbrel. Umbrel cập nhật
worker cùng với ứng dụng. Worker trên các máy khác có thể tham gia từ
trang Đội máy.

Khi mở lần đầu, dùng mật khẩu Umbrel hiển thị làm mã thiết lập
CashPilotClub. Sau đó chọn mật khẩu chủ sở hữu CashPilotClub của riêng bạn.

Trước khi gỡ cài đặt ứng dụng, hãy xóa từng ứng dụng kiếm tiền từ bảng điều khiển.
umbrelOS gỡ cài đặt một ứng dụng mà không có bước nào có thể xóa các ứng dụng kiếm tiền, nên
chúng sẽ tiếp tục chạy mà không có worker giữ hàng rào của chúng.
[Gỡ bỏ hoàn toàn CashPilotClub](uninstall.md#umbrel) sẽ xóa những ứng dụng còn sót lại.

## Đang chờ duyệt { #waiting-for-review }

### CasaOS { #casaos }

Một pull request tới kho ứng dụng CasaOS đang mở:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Cho đến khi nó được merge, hãy cài nó như một ứng dụng tùy chỉnh: trong CasaOS chọn App Store,
rồi Custom Install, rồi Import, và dán nội dung của
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Hãy dùng CasaOS 0.4.5 trở lên.

File đó ghim bảng điều khiển, socket proxy và worker vào cùng một bản phát hành
chính xác. Hãy giữ cả ba tag đồng bộ với nhau. Image của proxy chứa sẵn chính sách
cho worker đó.

## Đã chuẩn bị, chưa gửi { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Gói đã sẵn sàng tại
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
nhưng chưa có trong kho ứng dụng Runtipi. Để dùng nó ngay bây giờ, hãy thêm kho ứng dụng
GeiserX trong Runtipi, tại **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Ứng dụng CashPilotClub trong kho đó cài cùng socket proxy này. Nó giữ tên dịch vụ
và thư mục dữ liệu của các phiên bản cũ, nên một bản cập nhật sẽ thay thế chúng tại chỗ.

## Hệ thống khác { #other-systems }

Với bất kỳ hệ thống nào khác, hãy dùng `docker-compose.yml` từ kho mã, như trong
[Bắt đầu](getting-started.md).
