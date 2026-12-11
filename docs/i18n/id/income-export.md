---
source_hash: e4d440b2dfea
---
# Ekspor penghasilan untuk pajak { #income-export-for-taxes }

Buka **Payouts** (Pembayaran), cari **Income for taxes** (Penghasilan untuk pajak), lalu pilih rentang tanggal, mata uang, dan format. **This year** (Tahun ini) mencakup sampai hari ini, dan **Last year** (Tahun lalu) mencakup tahun kalender sebelumnya. Biarkan tanggal kosong untuk mengekspor riwayat yang tersedia sampai hari ini. CashPilotClub memakai tanggal UTC dan menyertakan kedua ujung rentang.

**Format** memiliki tiga pilihan:

- **CashPilotClub CSV (all rows)** (CSV CashPilotClub (semua baris)). Setiap baris earned, accrued, dan pembayaran, dengan kolom-kolom di bawah.
- **Koinly universal: payouts (cash basis)** (Koinly universal: pembayaran (basis kas)). File yang diimpor Koinly apa adanya. File ini memiliki satu baris per pembayaran yang sudah dikonfirmasi. Lihat [File Koinly](#koinly-file).
- **Koinly universal: earnings (accrual basis)** (Koinly universal: penghasilan (basis akrual)). Format Koinly yang sama, dengan penghasilan earned dan accrued yang dijumlahkan per bulan UTC yang sudah selesai.

Ekspor ini bukan nasihat pajak. Ekspor ini mencatat apa yang dilihat CashPilotClub. Aturan pajak di tempat Anda melapor menentukan apa yang wajib Anda laporkan dan kapan.

CashPilotClub menghapus pembacaan penghasilan 400 hari setelah mencatatnya. CashPilotClub menyimpan pembacaan lama terakhir dari setiap layanan, agar dapat mengukur kenaikan berikutnya. CSV memakai riwayat yang tersisa, sehingga tahun yang sudah lewat bisa saja hanya memuat sebagian penghasilan yang diperoleh atau yang masih tertahan.

## Pengingat tahunan { #the-yearly-reminder }

Dari 1 hingga 31 Januari, CashPilotClub mengingatkan pemilik untuk mengunduh ekspor penghasilan tahun kalender sebelumnya. Pengingat muncul di lonceng dasbor jika CashPilotClub memiliki pembacaan di atas nol atau pembayaran terkonfirmasi untuk tahun itu. Pengingat berisi tautan ke ekspor dan halaman ini. CashPilotClub mengirim paling banyak satu notifikasi pada Januari, di luar jam tenang yang diatur di **Pengaturan** > **Notifikasi**. Jam tenang bawaan adalah pukul 21:00 hingga 09:00. Notifikasi yang masih tertunda saat Februari dimulai akan kedaluwarsa.

Pada Januari, tahun sebelumnya sudah berakhir dan pembacaannya masih dalam masa penyimpanan 400 hari. CashPilotClub mulai menghapus pembacaan paling awal pada awal Februari. Unduh ekspor pada Januari dan simpan filenya untuk pelaporan pajak.

**Dismiss** (Abaikan) menyembunyikan pengingat sampai Januari berikutnya.

## Pilih dasar akuntansi { #choose-an-accounting-basis }

- **Basis kas.** Gunakan baris pembayaran. Baris ini mencatat uang yang sudah dibayarkan layanan. CashPilotClub hanya menyertakan pembayaran yang sudah dikonfirmasi.
- **Basis akrual.** Gunakan baris earned dan accrued. Baris earned menunjukkan kredit yang dapat Anda tarik sesuai ketentuan layanan. Baris accrued menunjukkan kredit pool yang belum dibayar dan mungkin tidak akan pernah dibayar pool.

Gunakan satu basis untuk penghasilan yang sama. Menambahkan baris pembayaran ke baris earned dan accrued bisa menghitung uang yang sama dua kali. Periksa basis mana yang berlaku untuk pelaporan pajak Anda.

## Kolom CSV { #csv-columns }

| Kolom | Arti |
|---|---|
| date | Hari UTC dari pembacaan yang lebih baru atau dari pembayaran. Pembayaran memakai tanggal yang Anda masukkan atau hari CashPilotClub mendeteksinya. |
| period_start | Hari UTC dari pembacaan sebelumnya untuk layanan dan sumber ini. Kosong untuk pembayaran. Jeda di antara pembacaan berarti jumlahnya mencakup seluruh interval. |
| kind | earned, accrued, atau payout. |
| service | ID layanan CashPilotClub. |
| coin | Kode mata uang atau token sebagaimana dicatat CashPilotClub. |
| amount | Jumlah dalam mata uang atau token itu. |
| usd_rate | Jumlah dolar AS per satu unit coin. |
| usd_value | Jumlah yang dinilai dalam dolar AS. |
| local_currency | Mata uang fiat yang Anda pilih untuk ekspor. |
| local_rate | Jumlah unit mata uang pilihan Anda per satu dolar AS. |
| local_value | Jumlah yang dinilai dalam mata uang pilihan Anda. |
| method | Metode pembayaran, jika tercatat. |

Penilaian yang kosong berarti kursnya tidak tersedia. Jumlah aslinya tetap ada. CashPilotClub melewati poin internal seperti poin Grass dalam pembacaan penghasilan. Pembacaan pertama per sumber memberikan saldo awal. Baris-baris berikutnya mencatat kenaikan, sehingga CSV bisa dimulai setelah pembacaan tertua dalam rentang yang dipilih.

Jika lebih dari satu sumber membaca akun yang sama, CSV bisa menghitung penghasilan itu lebih dari sekali.

Kurs USD berasal dari pembacaan yang lebih baru atau dari catatan pembayaran. Saat CashPilotClub mengisi harga sebuah pembacaan secara susulan, CashPilotClub memakai harga CoinGecko pada pukul 00:00 UTC hari itu. CashPilotClub memakai kurs referensi ECB terbaru pada atau sebelum hari baris itu untuk mengonversi USD ke mata uang pilihan Anda. Ini mencakup akhir pekan, hari libur, dan hari ketika ECB belum memublikasikan kursnya. [Kurs harian Frankfurter](https://frankfurter.dev/v1/)

Frankfurter mencantumkan mata uang berikut untuk ekspor. [Mata uang yang didukung](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR, dan ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD, dan ZAR.

Pilih USD jika mata uang Anda tidak ada di daftar itu atau Frankfurter tidak tersedia.

## File Koinly { #koinly-file }

Kedua format Koinly memakai template Universal Koinly. Koinly membaca kolom berdasarkan namanya. [Template Universal Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

Contoh ini memakai jumlah rekaan.

| Kolom | Yang ditulis CashPilotClub |
|---|---|
| Date | Waktu UTC dalam format YYYY-MM-DD HH:mm:ss. Pembayaran mempertahankan waktu yang tercatat. Pembayaran yang Anda masukkan secara manual bertuliskan 12:00:00. Baris penghasilan bulanan memakai hari terakhir bulannya pada pukul 00:00:00. |
| Sent Amount, Sent Currency | Kosong. Penghasilan adalah setoran, jadi hanya sisi Received yang diisi. |
| Received Amount, Received Currency | Jumlahnya, dan koin sebagaimana dicatat CashPilotClub. |
| Fee Amount, Fee Currency | Kosong. CashPilotClub tidak mencatat biaya. |
| Net Worth Amount, Net Worth Currency | Nilai dalam mata uang yang Anda pilih. Jika kurs itu tidak ada, nilainya dalam USD. Keduanya kosong jika koin tidak memiliki harga, dan Koinly lalu memakai harganya sendiri. Baris bulanan hanya memiliki nilai jika setiap pembacaan di dalamnya memiliki nilai dalam mata uang yang sama. |
| Tag | mining untuk layanan penambangan, reward untuk layanan DePIN, dan other income untuk layanan bandwidth, penyimpanan, dan komputasi. Koinly menghitung ketiganya sebagai penghasilan. |
| Description | CashPilotClub, ID layanan, dan metode pembayaran atau bulan yang dicakup baris itu, dari hari pertama sampai hari terakhirnya. |
| TxHash | Kosong. CashPilotClub tidak mencatat hash transaksi. |

Koinly menetapkan harga laporan pajak berdasarkan jumlah transaksi dalam satu tahun pajak: hingga 100, 1.000, 3.000, atau 10.000. [Paket pajak Koinly](https://support.koinly.io/en/articles/9856841-tax-plans) Pembacaan penghasilan masuk sekitar sekali sehari untuk setiap layanan, sehingga satu baris per pembacaan membuat 10 layanan menghasilkan sekitar 3.650 baris setahun. Karena itu, file akrual memiliki satu baris untuk setiap bulan, layanan, koin, dan jenis: sekitar 120 baris setahun untuk 10 layanan. Setiap pembacaan mendapat nilai dari harinya sendiri sebelum CashPilotClub menambahkannya ke bulan itu. Karena itu, jika setiap pembacaan memiliki nilai, total nilai bulan itu sama dengan di CSV CashPilotClub. Konsekuensinya ada pada tanggal: Koinly melihat koin masuk pada hari terakhir bulan itu. Gunakan CSV CashPilotClub jika Anda wajib melaporkan setiap penerimaan pada harinya sendiri.

File akrual hanya memuat bulan UTC yang utuh dan sudah selesai, sehingga baris bulanan biasanya tetap sama setelah Anda mengimpornya:

- Rentang disesuaikan ke batas bulan. Awal rentang mundur ke tanggal 1 bulannya, dan akhir rentang maju ke hari terakhir bulannya.
- Bulan berjalan tidak disertakan sampai bulan itu berakhir, karena pembacaan hari ini masih berubah. Ekspor lagi setelah bulan itu berakhir untuk menambahkannya.
- Sebuah bulan juga tidak disertakan jika penghapusan 400 hari bisa menghapus salah satu pembacaannya. **Income for taxes** (Penghasilan untuk pajak) menunjukkan bulan mana saja yang dimuat file sebelum Anda mengunduhnya.
- Ekspor berikutnya mengulang tanggal, koin, dan jumlah setiap baris, sehingga Koinly melewatinya sebagai duplikat. [Deteksi duplikat Koinly](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Net Worth yang kosong bisa mendapat nilai belakangan, saat CashPilotClub mengisi harga yang hilang. Koinly mempertahankan baris yang Anda impor pertama kali.
- Bulan yang sudah selesai masih bisa berubah. Saat Anda memasangkan CashPilotClub Desktop, aplikasi itu mengirim pembacaan sebelumnya, dan CashPilotClub bisa mengisi harga yang hilang belakangan. Setelah Anda memasangkan klien, atau saat total suatu bulan berbeda dari Koinly, unduh dulu ekspor yang baru dan pastikan ekspor itu masih memuat bulan tersebut (bulan lama yang sudah melewati masa retensi tidak disertakan). Lalu hapus permanen baris CashPilotClub bulan itu di Koinly sebelum Anda mengimpor file baru. Penghapusan biasa hanya mencoret baris. Koinly lalu melewati baris yang sama di file baru sebagai duplikat, dan penghasilan itu hilang. [Koinly: menghapus dan menghapus permanen transaksi](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Jika rentang tidak memuat bulan yang sudah selesai, CashPilotClub menolak ekspor dan menjelaskan alasannya.

File kas memiliki satu baris untuk setiap pembayaran yang sudah dikonfirmasi. Jumlah pembayaran biasanya jauh lebih sedikit daripada pembacaan, sehingga basis kas menjaga jumlah transaksi tetap paling rendah. Gunakan basis ini jika pelaporan pajak Anda mengizinkannya.

Jika Anda membuat ulang pembayaran yang sudah diimpor dan barisnya telah dihapus secara permanen dari Koinly, impor lagi pembayaran itu dari ekspor baru. Jika baris aslinya masih ada, bandingkan seluruh isi kedua baris, termasuk kolom Description dan Tag. Jika sama, simpan atau pulihkan baris asli. Jika berbeda, pastikan pembayaran pengganti ada dalam ekspor baru. Lalu hapus permanen baris lama di Koinly sebelum mengimpor penggantinya. Penghapusan biasa masih bisa menghalangi impor jika hanya valuasinya yang berubah.

Setiap berkas Koinly memakai satu basis akuntansi. Berkas basis kas berisi pembayaran, dan berkas basis akrual berisi penghasilan. Jangan impor kedua berkas ke akun Koinly yang sama. Jika beberapa sumber membaca akun penyedia yang sama, periksa apakah berkas basis akrual menghitung penghasilan dua kali.

Sebelum mengimpor berkas basis kas, gunakan ID layanan di kolom Description untuk mencari pembayaran yang diterima dompet yang sudah disinkronkan Koinly. Cocokkan setiap pembayaran dengan setoran hasil sinkronisasi yang berbeda. Bandingkan tanggal dan waktu dalam UTC, koin, dan jumlahnya. Jika kecocokannya belum pasti, Koinly menampilkannya sebagai transfer, atau jumlah setorannya berbeda, simpan baris CSV dan periksa kembali catatannya sebelum mengimpor.

Jika CSV memuat Net Worth Amount untuk pembayaran yang cocok, bandingkan jumlah dan mata uangnya dengan nilai setoran hasil sinkronisasi. Jika nilainya berbeda atau kosong dan Anda ingin memakai valuasi dari CSV, masukkan nilai total setoran dalam mata uang yang tercantum di CSV. [Menetapkan nilai di Koinly](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Sebelum menghapus baris yang cocok dari CSV, beri tag pada setoran hasil sinkronisasi di Koinly dan periksa bahwa setoran itu muncul sebagai penghasilan. Lalu hapus hanya baris yang cocok dari CSV. Jika pembayaran itu sudah Anda impor ke Koinly, hapus baris CashPilotClub yang ganda di sana.

Koinly mungkin menolak tag pada setoran fiat, seperti pembayaran USD ke PayPal. Koinly lalu tidak menghitung baris itu sebagai penghasilan. Periksa laporan penghasilan Koinly, dan ambil penghasilan fiat dari CSV CashPilotClub jika Koinly tidak menyertakannya.

Impor file ke dompet Koinly sebagai file CSV kustom. Belum punya akun Koinly? Anda bisa mendaftar melalui [tautan referal](https://koinly.io/?via=FFF185D5) CashPilotClub (tidak membebani Anda biaya apa pun; Koinly membayar komisi kepada proyek ini untuk paket berbayar) atau langsung ke [koinly.io](https://koinly.io).

## Impor ke alat lain { #import-into-another-tool }

Konversikan CSV ke format alat tersebut sebelum mengimpor. Pilih dulu baris untuk dasar akuntansi Anda. Lewati baris pembayaran untuk dompet yang sudah disinkronkan alat itu.

### rotki { #rotki }

Gunakan Generic Events dengan header berikut.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Setel Type ke Income dan Location ke external. rotki juga menerima Deposit, Withdrawal, Loss, Spend, dan Staking jika jenis-jenis itu menggambarkan suatu kejadian. Petakan coin ke Currency, amount ke Amount, dan service ke Description. Gunakan identifier aset rotki jika berbeda dari kode coin. Konversikan date ke timestamp Unix UTC dalam milidetik. Biarkan kedua kolom fee kosong. [rotki Generic Events](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

Pilih format Koinly di **Format**. Lihat [File Koinly](#koinly-file). Untuk memetakan CSV CashPilotClub secara manual, gunakan kolom wajib dari template Universal.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Format Date sebagai YYYY-MM-DD HH:mm:ss dalam UTC. Isi Received Amount dari amount dan Received Currency dari coin. Biarkan kedua kolom Sent kosong. Untuk nilai yang diketahui, petakan local_value dan local_currency ke kolom opsional Net Worth Amount dan Net Worth Currency. Gunakan kolom Tag untuk mining atau reward jika sesuai. Description dan TxHash bersifat opsional. [Template Universal Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

Belum punya akun Koinly? Anda bisa mendaftar melalui [tautan referal](https://koinly.io/?via=FFF185D5) CashPilotClub (tidak membebani Anda biaya apa pun; Koinly membayar komisi kepada proyek ini untuk paket berbayar) atau langsung ke [koinly.io](https://koinly.io).

### CoinTracking { #cointracking }

Konversikan baris penghasilan ke format CSV reguler CoinTracking. Custom Importer mewajibkan kolom transaksi di kedua sisi, sedangkan baris penghasilan hanya punya sisi beli. [Persyaratan Custom Importer CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Setel Type ke Income atau Mining sesuai kebutuhan. Petakan amount ke Buy Amount, coin ke Buy Currency, dan service ke Comment. Biarkan kolom Sell kosong. Format Date sebagai DD.MM.YYYY HH:MM:SS. Ekspor menyediakan hari UTC, jadi gunakan 00:00:00 untuk jamnya. Gunakan label jenis sesuai bahasa akun Anda. [Format CSV reguler CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

Belum punya akun CoinTracking? Tautan pendaftaran ini memberi Anda diskon 10% untuk setiap paket berbayar: https://cointracking.info?ref=G962413. Ini tautan referal. CoinTracking membayar proyek CashPilotClub 20% dari yang Anda bayar, dan Anda tidak membayar lebih mahal.
