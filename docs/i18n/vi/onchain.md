---
source_hash: 47c31afd6ef6
---
# Số dư thanh toán on-chain { #on-chain-payout-balances }

Mở **Payouts** (Thanh toán) để xem số dư tại một địa chỉ nhận thanh toán công khai. Bitcoin dùng
[mempool.space](https://mempool.space/docs/api/rest) và Kaspa dùng
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon và Solana dùng
các nút RPC công khai. CashPilot có thể đọc các địa chỉ này mà không cần khóa.

| Những gì bạn thấy | Ý nghĩa |
|---|---|
| Một số tiền | Trình khám phá đã báo một số dư. Số dư được báo bằng không sẽ hiện là không. Di chuột lên số tiền để xem nguồn. |
| **Pending** (Đang chờ) | Trên Bitcoin, trình khám phá thấy một thay đổi chưa được xác nhận. Dấu cộng nghĩa là tiền đang đến. Dấu trừ nghĩa là tiền đang được chi. Số tiền đã xác nhận được hiển thị riêng. |
| **Could not check** (Không kiểm tra được) | Trình khám phá không phản hồi hoặc gửi dữ liệu mà CashPilot không đọc được. |
| **Address not valid** (Địa chỉ không hợp lệ) | Địa chỉ không qua được bước kiểm tra định dạng. CashPilot đã bỏ qua yêu cầu. |
| **Private chain** (Chuỗi riêng tư) | Đọc số dư Monero cần khóa xem riêng tư (private view key) của bạn. Hãy kiểm tra số dư trong ví của bạn. CashPilot không bao giờ hỏi bạn khóa này. |
| Một dấu gạch ngang | Hàng này không có địa chỉ hoặc trình đọc, hoặc việc tra cứu đang tắt. Khi một thiết lập tắt việc tra cứu, hãy di chuột lên dấu gạch ngang để xem đó là thiết lập nào. |

Endpoint công khai của Kaspa báo một số dư duy nhất. Nó không cung cấp số tiền
đang chờ riêng.

Cột on-chain hiển thị số dư tại địa chỉ ngay lúc này. Nó có thể bao gồm
các khoản chuyển từ nguồn khác. Số dư chưa thanh toán của pool cho thấy những gì pool
vẫn đang giữ cho bạn. Một khoản thanh toán OCEAN qua Lightning không xuất hiện trong
số dư on-chain. Số dư cũng không cho bạn biết khoản chuyển nào đến từ
pool của bạn.

## Những gì đã đến địa chỉ { #what-arrived-at-the-address }

Bên dưới số dư, mỗi hàng còn cho biết đã từng có gì đến địa chỉ hay chưa.
Số dư thấp không chứng minh điều gì: việc chuyển tiền của bạn đi trông đúng như vậy.
Vì thế CashPilot đọc các khoản chuyển đến thay vào đó. Thông tin này mô tả địa chỉ.
Nó không đánh giá liệu một dịch vụ có nợ bạn một khoản thanh toán hay không.

| Những gì bạn thấy | Ý nghĩa |
|---|---|
| **Transfers have arrived** (Đã có khoản chuyển đến) | Ít nhất một khoản chuyển có giá trị đã đến địa chỉ. Nó không cho biết ai đã gửi hay khoản đó trị giá bao nhiêu. |
| **Nothing received yet** (Chưa nhận được gì) | Trình khám phá đã liệt kê toàn bộ lịch sử của địa chỉ và chưa từng có gì đến. Điều đó là bình thường trước khi một dịch vụ đạt mức thanh toán tối thiểu của bạn, hoặc với một dịch vụ chỉ thanh toán khi bạn yêu cầu. |
| **Receipts not checked** (Chưa kiểm tra khoản nhận) | Trình khám phá bị lỗi, lịch sử dài hơn một trang, một khoản thanh toán vẫn chưa được xác nhận, hoặc không có trình khám phá nào trả lời được cho chuỗi này. Di chuột lên để xem lý do. |

Bitcoin trả lời mà không cần khóa. Ethereum và Polygon cần
[khóa API Etherscan](https://etherscan.io/apis) của riêng bạn trong `CASHPILOT_ETHERSCAN_API_KEY`,
vì các nút RPC công khai không thể liệt kê các khoản chuyển. CashPilot không kèm khóa dùng chung nào.
Khi đó Etherscan sẽ thấy những địa chỉ bạn kiểm tra, gắn với tài khoản của bạn.

Trên Ethereum và Polygon, CashPilot đọc mọi danh sách mà Etherscan lưu cho
địa chỉ: các khoản chuyển token (ERC-20, ERC-721 và ERC-1155), giao dịch thường và
giao dịch nội bộ, phần thưởng khối và, trên Ethereum, phần thưởng uncle và các khoản rút
của validator. Một khoản chuyển từ địa chỉ đến chính nó không được tính. Có một khoản ghi có
mà không trình khám phá nào liệt kê: một hợp đồng token có thể cấp token cho một địa chỉ
trong lúc hợp đồng đang được tạo, mà không có bản ghi chuyển khoản. Không dịch vụ nào thanh toán theo cách đó.

Kaspa chỉ hiển thị "Transfers have arrived" (Đã có khoản chuyển đến), khi địa chỉ có số dư:
trình khám phá công khai của nó không đáng tin cậy để liệt kê toàn bộ lịch sử của một địa chỉ.
Solana vẫn không được kiểm tra: một khoản thanh toán bằng token rơi vào một tài khoản token riêng
mà lịch sử của chính địa chỉ không liệt kê.

Một `CASHPILOT_ONCHAIN_URL_<CHAIN>` rỗng cũng tắt việc kiểm tra này cho
chuỗi đó.

## Chọn nơi gửi yêu cầu tra cứu { #choose-where-the-lookup-goes }

Mỗi lần tra cứu chia sẻ địa chỉ nhận thanh toán công khai của bạn và IP của máy chủ UI với
trình khám phá. Trình khám phá có thể liên kết các địa chỉ bạn kiểm tra từ cùng một IP.

Đặt URL gốc trong môi trường của container UI nếu bạn tự chạy nút riêng.
Để trống biến để dùng giá trị mặc định. Đặt nó thành giá trị rỗng để tắt
việc tra cứu cho chuỗi đó.

Ví dụ, một file override Compose cho dịch vụ UI có thể chứa:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Dùng URL gốc của API Esplora hoặc Kaspa khi cấu hình Bitcoin hoặc Kaspa.
Endpoint Bitcoin cũng cung cấp độ khó của mạng và phần thưởng khối cho
[thu nhập dự kiến](fleet.md#running-costs) của một pool Bitcoin. Việc đọc đó cần một
backend mempool (API `/v1/mining` của nó); một máy chủ Esplora thuần chỉ trả lời
việc tra cứu số dư, và khi đó hàng của pool không hiển thị số tiền dự kiến.
Với Ethereum, Polygon và Solana, hãy đặt các biến tương ứng
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` hoặc
`CASHPILOT_ONCHAIN_URL_SOLANA` thành URL RPC của một nút. Dùng URL HTTP hoặc HTTPS
không có thông tin đăng nhập, chuỗi truy vấn hay fragment. Áp dụng thay đổi bằng cách
tạo lại container UI với môi trường mới.
