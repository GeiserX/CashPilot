---
source_hash: ea8e7bda88e4
---
# ProxyLite { #proxylite }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

## Deskripsi { #description }

ProxyLite memonetisasi lalu lintas internet Anda dengan berbagi bandwidth kepada organisasi terverifikasi. Berfungsi pada koneksi residensial maupun VPS/pusat data. Penyiapannya sederhana, hanya memerlukan ID pengguna dari dasbor.

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
| Pembayaran minimum | — |
| Frekuensi pembayaran | Atas permintaan |
| Metode pembayaran | Sberbank, isi ulang pulsa (Rusia dan beberapa negara CIS), YooMoney, Visa/Mastercard/Belcard (BY) |

> Periksa opsi penarikan sebelum memasang. Daftar ini berasal dari satu akun yang tidak menawarkan PayPal atau kripto. Jumlah minimum belum dikonfirmasi. Isi ulang pulsa — Rusia dan beberapa negara CIS.

> IP residensial menghasilkan lebih banyak. Koneksi VPS/pusat data diterima dengan tarif lebih rendah.

## Persyaratan { #requirements }

| Persyaratan | Nilai |
|-------------|-------|
| IP residensial | Tidak |
| Bandwidth minimum | Tidak ada |
| GPU diperlukan | Tidak |
| Penyimpanan minimum | Tidak ada |
| Platform yang didukung | Docker, Windows, Linux |

## Petunjuk penyiapan { #setup-instructions }

### 1. Buat akun { #1-create-an-account }

Daftar di [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Buka tautannya, lalu login dengan Google atau VK di situs pada jendela browser yang sama sebelum memasang aplikasi, agar referalnya tetap tercatat.

<small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

### 2. Dapatkan kredensial Anda { #2-get-your-credentials }

Setelah mendaftar pada langkah 1, User ID (ID pengguna) Anda terlihat di dasbor ProxyLite Anda. ID itu berupa angka (mis. `521465`).

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilotclub }

Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **ProxyLite**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Tempel User ID Anda, lalu klik **Deploy ProxyLite** (Terapkan ProxyLite).

## Konfigurasi Docker { #docker-configuration }

- **Image:** `proxylite/proxyservice`
- **Platform:** linux/amd64

### Variabel lingkungan { #environment-variables }

| Variabel | Label | Wajib | Rahasia | Deskripsi |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID (ID pengguna) | Ya | Tidak | ID akun ProxyLite Anda (ditampilkan di dasbor ProxyLite Anda setelah pendaftaran) |
