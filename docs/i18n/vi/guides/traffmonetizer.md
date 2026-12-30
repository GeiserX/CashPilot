---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **Danh mục:** Chia sẻ băng thông | **Trạng thái:** Đang hoạt động
>
> **Trang web:** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

## Mô tả { #description }

Traffmonetizer cho phép bạn kiếm tiền từ lưu lượng internet của mình bằng cách chia sẻ băng thông với các doanh nghiệp đã được xác minh. [Điều khoản](https://traffmonetizer.io/terms-of-service) của dịch vụ chỉ cho phép IP dân cư và cấm máy chủ, VPN cùng proxy, nên không nên chạy nó trên VPS. Dịch vụ dùng cách xác thực đơn giản bằng token được truyền qua tham số dòng lệnh. Hỗ trợ kiến trúc ARM cho Raspberry Pi và các thiết bị tương tự.

## Ước tính thu nhập { #earning-estimates }

| Chỉ số | Giá trị |
|--------|-------|
| Mức rút tối thiểu | $10 |
| Tần suất rút tiền | Khi có yêu cầu |
| Phương thức thanh toán | Tiền mã hóa, Ngân hàng |

> Các vị trí tại Hoa Kỳ/EU có thu nhập cao hơn. Mỗi đường truyền gia đình mà bạn chạy dịch vụ sẽ thêm một IP dân cư riêng. Điều khoản cấm VPN và proxy, nên proxy không phải cách để thêm IP.

> **Một IP công khai dùng chung lưu lượng.** Khi nhiều thiết bị dùng cùng một IP dân cư, Traffmonetizer chia lưu lượng giữa chúng. Thêm thiết bị trên đường truyền đó không làm tổng thu nhập tăng lên.

## Rút tiền { #cashing-out }

Tối thiểu $10. PayPal không còn được cung cấp. Trước tiên hãy lưu một phương thức rút tiền trong hồ sơ: USDT trên mạng Solana hoặc TON (phí thấp nhất), Arbitrum (phí thấp) hoặc Tron TRC20 (phí mạng cao), hoặc chuyển khoản ngân hàng từ $1.000. Địa chỉ đầu tiên bạn lưu có hiệu lực ngay; muốn thay đổi sau đó cần xác nhận qua email. Bảng điều khiển có thể yêu cầu một liên hệ nhắn tin (WhatsApp, Telegram hoặc Skype) trước lần rút đầu tiên. Một yêu cầu chỉ trả phần đô la nguyên và phần cent vẫn ở lại trong số dư.

## Chuyển tên miền (tháng 11 năm 2026) { #domain-move-to-traffmonetizerio-november-2026 }

Ngày 2 tháng 11 năm 2026, tên miền cũ ngừng phân giải: nhà đăng ký đã tạm giữ tên miền. Traffmonetizer chuyển trang web, bảng điều khiển và API sang một tên miền mới, thông báo qua email vào ngày 3 tháng 11 và phát hành image `traffmonetizer/cli_v2` mới ngay trong ngày. Các container dùng image cũ tiếp tục ghi `Status: [any ip] - disconnected` và không kiếm được gì.

Nếu bạn đã chạy Traffmonetizer trước khi chuyển:

1. **Xóa container khỏi VPS và máy chủ.** Không chạy Traffmonetizer trên VPS hoặc máy chủ. Nếu nó đã chạy ở đó, hãy xóa container trong CashPilotClub.
2. **Chỉ triển khai lại trên các worker có IP dân cư.** Trên mỗi worker có IP dân cư, mở hàng Traffmonetizer trong CashPilotClub và triển khai lại mà không thay đổi gì. Việc triển khai sẽ kéo image mới và giữ token cùng tên thiết bị của bạn. Sau đó `docker logs cashpilot-traffmonetizer` sẽ hiển thị `connected`. Token hiện tại của bạn vẫn hoạt động với container.
3. **Thay token của bộ thu thập thu nhập nếu bị từ chối.** Token chúng tôi đã sao chép từ bảng điều khiển cũ nhận `401 Unauthorized` từ API mới, còn một token mới từ bảng điều khiển mới hoạt động ngay. Nếu CashPilotClub báo token Traffmonetizer của bạn bị từ chối, hãy đăng nhập bảng điều khiển Traffmonetizer của bạn, sao chép `authToken` như ở bước 2 của phần thiết lập và dán vào **Settings → Earnings collection** (Cài đặt → Thu thập thu nhập).

Tài khoản, số dư và thiết bị được chuyển sang nguyên vẹn. Các liên kết giới thiệu trên tên miền cũ đã ngừng hoạt động. Nếu bạn chia sẻ liên kết giới thiệu Traffmonetizer của riêng mình, hãy giữ phần `?aff=<your code>` và chỉ đổi tên miền sang tên miền hiện tại, cũng là tên miền của liên kết đăng ký bên dưới.

## Yêu cầu { #requirements }

| Yêu cầu | Giá trị |
|-------------|-------|
| IP dân cư | Có (điều khoản cấm máy chủ, VPN và proxy) |
| Số thiết bị trên mỗi IP | Không giới hạn |
| Băng thông tối thiểu | Không có |
| Yêu cầu GPU | Không |
| Dung lượng lưu trữ tối thiểu | Không có |
| Nền tảng được hỗ trợ | Docker, Windows, Macos, Android |

## Hướng dẫn thiết lập { #setup-instructions }

### 1. Tạo tài khoản { #1-create-an-account }

Đăng ký tại [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

### 2. Lấy thông tin đăng nhập { #2-get-your-credentials }

Đăng nhập bảng điều khiển Traffmonetizer của bạn, nhấn F12, mở **Application → Local Storage → mục của bảng điều khiển Traffmonetizer** và sao chép giá trị `authToken`. Bộ thu thập thu nhập của CashPilotClub dùng cùng token này, trong **Settings → Earnings collection** (Cài đặt → Thu thập thu nhập).

### 3. Triển khai bằng CashPilotClub { #3-deploy-with-cashpilotclub }

Chọn một worker có IP dân cư. Trong giao diện web CashPilotClub, mở **Catalog** (Danh mục) và nhấn **Add** (Thêm) trên hàng **Traffmonetizer**, hoặc nhấn **+ Add service** (+ Thêm dịch vụ) trên thanh trên cùng rồi chọn dịch vụ tại đó. Dán token của bạn, sau đó nhấn **Deploy Traffmonetizer** (Triển khai Traffmonetizer).

## Cấu hình Docker { #docker-configuration }

- **Image:** `traffmonetizer/cli_v2`
- **Nền tảng:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub gắn nhãn mọi tag của image này là `linux/amd64`, kể cả các bản dựng ARM thật, nên Docker không thể tự chọn chúng. CashPilotClub triển khai `arm64v8` trên worker ARM 64-bit và `arm32v7` trên worker 32-bit, dựa vào kiến trúc mà worker báo cáo. Nếu chạy thủ công trên Raspberry Pi, hãy chỉ rõ tag `arm64v8` (hoặc `arm32v7`).

### Biến môi trường { #environment-variables }

| Biến | Nhãn | Bắt buộc | Bí mật | Mô tả |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Có | Có | Giá trị `authToken` trong Local Storage của trình duyệt trên bảng điều khiển hiện tại |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | Không | Không | Tên hiển thị trong bảng điều khiển để quản lý thiết bị (mặc định: `cashpilot-{hostname}`) |
| `HOME` | Data folder | Không | Không | Nơi agent giữ ID thiết bị, bên trong volume dữ liệu. Giữ nguyên (mặc định: `/var/lib/tm`) |

### ID thiết bị { #device-id }

Agent giữ ID thiết bị trong `$HOME/.config/traffmonetizer/cli_device_ids.json`. CashPilotClub đặt `HOME=/var/lib/tm` và gắn volume `traffmonetizer-data` vào đó, giống như [trang Docker Hub](https://hub.docker.com/r/traffmonetizer/cli_v2) của chính Traffmonetizer, nên thiết bị giữ ID qua các lần cập nhật image và triển khai lại. Mỗi bản sao thêm trên một worker có volume riêng (`traffmonetizer-data-2`, `-3`, ...) và ID thiết bị riêng. Xóa một bản sao sẽ xóa volume của nó.

Các bản sao triển khai trước khi có volume giữ ID trong chính container, nên mỗi lần cập nhật lại đăng ký một thiết bị mới. Lần triển khai lại đầu tiên sau khi nâng cấp tạo các volume, và mỗi bản sao đăng ký làm thiết bị mới một lần. Sau đó nó giữ ID của mình. Hãy xóa các thiết bị ngoại tuyến cũ trong bảng điều khiển Traffmonetizer nếu bạn muốn danh sách gọn gàng.
