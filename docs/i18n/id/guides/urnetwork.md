---
source_hash: 42c60b5d878d
---
# URnetwork { #urnetwork }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

## Deskripsi { #description }

URnetwork adalah jaringan VPN terdesentralisasi dan berbagi bandwidth. Anda memperoleh penghasilan dengan menyediakan bandwidth sebagai penyedia komunitas. Kontainer penyedia mengautentikasi dirinya dengan email dan kata sandi akun Anda (subperintah `auth-provide` pada biner), menyimpan JWT sesi di volume `urnetwork-data`, dan mulai menyediakan bandwidth tanpa perlu mengekstrak token secara manual.

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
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
| Platform yang didukung | Docker, Windows, Macos, Linux, Android |

## Petunjuk penyiapan { #setup-instructions }

### 1. Buat akun { #1-create-an-account }

Daftar di [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

### 2. Dapatkan kredensial Anda { #2-get-your-credentials }

Penyedia login dengan email dan kata sandi akun URnetwork Anda. Belum punya akun? Daftar melalui [URnetwork](https://ur.io/c?bonus=1Q3G19). Jika Anda membuat akun dengan login Google atau Apple, tetapkan kata sandi pada akun itu terlebih dahulu: penyedia headless tidak memiliki browser untuk menjalankan alur SSO.

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilotclub }

Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **URnetwork**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Masukkan email dan kata sandi Anda, lalu klik **Deploy URnetwork** (Terapkan URnetwork). Penyedia mengautentikasi pada start pertama (`Jwt written to /root/.urnetwork/jwt` dalam lognya), menyimpan sesi di volume `urnetwork-data`, dan mulai menyediakan bandwidth.

### 4. Menerima pembayaran { #4-get-paid }

URnetwork membayar penyedia dalam SN25α, token Bittensor subnet 25. Kredit Settlement v2 terakumulasi tanpa kedaluwarsa.

1. Login ke akun URnetwork Anda dan buka **Earnings** (Penghasilan). Portal langganan menangani pembayaran langganan.
2. Tautkan coldkey Bittensor Anda dan berikan persetujuan pembayaran.
3. Tunggu pembayaran otomatis atau gunakan **Claim now** (Klaim sekarang) saat halaman menunjukkan bahwa Anda memenuhi syarat. URnetwork menanggung biaya jaringan untuk kedua pilihan.

Untuk mengklaim secara langsung, gunakan kunci gas EVM yang telah diisi TAO. SN25α masuk ke coldkey Anda. [API settlement URnetwork](https://ur.io/docs/api/other)

> **Pernah menerapkan URnetwork tetapi tidak pernah menghasilkan apa pun?** Rilis CashPilotClub sebelum perbaikan ini meminta variabel `UR_AUTH_TOKEN` yang tidak pernah dibaca oleh biner penyedia, sehingga kontainer hanya berjalan tanpa autentikasi (issue #344). Perbarui CashPilotClub, lalu **Deploy** (Terapkan) URnetwork lagi dari katalog dengan email dan kata sandi Anda.

## Aplikasi Android { #android-app }

Aplikasi Android URnetwork awalnya berjalan sebagai klien VPN dengan **Provide mode** (Mode penyediaan) disetel ke **Never** (Tidak pernah). Memasang aplikasi dan login saja tidak membagikan apa pun dan tidak menghasilkan apa pun sampai Anda mengaktifkan penyediaan:

1. Buka **Account > Settings > Provide mode** (Akun > Pengaturan > Mode penyediaan) dan pilih **Always** (Selalu). (**Auto** (Otomatis) berbagi secara publik hanya selama VPN Anda sendiri terhubung; **Network** (Jaringan) hanya berbagi dengan perangkat Anda sendiri.) Tepat di bawahnya, biarkan **Allow providing on cellular network** (Izinkan penyediaan di jaringan seluler) nonaktif kecuali Anda ingin menggunakan data seluler.
2. Di **Settings > General** (Pengaturan > Umum), aktifkan **Ignore battery optimizations** (Abaikan pengoptimalan baterai) agar Android tidak menghentikan berbagi di latar belakang.
3. Buka **Earnings** (Penghasilan) dan tautkan dompet Bittensor agar pembayaran dapat dikirim.

Mengaktifkan Provide mode (Mode penyediaan) akan merutekan lalu lintas orang lain melalui koneksi Anda.

## Konfigurasi Docker { #docker-configuration }

- **Image:** `bringyour/community-provider:g4-latest` (kanal rilis yang disebut [dokumentasi penyedia](https://docs.ur.io/provider) sebagai yang paling stabil)
- **Platform:** linux/amd64, linux/arm64

### Variabel lingkungan { #environment-variables }

| Variabel | Label | Wajib | Rahasia | Deskripsi |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Ya | Tidak | Email akun URnetwork Anda |
| `UR_PASSWORD` | Password (Kata sandi) | Ya | Ya | Kata sandi akun URnetwork Anda (tanpa spasi); digunakan oleh `auth-provide`, sesi tersimpan di volume |
