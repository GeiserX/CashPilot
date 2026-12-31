---
source_hash: 52ef696e0271
---
# Tiền đang chờ: nhắc nhở trước khi bạn mất thu nhập { #money-waiting-reminders-before-you-lose-earnings }

Một số nhà cung cấp thu hồi tiền nếu nó nằm quá lâu. Một khoản số dư có thể hết hạn sau
nhiều tháng không hoạt động. Một khoảng thời gian nhận thưởng có thể đóng lại. Một nhà cung cấp có thể cấm
tài khoản, ngừng trả tiền hoặc đóng cửa trong khi số dư của bạn vẫn còn ở đó.
CashPilotClub đã đọc được phần lớn những gì nó cần để thấy trước các trường hợp này. Bảng
**Money waiting** (Tiền đang chờ) trên bảng điều khiển cho biết cần làm gì và trước khi nào, và
các kênh thông báo của bạn nhận một thông báo đẩy trước mỗi hạn chót. Một lời nhắc có
ngày cố định, chẳng hạn một khoảng thời gian nhận thưởng, cũng hiển thị trong chuông thông báo của bảng điều khiển.

CashPilotClub không bao giờ nhận thưởng hay rút tiền thay bạn. Mỗi lời nhắc liên kết tới
trang của chính nhà cung cấp, và bạn thao tác ở đó. Có hai ngoại lệ, cả hai
chỉ áp dụng khi điều khoản của nhà cung cấp cho phép và đều được mô tả trong
[Phần thưởng hằng ngày](daily-rewards.md): một phần thưởng mà chủ sở hữu nhận từ bảng Daily
rewards (Phần thưởng hằng ngày), và một phần thưởng mà CashPilotClub tự nhận sau khi chủ sở hữu bật
tính năng tự động nhận thưởng cho dịch vụ đó.

## Những gì nó nhắc bạn { #what-it-reminds-you-about }

**Quy tắc từ điều khoản của chính nhà cung cấp.** Mỗi quy tắc trích dẫn điều khoản hoặc
trang trợ giúp của nhà cung cấp, và ngày gần nhất có người đọc nó. Liên kết **Source** (Nguồn) trong
menu **More** (Thêm) của hàng sẽ mở trang đó.

| Dịch vụ | Lời nhắc | Khi nào |
|---|---|---|
| Grass | Nhận khoản USDC Stage 2 của bạn | Trước 21 Jan 2027: Grass đóng việc nhận thưởng vào 22 Jan 2027 và giữ lại phần không được nhận. |
| MystNodes | Nhận phần thưởng của tháng trước | Trong vòng 30 ngày sau mỗi đợt phân phối hằng tháng |
| Honeygain | Rút số dư của bạn | 24 tháng sau khi nó lần đầu đạt $20 |
| Honeygain | Giữ một thiết bị đang chia sẻ, hoặc thực hiện một khoản thanh toán | 6 tháng sau lần hoạt động hoặc thanh toán gần nhất |
| Bitping | Rút số dư của bạn | 12 tháng sau lần rút tiền gần nhất |
| Salad | Kiếm thêm một ít Reward Points, hoặc tiêu số dư của bạn | 12 tháng sau lần gần nhất số dư tăng. Tiêu một phần số dư không đặt lại mốc này. |

**Rút tiền.** CashPilotClub báo cho bạn khi số dư đạt mức tối thiểu của nhà cung cấp.
Điều này áp dụng cho mọi dịch vụ mà nó thu thập dữ liệu, trừ các dịch vụ tự
thanh toán. Số dư cũng phải có giá trị ít nhất $5, để một nhà cung cấp
có mức tối thiểu 5 cent không làm phiền bạn ngay từ cent đầu tiên. Khi mức tối thiểu của nhà cung cấp
cao hơn, mức tối thiểu của nhà cung cấp được áp dụng. Khi CashPilotClub không thể
quy đổi mức tối thiểu hoặc số dư, nó không hiển thị gì. Nó không bao giờ đoán rằng
bạn có thể rút tiền.

**Thông tin đăng nhập hết hạn.** Bạn nhận một thông báo đẩy trước khi token hoặc cookie đã lưu hết hạn.
CashPilotClub dùng ngày hết hạn mà chính thông tin đăng nhập ghi. Khi nó không ghi
ngày nào, CashPilotClub dùng thời hạn thông thường của loại thông tin đăng nhập đó, tính
từ ngày bạn lưu nó. Chủ sở hữu đã thấy nó trong **Needs attention** (Cần chú ý),
với nút **Renew** (Gia hạn), nên bảng này không lặp lại nó. Chỉ chủ sở hữu mới nhận
lời nhắc về thông tin đăng nhập từ API, giống như việc kiểm tra sức khỏe thông tin đăng nhập.
Một thông tin đăng nhập bị nhà cung cấp từ chối đã có trong chuông thông báo và đã được đẩy đi,
nên nó không đẩy lại.

**Bản xuất thu nhập hằng năm của bạn.** Từ ngày 1 đến ngày 31 tháng 1, chủ sở hữu nhận lời nhắc tải xuống bản xuất thu nhập của năm dương lịch trước nếu CashPilotClub có ghi nhận thu nhập trong năm đó.
[Xuất thu nhập để khai thuế](income-export.md#the-yearly-reminder) cho biết khi nào nên tải xuống.

## Những dịch vụ được áp dụng { #which-services-it-covers }

Lời nhắc áp dụng cho dịch vụ bạn dùng: một dịch vụ đã triển khai, một dịch vụ bạn thiết lập
là bên ngoài trong **Settings** (Cài đặt) (lưu thông tin đăng nhập của nó là đã thiết lập như vậy), hoặc một ứng dụng mà điện thoại báo về. Một dịch vụ bạn đã gỡ
vẫn được tính khi nó còn số dư, vì các đồng hồ không hoạt động bắt đầu chạy
khi nó dừng. Dịch vụ tùy chỉnh và dịch vụ đã ngừng không có lời nhắc.

## Trong chuông thông báo { #in-the-bell }

Chuông thông báo hiển thị hai loại lời nhắc:

- **Hạn chót.** Một quy tắc trong danh mục có ngày cố định, chẳng hạn việc nhận thưởng của Grass,
  hiển thị từ lần cảnh báo đầu tiên cho đến khi ngày đó qua. Mọi người có thể xem
  bảng điều khiển đều thấy nó. **Done** (Xong) ở đó giống như **Done** (Xong) trong Money waiting (Tiền đang chờ):
  nó ẩn lời nhắc với cả gia đình. **Snooze** (Tạm hoãn) và **Mute** (Tắt) trong Money
  waiting (Tiền đang chờ) cũng ẩn nó trong chuông thông báo.
- **Bản xuất thu nhập của bạn.** Chỉ dành cho chủ sở hữu, vì chỉ chủ sở hữu mới có thể tải xuống
  bản xuất. **Dismiss** (Bỏ qua) ẩn nó cho đến tháng 1 năm sau.

Các đồng hồ hoạt động, các khoảng thời gian hằng tháng và việc rút tiền chỉ ở trong Money waiting (Tiền đang chờ). Chúng
khác nhau với mỗi bản cài đặt và quay lại thường xuyên, nên chúng sẽ làm đầy
chuông thông báo.

## Ngày và "or earlier" (hoặc sớm hơn) { #dates-and-or-earlier }

Các đồng hồ hoạt động đếm từ những gì CashPilotClub đã ghi nhận:

- lần gần nhất số dư tăng,
- khoản thanh toán gần nhất,
- hoặc lần đọc đầu tiên bằng hoặc vượt mức tối thiểu.

Đôi khi đồng hồ đã bắt đầu trước lần đọc đầu tiên của CashPilotClub. Khi đó hạn chót
thực tế có thể sớm hơn những gì CashPilotClub thấy được, và hàng sẽ ghi
"by 3 Oct 2027 or earlier" (trước 3 Oct 2027 hoặc sớm hơn).

CashPilotClub xóa lịch sử thu nhập sau 400 ngày, còn đồng hồ của Honeygain
chạy trong 730 ngày. Vì vậy CashPilotClub lưu điểm bắt đầu của mỗi đồng hồ ngay lần đầu
thấy nó, và giữ lại sau khi phần lịch sử phía sau đã bị xóa. Một khoản thanh toán đặt lại
đồng hồ, trừ khi nhà cung cấp chỉ tính việc kiếm tiền. Salad là một ví dụ: một
khoản thanh toán còn để lại số dư không đặt lại mốc 12 tháng của nó.

Nhà cung cấp hiếm khi nói một ngày kết thúc vào giờ nào hay theo múi giờ nào. Vì vậy một
ngày cố định đến hạn vào ngày trước nó, và các cảnh báo đếm tới ngày đó. Vào
chính ngày đó, lời nhắc cho biết đó là ngày cuối cùng và khoảng thời gian có thể
đã đóng. Nó biến mất vào ngày hôm sau, vì tiền đã mất.
Một đồng hồ quá hạn vẫn ở lại và cho biết nhà cung cấp có thể đã xóa sổ
khoản tiền đó. Nó ở lại cho đến khi bạn đánh dấu là xong hoặc tắt nó, hoặc cho đến khi một khoản thanh toán
đặt lại nó.

## Những gì bạn có thể làm với một lời nhắc { #what-you-can-do-with-a-reminder }

Chủ sở hữu và người chỉnh sửa thấy các nút. Người xem chỉ thấy lời nhắc. Chỉ chủ sở hữu
mới có thể thao tác với lời nhắc về thông tin đăng nhập.

- **Done** (Xong), hoặc **Requested** (Đã yêu cầu) với một lần rút tiền, ẩn lời nhắc này. Một khoảng
  thời gian hằng tháng sẽ quay lại vào tháng sau. Một lần rút tiền quay lại một lần sau 14 ngày nếu
  số dư vẫn còn, và hỏi khoản thanh toán đã đến chưa. Thời điểm đó
  nằm trong khoảng 60 ngày khiếu nại mà hầu hết nhà cung cấp cho phép.
- **Snooze** (Tạm hoãn) ẩn nó trong một ngày hoặc một tuần và giữ lại các thông báo đẩy của nó. Việc tạm hoãn không bao giờ
  kéo dài qua lần cảnh báo cuối cùng trước hạn chót.
- **Mute** (Tắt), rồi **This reminder** (Lời nhắc này), tắt một lời nhắc. **Mute** (Tắt), rồi
  **All** (Tất cả) và tên dịch vụ, tắt mọi lời nhắc của dịch vụ đó. Một
  ví dụ: Honeygain ở chế độ JumpTask, nơi số dư không đổi là bình thường. Các lời nhắc
  đã tắt được liệt kê ở cuối bảng và trong **Settings** (Cài đặt) >
  **Notifications** (Thông báo), mỗi lời nhắc có **Unmute** (Bật lại).

Trên máy tính, mọi thao tác nằm trên một dòng dưới lời nhắc. Trên điện thoại,
**Snooze** (Tạm hoãn) và **Mute** (Tắt) được chuyển vào **More** (Thêm). Dưới lời nhắc, một liên kết nêu tên
quy tắc của nhà cung cấp và trang web của nó, ví dụ "Claim rules on
help.mystnodes.com, checked 24 Nov 2026" (Quy tắc nhận thưởng trên help.mystnodes.com, kiểm tra ngày 24 Nov 2026). Liên kết mở trang của chính nhà cung cấp
có quy tắc đó, và ngày cho biết lần gần nhất chúng tôi kiểm tra nó.

Cả gia đình dùng chung các lựa chọn này. Khi một người đánh dấu một lời nhắc là xong, nó
xong với mọi người. Mỗi lựa chọn được ghi vào nhật ký kiểm tra cùng tên của
người đã thực hiện.

## Thông báo đẩy { #pushes }

Lời nhắc được gửi tới các kênh bạn đặt cho cảnh báo: ntfy, một webhook hoặc Telegram
([cấu hình](configuration.md)). Khi không đặt kênh nào, bảng này là nơi duy nhất
chúng hiển thị.

- Mỗi lần cảnh báo một thông báo đẩy, và một thông báo vào ngày đến hạn. Ví dụ, Grass đẩy 60,
  30, 7 và 1 ngày trước 21 Jan 2027, ngày an toàn cuối cùng của nó, rồi vào 21 Jan, rồi
  vào 22 Jan, chính ngày đó, để báo rằng việc nhận thưởng có thể đã đóng. Một
  lời nhắc được thấy lần đầu 5 ngày trước ngày đến hạn của nó sẽ đẩy một lần, khi còn 5 ngày.
- Thông báo đẩy chờ đến khi hết giờ yên lặng, kéo dài từ 21:00 đến 09:00 trừ khi
  bạn thay đổi trong **Settings** (Cài đặt) > **Notifications** (Thông báo)
  ([mỗi lựa chọn làm gì](configuration.md#notifications)). CashPilotClub dùng múi giờ của
  chủ sở hữu đầu tiên trong **Settings** (Cài đặt), rồi đến `TZ` của container, rồi đến UTC.
  Trong lần kiểm tra đầu tiên sau giờ yên lặng, CashPilotClub gửi cảnh báo hiện tại nếu lời nhắc vẫn còn hiệu lực. Nếu giờ yên lặng kết thúc sau ngày hết hạn cố định, CashPilotClub gỡ lời nhắc mà không gửi thông báo đẩy đang chờ.
- Khi có hơn 3 thông báo đẩy đến hạn cùng lúc, bạn nhận một bản tóm tắt thay vào đó. Điều này
  xảy ra vào ngày bạn nâng cấp, khi mọi số dư vượt mức tối thiểu cùng xuất hiện
  một lúc.
- Một thông báo đẩy chứa dịch vụ, việc cần làm, những gì bạn sẽ mất, ngày và
  liên kết của nhà cung cấp. Nó không bao giờ chứa số dư, địa chỉ, id thiết bị hay
  tên worker. Các topic ntfy có thể là công khai.
- Payload của webhook chứa `kind: "obligation"`, để Home Assistant và các công cụ
  tương tự có thể định tuyến chúng. Lời nhắc bản xuất thu nhập hằng năm chứa
  `kind: "reminder"`.

## Dành cho người đóng góp danh mục { #for-catalog-contributors }

Các quy tắc nằm trong file YAML của mỗi dịch vụ, dưới `obligations:`.
`services/_schema.yml` mô tả các trường. Chỉ thêm một quy tắc khi
điều khoản hoặc tài liệu của chính nhà cung cấp nêu rõ nó, và khi CashPilotClub có thể thấy tín hiệu mà
quy tắc đó dựa vào. Liên kết của một quy tắc phải nằm trên tên miền của chính dịch vụ, vì các trang
nhận thưởng giả mạo tồn tại nhắm đúng vào những dịch vụ này. CI báo lỗi với một quy tắc không hợp lệ, và
với một quy tắc có ngày đã quá hơn 30 ngày.
