---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Kategori:** Berbagi bandwidth | **Status:** Aktif
>
> **Situs web:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

## Deskripsi { #description }

MystNodes (Mysterium Network) adalah jaringan VPN dan proxy terdesentralisasi yang dibangun dengan teknologi blockchain. Anda memperoleh token MYST dengan menjalankan node yang menyediakan layanan VPN, proxy, dan data scraping kepada pengguna. Memerlukan kapabilitas NET_ADMIN, SETUID dan SETGID serta perangkat TUN, yang digunakannya di dalam namespace jaringannya sendiri pada bridge aplikasi penghasil berpagar. Dilengkapi UI web bawaan untuk pengelolaan node. Berfungsi pada koneksi residensial maupun VPS, tetapi bonus referal hanya dibayarkan untuk node pada IP residensial.

## Perkiraan penghasilan { #earning-estimates }

| Metrik | Nilai |
|--------|-------|
| Kisaran bulanan | $0 - $10 (perkiraan) |
| Per | perangkat |
| Pembayaran minimum | 5 MYST |
| Frekuensi pembayaran | Settlement on-chain otomatis setiap kali node memiliki 5 MYST yang belum di-settle |
| Metode pembayaran | Kripto |

> Penghasilan dalam token MYST. IP residensial menghasilkan jauh lebih banyak. WebUI node tersedia di port 4449 untuk pengelolaan, hanya dipublikasikan pada mesin tempatnya berjalan (127.0.0.1); dari mesin lain, buka terowongan SSH terlebih dahulu (`ssh -L 4449:127.0.0.1:4449 <host>`, lalu buka `http://127.0.0.1:4449`), atau pasang reverse proxy di depannya (lihat **Alamat WebUI** di bawah). VPS diterima. Penting: setelah dijalankan pertama kali, tetapkan dompet penerima (settlement) Anda melalui WebUI atau CLI node agar cocok dengan akun mystnodes.com Anda -- ini menautkan penghasilan on-chain ke dasbor cloud Anda.

> **Satu node per IP publik.** Mysterium secara ketat memberlakukan satu node aktif per alamat IP publik. Node tambahan pada IP yang sama tampak offline dan tidak menghasilkan apa pun. Jangan menjalankannya di ponsel jika node Docker sudah berjalan pada jaringan yang sama. Gunakan IP publik terpisah (mis. dual WAN, lokasi berbeda) untuk node tambahan. Fleet memperingatkan sebelum node kedua diterapkan di balik alamat yang sudah memiliki satu node.

> **Penerusan port disarankan.** Teruskan rentang UDP node untuk memaksimalkan penghasilan; lihat **Penerusan port** di bawah. Tanpa itu, banyak sesi VPN dan proxy gagal terhubung, yang mengurangi penghasilan. Node berjalan pada bridge berpagar CashPilotClub, atau pada jaringan Anda sendiri (`CASHPILOT_CONTAINER_NETWORK`), yang aturan firewall-nya harus Anda sediakan (lihat [Isolasi](../isolation.md)), dengan kapabilitas `NET_ADMIN`, `SETUID` dan `SETGID`.

## Menarik uang { #cashing-out }

Tidak ada tombol untuk ditekan. Setiap node melakukan settlement di Polygon secara otomatis setelah memiliki 5 MYST yang belum di-settle, dan sekitar 21% habis untuk biaya (biaya Hermes 20% ditambah sedikit biaya transaksi), sehingga sekitar 3,9 MYST masuk ke dompet penerima per settlement. TequilAPI setiap node mencantumkan settlement-nya di /transactor/settle/history. Angka "total earnings" di MystNodes hanya mencakup 30 hari terakhir; angka itu bukan saldo maupun total sepanjang waktu. Bonus MYST dari program rewards MystNodes tidak di-settle secara otomatis: klaim bonus itu di halaman Rewards, dalam waktu 30 hari sejak distribusi menurut pusat bantuan MystNodes.

## Persyaratan { #requirements }

| Persyaratan | Nilai |
|-------------|-------|
| IP residensial | Tidak |
| Bandwidth minimum | Tidak ada |
| GPU diperlukan | Tidak |
| Penyimpanan minimum | Tidak ada |
| Platform yang didukung | Docker, Windows, Macos, Linux, Android, Ekstensi browser |

## Petunjuk penyiapan { #setup-instructions }

### 1. Buat akun { #1-create-an-account }

Daftar di [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE).

<small>Tautan referal: pengelola CashPilotClub mungkin mendapat komisi darinya.</small>

### 2. Dapatkan kredensial Anda { #2-get-your-credentials }

Node itu sendiri tidak memerlukan kredensial, dan kedua pengaturannya memiliki nilai bawaan. CashPilotClub login ke MystNodes dengan email dan kata sandi akun Anda di **Settings → Earnings collection**; angka saldo dan lifetime berasal dari node itu sendiri, yang dibaca oleh worker.

### 3. Terapkan dengan CashPilotClub { #3-deploy-with-cashpilot }

Di UI web CashPilotClub, buka **Catalog** (Katalog) dan klik **Add** (Tambah) pada baris **MystNodes**, atau klik **+ Add service** (+ Tambah layanan) di bilah atas dan pilih layanan itu di sana. Kedua kolom memiliki nilai bawaan yang berfungsi, jadi Anda dapat langsung mengeklik **Deploy MystNodes** (Terapkan MystNodes).

## Konfigurasi Docker { #docker-configuration }

- **Image:** `mysteriumnetwork/myst`
- **Platform:** linux/amd64, linux/arm64, linux/arm/v7

### Variabel lingkungan { #environment-variables }

| Variabel | Bawaan | Fungsi |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | Alamat host tempat WebUI node (port 4449) dipublikasikan. Dipisahkan koma, tanpa spasi. |
| `UDP_PORTS` | `23000:23029` | Port UDP yang digunakan node untuk sesi, sebagai `start:end`. Teruskan rentang yang sama. Jaga agar berada di bawah 32768 (lihat *Penerusan port*). Untuk kembali ke bawaan setelah mengubahnya, hapus layanan dari mesin itu (volume datanya tetap ada) dan terapkan lagi. |

### Penerusan port { #port-forwarding }

Setiap sesi pertama-tama mencoba menjangkau node secara langsung pada rentang UDP-nya, dan
beralih ke hole punching jika tidak berhasil, metode yang sering kali tidak berhasil digunakan banyak pembeli. Node hanya menggunakan
rentang dalam `UDP_PORTS` (bawaan `23000:23029`), jadi teruskan tepat rentang
itu. Buat satu aturan di router Anda:

| Kolom | Nilai |
|---|---|
| Protokol | UDP |
| Port eksternal | 23000-23029 (`UDP_PORTS` Anda) |
| Port internal | sama, 23000-23029 |
| IP internal | Alamat LAN mesin yang menjalankan node |

Sebelum memilih rentang, baca
[Memilih rentang port UDP](../mysterium-fence.md#choosing-the-udp-port-range):
satu port di dalamnya yang digunakan program lain akan mencegah node berjalan, dan
rentang di dalam rentang port efemeral Linux dapat diambil secara acak. Memindahkan
node yang diterapkan dengan versi sampai 2.0.6? Ikuti
[Memindahkan node Mysterium Anda ke balik pagar](../mysterium-fence.md).

Beri mesin itu alamat LAN tetap (reservasi DHCP), atau aturan akan mengarah
ke host yang salah setelah lease berubah. UPnP tidak berfungsi: node berada di balik
pagar LAN, yang memutus akses ke router, sehingga node tidak dapat meminta router melakukan
penerusan. Teruskan rentang itu secara manual. DMZ adalah pilihan terakhir. DMZ router mengirim
semua lalu lintas masuk yang tersisa ke host node, yang dapat mengekspos layanan lain
pada mesin itu ke internet. Gunakan DMZ hanya pada host khusus tanpa layanan lain
yang mendengarkan, atau dengan firewall host yang memblokir lalu lintas masuk di luar
rentang UDP node.

Node berjalan pada bridge berpagar CashPilotClub, dan worker memublikasikan rentang itu
1:1 pada mesin (`23000/udp` ke `23000/udp`, dan seterusnya), sehingga penerusan pada
router sama seperti ketika node berbagi jaringan host.

Jaga agar rentangnya berada di bawah 32768. Port 32768 sampai 60999 adalah rentang efemeral Linux: program apa pun pada mesin (pencarian DNS, klien game, browser) dapat memegang salah satunya untuk sesaat. Pada jaringan host, node hanya melewati port yang terpakai, tetapi Docker memublikasikan rentang itu secara keseluruhan, sehingga satu port yang terpakai menggagalkan start node. Worker kemudian mengembalikan node sebelumnya dan menyebutkan port mana yang terpakai.

Setiap sesi menggunakan sekitar dua port, jadi 30 port bawaan dapat membawa sekitar 15
sesi sekaligus, lebih banyak daripada yang didapatkan node rumahan. Rentang 20 sampai 30 port sudah
cukup. Rentang yang lebih luas membutuhkan lebih banyak sumber daya dan tidak memperbaiki apa pun. Dengan
userland proxy bawaan Docker, setiap port yang dipublikasikan memerlukan sekitar 2,5 MB memori (Docker
menjalankan dua proses proxy kecil per port; 101 port terukur menggunakan sekitar 250 MB);
dengan `"userland-proxy": false` tidak ada proses semacam itu. Apa pun pilihannya,
start dan penghapusan node membutuhkan waktu lebih lama dengan setiap port: 101 port memerlukan 3,7 detik untuk
start dan 7,1 detik untuk dihapus, 300 port memerlukan 11,7 detik dan 19,2 detik, 1.000 port memerlukan 51 detik dan
84 detik. CashPilotClub menerima rentang paling banyak 300 port. Node yang sudah berjalan
dengan rentang lebih luas tetap berjalan, tetapi penerapan ulangnya ditolak sampai
rentangnya dipersempit. Node yang semua sesinya gagal tidak kekurangan port; lihat
[Router yang menulis ulang port sumber UDP](#routers-that-rewrite-udp-source-ports).
Nilai bawaannya adalah `56000:56100` sampai versi
2.0.6 dan `56000:56029` pada 2.0.7 dan 2.1.0, keduanya di dalam rentang efemeral. Node mempertahankan
rentang yang tercatat saat diterapkan ulang, kecuali jika rentang itu lebih luas daripada
300 port. Untuk memindahkannya, setel `UDP_PORTS` ke
rentang kosong di bawah 32768 selain bawaan, seperti `23100:23129`, ubah
penerusan router agar cocok, dan terapkan ulang. Nilai yang sama dengan bawaan dibaca
sebagai kolom yang tidak diubah, sehingga rentang yang tercatat akan tetap digunakan. Untuk menggunakan
bawaan itu sendiri, hapus layanan dari mesin tersebut (volume datanya tetap ada)
dan terapkan lagi.

Atau pertahankan rentang yang tercatat dan reservasikan di host, agar kernel berhenti
membagikan port-portnya kepada program lain, lalu terapkan ulang tanpa mengubah
router. Untuk
`56000:56100`, pada mesin yang menjalankan node, pertama baca
`sysctl net.ipv4.ip_local_reserved_ports`: jika sudah mencantumkan rentang, tambahkan
`56000-56100` ke dalamnya, dipisahkan koma, dan gunakan seluruh daftar itu dalam kedua
perintah di bawah, atau perintah pertama akan menghapus reservasi yang sudah ada.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

File di bawah `/etc/sysctl.d/` mempertahankannya setelah reboot. Reservasi hanya
mencegah kernel membagikan port-port itu secara otomatis: program pada mesin
yang melakukan bind ke salah satunya berdasarkan nomor tetap dapat mengambilnya, dan start node gagal seperti
sebelumnya. Worker tidak dapat membaca pengaturan host (worker berjalan pada jaringannya sendiri,
yang memiliki salinan pengaturan sendiri), sehingga peringatan Fleet tentang rentang itu tetap ada setelah Anda
mereservasikannya; setelah rentang direservasi, tetap terapkan ulang.

**File sysctl lain dapat membatalkan reservasi saat boot.** File-file itu dibaca
berurutan dan file terakhir yang menetapkan `net.ipv4.ip_local_reserved_ports` akan berlaku. Jika
file yang urutannya lebih akhir, seperti `99-something.conf`, juga menetapkannya untuk
program lain, reservasi Anda hilang setelah reboot berikutnya, tanpa pemberitahuan
apa pun. Temukan setiap file yang menetapkannya:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

Pada output pertama, baris `reserved_ports` termasuk dalam header tepat di atasnya.

Masukkan seluruh daftar gabungan dalam satu file, jadikan komentar baris pada setiap file
lain yang menetapkannya, dan baca `sysctl net.ipv4.ip_local_reserved_ports` lagi
setelah reboot berikutnya. Jika file lain itu milik paket atau alat yang
menulis ulang file tersebut, edit Anda tidak akan bertahan: beri file Anda nama yang urutannya setelah
file itu, agar daftar gabungan dibaca paling akhir. Dengan `systemd-sysctl` (perintah
pertama di atas), file terakhir dalam outputnya berlaku; file itu membaca
`/etc/sysctl.conf` hanya melalui tautan `99-sysctl.conf`, sehingga file bernama
setelahnya, seperti `zz-mysterium.conf`, tetap menimpanya. Dengan
`sysctl --system` tanpa systemd, `/etc/sysctl.conf` dibaca setelah setiap
direktori dan tidak ada nama file yang urutannya setelahnya: jika pengatur lain ada di sana, masukkan
daftar gabungan pada baris itu. Jika suatu alat menulis ulang `/etc/sysctl.conf` itu sendiri,
tetapkan daftar gabungan di pengaturan alat tersebut, atau penulisan ulang berikutnya menghapus
reservasi Anda.

**Firewall Anda sendiri di `DOCKER-USER` dapat memutus sesi.** Setelah
node berada pada bridge CashPilotClub, paket pelanggan ke rentang UDP-nya diteruskan
ke kontainer, tidak lagi dikirim ke host itu sendiri. Paket melewati chain
`DOCKER-USER` milik Docker. Jika chain Anda diakhiri aturan yang memutus paket yang datang dari
internet, seperti `-i <wan interface> -j DROP`, setiap sesi ke
rentang yang diteruskan akan diputus di sana. Tambahkan aturan tepat di atas drop itu,
dengan antarmuka dan rentang Anda sendiri, dan di bawah aturan deny yang sudah Anda
miliki, agar aturan itu tetap berlaku. Aturan baru mengembalikan paket ke aturan milik Docker,
bukan menerimanya, sehingga filter Docker untuk port yang tidak dipublikasikan tetap
berlaku. Temukan posisi drop dengan
`sudo iptables -L DOCKER-USER --line-numbers` dan sisipkan pada nomor itu. `cp-isolated` adalah bridge yang dibuat CashPilotClub; pada
jaringan Anda sendiri (`CASHPILOT_CONTAINER_NETWORK`), gunakan bridge jaringan itu:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

Docker sudah menulis ulang tujuan ketika paket mencapai chain
ini, sehingga `--dport` saja juga akan mencocokkan kontainer lain yang memetakan
port host lain ke port dalam rentang ini. Kecocokan `--ctorigdstport` juga memeriksa
port tujuan awal paket, dan `--ctstate DNAT` memeriksa bahwa Docker telah
menulisnya ulang, yang hanya terjadi pada port yang dipublikasikan. Node memublikasikan rentangnya 1:1 dan
memegang port-port host itu, sehingga hanya sesinya sendiri yang cocok.

Lalu simpan aturan di tempat boot Anda memuat aturan (misalnya
`/etc/iptables/rules.v4` dengan `netfilter-persistent`), dalam urutan yang sama, atau
aturan hilang setelah reboot. Periksa file tersimpan terhadap chain aktif
(`sudo iptables -S DOCKER-USER`), karena keduanya dapat berbeda, dan periksa
chain aktif lagi setelah reboot berikutnya.

Pemeriksaan node sendiri mengonfirmasikannya. Catat waktu tepat setelah perubahan,
tunggu sesi baru, lalu baca hanya log sejak waktu itu, agar keberhasilan yang lebih lama
tidak dianggap sebagai hasilnya:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

Log itu seharusnya menampilkan `All ports [...] are reachable`. Baris itu mencakup port dalam
tanda kurungnya, jadi bandingkan dengan rentang Anda.

**Periksa.** Setelah beberapa sesi, pada mesin yang menjalankan node:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` berarti paket pembeli mencapai node melalui
penerusan. Itu tidak membuktikan bahwa sesi berfungsi: untuk itu, jawaban node juga harus
keluar dari port yang diiklankannya, dan router yang menulis ulang port sumber UDP merusaknya
sementara baris ini tetap `true` (lihat
[Router yang menulis ulang port sumber UDP](#routers-that-rewrite-udp-source-ports)).
Hanya baris `Method:manual Success:false`, yang masing-masing diikuti
`Method:holepunching`, yang berarti penerusan tidak berfungsi. `/nat/type` node terus
melaporkan `prcone` baik penerusan berfungsi maupun tidak, jadi jangan mengandalkannya.

CashPilotClub juga memeriksa ini setiap 30 menit. Ketika node mengalami setidaknya lima
koneksi langsung yang gagal dan tidak satu pun yang berhasil dalam 6 jam terakhir,
dasbor mencantumkannya di **Needs fixing** (Perlu diperbaiki) bersama rentang dan alamat yang harus diteruskan.
Item itu hilang otomatis setelah satu sesi terhubung secara langsung. Node yang belum memiliki
sesi tidak ditandai. Dasbor memuat ulang daftarnya setiap jam, atau saat
Anda membukanya.

Pada putaran 30 menit yang sama, worker juga meminta node itu sendiri, secara hanya-baca,
status pemantauan Mysterium dan lima sesi yang terakhir selesai. Worker
mencantumkan node di **Needs fixing** (Perlu diperbaiki) ketika status pemantauannya `failed`,
dan ketika masing-masing dari kelima sesi itu berakhir setelah sekitar satu menit tanpa membawa data. Setelah
`/dev/net/tun` atau `SETUID`/`SETGID` yang hilang disingkirkan, keduanya mengarah ke
masalah pada bagian berikutnya.

### Router yang menulis ulang port sumber UDP { #routers-that-rewrite-udp-source-ports }

**Gejala.** Node online, pemeriksaan portnya menyatakan
`All ports [...] are reachable` dan log menampilkan `Method:manual Success:true`, tetapi node tidak menghasilkan
apa pun. Setiap sesi berakhir setelah sekitar 60 detik dengan 0 byte di kedua arah:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` menjawab `{"status":"failed"}`,
`/node/monitoring-agent-statuses` menampilkan `connect_fail` tanpa
`tun_device_problem`, pemeriksaan STUN node mencatat `NATType:restricted` sedangkan
baris yang berfungsi memberikan `full`
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`),
dan discovery Mysterium berhenti menawarkan node kepada sebagian besar pembeli. Kehilangan
`SETUID`/`SETGID` atau `/dev/net/tun` terlihat hampir sama; singkirkan kemungkinan itu terlebih dahulu
dengan [bagian di bawah](#running-but-not-earning-monitoring-failed-quality-0).

**Penyebab.** Router di depan mesin menggunakan pemetaan yang bergantung pada alamat,
yang aktif setelah ada lalu lintas masuk. Selama belum ada yang masuk pada
port eksternal P, alur keluar dari P mempertahankan nomornya. Setelah paket apa pun
dari luar tiba di P, setiap alur keluar berikutnya dari P ke alamat
yang berbeda keluar dengan port sumber yang telah ditulis ulang. Ini terjadi baik paket itu
mencapai sesuatu maupun tidak: port yang diblokir firewall host juga terpengaruh.

Setiap sesi Mysterium melakukan persis hal itu. Sebelum sesi, pemeriksaan port
node meminta echo server mengirim paket masuk ke port sesi, sehingga port itu
kini ditandai. Node kemudian menjawab pembeli dari port itu, router
menulis ulang port sumber jawabannya, dan klien pembeli membuangnya karena
berasal dari port yang tidak pernah ditawarkan node. Sesi dibuat, tidak pernah membawa
satu byte pun, dan kedaluwarsa. Lalu lintas masuk berfungsi sepanjang waktu, sehingga setiap pemeriksaan yang hanya
menguji lalu lintas masuk berhasil. Rentang `UDP_PORTS` yang lebih luas tidak membantu: setiap sesi
menandai portnya sendiri sebelum menggunakannya.

Beberapa perangkat ini (sering kali perangkat fiber ISP dengan router bawaan) juga
mereservasi port UDP keluar berpasangan: ketika memetakan port P, perangkat memegang P XOR 1
(23000 dan 23001, 23002 dan 23003), dan alur berikutnya dari port pasangannya
keluar dengan port acak. Itu memang terjadi tetapi bersifat sekunder. Sendirian, efek itu hanya menulis ulang
beberapa persen port, dan hampir tidak ada dalam rentang yang luas.

**Konfirmasikan.** Pengujian yang menentukan adalah mengirim satu paket masuk ke sebuah port dari
jaringan lain, lalu menanyakan server STUN publik port mana yang dilihatnya untuk alur
keluar dari port yang sama. Ini memerlukan mesin kedua di luar jaringan rumah Anda
(hotspot ponsel, VPS, koneksi teman) dan beberapa menit dengan node
dihentikan, karena node memegang setiap port dalam `UDP_PORTS`. CashPilotClub menyertakan
script kecil untuk bagian STUN, tanpa dependensi selain Python 3:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Jalankan pada host Linux dengan Docker Engine: Docker Desktop (macOS, Windows) menempatkan
NAT-nya sendiri di depan setiap kontainer, yang menulis ulang setiap port apa pun yang
dilakukan router.

1. Pada mesin node, unduh script dan image terlebih dahulu, sehingga tidak ada
   yang perlu diunduh saat status router masih baru:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. Pilih dua port ganjil dalam `UDP_PORTS`, misalnya `23011` dan `23021`, lalu hentikan
   node dengan **Stop** (Hentikan) di dasbor CashPilotClub. `docker stop` biasa tidak
   dicatat sebagai penghentian yang Anda inginkan, sehingga worker dapat menjalankan node lagi
   di tengah pengujian. Port ganjil, karena script menguji port ganjil
   setiap pasangan terlebih dahulu: pasangan genapnya diuji kedua, dan efek pemasangan
   di bawah dapat menulis ulang port itu tanpa paket dari luar.
3. Dari mesin luar, kirim satu paket ke `23021` pada alamat publik Anda
   (dan jangan kirim apa pun ke `23011`):
   `echo x | nc -u -w1 <your public IP> 23021`.
   `nc` tidak dapat mengetahui apakah paket tiba. Untuk memastikannya, pantau paket pada
   mesin node saat Anda mengirimnya:
   `sudo tcpdump -ni any -c 1 udp port 23021`. Jika tidak ada yang muncul, paket
   dikirim ke alamat yang salah atau penerusan tidak mencakup port itu, dan
   dua port yang keduanya kembali `kept` tidak membuktikan apa pun.
4. Dalam waktu satu menit, pada mesin node, jalankan script pada kedua pasangan di
   jaringan host:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Jalankan node lagi dengan **Start** (Mulai) di dasbor.

Baca hanya kedua port ganjil. Pada router dengan pemetaan ini, `23021` kembali
`REWRITTEN` dan `23011` kembali `kept`. Pada router yang berfungsi, keduanya mempertahankan
nomornya. Jika `23011` juga ditulis ulang, jalankan lagi langkah 2 sampai 5 dengan dua
port ganjil lain: masukkan port baru dalam perintah `nc` dan `tcpdump` pada langkah 3, dan
beri setiap `--start` pada langkah 4 nomor genap tepat di bawah salah satu dari dua
port Anda. Hal yang sama berlaku ketika rentang `UDP_PORTS` Anda tidak memuat port-port ini. Jika setiap port kembali ditulis ulang,
ada sesuatu yang menulis ulang setiap port; lihat di bawah.

Jika dijalankan tanpa paket masuk, script hanya menemukan efek pemasangan
sekunder. Script tetap berfungsi untuk itu, di dalam namespace jaringan node dengan
node berjalan:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

Pada router yang juga memasangkan port, port genap setiap pasangan kembali ditulis ulang:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

Pada koneksi yang berfungsi, setiap port kembali dengan nomornya sendiri. Ketika setiap port
kembali ditulis ulang, script menyatakannya secara terpisah: itu adalah NAT yang
menulis ulang setiap port (NAT simetris, carrier-grade NAT, VPN, atau NAT
milik Docker Desktop sendiri). Pengujian hanya mengukur port tanpa penerusan, sehingga tidak
menyatakan apakah penerusan `UDP_PORTS` Anda mencapai node: pemeriksaan port node sendiri
yang menyatakannya. Di balik carrier-grade NAT, tidak ada penerusan yang mencapainya; di balik VPN,
hanya penerusan dari penyedia yang meneruskan port UDP kepada Anda.
Script keluar dengan kode
0 ketika setiap pasangan telah diuji dan setiap port mempertahankan nomornya, 1 ketika satu port
ditulis ulang, 2 ketika tidak ada server STUN yang menjawab, dan 3 ketika tidak ada yang ditulis ulang
tetapi beberapa pasangan tidak dapat diuji sepenuhnya (port yang tidak dapat di-bind atau tidak
mendapat jawaban), sehingga hasilnya tidak menyatakan apa pun tentang pemasangan; jalankan lagi dengan
`--start` lain. Script keluar dengan kode 4 ketika `--start` dan `--pairs` tidak menghasilkan
port yang valid, dan 5 ketika mesin tidak dapat membuka socket. Script mencoba server STUN Google terlebih dahulu dan Cloudflare ketika
Google tidak menjawab. Script hanya mengirim beberapa paket ke server STUN publik; script
tidak menyentuh node. `--start` memilih port pertama yang diuji (bawaan 34100);
jaga agar berada di luar `UDP_PORTS`, yang port-portnya dipegang node.

**Singkirkan NAT milik host sendiri.** Paket kontainer juga melewati NAT
Docker pada host sebelum mencapai router. NAT itu mempertahankan port sumber
kecuali dua alur bertabrakan pada port tersebut, yang jarang terjadi, tetapi kemudian NAT memilih port lain dan
script melaporkan `REWRITTEN` pada router yang sebenarnya baik. Penulisan ulang oleh
router berulang, sedangkan tabrakan tidak, jadi jalankan script dua kali. (Pengujian penentu
di atas berjalan pada jaringan host dan sama sekali tidak melewati NAT Docker.)
Untuk melihatnya secara langsung, periksa tabel koneksi host dalam waktu satu menit setelah
pengujian (sebagai root di host, dengan alat `conntrack` terpasang):

```bash
conntrack -L -p udp --orig-port-src 34100
```

Paruh kedua baris adalah jawaban seperti yang diharapkan host. Ketika
`dport=` masih `34100`, host mengirim paket keluar pada portnya sendiri dan
penulisan ulang terjadi setelahnya, di router. Ketika berbeda, NAT host yang
mengubahnya, dan pengujian tidak menyatakan apa pun tentang router.

**Perbaikan.** Rentang `UDP_PORTS` yang lebih luas tidak membantu pada router jenis ini (lihat
*Penyebab*). Yang berfungsi:

1. **Mode bridge dengan router Anda sendiri.** Setel perangkat ISP ke mode bridge (sebagian
   ISP menyebutnya mode ONT atau "router off") dan lakukan NAT pada router Anda sendiri
   yang mempertahankan port sumber dan memetakan secara independen dari endpoint (yang
   sering disebut endpoint-independent mapping atau NAT "full cone"); sebagian besar
   router berbasis Linux dan OpenWrt melakukannya. Kemudian teruskan `UDP_PORTS` pada router Anda
   sebagai gantinya. Jika perangkat ISP itu sendiri memiliki pengaturan dengan salah satu nama itu, mengaktifkannya
   mungkin sudah cukup. Konsekuensinya: seluruh rumah offline selama beberapa menit,
   dan mungkin memerlukan bantuan ISP.

Pernah dicoba tanpa berhasil: melewati pemeriksaan port node. Dengan
`traversal = "holepunching"` dalam `config-mainnet.toml` node, node
melewati metode manual dan pemeriksaan portnya, lalu beralih ke hole punching.
Pada node yang terdampak, konfigurasi ini berjalan selama 90 menit: setiap pertukaran konfigurasi mencatat
`Method:holepunching Success:true`, tetapi tidak ada pembeli yang pernah mengonfirmasi dan tidak ada
sesi yang dimulai, serta pemantauan tetap gagal. Upaya berhenti setelah
jawaban konfigurasi node melalui NATS, sebelum ada paket antara peer, sehingga sebagian
penyebabnya mungkin berada di sisi pembeli; ini belum sepenuhnya dijelaskan. Kami tidak
menyarankannya.

Jalankan pengujian penentu lagi setelah perubahan. Setelah port yang menerima paket
masuk mempertahankan nomornya,
pemantauan Mysterium menilai ulang node dalam beberapa jam, sesi berikutnya
membawa data, dan item **Needs fixing** (Perlu diperbaiki) hilang otomatis.

### Alamat WebUI { #webui-address }

Node berjalan dalam namespace jaringannya sendiri pada bridge berpagar CashPilotClub.
WebUI-nya mendengarkan pada setiap alamat di dalam namespace itu, dan worker memublikasikan
port 4449 pada alamat host dalam `UI_ADDRESS`. Secara bawaan, alamat itu hanya
`127.0.0.1`: tidak ada apa pun di luar mesin yang dapat menjangkaunya, dan CashPilotClub tidak
memerlukannya. Worker membaca saldo dan lifetime node dari Tequila API node itu sendiri, di dalam kontainer.

Untuk memasang reverse proxy di depan, tambahkan satu alamat yang dihubungi proxy dan
pertahankan `127.0.0.1` pertama, misalnya `127.0.0.1,172.18.0.1`:

- **Proxy dalam Docker pada mesin yang sama:** gateway jaringan Docker proxy
  (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Hanya kontainer pada jaringan itu yang dapat menjangkaunya. Buat jaringan tersebut sebelum
  node diterapkan: Docker menolak memublikasikan pada alamat yang tidak dimiliki
  host, dan penerapan gagal.
- **Proxy pada mesin lain:** alamat LAN mesin ini. Apa pun di LAN kemudian
  dapat menjangkau WebUI. Port yang dipublikasikan melewati penerusan Docker,
  sehingga aturan `INPUT` host tidak membatasinya; batasi dengan aturan dalam chain
  `DOCKER-USER`, atau pertahankan proxy pada mesin yang sama.

Jangan pernah `0.0.0.0`: itu memublikasikan WebUI pada setiap alamat mesin.
Tequila API (4050) tidak pernah dipublikasikan; WebUI menjangkaunya dari dalam
node.

Halaman WebUI yang terus memuat dari mesin lain berarti sesuatu pada
jalurnya memutus permintaan tanpa pemberitahuan: NAT, hypervisor tanpa penerusan port, atau
firewall. Browser menunggu sampai kedaluwarsa. Periksa dua hal. Pertama, apakah
4449 dipublikasikan pada alamat yang Anda buka (`docker ps` menampilkan binding)? Jika
tidak, LAN biasa langsung menampilkan "connection refused" (koneksi ditolak), tetapi NAT atau
firewall di antaranya mengubahnya menjadi penantian tanpa akhir. Kedua, jika 4449
dipublikasikan di sana, firewall pada jalur masih memutusnya: izinkan dalam chain
`DOCKER-USER`, atau teruskan pada hypervisor. Terowongan SSH
(`ssh -L 4449:127.0.0.1:4449 <host>`, lalu buka `http://127.0.0.1:4449`)
menghindari keduanya.

Tombol **Node settings** (Pengaturan node) pada my.mystnodes.com menautkan ke IP lokal yang dilaporkan
node. Untuk node pada bridge CashPilotClub, biasanya itu adalah alamat internal
kontainer, sehingga tombol tidak dapat membuka WebUI. Gunakan terowongan SSH
sebagai gantinya ([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Tetapkan di formulir penerapan dan terapkan ulang node mesin itu; setiap worker menyimpan
nilainya sendiri. Untuk kembali ke loopback saja, masukkan `localhost`: formulir menganggap
`127.0.0.1` yang sudah terisi sebagai tidak diubah dan mempertahankan alamat yang tercatat untuk
mesin itu.

### Halaman aktivitas { #activity-page }

Node memiliki namespace jaringan sendiri, sehingga halaman [Activity](../activity.md)
membacanya seperti aplikasi penghasil lainnya. Lalu lintas yang diteruskan node untuk pelanggan
VPN dirutekan oleh kernel di dalam namespace itu dan tidak muncul
di sana.

## Pemecahan masalah { #troubleshooting }

### "Berjalan tetapi tidak menghasilkan": pemantauan gagal, kualitas 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Gejala.** Kontainer aktif dan lognya terlihat sehat. MystNodes mengirim email kepada Anda
*"we're temporarily unable to track its status"* (kami untuk sementara tidak dapat melacak statusnya). Dasbor tidak menampilkan skor kualitas
dan penghasilan tidak bergerak.

**Penyebab.** Node tidak dapat mengaktifkan antarmuka VPN-nya. Ada dua cara hal itu
terjadi, dan dari luar keduanya terlihat sama: node tetap berjalan, tetap
mendaftar dan tetap mengiklankan dirinya ke jaringan, tetapi tidak membawa lalu lintas.

1. **`/dev/net/tun` tidak ada dalam kontainer.** Mysterium melayani `wireguard`
   dan `dvpn` melaluinya.
2. **Kontainer tidak memiliki kapabilitas `SETUID` dan `SETGID`.** Node berjalan
   sebagai root dan masih mengonfigurasi antarmuka serta firewall melalui
   `sudo ip ...` dan `sudo iptables ...`. sudo mengganti uid dan gid saat menjalankannya,
   dan kontainer yang dimulai dengan `--cap-drop ALL` tidak dapat melakukannya kecuali kedua
   kapabilitas itu ditambahkan kembali. Perangkat dapat tersedia dan benar tetapi
   node tetap tidak dapat menggunakannya.

**Konfirmasikan.** Tanyakan kepada node itu sendiri. Tequila API (4050) tidak dipublikasikan pada
host, jadi tanyakan dari dalam kontainer:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Perangkat yang hilang (penyebab 1) terlihat seperti ini:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Dengan perangkat tersedia dan kapabilitas yang hilang (penyebab 2), node hanya melaporkan
`connect_fail`:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

Dalam kedua kasus, `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` mengembalikan
`{"status":"failed"}`.

Kemudian periksa setiap penyebab. Kedua perintah berjalan di dalam batas kontainer itu sendiri, sehingga
keduanya gagal tepat ketika node gagal:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

Penyebab 2 juga muncul dalam log kontainer, saat startup dan sekali per upaya
sesi:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Perbaikan.** Jika CashPilotClub menerapkan kontainer, **terapkan ulang Mysterium dari
dasbor** pada CashPilotClub v1.36.6 atau yang lebih baru, dengan worker pada versi yang sama.
Dasbor mencantumkan node di **Needs fixing** (Perlu diperbaiki) dengan tombol **Redeploy** (Terapkan ulang).
Katalog mendeklarasikan perangkat dan kapabilitasnya, penerapan ulang menerapkan keduanya,
dan volume `mysterium-data` digunakan kembali, sehingga node mempertahankan identitasnya.

Periksa mount terlebih dahulu:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
Jika tertulis `bind`, kontainer dibuat atau diubah di luar CashPilotClub dan
penerapan ulang akan memindahkannya ke volume `mysterium-data`, yang menyimpan
identitas berbeda. Gunakan langkah manual di bawah untuk kontainer itu.

Untuk kontainer yang dibuat di luar CashPilotClub, buat ulang dengan perangkat dan
tiga kapabilitas. Pasang direktori data atau volume yang **sama** dengan yang digunakan kontainer
saat ini (`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`); yang
berbeda akan memulai identitas node baru.

```bash
docker create --name cashpilot-mysterium \
  --network cashpilot-isolated --restart no --runtime runc \
  -p 127.0.0.1:4449:4449 -p 23000-23029:23000-23029/udp \
  --cap-drop ALL --cap-add NET_ADMIN --cap-add SETUID --cap-add SETGID \
  --device /dev/net/tun \
  --security-opt no-new-privileges:true \
  -v /path/to/your/myst/data:/var/lib/mysterium-node \
  mysteriumnetwork/myst:1.39.9-alpine \
  --ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 \
  --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 \
  --udp.ports=23000:23029 \
  service --agreed-terms-and-conditions
```

Jika reverse proxy menjangkau WebUI node ini, tambahkan `-p <address>:4449:4449` untuk
setiap alamat yang dihubunginya. Guard worker hanya mencakup node yang diterapkan CashPilotClub,
sehingga kontainer buatan manual ini dibuat, bukan dijalankan, dan tidak memiliki
kebijakan restart: Docker tidak boleh menjalankannya sebelum worker memasang pagar.
Jalankan, sekarang dan setelah setiap reboot, hanya ketika aturan host pagar
sudah ada (backend nftables; pada backend `iptables-legacy`, uji
`sudo iptables-legacy -t mangle -S CP-IN | grep -q host` sebagai gantinya):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

Ini memeriksa bahwa tabelnya ada, bukan setiap aturan di dalamnya, seperti yang dilakukan
worker. Penerapan ulang dari dasbor tidak mengambil alih kontainer ini: di balik
proxy socket Docker, worker tidak dapat menghentikan atau menghapus kontainer yang tidak
dijalankannya, sehingga penerapan ulang gagal sampai Anda menghapus kontainer ini sendiri. Node
yang diterapkan worker menyimpan identitasnya pada volume `mysterium-data`, sehingga hasilnya adalah
node baru kecuali volume itu sudah menyimpan data node ini.

Verifikasi bahwa perubahan diterapkan:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**Identitas Anda aman.** Identitas berada dalam direktori data yang dipasang
(`/var/lib/mysterium-node/keystore/`), bukan dalam kontainer, sehingga membuat ulang
kontainer mempertahankan identitas node yang sama dan reputasi yang telah terkumpul. Konfirmasikan
dengan `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
(Tequila API hanya mendengarkan di dalam node); alamatnya tidak boleh berubah.

**Pada host**, `/dev/net/tun` harus ada (`ls -l /dev/net/tun`). Jika tidak,
muat modulnya dengan `modprobe tun`.

Pemantauan MystNodes sendiri memerlukan waktu untuk menilai ulang node setelah perbaikan. Tunggu
beberapa jam sebelum menilainya berdasarkan dasbor, bukan berdasarkan
`monitoring-agent-statuses` milik node sendiri.

> **Diperbaiki dalam katalog.** Katalog telah mendeklarasikan `/dev/net/tun` sejak v1.5.1 dan
> kapabilitas `SETUID` dan `SETGID` sejak v1.36.6, sehingga kontainer yang diterapkan CashPilotClub
> mendapatkan semuanya. Kontainer yang diterapkan sebelumnya mempertahankan konfigurasi lamanya
> sampai Anda menerapkannya ulang dari UI.
