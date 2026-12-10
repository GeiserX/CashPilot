---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Danh mục:** Chia sẻ băng thông | **Trạng thái:** Đang hoạt động
>
> **Trang web:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

## Mô tả { #description }

Earn.fm trả tiền cho bạn khi chia sẻ băng thông internet. Xác thực bằng khóa API dạng UUID từ bảng điều khiển. Image Docker nhẹ với quy trình triển khai đơn giản.

## Ước tính thu nhập { #earning-estimates }

| Chỉ số | Giá trị |
|--------|-------|
| Khoảng thu nhập hằng tháng | $0 đến $3 (ước tính) |
| Tính theo | thiết bị |
| Mức rút tối thiểu | $15 |
| Tần suất rút tiền | Khi có yêu cầu |
| Phương thức thanh toán | Tiền mã hóa, PayPal, Thẻ quà tặng, Ngân hàng |

> Nền tảng tương đối mới. Thu nhập thay đổi theo vị trí và lượng băng thông khả dụng.

## Rút tiền { #cashing-out }

Tối thiểu $15. Các phương thức: USDT trên BEP20 hoặc Polygon (phí $1) hoặc TRC20 (phí $3), PayPal, thẻ quà tặng Amazon hoặc Starbucks từ $15, hoặc chuyển khoản ngân hàng từ $1.000 với phí chuyển khoản được khấu trừ. Trước lần rút đầu tiên, bạn điền hồ sơ thanh toán (tên pháp lý và địa chỉ), được dùng cho các biên nhận rút tiền.

## Yêu cầu { #requirements }

| Yêu cầu | Giá trị |
|-------------|-------|
| IP dân cư | Ưu tiên; cho phép VPS/trung tâm dữ liệu |
| Số thiết bị trên mỗi IP | 1 |
| Băng thông tối thiểu | Không có |
| Yêu cầu GPU | Không |
| Dung lượng lưu trữ tối thiểu | Không có |
| Nền tảng được hỗ trợ | Docker, Linux |

## Hướng dẫn thiết lập { #setup-instructions }

### 1. Tạo tài khoản { #1-create-an-account }

Đăng ký tại [Earn.fm](https://earn.fm/ref/GEISYB91).

<small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

### 2. Lấy khóa API { #2-get-your-api-key }

Sau khi đăng ký, vào [app.earn.fm](https://app.earn.fm) > Account Settings (Cài đặt tài khoản) và sao chép khóa API dạng UUID của bạn.

### 3. Triển khai bằng CashPilotClub { #3-deploy-with-cashpilot }

Trong giao diện web CashPilotClub, mở **Catalog** (Danh mục) và nhấn **Add** (Thêm) trên hàng **Earn.fm**, hoặc nhấn **+ Add service** (+ Thêm dịch vụ) trên thanh trên cùng rồi chọn dịch vụ tại đó. Dán khóa API của bạn và nhấn **Deploy Earn.fm** (Triển khai Earn.fm).

Khóa API chỉ chạy ứng dụng khách. Để xem số dư trên bảng điều khiển CashPilotClub, hãy thêm email và mật khẩu Earn.fm của bạn trong **Settings → Earnings collection** (Cài đặt → Thu thập thu nhập).

## Ngường vận hành đội máy (Fleetshare) { #fleet-operators-fleetshare }

Earn.fm cũng cung cấp cấp nhà cung cấp tên **Fleetshare** cho các đội máy lớn hơn. Fleetshare không được liệt kê như một dịch vụ trong danh mục CashPilotClub: nó yêu cầu đội ngũ phê duyệt thủ công, KYC trực tuyến và hợp đồng nhà cung cấp đã ký, còn image container của nó dùng mạng máy chủ và kéo Watchtower, điều xung đột với các mặc định cách ly mạng và ghim image của CashPilotClub. Xem [các điều kiện tiên quyết của Fleetshare](https://docs.fleetshare.ch/get-started/prerequisits/) nếu bạn trực tiếp vận hành một đội máy đủ điều kiện.

## Cấu hình Docker { #docker-configuration }

- **Image:** `earnfm/earnfm-client`
- **Nền tảng:** linux/amd64, linux/arm64, linux/arm/v7

### Biến môi trường { #environment-variables }

| Biến | Nhãn | Bắt buộc | Bí mật | Mô tả |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key | Có | Có | Khóa API dạng UUID từ app.earn.fm > Account Settings |
