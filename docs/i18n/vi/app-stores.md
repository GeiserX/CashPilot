---
source_hash: 07950ab5fb39
---
# Kho ứng dụng { #app-stores }

Bạn có thể cài CashPilot từ kho ứng dụng của một số hệ điều hành cho máy chủ gia đình.
Các gói có worker cục bộ cài bảng điều khiển (`drumsergio/cashpilot`) và worker
(`drumsergio/cashpilot-worker`), thành phần khởi động và dừng các container
của dịch vụ. Các template Unraid và các gói CasaOS và Runtipi cũng cài thêm
Docker socket proxy từ `docker-compose.yml`, nên worker của chúng
không bao giờ giữ Docker socket gốc. Ứng dụng TrueNAS và
gói trong pull request đang mở tới kho ứng dụng CasaOS vẫn mount Docker
socket trực tiếp vào worker.

Dù bạn dùng kho nào, hãy giữ bảng điều khiển trong LAN hoặc VPN của bạn. Nó có thể ra lệnh cho
worker, và worker điều khiển Docker trên máy chủ. Ở nơi worker tự giữ
socket, điều đó tương đương quyền root trên máy chủ.

## Đang có hôm nay { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid cần giấy phép. Nếu bạn chưa có, bạn có thể mua qua [liên kết giới thiệu](https://unraid.net/pricing?via=b4de8c) của chúng tôi. Liên kết giới thiệu: CashPilotClub nhận 10% giá giấy phép, bạn không mất thêm chi phí nào.

Tìm **CashPilot** trong thẻ Apps và cài ba template:
`cashpilot` (bảng điều khiển), `cashpilot-socket-proxy` và `cashpilot-worker`.

Hãy giữ thư mục **Policy** của proxy ở giá trị mặc định,
`/mnt/user/appdata/cashpilot-socket-proxy`. Các lệnh bên dưới, phần tổng quan
của template và các bước cập nhật của worker đều dùng thư mục đó. Ở thư mục khác,
proxy không tìm thấy chính sách và không phục vụ socket nào.

1. Ghi chính sách của proxy từ terminal của Unraid. Lệnh nằm trong phần tổng quan
   của template `cashpilot-socket-proxy`. Nó ghi
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` từ image
   worker và in ra dấu vân tay (fingerprint) của chính sách. Nếu lệnh thất bại,
   hãy dừng ở đây. Sau khi lệnh thành công, hãy chuyển file vào đúng vị trí.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. Cài `cashpilot-socket-proxy`. Đây là container duy nhất mount
   `/var/run/docker.sock`, ở chế độ chỉ đọc, và nó không có mạng.
3. Cài `cashpilot`, rồi `cashpilot-worker`. Đặt cùng một
   `CASHPILOT_API_KEY` cho cả hai, và điền dấu vân tay vào mục
   **Proxy policy fingerprint** của worker. Worker và proxy dùng chung thư mục
   máy chủ `/var/run/cashpilot-docker`, nơi proxy phục vụ socket
   đã lọc.

Theo mặc định, worker dựng hàng rào ngăn các ứng dụng kiếm tiền của nó khỏi LAN của bạn (**LAN isolation** là
`auto`). Hãy đặt **Settings**, **Docker**, **Preserve user defined networks** thành
**Yes**, nếu không các ứng dụng kiếm tiền sẽ ngừng hoạt động sau mỗi lần khởi động lại cho đến khi worker chuyển
chúng trở lại.

Một bản cài từ trước khi có proxy vẫn giữ worker của nó trên socket gốc, vì
Community Applications không bao giờ thay đổi một container đã cài. Để chuyển nó:

1. Dừng `cashpilot-worker`.
2. Gắn nhãn những gì worker cũ đã tạo, để worker vẫn quản lý được chúng phía sau
   proxy. Lệnh này chạy một lần với socket gốc rồi thoát:

   Thay `X.Y.Z` bằng phiên bản trong mẫu worker hiện tại.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. Sửa `cashpilot-worker`: xóa đường dẫn **Docker Socket**, và thêm đường dẫn
   **Filtered socket**, `DOCKER_HOST`, dấu vân tay và tham số bổ sung
   `--label cashpilot.deployed-by=worker` từ template
   hiện tại. Hoặc xóa container và cài lại template với
   cùng thư mục **Data**.
   Đặt **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) thành phiên bản `X.Y.Z` đã dùng để tạo chính sách.
   Đặt **Repository** của bảng điều khiển thành `drumsergio/cashpilot:X.Y.Z`.

Các mẫu tại https://github.com/GeiserX/CashPilot/tree/main/unraid cố định phiên bản của bảng điều khiển và worker. Container đã cài giữ nguyên thẻ image. Để nâng cấp, hãy dừng worker trước rồi lấy lệnh chính sách cho phiên bản đích từ mẫu proxy hiện tại.

1. Chạy lại lệnh chính sách. Nó xóa mọi bản ứng viên từ lần chạy trước
   trước khi ghi bản mới. Nếu lệnh thất bại, hãy dừng ở đây.
2. So sánh hai file và đọc những gì thay đổi:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Sau khi xem xét diff, hãy chạy riêng lệnh này để chuyển file mới
   vào đúng vị trí.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   Sau khi kích hoạt chính sách, khởi động lại `cashpilot-socket-proxy`. Trong một lần chỉnh sửa worker, đặt **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) thành phiên bản đích và **Proxy policy fingerprint** thành dấu vân tay mới. Đặt **Repository** (`drumsergio/cashpilot:X.Y.Z`) của bảng điều khiển thành cùng phiên bản.

### TrueNAS SCALE { #truenas-scale }

CashPilot có trong train **community** của TrueNAS. Mở Apps, rồi Discover Apps,
và tìm **CashPilot**.

Định nghĩa ứng dụng được duy trì tại
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot và ghim
một digest image chính xác. Các bot của chính TrueNAS chuyển nó sang các bản phát hành mới, nên nó có thể
chậm vài bản so với CashPilot mới nhất.

### Umbrel { #umbrel }

Thêm kho ứng dụng cộng đồng GeiserX trong umbrelOS: mở App Store, nhấp vào
menu **⋯**, chọn **Community App Stores**, và dán
https://github.com/GeiserX/umbrel-app-store

Sau đó cài CashPilot từ kho đó. Nó chỉ cài bảng điều khiển,
qua cổng ứng dụng của Umbrel. Khi mở lần đầu, hãy dùng mật khẩu mà
Umbrel hiển thị làm mã thiết lập CashPilot. Sau đó chọn mật khẩu chủ sở hữu
CashPilot của riêng bạn. Để chạy các ứng dụng kiếm tiền, hãy kết nối một worker trên một máy Linux
hoặc máy ảo riêng từ trang Đội máy.

## Đang chờ duyệt { #waiting-for-review }

### CasaOS { #casaos }

Một pull request tới kho ứng dụng CasaOS đang mở:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Cho đến khi nó được merge, hãy cài nó như một ứng dụng tùy chỉnh: trong CasaOS chọn App Store,
rồi Custom Install, rồi Import, và dán nội dung của
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Nó cần CasaOS 0.4.5 trở lên: từ bản phát hành đó, trình quản lý ứng dụng của nó được xây dựng trên
Docker Compose 2.23, phiên bản đọc được chính sách của socket proxy từ file.
Các bản cũ hơn bỏ qua chính sách đó, và khi đó worker không thể kết nối tới Docker.

File đó ghim một bản phát hành chính xác. Trước khi nhập nó, hãy đặt cả hai tag image
(`drumsergio/cashpilot` và `drumsergio/cashpilot-worker`) thành bản phát hành
mới nhất từ https://github.com/GeiserX/CashPilot/releases. Chính sách proxy
trong file theo `main`; nếu trang trạng thái của worker báo chính sách của nó
đã lỗi thời, hãy nhập lại file.

## Đã chuẩn bị, chưa gửi { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Gói đã sẵn sàng tại
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
nhưng chưa có trong kho ứng dụng Runtipi. Để dùng nó ngay bây giờ, hãy thêm kho ứng dụng
GeiserX trong Runtipi, tại **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Ứng dụng CashPilot trong kho đó cài cùng socket proxy này. Nó giữ tên dịch vụ
và thư mục dữ liệu của các phiên bản cũ, nên một bản cập nhật sẽ thay thế chúng tại chỗ.

## Hệ thống khác { #other-systems }

Với bất kỳ hệ thống nào khác, hãy dùng `docker-compose.yml` từ kho mã, như trong
[Bắt đầu](getting-started.md).
