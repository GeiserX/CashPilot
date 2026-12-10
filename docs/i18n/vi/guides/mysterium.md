---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Danh mục:** Chia sẻ băng thông | **Trạng thái:** Đang hoạt động
>
> **Trang web:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

## Mô tả { #description }

MystNodes (Mysterium Network) là một mạng VPN và proxy phi tập trung xây dựng trên công nghệ blockchain. Bạn kiếm token MYST bằng cách chạy một nút cung cấp dịch vụ VPN, proxy và thu thập dữ liệu web cho người dùng. Nút cần các capability NET_ADMIN, SETUID và SETGID cùng thiết bị TUN, được dùng bên trong network namespace riêng của nó trên bridge có hàng rào của ứng dụng kiếm tiền. Có giao diện web tích hợp để quản lý nút. Hoạt động trên cả kết nối dân cư lẫn VPS, nhưng tiền thưởng giới thiệu chỉ được trả cho các nút trên IP dân cư.

## Ước tính thu nhập { #earning-estimates }

| Chỉ số | Giá trị |
|--------|-------|
| Khoảng thu nhập hằng tháng | $0 đến $10 (ước tính) |
| Tính theo | thiết bị |
| Mức rút tối thiểu | 5 MYST |
| Tần suất rút tiền | Tự động quyết toán on-chain mỗi khi nút có 5 MYST chưa quyết toán |
| Phương thức thanh toán | Tiền mã hóa |

> Thu nhập bằng token MYST. IP dân cư kiếm được nhiều hơn đáng kể. WebUI của nút ở cổng 4449 để quản lý, chỉ được công bố trên máy chạy nút (127.0.0.1); từ máy khác, trước tiên hãy mở một đường hầm SSH (`ssh -L 4449:127.0.0.1:4449 <host>`, rồi truy cập `http://127.0.0.1:4449`), hoặc đặt một reverse proxy phía trước (xem **Địa chỉ WebUI** bên dưới). Chấp nhận VPS. Quan trọng: sau lần chạy đầu, hãy đặt ví thụ hưởng (quyết toán) qua WebUI hoặc CLI của nút sao cho khớp với tài khoản mystnodes.com của bạn -- việc này liên kết thu nhập on-chain với bảng điều khiển đám mây.

> **Một nút trên mỗi IP công khai.** Mysterium thực thi nghiêm ngặt giới hạn một nút đang hoạt động trên mỗi địa chỉ IP công khai. Các nút bổ sung trên cùng IP hiển thị là ngoại tuyến và không kiếm được gì. Không chạy trên điện thoại nếu đã có nút Docker chạy trên cùng mạng. Dùng các IP công khai riêng (ví dụ WAN kép, các vị trí khác nhau) cho các nút bổ sung. Fleet cảnh báo trước khi nút thứ hai được triển khai sau một địa chỉ đã có nút.

> **Nên chuyển tiếp cổng.** Chuyển tiếp dải UDP của nút để tối đa hóa thu nhập; xem **Chuyển tiếp cổng** bên dưới. Nếu không, nhiều phiên VPN và proxy không kết nối được, làm giảm thu nhập. Nút chạy trên bridge có hàng rào của CashPilotClub, hoặc trên mạng do bạn tự tạo (`CASHPILOT_CONTAINER_NETWORK`), nơi bạn phải tự cung cấp các quy tắc tường lửa (xem [Cách ly mạng](../isolation.md)), với các capability `NET_ADMIN`, `SETUID` và `SETGID`.

## Rút tiền { #cashing-out }

Không có nút nào để nhấn. Mỗi nút tự quyết toán trên Polygon khi có 5 MYST chưa quyết toán và khoảng 21% bị trừ phí (phí Hermes 20% cộng một khoản phí giao dịch nhỏ), nên mỗi lần quyết toán có khoảng 3,9 MYST đến ví thụ hưởng. TequilAPI của mỗi nút liệt kê các lần quyết toán tại /transactor/settle/history. Con số "total earnings" (tổng thu nhập) trên MystNodes chỉ bao gồm 30 ngày gần nhất; nó không phải số dư cũng không phải tổng thu nhập từ trước đến nay. MYST thưởng từ chương trình MystNodes rewards không tự quyết toán: hãy nhận nó trên trang Rewards, trong vòng 30 ngày kể từ khi phân phối theo trung tâm trợ giúp MystNodes.

## Yêu cầu { #requirements }

| Yêu cầu | Giá trị |
|-------------|-------|
| IP dân cư | Không |
| Băng thông tối thiểu | Không có |
| Yêu cầu GPU | Không |
| Dung lượng lưu trữ tối thiểu | Không có |
| Nền tảng được hỗ trợ | Docker, Windows, Macos, Linux, Android, Browser-Extension |

## Hướng dẫn thiết lập { #setup-instructions }

### 1. Tạo tài khoản { #1-create-an-account }

Đăng ký tại [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE).

<small>Liên kết giới thiệu: người duy trì CashPilotClub có thể nhận hoa hồng từ liên kết này.</small>

### 2. Lấy thông tin đăng nhập { #2-get-your-credentials }

Bản thân nút không cần thông tin đăng nhập và cả hai thiết lập của nó đều có giá trị mặc định. CashPilotClub đăng nhập MystNodes bằng email và mật khẩu tài khoản của bạn, trong **Settings → Earnings collection** (Cài đặt → Thu thập thu nhập); các số liệu số dư và tổng thu nhập từ trước đến nay đến từ chính nút, do worker đọc.

### 3. Triển khai bằng CashPilotClub { #3-deploy-with-cashpilot }

Trong giao diện web CashPilotClub, mở **Catalog** (Danh mục) và nhấn **Add** (Thêm) trên hàng **MystNodes**, hoặc nhấn **+ Add service** (+ Thêm dịch vụ) trên thanh trên cùng rồi chọn dịch vụ tại đó. Cả hai trường đều có giá trị mặc định hoạt động được, nên bạn có thể nhấn ngay **Deploy MystNodes** (Triển khai MystNodes).

## Cấu hình Docker { #docker-configuration }

- **Image:** `mysteriumnetwork/myst`
- **Nền tảng:** linux/amd64, linux/arm64, linux/arm/v7

### Biến môi trường { #environment-variables }

| Biến | Mặc định | Tác dụng |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | Các địa chỉ máy chủ mà WebUI của nút (cổng 4449) được công bố. Phân tách bằng dấu phẩy, không có dấu cách. |
| `UDP_PORTS` | `23000:23029` | Các cổng UDP mà nút dùng cho phiên, dưới dạng `start:end`. Chuyển tiếp đúng dải đó. Giữ dải dưới 32.768 (xem *Chuyển tiếp cổng*). Để quay lại giá trị mặc định sau khi thay đổi, hãy xóa dịch vụ khỏi máy đó (volume dữ liệu vẫn được giữ) rồi triển khai lại. |

### Chuyển tiếp cổng { #port-forwarding }

Mỗi phiên trước tiên cố kết nối trực tiếp tới nút trên dải UDP của nó và chuyển
sang hole punching (đục lỗ NAT) khi không thể, điều mà nhiều bên mua không thực hiện được. Nút chỉ dùng
dải trong `UDP_PORTS` (mặc định `23000:23029`), nên hãy chuyển tiếp đúng
dải đó. Tạo một quy tắc trên router của bạn:

| Trường | Giá trị |
|---|---|
| Giao thức | UDP |
| Cổng ngoài | 23000-23029 (`UDP_PORTS` của bạn) |
| Cổng trong | giống nhau, 23000-23029 |
| IP trong | địa chỉ LAN của máy chạy nút |

Trước khi chọn một dải, hãy đọc
[Chọn dải cổng UDP](../mysterium-fence.md#choosing-the-udp-port-range):
chỉ một cổng trong dải bị chương trình khác giữ cũng ngăn nút khởi động, còn một
dải nằm trong dải cổng ephemeral của Linux có thể bị chiếm ngẫu nhiên. Đang chuyển một
nút đã triển khai bằng phiên bản 2.0.6 trở về trước? Hãy làm theo
[Đưa nút Mysterium của bạn vào sau hàng rào](../mysterium-fence.md).

Hãy gán cho máy đó một địa chỉ LAN cố định (đặt trước DHCP), nếu không quy tắc sẽ trỏ
sang máy chủ sai sau khi thay đổi lease. UPnP không hoạt động: nút nằm sau
hàng rào LAN, hàng rào chặn router, nên nó không thể yêu cầu router
chuyển tiếp. Hãy chuyển tiếp dải thủ công. DMZ chỉ là giải pháp cuối cùng. DMZ của router gửi
toàn bộ lưu lượng đến còn lại tới máy chủ nút, điều có thể để lộ các dịch vụ khác
trên máy đó ra internet. Chỉ dùng DMZ trên một máy chủ chuyên dụng không có dịch vụ nào khác
đang lắng nghe hoặc có tường lửa máy chủ chặn lưu lượng đến ngoài
dải UDP của nút.

Nút chạy trên bridge có hàng rào của CashPilotClub và worker công bố dải
theo tỷ lệ 1:1 trên máy (`23000/udp` sang `23000/udp`, và cứ thế), nên việc chuyển tiếp trên
router giống như khi nút dùng chung mạng của máy chủ.

Giữ dải dưới 32.768. Các cổng 32.768 đến 60.999 là dải ephemeral của Linux: bất kỳ chương trình nào trên máy (một truy vấn DNS, ứng dụng khách trò chơi, trình duyệt) đều có thể giữ một trong số chúng trong chốc lát. Trên mạng máy chủ, nút chỉ bỏ qua cổng đã bị chiếm, nhưng Docker công bố toàn bộ dải, nên một cổng bị chiếm làm nút khởi động thất bại. Sau đó worker khôi phục nút trước đó và cho biết cổng nào đã bị chiếm.

Mỗi phiên chiếm khoảng hai cổng, nên 30 cổng mặc định phục vụ được khoảng 15
phiên cùng lúc, nhiều hơn mức một nút gia đình nhận được. Một dải từ 20 đến 30 cổng là
đủ. Dải rộng hơn tốn nhiều tài nguyên hơn mà không giải quyết được gì. Với userland proxy mặc định
củc Docker, mỗi cổng được công bố tốn khoảng 2,5 MB bộ nhớ (Docker
khởi động hai tiến trình proxy nhỏ cho mỗi cổng; 101 cổng đo được khoảng 250 MB);
với `"userland-proxy": false` không có các tiến trình như vậy. Dù theo cách nào,
việc khởi động và xóa nút cũng lâu hơn với mỗi cổng: 101 cổng mất 3,7 giây để
khởi động và 7,1 giây để xóa, 300 cổng mất 11,7 giây và 19,2 giây, 1.000 cổng mất 51 giây và
84 giây. CashPilotClub chấp nhận dải tối đa 300 cổng. Một nút đã chạy
với dải rộng hơn vẫn tiếp tục chạy, còn việc triển khai lại nó bị từ chối cho đến khi
thu hẹp dải. Một nút có mọi phiên đều thất bại không phải do thiếu cổng; xem
[Các router ghi lại cổng nguồn UDP](#routers-that-rewrite-udp-source-ports).
Giá trị mặc định là `56000:56100` cho đến
2.0.6 và `56000:56029` trong 2.0.7 và 2.1.0, cả hai đều nằm trong dải ephemeral. Một nút giữ
dải đã được ghi nhận khi triển khai lại, trừ khi dải đó rộng hơn
300 cổng. Để thay dải, hãy đặt `UDP_PORTS` thành một
dải trống dưới 32.768 khác với mặc định, chẳng hạn `23100:23129`, thay
quy tắc chuyển tiếp trên router cho khớp, rồi triển khai lại. Giá trị bằng mặc định được đọc
như trường được giữ nguyên, nên dải đã ghi vẫn được giữ. Để dùng
chính giá trị mặc định, hãy xóa dịch vụ khỏi máy đó (volume dữ liệu vẫn được giữ)
rồi triển khai lại.

Hoặc giữ dải đã ghi và đặt trước nó trên máy chủ, để kernel ngừng
cấp các cổng của nó cho chương trình khác, rồi triển khai lại mà không động vào
router. Với
`56000:56100`, trên máy chạy nút, trước tiên hãy đọc
`sysctl net.ipv4.ip_local_reserved_ports`: nếu nó đã liệt kê các dải, hãy thêm
`56000-56100` vào chúng, phân tách bằng dấu phẩy, và dùng toàn bộ danh sách đó trong cả hai
lệnh bên dưới, nếu không lệnh đầu sẽ xóa các đặt trước đã có.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

File dưới `/etc/sysctl.d/` giữ thiết lập sau khi khởi động lại. Việc đặt trước chỉ
ngăn kernel tự cấp các cổng đó: một chương trình trên máy
bind đúng số một trong số chúng vẫn chiếm được cổng, và nút vẫn khởi động thất bại như
trước. Worker không thể đọc thiết lập của máy chủ (nó chạy trên mạng riêng,
mạng này có bản sao riêng của thiết lập), nên cảnh báo của Fleet về dải vẫn còn sau khi bạn
đặt trước; sau khi dải đã được đặt trước, cứ triển khai lại.

**Một file sysctl khác có thể hủy việc đặt trước khi khởi động.** Các file được đọc
theo thứ tự và file cuối cùng đặt `net.ipv4.ip_local_reserved_ports` sẽ thắng. Nếu một
file đứng sau về thứ tự, chẳng hạn `99-something.conf`, cũng đặt nó cho một
chương trình khác, việc đặt trước của bạn sẽ mất sau lần khởi động lại tiếp theo mà không có thông báo
nào. Tìm mọi file đặt nó:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

Trong kết quả đầu tiên, dòng `reserved_ports` thuộc về dòng tiêu đề ngay phía trên nó.

Đặt toàn bộ danh sách đã hợp nhất vào một file, biến dòng trong mỗi
file khác đặt nó thành chú thích, rồi đọc `sysctl net.ipv4.ip_local_reserved_ports` lại
sau lần khởi động lại tiếp theo. Nếu file kia thuộc về một gói hoặc công cụ
ghi lại nó, thay đổi của bạn sẽ không được giữ: thay vào đó hãy đặt cho file của bạn một tên đứng sau
file đó theo thứ tự, để danh sách hợp nhất được đọc cuối cùng. Với `systemd-sysctl` (lệnh
đầu tiên ở trên), file cuối cùng trong kết quả của nó thắng; nó chỉ đọc
`/etc/sysctl.conf` qua liên kết `99-sysctl.conf`, nên một file có tên đứng
sau tên đó, chẳng hạn `zz-mysterium.conf`, vẫn ghi đè nó. Với
`sysctl --system` và không có systemd, `/etc/sysctl.conf` được đọc sau mọi
thư mục và không có tên file nào đứng sau nó: nếu nơi đặt khác nằm ở đó, hãy đưa
danh sách hợp nhất vào dòng đó. Nếu một công cụ tự ghi lại `/etc/sysctl.conf`,
hãy đặt danh sách hợp nhất trong phần cài đặt của chính công cụ đó, nếu không lần ghi lại tiếp theo sẽ xóa
việc đặt trước của bạn.

**Một tường lửa do bạn tự tạo trong `DOCKER-USER` có thể chặn các phiên.** Khi
nút đã ở trên bridge của CashPilotClub, gói tin của khách hàng tới dải UDP của nó được chuyển tiếp
tới một container, không còn được phân phối tới chính máy chủ. Chúng đi qua chain
`DOCKER-USER` của Docker. Nếu chain của bạn kết thúc bằng quy tắc chặn lưu lượng đến từ
internet, chẳng hạn `-i <wan interface> -j DROP`, mọi phiên tới
dải được chuyển tiếp đều bị chặn tại đó. Thêm một quy tắc ngay phía trên quy tắc chặn đó,
với interface và dải của riêng bạn, và bên dưới mọi quy tắc từ chối bạn đã
có, để chúng tiếp tục có tác dụng. Nó trả gói tin về các quy tắc riêng của Docker
thay vì chấp nhận nó, nên bộ lọc của Docker cho các cổng không được công bố vẫn
có tác dụng. Tìm vị trí của quy tắc chặn bằng
`sudo iptables -L DOCKER-USER --line-numbers` và chèn tại số dòng đó. `cp-isolated` là bridge mà CashPilotClub tạo; trên
mạng do bạn tự tạo (`CASHPILOT_CONTAINER_NETWORK`), hãy dùng bridge của mạng đó:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

Docker đã ghi lại đích khi một gói tin đến chain
này, nên chỉ `--dport` cũng có thể khớp một container khác ánh xạ một
cổng máy chủ khác vào một cổng trong dải này. Điều kiện `--ctorigdstport` cũng kiểm tra
cổng mà gói tin được gửi tới, còn `--ctstate DNAT` kiểm tra Docker đã
ghi lại nó, điều chỉ cổng được công bố mới có. Nút công bố dải theo tỷ lệ 1:1 và
giữ các cổng máy chủ đó, nên chỉ phiên của chính nó khớp.

Sau đó lưu quy tắc ở nơi hệ thống tải các quy tắc khi khởi động (ví dụ
`/etc/iptables/rules.v4` với `netfilter-persistent`), theo cùng thứ tự, nếu không
nó sẽ mất sau khi khởi động lại. So sánh file đã lưu với chain đang hoạt động
(`sudo iptables -S DOCKER-USER`), vì chúng có thể lệch nhau, và kiểm tra
chain đang hoạt động lại sau lần khởi động lại tiếp theo.

Bước kiểm tra của chính nút sẽ xác nhận điều đó. Ghi lại thời điểm ngay sau thay đổi,
chờ một phiên mới, rồi chỉ đọc nhật ký từ thời điểm đó, để một lần
thành công cũ không thể trả lời thay:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

Nó sẽ hiển thị `All ports [...] are reachable`. Dòng đó bao gồm các cổng trong
dấu ngoặc vuông, nên hãy so sánh chúng với dải của bạn.

**Kiểm tra.** Sau vài phiên, trên máy chạy nút:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` nghĩa là gói tin của bên mua đến nút qua
quy tắc chuyển tiếp. Nó không chứng minh các phiên hoạt động: điều đó còn cần
nút gửi phản hồi từ các cổng mà nó đã quảng bá, và một router ghi lại
cổng nguồn UDP sẽ phá vỡ điều đó trong khi dòng này vẫn là `true` (xem
[Các router ghi lại cổng nguồn UDP](#routers-that-rewrite-udp-source-ports)).
Chỉ các dòng `Method:manual Success:false`, mỗi dòng được theo sau bởi
`Method:holepunching`, mới có nghĩa quy tắc chuyển tiếp không hoạt động. `/nat/type` của nút vẫn
báo `prcone` dù chuyển tiếp có hoạt động hay không, nên đừng dựa vào nó.

CashPilotClub cũng kiểm tra điều này, mỗi 30 phút. Khi một nút đã có ít nhất năm
kết nối trực tiếp thất bại và không có kết nối thành công nào trong 6 giờ qua,
bảng điều khiển liệt kê nó trong **Needs fixing** (Cần sửa) cùng dải và địa chỉ cần chuyển tiếp.
Mục đó tự biến mất khi một phiên kết nối trực tiếp. Nút chưa có
phiên nào sẽ không bị đánh dấu. Bảng điều khiển tải lại danh sách mỗi giờ, hoặc khi
bạn mở nó.

Trong cùng vòng 30 phút đó, worker cũng hỏi chính nút, ở chế độ chỉ đọc,
về trạng thái giám sát của Mysterium và năm phiên hoàn tất gần nhất. Nó
liệt kê nút trong **Needs fixing** (Cần sửa) khi trạng thái giám sát là `failed`,
và khi cả năm phiên đó đều kết thúc sau khoảng một phút mà không truyền dữ liệu nào. Sau khi
đã loại trừ thiếu `/dev/net/tun` hoặc `SETUID`/`SETGID`, cả hai đều chỉ vào
vấn đề ở phần tiếp theo.

### Các router ghi lại cổng nguồn UDP { #routers-that-rewrite-udp-source-ports }

**Triệu chứng.** Nút đang trực tuyến, bước kiểm tra cổng của nó báo
`All ports [...] are reachable` và nhật ký hiển thị `Method:manual Success:true`, nhưng nó không kiếm được
gì. Mọi phiên kết thúc sau khoảng 60 giây với 0 byte theo cả hai chiều:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` trả lời `{"status":"failed"}`,
`/node/monitoring-agent-statuses` hiển thị `connect_fail` mà không có
`tun_device_problem`, bước kiểm tra STUN của nút ghi `NATType:restricted` trong khi
dòng hoạt động bình thường cho `full`
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`),
và discovery của Mysterium ngừng đề xuất nút cho phần lớn bên mua. Thiếu
`SETUID`/`SETGID` hoặc `/dev/net/tun` cũng có biểu hiện gần giống; trước tiên hãy loại trừ chúng
bằng [phần bên dưới](#running-but-not-earning-monitoring-failed-quality-0).

**Nguyên nhân.** Router phía trước máy dùng kiểu ánh xạ phụ thuộc địa chỉ,
được kích hoạt sau lưu lượng đến. Khi chưa có gì đến trên
một cổng ngoài P, các luồng đi ra từ P giữ nguyên số cổng. Khi bất kỳ gói tin nào
từ bên ngoài đến P, mọi luồng đi ra sau đó từ P tới một
địa chỉ khác sẽ đi ra với cổng nguồn đã bị ghi lại. Điều này xảy ra dù
gói tin có đến được đâu đó hay không: các cổng bị tường lửa máy chủ chặn cũng bị ảnh hưởng.

Mọi phiên Mysterium đều diễn ra đúng như vậy. Trước một phiên, bước kiểm tra cổng
củc nút nhờ echo server gửi một gói tin vào cổng phiên, nên cổng đó
đã được đánh dấu. Sau đó nút trả lời bên mua từ cổng đó, router
ghi lại cổng nguồn của câu trả lời, và ứng dụng khách của bên mua loại bỏ nó vì nó
đến từ một cổng mà nút chưa từng đề xuất. Phiên được thiết lập nhưng không truyền
byte nào rồi hết thời gian chờ. Chiều vào hoạt động suốt quá trình, nên mọi bước kiểm tra chỉ
thử chiều vào đều đạt. Dải `UDP_PORTS` rộng hơn không giúp ích: mỗi phiên
đánh dấu cổng của riêng nó trước khi dùng.

Một số thiết bị này (thường là hộp cáp quang của ISP có router tích hợp) cũng
đặt trước các cổng UDP đi ra theo cặp: khi ánh xạ cổng P, chúng giữ P XOR 1
(23000 và 23001, 23002 và 23003), và một luồng sau đó từ cổng còn lại trong cặp
đi ra với cổng ngẫu nhiên. Điều đó có thật nhưng là yếu tố phụ. Tự nó chỉ ghi lại
vài phần trăm số cổng, và hầu như không có cổng nào trong một dải rộng.

**Xác nhận.** Phép thử quyết định là gửi một gói tin vào một cổng từ
một mạng khác, rồi hỏi máy chủ STUN công khai xem nó thấy cổng nào cho luồng
đi ra từ chính cổng đó. Nó cần một máy thứ hai bên ngoài mạng gia đình của bạn
(hotspot điện thoại, VPS, đường truyền của một người quen) và vài phút với nút
đã dừng, vì nút giữ mọi cổng trong `UDP_PORTS`. CashPilotClub cung cấp sẵn một
script nhỏ cho phần STUN, không cần phụ thuộc nào ngoài Python 3:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Chạy nó trên máy chủ Linux có Docker Engine: Docker Desktop (macOS, Windows) đặt
NAT riêng phía trước mọi container, NAT này ghi lại mọi cổng bất kể
router làm gì.

1. Trên máy của nút, tải script và image trước, để không
   phải tải gì trong khi trạng thái của router còn mới:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. Chọn hai cổng lẻ trong `UDP_PORTS`, chẳng hạn `23011` và `23021`, rồi dừng
   nút bằng **Stop** (Dừng) trên bảng điều khiển CashPilotClub. Một lệnh `docker stop` đơn thuần không
   được ghi nhận là lệnh dừng có chủ ý của bạn, nên worker có thể khởi động lại nút
   giữa phép thử. Chọn cổng lẻ vì script thử cổng lẻ
   của mỗi cặp trước: cổng chẵn đi kèm được thử sau, và hiệu ứng ghép cặp
   bên dưới có thể ghi lại cổng đó mà không cần gói tin từ bên ngoài.
3. Từ máy bên ngoài, gửi một gói tin tới `23021` trên địa chỉ công khai của bạn
   (và không gửi gì tới `23011`):
   `echo x | nc -u -w1 <your public IP> 23021`.
   `nc` không thể biết gói tin có đến hay không. Để chắc chắn, hãy theo dõi nó trên
   máy của nút trong khi gửi:
   `sudo tcpdump -ni any -c 1 udp port 23021`. Nếu không thấy gì, gói tin
   đã đi đến địa chỉ sai hoặc quy tắc chuyển tiếp không bao gồm cổng đó, và
   hai cổng cùng trả về `kept` không chứng minh được gì.
4. Trong vòng một phút, trên máy của nút, chạy script trên cả hai cặp trên
   mạng máy chủ:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Khởi động lại nút bằng **Start** (Khởi động) trên bảng điều khiển.

Chỉ đọc hai cổng lẻ. Trên router có kiểu ánh xạ này, `23021` trả về
`REWRITTEN` và `23011` trả về `kept`. Trên router hoạt động bình thường, cả hai giữ
số của mình. Nếu `23011` cũng bị ghi lại, hãy chạy lại các bước 2 đến 5 với hai
cổng lẻ khác: đưa cổng mới vào các lệnh `nc` và `tcpdump` ở bước 3, và
đặt mỗi `--start` ở bước 4 thành số chẵn ngay dưới một trong hai
cổng của bạn. Cũng làm như vậy khi dải `UDP_PORTS` của bạn không chứa các cổng này. Nếu mọi cổng đều trả về đã bị ghi lại,
có thứ gì đó ghi lại mọi cổng; xem bên dưới.

Nếu chạy mà không có gói tin đến, script chỉ phát hiện hiệu ứng ghép cặp
phụ. Nó vẫn hoạt động cho mục đích đó, bên trong network namespace của nút khi
nút đang chạy:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

Trên router cũng ghép cặp cổng, cổng chẵn của mỗi cặp trả về đã bị ghi lại:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

Trên đường truyền hoạt động bình thường, mọi cổng đều trả về số của chính nó. Khi mọi cổng
đều trả về đã bị ghi lại, script nêu riêng điều đó: đó là NAT
ghi lại mọi cổng (NAT đối xứng, NAT cấp nhà mạng, VPN hoặc
NAT riêng của Docker Desktop). Phép thử chỉ đo các cổng không có chuyển tiếp, nên nó
không cho biết quy tắc chuyển tiếp `UDP_PORTS` của bạn có đến nút không: bước kiểm tra cổng của chính nút
mới làm điều đó. Sau NAT cấp nhà mạng, không có chuyển tiếp nào đến được nút; sau VPN
chỉ có chuyển tiếp nào mà nhà cung cấp chuyển tiếp cổng UDP tới bạn.
Script thoát với mã
0 khi mọi cặp đã được thử và mọi cổng giữ số của mình, 1 khi một cổng bị
ghi lại, 2 khi không có máy chủ STUN nào trả lời và 3 khi không có gì bị ghi lại
nhưng một số cặp không thử được đầy đủ (một cổng không bind được hoặc không nhận được
câu trả lời), nên kết quả không nói gì về việc ghép cặp; hãy chạy lại với
`--start` khác. Nó thoát với mã 4 khi `--start` và `--pairs` không tạo ra các
cổng thực và 5 khi máy không mở được socket. Nó thử máy chủ STUN của Google trước và của Cloudflare khi
Google không trả lời. Nó chỉ gửi vài gói tin tới máy chủ STUN công khai; không
động vào nút. `--start` chọn cổng đầu tiên để thử (mặc định 34100);
hãy giữ nó ngoài `UDP_PORTS`, dải có các cổng do nút giữ.

**Loại trừ NAT của chính máy chủ.** Gói tin của container cũng đi qua NAT của Docker
trên máy chủ trước khi đến router. NAT đó giữ cổng nguồn
trừ khi hai luồng xung đột trên nó, điều hiếm xảy ra, nhưng khi đó nó chọn cổng khác và
script báo `REWRITTEN` dù router hoạt động tốt. Việc ghi lại
củc router lặp lại, còn xung đột thì không, nên hãy chạy script hai lần. (Phép thử quyết định
ở trên chạy trên mạng máy chủ và hoàn toàn không đi qua NAT của Docker.)
Để xem trực tiếp, hãy xem bảng kết nối của máy chủ trong vòng một phút sau một
lần chạy (với quyền root trên máy chủ và đã cài công cụ `conntrack`):

```bash
conntrack -L -p udp --orig-port-src 34100
```

Nửa sau của dòng là câu trả lời theo dự kiến của máy chủ. Khi
`dport=` của nó vẫn là `34100`, máy chủ đã gửi gói tin ra trên cổng của chính nó và
việc ghi lại xảy ra sau đó, tại router. Khi nó khác, NAT của máy chủ
đã thay đổi nó và phép thử không nói gì về router.

**Cách sửa.** Dải `UDP_PORTS` rộng hơn không giúp ích trên loại router này (xem
*Nguyên nhân*). Cách có tác dụng:

1. **Chế độ bridge với router của riêng bạn.** Đặt hộp của ISP ở chế độ bridge (một số
   ISP gọi là chế độ ONT hoặc "router off") và thực hiện NAT trên router của riêng bạn,
   router giữ cổng nguồn và ánh xạ độc lập với điểm cuối (thường
   được gọi là endpoint-independent mapping hoặc NAT "full cone"); phần lớn
   router chạy Linux và OpenWrt đều làm vậy. Sau đó chuyển tiếp `UDP_PORTS` trên router của bạn.
   Nếu chính hộp ISP có thiết lập mang một trong những tên đó, bật
   nó có thể đã đủ. Cái giá: cả nhà mất mạng trong vài phút
   và có thể cần ISP hỗ trợ.

Đã thử nhưng không thành công: bỏ qua bước kiểm tra cổng của nút. Với
`traversal = "holepunching"` trong `config-mainnet.toml` của nút, nút
bỏ qua phương thức manual và bước kiểm tra cổng, rồi chuyển sang hole punching.
Trên một nút bị ảnh hưởng, nó đã chạy 90 phút: mọi trao đổi cấu hình đều ghi
`Method:holepunching Success:true`, nhưng không bên mua nào xác nhận và không
phiên nào bắt đầu, còn giám sát vẫn failed. Các lần thử dừng sau
câu trả lời cấu hình của nút qua NATS, trước bất kỳ gói tin nào giữa hai peer, nên một phần
nguyên nhân có thể ở phía bên mua; điều này chưa được giải thích đầy đủ. Chúng tôi không
khuyến nghị cách này.

Chạy lại phép thử quyết định sau thay đổi. Khi một cổng đã nhận gói tin đến
giữ được số của nó,
giám sát của Mysterium chấm lại điểm nút trong vài giờ, các phiên tiếp theo
truyền dữ liệu và mục **Needs fixing** (Cần sửa) tự biến mất.

### Địa chỉ WebUI { #webui-address }

Nút chạy trong network namespace riêng trên bridge có hàng rào của CashPilotClub.
WebUI của nó lắng nghe trên mọi địa chỉ trong namespace đó và worker công bố
cổng 4449 trên các địa chỉ máy chủ trong `UI_ADDRESS`. Mặc định chỉ là
`127.0.0.1`: không gì bên ngoài máy truy cập được nó và CashPilotClub cũng
không cần nó. Worker đọc số dư và tổng thu nhập từ trước đến nay của nút từ Tequila API của chính nút, bên trong container.

Để đặt một reverse proxy phía trước, hãy thêm đúng một địa chỉ mà proxy kết nối tới và
giữ `127.0.0.1` ở đầu, ví dụ `127.0.0.1,172.18.0.1`:

- **Proxy trong Docker trên cùng máy:** gateway của mạng Docker mà proxy dùng
  (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Chỉ các container trên mạng đó mới truy cập được nó. Tạo mạng đó trước khi
  nút được triển khai: Docker từ chối công bố trên địa chỉ mà máy chủ không
  có, và việc triển khai thất bại.
- **Proxy trên máy khác:** địa chỉ LAN của máy này. Khi đó mọi thiết bị trên LAN
  đều có thể truy cập WebUI. Cổng được công bố đi qua cơ chế chuyển tiếp của Docker,
  nên quy tắc `INPUT` của máy chủ không giới hạn nó; hãy giới hạn bằng quy tắc trong
  chain `DOCKER-USER`, hoặc giữ proxy trên cùng máy.

Tuyệt đối không dùng `0.0.0.0`: nó công bố WebUI trên mọi địa chỉ của máy.
Tequila API (4050) không bao giờ được công bố; WebUI truy cập nó từ bên trong
nút.

Trang WebUI tải mãi không xong từ máy khác nghĩa là có thứ gì đó trên
đường đi âm thầm loại bỏ yêu cầu: NAT, hypervisor không có chuyển tiếp cổng hoặc
tường lửa. Trình duyệt chờ cho đến khi hết thời gian. Hãy kiểm tra hai điều. Thứ nhất,
4449 có được công bố trên địa chỉ bạn đã mở không (`docker ps` hiển thị các binding)? Nếu
không, một LAN thông thường hiển thị ngay "connection refused" (từ chối kết nối), nhưng NAT hoặc
tường lửa ở giữa biến nó thành thời gian chờ vô tận. Thứ hai, nếu 4449 được
công bố ở đó, tường lửa trên đường đi vẫn chặn nó: hãy cho phép nó trong
chain `DOCKER-USER`, hoặc chuyển tiếp nó trên hypervisor. Đường hầm SSH
(`ssh -L 4449:127.0.0.1:4449 <host>`, rồi truy cập `http://127.0.0.1:4449`)
tránh được cả hai.

Nút **Node settings** (Cài đặt nút) trên my.mystnodes.com liên kết tới IP cục bộ mà nút
báo cáo. Với nút trên bridge của CashPilotClub, đó thường là địa chỉ
nội bộ của container, nên nút này không thể mở WebUI. Hãy dùng đường hầm SSH
thay thế ([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Đặt địa chỉ trong biểu mẫu triển khai rồi triển khai lại nút của máy đó; mỗi worker giữ
giá trị riêng. Để quay lại chỉ loopback, hãy nhập `localhost`: biểu mẫu coi
giá trị điền sẵn `127.0.0.1` là chưa thay đổi và giữ địa chỉ đã ghi cho
máy đó.

### Trang Activity { #activity-page }

Nút có network namespace riêng, nên trang [Activity](../activity.md)
(Hoạt động) đọc nó như mọi ứng dụng kiếm tiền khác. Lưu lượng mà nút chuyển tiếp cho
khách hàng VPN được kernel định tuyến bên trong namespace đó và không xuất hiện
tại đó.

## Xử lý sự cố { #troubleshooting }

### "Đang chạy nhưng không kiếm được tiền": monitoring failed, quality 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Triệu chứng.** Container đang chạy và nhật ký có vẻ bình thường. MystNodes gửi email cho bạn
*"we're temporarily unable to track its status"* (chúng tôi tạm thời không thể theo dõi trạng thái của nó). Bảng điều khiển không hiển thị điểm
chất lượng và thu nhập không thay đổi.

**Nguyên nhân.** Nút không thể khởi động interface VPN. Có hai cách xảy ra
điều đó và từ bên ngoài chúng trông giống nhau: nút vẫn khởi động, vẫn
đăng ký và vẫn quảng bá chính nó với mạng, nhưng không truyền lưu lượng.

1. **Thiếu `/dev/net/tun` trong container.** Mysterium cung cấp `wireguard`
   và `dvpn` qua thiết bị này.
2. **Container thiếu các capability `SETUID` và `SETGID`.** Nút chạy
   với quyền root nhưng vẫn cấu hình interface và tường lửa qua
   `sudo ip ...` và `sudo iptables ...`. sudo chuyển uid và gid trong quá trình đó,
   và container khởi động với `--cap-drop ALL` không thể làm vậy trừ khi hai
   capability đó được thêm lại. Thiết bị có thể hiện diện và đúng nhưng
   nút vẫn không thể dùng nó.

**Xác nhận.** Hãy hỏi chính nút. Tequila API (4050) của nó không được công bố trên
máy chủ, nên hãy hỏi từ bên trong container:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Thiết bị bị thiếu (nguyên nhân 1) trông như sau:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Khi thiết bị hiện diện nhưng thiếu capability (nguyên nhân 2), nút chỉ báo
`connect_fail`:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

Trong cả hai trường hợp, `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` trả về
`{"status":"failed"}`.

Sau đó kiểm tra từng nguyên nhân. Cả hai lệnh đều chạy trong giới hạn của chính container, nên
chúng thất bại đúng khi nút thất bại:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

Nguyên nhân 2 cũng xuất hiện trong nhật ký container, khi khởi động và mỗi lần thử
phiên:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Cách sửa.** Nếu CashPilotClub đã triển khai container, hãy **triển khai lại Mysterium từ
bảng điều khiển** trên CashPilotClub v1.36.6 trở lên, với worker cùng phiên bản.
Bảng điều khiển liệt kê nút trong **Needs fixing** (Cần sửa) với nút **Redeploy** (Triển khai lại).
Danh mục khai báo thiết bị và các capability, việc triển khai lại áp dụng cả hai,
và volume `mysterium-data` được dùng lại, nên nút giữ danh tính của mình.

Trước tiên hãy kiểm tra mount:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
Nếu nó báo `bind`, container đã được tạo hoặc thay đổi bên ngoài CashPilotClub và việc
triển khai lại sẽ chuyển nó sang volume `mysterium-data`, volume chứa một
danh tính khác. Hãy dùng các bước thủ công bên dưới cho container đó.

Với container được tạo bên ngoài CashPilotClub, hãy tạo lại nó với thiết bị và
ba capability. Mount **cùng** thư mục dữ liệu hoặc volume mà container
đang dùng (`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`); một
thư mục hoặc volume khác sẽ tạo danh tính nút mới.

```bash
docker create --name cashpilot-mysterium \
  --network cashpilot-isolated --restart no --runtime runc \
  -p 127.0.0.1:4449:4449 -p 23000-23029:23000-23029/udp \
  --cap-drop ALL --cap-add NET_ADMIN --cap-add SETUID --cap-add SETGID \
  --device /dev/net/tun \
  --security-opt no-new-privileges:true \
  -v /path/to/your/myst/data:/var/lib/mysterium-node \
  mysteriumnetwork/myst:1.39.9-alpine \
  --ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 \
  --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 \
  --udp.ports=23000:23029 \
  service --agreed-terms-and-conditions
```

Nếu một reverse proxy truy cập WebUI của nút này, hãy thêm `-p <address>:4449:4449` cho
mỗi địa chỉ mà nó kết nối tới. Cơ chế bảo vệ của worker chỉ bao gồm các nút do CashPilotClub
triển khai, nên container thủ công này được tạo chứ không khởi động và không có
chính sách khởi động lại: Docker không được khởi động nó trước khi worker đã dựng
hàng rào. Chỉ khởi động nó, bây giờ và sau mỗi lần khởi động lại máy, khi quy tắc máy chủ
củc hàng rào đã có (backend nftables; với backend `iptables-legacy`, hãy thử
`sudo iptables-legacy -t mangle -S CP-IN | grep -q host` thay thế):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

Bước này kiểm tra bảng có tồn tại, chứ không kiểm tra mọi quy tắc trong đó như worker
làm. Việc triển khai lại từ bảng điều khiển không tiếp quản container này: sau
Docker socket proxy, worker không thể dừng hoặc xóa container mà nó không
khởi động, nên việc triển khai lại thất bại cho đến khi bạn tự xóa container này. Một nút
do worker triển khai giữ danh tính trên volume `mysterium-data`, nên nó là
nút mới trừ khi volume đó đã chứa dữ liệu của nút này.

Xác minh thay đổi đã có tác dụng:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**Danh tính của bạn được an toàn.** Nó nằm trong thư mục dữ liệu được mount
(`/var/lib/mysterium-node/keystore/`), không nằm trong container, nên tạo lại
container giữ nguyên danh tính nút và uy tín đã tích lũy. Xác nhận
bằng `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
(Tequila API chỉ lắng nghe bên trong nút); địa chỉ phải không thay đổi.

**Trên máy chủ**, `/dev/net/tun` phải tồn tại (`ls -l /dev/net/tun`). Nếu không,
hãy tải module bằng `modprobe tun`.

Hệ thống giám sát riêng của MystNodes cần một khoảng thời gian để chấm lại điểm nút sau khi sửa. Hãy chờ
vài giờ trước khi đánh giá nó qua bảng điều khiển thay vì qua
`monitoring-agent-statuses` của chính nút.

> **Đã sửa trong danh mục.** Danh mục đã khai báo `/dev/net/tun` từ v1.5.1 và các
> capability `SETUID` và `SETGID` từ v1.36.6, nên container do CashPilotClub
> triển khai nhận đủ tất cả. Container được triển khai trước đó giữ cấu hình cũ
> cho đến khi bạn triển khai lại nó từ UI.
