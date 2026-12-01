---
source_hash: 8dce62a2140c
---
# Xuất thu nhập để khai thuế { #income-export-for-taxes }

Mở **Payouts** (Thanh toán), tìm **Income for taxes** (Thu nhập để khai thuế), rồi chọn khoảng ngày, tiền tệ và định dạng. **This year** (Năm nay) tính đến hôm nay, còn **Last year** (Năm ngoái) bao gồm năm dương lịch trước. Để trống các ngày để xuất toàn bộ lịch sử có sẵn tính đến hôm nay. CashPilot dùng ngày theo UTC và bao gồm cả hai đầu của khoảng.

**Format** (Định dạng) có ba lựa chọn:

- **CashPilot CSV (all rows)** (CSV của CashPilot, tất cả các hàng). Mọi hàng earned, accrued và payout, với các cột bên dưới.
- **Koinly universal: payouts (cash basis)** (Koinly universal: khoản thanh toán, cơ sở tiền mặt). Một file mà Koinly nhập nguyên trạng. File có một hàng cho mỗi khoản thanh toán đã được xác nhận. Xem [File Koinly](#koinly-file).
- **Koinly universal: earnings (accrual basis)** (Koinly universal: thu nhập, cơ sở dồn tích). Cùng định dạng Koinly, với thu nhập earned và accrued được cộng dồn theo từng tháng UTC đã kết thúc.

Bản xuất này không phải là tư vấn thuế. Nó ghi lại những gì CashPilot đã thấy. Các quy định thuế tại nơi bạn khai thuế quyết định bạn phải khai báo những gì và khi nào.

CashPilot xóa các lần đọc thu nhập 400 ngày sau khi ghi nhận chúng. CashPilot giữ lại lần đọc cũ hơn cuối cùng của mỗi dịch vụ để có thể đo phần tăng tiếp theo. File CSV dùng phần lịch sử còn lại, nên một năm đã qua có thể chỉ chứa một phần thu nhập đã kiếm được hoặc đã tích lũy của năm đó.

## Lời nhắc hằng năm { #the-yearly-reminder }

Từ ngày 1 tháng 12 đến ngày 31 tháng 1, CashPilot nhắc chủ sở hữu tải bản xuất. Lời nhắc hiện trong chuông trên bảng điều khiển cùng liên kết đến bản xuất và trang này. Các kênh thông báo nhận lời nhắc một lần vào tháng 12 và một lần vào tháng 1, ngoài giờ yên lặng được đặt trong **Cài đặt** > **Thông báo**. Giờ yên lặng mặc định là từ 21:00 đến 09:00. Lời nhắc chỉ hiện nếu CashPilot có số liệu lớn hơn 0 hoặc có khoản thanh toán đã xác nhận cho năm đó.

- **Vào tháng 12**, lời nhắc cho biết năm sắp kết thúc. Hầu hết các quốc gia đánh thuế theo năm dương lịch, trong đó có Tây Ban Nha.
- **Vào tháng 1**, năm đã trọn vẹn. Đây cũng là tháng cuối cùng còn đủ dữ liệu của cả năm: các lần đọc bị xóa sau 400 ngày, nên những ngày đầu tiên của năm bắt đầu bị xóa từ đầu tháng 2. Việc nộp hồ sơ khai thuế thường diễn ra muộn hơn, ví dụ từ tháng 4 đến tháng 6 ở Tây Ban Nha, vì vậy hãy tải dữ liệu của năm về trong tháng 1 và giữ lại file.

**Dismiss** (Bỏ qua) vào tháng 12 sẽ ẩn lời nhắc đến ngày 1 tháng 1, khi nó hiện thêm một lần nữa cho cả năm đã trọn vẹn. **Dismiss** (Bỏ qua) vào tháng 1 sẽ ẩn lời nhắc đến tháng 12 năm sau.

## Chọn cơ sở kế toán { #choose-an-accounting-basis }

- **Cơ sở tiền mặt.** Dùng các hàng payout. Chúng ghi nhận số tiền mà dịch vụ đã thanh toán. CashPilot chỉ bao gồm các khoản thanh toán đã được xác nhận.
- **Cơ sở dồn tích.** Dùng các hàng earned và accrued. Hàng earned cho thấy số tiền bạn có thể rút theo điều khoản của dịch vụ. Hàng accrued cho thấy số tiền chưa thanh toán trong pool mà pool có thể không bao giờ trả.

Dùng một cơ sở cho cùng một khoản thu nhập. Cộng thêm các hàng payout vào các hàng earned và accrued có thể tính cùng một khoản tiền hai lần. Hãy kiểm tra cơ sở nào áp dụng cho hồ sơ khai thuế của bạn.

## Các cột CSV { #csv-columns }

| Cột | Ý nghĩa |
|---|---|
| date | Ngày UTC của lần đọc sau hoặc của khoản thanh toán. Một khoản thanh toán dùng ngày bạn đã nhập hoặc ngày CashPilot phát hiện ra nó. |
| period_start | Ngày UTC của lần đọc trước đó cho dịch vụ và nguồn này. Để trống với các khoản thanh toán. Một khoảng trống giữa các lần đọc nghĩa là số tiền bao gồm toàn bộ khoảng thời gian đó. |
| kind | earned, accrued hoặc payout. |
| service | ID dịch vụ trong CashPilot. |
| coin | Mã tiền tệ hoặc token như CashPilot đã ghi nhận. |
| amount | Số tiền bằng tiền tệ hoặc token đó. |
| usd_rate | Số đô la Mỹ cho mỗi đơn vị coin. |
| usd_value | Số tiền quy ra đô la Mỹ. |
| local_currency | Tiền pháp định bạn đã chọn cho bản xuất. |
| local_rate | Số đơn vị tiền tệ bạn chọn cho mỗi đô la Mỹ. |
| local_value | Số tiền quy ra tiền tệ bạn đã chọn. |
| method | Phương thức thanh toán, nếu có ghi nhận. |

Giá trị quy đổi để trống nghĩa là không có tỷ giá. Số tiền gốc vẫn có mặt. CashPilot bỏ qua các điểm nội bộ như điểm Grass trong các lần đọc thu nhập. Lần đọc đầu tiên của mỗi nguồn cung cấp một số dư đầu kỳ. Các hàng sau ghi nhận phần tăng thêm, nên file CSV có thể bắt đầu sau lần đọc cũ nhất trong khoảng đã chọn.

Nếu có nhiều hơn một nguồn đọc cùng một tài khoản, file CSV có thể tính khoản thu nhập đó nhiều hơn một lần.

Tỷ giá USD đến từ lần đọc sau hoặc từ bản ghi thanh toán. Khi CashPilot bổ sung giá cho một lần đọc, nó dùng giá của CoinGecko lúc 00:00 UTC của ngày đó. CashPilot dùng tỷ giá tham chiếu gần nhất của ECB vào hoặc trước ngày của hàng để quy đổi USD sang tiền tệ bạn đã chọn. Cách này bao gồm cả cuối tuần, ngày lễ và những ngày ECB chưa công bố tỷ giá. [Tỷ giá hằng ngày của Frankfurter](https://frankfurter.dev/v1/)

Frankfurter liệt kê các tiền tệ sau cho bản xuất. [Các tiền tệ được hỗ trợ](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR và ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD và ZAR.

Chọn USD nếu tiền tệ của bạn nằm ngoài danh sách đó hoặc Frankfurter không khả dụng.

## File Koinly { #koinly-file }

Hai định dạng Koinly dùng template Universal của Koinly. Koinly đọc các cột theo tên. [Template Universal của Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

Ví dụ này dùng các số tiền giả định.

| Cột | Những gì CashPilot ghi |
|---|---|
| Date | Thời gian UTC theo dạng YYYY-MM-DD HH:mm:ss. Một khoản thanh toán giữ thời gian đã ghi nhận của nó. Một khoản thanh toán bạn nhập thủ công có giờ 12:00:00. Một hàng thu nhập theo tháng dùng ngày cuối cùng của tháng đó lúc 00:00:00. |
| Sent Amount, Sent Currency | Để trống. Thu nhập là một khoản nạp vào, nên chỉ phía Received được điền. |
| Received Amount, Received Currency | Số tiền, và coin như CashPilot đã ghi nhận. |
| Fee Amount, Fee Currency | Để trống. CashPilot không ghi nhận phí. |
| Net Worth Amount, Net Worth Currency | Giá trị bằng tiền tệ bạn đã chọn. Nếu thiếu tỷ giá đó, giá trị được tính bằng USD. Cả hai để trống khi coin không có giá, và khi đó Koinly dùng giá của riêng nó. Một hàng theo tháng chỉ có giá trị khi mọi lần đọc trong hàng đó đều có giá trị bằng cùng một tiền tệ. |
| Tag | mining cho các dịch vụ đào coin, reward cho các dịch vụ DePIN, và other income cho các dịch vụ băng thông, lưu trữ và điện toán. Koinly tính cả ba là thu nhập. |
| Description | CashPilot, ID dịch vụ, và phương thức thanh toán hoặc tháng mà hàng bao gồm, từ ngày đầu tiên đến ngày cuối cùng của tháng đó. |
| TxHash | Để trống. CashPilot không ghi nhận mã băm giao dịch. |

Koinly tính giá một báo cáo thuế theo số giao dịch trong một năm thuế: tối đa 100, 1.000, 3.000 hoặc 10.000. [Các gói thuế của Koinly](https://support.koinly.io/en/articles/9856841-tax-plans) Các lần đọc thu nhập đến khoảng một lần mỗi ngày cho mỗi dịch vụ, nên một hàng cho mỗi lần đọc khiến 10 dịch vụ có khoảng 3.650 hàng mỗi năm. Vì lý do này, file dồn tích có một hàng cho mỗi tháng, dịch vụ, coin và loại: khoảng 120 hàng mỗi năm cho 10 dịch vụ. Mỗi lần đọc nhận giá trị của chính ngày của nó trước khi CashPilot cộng nó vào tháng. Do đó, khi mọi lần đọc đều có giá trị, tổng giá trị của tháng giống như trong file CSV của CashPilot. Cái giá phải trả là ngày: Koinly thấy coin đến vào ngày cuối cùng của tháng. Hãy dùng file CSV của CashPilot nếu bạn phải khai báo từng khoản nhận vào đúng ngày của nó.

File dồn tích chỉ chứa các tháng UTC trọn vẹn, đã kết thúc, nên một hàng theo tháng thường giữ nguyên sau khi bạn nhập:

- Khoảng ngày được làm tròn theo ranh giới tháng. Ngày bắt đầu lùi về ngày 1 của tháng đó, và ngày kết thúc tiến tới ngày cuối cùng của tháng đó.
- Tháng hiện tại bị loại ra cho đến khi kết thúc, vì lần đọc của hôm nay vẫn còn thay đổi. Hãy xuất lại sau khi tháng kết thúc để thêm tháng đó.
- Một tháng cũng bị loại ra nếu việc xóa sau 400 ngày có thể xóa một trong các lần đọc của tháng đó. **Income for taxes** (Thu nhập để khai thuế) cho biết file chứa những tháng nào trước khi bạn tải về.
- Một lần xuất sau lặp lại ngày, coin và số tiền của mỗi hàng, nên Koinly bỏ qua hàng đó vì là bản trùng lặp. [Cơ chế phát hiện trùng lặp của Koinly](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Một Net Worth để trống có thể có giá trị sau này, khi CashPilot điền một giá còn thiếu. Koinly giữ hàng mà bạn đã nhập đầu tiên.
- Một tháng đã kết thúc vẫn có thể thay đổi. Khi bạn ghép nối CashPilot Desktop, nó gửi các lần đọc trước đó, và CashPilot có thể điền một giá còn thiếu sau này. Sau khi bạn ghép nối một client, hoặc khi tổng của một tháng khác với Koinly, trước tiên hãy tải bản xuất mới về và xác nhận nó vẫn chứa tháng đó (các tháng cũ hơn đã quá thời hạn lưu giữ bị loại ra). Sau đó xóa vĩnh viễn các hàng CashPilot của tháng đó trong Koinly trước khi nhập file mới. Xóa thông thường chỉ gạch bỏ một hàng. Khi đó Koinly bỏ qua cùng hàng đó trong file mới vì là bản trùng lặp, và khoản thu nhập đó bị thiếu. [Koinly: xóa và xóa vĩnh viễn giao dịch](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Nếu khoảng ngày không chứa tháng nào đã kết thúc, CashPilot từ chối xuất và cho biết lý do.

File tiền mặt có một hàng cho mỗi khoản thanh toán đã được xác nhận. Các khoản thanh toán thường ít hơn nhiều so với các lần đọc, nên cơ sở tiền mặt giữ số giao dịch ở mức thấp nhất. Hãy dùng nó nếu hồ sơ khai thuế của bạn cho phép.

Nếu bạn tạo lại một khoản thanh toán đã nhập và hàng tương ứng trong Koinly đã bị xóa vĩnh viễn, hãy nhập lại khoản thanh toán từ bản xuất mới. Nếu hàng gốc vẫn còn, hãy so sánh toàn bộ hai hàng, gồm cả cột Description và Tag. Nếu hai hàng khớp, hãy giữ hoặc khôi phục hàng gốc. Nếu chúng khác nhau, hãy kiểm tra xem khoản thanh toán đã sửa có trong bản xuất mới hay không. Sau đó, xóa vĩnh viễn hàng cũ trong Koinly trước khi nhập hàng thay thế. Nếu chỉ thay đổi giá trị quy đổi, thao tác xóa thông thường vẫn có thể chặn việc nhập hàng thay thế.

Mỗi file Koinly dùng một cơ sở kế toán. File theo cơ sở tiền mặt chứa các khoản thanh toán, còn file theo cơ sở dồn tích chứa thu nhập. Không nhập cả hai file vào cùng một tài khoản Koinly. Nếu nhiều nguồn đọc cùng một tài khoản của nhà cung cấp, hãy kiểm tra xem file theo cơ sở dồn tích có tính trùng thu nhập không.

Trước khi nhập file theo cơ sở tiền mặt, hãy dùng mã dịch vụ trong cột Description để tìm các khoản thanh toán đến ví mà Koinly đã đồng bộ. Đối chiếu mỗi khoản thanh toán với một khoản nạp đã đồng bộ riêng. So sánh ngày và giờ theo UTC, loại coin và số lượng. Nếu chưa chắc hai giao dịch khớp nhau, Koinly hiển thị khoản chuyển hoặc số lượng nạp khác, hãy giữ hàng CSV và đối chiếu lại các giao dịch trước khi nhập.

Nếu CSV có Net Worth Amount cho khoản thanh toán khớp, hãy so sánh số tiền và loại tiền tệ đó với giá trị của khoản nạp đã đồng bộ. Nếu giá trị khác hoặc bị thiếu và bạn muốn dùng giá trị trong CSV, hãy nhập tổng giá trị của cả khoản nạp bằng loại tiền tệ ghi trong CSV. [Đặt giá trị trong Koinly](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Trước khi xóa hàng khớp khỏi CSV, hãy gắn thẻ khoản nạp đã đồng bộ trong Koinly và kiểm tra xem nó có xuất hiện dưới dạng thu nhập hay không. Sau đó, chỉ xóa những hàng khớp khỏi CSV. Nếu đã nhập khoản thanh toán đó vào Koinly, hãy xóa hàng CashPilot trùng lặp trong Koinly.

Koinly có thể từ chối tag trên một khoản nạp bằng tiền pháp định, chẳng hạn một khoản thanh toán USD vào PayPal. Khi đó Koinly không tính hàng đó là thu nhập. Hãy kiểm tra báo cáo thu nhập của Koinly, và lấy thu nhập bằng tiền pháp định từ file CSV của CashPilot nếu Koinly bỏ sót.

Nhập file vào một ví Koinly dưới dạng file CSV tùy chỉnh. Chưa có tài khoản Koinly? Bạn có thể đăng ký qua [liên kết giới thiệu](https://koinly.io/?via=FFF185D5) của CashPilot (bạn không mất thêm chi phí nào; Koinly trả hoa hồng cho dự án trên các gói trả phí) hoặc truy cập trực tiếp [koinly.io](https://koinly.io).

## Nhập vào công cụ khác { #import-into-another-tool }

Chuyển file CSV sang định dạng của công cụ trước khi nhập. Trước tiên hãy chọn các hàng theo cơ sở kế toán của bạn. Bỏ qua các hàng payout của một ví mà công cụ đã đồng bộ.

### rotki { #rotki }

Dùng Generic Events với các tiêu đề cột sau.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Đặt Type là Income và Location là external. rotki cũng chấp nhận Deposit, Withdrawal, Loss, Spend và Staking khi các loại đó mô tả đúng một sự kiện. Ánh xạ coin sang Currency, amount sang Amount và service sang Description. Dùng mã định danh tài sản của rotki ở những chỗ nó khác với mã coin. Chuyển date thành dấu thời gian Unix theo UTC tính bằng mili giây. Để trống cả hai trường phí. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

Chọn một định dạng Koinly trong **Format** (Định dạng). Xem [File Koinly](#koinly-file). Nếu muốn tự ánh xạ file CSV của CashPilot, hãy dùng các cột bắt buộc của template Universal.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Định dạng Date là YYYY-MM-DD HH:mm:ss theo UTC. Đặt Received Amount từ amount và Received Currency từ coin. Để trống cả hai trường Sent. Với các giá trị đã biết, ánh xạ local_value và local_currency sang các cột tùy chọn Net Worth Amount và Net Worth Currency. Dùng cột Tag cho mining hoặc reward khi phù hợp. Description và TxHash là tùy chọn. [Template Universal của Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

Chưa có tài khoản Koinly? Bạn có thể đăng ký qua [liên kết giới thiệu](https://koinly.io/?via=FFF185D5) của CashPilot (bạn không mất thêm chi phí nào; Koinly trả hoa hồng cho dự án trên các gói trả phí) hoặc truy cập trực tiếp [koinly.io](https://koinly.io).

### CoinTracking { #cointracking }

Chuyển các hàng thu nhập sang định dạng CSV thông thường của CoinTracking. Custom Importer yêu cầu các trường giao dịch ở cả hai phía, còn một hàng thu nhập chỉ có phía mua. [Yêu cầu của CoinTracking Custom Importer](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Đặt Type là Income hoặc Mining tùy trường hợp. Ánh xạ amount sang Buy Amount, coin sang Buy Currency và service sang Comment. Để trống các trường Sell. Định dạng Date là DD.MM.YYYY HH:MM:SS. Bản xuất cung cấp ngày UTC, nên hãy dùng 00:00:00 cho giờ. Dùng nhãn loại theo ngôn ngữ tài khoản của bạn. [Định dạng CSV thông thường của CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

Chưa có tài khoản CoinTracking? Liên kết đăng ký này giảm 10% cho mọi gói trả phí: https://cointracking.info?ref=G962413. Đây là liên kết giới thiệu. CoinTracking trả cho dự án CashPilot 20% số tiền bạn trả, và bạn không phải trả thêm.
