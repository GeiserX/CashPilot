---
source_hash: 66d4fbfd102f
---
# Uygulama mağazaları { #app-stores }

CashPilotClub'u birçok ev sunucusu sisteminin uygulama mağazasından kurabilirsiniz.
Yerel worker içeren paketler panoyu (`drumsergio/cashpilot`) ve hizmet konteynerlerini başlatıp
durduran worker'ı (`drumsergio/cashpilot-worker`) kurar. Unraid şablonları ile
CasaOS ve Runtipi paketleri `docker-compose.yml` içindeki Docker soket
proxy'sini de kurar, bu yüzden onların worker'ı ham Docker soketini hiçbir zaman tutmaz.
TrueNAS uygulaması ve CasaOS uygulama mağazasına açık çekme isteğindeki paket ise
Docker soketini hâlâ doğrudan worker'a bağlar.

Hangi mağazayı kullanırsanız kullanın, panoyu LAN'ınızda veya VPN'inizde tutun. Pano
worker'a komut verebilir, worker da ana makinedeki Docker'ı yönetir. Worker'ın soketi
kendisinin tuttuğu yerde bu, ana makinede root demektir.

## Bugün listelenenler { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid bir lisans gerektirir. Henüz lisansınız yoksa [referans bağlantımız](https://unraid.net/pricing?via=b4de8c) üzerinden satın alabilirsiniz. Referans bağlantısı: CashPilotClub lisans bedelinin %10'unu kazanır, size ek maliyeti yoktur.

Apps sekmesinde **CashPilotClub** araması yapın ve üç şablonu kurun:
`cashpilot` (pano), `cashpilot-socket-proxy` ve `cashpilot-worker`.

1. `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`) şablonunu kurun. `/var/run/docker.sock` yolunu salt okunur bağlayan tek kapsayıcı budur. Ağı yoktur ve sockguard politikası ile özeti imajın içinde gelir.
2. Önce `cashpilot`, sonra `cashpilot-worker` şablonunu kurun. İkisinde de aynı `CASHPILOT_API_KEY` değerini ayarlayın. Worker ve proxy, `/var/run/cashpilot-docker` ana makine klasörünü paylaşır. Proxy filtrelenmiş soketi burada sunar ve `policy.digest` dosyasını buraya yazar.

Worker, kazanç uygulamalarını varsayılan olarak LAN'ınızdan bariyerle ayırır
(**LAN isolation** değeri `auto`). **Settings**, **Docker**, **Preserve user defined networks**
ayarını **Yes** yapın; aksi halde kazanç uygulamaları her yeniden başlatmadan sonra,
worker onları geri taşıyana kadar kapalı kalır.

Proxy'den önceki bir kurulum worker'ını ham sokette tutar, çünkü Community Applications
kurulu bir konteyneri asla değiştirmez. Taşımak için:

1. `cashpilot-worker` konteynerini durdurun.
2. Eski worker'ın oluşturduklarını etiketleyin, böylece worker bunları proxy arkasında da
   yönetebilir. Bu komut ham soketle bir kez çalışır ve çıkar:

   Bu adım 3.x taşıma aracını çalıştırır, bu yüzden worker etiketi `3` (en son 3.x sürümü) kullanılır. 4.x worker imajlarında bu araç yoktur.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Komut taşıdığı her birimin bir kopyasını `<volume>-pre-isolation` olarak saklar.
   Başarılı olduğunu kontrol edin: hemen ardından çalıştırılan `echo $?` `0` yazdırmalıdır.
   Başka bir şey yazdırırsa komutun çıktısını okuyun, nedeni düzeltin ve aynı komutu
   yeniden çalıştırın. Her adım `cashpilot-migrate` klasörüne kaydedilir, bu yüzden
   yeniden çalıştırma, başarısız çalıştırmanın başlattığını tamamlar. Komut `0` ile
   çıkana kadar proxy'yi kurmayın.

   Ardından çıktısının son satırını okuyun. *Migration complete*, worker'ın her şeyi
   proxy arkasında yönetebileceği anlamına gelir. *Migration done, with N
   thing(s) left as they were*, komutun taşıyamadığı bir şey bulduğu anlamına gelir;
   örneğin worker'ın dağıtmadığı bir konteynerin de kullandığı bir birim veya ağ.
   Üstündeki satırlar her birini ve onu serbest bırakan komutu belirtir. Son satır
   *Migration complete* diyene kadar bu komutları ve taşımayı yeniden çalıştırın.
   Olduğu gibi bıraktığınız bir şey çalışmaya devam eder, ancak worker onu proxy
   arkasında yönetemez.
3. `cashpilot-socket-proxy` şablonunu yukarıdaki gibi kurun.
4. `cashpilot-worker` kapsayıcısını düzenleyin: **Docker Socket** yolunu kaldırın ve güncel şablondan **Filtered socket** yolunu, `DOCKER_HOST` değişkenini ve `--label cashpilot.deployed-by=worker` ek parametresini ekleyin. Ya da kapsayıcıyı kaldırıp şablonu aynı **Data** klasörüyle yeniden kurun. **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) değerini proxy ile aynı `X.Y.Z` sürümüne ayarlayın. Panelin **Repository** değerini `drumsergio/cashpilot:X.Y.Z` yapın.

https://github.com/GeiserX/CashPilot/tree/main/unraid adresindeki şablonlar paneli, soket proxy'sini ve worker'ı tam bir sürüme sabitler. Kurulu kapsayıcılar kayıtlı imaj etiketlerini korur. Yükseltmek için:

1. `cashpilot-worker` kapsayıcısını durdurun.
2. `cashpilot-socket-proxy` kapsayıcısını düzenleyin, **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) değerini hedef sürüme ayarlayın ve **Apply** düğmesine tıklayın. 3.x sürümünden geliyorsanız **Post Arguments** (`serve --config /config/sockguard.yaml`) alanını da boşaltın ve artık kullanılmayan `/config` **Policy** yolunu kaldırın. Adımlar UPGRADING.md içinde: https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. `cashpilot-worker` kapsayıcısını düzenleyin, **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) değerini aynı sürüme ayarlayın ve **Apply** düğmesine tıklayın.
4. Panelin **Repository** (`drumsergio/cashpilot:X.Y.Z`) değerini aynı sürüme ayarlayın ve **Apply** düğmesine tıklayın.

### TrueNAS SCALE { #truenas-scale }

CashPilotClub, TrueNAS **community** treninde yer alır. Apps'i, ardından Discover Apps'i açın
ve **CashPilotClub** araması yapın.

Uygulama tanımı
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot adresinde tutulur ve
tam bir imaj digest'ini sabitler. TrueNAS'ın kendi botları onu yeni sürümlere taşır, bu yüzden
en yeni CashPilotClub sürümünün birkaç sürüm gerisinde olabilir.

## İncelemeyi bekleyenler { #waiting-for-review }

### CasaOS { #casaos }

CasaOS uygulama mağazasına bir çekme isteği açıktır:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

İstek birleştirilene kadar CashPilotClub'u özel uygulama olarak kurun: CasaOS'ta App Store'u,
ardından Custom Install'u, ardından Import'u seçin ve şu dosyanın içeriğini yapıştırın:
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

CasaOS 0.4.5 veya daha yenisi gerekir: o sürümden itibaren uygulama yöneticisi, soket
proxy'sinin politikasını dosyadan okuyan Docker Compose 2.23 üzerine kuruludur.
Daha eski sürümler politikayı atar ve worker bu durumda Docker'a ulaşamaz.

O dosya tam bir sürümü sabitler. İçe aktarmadan önce iki imaj etiketini de
(`drumsergio/cashpilot` ve `drumsergio/cashpilot-worker`)
https://github.com/GeiserX/CashPilot/releases adresindeki en yeni sürüme ayarlayın. Dosyadaki
proxy politikası `main` dalını izler; worker'ın durum sayfası politikasının
güncel olmadığını söylüyorsa dosyayı yeniden içe aktarın.

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

Umbrel için CashPilotClub paketi paneli Umbrel’in uygulama ağ geçidi üzerinden kurar. İlk açılışta Umbrel’in gösterdiği parolayı CashPilotClub kurulum anahtarı olarak kullanın. Kendi CashPilotClub sahip parolanızı belirleyin. Hizmetleri çalıştırmak için Filo sayfasından ayrı bir Linux makinesindeki veya sanal makinedeki worker’ı bağlayın.

## Hazır, henüz gönderilmedi { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Paket
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
adresinde hazırdır, ancak henüz Runtipi uygulama mağazasında değildir. Şimdi kullanmak için
Runtipi'de **Settings**, **App stores** altında GeiserX uygulama mağazasını ekleyin:
https://github.com/GeiserX/runtipi-appstore

Oradaki CashPilotClub uygulaması aynı soket proxy'sini kurar. Eski sürümlerinin hizmet adlarını
ve veri klasörlerini korur, bu yüzden bir güncelleme onları yerinde değiştirir.

## Diğer sistemler { #other-systems }

Diğer tüm sistemlerde, [Başlarken](getting-started.md) sayfasında anlatıldığı gibi depodaki
`docker-compose.yml` dosyasını kullanın.
