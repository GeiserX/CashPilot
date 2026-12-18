---
source_hash: 07950ab5fb39
---
# Toko aplikasi { #app-stores }

Anda dapat memasang CashPilot dari toko aplikasi beberapa sistem server rumahan.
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

Cari **CashPilot** di tab Apps dan pasang tiga template:
`cashpilot` (dasbor), `cashpilot-socket-proxy`, dan `cashpilot-worker`.

Biarkan folder **Policy** milik proxy pada nilai bawaannya,
`/mnt/user/appdata/cashpilot-socket-proxy`. Perintah di bawah, ikhtisar
template, dan langkah pembaruan worker semuanya memakai folder itu. Di folder lain,
proxy tidak menemukan kebijakan dan tidak menyajikan socket.

1. Tulis kebijakan proxy dari terminal Unraid. Perintahnya ada di ikhtisar
   template `cashpilot-socket-proxy`. Perintah itu menulis
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` dari
   image worker dan mencetak sidik jari (fingerprint) kebijakan. Jika perintah itu gagal,
   berhenti di sini. Setelah perintah itu berhasil, pindahkan file ke tempatnya.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. Pasang `cashpilot-socket-proxy`. Ini satu-satunya kontainer yang memasang
   `/var/run/docker.sock`, secara hanya-baca, dan kontainer ini tidak memiliki jaringan.
3. Pasang `cashpilot`, lalu `cashpilot-worker`. Setel
   `CASHPILOT_API_KEY` yang sama pada keduanya, dan masukkan sidik jari itu ke
   **Proxy policy fingerprint** milik worker. Worker dan proxy berbagi folder host
   `/var/run/cashpilot-docker`, tempat proxy menyajikan socket
   yang difilter.

Secara bawaan, worker memagari aplikasi penghasilnya dari LAN Anda (**LAN isolation** bernilai
`auto`). Setel **Settings**, **Docker**, **Preserve user defined networks** ke
**Yes**, atau aplikasi penghasil akan tetap mati setelah setiap reboot sampai worker
memindahkannya kembali.

Instalasi dari sebelum adanya proxy membuat worker-nya tetap memakai socket mentah, karena
Community Applications tidak pernah mengubah kontainer yang sudah terpasang. Untuk memindahkannya:

1. Hentikan `cashpilot-worker`.
2. Beri label pada apa yang dibuat oleh worker lama, agar worker tetap dapat mengelolanya di balik
   proxy. Perintah ini berjalan sekali dengan socket mentah lalu keluar:

   Ganti `X.Y.Z` dengan versi yang tercantum pada templat worker saat ini.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. Edit `cashpilot-worker`: hapus path **Docker Socket**, lalu tambahkan path
   **Filtered socket**, `DOCKER_HOST`, sidik jari, dan parameter tambahan
   `--label cashpilot.deployed-by=worker` dari template
   saat ini. Atau hapus kontainernya dan pasang template itu lagi dengan
   folder **Data** yang sama.
   Atur **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ke versi `X.Y.Z` yang digunakan untuk kebijakan.
   Atur **Repository** dasbor ke `drumsergio/cashpilot:X.Y.Z`.

Templat di https://github.com/GeiserX/CashPilot/tree/main/unraid mengunci dasbor dan worker ke versi rilis tertentu. Kontainer yang telah dipasang mempertahankan tag image-nya. Untuk memperbarui, hentikan worker terlebih dahulu dan ambil perintah kebijakan untuk versi target dari templat proxy saat ini.

1. Jalankan perintah kebijakan lagi. Perintah itu menghapus kandidat dari percobaan sebelumnya
   sebelum menulis yang baru. Jika perintah itu gagal, berhenti di sini.
2. Bandingkan kedua file dan baca apa yang berubah:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Setelah meninjau diff, jalankan perintah ini secara terpisah untuk memindahkan file baru
   ke tempatnya.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   Setelah mengaktifkan kebijakan, mulai ulang `cashpilot-socket-proxy`. Dalam satu kali pengeditan worker, atur **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ke versi target dan **Proxy policy fingerprint** ke sidik jari baru. Atur **Repository** (`drumsergio/cashpilot:X.Y.Z`) dasbor ke versi yang sama.

### TrueNAS SCALE { #truenas-scale }

CashPilot ada di train **community** TrueNAS. Buka Apps, lalu Discover Apps,
dan cari **CashPilot**.

Definisi aplikasinya dikelola di
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot dan mengunci
digest image yang persis. Bot milik TrueNAS sendiri yang memindahkannya ke rilis baru, jadi versinya bisa
tertinggal beberapa rilis dari CashPilot terbaru.

### Umbrel { #umbrel }

Tambahkan toko aplikasi komunitas GeiserX di umbrelOS: buka App Store, klik
menu **⋯**, pilih **Community App Stores**, lalu tempelkan
https://github.com/GeiserX/umbrel-app-store

Lalu pasang CashPilot dari toko itu. Paket ini hanya memasang dasbor,
melalui gateway aplikasi Umbrel. Saat pertama membukanya, gunakan kata sandi yang
ditampilkan Umbrel sebagai token penyiapan CashPilot. Lalu pilih kata sandi
pemilik CashPilot Anda sendiri. Untuk menjalankan aplikasi penghasil, hubungkan worker pada mesin Linux terpisah
atau mesin virtual dari halaman Armada.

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

## Sudah disiapkan, belum diajukan { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Paketnya sudah siap di
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
tetapi belum ada di toko aplikasi Runtipi. Untuk memakainya sekarang, tambahkan toko aplikasi
GeiserX di Runtipi, di bawah **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

Aplikasi CashPilot di sana memasang socket proxy yang sama. Aplikasi itu mempertahankan nama layanan
dan folder data dari versi-versi lamanya, sehingga pembaruan menggantikannya di tempat.

## Sistem lain { #other-systems }

Untuk sistem lain apa pun, gunakan `docker-compose.yml` dari repositori, seperti di
[Memulai](getting-started.md).
