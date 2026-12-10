---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Danh mục:** Chia sẻ băng thông | **Trạng thái:** Đang hoạt động
>
> **Trang web:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

## Mô tả { #description }

Repocket cho phép bạn kiếm thu nhập thụ động bằng cách chia sẻ băng thông internet không dùng đến. IP dân cư kiếm được nhiều nhất; IP VPS/trung tâm dữ liệu được chấp nhận với mức trả thấp hơn. Container Docker xác thực bằng email tài khoản và khóa API từ bảng điều khiển Repocket (không phải mật khẩu của bạn).

## Ước tính thu nhập { #earning-estimates }

| Chỉ số | Giá trị |
|--------|-------|
| Khoảng thu nhập hằng tháng | $0 đến $4 (ước tính) |
| Tính theo | thiết bị |
| Mức rút tối thiểu | $4 ($2 sau lần rút đầu tiên) |
| Tần suất rút tiền | Khi có yêu cầu |
| Phương thức thanh toán | Thẻ quà tặng (Tremendous), Tiền mã hóa (USDT trên Polygon) |

> IP dân cư kiếm được nhiều hơn. IP VPS/trung tâm dữ liệu được chấp nhận nhưng với mức trả thấp hơn.

## Rút tiền { #cashing-out }

Repocket đặt mức tối thiểu theo từng tài khoản: $4 trước lần rút đầu tiên và $2 sau đó vào tháng 10 năm 2026, thấp hơn nhiều so với mức $20 mà dịch vụ từng quảng cáo. Các phương thức: Tremendous (gửi đến email của bạn) hoặc USDT trên Polygon. Mỗi yêu cầu được xác nhận qua một liên kết gửi bằng email trong vòng 2 giờ và chỉ một yêu cầu có thể đang chờ tại một thời điểm. Vào tháng 10 năm 2026, Repocket từ chối một yêu cầu qua Tremendous với thông báo "Please, message support" (Vui lòng nhắn tin cho bộ phận hỗ trợ), trong khi USDT trên Polygon được thực hiện thành công.

## Yêu cầu { #requirements }

| Yêu cầu | Giá trị |
|-------------|-------|
| IP dân cư | Có |
| Số thiết bị trên mỗi tài khoản | Repocket có thể áp đặt giới hạn. Điều khoản của dịch vụ không nêu mức trần cố định. |
| Băng thông tối thiểu | Không có |
| Yêu cầu GPU | Không |
| Dung lượng lưu trữ tối thiểu | Không có |
| Nền tảng được hỗ trợ | Docker, Windows, Macos, Linux, Android |

## Hướng dẫn thiết lập { #setup-instructions }

### 1. Tạo tài khoản { #1-create-an-account }

Đăng ký tại [Repocket](https://link.repocket.com/b1zM).

<small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

### 2. Lấy khóa API { #2-get-your-api-key }

Đăng nhập và mở [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet) (Chia sẻ băng thông). Sao chép **API key** (Khóa API) hiển thị dưới **Use this API key with Docker** (Dùng khóa API này với Docker). Chính khóa API này, chứ không phải mật khẩu tài khoản, là thứ container Docker dùng để xác thực.

### 3. Triển khai bằng CashPilotClub { #3-deploy-with-cashpilot }

Trong giao diện web CashPilotClub, mở **Catalog** (Danh mục) và nhấn **Add** (Thêm) trên hàng **Repocket**, hoặc nhấn **+ Add service** (+ Thêm dịch vụ) trên thanh trên cùng rồi chọn dịch vụ tại đó. Nhập email tài khoản và khóa API, sau đó nhấn **Deploy Repocket** (Triển khai Repocket). Khóa này là UUID phiên bản 4: tám ký tự thập lục phân, sau đó ba nhóm bốn ký tự, rồi mười hai ký tự, phân tách bằng dấu gạch nối. CashPilotClub từ chối mọi giá trị khác trước khi liên hệ worker, nên mật khẩu bị dán nhầm không bao giờ được gửi tới container. Bộ thu thập thu nhập trong **Settings → Earnings collection** (Cài đặt → Thu thập thu nhập) là thông tin đăng nhập riêng bằng email và mật khẩu tài khoản của bạn; nó không cấu hình container.

### Khôi phục container liên tục khởi động lại { #recover-a-container-that-keeps-restarting }

Container Repocket được khởi động với mật khẩu hoặc bất kỳ giá trị sai nào khác trong `RP_API_KEY` sẽ ghi lỗi 403 `Access denined.` vào nhật ký (chính tả đó là của Repocket), thoát, rồi Docker khởi động lại nó. Thay đổi image CashPilotClub hoặc khởi động lại container không làm thay đổi môi trường của nó, nên cách duy nhất để thoát là tạo container mới:

1. Mở Repocket trên bảng điều khiển và nhấn **Remove** (Xóa). Không có gì bị mất: Repocket giữ số dư và thiết bị của bạn ở phía dịch vụ.
2. Triển khai lại Repocket và nhập khóa API từ [trang Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). CashPilotClub hiện từ chối giá trị cũ đã ghi, nên việc triển khai lại không thể khôi phục giá trị đó.
3. Kiểm tra nhật ký và số lần khởi động lại của container sau một phút để xác nhận nó kết nối được.

## Cấu hình Docker { #docker-configuration }

- **Image:** `repocket/repocket`
- **Nền tảng:** linux/amd64, linux/arm64

### Biến môi trường { #environment-variables }

| Biến | Nhãn | Bắt buộc | Bí mật | Mô tả |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Có | Không | Email tài khoản Repocket của bạn |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | Có | Có | Khóa API Repocket từ trang Bandwidth sharing của bảng điều khiển (không phải mật khẩu tài khoản của bạn) |
