---
source_hash: 83dc46050e22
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
| Mức rút tối thiểu | 1.000 xu (10 RUB); thẻ Belarus 30.000 xu (300 RUB) |
| Tần suất rút tiền | Khi có yêu cầu |
| Phương thức thanh toán | Sberbank, nạp tiền điện thoại (Nga và một số nước SNG), YooMoney, Visa/Mastercard/Belcard (BY) |

> Kiểm tra các cách rút tiền trước khi triển khai. Tài khoản của chúng tôi (kiểm tra ngày 2026-12-31, 100 xu = 1 RUB) chỉ hiển thị bốn lựa chọn: Sberbank (tối thiểu 1.000 xu / 10 RUB, phí 0%, chỉ dành cho công dân Liên bang Nga), nạp tiền điện thoại cho Nga, Belarus, Kazakhstan và một số nước SNG (tối thiểu 1.000 xu / 10 RUB; 3.000 xu / 30 RUB ở một số nước SNG, phí 0%), YooMoney (tối thiểu 1.000 xu / 10 RUB, phí 0%, dành cho công dân mọi quốc gia) và thẻ Visa/MasterCard/Belcard của Belarus (tối thiểu 30.000 xu / 300 RUB, phí 0% hoặc 1,5 BYN với các ngân hàng ngoài BNB và BSB, quy đổi sang BYN). Trang chủ công khai của ProxyLite vẫn quảng cáo PayPal, tiền mã hóa (Bitcoin) và Payeer và mục FAQ có nhắc đến QIWI, nhưng không tùy chọn nào trong số đó xuất hiện trong tài khoản của chúng tôi.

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
