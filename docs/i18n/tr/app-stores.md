---
source_hash: 07950ab5fb39
---
# Uygulama mağazaları { #app-stores }

CashPilot'u birçok ev sunucusu sisteminin uygulama mağazasından kurabilirsiniz.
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

Apps sekmesinde **CashPilot** araması yapın ve üç şablonu kurun:
`cashpilot` (pano), `cashpilot-socket-proxy` ve `cashpilot-worker`.

Proxy'nin **Policy** klasörünü varsayılan değerinde,
`/mnt/user/appdata/cashpilot-socket-proxy` olarak bırakın. Aşağıdaki komutlar, şablonun
genel bakışı ve worker'ın güncelleme adımları hep bu klasörü kullanır. Başka bir klasörde
proxy hiçbir politika bulamaz ve hiçbir soket sunmaz.

1. Proxy'nin politikasını Unraid terminalinden yazın. Komut,
   `cashpilot-socket-proxy` şablonunun genel bakışında yer alır. Komut worker imajından
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` dosyasını yazar ve
   politikanın parmak izini yazdırır. Komut başarısız olursa burada durun.
   Başarılı olduktan sonra dosyayı yerine taşıyın.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. `cashpilot-socket-proxy` şablonunu kurun. `/var/run/docker.sock` yolunu bağlayan
   tek konteyner odur, onu salt okunur bağlar ve hiçbir ağı yoktur.
3. Önce `cashpilot`, ardından `cashpilot-worker` şablonunu kurun. İkisinde de aynı
   `CASHPILOT_API_KEY` değerini ayarlayın ve parmak izini worker'ın
   **Proxy policy fingerprint** alanına girin. Worker ve proxy, proxy'nin filtrelenmiş
   soketi sunduğu `/var/run/cashpilot-docker` ana makine klasörünü paylaşır.

Worker, kazanç uygulamalarını varsayılan olarak LAN'ınızdan bariyerle ayırır
(**LAN isolation** değeri `auto`). **Settings**, **Docker**, **Preserve user defined networks**
ayarını **Yes** yapın; aksi halde kazanç uygulamaları her yeniden başlatmadan sonra,
worker onları geri taşıyana kadar kapalı kalır.

Proxy'den önceki bir kurulum worker'ını ham sokette tutar, çünkü Community Applications
kurulu bir konteyneri asla değiştirmez. Taşımak için:

1. `cashpilot-worker` konteynerini durdurun.
2. Eski worker'ın oluşturduklarını etiketleyin, böylece worker bunları proxy arkasında da
   yönetebilir. Bu komut ham soketle bir kez çalışır ve çıkar:

   `X.Y.Z` yerine güncel worker şablonunda yazan sürümü girin.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. `cashpilot-worker` konteynerini düzenleyin: **Docker Socket** yolunu kaldırın ve güncel
   şablondaki **Filtered socket** yolunu, `DOCKER_HOST` değişkenini, parmak izini ve
   `--label cashpilot.deployed-by=worker` ek parametresini ekleyin. Ya da konteyneri
   kaldırıp şablonu aynı **Data** klasörüyle yeniden kurun.
   **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) alanına ilke için kullanılan `X.Y.Z` sürümünü yazın.
   Paneldeki **Repository** alanını `drumsergio/cashpilot:X.Y.Z` olarak ayarlayın.

https://github.com/GeiserX/CashPilot/tree/main/unraid adresindeki şablonlar, paneli ve worker’ı belirli bir sürüme sabitler. Kurulu kapsayıcılar kayıtlı imaj etiketlerini korur. Yükseltme için önce worker’ı durdurun ve hedef sürümün ilke komutunu güncel proxy şablonundan alın.

1. Politika komutunu yeniden çalıştırın. Komut, yenisini yazmadan önce önceki bir
   çalıştırmadan kalan aday dosyayı kaldırır. Komut başarısız olursa burada durun.
2. İki dosyayı karşılaştırın ve neyin değiştiğini okuyun:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Farkı inceledikten sonra yeni dosyayı yerine taşımak için bu komutu ayrı olarak
   çalıştırın.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   İlkeyi etkinleştirdikten sonra `cashpilot-socket-proxy` kapsayıcısını yeniden başlatın. Worker’da **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) alanına hedef sürümü, **Proxy policy fingerprint** alanına yeni parmak izini yazıp ikisini birlikte uygulayın. Panelin **Repository** (`drumsergio/cashpilot:X.Y.Z`) alanını da aynı sürüme ayarlayın.

### TrueNAS SCALE { #truenas-scale }

CashPilot, TrueNAS **community** treninde yer alır. Apps'i, ardından Discover Apps'i açın
ve **CashPilot** araması yapın.

Uygulama tanımı
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot adresinde tutulur ve
tam bir imaj digest'ini sabitler. TrueNAS'ın kendi botları onu yeni sürümlere taşır, bu yüzden
en yeni CashPilot sürümünün birkaç sürüm gerisinde olabilir.

### Umbrel { #umbrel }

umbrelOS'ta GeiserX topluluk uygulama mağazasını ekleyin: App Store'u açın,
**⋯** menüsüne tıklayın, **Community App Stores** seçeneğini seçin ve şunu yapıştırın:
https://github.com/GeiserX/umbrel-app-store

Ardından CashPilot'u o mağazadan kurun. Yalnızca panoyu, Umbrel'in uygulama ağ geçidi
üzerinden kurar. İlk açtığınızda Umbrel'in gösterdiği parolayı CashPilot kurulum anahtarı
olarak kullanın. Ardından kendi CashPilot sahip parolanızı belirleyin. Kazanç uygulamalarını
çalıştırmak için Filo sayfasından ayrı bir Linux makinesindeki veya sanal makinedeki bir
worker'ı bağlayın.

## İncelemeyi bekleyenler { #waiting-for-review }

### CasaOS { #casaos }

CasaOS uygulama mağazasına bir çekme isteği açıktır:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

İstek birleştirilene kadar CashPilot'u özel uygulama olarak kurun: CasaOS'ta App Store'u,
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

## Hazır, henüz gönderilmedi { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Paket
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
adresinde hazırdır, ancak henüz Runtipi uygulama mağazasında değildir. Şimdi kullanmak için
Runtipi'de **Settings**, **App stores** altında GeiserX uygulama mağazasını ekleyin:
https://github.com/GeiserX/runtipi-appstore

Oradaki CashPilot uygulaması aynı soket proxy'sini kurar. Eski sürümlerinin hizmet adlarını
ve veri klasörlerini korur, bu yüzden bir güncelleme onları yerinde değiştirir.

## Diğer sistemler { #other-systems }

Diğer tüm sistemlerde, [Başlarken](getting-started.md) sayfasında anlatıldığı gibi depodaki
`docker-compose.yml` dosyasını kullanın.
