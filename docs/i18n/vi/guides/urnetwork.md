---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **Danh mục:** Chia sẻ băng thông | **Trạng thái:** Đang hoạt động
>
> **Trang web:** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

## Mô tả { #description }

URnetwork là một mạng VPN phi tập trung và chia sẻ băng thông. Bạn kiếm tiền bằng cách cung cấp băng thông với vai trò nhà cung cấp cộng đồng. Container của nhà cung cấp xác thực bằng email và mật khẩu tài khoản của bạn (lệnh con `auth-provide` của tệp nhị phân), lưu JWT phiên trong volume `urnetwork-data`, rồi bắt đầu cung cấp mà không cần trích xuất token thủ công.

## Ước tính thu nhập { #earning-estimates }

| Chỉ số | Giá trị |
|--------|-------|
| Mức rút tối thiểu | Không nêu |
| Tần suất rút tiền | Theo epoch (hằng tuần), cần yêu cầu nhận |
| Phương thức thanh toán | Tiền mã hóa (SN25α trên Bittensor) |

> Hoạt động trên cả VPS và IP dân cư. Được trả bằng SN25α (subnet 25 của Bittensor) theo epoch hằng tuần kể từ ngày 06-10-2026. Hỗ trợ chế độ proxy cho thiết lập nhiều IP.

## Yêu cầu { #requirements }

| Yêu cầu | Giá trị |
|-------------|-------|
| IP dân cư | Không |
| Băng thông tối thiểu | Không có |
| Yêu cầu GPU | Không |
| Dung lượng lưu trữ tối thiểu | Không có |
| Nền tảng được hỗ trợ | Docker, Windows, Macos, Linux, Android |

## Hướng dẫn thiết lập { #setup-instructions }

### 1. Tạo tài khoản { #1-create-an-account }

Đăng ký tại [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

### 2. Lấy thông tin đăng nhập { #2-get-your-credentials }

Nhà cung cấp đăng nhập bằng email và mật khẩu tài khoản URnetwork của bạn. Cần tài khoản? Hãy đăng ký qua [URnetwork](https://ur.io/c?bonus=1Q3G19). Nếu bạn tạo tài khoản bằng đăng nhập Google hoặc Apple, trước tiên hãy đặt mật khẩu cho tài khoản: nhà cung cấp chạy không giao diện nên không có trình duyệt để thực hiện quy trình SSO.

### 3. Triển khai bằng CashPilotClub { #3-deploy-with-cashpilotclub }

Trong giao diện web CashPilotClub, mở **Catalog** (Danh mục) và nhấn **Add** (Thêm) trên hàng **URnetwork**, hoặc nhấn **+ Add service** (+ Thêm dịch vụ) trên thanh trên cùng rồi chọn dịch vụ tại đó. Nhập email và mật khẩu rồi nhấn **Deploy URnetwork** (Triển khai URnetwork). Nhà cung cấp xác thực ở lần khởi động đầu (`Jwt written to /root/.urnetwork/jwt` trong nhật ký), giữ phiên trong volume `urnetwork-data`, rồi bắt đầu cung cấp.

### 4. Nhận tiền { #4-get-paid }

URnetwork trả cho nhà cung cấp bằng SN25α, token của subnet 25 Bittensor. Số dư tín dụng Settlement v2 được tích lũy và không hết hạn.

1. Đăng nhập tài khoản URnetwork của bạn và mở **Earnings** (Thu nhập). Cổng thuê bao xử lý các khoản thanh toán cho gói thuê bao.
2. Liên kết coldkey Bittensor của bạn và đồng ý cho phép nhận thanh toán.
3. Chờ khoản thanh toán tự động hoặc dùng **Claim now** (Nhận ngay) khi trang cho biết bạn đủ điều kiện. URnetwork chịu phí mạng cho cả hai lựa chọn.

Để nhận trực tiếp, hãy dùng khóa gas EVM có nạp TAO. SN25α được chuyển vào coldkey của bạn. [API quyết toán URnetwork](https://ur.io/docs/api/other)

> **Đã triển khai URnetwork trước đây nhưng không bao giờ kiếm được gì?** Các bản phát hành CashPilotClub trước bản sửa này yêu cầu biến `UR_AUTH_TOKEN` mà tệp nhị phân của nhà cung cấp chưa từng đọc, nên container chỉ chạy mà không xác thực (issue #344). Hãy nâng cấp CashPilotClub, rồi **Deploy** (Triển khai) lại URnetwork từ danh mục bằng email và mật khẩu của bạn.

## Ứng dụng Android { #android-app }

Ứng dụng URnetwork trên Android ban đầu chỉ là một ứng dụng khách VPN, với **Provide mode** (Chế độ cung cấp) đặt là **Never** (Không bao giờ). Việc cài đặt và đăng nhập không chia sẻ gì và cũng không kiếm được gì cho đến khi bạn bật tính năng cung cấp:

1. Mở **Account > Settings > Provide mode** (Tài khoản > Cài đặt > Chế độ cung cấp) và chọn **Always** (Luôn luôn). (**Auto** (Tự động) chỉ chia sẻ công khai khi VPN của chính bạn đang kết nối; **Network** (Mạng) chỉ chia sẻ với các thiết bị của riêng bạn.) Ngay bên dưới, hãy để **Allow providing on cellular network** (Cho phép cung cấp qua mạng di động) ở trạng thái tắt, trừ khi bạn muốn tiêu tốn dữ liệu di động.
2. Trong **Settings > General** (Cài đặt > Chung), bật **Ignore battery optimizations** (Bỏ qua tối ưu hóa pin) để Android không dừng việc chia sẻ trong nền.
3. Mở **Earnings** (Thu nhập) và liên kết một ví Bittensor để có thể nhận các khoản thanh toán.

Khi bật Provide mode, lưu lượng của người khác sẽ được định tuyến qua kết nối của bạn.

## Cấu hình Docker { #docker-configuration }

- **Image:** `bringyour/community-provider:g4-latest` (kênh phát hành mà [tài liệu nhà cung cấp](https://docs.ur.io/provider) gọi là ổn định nhất)
- **Nền tảng:** linux/amd64, linux/arm64

### Biến môi trường { #environment-variables }

| Biến | Nhãn | Bắt buộc | Bí mật | Mô tả |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Có | Không | Email tài khoản URnetwork của bạn |
| `UR_PASSWORD` | Password | Có | Có | Mật khẩu tài khoản URnetwork của bạn (không có dấu cách); được `auth-provide` sử dụng, phiên được giữ trong volume |
