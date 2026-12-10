---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

## Deskripsi { #description }

Repocket memungkinkan Anda memperoleh penghasilan pasif dengan berbagi bandwidth internet yang tidak terpakai. IP residensial menghasilkan paling banyak; IP VPS/pusat data diterima dengan tarif lebih rendah. Kontainer Docker mengautentikasi dengan email akun Anda dan kunci API dari dasbor Repocket (bukan kata sandi Anda).

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
| Kisaran bulanan | $0 - $4 (perkiraan) |
| Per | perangkat |
| Pembayaran minimum | $4 ($2 setelah pembayaran pertama) |
| Frekuensi pembayaran | Atas permintaan |
| Metode pembayaran | Kartu hadiah (Tremendous), Kripto (USDT di Polygon) |

> IP residensial menghasilkan lebih banyak. IP VPS/pusat data diterima tetapi dengan tarif lebih rendah.

## Menarik uang { #cashing-out }

Repocket menetapkan minimum per akun: $4 sebelum pembayaran pertama dan $2 setelahnya pada Oktober 2026, jauh di bawah $20 yang dulu diiklankan. Metodenya: Tremendous (ke email Anda) atau USDT di Polygon. Setiap permintaan dikonfirmasi melalui tautan yang dikirim melalui email dalam waktu 2 jam, dan hanya satu permintaan yang dapat tertunda pada satu waktu. Pada Oktober 2026, Repocket menolak permintaan Tremendous dengan pesan "Please, message support" (Silakan hubungi dukungan), sedangkan USDT di Polygon berhasil.

## Persyaratan { #requirements }

| Persyaratan | Nilai |
|-------------|-------|
| IP residensial | Ya |
| Perangkat per akun | Repocket dapat menerapkan batas. Ketentuannya tidak memberikan batas tetap. |
| Bandwidth minimum | Tidak ada |
| GPU diperlukan | Tidak |
| Penyimpanan minimum | Tidak ada |
| Platform yang didukung | Docker, Windows, Macos, Linux, Android |

## Petunjuk penyiapan { #setup-instructions }

### 1. Buat akun { #1-create-an-account }

Daftar di [Repocket](https://link.repocket.com/b1zM).

<small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

### 2. Dapatkan kunci API Anda { #2-get-your-api-key }

Login dan buka [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). Salin **API key** (Kunci API) yang ditampilkan di bawah **Use this API key with Docker** (Gunakan kunci API ini dengan Docker). Kunci API ini, bukan kata sandi akun Anda, yang digunakan kontainer Docker untuk mengautentikasi.

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilot }

Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **Repocket**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Masukkan email akun dan kunci API Anda, lalu klik **Deploy Repocket** (Terapkan Repocket). Kuncinya adalah UUID versi 4: delapan karakter heksadesimal, lalu tiga kelompok berisi empat karakter, lalu dua belas karakter, dipisahkan tanda hubung. CashPilotClub menolak nilai lain sebelum menghubungi worker, sehingga kata sandi yang tidak sengaja ditempel tidak pernah mencapai kontainer. Kolektor penghasilan di **Settings → Earnings collection** adalah login terpisah dengan email dan kata sandi akun Anda; kolektor itu tidak mengonfigurasi kontainer.

### Memulihkan kontainer yang terus me-restart { #recover-a-container-that-keeps-restarting }

Kontainer Repocket yang dijalankan dengan kata sandi, atau nilai lain yang salah, di `RP_API_KEY` mencatat galat 403 `Access denined.` (ejaan itu memang dari Repocket), keluar, lalu Docker me-restart-nya. Mengganti image CashPilotClub atau me-restart kontainer tidak mengubah lingkungannya, jadi satu-satunya jalan keluar adalah kontainer baru:

1. Buka Repocket di dasbor dan klik **Remove** (Hapus). Tidak ada yang hilang: Repocket menyimpan saldo dan perangkat Anda di sisinya.
2. Terapkan Repocket lagi dan masukkan kunci API dari [halaman Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). CashPilotClub kini menolak nilai lama yang tercatat, sehingga penerapan ulang tidak dapat memulihkannya.
3. Periksa log kontainer dan jumlah restart setelah satu menit untuk memastikan kontainer terhubung.

## Konfigurasi Docker { #docker-configuration }

- **Image:** `repocket/repocket`
- **Platform:** linux/amd64, linux/arm64

### Variabel lingkungan { #environment-variables }

| Variabel | Label | Wajib | Rahasia | Deskripsi |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Ya | Tidak | Email akun Repocket Anda |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | Ya | Ya | Kunci API Repocket Anda dari halaman Bandwidth sharing di dasbor (bukan kata sandi akun Anda) |
