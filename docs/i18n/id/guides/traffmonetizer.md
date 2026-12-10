---
source_hash: d1a9cc40119b
---
# Traffmonetizer { #traffmonetizer }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [traffmonetizer.io](https://traffmonetizer.io/?aff=2111758)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

## Deskripsi { #description }

Traffmonetizer memungkinkan Anda memonetisasi lalu lintas internet dengan berbagi bandwidth kepada bisnis terverifikasi. [Ketentuannya](https://traffmonetizer.io/terms-of-service) hanya mengizinkan IP residensial dan melarang server, VPN, serta proxy, jadi layanan ini tidak cocok dijalankan di VPS. Menggunakan autentikasi berbasis token sederhana yang diberikan melalui argumen baris perintah. Mendukung arsitektur ARM untuk Raspberry Pi dan perangkat serupa.

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
| Kisaran bulanan | $0 - $4 (perkiraan) |
| Per | perangkat |
| Pembayaran minimum | $10 |
| Frekuensi pembayaran | Atas permintaan |
| Metode pembayaran | Kripto, Bank |

> Lokasi di AS/EU menghasilkan lebih banyak. Setiap koneksi rumah tempat Anda menjalankannya menambahkan IP residensialnya sendiri. Ketentuannya melarang VPN dan proxy, jadi proxy bukan cara untuk menambah IP.

> **Satu IP publik berbagi lalu lintas.** Jika beberapa perangkat menggunakan IP residensial yang sama, Traffmonetizer membagi lalu lintas di antara perangkat tersebut. Menambah perangkat pada koneksi itu tidak meningkatkan total penghasilan.

## Menarik uang { #cashing-out }

Minimum $10. PayPal tidak lagi ditawarkan. Simpan satu metode pembayaran di profil terlebih dahulu: USDT di jaringan Solana atau TON (biaya terendah), Arbitrum (biaya rendah) atau Tron TRC20 (biaya jaringan tinggi), atau transfer bank mulai dari $1.000. Alamat pertama yang Anda simpan langsung berlaku; mengubahnya kemudian memerlukan konfirmasi email. Dasbor mungkin meminta kontak messenger (WhatsApp, Telegram, atau Skype) sebelum penarikan pertama. Permintaan penarikan hanya membayar dolar dalam jumlah bulat dan sennya tetap berada di saldo.

## Pemindahan domain ke traffmonetizer.io (November 2026) { #domain-move-to-traffmonetizerio-november-2026 }

Pada 2 November 2026, traffmonetizer.com berhenti resolve: registrar menahan domain tersebut. Traffmonetizer memindahkan situs web, dasbor, dan API ke traffmonetizer.io, mengumumkannya melalui email pada 3 November, dan menerbitkan image `traffmonetizer/cli_v2` baru pada hari yang sama. Kontainer dengan image lama terus mencatat `Status: [any ip] - disconnected` dan tidak menghasilkan apa pun.

Jika Anda menjalankan Traffmonetizer sebelum pemindahan itu:

1. **Hapus kontainer dari VPS dan server.** Jangan jalankan Traffmonetizer di VPS atau server. Jika sudah berjalan di sana, hapus kontainernya di CashPilotClub.
2. **Terapkan ulang hanya pada worker residensial.** Pada setiap worker dengan IP residensial, buka baris Traffmonetizer di CashPilotClub dan terapkan lagi tanpa mengubah apa pun. Penerapan itu menarik image baru dan mempertahankan token serta nama perangkat Anda. `docker logs cashpilot-traffmonetizer` kemudian seharusnya menampilkan `connected`. Token Anda saat ini tetap berfungsi untuk kontainer itu.
3. **Ganti token kolektor penghasilan jika ditolak.** Token yang telah kami salin dari app.traffmonetizer.com mendapat `401 Unauthorized` dari API baru, sedangkan token baru dari dasbor baru langsung berfungsi. Jika CashPilotClub melaporkan bahwa token Traffmonetizer Anda ditolak, login di [app.traffmonetizer.io](https://app.traffmonetizer.io), salin `authToken` seperti pada langkah 2 penyiapan, lalu tempel di **Settings → Earnings collection**.

Akun, saldo, dan perangkat beralih tanpa perubahan. Tautan referal lama Anda berhenti berfungsi bersama domain lama; `https://traffmonetizer.io/?aff=<your code>` berfungsi dengan cara yang sama.

## Persyaratan { #requirements }

| Persyaratan | Nilai |
|-------------|-------|
| IP residensial | Ya (ketentuannya melarang server, VPN, dan proxy) |
| Perangkat per IP | Tidak terbatas |
| Bandwidth minimum | Tidak ada |
| GPU diperlukan | Tidak |
| Penyimpanan minimum | Tidak ada |
| Platform yang didukung | Docker, Windows, Macos, Android |

## Petunjuk penyiapan { #setup-instructions }

### 1. Buat akun { #1-create-an-account }

Daftar di [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

### 2. Dapatkan kredensial Anda { #2-get-your-credentials }

Login di [app.traffmonetizer.io](https://app.traffmonetizer.io), tekan F12, buka **Application → Local Storage → https://app.traffmonetizer.io**, lalu salin nilai `authToken`. Kolektor penghasilan CashPilotClub menggunakan token yang sama di **Settings → Earnings collection**.

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilot }

Pilih worker dengan IP residensial. Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **Traffmonetizer**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Tempel token Anda, lalu klik **Deploy Traffmonetizer** (Terapkan Traffmonetizer).

## Konfigurasi Docker { #docker-configuration }

- **Image:** `traffmonetizer/cli_v2`
- **Platform:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub memberi label `linux/amd64` pada setiap tag image ini, termasuk build ARM yang sebenarnya, sehingga Docker tidak dapat memilihnya sendiri. CashPilotClub menerapkan `arm64v8` pada worker ARM 64-bit dan `arm32v7` pada worker 32-bit, berdasarkan arsitektur yang dilaporkan worker. Jika menjalankannya secara manual di Raspberry Pi, gunakan tag `arm64v8` (atau `arm32v7`) secara eksplisit.

### Variabel lingkungan { #environment-variables }

| Variabel | Label | Wajib | Rahasia | Deskripsi |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Ya | Ya | Nilai `authToken` di Local Storage browser Anda pada app.traffmonetizer.io |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name (Nama perangkat) | Tidak | Tidak | Nama yang ditampilkan di dasbor untuk pengelolaan perangkat (bawaan: `cashpilot-{hostname}`) |
