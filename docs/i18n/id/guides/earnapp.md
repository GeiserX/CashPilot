---
source_hash: ef8f60532293
---
# EarnApp { #earnapp }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

!!! danger "EarnApp melarang cara CashPilotClub menjalankannya: baca ini terlebih dahulu"

    Pusat bantuan EarnApp menyatakan: **"Installing EarnApp on Virtual Machines
    (VMs), Docker containers, or hosting services is strictly prohibited."** (Memasang EarnApp di mesin virtual
    (VM), kontainer Docker, atau layanan hosting sangat dilarang.) Ketentuan itu
    menyebut **server pribadi atau rumahan** dan **"any device used for business or
    monetization purposes"** (perangkat apa pun yang digunakan untuk tujuan bisnis atau
    monetisasi) sebagai lingkungan yang dilarang, dan menyatakan bahwa hukumannya adalah
    **akun Anda dihentikan tanpa pemberitahuan sebelumnya** serta setiap **pembayaran
    yang tertunda dibatalkan**.

    CashPilotClub menerapkan setiap layanan sebagai kontainer Docker, biasanya di
    server rumah. **Menerapkan EarnApp melalui CashPilotClub berarti Anda menerima
    risiko itu dengan sadar.** Panduan ini dipertahankan agar keputusan diambil dengan
    informasi yang jelas, bukan agar risikonya tersembunyi di balik tautan pendaftaran.

    EarnApp memang mendukung desktop, laptop, ponsel, dan Raspberry Pi biasa melalui
    pemasangnya sendiri. Jika Anda ingin memperoleh penghasilan dengannya, itulah cara
    yang tidak membahayakan akun dan saldo Anda, dan CashPilotClub tidak dapat mengelolanya.

## Deskripsi { #description }

EarnApp dari Bright Data memungkinkan Anda menjual bandwidth yang tidak terpakai untuk memperoleh penghasilan pasif. Bright Data adalah jaringan proxy terbesar di dunia, yang mendukung pengumpulan data untuk perusahaan-perusahaan Fortune 500.

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
| Pembayaran minimum | $10 |
| Frekuensi pembayaran | Atas permintaan (auto-redeem tersedia: PayPal min. $10, Wise min. $10, Amazon min. $50) |
| Metode pembayaran | PayPal, Kartu hadiah Amazon, Wise |

> Sangat bergantung pada lokasi. IP di AS/EU menghasilkan paling banyak. Penghasilan meningkat seiring bandwidth yang digunakan.

## Menarik uang { #cashing-out }

Aktifkan auto-redeem sekali dan EarnApp akan membayar secara otomatis setiap kali saldo mencapai minimum metode tersebut: PayPal $10, Wise $10, Amazon $50. Pembayaran PayPal datang dari Bright Data Ltd. Pada Oktober 2026, satu pembayaran PayPal tiba dengan jumlah sekitar 2% di bawah saldo yang ditukar.

## Persyaratan { #requirements }

| Persyaratan | Nilai |
|-------------|-------|
| IP residensial | Ya |
| Perangkat per akun | 15 |
| Bandwidth minimum | Tidak ada |
| GPU diperlukan | Tidak |
| Penyimpanan minimum | Tidak ada |
| Platform yang didukung | Docker, Windows, Macos, Linux, Android |

## Petunjuk penyiapan { #setup-instructions }

### 1. Buat akun { #1-create-an-account }

Daftar di [EarnApp](https://earnapp.com/i/TSMD9wSm).

<small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

### 2. Buat UUID node { #2-make-a-node-uuid }

Setiap perangkat memerlukan UUID-nya sendiri: `sdk-node-` diikuti 32 karakter heksadesimal huruf kecil. Buat satu dengan:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Gunakan UUID baru pada setiap mesin. Dua kontainer dengan UUID yang sama dihitung sebagai satu perangkat.

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilotclub }

Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **EarnApp**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Tempel UUID ke **Node UUID**, lalu klik **Deploy EarnApp** (Terapkan EarnApp).

### 4. Tautkan perangkat ke akun Anda { #4-link-the-device-to-your-account }

Langkah ini mudah terlewat, dan Anda kehilangan uang jika melewatkannya. Node yang tidak pernah ditautkan
tetap berjalan dan membawa lalu lintas, tetapi EarnApp mencatat penghasilannya untuk perangkat, bukan untuk
Anda. Saldo Anda tidak bergerak, sehingga seolah-olah node itu tidak menghasilkan apa pun.

Setelah Anda melakukan deploy, CashPilotClub menampilkan tautan perangkat di hasil deploy.
Anda juga dapat menemukannya di log kontainer (`docker logs cashpilot-earnapp`).
Salinan yang berjalan lewat proxy punya UUID sendiri dan berjalan sebagai `cashpilot-earnapp-p<proxy id>`, jadi
tautannya ada di log kontainer itu (`docker logs cashpilot-earnapp-p<proxy id>`).
Docker menyimpan setiap log sejak kontainer dimulai, jadi tautan itu masih ada
setelah hasil deploy hilang.
Buka tautan itu sekali untuk setiap perangkat saat masih login ke EarnApp. Halaman itu seharusnya
menampilkan "Device successfully linked" (Perangkat berhasil ditautkan).

Untuk memeriksa, buka **Passive income** (Penghasilan pasif) di dasbor EarnApp. Setiap perangkat yang Anda jalankan seharusnya ada dalam
daftar. Jika satu perangkat tidak ada, perangkat itu belum ditautkan. Menautkannya belakangan tidak masalah: penghasilan yang diperoleh
selama belum ditautkan masuk ke saldo Anda saat Anda menautkannya. Salah satu node kami sendiri berjalan tanpa ditautkan selama
95 hari, dan menautkannya menambahkan seluruh penghasilan selama periode itu sekaligus.

Tautkan lagi setiap kali Anda menerapkan ulang dengan UUID baru. Penerapan ulang yang mempertahankan UUID tidak memerlukan tindakan apa pun.

## Konfigurasi Docker { #docker-configuration }

- **Image:** `drumsergio/cashpilot-earnapp:1.665.73-r5`, image milik CashPilotClub sendiri
- **Platform:** linux/amd64, linux/arm64, linux/arm/v7

Image ini tidak berisi kode Bright Data. Pada start pertama, image mengunduh build EarnApp yang dikunci
dari CDN Bright Data, memeriksa sha256-nya dan menyimpannya di volume `earnapp-data`, sehingga
start pertama memerlukan CDN itu dapat dijangkau. `EARNAPP_UUID` harus berupa `sdk-node-` diikuti 32
karakter heksadesimal huruf kecil, seperti yang dicetak oleh `earnapp showid`. Jika `earnapp run` keluar,
image menjalankannya kembali di dalam kontainer yang sama dan menyatakan hal itu di log: kontainer itu sendiri
tetap berjalan. EarnApp tidak pernah mengembalikan memori dan penggunaannya bertambah seiring lalu lintas, jadi image juga
me-restart `earnapp run` setelah proses itu menggunakan tiga perempat batas memori kontainer: 192 MB
di bawah batas 256 MB yang ditetapkan CashPilotClub. Perangkat yang dipindahkan dari `fazalfarhan01/earnapp:lite` mempertahankan
UUID dan volumenya.

Ada satu pengecualian untuk penguncian build: CDN Bright Data hanya menyimpan build yang disediakan pemasangnya saat ini.
Jika build yang dikunci sudah tidak ada dan volume tidak menyimpan salinan cache, image menjalankan build yang
disebut pemasang sebagai gantinya, hanya diperiksa terhadap file `.sha256` milik CDN itu sendiri yang tidak ditandatangani, dan mencatat
tindakan itu pada setiap start. Salinan cache dari build yang dikunci diperiksa terhadap penguncian itu pada setiap start. Lihat bagian Upgrades di
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md

Jika Anda memerlukan image lain, masukkan image itu di kotak **Advanced** (Lanjutan) pada formulir penerapan. Untuk `venatum/earnapp`,
hanya tag `lite` yang berfungsi: `venatum/earnapp` (`latest`) dan `venatum/earnapp:debian` menjalankan
systemd dan memerlukan kontainer privileged, sehingga CashPilotClub menolaknya, seperti halnya menolak setiap image
yang menjalankan sistem init.

### Variabel lingkungan { #environment-variables }

| Variabel | Label | Wajib | Rahasia | Deskripsi |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Ya | Tidak | ID node EarnApp Anda: sdk-node- diikuti 32 karakter heksadesimal huruf kecil, seperti yang dicetak oleh 'earnapp showid' |
