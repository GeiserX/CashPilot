---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

> **Peringatan: Honeygain dapat menangguhkan akun Anda dan menghapus saldo Anda.** [Pusat bantuannya](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) menyatakan bahwa sistem otomatis menangguhkan akun, Honeygain tidak akan memberi tahu aktivitas mana yang menyebabkannya, dan kredit akan dihapus. Pada November dan Desember 2026, tiga pengulas [Trustpilot](https://www.trustpilot.com/review/honeygain.com) melaporkan penangguhan atau pemblokiran saat hendak menarik dana. Honeygain memblokir akun kami sendiri tanpa peringatan pada 22 Desember 2026, dan [banding kami](../research/our-payouts.md#honeygain-account-suspension) masih terbuka pada 25 Desember. Tiga pembayaran kami sebelumnya memang berhasil masuk.
>
> **Pendapat kami:** kami tidak merekomendasikan Honeygain. Kami berpendapat seseorang seharusnya meninjau kasus terlebih dahulu sebelum akun dan saldonya hilang. Jika Anda tetap menggunakannya, jalankan satu perangkat per alamat IP, jangan gunakan VPN atau proxy, dan tarik saldo segera setelah mencapai batas minimum. Lihat [Jika akun Anda ditangguhkan](#if-your-account-is-suspended).

## Deskripsi { #description }

Bagikan bandwidth internet Anda yang tidak terpakai dan dapatkan penghasilan pasif. Honeygain merutekan lalu lintas intelijen web, pengiriman konten, dan riset pasar melalui koneksi Anda. Honeygain dapat menangguhkan akun secara otomatis dan menghapus kredit di dalamnya. Baca panduan ini sebelum Anda mendaftar.

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
| Pembayaran minimum | $20 (mode Honeygain / PayPal); $0,50 melalui JumpTask ($1 pembayaran pertama) |
| Frekuensi pembayaran | Atas permintaan |
| Metode pembayaran | PayPal, Kartu hadiah, Kripto |

> Bervariasi menurut lokasi. IP di AS/EU menghasilkan lebih banyak. Maksimal 10 perangkat per akun.

## Menarik uang { #cashing-out }

Dua mode dengan batas minimum terpisah. Dalam mode Honeygain, minimumnya adalah $20 (20.000 kredit), dibayarkan ke PayPal melalui Tipalti (biaya sekitar 15%) atau ditransfer ke JumpTask. Dalam mode JumpTask, penghasilan terkumpul sebagai kredit JumpTask dengan kurs tetap (1.000 kredit = $1,00) tanpa biaya transfer Honeygain dan dicairkan melalui GIFQ (`redeem.gifq.com`) sebagai kartu hadiah, dompet prabayar, atau kripto (Bitcoin, Ethereum, Tron, USDC) mulai dari $0,50 ($1 untuk pembayaran pertama; beberapa opsi menetapkan minimum yang lebih tinggi). Permintaan pembayaran Honeygain memerlukan kode 6 digit yang dikirim melalui email. Pembayaran PayPal pertama tetap berstatus "waiting for details" (menunggu detail) sampai Anda mendaftar di Tipalti melalui tautan yang mereka kirim melalui email. Tautan itu hanya berfungsi sekali, jadi bukalah saat Anda dapat menyelesaikannya dalam satu sesi dan ponsel Anda siap digunakan: setelah menetapkan kata sandi, Tipalti meminta Anda mengonfirmasi nomor ponsel melalui SMS (kodenya kedaluwarsa dalam hitungan menit), lalu meminta nama, alamat, negara dan tanggal lahir, serta alamat PayPal Anda. Tipalti mengenakan $2,02 per pembayaran; pilih USD untuk menghindari biaya konversi mata uang sebesar 1,9-3%. Pembayaran tiba dalam 2 hari kerja. Saldo keluar dari akun Anda segera setelah Anda mengajukan permintaan, bahkan saat pembayaran masih menunggu Tipalti. Setiap login Tipalti berikutnya mengirimkan kode SMS baru kecuali Anda mencentang pilihan untuk mengingat perangkat selama 30 hari. Pada Oktober 2026, Tipalti tidak meminta formulir pajak kepada seorang penerima pembayaran di Spanyol.

## Persyaratan { #requirements }

| Persyaratan | Nilai |
|-------------|-------|
| IP residensial | Ya |
| Perangkat per IP | 1 |
| Perangkat per akun | 10 |
| Bandwidth minimum | Tidak ada |
| GPU diperlukan | Tidak |
| Penyimpanan minimum | Tidak ada |
| Platform yang didukung | Docker, Windows, Macos, Linux, Android |

## Petunjuk penyiapan { #setup-instructions }

### 1. Buat akun { #1-create-an-account }

Daftar di [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

### 2. Dapatkan kredensial Anda { #2-get-your-credentials }

Kontainer login dengan email dan kata sandi akun Honeygain Anda. Kolektor penghasilan CashPilotClub menggunakan keduanya di **Settings → Earnings collection**.

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilotclub }

Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **Honeygain**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Masukkan email dan kata sandi Anda, lalu klik **Deploy Honeygain** (Terapkan Honeygain).

## Saat satu salinan berhenti mendapatkan pekerjaan { #when-one-copy-stops-getting-work }

Satu salinan Honeygain dapat tetap terhubung dan hampir tidak mendapatkan lalu lintas selama berhari-hari sementara salinan Anda yang lain terus bekerja. Kontainernya berjalan, lognya terlihat normal, dan saldo Anda masih bertambah dari salinan lainnya, sehingga tidak ada hal lain yang menunjukkan masalah itu.

Jika Anda menjalankan dua salinan atau lebih, CashPilotClub membandingkan lalu lintas yang dikirim setiap salinan. Ketika satu salinan mengirim kurang dari 5% median salinan lainnya selama 12 jam berturut-turut, CashPilotClub memberi tahu Anda melalui lonceng dan notifikasi. Median itu juga harus mencapai setidaknya 10 MB per jam pada setiap jam tersebut, sehingga periode sepi pada semua salinan tidak memicu peringatan. Peringatan hilang ketika salinan itu kembali membawa lalu lintas. CashPilotClub tidak me-restart salinan itu secara otomatis. Periksa lognya, lalu restart dari dasbor jika kondisi macet berlanjut.

## Jika akun Anda ditangguhkan { #if-your-account-is-suspended }

Honeygain menerima pengajuan banding. [Halaman penangguhannya](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) menautkan formulir dan menyatakan bahwa setiap banding diselidiki kasus per kasus.

Jika Anda berada di Uni Eropa, [GDPR](https://eur-lex.europa.eu/eli/reg/2016/679/oj) juga memberi Anda hak yang dapat digunakan secara tertulis:

- **Pasal 15** memungkinkan Anda meminta salinan data pribadi yang disimpan perusahaan tentang Anda. Jika Pasal 22 berlaku atas keputusan tersebut, ini juga mencakup informasi yang bermakna tentang logika yang terlibat.
- **Pasal 22** mencakup keputusan yang didasarkan semata-mata pada pemrosesan otomatis yang menimbulkan dampak hukum atau dampak signifikan serupa terhadap Anda. Ada pengecualiannya, misalnya ketika suatu kontrak memerlukan keputusan tersebut. Dalam hal itu Anda tetap dapat meminta campur tangan manusia, menyampaikan pandangan Anda, dan menggugat keputusan tersebut.

Apakah akun yang ditangguhkan termasuk keputusan semacam itu bergantung pada kasusnya. Kami tidak mengetahui adanya otoritas yang telah memutuskan soal penangguhan Honeygain. [Kebijakan privasi](https://www.honeygain.com/privacy-policy/) Honeygain menyatakan bahwa mereka tidak membuat keputusan berdampak hukum semata-mata berdasarkan pemrosesan otomatis, dan bahwa aktivitas yang ditandai algoritmanya akan ditinjau oleh manusia. Pusat bantuannya menyatakan bahwa sistem menangguhkan akun secara otomatis. Kami memeriksa kedua halaman tersebut pada 25 Desember 2026.

## Konfigurasi Docker { #docker-configuration }

- **Image:** `honeygain/honeygain`
- **Platform:** linux/amd64, linux/arm64, linux/arm/v7

### Variabel lingkungan { #environment-variables }

| Variabel | Label | Wajib | Rahasia | Deskripsi |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Ya | Tidak | Email akun Honeygain Anda |
| `HONEYGAIN_PASSWORD` | Password (Kata sandi) | Ya | Ya | Kata sandi akun Honeygain Anda |
| `HONEYGAIN_DEVICE_NAME` | Device name (Nama perangkat) | Tidak | Tidak | Nama yang ditampilkan di dasbor Honeygain Anda (bawaan: `cashpilot-{hostname}`) |
