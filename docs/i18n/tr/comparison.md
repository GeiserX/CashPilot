---
source_hash: db2bae11fa9c
---
# CashPilotClub'un karşılaştırması { #how-cashpilot-compares }

Bu sayfa CashPilotClub'u, Docker'da birden çok pasif gelir uygulaması çalıştıran diğer açık projelerle karşılaştırır. Her projeyi 2026-12-09 tarihinde kontrol ettik: en yeni commit'ini ve sürümünü, yıldızlarını ve hâlâ başlattığı ölü sağlayıcıları. Aynı gün tüm IGM ve CashFactory hücrelerini de yeniden okuduk. money4band ve HA eklentileri sütunları, aşağıda adı geçen ve 2026-11-04 tarihinde okuduğumuz sürümleri anlatır. CashPilotClub sütununu 2026-11-28, InternetIncome sütununu ise 2026-12-09 tarihinde okuduk. Başka bir projeyle ilgili her hücre, kendiniz kontrol edebilmeniz için bilginin geldiği dosyaya sabit bir commit'te bağlantı verir. Bir hücre yanlış veya güncel değilse lütfen [bir issue açın](https://github.com/GeiserX/CashPilot/issues).

## Karşılaştırılan projeler { #projects-compared }

| Proje | Neyi kontrol ettik | 2026-12-09 tarihindeki yıldızlar | Lisans |
|---|---|---|---|
| [money4band][m4b-tree] | 5.0.0 sürümü, etiket commit'i `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | 3.0.0-beta.10 sürümü, etiket commit'i `79f0193` (2026-12-04), ayrıca README'nin kapalı ikili dosyası hakkındaki iddiaları | 245 | Tescilli, [kendi lisansı v1.4][igm-license] |
| [InternetIncome][ii-tree] | `91c3389` üzerindeki `main` (2026-12-07) | 259 | LICENSE dosyası yok. [README][ii-license] orijinalin kopyalanmasına izin verir ve değiştirilmiş kopyaların dağıtılmasını yasaklar |
| [CashFactory][cf-tree] | `0ff4bd0` üzerindeki `main` (2025-04-08) | 410 | [LICENSE][cf-license-file] dosyası GPL-3.0'dır, ancak [README][cf-license] değiştirilmiş kopyaların dağıtılmasını yasaklar |
| [home-assistant-passive-income][ha-tree] (HA eklentileri) | 2.0.6 sürümü, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | `main` üzerindeki güncel katalog: sütunundaki sayılar otomatik üretilir, bu yüzden her katalog değişikliğiyle değişir | 91 | GPL-3.0 |

money4band'in kontrol ettiğimiz sırada iki kod hattı vardı. Varsayılan dalı `main` (`3bfafb1`) 4.x kodunu tutuyordu ve 5.0.0 sürümü ayrı bir geçmişten derlenmişti. O zamandan beri `main` 5.x'e geçti. Şu anda `de001e9` (2026-11-23) üzerinde, 5.1.2 sürümünden üç commit sonra. Bu sayfa 5.0.0 sürümünü karşılaştırır.

IGM'nin web arayüzü, filo yönetimi ve kurulum ikili dosyası kapalı kaynaktır ve deposunda yer almaz. Bir hücre bunlara dayandığında "README iddia ediyor" der ve README satırına bağlantı verir. IGM sütunundaki diğer her şey depodaki kabuk betiklerinden ve compose dosyalarından gelir.

Dışarıda bırakılanlar: [earning-machine](https://github.com/jf-m/earning-machine) ve [passiveMachine](https://github.com/Xpl0itU/passiveMachine) projelerinde 2024'ten beri hiç commit yok. Bir GitHub araması, birden fazla uygulama çalıştıran ve bakımı süren başka bir şey bulamadı; yalnızca tek uygulamalı imajlar buldu.

## Kısa sürüm { #short-version }

- **InternetIncome, money4band, IGM ve v1.69.0'dan beri CashPilotClub, proxy'ler üzerinden birçok IP'de kazanç elde edebilir.** İlk üçü her uygulamayı proxy başına bir kez çalıştırır ve proxy'ler InternetIncome'un ana özelliğidir. CashPilotClub, bir worker'da zaten dağıtılmış bir hizmetin ek kopyalarını, her biri bir SOCKS5, HTTP CONNECT veya Tailscale exit-node proxy'si üzerinden olacak şekilde çalıştırır ([proxy kopyaları](proxies.md)).
- **InternetIncome 25 uygulama, IGM 20 uygulama, CashPilotClub'un worker'ı ise <!-- n:docker -->31<!-- /n --> uygulama başlatır.** CashPilotClub toplamda daha fazla hizmeti izler (<!-- n:live -->63<!-- /n -->), çünkü çalıştırmadığı tarayıcı eklentisi, masaüstü ve GPU hizmetlerini de takip eder. v1.64.0'dan beri adını verdiğiniz herhangi bir imajı [özel hizmet](custom-services.md) olarak da çalıştırabilir.
- **money4band ve IGM günlük ödülleri sizin için talep eder, CashPilotClub ise etmez.** money4band ve IGM uygulama imajlarını Watchtower ile güncel tutar. money4band'de Docker soketini Watchtower tutar. IGM'de Watchtower, IGM Guard onu geçirdikten sonra bir soket proxy'si üzerinden çalışır; Guard kapalıyken ise soketi kendisi tutar. v3.2.1'den beri CashPilotClub'un, soket proxy'si üzerinden çalışan kendi günlük kontrolü vardır. Yeni kurulumlar kendiliğinden güncellenir, yükseltilmiş kurulumlar ise kontrol kapalı olarak başlar. Digest ile sabitlenmiş imajları atlar. Yeni bir derleme başarısız olduğunda eski konteyneri yeniden başlatır ve bu da başarısız olursa size bildirir.
- **Burada sağlayıcı hesaplarınızdan bakiye okuyan ve geçmiş tutan tek proje CashPilotClub'tur.** money4band 5.0.0, hesaplarınızdan değil kendi kataloğundan tahminler gösterir. Diğerleri her sağlayıcının panosuna bağlantı verir.
- **Burada birçok sunucu için tek bir arayüzü olan tek açık kaynaklı proje CashPilotClub'tur.** IGM'nin README'si filo yönetimi iddia eder, ancak o kod kapalı ikili dosyasındadır.
- **CashPilotClub (v1.70.0'dan beri) ve IGM (3.0.0-beta.10'dan beri, 2026-12-04) kazanç uygulaması konteynerlerini varsayılan olarak, bazı sınırlarla, LAN'ınızdan uzak tutar.** IGM'de varsayılan ayar, yeni kurulumları ve henüz hiçbir IGM uygulaması olmayan kurulumları kapsar. Zaten IGM uygulamaları çalıştıran bir kurulumda, siz IGM Guard'ı açana kadar kapalı kalır ([sürüm notları][igm-release], [kod][igm-guard-mode]). CashPilotClub'da yeni kurulumlarda ve Docker'ın varsayılan köprüsünde hiçbir kazanç uygulaması olmayan yükseltilmiş kurulumlarda açıktır. Kazanç uygulamaları zaten o köprüde bulunan yükseltilmiş bir kurulum, siz yalıtımı açana kadar onları orada tutar; `CASHPILOT_CONTAINER_NETWORK` içinde adını verdiğiniz bir ağ ise CashPilotClub'dan bariyer almaz ([yalıtım](isolation.md#modes)). 2.0.7'den beri Mysterium da bariyerin arkasında çalışır; 2.0.6 ve öncesiyle dağıtılmış bir düğüm, siz onu yeniden dağıtana kadar bariyersiz olarak ana makinenin ağında kalır ([bariyerin arkasında Mysterium](mysterium-fence.md)).
- **Buradaki diğer tüm projeler, 2026'da bant genişliği paylaşımını sonlandıran IPRoyal Pawns'u hâlâ başlatır ([Pawns][pawns-end]).** IGM hâlâ 5, InternetIncome 4, money4band 5.0.0 3 (5.1.2'de 1), CashFactory 2 ve HA eklentileri 1 ölü sağlayıcı sunar ([aşağıdaki satır](#side-by-side)). CashPilotClub bakımı süren bir katalog tutar: ölü olarak işaretlediği her sağlayıcıyı gizler ve dağıtmayı reddeder. Çoğunun nedenini [Sonlandırılan hizmetler](discontinued-services.md) sayfası açıklar. Haftalık bir kontrol, artık çalışmayan sağlayıcı bağlantılarını arar ([iş akışı][cp-liveness]).

## Yan yana { #side-by-side }

CashPilotClub sütunu bir sürümü değil, `main` üzerindeki güncel kataloğu anlatır: sayıları katalogdan otomatik üretilir, bu yüzden iki sürüm arasında henüz yayımlanmamış kodu anlatıyor olabilirler. Sütunun her hücresi kısadır; ayrıntılar ve kod bağlantıları [tablonun altındaki notlarda](#cashpilot-notes) yer alır. Diğer sütunlar yukarıdaki tablodaki commit'leri anlatır.

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | HA eklentileri |
|---|---|---|---|---|---|---|
| Başlatabildiği uygulamalar ([nasıl saydığımıza](#how-we-counted) bakın) | <!-- n:docker -->31<!-- /n --> tanesini worker çalıştırır, ayrıca [özel imajlar](custom-services.md); toplamda <!-- n:live -->63<!-- /n --> izlenen | 15 ([katalog][m4b-catalog]). README 35 der, bu sayı topluluk uygulamalarını ve bırakılmış uygulamaları [içerir][m4b-readme-35] | 20 ([apps.json][igm-apps]) | 25 ([betik][ii-script]) | 11 ([compose dosyası][cf-compose]) | 10 ([eklenti klasörleri][ha-tree]) |
| Hâlâ başlattığı ölü sağlayıcılar ([nasıl saydığımıza](#how-we-counted) bakın) | Yok. Ölü, bozuk veya bırakılmış olarak işaretlenen bir sağlayıcı gizlenir ve dağıtımda reddedilir ([kod][cp-undeployable]) | 15 uygulamadan 3'ü: IPRoyal Pawns, BearShare ve PacketShare ([katalog][m4b-catalog]). 5.1.2 sürümü BearShare ve PacketShare'i bıraktı, Pawns'u ise hâlâ başlatır ([5.1.2][m4b-512-pawns]) | `apps.json` içindeki 20 uygulamadan 5'i: Pawns, Peer2Profit, SpeedShare, GagaNode ve WizardGain ([uygulamalar][igm-apps]). Compose dosyaları ayrıca hâlâ BearShare ve PacketShare'i tanımlar, toplamda 7 ([compose][igm-bearshare], [compose][igm-packetshare]) | 25 uygulamadan 4'ü: Pawns, PacketShare, Peer2Profit ve WizardGain ([betik][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain]). Depin bloğu ayrıca, düğüm ödülleri Ağustos 2025'te sona eren Gradient'te oturum açar ([betik][ii-depin]) | 11 uygulamadan 2'si: Pawns ve Peer2Profit ([compose][cf-dead]) | 10 uygulamadan 1'i: Pawns ([eklenti][ha-pawns]) |
| Nasıl kurulur | Docker Compose: bir arayüz ve her sunucuda bir worker ([filo](fleet.md)) | Bir compose dosyası yazan Python CLI veya önceden derlenmiş bir ikili dosya ([sürüm][m4b-tree]) | `curl \| sh` kurucusu ([README][igm-install]); kapalı bir ikili dosya indirir ve onu yalnızca aynı sürümdeki bir SHA256SUMS dosyasına karşı kontrol eder ([kurucu][igm-installer-sums]) | `sudo docker run` çağıran 1.788 satırlık tek bir bash betiği ([betik][ii-script]) | Statik bir compose dosyası ve sudo ile çalıştırılan `setup.sh` ([kurulum][cf-setup]) | Bir Home Assistant eklenti deposu; Home Assistant OS veya Supervised gerektirir |
| Birçok sunucu, tek görünüm | Evet ([filo](fleet.md)) | Hayır, cihaz başına bir yığın | README evet der, kapalı ikili dosyada ([README][igm-features]) | Hayır | Hayır | Hayır |
| Birçok proxy veya IP | Evet, SOCKS5, HTTP CONNECT veya Tailscale exit-node proxy'leri üzerinden ([proxy kopyaları](proxies.md), [notlar](#cashpilot-notes)) | Evet ([README][m4b-features], [kod][m4b-multiproxy]) | Evet ([README][igm-features], [compose][igm-proxy]) | Evet, ana özelliği ([README][ii-readme-top]) | Hayır | Hayır |
| Kazançlar | <!-- n:collectors -->21<!-- /n --> toplayıcı sağlayıcılardaki hesaplarınızdan bakiye okur ve geçmiş tutar | Hesap verisinden değil, katalog aralıklarından tahminler ([kod][m4b-earnings]) | Betiklerde bulunamadı | Yok | Yok | Yok |
| Ödemeler | Bir bakiye düştüğünde bir ödeme önerir ve siz onayladığınızda kaydeder ([şema][cp-payouts]) | Yok | Yok | Yok | Yok | Yok |
| Günlük ödül talebi | Hayır | Evet, yan konteynerler ([README][m4b-features]) | Evet ([README][igm-features], [compose][igm-sidecars]) | Hayır | Hayır | Hayır |
| Diskteki kimlik bilgileri | Arayüzün veritabanında şifrelenmiş (Fernet). v3.1.0'dan beri anahtar veri klasörünün dışında, bir Docker secret olarak veya bir gizli bilgi yöneticisinden alınarak tutulabilir ([notlar](#cashpilot-notes)) | Şifrelenmiş (Fernet); anahtar dosyası veri dizininde durur ([kod][m4b-crypto]) | Şifrelenmiş (openssl ile AES-256); anahtar dosyası kasanın yanında durur ([kod][igm-encryptor]) | `properties.conf` içinde düz metin; bazı parolalar `docker run` argümanları olarak geçirilir ([betik][ii-password-arg]) | `.env` içinde düz metin ([dosya][cf-env]) | Supervisor tarafından `/data/options.json` içinde saklanan eklenti seçenekleri ([HA belgeleri][ha-options]) |
| Kazanç uygulaması konteyner ayarları | Kataloğun verdikleri dışındaki yetkiler kaldırılır; `no-new-privileges`, bir pids sınırı; ayrıcalıklı mod reddedilir ([notlar](#cashpilot-notes)) | Ayrıcalıklı olmayan her hizmette `no-new-privileges` ([kod][m4b-nnp]); proxy konteyneri `NET_ADMIN` ile ayrıcalıklıdır ([şablon][m4b-tun]) | Uygulama hizmetlerinde hiçbir şey ayarlanmamış; Mysterium `NET_ADMIN` alır ([compose][igm-hosting-myst]); proxy konteyneri `no-new-privileges` ve bir pids sınırıyla `NET_ADMIN` alır ([compose][igm-proxy]) | Ebesucher `seccomp=unconfined` ile çalışır ([betik][ii-seccomp]); proxy konteynerleri ve Mysterium `NET_ADMIN` alır | Hiçbir şey ayarlanmamış | Hiçbir eklenti ayrıcalıklı mod, ana makine ağı veya Docker API erişimi istemez ([örnek yapılandırma][ha-config]) |
| Docker soketinin bağlandığı yer | Her çağrıyı filtreleyen soket proxy'si ve daha eski bir kurulumu taşıdığınızda tek seferlik bir konteyner ([notlar](#cashpilot-notes)) | Watchtower ([şablon][m4b-watchtower]) | Yeni kurulumlarda varsayılan olduğu gibi IGM Guard açıkken: iç bir ağ üzerinde, Watchtower'ın çağırdığı bir soket proxy'si (sockguard) ([compose][igm-sockguard]). Bu geçiş başarısız olursa IGM bunu bildirir ve Watchtower ham soketi tutmaya devam eder ([kod][igm-guard-switch]). Guard kapalıyken: ham soketle Watchtower ([compose][igm-watchtower-raw]). Watchtower'ın kök dosya sistemi salt okunurdur ve `no-new-privileges` ayarlar ([compose][igm-watchtower]) | Dört yeniden başlatma yardımcı konteyneri ([betik][ii-sock-helper]) ve Watchtower ([betik][ii-watchtower]) | Tüm arayüzlerde 8000, 9000 ve 9443 portlarında yayımlanan Portainer ([compose][cf-portainer]) ve iki Watchtower ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | Yok |
| İmaj etiketleri | Worker'ın dağıtabildiği her katalog kazanç uygulaması imajı (<!-- n:digest_pinned -->31<!-- /n --> / <!-- n:docker -->31<!-- /n -->) digest ile sabitlenmiştir ve bunu bir test kontrol eder ([test][cp-pin-test]). Bir [özel hizmet](custom-services.md), digest'i olmayan bir etiket kullanabilir | 15 uygulama imajının tümü `:latest` kullanır ([örnek][m4b-image]); proxy konteyneri v2.6.0'a, Watchtower `:1` etiketine sabitlenmiş | Çoğunlukla etiket yok, bu yüzden Docker `latest` kullanır ([compose][igm-hosting]). Birkaç uygulama `apps.json` dosyasından bir etiket alır; örneğin her platformda EarnApp'in `:alpine` etiketi ve Traffmonetizer'ın ARM etiketleri ([uygulamalar][igm-apps]) | Çoğunlukla `:latest` ([örnek][ii-seccomp]); EarnApp `:lite`, Honeygain amd64'te proxy üzerinden çalışırken 0.6.6'ya sabitlenmiş ([betik][ii-honeygain]), ARM'de Traffmonetizer için mimariye özel etiketler; Watchtower `:nightly` | EarnApp `:lite` dışında `:latest` veya etiket yok ([compose][cf-compose]) | Eklenti başına bir sürüm, günlük bir CI işiyle yükseltilir ([iş akışı][ha-bump], [örnek][ha-dockerfile]) |
| Uygulama imajı güncellemeleri | v3.2.1'den beri filo, makine veya uygulama başına ayarladığınız günlük bir kontrol: kapalı, yalnızca bildir veya otomatik güncelle. Yeni kurulumlar otomatik güncelle ile, yükseltilmiş kurulumlar kapalı ile başlar. Digest ile sabitlenmiş imajlar atlanır. 2 dakika içinde başarısız olan yeni bir konteynerin yerine eski konteyner getirilir ve eski konteyner başlamazsa size bildirilir ([imaj güncellemeleri](image-updates.md), [kod][cp-image-updates]) | Watchtower ([şablon][m4b-watchtower]) | 4 saatte bir Watchtower ([compose][igm-watchtower]) | Açarsanız günde bir kez Watchtower ([betik][ii-watchtower]) | Her biri tek bir uygulamayla sınırlı iki Watchtower, PacketStream ([compose][cf-watchtower-ps]) ve EarnFM ([compose][cf-watchtower-efm]); diğer 9 uygulama güncellenmez | Home Assistant'ın eklenti güncellemeleri |
| LAN yalıtımı | Yeni Docker kurulumlarında varsayılan olarak açık, Podman'da değil ([yalıtım](isolation.md#lan-isolation-by-default), [notlar](#cashpilot-notes)) | LAN'ı engellemeyen kendi köprü alt ağı ([yapılandırma][m4b-subnet]) | IGM Guard, 3.0.0-beta.10'dan beri yeni kurulumlarda varsayılan olarak açık. Bir güvenlik duvarı tablosu özel aralıkları, tailnet aralığını, link-local meta verilerini ve ana makineye giden trafiği düşürür ([kod][igm-guard]). Zaten IGM uygulamaları çalıştıran bir kurulumda siz açana kadar kapalı kalır ([kod][igm-guard-mode], [sürüm notları][igm-release]) | Bulunamadı | Bulunamadı | Bulunamadı |
| ARM | arm64 arayüz ve worker, her dağıtımdan önce platform kontrolüyle ([ARM](arm.md)) | arm64 ve armv7 ikili dosyaları ([sürüm][m4b-release]) | README amd64 ve arm64'ü, sınırlı olarak arm32'yi iddia eder ve QEMU'yu kurar ([README][igm-arch]) | Yalnızca amd64 için olan imajlarda binfmt emülasyonu gerektirir ([README][ii-arm]) | README, Raspberry Pi'de çalışmadığını söyler ([README][cf-raspberry]) | Eklentiye göre değişir; ProxyRack yalnızca amd64'tür ([yapılandırma][ha-proxyrack]) |
| Arayüz | Web arayüzü, ayrıca Desktop, Android, MCP ve Home Assistant istemcileri | CLI, menüler ve varsayılan olarak 127.0.0.1'e bağlı yerel bir web panosu ([kod][m4b-bind]) | CLI, menüler ve README'ye göre LAN'dan ulaşılabilen 4747 portunda bir web arayüzü ([README][igm-webui]) | Yok, bir betik | 80 portunda bir yer imleri sayfası ve Portainer ([README][cf-ui]) | Home Assistant eklenti paneli |
| En son sürüm | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20. Bu sayfa 5.0.0'ı karşılaştırır | 3.0.0-beta.10, 2026-12-04 | Sürümlenmiş yayın yok | v1.10, 2024-07-17 | 2.0.10, 2026-11-17. Bu sayfa 2.0.6'yı karşılaştırır |
| Uygulamalar dışındaki dışa giden çağrılar | Güncelleme kontrolü, genel IP sorgusu, döviz kurları ve zincir üstü bakiyeler ([notlar](#cashpilot-notes)) | Güncelleme kontrolü için GitHub sürümleri ([kod][m4b-updater]); imaj etiketlerini kontrol etmek için Docker Hub ve ghcr.io ([kod][m4b-registry]); IP kontrolünü çalıştırdığınızda genel IP'niz için `api.ipify.org`, `ifconfig.me` veya `icanhazip.com` ve IP puanları için düz HTTP üzerinden `ip-api.com` ([kod][m4b-ipscore]) | GitHub sürümleri ([kod][igm-version]); genel IP'niz için `api.ipify.org`, `ifconfig.me` veya `icanhazip.com` ([kod][igm-ifconfig]); IP puanları için düz HTTP üzerinden `ip-api.com` ([kod][igm-ipscore]). Kapalı ikili dosya kontrol edilmedi | Bulunamadı | Bulunamadı | Bulunamadı |

### CashPilotClub sütunuyla ilgili notlar { #cashpilot-notes }

- **Birçok proxy veya IP.** v1.69.0'dan beri CashPilotClub, bir worker'da zaten dağıtılmış bir hizmetin ek kopyalarını, her birini kendi proxy'si üzerinden çalıştırır. SOCKS5 ve HTTP CONNECT yalnızca TCP taşır: tünel dışarıya yalnızca proxy'nin portuna giden TCP'yi bırakır, bu yüzden SOCKS5 UDP aktarımları düşürülür. Bir Tailscale exit node UDP de taşır. Kazanç uygulaması, bir tünel konteynerinin ağ ad alanını paylaşır ([kod][cp-proxy-deploy]). Bu ad alanı dışarıya yalnızca loopback'i, tüneli ve tünelin proxy'ye kendi bağlantısını bırakır: adresine ve portuna TCP ya da tailscaled'in işaretli paketleri ([tünel güvenlik duvarı][cp-tunnel-fw]). v3.2.1'den beri `NET_ADMIN`, `NET_RAW` veya `/dev/net/tun` sahibi olan bir kopya, iç bir ağ üzerinde kendine ait bir ad alanı alır; bu ağın dışarıya tek çıkışı bir geçittir. Geçit bu kuralları kendi ad alanında, kopyanın erişemeyeceği yerde uygular ([yalıtılmış tüneller](proxies.md#copies-that-need-net_admin-or-net_raw)). Bu yüzden ölü bir proxy, trafiğini sızdırmak yerine kazanç uygulamasını durdurur ([nasıl çalışır](proxies.md#how-it-works)). Bir hizmet ana makine ağı, yayımlanmış portlar, bir GPU, `/dev/net/tun` dışında bir ana makine cihazı ya da `SYS_ADMIN` gerektirdiğinde ya da koşulları proxy'leri veya konteynerleri yasakladığında proxy üzerinden çalışamaz. Bir kopya ayrıca orijinalle bir ana makine klasörünü paylaşamaz. v3.2.1'den beri `NET_ADMIN`, `NET_RAW` ve `/dev/net/tun`, sahip her birinin kutusunu işaretledikten sonra çalışır; öncesinde her biri reddediliyordu. Koşulları hesabı askıya alabilen bir hizmet (Honeygain) önceden çalışıyordu, artık onun için de bir işaret gerekir. Bu yüzden v3.2.1'den beri <!-- n:docker -->31<!-- /n --> kazanç uygulamasının <!-- n:noproxy -->15<!-- /n --> tanesi yalnızca sunucunun kendi IP'sinden kazanır ([neler çalışamaz](proxies.md#what-cannot-run-through-a-proxy)).
- **Kazançlar.** Bazı toplayıcılar tarayıcınızdan kopyalanmış bir çerez veya belirteç gerektirir ve bunların bazılarının süresi dolar. Hangileri olduğunu her hizmetin rehberi söyler.
- **Diskteki kimlik bilgileri.** Varsayılan olarak arayüz, şifreleme anahtarı dosyasını veritabanıyla aynı veri biriminde tutar ([kod][cp-fernet]). v3.1.0'dan beri `CASHPILOT_ENCRYPTION_KEY_FILE` anahtarı bu birimin dışına, örneğin bir Docker secret'a veya bir gizli bilgi yöneticisine taşır. Bu durumda arayüz, saklanan kimlik bilgilerinin hiçbirini çözemeyen bir anahtarla başlamayı reddeder ([rehber](encryption-key.md)). Kazanç uygulaması kimlik bilgileri her worker'a konteyner ortam değişkenleri olarak ulaşır, bu yüzden varsayılan olarak o worker'ın Docker yapılandırmasında düz metindir (`docker inspect`). v3.1.0'dan beri `CASHPILOT_EARNER_SECRETS=file` ile worker, çoğu katalog kazanç uygulamasının parolalarını bu yapılandırmanın dışında tutar ([rehber](earner-secrets.md)).
- **Kazanç uygulaması konteyner ayarları.** Worker tüm yetkileri kaldırır, sonra katalogun hizmet için listelediklerini geri ekler. `no-new-privileges` ve bir pids sınırı ayarlar ve ayrıcalıklı konteynerleri reddeder ([kod][cp-hardening], [kod][cp-privileged], [güvenlik varsayılanları](security-defaults.md)). Mysterium, bariyerli köprüde kendi ağ ad alanında `NET_ADMIN`, `SETUID` ve `SETGID` ile, digest ile sabitlenmiş bir imajla çalışır ([katalog][cp-myst]). İsteğe bağlı bir gVisor çalışma zamanı, kullanıcı alanında çalışan bir çekirdek ekleyebilir ([çalışma zamanları](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **Docker soketi.** v1.71.0'dan beri worker'da soket yoktur. Soketi soket proxy'si tutar: sockguard politikası imajın içine gömülü olan `drumsergio/cashpilot-socket-proxy` ([compose][cp-sock]). Asıl denetim onun filtrelemesidir. `:ro` bağlaması ise bir denetim değildir, çünkü bir Unix soketinin salt okunur bağlanması yine de Docker API'sinin tamamına izin verir. Worker, ayrıcalıklı konteynerleri, `/` veya soketin bağlanmasını ve katalogdakilerin dışındaki yetkileri veya cihazları reddeden filtrelenmiş bir kopya alır ([soket proxy'si](security-defaults.md#docker-socket-proxy)). Bir kazanç uygulaması soketi hiçbir zaman almaz ([kod][cp-mounts]). sockguard 2.4.10'dan beri proxy, listelenmiş bir ana makine yolunu yalnızca kendisi olarak bağlar; bu yüzden izin verilen bir klasöre yerleştirilen bir sembolik bağlantı hiçbir yere götürmez. v4.0.2'den beri de `cashpilot-socket-proxy`, `CASHPILOT_PROXY_BIND_MOUNTS` ve `CASHPILOT_COMPOSE_DIR` içindeki iç içe geçmiş yolları başlangıçta reddeder ([ayrıntılar](security-defaults.md#docker-socket-proxy)). TrueNAS ve Cosmos listelemeleri ve proxy şablonundan önce kurulmuş bir Unraid worker'ı, worker'a hâlâ ham soketi bağlar ([uygulama mağazaları](app-stores.md)).
- **LAN yalıtımı.** v1.70.0'dan beri yeni kurulumlarda ve Docker'ın varsayılan köprüsünde hiçbir kazanç uygulaması olmayan yükseltilmiş kurulumlarda varsayılan olarak açık. Worker kazanç uygulamalarını kendi köprüsüne koyar ve bu köprü için bir güvenlik duvarı tablosu yazar ([kod][cp-fence]). Tablo özel aralıkları, tailnet aralığını, bulut meta verilerini, ana makinenin bağlı alt ağlarını ve ana makinenin kendisini düşürür. Genel IP algılama açıkken evin genel IP'sini de düşürür ([yalıtım](isolation.md#lan-isolation-by-default)). Kazanç uygulamaları zaten varsayılan köprüde bulunan yükseltilmiş bir kurulum, siz **Turn on isolation** (Yalıtımı aç) düğmesine basana kadar orada kalır. `CASHPILOT_ISOLATION=off` yalıtımı kapatır. `CASHPILOT_CONTAINER_NETWORK` ayarlıyken CashPilotClub o ağ için bariyer yazmaz ve güvenlik duvarı kuralları size kalır. Podman'da bariyer yoktur ve filo sayfası bunu belirtir ([modlar](isolation.md#modes), [kod][cp-fence-mode]). 2.0.7'den beri Mysterium da bariyerlidir. 2.0.6 ve öncesiyle dağıtılmış bir düğüm, siz onu yeniden dağıtana kadar ana makinenin ağında kalır ([bariyerin arkasında Mysterium](mysterium-fence.md)). Bir kontrol, kazanç uygulamalarının nelere ulaşabildiğini gösterir ([kontrol](isolation-check.md)).
- **Dışa giden çağrılar.** Uygulamaların kendileri dışında CashPilotClub şunları çağırır:
    - Güncelleme kontrolü için günde bir kez GitHub sürümleri (`CASHPILOT_UPDATE_CHECK=off` bunu durdurur, [kod][cp-update]).
    - Her worker'dan saatte bir kez, kendi genel IP'si için `api.ipify.org`, `ifconfig.me` veya `icanhazip.com` (`CASHPILOT_EGRESS_DETECT=off` bunu durdurur, [kod][cp-egress]).
    - Döviz kurları için CoinGecko ve Frankfurter ([kod][cp-rates]).
    - [Zincir üstü bakiyeler](onchain.md) için mempool.space, api.kaspa.org ve herkese açık Ethereum, Ethereum Classic, Polygon ve Solana RPC düğümleri.
    - CashPilotClub'un ağ adı tablosu için iptoasn.com; en fazla haftada bir kez, bir worker'da [etkinlik](activity.md#network-names-and-countries) açıkken veya IP kontrolleri kapalı değilken ([kod][cp-ipgeo]).
    - [IP kalitesi](ip-quality.md) listeleri için GitHub (raw.githubusercontent.com), check.torproject.org ve spamhaus.org; en fazla günde bir kez (Tor listesi 6 saatte bir). Hiçbir çıkış adresi gönderilmez. Settings → IP checks → Off (Ayarlar → IP kontrolleri → Kapalı) bunları durdurur.
    - proxycheck.io, api.ipapi.is ve api.abuseipdb.com; yalnızca sahip IP kontrollerini çevrimiçi olarak ayarladığında. Her biri, kontrol ettiği çıkış adresini alır ([IP kalitesi](ip-quality.md#the-online-services)).
    - Toplayıcılar için her sağlayıcı.

    Pano, yazı tiplerini ve Chart.js'yi kendisi sunar, bu yüzden bir sayfa görüntüleme hiçbir CDN'i çağırmaz.

Okuduğumuz kodda projelerin hiçbiri kullanım telemetrisi göndermiyor. IGM'nin kapalı ikili dosyası okunamadı.

Buradaki her proje uygulama kimlik bilgilerini konteynerlere ortam değişkenleri olarak geçirir; InternetIncome bazılarını komut argümanları olarak da geçirir. Bu yüzden uygulamaları çalıştıran ana makinede bunlar Docker'ın konteyner yapılandırmasında (`docker inspect` içindeki `Env` ve `Args`) düz metindir ve Docker erişimi olan herkes tarafından okunabilir. v3.1.0'dan beri CashPilotClub, isteğe bağlı olarak çoğu katalog kazanç uygulamasının parolalarını bu yapılandırmanın dışında tutabilir (CashPilotClub notlarına bakın). "Diskteki kimlik bilgileri" satırı yalnızca saklanan kopyayı anlatır.

## Nasıl saydık { #how-we-counted }

- **CashPilotClub.** Katalogda durumu active veya beta olan ve bir Docker imajı bulunan hizmetler; GPU işlem gücü ve madencilik havuzları sayılmaz. Bu sayfadaki sayı `cashpilot-tools-catalog generate-readme-tables` betiğinden gelir ve sayı kayarsa CI başarısız olur.
- **money4band 5.0.0.** `config/catalog/supported/` içinde uygulama başına bir JSON dosyası: 15. README'deki "35 apps" varsayılan olarak kapalı olan topluluk kataloğunu ([yapılandırma][m4b-community]), Docker imajı olmayan uygulamaları ve bırakılmış uygulamaları da sayar.
- **IGM.** `apps.json` içindeki girdiler: 20, hepsi etkin. Proxy konteyneri, Watchtower ve talep yan konteynerleri sayılmaz.
- **InternetIncome.** `internetIncome.sh` içindeki proxy ve Watchtower blokları dışındaki her `# Starting ... container` yorum bloğu: 26. Ebesucher'in Chrome ve Firefox blokları tek bir uygulamadır; aynı EarnFM hesabını kullanan EarnFM ve EarnFM Fleetshare de öyle. Depin uzantıları bloğu Grass ve Gradient'i ([betik][ii-depin]), yani iki uygulamayı başlatır. Toplam 25. README tablosu, bazılarında yalnızca kayıt bağlantısı olan 30 uygulama listeler.
- **CashFactory.** `docker-compose.yml` içindeki kazanç hizmetleri: 11. Portainer, web sunucusu ve iki Watchtower sayılmaz. Bir hizmet yorum satırına alınmıştır.
- **HA eklentileri.** Yapılandırma dosyası olan eklenti klasörleri: 10. Dokuzu `config.yaml`, EarnFM ise `config.yml` kullanır ([EarnFM][ha-earnfm]).
- **Ölü sağlayıcılar.** Bir sağlayıcı, [sonlandırılan hizmetler](discontinued-services.md) sayfamız onu ölü olarak listelediğinde ölü sayılır. Pawns da sayılır: kendi sayfası artık bant genişliği paylaşımı sunmadığını söyler ([Pawns][pawns-end]). Her listeyi 2026-12-09 tarihinde kontrol ettik.

Her listedeki her uygulamanın hâlâ ödeme yapıp yapmadığını kontrol etmedik.

[m4b-tree]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28
[m4b-release]: https://github.com/MRColorR/money4band/releases/tag/5.0.0
[m4b-catalog]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported
[m4b-readme-35]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L114-L116
[m4b-features]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L98-L102
[m4b-multiproxy]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/multiproxy.py
[m4b-earnings]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/apps/earnings.py#L36-L48
[m4b-crypto]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/core/crypto.py#L20-L22
[m4b-nnp]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/compose_builder.py#L459-L462
[m4b-tun]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L54-L67
[m4b-watchtower]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L78-L97
[m4b-image]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported/HONEYGAIN.json
[m4b-subnet]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L362
[m4b-community]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L375-L381
[m4b-bind]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/api/server.py#L613-L624
[m4b-updater]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/updater.py#L165-L168
[m4b-registry]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/checker.py#L15-L16
[m4b-ipscore]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/ip_scorer.py#L24-L30
[m4b-512-pawns]: https://github.com/MRColorR/money4band/blob/eebbdd410131e4b0fd4c9f9d49f84dc60e6a0e3d/config/catalog/supported/IPROYALPAWNS.json

[igm-tree]: https://github.com/XternA/income-generator/tree/79f019398b3c5aceecd9a4c00431a21986f7a7e5
[igm-license]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/LICENSE
[igm-apps]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/apps.json
[igm-features]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L28-L37
[igm-install]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L49
[igm-webui]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L79
[igm-arch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L126-L132
[igm-installer-sums]: https://github.com/XternA/income-generator/blob/662225aa9ca009a991d1c6247a369ef20adc6850/install.sh#L291-L302
[igm-proxy]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.proxy.yml#L1-L48
[igm-sidecars]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.service.yml
[igm-hosting]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml
[igm-hosting-myst]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L105-L116
[igm-watchtower]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L1-L40
[igm-encryptor]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/encryptor.sh#L15-L22
[igm-version]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/version.sh#L8
[igm-ifconfig]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/network.sh#L8-L15
[igm-release]: https://github.com/XternA/income-generator/releases/tag/3.0.0-beta.10
[igm-sockguard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L41-L73
[igm-watchtower-raw]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.watchtower-raw.yml
[igm-guard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L149-L185
[igm-guard-mode]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L289-L307
[igm-guard-switch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L404-L410
[igm-bearshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L186-L198
[igm-packetshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.single.yml#L57-L70
[igm-ipscore]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/ip/ip-score.sh#L94-L97

[ii-tree]: https://github.com/engageub/InternetIncome/tree/91c33890e8c93899e16f9e6bf82e75d9ff42a89b
[ii-license]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L142-L145
[ii-readme-top]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L1-L6
[ii-arm]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L81-L85
[ii-script]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh
[ii-sock-helper]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L538
[ii-seccomp]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L562
[ii-password-arg]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1056
[ii-depin]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1068-L1080
[ii-pawns]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1007-L1025
[ii-packetshare]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1049-L1067
[ii-p2p]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1120-L1138
[ii-wizardgain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1194-L1212
[ii-honeygain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1095-L1100
[ii-watchtower]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1439-L1445

[cf-tree]: https://github.com/OlivierGaland/CashFactory/tree/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94
[cf-license-file]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/LICENSE
[cf-license]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L50-L53
[cf-raspberry]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L61
[cf-ui]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L46-L47
[cf-compose]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml
[cf-portainer]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L28-L36
[cf-watchtower-ps]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L131-L145
[cf-watchtower-efm]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L254-L268
[cf-env]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/.env#L25-L26
[cf-dead]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L83-L115
[cf-setup]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/setup.sh#L12

[ha-tree]: https://github.com/bvlinsky/home-assistant-passive-income/tree/bf4b9f4558a06fef28154cde51d2aff087713b0e
[ha-config]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/config.yaml
[ha-proxyrack]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/proxyrack/config.yaml
[ha-dockerfile]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/Dockerfile#L1
[ha-bump]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/.github/workflows/update-addon-versions.yml#L5
[ha-pawns]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/pawns/config.yaml
[ha-earnfm]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/earnfm/config.yml
[ha-options]: https://developers.home-assistant.io/docs/add-ons/configuration#options--schema

[cp-payouts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L541-L557
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L51
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/orchestrator.py#L1534-L1541
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1977-L1978
[cp-mounts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1586-L1631
[cp-myst]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/services/bandwidth/mysterium.yml#L25-L27
[cp-pin-test]: https://github.com/GeiserX/CashPilot/blob/02664c39a36d04c1555bfda169f478323d6d48e3/tests/test_catalog_image_pins.py#L16-L46
[cp-sock]: https://github.com/GeiserX/CashPilot/blob/4e205e8f02b812ee9dc2d72e4b3f5622f2d4322b/docker-compose.yml#L146-L205
[cp-update]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/update_check.py#L46-L56
[cp-rates]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/exchange_rates.py#L125-L145
[cp-egress]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L373-L380
[cp-proxy-deploy]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/proxy_tunnel.py#L1145
[cp-tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/tunnel/cp-tunnel#L1-L27
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L103-L125
[cp-fence-mode]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L29-L52
[cp-ipgeo]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/ipgeo.py#L1-L40
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-undeployable]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/app/constants.py#L50-L54
[cp-liveness]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/.github/workflows/catalog-liveness.yml#L1-L10

[pawns-end]: https://pawns.app/llm-info/
