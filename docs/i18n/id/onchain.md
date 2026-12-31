---
source_hash: 4eb0eb15c543
---
# Saldo pembayaran on-chain { #on-chain-payout-balances }

Buka **Payouts** (Pembayaran) untuk melihat saldo pada alamat pembayaran publik. Bitcoin memakai
[mempool.space](https://mempool.space/docs/api/rest) dan Kaspa memakai
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon, dan Solana memakai
node RPC publik. CashPilotClub dapat membaca alamat-alamat ini tanpa kunci.

| Yang Anda lihat | Artinya |
|---|---|
| Sebuah jumlah | Explorer melaporkan saldo. Nol yang dilaporkan tampil sebagai nol. Arahkan kursor ke jumlah itu untuk melihat sumbernya. |
| **Pending** (Tertunda) | Di Bitcoin, explorer melihat perubahan yang belum dikonfirmasi. Tanda plus berarti dana sedang masuk. Tanda minus berarti dana sedang dibelanjakan. Jumlah yang sudah dikonfirmasi ditampilkan terpisah. |
| **Could not check** (Tidak dapat diperiksa) | Explorer gagal merespons atau mengirim data yang tidak dapat dibaca CashPilotClub. |
| **Address not valid** (Alamat tidak valid) | Alamat gagal dalam pemeriksaan format. CashPilotClub melewati permintaan itu. |
| **Private chain** (Chain privat) | Membaca saldo Monero memerlukan private view key Anda. Periksa saldonya di dompet Anda. CashPilotClub tidak pernah meminta kunci ini dari Anda. |
| Tanda pisah | Tidak ada alamat atau pembaca untuk baris ini, atau pencarian dimatikan. Jika sebuah pengaturan mematikan pencarian, arahkan kursor ke tanda pisah itu untuk melihat pengaturan yang mana. |

Endpoint publik Kaspa melaporkan satu saldo. Endpoint itu tidak menyediakan jumlah
tertunda yang terpisah.

Kolom on-chain menampilkan saldo pada alamat itu saat ini. Saldo ini bisa mencakup
transfer dari sumber lain. Saldo belum dibayar milik pool menunjukkan apa yang masih
ditahan pool untuk Anda. Pembayaran OCEAN melalui Lightning tidak muncul di
saldo on-chain. Saldo itu juga tidak dapat memberi tahu Anda transfer mana yang berasal dari
pool Anda.

## Apa yang sudah masuk ke alamat itu { #what-arrived-at-the-address }

Di bawah saldo, setiap baris juga menyatakan apakah pernah ada sesuatu yang masuk ke
alamat itu. Saldo yang rendah tidak membuktikan apa pun: begitulah tampilannya saat Anda memindahkan uang Anda.
Karena itu CashPilotClub membaca transfer masuk sebagai gantinya. Ini menggambarkan alamatnya.
Hanya dalam satu kasus halaman ini melangkah lebih jauh dan menyatakan bahwa sebuah pembayaran tampaknya terlambat (lihat
di bawah).

| Yang Anda lihat | Artinya |
|---|---|
| **Transfers have arrived** (Transfer sudah masuk) | Setidaknya satu transfer bernilai telah sampai ke alamat itu. Ini tidak menunjukkan siapa pengirimnya atau berapa nilainya. |
| **Nothing received yet** (Belum ada yang diterima) | Explorer mencantumkan seluruh riwayat alamat itu dan tidak pernah ada yang masuk. Itu normal sebelum sebuah layanan mencapai ambang pembayaran Anda, atau untuk layanan yang hanya membayar saat Anda memintanya. |
| **Receipts not checked** (Penerimaan tidak diperiksa) | Explorer gagal, riwayatnya lebih panjang dari satu halaman, sebuah pembayaran masih belum dikonfirmasi, atau tidak ada explorer yang dapat menjawab untuk chain ini. Arahkan kursor untuk melihat alasannya. |

Bitcoin menjawab tanpa kunci. Ethereum dan Polygon memerlukan
[kunci API Etherscan](https://etherscan.io/apis) milik Anda sendiri di `CASHPILOT_ETHERSCAN_API_KEY`,
karena node RPC publik tidak dapat mencantumkan transfer. CashPilotClub tidak menyertakan kunci bersama.
Etherscan kemudian melihat alamat mana yang Anda periksa, terkait dengan akun Anda.

Di Ethereum dan Polygon, CashPilotClub membaca setiap daftar yang disimpan Etherscan untuk
alamat itu: transfer token (ERC-20, ERC-721, dan ERC-1155), transaksi biasa dan internal,
imbalan blok, serta, di Ethereum, imbalan uncle dan penarikan validator.
Transfer dari alamat itu ke dirinya sendiri tidak dihitung. Ada satu kredit yang
tidak dicantumkan explorer mana pun: kontrak token dapat memberikan token ke sebuah alamat saat
kontrak itu sedang dibuat, tanpa catatan transfer. Tidak ada layanan yang membayar dengan cara itu.

Kaspa hanya menampilkan "Transfers have arrived" (Transfer sudah masuk), saat alamat itu memiliki saldo:
explorer publiknya tidak dapat diandalkan untuk mencantumkan riwayat lengkap sebuah alamat.
Solana tetap tidak diperiksa: pembayaran token masuk ke akun token terpisah yang
tidak tercantum dalam riwayat alamat itu sendiri.

`CASHPILOT_ONCHAIN_URL_<CHAIN>` yang kosong juga mematikan pemeriksaan ini untuk chain
tersebut.

### Saat pembayaran tampaknya terlambat { #when-a-payout-looks-overdue }

Sebuah baris juga dapat menyatakan **payout looks overdue** (pembayaran tampaknya terlambat). CashPilotClub hanya menampilkan ini jika
keempat hal berikut benar:

- Layanan membayar dengan sendirinya begitu saldo Anda melewati suatu minimum, dan Anda tidak dapat
  mengubah minimum itu. Saat ini hanya OCEAN yang merupakan layanan seperti itu. Pool tempat Anda memilih
  ambang Anda sendiri tidak pernah menampilkan peringatan ini: saldonya bisa tetap di atas
  minimum katalog sementara tidak ada yang jatuh tempo.
- Belum pernah ada yang masuk ke alamat pembayaran, dan explorer mencantumkan
  seluruh riwayatnya.
- Pembacaan yang memenuhi syarat mencakup setidaknya 7 hari kalender UTC, diukur dari
  tanggal pembacaan pertama hingga tanggal pembacaan terbaru. Saldo terendah yang
  dibaca CashPilotClub pada setiap tanggal berada di atas minimum itu. Itu memerlukan setidaknya
  8 pembacaan harian berturut-turut. Hari yang tepat berada di minimum tidak
  dihitung. Pembacaan terbaru harus berasal dari hari ini atau kemarin.
- Saldo bertambah selama hari-hari itu. Saldo yang hanya tetap di tempatnya
  tidak menunjukkan penghasilan baru, sehingga CashPilotClub tidak dapat mengetahui apakah sebuah pembayaran sudah jatuh tempo.

CashPilotClub menghitung mundur dari pembacaan terbaru. Hari tanpa pembacaan, pembacaan
untuk alamat lain, pembacaan dalam mata uang lain, atau penurunan saldo
mengakhiri hitungan, dan apa pun sebelum titik itu tidak berpengaruh. Saldo hanya bertambah
sampai uang keluar, jadi setelah penurunan, minggu itu dimulai lagi. Hanya pembacaan milik server ini sendiri yang dihitung:
saldo yang diimpor dari worker tidak. Pembacaan dari sebelum CashPilotClub mencatat
alamat dan saldo terendah hari itu juga tidak dihitung, sehingga peringatan
baru dapat muncul setelah seminggu pembacaan baru. Hal yang sama berlaku setelah Anda menjalankan
CashPilotClub versi lama pada data yang sama lalu memperbarui lagi: versi lama itu
tidak menyimpan catatan ini, sehingga CashPilotClub melupakannya dan memulai minggu itu lagi.

Tepat sebelum menampilkan peringatan, CashPilotClub bertanya lagi ke explorer dan melewati
cache-nya. Pembayaran yang masuk beberapa menit lalu langsung menghapus peringatan,
dan baris itu menampilkan jawaban yang lebih baru tersebut. Jika pembacaan baru masuk saat explorer
sedang menjawab, CashPilotClub membatalkan peringatan sampai pemeriksaan berikutnya. Jika halaman tidak dapat
memperbarui penerimaan, halaman itu menurunkan peringatan apa pun sampai sebuah pemeriksaan berhasil.

Peringatan ini tidak berlaku jika Anda memiliki perjanjian pembayaran khusus dengan
layanan tersebut, atau jika layanan itu membayar Anda melalui Lightning: explorer tidak melihat keduanya. Selain itu,
peringatan ini berarti sebuah pembayaran tampaknya sudah jatuh tempo dan belum masuk. Periksa dasbor layanan tersebut.

## Pilih ke mana pencarian dikirim { #choose-where-the-lookup-goes }

Setiap pencarian membagikan alamat pembayaran publik Anda dan IP server UI kepada
explorer. Explorer dapat mengaitkan alamat-alamat yang Anda periksa dari IP yang sama.

Setel URL dasar di lingkungan kontainer UI jika Anda menjalankan node sendiri.
Biarkan variabel tidak diatur untuk memakai bawaan. Setel ke nilai kosong untuk mematikan
pencarian untuk chain itu.

Misalnya, override Compose untuk layanan UI bisa berisi:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Gunakan URL dasar API Esplora atau Kaspa saat mengonfigurasi Bitcoin atau Kaspa.
Endpoint Bitcoin juga memberikan tingkat kesulitan jaringan dan imbalan blok untuk
[perkiraan penghasilan](fleet.md#running-costs) pool Bitcoin. Pembacaan itu memerlukan
backend mempool (API `/v1/mining`-nya); server Esplora biasa hanya menjawab
pencarian saldo, dan baris pool lalu tidak menampilkan perkiraan jumlah.
Untuk Ethereum, Polygon, dan Solana, setel variabel yang sesuai
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON`, atau
`CASHPILOT_ONCHAIN_URL_SOLANA` ke URL RPC sebuah node. Gunakan URL HTTP atau HTTPS
tanpa kredensial, query string, atau fragmen. Terapkan perubahan dengan
membuat ulang kontainer UI dengan lingkungan yang baru.
