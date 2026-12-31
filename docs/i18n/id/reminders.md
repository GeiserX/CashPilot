---
source_hash: 52ef696e0271
---
# Uang yang menunggu: pengingat sebelum Anda kehilangan penghasilan { #money-waiting-reminders-before-you-lose-earnings }

Sebagian penyedia mengambil kembali uang yang terlalu lama mengendap. Saldo bisa kedaluwarsa setelah
berbulan-bulan tanpa aktivitas. Jendela klaim bisa tertutup. Penyedia bisa memblokir
akun, berhenti membayar, atau tutup selagi saldo Anda masih ada di sana.
CashPilotClub sudah membaca sebagian besar data yang diperlukan untuk melihat hal-hal ini sebelum terjadi. Panel
**Money waiting** (Uang yang menunggu) di dasbor menampilkan apa yang harus dilakukan dan kapan batasnya, dan
saluran notifikasi Anda mendapat push sebelum setiap tenggat. Pengingat dengan
tanggal tetap, seperti jendela klaim, juga muncul di ikon lonceng dasbor.

CashPilotClub tidak pernah melakukan klaim atau menarik dana apa pun atas nama Anda. Setiap pengingat menautkan ke
halaman milik penyedia itu sendiri, dan Anda bertindak di sana. Ada dua pengecualian, keduanya
hanya jika ketentuan penyedia mengizinkannya dan keduanya dijelaskan di
[Imbalan harian](daily-rewards.md): imbalan yang diklaim pemilik dari panel Daily
rewards (Imbalan harian), dan imbalan yang diklaim sendiri oleh CashPilotClub setelah pemilik mengaktifkan
klaim otomatis untuk layanan itu.

## Apa yang diingatkannya { #what-it-reminds-you-about }

**Aturan dari ketentuan penyedia sendiri.** Setiap aturan mengutip ketentuan atau halaman bantuan
penyedia, serta tanggal terakhir seseorang membacanya. Tautan **Source** (Sumber) di
menu **More** (Lainnya) pada baris itu membukanya.

| Layanan | Pengingat | Kapan |
|---|---|---|
| Grass | Klaim USDC Stage 2 Anda | Paling lambat 21 Jan 2027: Grass menutup klaim pada 22 Jan 2027 dan menyimpan yang tidak diklaim. |
| MystNodes | Klaim imbalan bulan lalu | Dalam 30 hari setelah setiap distribusi bulanan |
| Honeygain | Tarik saldo Anda | 24 bulan setelah saldo pertama kali mencapai $20 |
| Honeygain | Biarkan satu perangkat tetap berbagi, atau lakukan pembayaran | 6 bulan setelah aktivitas atau pembayaran terakhir |
| Bitping | Tarik saldo Anda | 12 bulan setelah penarikan terakhir |
| Salad | Kumpulkan beberapa Reward Points, atau belanjakan saldo Anda | 12 bulan setelah saldo terakhir kali bertambah. Membelanjakan sebagian saldo tidak mengatur ulang hitungan ini. |

**Tarik dana.** CashPilotClub memberi tahu Anda saat saldo mencapai minimum
penyedia. Ini berlaku untuk setiap layanan yang dikumpulkannya, kecuali layanan yang
membayar sendiri secara otomatis. Saldo juga harus bernilai minimal $5, sehingga penyedia
dengan minimum 5 sen tidak mengganggu sejak sen pertama. Jika minimum penyedia
lebih tinggi, minimum penyedia yang berlaku. Jika CashPilotClub tidak dapat
mengonversi minimum atau saldonya, CashPilotClub tidak menampilkan apa pun. CashPilotClub tidak pernah menebak bahwa
Anda bisa menarik dana.

**Kedaluwarsa kredensial.** Anda mendapat push sebelum token atau cookie yang tersimpan kedaluwarsa.
CashPilotClub memakai tanggal kedaluwarsa yang dinyatakan oleh kredensial itu sendiri. Jika kredensial
tidak menyatakannya, CashPilotClub memakai masa berlaku umum untuk jenis kredensial itu, dihitung
dari hari Anda menyimpannya. Pemilik sudah melihatnya di bawah **Needs attention** (Perlu perhatian),
dengan tombol **Renew** (Perbarui), sehingga panel tidak mengulanginya. Hanya pemilik yang mendapat
pengingat kredensial dari API, sama seperti pemeriksaan kesehatan kredensial.
Kredensial yang ditolak penyedia sudah ada di ikon lonceng dan sudah dikirim sebagai push,
sehingga tidak dikirim lagi.

**Ekspor penghasilan tahunan Anda.** Dari 1 hingga 31 Januari, pemilik mendapat pengingat untuk mengunduh ekspor penghasilan tahun kalender sebelumnya jika CashPilotClub mencatat penghasilan untuk tahun itu.
[Ekspor penghasilan untuk pajak](income-export.md#the-yearly-reminder) menjelaskan kapan harus mengunduhnya.

## Layanan mana yang dicakup { #which-services-it-covers }

Pengingat berlaku untuk layanan yang Anda pakai: layanan yang diterapkan, layanan yang Anda atur
sebagai eksternal di **Settings** (Pengaturan) (menyimpan kredensialnya sudah cukup untuk itu), atau aplikasi yang dilaporkan oleh ponsel. Layanan yang sudah Anda hapus
tetap dihitung selama masih menyimpan saldo, karena hitungan waktu ketidakaktifan dimulai
saat layanan itu berhenti. Layanan kustom dan layanan yang dihentikan tidak mendapat pengingat.

## Di ikon lonceng { #in-the-bell }

Ikon lonceng menampilkan dua jenis pengingat:

- **Tenggat.** Aturan katalog dengan tanggal tetap, seperti klaim Grass,
  muncul sejak peringatan pertamanya sampai tanggal itu lewat. Semua orang yang dapat melihat
  dasbor melihatnya. **Done** (Selesai) di sana sama dengan **Done** (Selesai) di Money waiting:
  pengingat itu disembunyikan untuk seluruh rumah tangga. Snooze (Tunda) dan **Mute** (Bisukan) di Money
  waiting juga menyembunyikannya di ikon lonceng.
- **Ekspor penghasilan Anda.** Hanya untuk pemilik, karena hanya pemilik yang dapat mengunduh
  ekspornya. **Dismiss** (Abaikan) menyembunyikannya sampai Januari berikutnya.

Hitungan waktu aktivitas, jendela bulanan, dan tarik dana tetap hanya ada di Money waiting. Semuanya
berbeda untuk setiap instalasi dan sering muncul kembali, sehingga akan memenuhi
ikon lonceng.

## Tanggal dan "atau lebih awal" { #dates-and-or-earlier }

Hitungan waktu aktivitas dimulai dari apa yang dicatat CashPilotClub:

- terakhir kali saldo bertambah,
- pembayaran terakhir,
- atau pembacaan pertama yang mencapai atau melebihi minimum.

Kadang hitungan waktu sudah dimulai sebelum pembacaan pertama CashPilotClub. Maka tenggat
sebenarnya mungkin lebih awal daripada yang bisa dilihat CashPilotClub, dan barisnya bertuliskan
"paling lambat 3 Okt 2027 atau lebih awal".

CashPilotClub menghapus riwayat penghasilan setelah 400 hari, sedangkan hitungan waktu Honeygain
berjalan selama 730 hari. Jadi CashPilotClub menyimpan awal setiap hitungan waktu saat pertama kali
melihatnya, dan tetap menyimpannya setelah riwayat di baliknya hilang. Pembayaran mengatur ulang
hitungan waktu, kecuali jika penyedia hanya menghitung perolehan. Salad salah satunya:
pembayaran yang masih menyisakan saldo tidak mengatur ulang 12 bulannya.

Penyedia jarang menyebutkan pada jam berapa atau di zona waktu mana sebuah tanggal berakhir. Jadi
tanggal tetap jatuh tempo sehari sebelumnya, dan peringatan dihitung menuju hari itu. Pada
tanggal itu sendiri, pengingat menyatakan bahwa itu hari terakhir dan jendelanya mungkin
sudah tertutup. Pengingat itu hilang dari daftar sehari setelahnya, karena uangnya sudah hilang.
Hitungan waktu yang sudah lewat tetap ada dan menyatakan bahwa penyedia mungkin sudah menghapus
uang itu. Pengingat itu tetap ada sampai Anda menandainya selesai atau membisukannya, atau sampai pembayaran
mengatur ulang hitungannya.

## Apa yang bisa Anda lakukan dengan pengingat { #what-you-can-do-with-a-reminder }

Pemilik dan editor melihat tombol-tombolnya. Penonton hanya melihat pengingatnya. Hanya pemilik
yang dapat menindaklanjuti pengingat kredensial.

- **Done** (Selesai), atau **Requested** (Sudah diminta) untuk penarikan, menyembunyikan pengingat ini. Jendela
  bulanan muncul lagi bulan berikutnya. Penarikan muncul lagi sekali setelah 14 hari jika
  saldonya masih ada, dan menanyakan apakah pembayaran sudah tiba. Itu masih
  di dalam jendela sengketa 60 hari yang diberikan sebagian besar penyedia.
- **Snooze** (Tunda) menyembunyikannya selama sehari atau seminggu dan menahan push-nya. Penundaan tidak pernah
  melewati peringatan terakhir sebelum tenggat.
- **Mute** (Bisukan), lalu **This reminder** (Pengingat ini), membisukan satu pengingat. **Mute** (Bisukan), lalu
  **All** (Semua) dan nama layanan, membisukan semua pengingat dari layanan itu. Satu
  contoh: Honeygain dalam mode JumpTask, di mana saldo yang tidak bertambah adalah hal normal. Pengingat
  yang dibisukan tercantum di bagian bawah panel dan di **Settings** (Pengaturan) >
  **Notifications** (Notifikasi), masing-masing dengan **Unmute** (Bunyikan lagi).

Di komputer, setiap tindakan berada dalam satu baris di bawah pengingat. Di ponsel,
**Snooze** (Tunda) dan **Mute** (Bisukan) pindah ke **More** (Lainnya). Di bawah pengingat, sebuah tautan menyebutkan
aturan penyedia dan situsnya, misalnya "Claim rules on
help.mystnodes.com, checked 24 Nov 2026" (Aturan klaim di help.mystnodes.com, diperiksa 24 Nov 2026). Tautan itu membuka halaman milik penyedia sendiri
yang memuat aturan tersebut, dan tanggalnya menunjukkan kapan kami terakhir memeriksanya.

Satu rumah tangga berbagi pilihan-pilihan ini. Jika satu orang menandai pengingat selesai, pengingat itu
selesai untuk semua orang. Setiap pilihan dicatat di log audit dengan nama
orang yang membuatnya.

## Push { #pushes }

Pengingat dikirim ke saluran yang Anda atur untuk peringatan: ntfy, webhook, atau Telegram
([konfigurasi](configuration.md)). Tanpa saluran yang diatur, panel adalah satu-satunya
tempat pengingat muncul.

- Satu push per peringatan, dan satu pada hari jatuh tempo. Misalnya, Grass mengirim push 60,
  30, 7, dan 1 hari sebelum 21 Jan 2027, hari aman terakhirnya, lalu pada 21 Jan, lalu
  pada 22 Jan, tanggal itu sendiri, untuk menyatakan bahwa klaim mungkin sudah ditutup. Pengingat
  yang pertama kali terlihat 5 hari sebelum hari jatuh temponya mengirim push sekali, dengan sisa 5 hari.
- Push menunggu sampai jam tenang berakhir. Jam tenang berlangsung dari pukul 21:00 hingga 09:00 kecuali
  Anda mengubahnya di **Settings** (Pengaturan) > **Notifications** (Notifikasi)
  ([apa fungsi setiap pilihan](configuration.md#notifications)). CashPilotClub memakai zona waktu
  pemilik pertama dari **Settings** (Pengaturan), lalu `TZ` milik kontainer, lalu UTC.
  Pada pemeriksaan pertama setelah jam tenang, CashPilotClub mengirim peringatan terbaru jika pengingat masih aktif. Jika tanggal tenggat tetap sudah lewat ketika jam tenang berakhir, CashPilotClub menghapus pengingat tanpa mengirim notifikasi yang tertunda.
- Jika lebih dari 3 push jatuh tempo sekaligus, Anda mendapat satu ringkasan saja. Ini
  terjadi pada hari Anda memperbarui versi, saat setiap saldo yang melebihi minimumnya muncul
  bersamaan.
- Push memuat layanan, apa yang harus dilakukan, apa yang akan hilang, tanggal, dan
  tautan penyedia. Push tidak pernah memuat saldo, alamat, id perangkat, atau
  nama worker. Topik ntfy bisa bersifat publik.
- Payload webhook memuat `kind: "obligation"`, sehingga Home Assistant dan alat
  serupa dapat merutekannya. Pengingat tahunan ekspor penghasilan memuat
  `kind: "reminder"`.

## Untuk kontributor katalog { #for-catalog-contributors }

Aturan berada di file YAML setiap layanan, di bawah `obligations:`.
`services/_schema.yml` mendokumentasikan kolom-kolomnya. Tambahkan aturan hanya jika
ketentuan atau dokumentasi penyedia sendiri menyatakannya, dan jika CashPilotClub dapat melihat sinyal yang
menjadi dasarnya. Tautan sebuah aturan harus berada di domain milik layanan itu sendiri, karena situs klaim
palsu memang ada untuk layanan-layanan ini. CI gagal pada aturan yang tidak valid, dan
pada aturan bertanggal yang sudah lewat lebih dari 30 hari.
