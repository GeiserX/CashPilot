---
source_hash: ef8f60532293
---
# EarnApp { #earnapp }

> **Danh mục:** Chia sẻ băng thông | **Trạng thái:** Đang hoạt động
>
> **Trang web:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

!!! danger "EarnApp cấm cách CashPilotClub chạy nó: hãy đọc phần này trước"

    Trung tâm trợ giúp của EarnApp nêu: **"Nghiêm cấm cài EarnApp trên máy ảo
    (VM), container Docker hoặc dịch vụ lưu trữ."** EarnApp cũng nêu
    **máy chủ cá nhân hoặc gia đình** và **"bất kỳ thiết bị nào được dùng cho mục đích kinh doanh hoặc
    kiếm tiền"** là những môi trường bị cấm, và cho biết hình phạt là
    **tài khoản của bạn bị chấm dứt mà không báo trước** cùng mọi **khoản thanh toán
    đang chờ bị hủy**.

    CashPilotClub triển khai mọi dịch vụ dưới dạng container Docker, thường trên một máy chủ
    gia đình. **Triển khai EarnApp qua CashPilotClub nghĩa là bạn biết rõ và chấp nhận
    rủi ro đó.** Hướng dẫn này được giữ lại để bạn quyết định khi đã nắm đủ thông tin, chứ không phải để
    rủi ro bị che giấu sau một liên kết đăng ký.

    EarnApp vẫn hỗ trợ máy tính để bàn, máy tính xách tay, điện thoại và Raspberry Pi thông thường qua
    trình cài đặt của riêng nó. Nếu muốn kiếm tiền với EarnApp, đó là cách không
    khiến tài khoản và số dư của bạn gặp rủi ro, và CashPilotClub không thể quản lý cách đó.

## Mô tả { #description }

EarnApp của Bright Data cho phép bạn bán băng thông không dùng đến để có thu nhập thụ động. Bright Data là mạng proxy lớn nhất thế giới, hỗ trợ việc thu thập dữ liệu cho các công ty Fortune 500.

## Ước tính thu nhập { #earning-estimates }

| Chỉ số | Giá trị |
|--------|-------|
| Mức rút tối thiểu | $10 |
| Tần suất rút tiền | Khi có yêu cầu (có tự động đổi: PayPal tối thiểu $10, Wise tối thiểu $10, Amazon tối thiểu $50) |
| Phương thức thanh toán | PayPal, Thẻ quà tặng Amazon, Wise |

> Phụ thuộc nhiều vào vị trí. IP tại Hoa Kỳ/EU kiếm được nhiều nhất. Thu nhập tăng theo lượng băng thông được sử dụng.

## Rút tiền { #cashing-out }

Bật tự động đổi một lần và EarnApp sẽ tự trả tiền mỗi khi số dư đạt mức tối thiểu của phương thức: PayPal $10, Wise $10, Amazon $50. Các khoản thanh toán PayPal đến từ Bright Data Ltd. Vào tháng 10 năm 2026, một khoản thanh toán PayPal nhận được thấp hơn khoảng 2% so với số dư đã đổi.

## Yêu cầu { #requirements }

| Yêu cầu | Giá trị |
|-------------|-------|
| IP dân cư | Có |
| Số thiết bị trên mỗi tài khoản | 15 |
| Băng thông tối thiểu | Không có |
| Yêu cầu GPU | Không |
| Dung lượng lưu trữ tối thiểu | Không có |
| Nền tảng được hỗ trợ | Docker, Windows, Macos, Linux, Android |

## Hướng dẫn thiết lập { #setup-instructions }

### 1. Tạo tài khoản { #1-create-an-account }

Đăng ký tại [EarnApp](https://earnapp.com/i/TSMD9wSm).

<small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

### 2. Tạo UUID cho nút { #2-make-a-node-uuid }

Mỗi thiết bị cần UUID riêng: `sdk-node-` theo sau là 32 ký tự thập lục phân viết thường. Tạo một UUID bằng:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Dùng UUID mới trên mỗi máy. Hai container có cùng UUID được tính là một thiết bị.

### 3. Triển khai bằng CashPilotClub { #3-deploy-with-cashpilotclub }

Trong giao diện web CashPilotClub, mở **Catalog** (Danh mục) và nhấn **Add** (Thêm) trên hàng **EarnApp**, hoặc nhấn **+ Add service** (+ Thêm dịch vụ) trên thanh trên cùng rồi chọn dịch vụ tại đó. Dán UUID vào **Node UUID** rồi nhấn **Deploy EarnApp** (Triển khai EarnApp).

### 4. Liên kết thiết bị với tài khoản của bạn { #4-link-the-device-to-your-account }

Bước này dễ bị bỏ sót và bạn sẽ mất tiền nếu bỏ sót nó. Một nút chưa từng được liên kết
vẫn chạy và vẫn truyền lưu lượng, nhưng EarnApp ghi nhận thu nhập của nó cho thiết bị chứ không phải cho
bạn. Số dư của bạn không thay đổi, nên có vẻ như nút không kiếm được gì.

Sau khi triển khai, CashPilotClub hiển thị liên kết thiết bị trong kết quả triển khai.
Bạn cũng tìm thấy nó trong nhật ký container (`docker logs cashpilot-earnapp`).
Một bản sao chạy qua proxy có UUID riêng và chạy dưới tên `cashpilot-earnapp-p<proxy id>`, nên
liên kết của nó nằm trong nhật ký của container đó (`docker logs cashpilot-earnapp-p<proxy id>`).
Docker giữ mỗi nhật ký từ lúc container khởi động, nên liên kết vẫn còn đó
sau khi kết quả triển khai không còn hiển thị.
Mở liên kết một lần cho mỗi thiết bị khi đang đăng nhập EarnApp. Trang sẽ
hiển thị "Device successfully linked" (Liên kết thiết bị thành công).

Để kiểm tra, hãy mở **Passive income** (Thu nhập thụ động) trong bảng điều khiển EarnApp. Mọi thiết bị bạn chạy đều phải có trong
danh sách. Nếu thiếu một thiết bị, thiết bị đó chưa được liên kết. Liên kết muộn vẫn được: thu nhập trong thời gian
chưa liên kết sẽ chuyển vào số dư của bạn khi bạn liên kết. Một nút của chính chúng tôi đã chạy mà không liên kết trong
95 ngày, và việc liên kết đã cộng toàn bộ thu nhập của khoảng thời gian đó cùng một lúc.

Hãy liên kết lại mỗi khi triển khai lại với UUID mới. Việc triển khai lại giữ nguyên UUID thì không cần làm gì thêm.

## Cấu hình Docker { #docker-configuration }

- **Image:** `drumsergio/cashpilot-earnapp:1.665.73-r5`, image do CashPilotClub tự xây dựng
- **Nền tảng:** linux/amd64, linux/arm64, linux/arm/v7

Image không chứa mã của Bright Data. Ở lần khởi động đầu, nó tải bản dựng EarnApp đã ghim
từ CDN của Bright Data, kiểm tra sha256 và lưu vào bộ nhớ đệm trong volume `earnapp-data`, nên
lần khởi động đầu cần truy cập được CDN đó. `EARNAPP_UUID` phải là `sdk-node-` theo sau là 32
ký tự thập lục phân viết thường, đúng như kết quả mà `earnapp showid` in ra. Nếu `earnapp run` thoát,
image sẽ khởi động lại nó bên trong cùng container và ghi điều đó vào nhật ký: bản thân container
vẫn tiếp tục chạy. EarnApp không bao giờ trả lại bộ nhớ và mức dùng tăng theo lưu lượng, nên image cũng
khởi động lại `earnapp run` khi nó dùng ba phần tư giới hạn bộ nhớ của container: 192 MB
với giới hạn 256 MB mà CashPilotClub đặt. Một thiết bị được chuyển từ `fazalfarhan01/earnapp:lite` giữ nguyên
UUID và volume.

Có một ngoại lệ đối với việc ghim: CDN của Bright Data chỉ giữ bản dựng mà trình cài đặt của nó cung cấp tại thời điểm hiện tại.
Nếu bản dựng đã ghim không còn và volume không có bản sao trong bộ nhớ đệm, image sẽ chạy bản dựng mà
trình cài đặt chỉ định, chỉ kiểm tra với file `.sha256` không có chữ ký của chính CDN, và ghi vào nhật ký
rằng nó đã làm vậy ở mỗi lần khởi động. Bản sao đã lưu trong bộ nhớ đệm của bản dựng được ghim sẽ được kiểm tra với giá trị ghim ở mỗi lần khởi động. Xem mục Upgrades trong
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

Nếu bạn cần image khác, hãy đặt nó trong hộp **Advanced** (Nâng cao) của biểu mẫu triển khai. Với `venatum/earnapp`
chỉ tag `lite` hoạt động: `venatum/earnapp` (`latest`) và `venatum/earnapp:debian` khởi động
systemd và cần container đặc quyền, nên CashPilotClub từ chối chúng, giống như nó từ chối mọi image
khởi động một hệ thống init.

### Biến môi trường { #environment-variables }

| Biến | Nhãn | Bắt buộc | Bí mật | Mô tả |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Có | Không | ID nút EarnApp của bạn: sdk-node- theo sau là 32 ký tự thập lục phân viết thường, như 'earnapp showid' in ra |
