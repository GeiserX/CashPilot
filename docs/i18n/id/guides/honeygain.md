---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

## Deskripsi { #description }

Bagikan bandwidth internet Anda yang tidak terpakai dan dapatkan penghasilan pasif. Honeygain merutekan lalu lintas intelijen web, pengiriman konten, dan riset pasar melalui koneksi Anda. Salah satu platform berbagi bandwidth yang paling mapan, dengan lebih dari 12 juta pengguna dan lebih dari 1 juta pembayaran yang telah diselesaikan.

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
| Kisaran bulanan | $0 - $5 (perkiraan) |
| Per | perangkat |
| Pembayaran minimum | $20 |
| Frekuensi pembayaran | Atas permintaan |
| Metode pembayaran | PayPal, Kripto |

> Bervariasi menurut lokasi. IP di AS/EU menghasilkan lebih banyak. Maksimal 10 perangkat per akun.

## Menarik uang { #cashing-out }

Minimum $20 (20.000 kredit). Ada dua pilihan: PayPal melalui Tipalti dengan biaya sekitar 15%, atau kredit JumpTask tanpa biaya, yang dibayarkan ke dompet JumpTask. Permintaan memerlukan kode 6 digit yang dikirim melalui email. Pembayaran PayPal pertama tetap berstatus "waiting for details" (menunggu detail) sampai Anda mendaftar di Tipalti melalui tautan yang mereka kirim melalui email. Tautan itu hanya berfungsi sekali, jadi bukalah saat Anda dapat menyelesaikannya dalam satu sesi dan ponsel Anda siap digunakan: setelah menetapkan kata sandi, Tipalti meminta Anda mengonfirmasi nomor ponsel melalui SMS (kodenya kedaluwarsa dalam hitungan menit), lalu meminta nama, alamat, negara dan tanggal lahir, serta alamat PayPal Anda. Tipalti mengenakan $2,02 per pembayaran; pilih USD untuk menghindari biaya konversi mata uang sebesar 1,9-3%. Pembayaran tiba dalam 2 hari kerja. Saldo keluar dari akun Anda segera setelah Anda mengajukan permintaan, bahkan saat pembayaran masih menunggu Tipalti. Setiap login Tipalti berikutnya mengirimkan kode SMS baru kecuali Anda mencentang pilihan untuk mengingat perangkat selama 30 hari. Pada Oktober 2026, Tipalti tidak meminta formulir pajak kepada seorang penerima pembayaran di Spanyol.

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

Kontainer login dengan email dan kata sandi yang Anda gunakan di dashboard.honeygain.com. Kolektor penghasilan CashPilotClub menggunakan keduanya di **Settings → Earnings collection**.

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilot }

Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **Honeygain**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Masukkan email dan kata sandi Anda, lalu klik **Deploy Honeygain** (Terapkan Honeygain).

## Saat satu salinan berhenti mendapatkan pekerjaan { #when-one-copy-stops-getting-work }

Satu salinan Honeygain dapat tetap terhubung dan hampir tidak mendapatkan lalu lintas selama berhari-hari sementara salinan Anda yang lain terus bekerja. Kontainernya berjalan, lognya terlihat normal, dan saldo Anda masih bertambah dari salinan lainnya, sehingga tidak ada hal lain yang menunjukkan masalah itu.

Jika Anda menjalankan dua salinan atau lebih, CashPilotClub membandingkan lalu lintas yang dikirim setiap salinan. Ketika satu salinan mengirim kurang dari 5% median salinan lainnya selama 12 jam berturut-turut, CashPilotClub memberi tahu Anda melalui lonceng dan notifikasi. Median itu juga harus mencapai setidaknya 10 MB per jam pada setiap jam tersebut, sehingga periode sepi pada semua salinan tidak memicu peringatan. Peringatan hilang ketika salinan itu kembali membawa lalu lintas. CashPilotClub tidak me-restart salinan itu secara otomatis. Periksa lognya, lalu restart dari dasbor jika kondisi macet berlanjut.

## Konfigurasi Docker { #docker-configuration }

- **Image:** `honeygain/honeygain`
- **Platform:** linux/amd64, linux/arm64, linux/arm/v7

### Variabel lingkungan { #environment-variables }

| Variabel | Label | Wajib | Rahasia | Deskripsi |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Ya | Tidak | Email akun Honeygain Anda |
| `HONEYGAIN_PASSWORD` | Password (Kata sandi) | Ya | Ya | Kata sandi akun Honeygain Anda |
| `HONEYGAIN_DEVICE_NAME` | Device name (Nama perangkat) | Tidak | Tidak | Nama yang ditampilkan di dasbor Honeygain Anda (bawaan: `cashpilot-{hostname}`) |
