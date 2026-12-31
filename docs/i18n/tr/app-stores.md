---
source_hash: 0aca8b8904ef
---
# Uygulama mağazaları { #app-stores }

CashPilotClub'u birçok ev sunucusu sisteminin uygulama mağazasından kurabilirsiniz.
Yerel worker içeren paketler panoyu (`drumsergio/cashpilot`) ve hizmet konteynerlerini başlatıp
durduran worker'ı (`drumsergio/cashpilot-worker`) kurar. Unraid şablonları, Umbrel uygulaması ile
CasaOS ve Runtipi paketleri `docker-compose.yml` içindeki Docker soket
proxy'sini de kurar, bu yüzden onların worker'ı ham Docker soketini hiçbir zaman tutmaz.
TrueNAS uygulaması, Cosmos listelemesi ve CasaOS uygulama mağazasına açık çekme isteğindeki paket ise
Docker soketini hâlâ doğrudan worker'a bağlar.

Hangi mağazayı kullanırsanız kullanın, panoyu LAN'ınızda veya VPN'inizde tutun. Pano
worker'a komut verebilir, worker da ana makinedeki Docker'ı yönetir. Worker'ın soketi
kendisinin tuttuğu yerde bu, ana makinede root demektir.

## Bugün listelenenler { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid bir lisans gerektirir. Henüz lisansınız yoksa [referans bağlantımız](https://unraid.net/pricing?via=b4de8c) üzerinden satın alabilirsiniz. Referans bağlantısı: CashPilotClub komisyon alabilir. Bunun size ek bir maliyeti yoktur.

Apps sekmesinde **CashPilot** araması yapın ve üç şablonu kurun:
`cashpilot` (pano), `cashpilot-socket-proxy` ve `cashpilot-worker`.

1. `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`) şablonunu kurun. `/var/run/docker.sock` yolunu salt okunur bağlayan tek konteyner budur. Ağı yoktur ve sockguard politikası ile özeti imajın içinde gelir.
2. Önce `cashpilot`, sonra `cashpilot-worker` şablonunu kurun. İkisinde de aynı `CASHPILOT_API_KEY` değerini ayarlayın. Worker ve proxy, `/var/run/cashpilot-docker` ana makine klasörünü paylaşır. Proxy filtrelenmiş soketi burada sunar ve `policy.digest` dosyasını buraya yazar.

Yeni bir kurulumda worker, kazanç uygulamalarını varsayılan olarak LAN'ınızdan bariyerle ayırır
(**LAN isolation** değeri `auto`). **Settings**, **Docker**, **Preserve user defined networks**
ayarını **Yes** yapın; aksi halde kazanç uygulamaları her yeniden başlatmadan sonra,
worker onları geri taşıyana kadar kapalı kalır.

Proxy'den önceki bir kurulum worker'ını ham sokette tutar, çünkü Community Applications
kurulu bir konteyneri asla değiştirmez. Taşımak için:

1. `cashpilot-worker` konteynerini durdurun.
2. Eski worker'ın oluşturduklarını etiketleyin, böylece worker bunları proxy arkasında da
   yönetebilir. Bu komut ham soketle bir kez çalışır ve çıkar:

   Bu örnek, yükseltmeden önceki taşıma için 3.x worker'ını kullanır.
   4.0 worker'ı da bu taşımayı çalıştırır. Onun `python -m app.owner_migrate`
   komutu `cashpilot migrate-owners` komutunu çağırır.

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
4. `cashpilot-worker` konteynerini düzenleyin: **Docker Socket** yolunu kaldırın ve güncel şablondan **Filtered socket** yolunu, `DOCKER_HOST` değişkenini ve `--label cashpilot.deployed-by=worker` ek parametresini ekleyin. Ya da konteyneri kaldırıp şablonu aynı **Data** klasörüyle yeniden kurun. **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) değerini proxy ile aynı `X.Y.Z` sürümüne ayarlayın. Panonun **Repository** değerini `drumsergio/cashpilot:X.Y.Z` yapın.

https://github.com/GeiserX/CashPilot/tree/main/unraid adresindeki şablonlar panoyu, soket proxy'sini ve worker'ı tam bir sürüme sabitler. Kurulu konteynerler kayıtlı imaj etiketlerini korur. Yükseltmek için:

1. Önce yedek alın. [Herhangi bir şeyi değiştirmeden önce yedek alın](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything) bölümünü izleyin. Otomatik yedek verilerle aynı disktedir, bu yüzden bu yedeğin yerini tutmaz. Unraid'de pano konteynerinin adı `cashpilot` şeklindedir: bir yedekleme komutunda `cashpilot-ui` geçen yere `cashpilot` yazın. Bir adım `docker compose stop` kullanıyorsa bunun yerine konteynerleri **Docker** sayfasından durdurun.
2. `cashpilot-worker` konteynerini durdurun.
3. Panonun **Repository** (`drumsergio/cashpilot:X.Y.Z`) değerini hedef sürüme ayarlayın ve **Apply** düğmesine tıklayın.
4. `cashpilot-socket-proxy` konteynerini düzenleyin, **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) değerini hedef sürüme ayarlayın ve **Apply** düğmesine tıklayın. (3.x sürümünden yükseltiyorsanız **Post Arguments** `serve --config /config/sockguard.yaml` alanını da boşaltın ve artık kullanılmayan `/config` **Policy** yolunu kaldırın; bkz. `UPGRADING.md`.)
5. `cashpilot-worker` konteynerini düzenleyin, **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) değerini aynı sürüme ayarlayın ve **Apply** düğmesine tıklayın.
6. Başka ana makinelerde worker'larınız varsa yedekleme onları da durdurdu. Onları yükseltin ve yeniden başlatın: [Her worker'ı ve soket proxy'sini yükseltin](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub, TrueNAS **community** treninde yer alır. Apps'i, ardından Discover Apps'i açın
ve **CashPilot** araması yapın.

Uygulama tanımı
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) adresinde tutulur ve
tam bir imaj digest'ini sabitler. TrueNAS'ın kendi botları onu yeni sürümlere taşır, bu yüzden
en yeni CashPilotClub sürümünün birkaç sürüm gerisinde olabilir.

Bugün buradaki worker, Docker soketini soket proxy'si olmadan doğrudan bağlar. TrueNAS
kataloğu yalnızca bu uygulama için bir proxy'yi kabul etmedi
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): katalogda Docker soketini kullanan
her uygulama için tek bir soket proxy'si tasarımı istiyor. Bu tasarım ortaya çıkana kadar,
proxy'yi istiyorsanız Docker Compose ile kurun
([Başlarken](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub, Cosmos ServApps pazarında **CashPilot** adıyla yer alır.
Listeleme pazarın kendi deposunda,
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot)
adresinde bulunur ve bugün diğer kurulumlarımızın gerisindedir:

- `drumsergio/cashpilot:latest` ve `drumsergio/cashpilot-worker:latest` imajlarını çalıştırır,
  bu yüzden bir kurulum, o anda bu etiketler hangi derlemeyi gösteriyorsa onu alır.
- `/var/run/docker.sock` yolunu soket proxy'si olmadan doğrudan worker'a bağlar.
  Orada worker, ana makinede root yetkisine sahiptir.

Soket proxy'sini ekleyen ve imaj etiketlerini sabitleyen bir çekme isteği inceleme
bekliyor ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
İstek birleştirilene kadar bunun yerine Docker Compose ile
kurun ([Başlarken](getting-started.md)).

### Umbrel { #umbrel }

umbrelOS'ta GeiserX topluluk uygulama mağazasını ekleyin: App Store'u açın,
**⋯** menüsüne tıklayın, **Community App Stores** seçeneğini seçin ve şunu yapıştırın:
https://github.com/GeiserX/umbrel-app-store

Ardından CashPilotClub uygulamasını bu mağazadan kurun. Panoyu, Docker soket
proxy'sini ve `umbrel` adlı bir worker'ı kurar, böylece kazanç uygulamalarını Umbrel'in
kendisinde dağıtabilirsiniz. umbrelOS'un Docker soketini yalnızca proxy, salt okunur olarak
bağlar ve kazanç uygulamaları LAN'ınızdan ve Umbrel'den bariyerle ayrılır. Umbrel, worker'ı
uygulamayla birlikte günceller. Diğer makinelerdeki worker'lar Filo sayfasından
katılabilir.

İlk açılışta Umbrel'in gösterdiği parolayı CashPilotClub kurulum anahtarı olarak
kullanın. Ardından kendi CashPilotClub sahip parolanızı belirleyin.

Uygulamayı kaldırmadan önce her kazanç uygulamasını panodan kaldırın.
umbrelOS bir uygulamayı, kazanç uygulamalarını kaldırabilecek bir adım olmadan kaldırır; bu yüzden
bariyerlerini yerinde tutan worker olmadan çalışmaya devam ederler.
[CashPilotClub uygulamasını tamamen kaldırma](uninstall.md#umbrel) bölümü, geride kalanları kaldırır.

## İncelemeyi bekleyenler { #waiting-for-review }

### CasaOS { #casaos }

CasaOS uygulama mağazasına bir çekme isteği açıktır:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

İstek birleştirilene kadar CashPilotClub'u özel uygulama olarak kurun: CasaOS'ta App Store'u,
ardından Custom Install'u, ardından Import'u seçin ve şu dosyanın içeriğini yapıştırın:
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

CasaOS 0.4.5 veya daha yenisini kullanın.

Dosya panoyu, soket proxy'sini ve worker'ı aynı tam sürüme sabitler.
Üç etiketi de birbiriyle aynı tutun. Proxy imajı, o worker'ın
politikasını içerir.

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
