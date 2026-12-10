---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Danh mục:** Chia sẻ băng thông | **Trạng thái:** Đang hoạt động
>
> **Trang web:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

## Mô tả { #description }

Chia sẻ băng thông internet không dùng đến và kiếm thu nhập thụ động. Honeygain định tuyến lưu lượng thu thập thông tin web, phân phối nội dung và nghiên cứu thị trường qua kết nối của bạn. Đây là một trong những nền tảng chia sẻ băng thông lâu đời nhất với hơn 12 triệu người dùng và hơn 1 triệu lượt thanh toán đã hoàn tất.

## Ước tính thu nhập { #earning-estimates }

| Chỉ số | Giá trị |
|--------|-------|
| Khoảng thu nhập hằng tháng | $0 đến $5 (ước tính) |
| Tính theo | thiết bị |
| Mức rút tối thiểu | $20 |
| Tần suất rút tiền | Khi có yêu cầu |
| Phương thức thanh toán | PayPal, Tiền mã hóa |

> Thay đổi theo vị trí. IP tại Hoa Kỳ/EU kiếm được nhiều hơn. Tối đa 10 thiết bị trên mỗi tài khoản.

## Rút tiền { #cashing-out }

Tối thiểu $20 (20.000 credit). Có hai lựa chọn: PayPal qua Tipalti, phí khoảng 15%, hoặc credit JumpTask không phí, được trả vào ví JumpTask. Một yêu cầu cần mã gồm 6 chữ số được gửi qua email. Khoản thanh toán PayPal đầu tiên vẫn ở trạng thái "waiting for details" (đang chờ thông tin) cho đến khi bạn đăng ký trên Tipalti qua liên kết họ gửi bằng email. Liên kết đó chỉ dùng được một lần, nên hãy mở khi bạn có thể hoàn tất trong một lượt và có điện thoại bên cạnh: sau khi đặt mật khẩu, Tipalti yêu cầu bạn xác nhận số điện thoại di động bằng SMS (mã hết hạn trong vài phút), sau đó hỏi họ tên, địa chỉ, quốc gia và ngày sinh, cùng địa chỉ PayPal của bạn. Tipalti thu $2,02 cho mỗi khoản thanh toán; hãy chọn USD để tránh phí chuyển đổi tiền tệ 1,9–3% của họ. Khoản thanh toán được thực hiện trong vòng 2 ngày làm việc. Số dư được trừ khỏi tài khoản của bạn ngay khi bạn gửi yêu cầu, ngay cả khi khoản thanh toán vẫn đang chờ Tipalti. Mỗi lần đăng nhập Tipalti sau đó đều gửi mã SMS mới, trừ khi bạn đánh dấu tùy chọn ghi nhớ thiết bị trong 30 ngày. Vào tháng 10 năm 2026, Tipalti không yêu cầu một người nhận tiền tại Tây Ban Nha nộp mẫu thuế.

## Yêu cầu { #requirements }

| Yêu cầu | Giá trị |
|-------------|-------|
| IP dân cư | Có |
| Số thiết bị trên mỗi IP | 1 |
| Số thiết bị trên mỗi tài khoản | 10 |
| Băng thông tối thiểu | Không có |
| Yêu cầu GPU | Không |
| Dung lượng lưu trữ tối thiểu | Không có |
| Nền tảng được hỗ trợ | Docker, Windows, Macos, Linux, Android |

## Hướng dẫn thiết lập { #setup-instructions }

### 1. Tạo tài khoản { #1-create-an-account }

Đăng ký tại [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

### 2. Lấy thông tin đăng nhập { #2-get-your-credentials }

Container đăng nhập bằng email và mật khẩu bạn dùng tại dashboard.honeygain.com. Bộ thu thập thu nhập của CashPilotClub dùng cùng hai thông tin này, trong **Settings → Earnings collection** (Cài đặt → Thu thập thu nhập).

### 3. Triển khai bằng CashPilotClub { #3-deploy-with-cashpilot }

Trong giao diện web CashPilotClub, mở **Catalog** (Danh mục) và nhấn **Add** (Thêm) trên hàng **Honeygain**, hoặc nhấn **+ Add service** (+ Thêm dịch vụ) trên thanh trên cùng rồi chọn dịch vụ tại đó. Nhập email và mật khẩu, sau đó nhấn **Deploy Honeygain** (Triển khai Honeygain).

## Khi một bản sao ngừng nhận việc { #when-one-copy-stops-getting-work }

Một bản sao Honeygain có thể vẫn kết nối nhưng hầu như không nhận lưu lượng trong nhiều ngày trong khi các bản sao khác của bạn vẫn hoạt động. Container của nó vẫn chạy, nhật ký trông bình thường và số dư của bạn vẫn tăng nhờ các bản sao khác, nên không có dấu hiệu nào khác cho thấy điều đó.

Nếu bạn chạy từ hai bản sao trở lên, CashPilotClub so sánh lưu lượng mà mỗi bản sao gửi. Khi một bản sao gửi ít hơn 5% trung vị của các bản sao khác trong 12 giờ liên tiếp, CashPilotClub cảnh báo bạn qua biểu tượng chuông và thông báo. Trung vị cũng phải đạt ít nhất 10 MB mỗi giờ trong từng giờ đó, để khoảng thời gian tất cả các bản sao đều ít lưu lượng không tạo cảnh báo. Cảnh báo biến mất khi bản sao truyền lưu lượng trở lại. CashPilotClub không tự khởi động lại bản sao. Hãy xem nhật ký của nó và khởi động lại từ bảng điều khiển nếu tình trạng đứng vẫn kéo dài.

## Cấu hình Docker { #docker-configuration }

- **Image:** `honeygain/honeygain`
- **Nền tảng:** linux/amd64, linux/arm64, linux/arm/v7

### Biến môi trường { #environment-variables }

| Biến | Nhãn | Bắt buộc | Bí mật | Mô tả |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Có | Không | Email tài khoản Honeygain của bạn |
| `HONEYGAIN_PASSWORD` | Password | Có | Có | Mật khẩu tài khoản Honeygain của bạn |
| `HONEYGAIN_DEVICE_NAME` | Device name | Không | Không | Tên hiển thị trong bảng điều khiển Honeygain của bạn (mặc định: `cashpilot-{hostname}`) |
