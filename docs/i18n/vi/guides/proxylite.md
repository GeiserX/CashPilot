---
source_hash: b9821f4054b3
---
# ProxyLite { #proxylite }

> **Danh mục:** Chia sẻ băng thông | **Trạng thái:** Đang hoạt động
>
> **Trang web:** [proxylite.ru](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

## Mô tả { #description }

ProxyLite kiếm tiền từ lưu lượng internet của bạn bằng cách chia sẻ băng thông với các tổ chức đã được xác minh. Hoạt động trên cả kết nối dân cư lẫn VPS/trung tâm dữ liệu. Thiết lập đơn giản, chỉ cần ID người dùng từ bảng điều khiển. Hoa hồng giới thiệu trọn đời hào phóng ở mức 15%.

## Ước tính thu nhập { #earning-estimates }

| Chỉ số | Giá trị |
|--------|-------|
| Khoảng thu nhập hằng tháng | $0 đến $3 (ước tính) |
| Tính theo | thiết bị |
| Mức rút tối thiểu | $5 |
| Tần suất rút tiền | Khi có yêu cầu |
| Phương thức thanh toán | Tiền mã hóa, PayPal |

> IP dân cư kiếm được nhiều hơn. Kết nối VPS/trung tâm dữ liệu được chấp nhận với mức trả thấp hơn.

## Yêu cầu { #requirements }

| Yêu cầu | Giá trị |
|-------------|-------|
| IP dân cư | Không |
| Băng thông tối thiểu | Không có |
| Yêu cầu GPU | Không |
| Dung lượng lưu trữ tối thiểu | Không có |
| Nền tảng được hỗ trợ | Docker, Windows, Linux |

## Hướng dẫn thiết lập { #setup-instructions }

### 1. Tạo tài khoản { #1-create-an-account }

Đăng ký tại [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Mở liên kết, sau đó đăng nhập bằng Google hoặc VK trên trang web trong cùng cửa sổ trình duyệt trước khi cài ứng dụng để thông tin giới thiệu được giữ lại.

<small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

### 2. Lấy thông tin đăng nhập { #2-get-your-credentials }

Sau khi đăng ký ở bước 1, User ID của bạn hiển thị trong bảng điều khiển tại `lk.proxylite.ru`. Đây là ID dạng số (ví dụ `521465`).

### 3. Triển khai bằng CashPilotClub { #3-deploy-with-cashpilot }

Trong giao diện web CashPilotClub, mở **Catalog** (Danh mục) và nhấn **Add** (Thêm) trên hàng **ProxyLite**, hoặc nhấn **+ Add service** (+ Thêm dịch vụ) trên thanh trên cùng rồi chọn dịch vụ tại đó. Dán User ID của bạn, sau đó nhấn **Deploy ProxyLite** (Triển khai ProxyLite).

## Cấu hình Docker { #docker-configuration }

- **Image:** `proxylite/proxyservice`
- **Nền tảng:** linux/amd64

### Biến môi trường { #environment-variables }

| Biến | Nhãn | Bắt buộc | Bí mật | Mô tả |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Có | Không | ID tài khoản ProxyLite của bạn (xem trong bảng điều khiển tại lk.proxylite.ru sau khi đăng ký) |
