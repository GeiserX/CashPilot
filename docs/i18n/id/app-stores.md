---
source_hash: 0aca8b8904ef
---
# Toko aplikasi { #app-stores }

Anda dapat memasang CashPilotClub dari toko aplikasi beberapa sistem server rumahan.
Paket dengan worker lokal memasang dasbor (`drumsergio/cashpilot`) dan worker
(`drumsergio/cashpilot-worker`), yang menjalankan dan menghentikan kontainer
layanan. Template Unraid, aplikasi Umbrel, serta paket CasaOS dan Runtipi juga
memasang socket proxy Docker dari `docker-compose.yml`, sehingga worker-nya
tidak pernah memegang socket Docker mentah. Aplikasi TrueNAS, listing Cosmos, dan
paket di pull request toko aplikasi CasaOS yang masih terbuka tetap memasang socket
Docker langsung di worker.

Toko mana pun yang Anda pakai, simpan dasbor di LAN atau VPN Anda. Dasbor dapat memberi perintah
ke worker, dan worker mengendalikan Docker di host. Jika worker memegang
socket itu sendiri, itu setara dengan root di host.

## Sudah tersedia { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid memerlukan lisensi. Jika Anda belum punya, Anda bisa membelinya melalui [tautan referal](https://unraid.net/pricing?via=b4de8c) kami. Tautan referal: CashPilotClub bisa mendapat komisi tanpa biaya tambahan bagi Anda.

Cari **CashPilot** di tab Apps dan pasang tiga template:
`cashpilot` (dasbor), `cashpilot-socket-proxy`, dan `cashpilot-worker`.

1. Instal `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Ini satu-satunya kontainer yang memasang `/var/run/docker.sock`, hanya-baca, tidak punya jaringan, dan membawa kebijakan sockguard beserta digest-nya di dalam image.
2. Instal `cashpilot`, lalu `cashpilot-worker`. Atur `CASHPILOT_API_KEY` yang sama di keduanya. Worker dan proxy berbagi folder host `/var/run/cashpilot-docker`, tempat proxy menyajikan socket yang difilter dan menulis `policy.digest`.

Pada instalasi baru, secara bawaan worker memagari aplikasi penghasilnya dari LAN Anda (**LAN isolation** bernilai
`auto`). Setel **Settings**, **Docker**, **Preserve user defined networks** ke
**Yes**, atau aplikasi penghasil akan tetap mati setelah setiap reboot sampai worker
memindahkannya kembali.

Instalasi dari sebelum adanya proxy membuat worker-nya tetap memakai socket mentah, karena
Community Applications tidak pernah mengubah kontainer yang sudah terpasang. Untuk memindahkannya:

1. Hentikan `cashpilot-worker`.
2. Beri label pada apa yang dibuat oleh worker lama, agar worker tetap dapat mengelolanya di balik
   proxy. Perintah ini berjalan sekali dengan socket mentah lalu keluar:

   Contoh ini memakai worker 3.x untuk migrasi sebelum upgrade.
   Worker 4.0 juga menjalankan migrasi ini. Perintah `python -m app.owner_migrate`
   di dalamnya memanggil `cashpilot migrate-owners`.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Perintah ini menyimpan salinan setiap volume yang dipindahkannya sebagai `<volume>-pre-isolation`.
   Periksa bahwa perintah itu berhasil: `echo $?` tepat setelahnya harus mencetak `0`. Jika
   mencetak hal lain, baca output perintah itu, perbaiki penyebabnya, dan jalankan
   perintah yang sama lagi. Setiap langkah dicatat di folder `cashpilot-migrate`,
   sehingga menjalankannya ulang akan menyelesaikan apa yang dimulai oleh percobaan yang gagal. Jangan pasang
   proxy sampai perintah itu keluar dengan `0`.

   Lalu baca baris terakhir output-nya. *Migration complete* berarti
   worker dapat mengelola semuanya di balik proxy. *Migration done, with N
   thing(s) left as they were* berarti perintah itu menemukan sesuatu yang tidak dapat
   dipindahkannya, misalnya volume atau jaringan yang juga dipakai oleh kontainer yang tidak
   diterapkan oleh worker. Baris-baris di atasnya menyebutkan masing-masing dan perintah yang
   membebaskannya. Jalankan perintah-perintah itu dan migrasi lagi, sampai baris terakhir
   berbunyi *Migration complete*. Sesuatu yang Anda biarkan apa adanya tetap berjalan, tetapi
   worker tidak dapat mengelolanya di balik proxy.
3. Pasang `cashpilot-socket-proxy` seperti di atas.
4. Edit `cashpilot-worker`: hapus path **Docker Socket**, lalu tambahkan dari template saat ini path **Filtered socket**, `DOCKER_HOST`, dan parameter tambahan `--label cashpilot.deployed-by=worker`. Atau hapus kontainer dan instal ulang template dengan folder **Data** yang sama. Atur **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ke versi `X.Y.Z` yang sama dengan proxy. Atur **Repository** dasbor ke `drumsergio/cashpilot:X.Y.Z`.

Template di https://github.com/GeiserX/CashPilot/tree/main/unraid mematok dasbor, socket proxy, dan worker ke rilis yang tepat. Kontainer yang terinstal tetap memakai tag image yang tersimpan. Untuk upgrade:

1. Buat cadangan terlebih dahulu. Ikuti [Buat cadangan sebelum mengubah apa pun](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). Cadangan otomatis berada di disk yang sama dengan datanya, jadi tidak menggantikan cadangan ini. Di Unraid, kontainer dasbor bernama `cashpilot`: jika perintah pencadangan menyebut `cashpilot-ui`, tulis `cashpilot`. Jika suatu langkah memakai `docker compose stop`, hentikan kontainer di halaman **Docker** sebagai gantinya.
2. Hentikan `cashpilot-worker`.
3. Atur **Repository** dasbor (`drumsergio/cashpilot:X.Y.Z`) ke versi tujuan dan klik **Apply**.
4. Edit `cashpilot-socket-proxy`, atur **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) ke versi tujuan, lalu klik **Apply**. (Jika upgrade dari 3.x, kosongkan juga **Post Arguments** `serve --config /config/sockguard.yaml` dan hapus path `/config` **Policy** yang tidak dipakai lagi; lihat `UPGRADING.md`.)
5. Edit `cashpilot-worker`, atur **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ke versi yang sama, lalu klik **Apply**.
6. Jika Anda punya worker di host lain, pencadangan juga menghentikannya. Tingkatkan dan jalankan lagi: [Tingkatkan setiap worker dan proxy soketnya](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub ada di train **community** TrueNAS. Buka Apps, lalu Discover Apps,
dan cari **CashPilot**.

Definisi aplikasinya dikelola di
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) dan mengunci
digest image yang persis. Bot milik TrueNAS sendiri yang memindahkannya ke rilis baru, jadi versinya bisa
tertinggal beberapa rilis dari CashPilotClub terbaru.

Saat ini worker-nya memasang socket Docker secara langsung, tanpa socket proxy.
Katalog TrueNAS menolak proxy untuk satu aplikasi ini saja
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): mereka menginginkan satu desain socket proxy
untuk setiap aplikasi di katalog yang memakai socket Docker. Sampai itu ada,
pasang dengan Docker Compose jika Anda menginginkan proxy
([Memulai](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub ada di market ServApps Cosmos dengan nama **CashPilot**.
Listing-nya berada di repositori milik market itu sendiri, di
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
dan saat ini tertinggal dari cara instalasi kami yang lain:

- Listing itu menjalankan `drumsergio/cashpilot:latest` dan `drumsergio/cashpilot-worker:latest`,
  jadi sebuah instalasi mendapat build apa pun yang ditunjuk tag tersebut pada saat itu.
- Listing itu memasang `/var/run/docker.sock` langsung di worker, tanpa socket
  proxy. Di sana worker memegang root di host.

Pull request yang menambahkan socket proxy dan mengunci tag image sedang menunggu
tinjauan ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Sampai pull request itu digabungkan, pasang dengan Docker Compose
sebagai gantinya ([Memulai](getting-started.md)).

### Umbrel { #umbrel }

Tambahkan toko aplikasi komunitas GeiserX di umbrelOS: buka App Store, klik
menu **⋯**, pilih **Community App Stores**, dan tempelkan
https://github.com/GeiserX/umbrel-app-store

Lalu pasang CashPilotClub dari toko itu. Aplikasi ini memasang dasbor, socket proxy
Docker, dan worker bernama `umbrel`, sehingga Anda dapat menerapkan aplikasi penghasil di
Umbrel itu sendiri. Hanya proxy yang memasang socket Docker milik umbrelOS, hanya-baca, dan
aplikasi penghasil dipagari dari LAN Anda dan dari Umbrel. Umbrel memperbarui
worker bersama aplikasinya. Worker di mesin lain dapat bergabung dari
halaman Armada.

Saat pertama membukanya, gunakan kata sandi yang ditampilkan Umbrel sebagai token penyiapan
CashPilotClub. Lalu pilih kata sandi pemilik CashPilotClub Anda sendiri.

Sebelum Anda mencopot aplikasi ini, hapus setiap aplikasi penghasil dari dasbor.
umbrelOS mencopot aplikasi tanpa langkah yang dapat menghapus aplikasi penghasil, sehingga
semuanya akan terus berjalan tanpa worker yang menjaga pagarnya tetap terpasang.
[Menghapus CashPilotClub sepenuhnya](uninstall.md#umbrel) menghapus yang masih tersisa.

## Menunggu tinjauan { #waiting-for-review }

### CasaOS { #casaos }

Pull request ke toko aplikasi CasaOS sudah dibuka:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Sampai pull request itu digabungkan, pasang sebagai aplikasi kustom: di CasaOS pilih App Store,
lalu Custom Install, lalu Import, dan tempelkan isi
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Gunakan CasaOS 0.4.5 atau yang lebih baru.

File itu mengunci dasbor, socket proxy, dan worker ke satu rilis persis yang
sama. Jaga agar ketiga tag tetap sama. Image proxy sudah memuat kebijakan
untuk worker tersebut.

## Sudah disiapkan, belum diajukan { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Paketnya sudah siap di
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
tetapi belum ada di toko aplikasi Runtipi. Untuk memakainya sekarang, tambahkan toko aplikasi
GeiserX di Runtipi, di bawah **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Aplikasi CashPilotClub di sana memasang socket proxy yang sama. Aplikasi itu mempertahankan nama layanan
dan folder data dari versi-versi lamanya, sehingga pembaruan menggantikannya di tempat.

## Sistem lain { #other-systems }

Untuk sistem lain apa pun, gunakan `docker-compose.yml` dari repositori, seperti di
[Memulai](getting-started.md).
