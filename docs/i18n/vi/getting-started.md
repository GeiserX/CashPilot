---
source_hash: c17df10d4c59
---
# Bắt đầu { #getting-started }

## Yêu cầu { #prerequisites }

- **Docker** với **plugin Compose v2, phiên bản 2.24.0 trở lên**. Kiểm tra
  bằng `docker compose version`. Các phiên bản cũ hơn dừng lại ở những dòng khiến
  file `.env` trở thành tùy chọn. Nếu bạn có phiên bản từ 2.20.1 đến 2.23.3, ví dụ trên một
  NAS Synology, hãy dùng [file dành cho các phiên bản cũ hơn](older-docker-compose.md).
  Docker Desktop đã có sẵn plugin này. Trên Docker
  Engine thuần trên Linux, hãy cài nó từ kho gói của Docker
  (<https://docs.docker.com/compose/install/linux/>). Trên macOS dùng Colima,
  hãy cài nó bằng Homebrew rồi liên kết nó thành plugin của Docker:

    ```sh
    brew install docker-compose
    mkdir -p ~/.docker/cli-plugins
    ln -sfn "$(brew --prefix)/opt/docker-compose/bin/docker-compose" ~/.docker/cli-plugins/docker-compose
    ```

- Một máy chủ Linux, macOS hoặc Windows (amd64 hoặc arm64)
- Còn trống ít nhất 1 GB RAM cho CashPilot Club và các dịch vụ nó quản lý
- **Mỗi máy chủ Docker chỉ một CashPilot Club.** Xem cảnh báo bên dưới.

!!! warning "Mỗi máy chủ Docker chỉ một CashPilot Club"
    Đừng chạy hai bản cài CashPilot Club trên cùng một máy chủ Docker. Các file compose
    dùng tên container cố định (`cashpilot-ui`, `cashpilot-worker`,
    `cashpilot-socket-proxy`), nên bản sao thứ hai của file sẽ lỗi vì trùng
    tên. Nếu bạn đổi tên để tránh lỗi đó, hai bản cài vẫn dùng chung
    máy chủ. Mỗi worker quản lý mọi container mang nhãn của
    CashPilot Club, bất kể bản cài nào đã tạo ra nó. Vì vậy mỗi bảng điều khiển sẽ liệt kê,
    dừng và thay thế các ứng dụng kiếm tiền của bản kia. Hai bản cài còn dùng chung
    mạng `cashpilot-isolated`, tên các ứng dụng kiếm tiền (`cashpilot-<service>`),
    cổng trên máy chủ và các volume như `mysterium-data`. Với bản cài thứ hai,
    hãy dùng một máy chủ hoặc VM khác. Để chạy ứng dụng kiếm tiền trên nhiều máy chủ hơn, hãy thêm
    worker vào một bảng điều khiển duy nhất ([Đội máy](fleet.md)).

## Bắt đầu nhanh { #quick-start }

### 1. Tải file compose và khởi chạy { #1-fetch-the-compose-file-and-launch }

Chạy [lệnh cài đặt Docker có xác minh tệp](https://github.com/GeiserX/CashPilot#quick-start) trong Bash. Lệnh tạo thư mục `cashpilot` và khởi động ứng dụng. Chạy các lệnh Compose sau đó từ thư mục này.

Lệnh này khởi động ba container chạy lâu dài.

| Container | Cổng | Mục đích |
|-----------|------|---------|
| **cashpilot-ui** | 8080 (8443 tùy chọn bật) | Bảng điều khiển web, thu thập thu nhập, danh mục dịch vụ. Cổng 8443 là [cổng đội máy](fleet.md#the-fleet-port) tùy chọn bật (bỏ dấu chú thích trong `docker-compose.yml` cho các máy từ xa): chỉ TLS, không bao giờ là bảng điều khiển |
| **cashpilot-worker** | 8081 | Agent Docker triển khai và giám sát container của các dịch vụ |
| **cashpilot-socket-proxy** | không có | Giữ Docker socket và đưa cho worker một bản đã lọc ([Mặc định bảo mật](security-defaults.md)) |

### 2. Mở bảng điều khiển { #2-open-the-dashboard }

Mở [http://localhost:8080](http://localhost:8080) trong trình duyệt. Vì chưa có tài khoản nào, bạn sẽ đến trang chào mừng, nơi tạo tài khoản chủ sở hữu.

Trên một máy chủ không có màn hình, bảng điều khiển chỉ lắng nghe trên loopback của máy chủ đó. Trước tiên hãy mở một đường hầm từ máy tính của bạn, rồi truy cập `http://localhost:8080` trên máy tính đó: `ssh -L 8080:localhost:8080 <your-server>`.

!!! tip "Cổng 8080 đã bị dùng?"
    Chọn một cổng khác trên máy chủ trong file `.env` nằm cạnh `docker-compose.yml`,
    thay vì sửa file compose:

    ```bash
    printf '\nCASHPILOT_UI_PORT=8088\n' >> .env
    docker compose up -d
    ```

    Sau đó mở `http://localhost:8088`. Hãy giữ giá trị này trong `.env`, vì
    bản cập nhật trong ứng dụng đọc file đó chứ không đọc shell của bạn. (`printf` bắt đầu bằng
    một ký tự xuống dòng để dòng mới không bao giờ dính vào dòng cuối của một `.env` đã có.)

    Biến này cần một `docker-compose.yml` có dòng `ports:` là
    `${CASHPILOT_UI_PORT:-8080}:8080`. File của v1.61 trở về trước ghi cứng
    `8080:8080` và bỏ qua biến này. Hãy tải file hiện tại, hoặc
    giữ ánh xạ cổng bạn đã tự sửa: bản cập nhật trong ứng dụng cũng chấp nhận cách đó.

Với một thiết bị khác trên mạng của bạn, xem [Bind bảng điều khiển vào một địa chỉ
LAN](configuration.md#bind-the-dashboard-to-a-lan-address) hoặc
[HTTPS cho bảng điều khiển với Caddy hoặc nginx](configuration.md#dashboard-https-with-caddy-or-nginx).

!!! warning "Cần mã thiết lập cho lần chạy đầu"
    Ở lần khởi động đầu tiên, CashPilot Club tạo một mã thiết lập dùng một lần và in nó ra nhật ký của container **cashpilot-ui**:

    ```bash
    docker compose logs cashpilot-ui
    ```

    Tìm một dòng giống như:

    ```
    Setup token to create the owner account: <token>  (first run: ...)
    ```

    Để chỉ in dòng đó: `docker compose logs cashpilot-ui | grep "Setup token"`.

    Sao chép mã đó vào trường **Setup token** (Mã thiết lập) ở bước **Owner account** (Tài khoản chủ sở hữu) của trang chào mừng, cùng với tên người dùng và mật khẩu, để tạo tài khoản đầu tiên (chủ sở hữu). Mã này chỉ hiện trong nhật ký, không bao giờ trong URL, và bị hủy vĩnh viễn khi tài khoản chủ sở hữu đã tồn tại.

### 3. Xem danh mục dịch vụ { #3-browse-the-service-catalog }

Trang **Catalog** (Danh mục) liệt kê mọi dịch vụ cùng các nền tảng và những gì nó cần (IP dân cư, GPU). Lọc theo nhóm (**Bandwidth** (Băng thông), **DePIN** (DePIN), **Storage** (Lưu trữ), **Compute** (Điện toán), **Mining** (Đào coin), **Sensors** (Cảm biến)) hoặc tìm theo tên. **Add** (Thêm) mở trình hướng dẫn cài đặt cho dịch vụ đó, **Details** (Chi tiết) hiển thị mô tả, các khoản thanh toán và rủi ro khi triển khai, còn các dịch vụ không chạy trong Docker có liên kết **Visit** (Truy cập) thay thế.

Có hai loại dịch vụ cần xem kỹ trước: các dịch vụ chỉ trả tiền sau khi bạn khóa một khoản stake token, như Anyone Protocol, Sia và Flux, và các relay công khai IP của bạn, điều có thể làm giảm số tiền các ứng dụng băng thông dân cư trả cho bạn. Xem [Kiểm tra hai điều trước khi triển khai](guides/index.md).

### 4. Thêm dịch vụ bằng trình hướng dẫn { #4-add-services-with-the-wizard }

Khi tài khoản chủ sở hữu đã tồn tại, **Add services** (Thêm dịch vụ) mở trình hướng dẫn cài đặt; về sau, nút **+ Add service** (+ Thêm dịch vụ) trên thanh trên cùng sẽ mở lại nó. Chọn các nhóm, rồi chọn dịch vụ. Với mỗi dịch vụ, trình hướng dẫn hiển thị một liên kết **Sign Up** (Đăng ký), chỉ hỏi những thông tin đăng nhập mà dịch vụ đó cần (email và mật khẩu, API token, v.v.) và cho bạn chọn các worker sẽ chạy nó. Nhấn **Deploy** (Triển khai) và CashPilot Club sẽ kéo image, tạo container và bắt đầu theo dõi nó.

### 5. Theo dõi trên bảng điều khiển { #5-watch-it-on-the-dashboard }

Bảng điều khiển hiển thị mỗi dịch vụ đã triển khai cùng trạng thái và số dư của nó, còn trang **Fleet** (Đội máy) hiển thị mọi worker.

## Cách hoạt động { #how-it-works }

```mermaid
graph LR
    A[User] -->|Browse & Configure| B[CashPilot Club UI<br>Port 8080]
    B -->|Deploy Commands| C[CashPilot Club Worker<br>Port 8081]
    C -->|Docker API| D[Service Containers]
    D -->|Health & Status| C
    C -->|Heartbeat| B
    B -->|Collect Earnings| E[Service APIs]
    E -->|Balance Data| B
```

1. **Bạn cấu hình** dịch vụ qua giao diện web -- chọn một dịch vụ, nhập thông tin đăng nhập, nhấn triển khai.
2. **UI gửi** đặc tả container (image, biến môi trường, volume) đến worker qua REST API.
3. **Worker tạo** container Docker và bắt đầu giám sát sức khỏe của nó.
4. **Worker báo cáo** trạng thái container về UI mỗi 60 giây bằng tín hiệu hoạt động.
5. **UI thu thập** thu nhập từ API của các dịch vụ theo lịch có thể cấu hình (mặc định: mỗi giờ).
6. **Bảng điều khiển** hiển thị tổng thu nhập, phần chia theo từng dịch vụ và sức khỏe container.

## Cấu hình { #configuration }

### Biến môi trường của UI { #ui-environment-variables }

| Biến | Mặc định | Mô tả |
|----------|---------|-------------|
| `TZ` | `UTC` | Múi giờ dùng cho lịch chạy và hiển thị |
| `CASHPILOT_SECRET_KEY` | *(tự tạo)* | Khóa ký cho các phiên đăng nhập. Lưu tại `/data/.secret_key`. **Không mã hóa thông tin đăng nhập** |
| `CASHPILOT_ENCRYPTION_KEY` | *(tự tạo)* | Khóa Fernet mã hóa thông tin đăng nhập được lưu trữ. Lưu tại `/data/.fernet_key`. Chỉ được dùng khi file đó không tồn tại, và không bao giờ được ghi vào `/data`. `CASHPILOT_ENCRYPTION_KEY_FILE` (một đường dẫn) được ưu tiên hơn cả hai: xem [Khóa mã hóa bên ngoài thư mục dữ liệu](encryption-key.md) |
| `CASHPILOT_API_KEY` | *(từ `/fleet`)* | Khóa ghi danh dùng chung cho các worker. Mỗi worker nhận khóa riêng khi ghi danh; xem [Đội máy](fleet.md) |
| `CASHPILOT_COLLECT_INTERVAL` | `60` | Số phút giữa các chu kỳ thu thập thu nhập |
| `CASHPILOT_UI_PORT` | `8080` | Cổng trên máy chủ mà UI được công bố. Đặt nó trong `.env` khi cổng 8080 đã bị dùng |
| `CASHPILOT_BIND_ADDR` | `127.0.0.1` | Giao diện mạng của máy chủ mà cổng UI được công bố. **Mặc định là loopback**: bảng điều khiển có thể ra lệnh cho worker có Docker socket, nên mặc định nó không lộ ra mạng của bạn. Đặt một IP cụ thể (ví dụ một địa chỉ Tailscale/VPN) hoặc `0.0.0.0` để công bố nó, hoặc (nên dùng) chạy một reverse proxy có xác thực ở phía trước |

Cổng web của UI bên trong container cố định là `8080` (đặt qua `CMD` của container). `CASHPILOT_UI_PORT` và `CASHPILOT_BIND_ADDR` chỉ chọn cổng và giao diện mạng trên máy chủ mà nó được công bố.

### Biến môi trường của worker { #worker-environment-variables }

| Biến | Mặc định | Mô tả |
|----------|---------|-------------|
| `TZ` | `UTC` | Múi giờ |
| `CASHPILOT_UI_URL` | -- | URL của container UI, ví dụ `http://cashpilot-ui:8080` |
| `CASHPILOT_API_KEY` | -- | Phải khớp với khóa ghi danh của UI. Chỉ cần để ghi danh; sau đó worker dùng khóa riêng của nó |
| `CASHPILOT_WORKER_NAME` | *(hostname)* | Tên hiển thị của worker này trong bảng điều khiển đội máy |
| `CASHPILOT_WORKER_URL` | *(tự phát hiện)* | URL mà UI dùng để kết nối tới worker này, ví dụ `http://192.168.1.50:8081`. Hãy đặt rõ cho đội máy trải trên nhiều máy chủ: việc tự phát hiện có thể báo một IP nội bộ của container mà UI không kết nối được |
| `CASHPILOT_WORKER_BIND_ADDR` | `127.0.0.1` | **Compose của worker từ xa (`docker-compose.worker.yml`)**: giao diện mạng của máy chủ mà cổng API Docker-socket của worker được công bố, mặc định là loopback. `docker-compose.yml` mặc định hoàn toàn không công bố cổng 8081. API của worker có thể triển khai/dừng bất kỳ container nào (= quyền root trên máy chủ), nên với worker từ xa hãy bind vào một giao diện riêng/VPN (ví dụ một IP Tailscale), **không bao giờ** vào IP công khai |
| `CASHPILOT_PORT` | `8081` | Cổng mà worker **thông báo** cho UI. Nó *không* thay đổi cổng lắng nghe, vốn cố định bởi `CMD` của image; xem [tài liệu tham khảo cấu hình](configuration.md) |

### Ví dụ Docker Compose { #docker-compose-example }

```yaml
--8<-- "docker-compose.yml"
```

!!! note "Đây là file thật"

    Khối ở trên được chèn nguyên văn từ `docker-compose.yml` trong
    kho mã, nên nó không thể lệch khỏi những gì thực sự được phát hành. Trước đây, một
    bản chép tay của nó đã công bố API Docker-socket của worker trên mọi
    giao diện mạng và ghim `:latest`, cả hai điều mà trang
    [mặc định bảo mật](security-defaults.md) dặn bạn đừng làm.

!!! warning "Quyền truy cập Docker socket"
    Worker quản lý container của các dịch vụ qua Docker, nhưng nó không mount `/var/run/docker.sock`. Container `cashpilot-socket-proxy` giữ socket và chỉ chuyển cho worker những lệnh gọi mà worker thực hiện, từ chối các container đặc quyền và các bind của thư mục máy chủ mà bạn chưa liệt kê ([những gì nó từ chối](security-defaults.md#docker-socket-proxy)). Bản cập nhật trong ứng dụng là tùy chọn bật: nó chỉ chạy khi có `CASHPILOT_COMPOSE_DIR=<this folder>` trong `.env` cạnh file compose, và thiết lập đó cho phép container bind thư mục ấy, làm proxy yếu đi ([cái giá của nó](security-defaults.md#docker-socket-proxy)). Hãy để trống và cập nhật bằng `docker compose pull && docker compose up -d`. Worker vẫn kiểm soát mọi container trên máy chủ, nên để bảo mật tốt nhất, hãy chạy CashPilot Club trên một máy hoặc VLAN riêng.

!!! tip "Lưu giữ khóa bí mật"
    Thông tin đăng nhập được mã hóa bằng `CASHPILOT_ENCRYPTION_KEY`, **không phải** `CASHPILOT_SECRET_KEY`, khóa này chỉ ký các phiên đăng nhập. Khóa mã hóa được tự tạo ở lần chạy đầu và lưu tại `/data/.fernet_key`. **Hãy sao lưu file đó.** Nếu volume được tạo lại mà không có nó, một khóa mới sẽ được tạo và mọi thông tin đăng nhập đã lưu sẽ vĩnh viễn không đọc được. Việc đặt `CASHPILOT_ENCRYPTION_KEY` là để khôi phục bản sao lưu đó; file khóa luôn được ưu tiên, nên đặt nó trên một bản cài đang hoạt động tốt sẽ không thay đổi gì.

!!! tip "Mật khẩu và bí mật trong UI"
    Bạn có thể đổi mật khẩu của mình bất cứ lúc nào từ menu ảnh đại diện -> **Change password** (Đổi mật khẩu) (mọi vai trò đều dùng được); việc này đăng xuất các phiên khác của bạn. Trong **Settings** (Cài đặt), các bí mật đã lưu chỉ ghi được: nhập một giá trị để thay đổi, hoặc để trống trường để giữ giá trị hiện có. Thông tin đăng nhập đã lưu không bao giờ được gửi lại trình duyệt.

## Cập nhật CashPilot Club { #updating-cashpilot }

File compose ghim một dòng phiên bản major.minor, như `drumsergio/cashpilot:X.Y`, nên `pull` sẽ tải bản vá mới nhất của dòng đó:

```bash
docker compose pull
docker compose up -d
```

`docker compose pull` tải image mới nhất đã được phát hành và `up -d` chỉ tạo lại
những container có image thay đổi. Các file compose được phát hành đặt
`pull_policy: always`, nên ngay cả một lệnh `docker compose up -d` đơn thuần cũng sẽ kéo
image mới nhất trước.

**Từ bảng điều khiển.** **Settings** (Cài đặt), **About and updates** (Giới thiệu và cập nhật) chạy cùng hai
lệnh đó cho bạn từ một container trợ giúp tồn tại trong thời gian ngắn. Mỗi máy chủ bắt đầu ở
**Announce only** (Chỉ thông báo): CashPilot Club hiển thị các bản phát hành mới của nó và không bao giờ cập nhật máy chủ đó. Đặt
**Updates from CashPilot Club** (Cập nhật từ CashPilot Club) thành **Allowed** (Cho phép) cho máy chủ đó trong cùng thẻ để
có nút. Container trợ giúp đọc các
file compose của bạn và `.env` nằm cạnh chúng (hoặc các file bạn đã truyền bằng
`--env-file`), không bao giờ đọc shell mà bạn dùng để khởi động CashPilot Club. Giả sử bạn khởi động nó bằng `CASHPILOT_UI_PORT=8088 docker compose up -d`.
Bản cập nhật sẽ đưa bảng điều khiển về lại cổng 8080, nên nó dừng lại và cho bạn biết lý do
thay vì làm vậy. Hãy đưa giá trị đó vào `.env` và nút sẽ hoạt động.

!!! note "Bạn **không** cần build lại"
    CashPilot Club phát hành sẵn các image đa kiến trúc trên Docker Hub
    ([`drumsergio/cashpilot`](https://hub.docker.com/r/drumsergio/cashpilot),
    [`drumsergio/cashpilot-worker`](https://hub.docker.com/r/drumsergio/cashpilot-worker)).
    `docker compose build` / `--build` chỉ liên quan nếu bạn cố ý
    build từ mã nguồn bằng `docker-compose.build.yml`. Với các bản cài thông thường,
    `pull` + `up -d` là quy trình cập nhật đầy đủ và đúng.

### Ghim một phiên bản cụ thể { #pinning-a-specific-version }

Để ở lại một bản phát hành chính xác, hãy thay tag dòng phiên bản `X.Y` trong
`docker-compose.yml` bằng tag phát hành đầy đủ `X.Y.Z` trên cả
`drumsergio/cashpilot` và `drumsergio/cashpilot-worker` (luôn cùng một tag trên
cả hai), và xóa `pull_policy: always`. Xem các tag trên
[Docker Hub](https://hub.docker.com/r/drumsergio/cashpilot/tags).

Để chuyển sang một dòng phiên bản mới hơn, hãy sửa cả hai tag: trên máy chủ UI trước, rồi trên
mọi máy chủ worker. Hãy đọc
[các bước phát hành trong UPGRADING.md](upgrading.md) trước. Ngay cả một lần nâng cấp
phiên bản nhỏ cũng có thể đòi hỏi thay đổi trong file compose của bạn.

### Tự động cập nhật (tùy chọn) { #automating-updates-optional }

Nếu bạn muốn cập nhật không cần can thiệp, hãy cho một trình lập lịch chạy cùng hai lệnh đó,
ví dụ với một mục cron hằng ngày:

```cron
0 4 * * *  cd /path/to/cashpilot && docker compose pull && docker compose up -d
```

Hoặc chạy một công cụ tự cập nhật như [Watchtower](https://containrrr.dev/watchtower/)
hay [Diun](https://crazymax.dev/diun/) cho các container CashPilot Club. Những công cụ này
là tùy chọn. CashPilot Club không đi kèm trình cập nhật nào.

### Dọn dẹp image cũ { #cleaning-up-old-images }

CashPilot Club chỉ xóa một image sau khi một [bản cập nhật image ứng dụng](image-updates.md)
đã thay thế nó, và chỉ trên worker có Docker socket gốc. Ngoài trường hợp đó, mỗi lần cập nhật và mỗi lần triển khai lại
có thể để lại image trước đó trên đĩa. Trên một đội máy thử nghiệm gồm ba máy chủ, các image
CashPilot Club và ứng dụng kiếm tiền cũ tổng cộng khoảng 3 GB. Con số đó nhỏ so với
những gì các chương trình khác trên cùng máy chủ thường để lại, nên hãy xem
toàn bộ máy chủ:

```bash
docker system df
```

Giá trị `RECLAIMABLE` trên dòng `Images` là dung lượng Docker có thể giải phóng.

**Vì sao CashPilot Club không làm việc này cho bạn.** Worker kết nối tới Docker qua
socket proxy. Với image, proxy cho phép nó kéo một image và đọc một image theo tên,
ngoài ra không gì khác. Nó không thể liệt kê image của máy chủ hay xóa image nào. Một worker
làm được điều đó cũng sẽ thấy và xóa được image của mọi chương trình khác trên máy chủ.
Xem [những gì proxy từ chối](security-defaults.md#docker-socket-proxy).

**Bước 1: xóa các image lơ lửng (dangling).** Image lơ lửng không có tag. `docker image prune` giữ lại các image mà container đang chạy hoặc đã dừng đang sử dụng. Khi cập nhật qua một tag thay đổi như `X.Y` hoặc `latest`, các image lơ lửng có thể còn lại.

Lệnh này xóa các image lơ lửng trên toàn bộ máy chủ Docker, kể cả image của ứng dụng
khác. Hãy xem danh sách bằng `docker image ls --filter dangling=true` trước khi xóa image.

```bash
docker image prune
```

Lệnh này cũng xóa image bạn đã chạy trước một lần cập nhật qua tag di động: khi
image mới của dòng đó về, image cũ không còn tag. Để giữ đường quay lại, hãy ghi
lại phiên bản chính xác trước khi cập nhật (chân thanh bên hiển thị nó), để
bạn có thể kéo lại `drumsergio/cashpilot:<X.Y.Z>`. Hoặc ghim file compose vào
một tag `X.Y.Z` chính xác; khi đó image cũ giữ tag của nó và áp dụng bước 2.

Trong cron, `--force` bỏ qua bước xác nhận.

```cron
30 4 * * 0  docker image prune --force
```

!!! warning "Đừng thêm `-a`"
    `docker image prune -a` xóa mọi image mà hiện không container nào dùng,
    dù lơ lửng hay có tag. Điều đó bao gồm image của các stack bạn đã cố ý dừng
    và image bạn tự build trên máy mà không thể kéo lại.

**Bước 2: xóa các tag đã ghim cũ.** Một image được ghim vào một phiên bản vẫn giữ tag
sau khi bạn chuyển sang phiên bản mới hơn, nên `prune` bỏ qua nó. Các image CashPilot Club sau
được ghim:

| Kho | Cái gì ghim nó |
|---|---|
| `drumsergio/cashpilot` | File compose (một dòng phiên bản cũ, hoặc một phiên bản chính xác bạn đã ghim) |
| `drumsergio/cashpilot-worker` | File compose, giống như trên |
| `drumsergio/cashpilot-tunnel` | Worker, mỗi phiên bản worker một tag |
| `drumsergio/cashpilot-earnapp` | Mục EarnApp trong danh mục |
| `drumsergio/cashpilot-anyone` | Mục Anyone Protocol trong danh mục |

Điều tương tự áp dụng cho image của một dịch vụ bạn đã gỡ bỏ: tag của nó vẫn còn cho đến khi bạn
xóa. Một image trong danh mục được ghim theo digest, như MystNodes hoặc ProxyBase,
có thể trở thành image lơ lửng trong kho image cổ điển và bị xóa ở bước 1.
Kho image containerd có thể giữ lại tham chiếu digest cũ sau khi bạn đổi digest. Tìm tham chiếu bằng `docker image ls --digests`, kiểm tra rằng không có container nào dùng nó, rồi xóa đúng tham chiếu đó
bằng `docker image rm repo@sha256:<old-digest>`.

Giữ tag hiện tại và tag trước đó để có thể quay lại.
Liệt kê các tag có thể cân nhắc xóa. Container vẫn có thể dùng image qua ID hoặc tag khác. Ví dụ này dành cho image worker.
Với một kho khác trong bảng, hãy đổi `repo`:

```bash
repo=drumsergio/cashpilot-worker
used=$(docker ps -a --format '{{.Image}}')
docker image ls "$repo" --format '{{.Repository}}:{{.Tag}}' | grep -vxF "$used"
```

Kiểm tra xem container nào sử dụng image ngay trước khi xóa từng tag cũ. Lệnh chỉ xóa tag nếu Docker không tìm thấy container nào sử dụng image đó:

```bash
old_tag=X.Y.Z
image="$repo:$old_tag"
if containers=$(docker ps -aq --filter "ancestor=$image") && [ -z "$containers" ]; then
  docker image rm "$image"
fi
```

Bỏ qua `-f` và giữ image nếu Docker
báo xung đột. Docker có thể xóa tag trong khi container vẫn dùng image nếu còn tham
chiếu khác giữ dữ liệu image. Bạn có thể phải tải lại image nếu tạo lại container bằng tag đã xóa.

Cột **Host disk** (Đĩa máy chủ) của bảng điều khiển hiển thị dung lượng trống trên hệ thống file
chứa `/data` của worker. Image thường nằm trên cùng hệ thống file đó, dưới
thư mục dữ liệu gốc của Docker, nhưng không phải lúc nào cũng vậy. `docker info --format '{{.DockerRootDir}}'`
hiển thị thư mục dữ liệu gốc của Docker. Với kho image containerd, mặc định trên một
bản cài Docker Engine 29 mới, image nằm dưới thư mục gốc của containerd,
thường là `/var/lib/containerd`. `docker info --format '{{.Driver}}'` in ra
`overlayfs` với kho image containerd và `overlay2` với kho kiểu cũ.
Hãy kiểm tra dung lượng trống trên hệ thống file chứa thư mục áp dụng cho bạn.

## Các dịch vụ được hỗ trợ { #supported-services }

CashPilot Club hỗ trợ **<!-- n:live -->66<!-- /n --> dịch vụ** đang hoạt động hoặc ở giai đoạn beta, trong sáu nhóm:

- **Chia sẻ băng thông** (<!-- n:bandwidth -->18<!-- /n -->): chia sẻ băng thông internet của bạn để có thu nhập thụ động
- **DePIN** (<!-- n:depin -->15<!-- /n -->): các mạng hạ tầng vật lý phi tập trung
- **Điện toán GPU** (<!-- n:compute -->8<!-- /n -->): cho thuê GPU của bạn cho các tác vụ AI và điện toán
- **Lưu trữ** (<!-- n:storage -->3<!-- /n -->): chia sẻ dung lượng đĩa trên các mạng lưu trữ phi tập trung
- **Đào coin** (<!-- n:mining -->21<!-- /n -->): triển khai một trình đào hoặc theo dõi một pool theo địa chỉ nhận thanh toán ([Đào coin](mining.md))
- **Cảm biến**: truyền dữ liệu hiệu chỉnh GNSS từ một [trạm onocoy](guides/onocoy.md)

Trong số đó, **<!-- n:docker -->31<!-- /n -->** có thể được triển khai và quản lý tự động qua Docker. Danh mục cũng theo dõi <!-- n:tracked -->32<!-- /n --> dịch vụ bên ngoài (<!-- n:extension -->18<!-- /n --> tiện ích mở rộng trình duyệt, ứng dụng hoặc nút tự quản lý, <!-- n:gpu -->8<!-- /n --> nút GPU, <!-- n:mining_pools -->6<!-- /n --> pool đào coin). CashPilot Club đọc số dư của chúng ở những nơi có bộ thu thập. <!-- n:manual_miners -->3<!-- /n --> mục đào coin khác có liên kết đến hướng dẫn thiết lập bên ngoài và trang tổng quan của nhà cung cấp.

Xem toàn bộ danh mục trong mục [Hướng dẫn dịch vụ](guides/index.md).

## Bước tiếp theo { #next-steps }

- [Cách hoạt động](how-it-works.md) -- Tìm hiểu thiết kế tách UI + Worker
- [Quản lý đội máy](fleet.md) -- Triển khai trên nhiều máy chủ
- [Bảo vệ mạng gia đình](home-network-security.md) -- Giữ các container tránh xa LAN của bạn, và khi nào gVisor có ích
- [Hướng dẫn dịch vụ](guides/index.md) -- Hướng dẫn cài đặt chi tiết cho từng dịch vụ
- [Gỡ bỏ hoàn toàn CashPilot Club](uninstall.md) -- Xóa mọi thứ nó đã tạo, để bắt đầu lại hoặc để rời đi
