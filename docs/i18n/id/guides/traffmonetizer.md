---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

## Deskripsi { #description }

Traffmonetizer memungkinkan Anda memonetisasi lalu lintas internet dengan berbagi bandwidth kepada bisnis terverifikasi. [Ketentuannya](https://traffmonetizer.io/terms-of-service) hanya mengizinkan IP residensial dan melarang server, VPN, serta proxy, jadi layanan ini tidak cocok dijalankan di VPS. Menggunakan autentikasi berbasis token sederhana yang diberikan melalui argumen baris perintah. Mendukung arsitektur ARM untuk Raspberry Pi dan perangkat serupa.

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
| Pembayaran minimum | $10 |
| Frekuensi pembayaran | Atas permintaan |
| Metode pembayaran | Kripto, Bank |

> Lokasi di AS/EU menghasilkan lebih banyak. Setiap koneksi rumah tempat Anda menjalankannya menambahkan IP residensialnya sendiri. Ketentuannya melarang VPN dan proxy, jadi proxy bukan cara untuk menambah IP.

> **Satu IP publik berbagi lalu lintas.** Jika beberapa perangkat menggunakan IP residensial yang sama, Traffmonetizer membagi lalu lintas di antara perangkat tersebut. Menambah perangkat pada koneksi itu tidak meningkatkan total penghasilan.

## Menarik uang { #cashing-out }

Minimum $10. PayPal tidak lagi ditawarkan. Simpan satu metode pembayaran di profil terlebih dahulu: USDT di jaringan Solana atau TON (biaya terendah), Arbitrum (biaya rendah) atau Tron TRC20 (biaya jaringan tinggi), atau transfer bank mulai dari $1.000. Alamat pertama yang Anda simpan langsung berlaku; mengubahnya kemudian memerlukan konfirmasi email. Dasbor mungkin meminta kontak messenger (WhatsApp, Telegram, atau Skype) sebelum penarikan pertama. Permintaan penarikan hanya membayar dolar dalam jumlah bulat dan sennya tetap berada di saldo.

## Perpindahan domain (November 2026) { #domain-move-to-traffmonetizerio-november-2026 }

Pada 2 November 2026 domain lama berhenti di-resolve: registrar menahan domain itu. Traffmonetizer memindahkan situs web, dasbor, dan API ke domain baru, mengumumkannya lewat email pada 3 November, dan menerbitkan image `traffmonetizer/cli_v2` baru pada hari yang sama. Kontainer dengan image lama terus mencatat `Status: [any ip] - disconnected` dan tidak menghasilkan apa pun.

Jika Anda menjalankan Traffmonetizer sebelum pemindahan itu:

1. **Hapus kontainer dari VPS dan server.** Jangan jalankan Traffmonetizer di VPS atau server. Jika sudah berjalan di sana, hapus kontainernya di CashPilotClub.
2. **Terapkan ulang hanya pada worker residensial.** Pada setiap worker dengan IP residensial, buka baris Traffmonetizer di CashPilotClub dan terapkan lagi tanpa mengubah apa pun. Penerapan itu menarik image baru dan mempertahankan token serta nama perangkat Anda. `docker logs cashpilot-traffmonetizer` kemudian seharusnya menampilkan `connected`. Token Anda saat ini tetap berfungsi untuk kontainer itu.
3. **Ganti token kolektor penghasilan jika ditolak.** Token yang kami salin dari dasbor lama mendapat `401 Unauthorized` dari API baru, sedangkan token baru dari dasbor baru langsung berfungsi. Jika CashPilotClub melaporkan token Traffmonetizer Anda ditolak, login ke dasbor Traffmonetizer Anda, salin `authToken` seperti pada langkah 2 penyiapan, lalu tempelkan di **Settings → Earnings collection**.

Akun, saldo, dan perangkat dipindahkan tanpa perubahan. Tautan referral pada domain lama tidak lagi berfungsi. Jika Anda membagikan tautan referral Traffmonetizer Anda sendiri, pertahankan bagian `?aff=<your code>` Anda dan ganti hanya domainnya dengan domain saat ini, domain yang sama dengan tautan pendaftaran di bawah.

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

Login ke dasbor Traffmonetizer Anda, tekan F12, buka **Application → Local Storage → entri dasbor Traffmonetizer** dan salin nilai `authToken`. Kolektor penghasilan CashPilotClub menggunakan token yang sama di **Settings → Earnings collection**.

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilotclub }

Pilih worker dengan IP residensial. Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **Traffmonetizer**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Tempel token Anda, lalu klik **Deploy Traffmonetizer** (Terapkan Traffmonetizer).

## Konfigurasi Docker { #docker-configuration }

- **Image:** `traffmonetizer/cli_v2`
- **Platform:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub memberi label `linux/amd64` pada setiap tag image ini, termasuk build ARM yang sebenarnya, sehingga Docker tidak dapat memilihnya sendiri. CashPilotClub menerapkan `arm64v8` pada worker ARM 64-bit dan `arm32v7` pada worker 32-bit, berdasarkan arsitektur yang dilaporkan worker. Jika menjalankannya secara manual di Raspberry Pi, gunakan tag `arm64v8` (atau `arm32v7`) secara eksplisit.

### Variabel lingkungan { #environment-variables }

| Variabel | Label | Wajib | Rahasia | Deskripsi |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Ya | Ya | Nilai `authToken` di Local Storage browser Anda pada dasbor saat ini |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name (Nama perangkat) | Tidak | Tidak | Nama yang ditampilkan di dasbor untuk pengelolaan perangkat (bawaan: `cashpilot-{hostname}`) |
| `HOME` | Data folder (Folder data) | Tidak | Tidak | Tempat agen menyimpan ID perangkatnya, di dalam volume data. Biarkan apa adanya (bawaan: `/var/lib/tm`) |

### ID perangkat { #device-id }

Agen menyimpan ID perangkatnya di `$HOME/.config/traffmonetizer/cli_device_ids.json`. CashPilotClub menetapkan `HOME=/var/lib/tm` dan memasang volume `traffmonetizer-data` di sana, seperti yang dilakukan [halaman Docker Hub](https://hub.docker.com/r/traffmonetizer/cli_v2) milik Traffmonetizer sendiri, sehingga perangkat mempertahankan ID-nya saat pembaruan image dan penerapan ulang. Setiap salinan tambahan pada worker mendapat volume sendiri (`traffmonetizer-data-2`, `-3`, ...) dan ID perangkat sendiri. Menghapus salinan akan menghapus volumenya.

Salinan yang diterapkan sebelum volume ada menyimpan ID di dalam kontainer itu sendiri, sehingga setiap pembaruan mendaftarkan perangkat baru. Penerapan ulang pertama setelah peningkatan membuat volume, dan setiap salinan mendaftar sebagai perangkat baru sekali. Setelah itu salinan mempertahankan ID-nya. Hapus perangkat lama yang offline di dasbor Traffmonetizer jika Anda ingin daftar yang rapi.
