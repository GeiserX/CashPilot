---
source_hash: 2613f24ce585
---
# ProxyLite { #proxylite }

> **Danh mục:** Chia sẻ băng thông | **Trạng thái:** Đang hoạt động
>
> **Trang web:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

## Mô tả { #description }

ProxyLite kiếm tiền từ lưu lượng internet của bạn bằng cách chia sẻ băng thông với các tổ chức đã được xác minh. Hoạt động trên cả kết nối dân cư lẫn VPS/trung tâm dữ liệu. Thiết lập đơn giản, chỉ cần ID người dùng từ bảng điều khiển.

## Ước tính thu nhập { #earning-estimates }

| Chỉ số | Giá trị |
|--------|-------|
| Mức rút tối thiểu | — |
| Tần suất rút tiền | Khi có yêu cầu |
| Phương thức thanh toán | Sberbank, nạp tiền điện thoại (Nga và một số nước SNG), YooMoney, Visa/Mastercard/Belcard (BY) |

> Kiểm tra các cách rút tiền trước khi triển khai. Danh sách dựa trên một tài khoản không có tùy chọn PayPal hay tiền mã hóa. Số tiền tối thiểu chưa được xác minh. Nạp tiền điện thoại — Nga và một số nước SNG.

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

Sau khi đăng ký ở bước 1, User ID của bạn hiển thị trong bảng điều khiển ProxyLite của bạn. Đây là ID dạng số (ví dụ `521465`).

### 3. Triển khai bằng CashPilotClub { #3-deploy-with-cashpilotclub }

Trong giao diện web CashPilotClub, mở **Catalog** (Danh mục) và nhấn **Add** (Thêm) trên hàng **ProxyLite**, hoặc nhấn **+ Add service** (+ Thêm dịch vụ) trên thanh trên cùng rồi chọn dịch vụ tại đó. Dán User ID của bạn, sau đó nhấn **Deploy ProxyLite** (Triển khai ProxyLite).

## Cấu hình Docker { #docker-configuration }

- **Image:** `proxylite/proxyservice`
- **Nền tảng:** linux/amd64

### Biến môi trường { #environment-variables }

| Biến | Nhãn | Bắt buộc | Bí mật | Mô tả |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Có | Không | ID tài khoản ProxyLite của bạn (hiển thị trong bảng điều khiển ProxyLite của bạn sau khi đăng ký) |
