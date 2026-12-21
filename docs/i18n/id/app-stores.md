---
source_hash: 66d4fbfd102f
---
# Toko aplikasi { #app-stores }

Anda dapat memasang CashPilotClub dari toko aplikasi beberapa sistem server rumahan.
Paket dengan worker lokal memasang dasbor (`drumsergio/cashpilot`) dan worker
(`drumsergio/cashpilot-worker`), yang menjalankan dan menghentikan kontainer
layanan. Template Unraid serta paket CasaOS dan Runtipi juga
memasang socket proxy Docker dari `docker-compose.yml`, sehingga worker-nya
tidak pernah memegang socket Docker mentah. Aplikasi TrueNAS dan
paket di pull request toko aplikasi CasaOS yang masih terbuka tetap memasang socket
Docker langsung di worker.

Toko mana pun yang Anda pakai, simpan dasbor di LAN atau VPN Anda. Dasbor dapat memberi perintah
ke worker, dan worker mengendalikan Docker di host. Jika worker memegang
socket itu sendiri, itu setara dengan root di host.

## Sudah tersedia { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid memerlukan lisensi. Jika Anda belum punya, Anda bisa membelinya melalui [tautan referal](https://unraid.net/pricing?via=b4de8c) kami. Tautan referal: CashPilotClub mendapat 10% dari harga lisensi, tanpa biaya tambahan bagi Anda.

Cari **CashPilotClub** di tab Apps dan pasang tiga template:
`cashpilot` (dasbor), `cashpilot-socket-proxy`, dan `cashpilot-worker`.

1. Instal `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Ini satu-satunya kontainer yang memasang `/var/run/docker.sock`, hanya-baca, tidak punya jaringan, dan membawa kebijakan sockguard beserta digest-nya di dalam image.
2. Instal `cashpilot`, lalu `cashpilot-worker`. Atur `CASHPILOT_API_KEY` yang sama di keduanya. Worker dan proxy berbagi folder host `/var/run/cashpilot-docker`, tempat proxy menyajikan socket yang difilter dan menulis `policy.digest`.

Secara bawaan, worker memagari aplikasi penghasilnya dari LAN Anda (**LAN isolation** bernilai
`auto`). Setel **Settings**, **Docker**, **Preserve user defined networks** ke
**Yes**, atau aplikasi penghasil akan tetap mati setelah setiap reboot sampai worker
memindahkannya kembali.

Instalasi dari sebelum adanya proxy membuat worker-nya tetap memakai socket mentah, karena
Community Applications tidak pernah mengubah kontainer yang sudah terpasang. Untuk memindahkannya:

1. Hentikan `cashpilot-worker`.
2. Beri label pada apa yang dibuat oleh worker lama, agar worker tetap dapat mengelolanya di balik
   proxy. Perintah ini berjalan sekali dengan socket mentah lalu keluar:

   Langkah ini menjalankan migrator 3.x, jadi memakai tag worker `3` (rilis 3.x terbaru). Image worker 4.x tidak memuatnya.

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

1. Hentikan `cashpilot-worker`.
2. Edit `cashpilot-socket-proxy`, atur **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) ke versi tujuan, lalu klik **Apply**. Jika upgrade dari 3.x, kosongkan juga **Post Arguments** (`serve --config /config/sockguard.yaml`) dan hapus path `/config` **Policy** yang tidak dipakai lagi. Langkahnya ada di UPGRADING.md: https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. Edit `cashpilot-worker`, atur **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ke versi yang sama, lalu klik **Apply**.
4. Atur **Repository** dasbor (`drumsergio/cashpilot:X.Y.Z`) ke versi yang sama dan klik **Apply**.

### TrueNAS SCALE { #truenas-scale }

CashPilotClub ada di train **community** TrueNAS. Buka Apps, lalu Discover Apps,
dan cari **CashPilotClub**.

Definisi aplikasinya dikelola di
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot dan mengunci
digest image yang persis. Bot milik TrueNAS sendiri yang memindahkannya ke rilis baru, jadi versinya bisa
tertinggal beberapa rilis dari CashPilotClub terbaru.

## Menunggu tinjauan { #waiting-for-review }

### CasaOS { #casaos }

Pull request ke toko aplikasi CasaOS sudah dibuka:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Sampai pull request itu digabungkan, pasang sebagai aplikasi kustom: di CasaOS pilih App Store,
lalu Custom Install, lalu Import, dan tempelkan isi
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Diperlukan CasaOS 0.4.5 atau yang lebih baru: sejak rilis itu pengelola aplikasinya dibangun di atas
Docker Compose 2.23, yang membaca kebijakan socket proxy dari file tersebut.
Versi yang lebih lama membuangnya, dan worker lalu tidak dapat menjangkau Docker.

File itu mengunci satu rilis yang persis. Sebelum Anda mengimpornya, setel kedua tag image
(`drumsergio/cashpilot` dan `drumsergio/cashpilot-worker`) ke rilis
terbaru dari https://github.com/GeiserX/CashPilot/releases. Kebijakan proxy
di file itu mengikuti `main`; jika halaman status worker mengatakan kebijakannya
sudah usang, impor file itu lagi.

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

Paket CashPilotClub untuk Umbrel memasang dasbor melalui gateway aplikasi Umbrel. Saat pertama membukanya, gunakan kata sandi yang ditampilkan Umbrel sebagai token penyiapan CashPilotClub. Pilih kata sandi pemilik CashPilotClub Anda sendiri. Untuk menjalankan layanan, hubungkan worker pada mesin Linux terpisah atau mesin virtual dari halaman Armada.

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
