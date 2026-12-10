---
source_hash: b7929b6eae57
---
# URnetwork { #urnetwork }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [ur.io](https://ur.io/c?bonus=1Q3G19)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

## Deskripsi { #description }

URnetwork adalah jaringan VPN terdesentralisasi dan berbagi bandwidth. Anda memperoleh penghasilan dengan menyediakan bandwidth sebagai penyedia komunitas. Kontainer penyedia mengautentikasi dirinya dengan email dan kata sandi akun Anda (subperintah `auth-provide` pada biner), menyimpan JWT sesi di volume `urnetwork-data`, dan mulai menyediakan bandwidth tanpa perlu mengekstrak token secara manual.

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
| Kisaran bulanan | $0 - $5 (perkiraan) |
| Per | perangkat |
| Pembayaran minimum | Tidak disebutkan |
| Frekuensi pembayaran | Per epoch (mingguan), diklaim |
| Metode pembayaran | Kripto (SN25α di Bittensor) |

> Berfungsi di VPS dan koneksi residensial. Dibayar dalam SN25α (Bittensor subnet 25) per epoch mingguan sejak 2026-10-06. Mendukung mode proxy untuk penyiapan multi-IP.

## Persyaratan { #requirements }

| Persyaratan | Nilai |
|-------------|-------|
| IP residensial | Tidak |
| Bandwidth minimum | Tidak ada |
| GPU diperlukan | Tidak |
| Penyimpanan minimum | Tidak ada |
| Platform yang didukung | Docker, Windows, Macos, Linux |

## Petunjuk penyiapan { #setup-instructions }

### 1. Buat akun { #1-create-an-account }

Daftar di [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

### 2. Dapatkan kredensial Anda { #2-get-your-credentials }

Penyedia login dengan akun URnetwork normal Anda: email dan kata sandi yang Anda gunakan di [ur.io](https://ur.io). Belum punya akun? Daftar melalui [ur.io](https://ur.io/c?bonus=1Q3G19). Jika Anda membuat akun dengan login Google atau Apple, tetapkan kata sandi pada akun itu terlebih dahulu: penyedia headless tidak memiliki browser untuk menjalankan alur SSO.

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilot }

Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **URnetwork**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Masukkan email dan kata sandi Anda, lalu klik **Deploy URnetwork** (Terapkan URnetwork). Penyedia mengautentikasi pada start pertama (`Jwt written to /root/.urnetwork/jwt` dalam lognya), menyimpan sesi di volume `urnetwork-data`, dan mulai menyediakan bandwidth.

### 4. Menerima pembayaran { #4-get-paid }

URnetwork membayar penyedia dalam SN25α, token Bittensor subnet 25. Kredit Settlement v2 terakumulasi tanpa kedaluwarsa.

1. Login di [ur.io/app/account/earnings](https://ur.io/app/account/earnings). Portal pay.ur.io adalah untuk langganan, bukan pembayaran.
2. Tautkan coldkey Bittensor Anda dan berikan persetujuan pembayaran.
3. Tunggu pembayaran otomatis atau gunakan **Claim now** (Klaim sekarang) saat halaman menunjukkan bahwa Anda memenuhi syarat. URnetwork menanggung biaya jaringan untuk kedua pilihan.

Untuk mengklaim secara langsung, gunakan kunci gas EVM yang telah diisi TAO. SN25α masuk ke coldkey Anda. [API settlement URnetwork](https://ur.io/docs/api/other)

> **Pernah menerapkan URnetwork tetapi tidak pernah menghasilkan apa pun?** Rilis CashPilotClub sebelum perbaikan ini meminta variabel `UR_AUTH_TOKEN` yang tidak pernah dibaca oleh biner penyedia, sehingga kontainer hanya berjalan tanpa autentikasi (issue #344). Perbarui CashPilotClub, lalu **Deploy** (Terapkan) URnetwork lagi dari katalog dengan email dan kata sandi Anda.

## Konfigurasi Docker { #docker-configuration }

- **Image:** `bringyour/community-provider:g4-latest` (kanal rilis yang disebut [dokumentasi penyedia](https://docs.ur.io/provider) sebagai yang paling stabil)
- **Platform:** linux/amd64, linux/arm64

### Variabel lingkungan { #environment-variables }

| Variabel | Label | Wajib | Rahasia | Deskripsi |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Ya | Tidak | Email akun URnetwork Anda (login ur.io) |
| `UR_PASSWORD` | Password (Kata sandi) | Ya | Ya | Kata sandi akun URnetwork Anda (tanpa spasi); digunakan oleh `auth-provide`, sesi tersimpan di volume |
