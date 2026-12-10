---
source_hash: 2f856c71e097
---
# Earn.fm { #earnfm }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [earn.fm](https://earn.fm/ref/GEISYB91)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

## Deskripsi { #description }

Earn.fm membayar Anda karena berbagi bandwidth internet. Mengautentikasi melalui kunci API UUID dari dasbor. Image Docker ringan dengan penerapan yang mudah.

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
| Kisaran bulanan | $0 - $3 (perkiraan) |
| Per | perangkat |
| Pembayaran minimum | $15 |
| Frekuensi pembayaran | Atas permintaan |
| Metode pembayaran | Kripto, PayPal, Kartu hadiah, Bank |

> Platform yang relatif baru. Penghasilan bervariasi menurut lokasi dan ketersediaan bandwidth.

## Menarik uang { #cashing-out }

Minimum $15. Metodenya: USDT di BEP20 atau Polygon (biaya $1) atau TRC20 (biaya $3), PayPal, kartu hadiah Amazon atau Starbucks mulai dari $15, atau transfer bank mulai dari $1.000 dengan biaya transfer dipotong dari jumlahnya. Sebelum pembayaran pertama, Anda mengisi profil penagihan (nama resmi dan alamat), yang digunakan untuk tanda terima pembayaran.

## Persyaratan { #requirements }

| Persyaratan | Nilai |
|-------------|-------|
| IP residensial | Disarankan; VPS/pusat data diizinkan |
| Perangkat per IP | 1 |
| Bandwidth minimum | Tidak ada |
| GPU diperlukan | Tidak |
| Penyimpanan minimum | Tidak ada |
| Platform yang didukung | Docker, Linux |

## Petunjuk penyiapan { #setup-instructions }

### 1. Buat akun { #1-create-an-account }

Daftar di [Earn.fm](https://earn.fm/ref/GEISYB91).

<small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

### 2. Dapatkan kunci API Anda { #2-get-your-api-key }

Setelah mendaftar, buka [app.earn.fm](https://app.earn.fm) > Account Settings dan salin kunci API UUID Anda.

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilot }

Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **Earn.fm**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Tempel kunci API Anda, lalu klik **Deploy Earn.fm** (Terapkan Earn.fm).

Kunci API hanya menjalankan klien. Untuk melihat saldo Anda di dasbor CashPilotClub, tambahkan email dan kata sandi Earn.fm Anda di **Settings → Earnings collection**.

## Operator armada (Fleetshare) { #fleet-operators-fleetshare }

Earn.fm juga menawarkan tingkat pemasok bernama **Fleetshare** untuk armada yang lebih besar. Fleetshare tidak tercantum sebagai layanan katalog CashPilotClub: layanan ini memerlukan persetujuan tim secara manual, KYC online, dan perjanjian pemasok yang ditandatangani, serta image kontainernya menggunakan jaringan host dan menarik Watchtower, yang bertentangan dengan pengaturan bawaan CashPilotClub untuk isolasi jaringan dan image yang dikunci. Lihat [prasyarat Fleetshare](https://docs.fleetshare.ch/get-started/prerequisits/) jika Anda mengoperasikan armada yang memenuhi syarat secara langsung.

## Konfigurasi Docker { #docker-configuration }

- **Image:** `earnfm/earnfm-client`
- **Platform:** linux/amd64, linux/arm64, linux/arm/v7

### Variabel lingkungan { #environment-variables }

| Variabel | Label | Wajib | Rahasia | Deskripsi |
|----------|-------|:--------:|:------:|-------------|
| `EARNFM_TOKEN` | API Key (Kunci API) | Ya | Ya | Kunci API UUID dari app.earn.fm > Account Settings |
