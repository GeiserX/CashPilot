---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

## Açıklama { #description }

MystNodes (Mysterium Network), blok zinciri teknolojisi üzerine kurulu merkeziyetsiz bir VPN ve proxy ağıdır. Kullanıcılara VPN, proxy ve veri kazıma hizmetleri sağlayan bir düğüm çalıştırarak MYST token'ları kazanırsınız. NET_ADMIN, SETUID ve SETGID yetkileri ile bir TUN aygıtı gerektirir; bunları bariyerli kazanç uygulaması köprüsündeki kendi ağ ad alanında kullanır. Düğüm yönetimi için yerleşik bir web arayüzü içerir. Hem konut hem de VPS bağlantılarında çalışır, ancak referans bonusu yalnızca konut IP'sindeki düğümler için ödenir.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Aylık aralık | $0 - $10 (tahmin) |
| Başına | cihaz |
| Asgari ödeme | 5 MYST |
| Ödeme sıklığı | Bir düğümde her 5 MYST ödenmemiş bakiye biriktiğinde otomatik zincir üstü uzlaştırma |
| Ödeme yöntemleri | Kripto |

> Kazançlar MYST token'ıdır. Konut IP'leri önemli ölçüde daha fazla kazandırır. Yönetim için 4449 portundaki düğüm WebUI'si yalnızca üzerinde çalıştığı makinede yayımlanır (127.0.0.1); başka bir makineden önce bir SSH tüneli açın (`ssh -L 4449:127.0.0.1:4449 <host>`, ardından `http://127.0.0.1:4449` adresine gidin) veya önüne bir ters proxy koyun (aşağıdaki **WebUI address** bölümüne bakın). VPS kabul edilir. Önemli: ilk çalıştırmadan sonra, zincir üstü kazançları bulut panonuza bağlamak için hak sahibi (settlement) cüzdanınızı düğüm WebUI'si veya CLI üzerinden mystnodes.com hesabınızla eşleşecek şekilde ayarlayın.

> **Genel IP başına bir düğüm.** Mysterium, genel IP adresi başına yalnızca bir etkin düğüme kesin olarak izin verir. Aynı IP'deki ek düğümler çevrimdışı görünür ve hiçbir şey kazandırmaz. Aynı ağda zaten bir Docker düğümü çalışıyorsa telefonda çalıştırmayın. Ek düğümler için ayrı genel IP'leri kullanın (ör. çift WAN, farklı konumlar). Fleet, zaten bir düğüm bulunan bir adresin arkasına ikinci düğüm dağıtılmadan önce uyarır.

> **Port yönlendirme önerilir.** Kazancı en üst düzeye çıkarmak için düğümün UDP aralığını yönlendirin; aşağıdaki **Port forwarding** bölümüne bakın. Yönlendirme olmadan birçok VPN ve proxy oturumu bağlanamaz, bu da geliri azaltır. Düğüm, CashPilotClub'ın bariyerli köprüsünde ya da güvenlik duvarı kurallarını sizin sağlamanız gereken kendi ağınızda (`CASHPILOT_CONTAINER_NETWORK`) çalışır (bkz. [Yalıtım](../isolation.md)) ve `NET_ADMIN`, `SETUID` ile `SETGID` yetkilerini kullanır.

## Para çekme { #cashing-out }

Basılacak bir düğme yoktur. Her düğüm, 5 MYST ödenmemiş bakiyeye ulaştığında Polygon üzerinde kendiliğinden uzlaştırma yapar ve yaklaşık %21'i ücretlere gider (%20 Hermes ücreti ve küçük bir işlem ücreti); böylece uzlaştırma başına hak sahibi cüzdanına yaklaşık 3,9 MYST ulaşır. Her düğümün TequilAPI'si uzlaştırmalarını /transactor/settle/history altında listeler. MystNodes'taki "total earnings" (toplam kazanç) değeri yalnızca son 30 günü kapsar; ne bakiyedir ne de tüm zamanların toplamıdır. MystNodes ödül programından gelen bonus MYST kendiliğinden uzlaştırılmaz: MystNodes yardım merkezine göre dağıtımdan sonraki 30 gün içinde Rewards sayfasından talep edin.

## Gereksinimler { #requirements }

| Gereksinim | Değer |
|-------------|-------|
| Konut IP'si | Hayır |
| Asgari bant genişliği | Yok |
| GPU gerekli | Hayır |
| Asgari depolama | Yok |
| Desteklenen platformlar | Docker, Windows, macOS, Linux, Android, Tarayıcı Uzantısı |

## Kurulum talimatları { #setup-instructions }

### 1. Hesap oluşturun { #1-create-an-account }

[MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE) üzerinden kaydolun.

<small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

### 2. Kimlik bilgilerinizi alın { #2-get-your-credentials }

Düğümün kendisi kimlik bilgisi gerektirmez ve iki ayarının da varsayılan değeri vardır. CashPilotClub, **Settings → Earnings collection** (Ayarlar → Kazanç toplama) altında hesap e-postanız ve parolanızla MystNodes'ta oturum açar; bakiye ve tüm zamanların kazanç değerleri, worker'ın okuduğu düğümün kendisinden gelir.

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilot }

CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **MystNodes** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. İki alanın da çalışan varsayılan değerleri olduğundan **Deploy MystNodes** düğmesine olduğu gibi tıklayabilirsiniz.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `mysteriumnetwork/myst`
- **Platformlar:** linux/amd64, linux/arm64, linux/arm/v7

### Ortam değişkenleri { #environment-variables }

| Değişken | Varsayılan | İşlevi |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | Düğümün WebUI'sinin (4449 portu) yayımlandığı ana makine adresleri. Virgülle ayrılır, boşluk içermez. |
| `UDP_PORTS` | `23000:23029` | Düğümün oturumlar için kullandığı UDP portları, `start:end` biçiminde. Aynı aralığı yönlendirin. 32768'in altında tutun (bkz. *Port forwarding*). Değiştirdikten sonra varsayılana dönmek için hizmeti o makineden kaldırın (veri birimi kalır) ve yeniden dağıtın. |

### Port yönlendirme { #port-forwarding }

Her oturum önce düğüme UDP aralığı üzerinden doğrudan ulaşmayı dener; ulaşamadığında,
birçok alıcının başaramadığı hole punching yöntemine döner. Düğüm yalnızca
`UDP_PORTS` içindeki aralığı kullanır (varsayılan `23000:23029`), bu yüzden tam olarak o
aralığı yönlendirin. Yönlendiricinizde tek bir kural oluşturun:

| Alan | Değer |
|---|---|
| Protokol | UDP |
| Harici portlar | 23000-23029 (`UDP_PORTS` değeriniz) |
| Dahili portlar | aynı, 23000-23029 |
| Dahili IP | Düğümü çalıştıran makinenin LAN adresi |

Bir aralık seçmeden önce
[UDP port aralığını seçme](../mysterium-fence.md#choosing-the-udp-port-range) bölümünü okuyun:
aralıktaki tek bir portun başka bir program tarafından tutulması düğümün başlamasını engeller ve
Linux'un geçici port aralığındaki bir aralık rastgele kullanıma alınabilir.
2.0.6 veya öncesiyle dağıtılmış bir düğümü taşıyor musunuz?
[Mysterium düğümünüzü bariyerin arkasına taşıma](../mysterium-fence.md) rehberini izleyin.

O makineye sabit bir LAN adresi verin (DHCP rezervasyonu); yoksa kiralama değiştiğinde kural
yanlış ana makineyi gösterir. UPnP çalışmaz: düğüm, yönlendiriciyi engelleyen LAN bariyerinin
arkasındadır; bu yüzden yönlendiriciden yönlendirme isteyemez. Aralığı elle yönlendirin.
DMZ son çaredir. Yönlendiricinin DMZ'si, kalan tüm gelen trafiği düğümün ana makinesine gönderir;
bu da o makinedeki diğer hizmetleri internete açabilir. DMZ'yi yalnızca dinleyen başka hizmeti
olmayan özel bir ana makinede veya düğümün UDP aralığı dışındaki gelen trafiği engelleyen bir
ana makine güvenlik duvarıyla kullanın.

Düğüm CashPilotClub'ın bariyerli köprüsünde çalışır ve worker aralığı makinede bire bir
yayımlar (`23000/udp` -> `23000/udp` vb.); bu yüzden yönlendiricideki kural, düğüm ana makinenin
ağını paylaşırkenkiyle aynıdır.

Aralığı 32768'in altında tutun. 32768 ile 60999 arasındaki portlar Linux'un geçici port aralığıdır: makinedeki herhangi bir program (bir DNS sorgusu, bir oyun istemcisi, bir tarayıcı) bunlardan birini kısa süreliğine tutabilir. Ana makinenin ağındayken düğüm kullanımdaki portu atlıyordu; ancak Docker aralığı bir bütün olarak yayımlar, bu yüzden kullanımdaki tek bir port düğümün başlatılmasını başarısız kılar. Ardından worker önceki düğümü geri getirir ve hangi portun kullanıldığını söyler.

Her oturum yaklaşık iki port kullandığından varsayılan 30 port aynı anda yaklaşık 15 oturum
taşır; bu da bir ev düğümünün aldığından fazladır. 20 ila 30 portluk bir aralık yeterlidir.
Daha geniş bir aralığın maliyeti daha yüksektir ve hiçbir şeyi düzeltmez. Docker'ın varsayılan
userland proxy'siyle yayımlanan her port yaklaşık 2,5 MB belleğe mal olur (Docker port başına
iki küçük proxy süreci başlatır; 101 port yaklaşık 250 MB ölçülmüştür);
`"userland-proxy": false` ile bu süreçler oluşmaz. Her iki durumda da düğümün başlatılması ve
kaldırılması her portla birlikte uzar: 101 portun başlatılması 3,7 sn, kaldırılması 7,1 sn;
300 portun 11,7 sn ve 19,2 sn; 1.000 portun 51 sn ve 84 sn sürmüştür. CashPilotClub en fazla
300 portluk bir aralığı kabul eder. Daha geniş bir aralıkla çalışmakta olan bir düğüm çalışmaya
devam eder, ancak aralık daraltılana kadar yeniden dağıtımı reddedilir. Oturumlarının tamamı
başarısız olan bir düğümün port sıkıntısı yoktur; bkz.
[UDP kaynak portlarını yeniden yazan yönlendiriciler](#routers-that-rewrite-udp-source-ports).
Varsayılan aralık 2.0.6 ve öncesinde `56000:56100`, 2.0.7 ve 2.1.0'da `56000:56029` idi;
ikisi de geçici aralığın içindedir. Yeniden dağıtımda düğüm, aralık 300 porttan geniş olmadığı
sürece kayıtlı aralığını korur. Taşımak için `UDP_PORTS` değerini varsayılandan farklı,
32768'in altında boş bir aralığa (ör. `23100:23129`) ayarlayın, yönlendirici yönlendirmesini
buna uygun değiştirin ve yeniden dağıtın. Varsayılana eşit bir değer, alan olduğu gibi bırakılmış
olarak okunur ve kayıtlı aralık kalır. Varsayılanın kendisini kullanmak için hizmeti o makineden
kaldırın (veri birimi kalır) ve yeniden dağıtın.

Alternatif olarak kayıtlı aralığı koruyup ana makinede rezerve edin; böylece çekirdek bu portları
başka programlara vermeyi bırakır. Ardından yönlendiriciye dokunmadan yeniden dağıtın. Düğümü
çalıştıran makinede `56000:56100` için önce `sysctl net.ipv4.ip_local_reserved_ports` değerini
okuyun: zaten aralıklar listeleniyorsa `56000-56100` aralığını virgülle ayırarak bunlara ekleyin
ve listenin tamamını aşağıdaki iki komutta da kullanın; yoksa ilk komut mevcut rezervasyonları kaldırır.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

`/etc/sysctl.d/` altındaki dosya ayarı yeniden başlatmadan sonra da korur. Rezervasyon yalnızca
çekirdeğin bu portları kendiliğinden dağıtmasını engeller: makinedeki bir program bunlardan
birini numarasıyla bağlarsa yine kullanıma alır ve düğümün başlatılması eskisi gibi başarısız olur.
Worker ana makinenin ayarını okuyamaz (kendi kopyası olan kendi ağında çalışır), bu yüzden
rezervasyondan sonra Fleet'in aralıkla ilgili uyarısı kalır; aralık rezerve edildikten sonra
yine de yeniden dağıtın.

**Başka bir sysctl dosyası açılışta rezervasyonu geri alabilir.** Dosyalar sırayla okunur ve
`net.ipv4.ip_local_reserved_ports` ayarını yapan son dosya geçerli olur. Daha sonra sıralanan
`99-something.conf` gibi bir dosya başka bir program için aynı ayarı yaparsa rezervasyonunuz
bir sonraki yeniden başlatmada kaybolur ve bunu belirten hiçbir şey olmaz. Ayarı yapan tüm
dosyaları bulun:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

İlk çıktıda `reserved_ports` satırı, hemen üstündeki başlığa aittir.

Birleştirilmiş listenin tamamını tek bir dosyaya yazın, ayarı yapan diğer tüm dosyalardaki satırı
yorum satırı yapın ve bir sonraki yeniden başlatmadan sonra `sysctl net.ipv4.ip_local_reserved_ports`
değerini yeniden okuyun. Diğer dosya onu yeniden yazan bir pakete veya araca aitse düzenlemeniz
kalıcı olmaz: bunun yerine dosyanıza ondan sonra sıralanan bir ad verin; böylece birleştirilmiş
liste en son okunur. `systemd-sysctl` ile (yukarıdaki ilk komut), çıktısındaki son dosya geçerli
olur; `/etc/sysctl.conf` dosyasını yalnızca bir `99-sysctl.conf` bağlantısı üzerinden okur, bu yüzden
ondan sonra sıralanan `zz-mysterium.conf` gibi bir dosya yine onu geçersiz kılar. systemd olmadan
`sysctl --system` ile `/etc/sysctl.conf` tüm dizinlerden sonra okunur ve hiçbir dosya adı ondan sonra
sıralanmaz: diğer ayar oradaysa birleştirilmiş listeyi o satıra yazın. Bir araç `/etc/sysctl.conf`
dosyasının kendisini yeniden yazıyorsa birleştirilmiş listeyi o aracın kendi ayarlarında belirleyin;
yoksa bir sonraki yeniden yazmada rezervasyonunuz kaybolur.

**`DOCKER-USER` içindeki kendi güvenlik duvarınız oturumları engelleyebilir.** Düğüm
CashPilotClub'ın köprüsüne geçtiğinde müşteri paketleri artık ana makinenin kendisine değil,
UDP aralığından bir konteynere yönlendirilir. Docker'ın `DOCKER-USER` zincirinden geçerler.
Zinciriniz internetten geleni engelleyen bir kuralla bitiyorsa (ör. `-i <wan interface> -j DROP`),
yönlendirilen aralığa gelen her oturum orada engellenir. Kendi arayüzünüz ve aralığınızla,
doğrudan bu engelleme kuralının üstüne ve zaten sahip olduğunuz reddetme kurallarının altına
bir kural ekleyin; böylece onlar uygulanmaya devam eder. Kural paketi kabul etmek yerine Docker'ın
kendi kurallarına geri döndürür; böylece Docker'ın yayımlanmamış portlara yönelik filtresi de
uygulanmaya devam eder. Engellemenin konumunu `sudo iptables -L DOCKER-USER --line-numbers`
ile bulun ve o numaraya ekleyin. `cp-isolated`, CashPilotClub'ın oluşturduğu köprüdür; kendi
ağınızda (`CASHPILOT_CONTAINER_NETWORK`) o ağın köprüsünü kullanın:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

Paket bu zincire ulaştığında Docker hedefi zaten yeniden yazmıştır; bu yüzden yalnızca `--dport`,
başka bir ana makine portunu bu aralıktaki bir porta eşleyen başka bir konteynerle de eşleşirdi.
`--ctorigdstport` eşleşmesi paketin gönderildiği portu da kontrol eder; `--ctstate DNAT` ise
yalnızca yayımlanan bir portta bulunan, Docker'ın paketi yeniden yazdığını kontrol eder. Düğüm
aralığını bire bir yayımlar ve o ana makine portlarını tutar; bu yüzden yalnızca kendi oturumları eşleşir.

Ardından kuralı, açılışın kuralları yüklediği yere aynı sırayla kaydedin (örneğin
`netfilter-persistent` ile `/etc/iptables/rules.v4`); yoksa yeniden başlatmada kaybolur.
Kaydedilen dosyayı canlı zincirle (`sudo iptables -S DOCKER-USER`) karşılaştırın, çünkü
birbirlerinden sapabilirler; bir sonraki yeniden başlatmadan sonra canlı zinciri yeniden kontrol edin.

Düğümün kendi kontrolü bunu doğrular. Değişiklikten hemen sonra saati not edin, yeni bir oturum
bekleyin ve ardından yalnızca o andan sonraki günlüğü okuyun; böylece daha eski bir başarı
onun yerine geçemez:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

`All ports [...] are reachable` göstermelidir. Bu satır köşeli parantez içindeki portları kapsar;
bunları aralığınızla karşılaştırın.

**Kontrol edin.** Birkaç oturumdan sonra, düğümü çalıştıran makinede:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true`, alıcıların paketlerinin yönlendirme üzerinden düğüme ulaştığı anlamına
gelir. Oturumların çalıştığını kanıtlamaz: bunun için düğümün yanıtlarının da duyurduğu portlardan
çıkması gerekir; UDP kaynak portlarını yeniden yazan bir yönlendirici, bu satır `true` olarak
kalırken bunu bozar (bkz. [UDP kaynak portlarını yeniden yazan yönlendiriciler](#routers-that-rewrite-udp-source-ports)).
Yalnızca her biri `Method:holepunching` ile izlenen `Method:manual Success:false` satırları
yönlendirmenin çalışmadığı anlamına gelir. Düğümün `/nat/type` değeri, yönlendirme çalışsa da
çalışmasa da `prcone` bildirmeye devam eder; bu yüzden ona göre karar vermeyin.

CashPilotClub bunu da 30 dakikada bir kontrol eder. Bir düğüm son 6 saatte en az beş başarısız
doğrudan bağlantı yaşamış ve hiç başarılı bağlantı kuramamışsa pano onu, yönlendirilecek aralık
ve adresle birlikte **Needs fixing** (Düzeltilmesi gerekiyor) altında listeler. Bir oturum doğrudan
bağlandığında kayıt kendiliğinden kalkar. Henüz oturumu olmayan bir düğüm işaretlenmez. Pano
listesini saatte bir ya da siz açtığınızda yeniden yükler.

Aynı 30 dakikalık turda worker düğümün kendisine salt okunur olarak Mysterium'un izleme durumunu
ve tamamlanan son beş oturumu da sorar. İzleme durumu `failed` olduğunda ve bu beş oturumun her biri
hiç veri taşımadan yaklaşık bir dakika sonra sona erdiğinde düğümü **Needs fixing** altında listeler.
Eksik bir `/dev/net/tun` veya `SETUID`/`SETGID` olasılığı elendiğinde ikisi de bir sonraki bölümdeki
sorunu gösterir.

### UDP kaynak portlarını yeniden yazan yönlendiriciler { #routers-that-rewrite-udp-source-ports }

**Belirti.** Düğüm çevrimiçidir, port kontrolü `All ports [...] are reachable` der ve günlükte
`Method:manual Success:true` görünür; yine de hiçbir şey kazandırmaz. Her oturum iki yönde de
0 baytla yaklaşık 60 saniye sonra sona erer:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` `{"status":"failed"}` yanıtı verir,
`/node/monitoring-agent-statuses` `tun_device_problem` olmadan `connect_fail` gösterir,
düğümün STUN kontrolü, çalışan bir hattın `full` verdiği yerde `NATType:restricted` günlüğü kaydeder
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`) ve
Mysterium'un discovery hizmeti düğümü çoğu alıcıya sunmayı bırakır. Eksik `SETUID`/`SETGID`
veya `/dev/net/tun` da oldukça benzer görünür; önce [aşağıdaki bölümle](#running-but-not-earning-monitoring-failed-quality-0)
bu olasılıkları eleyin.

**Neden.** Makinenin önündeki yönlendirici, gelen trafikten sonra devreye giren adrese bağlı bir
eşleme kullanır. Harici P portuna hiçbir şey gelmemişken P'den çıkan akışlar numaralarını korur.
Dışarıdan herhangi bir paket P'ye ulaştığında, P'den farklı bir adrese giden sonraki her akış,
kaynak portu yeniden yazılmış olarak çıkar. Paketin bir yere ulaşıp ulaşmaması fark etmez:
ana makinenin güvenlik duvarının engellediği portlar da etkilenir.

Her Mysterium oturumu tam olarak bunu yapar. Oturumdan önce düğümün port kontrolü bir echo
sunucusuna oturum portuna bir paket göndertir; böylece o port işaretlenmiş olur. Ardından düğüm
alıcıya o porttan yanıt verir, yönlendirici yanıtın kaynak portunu yeniden yazar ve alıcının
istemcisi, düğümün hiç sunmadığı bir porttan geldiği için onu atar. Oturum kurulur, hiç bayt
taşımaz ve zaman aşımına uğrar. Gelen trafik boyunca çalışır; bu yüzden yalnızca gelen trafiği
test eden her kontrol geçer. Daha geniş bir `UDP_PORTS` aralığı yardımcı olmaz: her oturum
kullanmadan önce kendi portunu işaretler.

Bu kutulardan bazıları (genellikle yerleşik yönlendiricisi olan bir ISP fiber kutusu) giden UDP
portlarını çiftler halinde de rezerve eder: P portunu eşlediklerinde P XOR 1 portunu da tutarlar
(23000 ve 23001, 23002 ve 23003) ve eş porttan çıkan sonraki bir akış rastgele bir portla çıkar.
Bu gerçek ama ikincil bir etkidir. Tek başına portların yalnızca birkaç yüzdesini yeniden yazdı
ve geniş bir aralıkta neredeyse hiçbirini etkilemedi.

**Doğrulayın.** Kesin test, başka bir ağdan bir porta bir paket göndermek ve ardından aynı
porttan çıkan bir akış için genel bir STUN sunucusuna hangi portu gördüğünü sormaktır. Ev
ağınızın dışında ikinci bir makine (telefon hotspot'u, VPS, bir tanıdığınızın bağlantısı) ve
düğüm `UDP_PORTS` içindeki her portu tuttuğu için düğüm durdurulmuş olarak birkaç dakika gerekir.
CashPilotClub, STUN kısmı için Python 3 dışında bağımlılığı olmayan küçük bir betikle gelir:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Bunu Docker Engine çalıştıran bir Linux ana makinesinde çalıştırın: Docker Desktop (macOS, Windows)
her konteynerin önüne, yönlendirici ne yaparsa yapsın her portu yeniden yazan kendi NAT'sini koyar.

1. Yönlendiricinin durumu yeniyken hiçbir şeyin indirilmesi gerekmemesi için önce düğümün
   makinesinde betiği ve imajı indirin:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. `UDP_PORTS` içinden iki tek port seçin (ör. `23011` ve `23021`) ve CashPilotClub panosundaki
   **Stop** (Durdur) ile düğümü durdurun. Yalın bir `docker stop`, sizin istediğiniz bir durdurma
   olarak kaydedilmez; bu yüzden worker testin ortasında düğümü yeniden başlatabilir. Tek portlar
   seçilir, çünkü betik her çiftin önce tek portunu test eder: çift eşi ikinci gelir ve aşağıdaki
   eşleme etkisi, dışarıdan paket gelmeden o portu da yeniden yazabilir.
3. Dışarıdaki makineden genel adresinizin `23021` portuna tek bir paket gönderin
   (`23011` portuna hiçbir şey göndermeyin):
   `echo x | nc -u -w1 <your public IP> 23021`.
   `nc`, paketin ulaşıp ulaşmadığını söyleyemez. Emin olmak için gönderirken düğümün makinesinde
   paketi izleyin: `sudo tcpdump -ni any -c 1 udp port 23021`. Hiçbir şey görünmezse paket yanlış
   adrese gitmiştir veya yönlendirme o portu kapsamıyordur; ikisi de `kept` dönen iki port hiçbir
   şey kanıtlamaz.
4. Bir dakika içinde düğümün makinesinde betiği iki çift üzerinde de ana makinenin ağında çalıştırın:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Panodaki **Start** (Başlat) ile düğümü yeniden başlatın.

Yalnızca iki tek portu okuyun. Bu eşlemeye sahip bir yönlendiricide `23021` `REWRITTEN`, `23011`
`kept` döner. Çalışan bir yönlendiricide ikisi de numarasını korur. `23011` de yeniden yazılırsa
2 ila 5. adımları başka iki tek portla tekrarlayın: 3. adımdaki `nc` ve `tcpdump` komutlarına
yeni portu yazın ve 4. adımdaki her `--start` değerine iki portunuzdan birinin hemen altındaki
çift sayıyı verin. `UDP_PORTS` aralığınız bu portları içermiyorsa da aynısını yapın. Her port
yeniden yazılmış olarak dönerse bir şey tüm portları yeniden yazıyor demektir; aşağıya bakın.

Gelen paket olmadan çalıştırıldığında betik yalnızca ikincil eşleme etkisini bulur. Bunun için
düğüm çalışırken düğümün ağ ad alanı içinde de çalışır:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

Portları da eşleyen bir yönlendiricide her çiftin çift portu yeniden yazılmış olarak döner:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

Çalışan bir hatta her port kendi numarasıyla döner. Her port yeniden yazılmış olarak döndüğünde
betik bunu ayrıca belirtir: bu, her portu yeniden yazan bir NAT'tır (simetrik NAT, operatör
düzeyinde NAT, VPN veya Docker Desktop'ın kendi NAT'si). Test yalnızca yönlendirmesi olmayan
portları ölçer; bu yüzden `UDP_PORTS` yönlendirmenizin düğüme ulaşıp ulaşmadığını söylemez:
bunu düğümün kendi port kontrolü söyler. Operatör düzeyinde NAT arkasında hiçbir yönlendirme
düğüme ulaşmaz; VPN arkasında yalnızca sağlayıcısının size UDP portları yönlendirdiği bir VPN ile ulaşır.
Betik, her çift test edildiğinde ve her port numarasını koruduğunda 0; bir port yeniden yazıldığında 1;
hiçbir STUN sunucusu yanıt vermediğinde 2; hiçbir şey yeniden yazılmadığı halde bazı çiftler tam
test edilemediğinde (bağlanamayan veya yanıt alamayan bir port) 3 koduyla çıkar, bu yüzden sonuç
eşleme hakkında bir şey söylemez; başka bir `--start` ile yeniden çalıştırın. `--start` ve `--pairs`
gerçek portlar vermediğinde 4, makine bir soket açamadığında 5 koduyla çıkar. Önce Google'ın STUN
sunucusunu dener, Google yanıt vermezse Cloudflare'inkini kullanır. Genel bir STUN sunucusuna
yalnızca birkaç paket gönderir; düğüme dokunmaz. `--start`, test edilecek ilk portu seçer
(varsayılan 34100); düğümün portlarını tuttuğu `UDP_PORTS` aralığının dışında tutun.

**Ana makinenin kendi NAT'sini eleyin.** Konteynerin paketleri yönlendiriciye ulaşmadan önce
ana makinedeki Docker NAT'sinden de geçer. Bu NAT, iki akış aynı portta çakışmadığı sürece kaynak
portunu korur; çakışma nadirdir, ancak olduğunda başka bir port seçer ve yönlendirici sorunsuz
olsa bile betik `REWRITTEN` bildirir. Yönlendiricinin yeniden yazması tekrarlanır, çakışma
tekrarlanmaz; bu yüzden betiği iki kez çalıştırın. (Yukarıdaki kesin test ana makinenin ağında
çalışır ve Docker'ın NAT'sinden hiç geçmez.) Bunu doğrudan görmek için bir çalıştırmadan sonraki
bir dakika içinde ana makinenin bağlantı tablosuna bakın (ana makinede root olarak ve `conntrack`
aracı kurulu olarak):

```bash
conntrack -L -p udp --orig-port-src 34100
```

Satırın ikinci yarısı, ana makinenin beklediği yanıttır. Buradaki `dport=` hâlâ `34100` ise ana
makine paketi kendi portundan göndermiştir ve yeniden yazma ondan sonra, yönlendiricide gerçekleşmiştir.
Farklıysa ana makinenin NAT'si değiştirmiştir ve test yönlendirici hakkında bir şey söylemez.

**Çözüm.** Daha geniş bir `UDP_PORTS` aralığı bu tür yönlendiricide yardımcı olmaz (bkz. *Neden*).
İşe yarayan yöntem:

1. **Kendi yönlendiricinizle köprü modu.** ISP kutusunu köprü moduna alın (bazı ISP'ler buna ONT
   modu veya "router off" der) ve kaynak portlarını koruyan, uç noktadan bağımsız eşleme yapan
   (genellikle endpoint-independent mapping veya "full cone" NAT denen) kendi yönlendiricinizde
   NAT yapın; Linux tabanlı yönlendiricilerin ve OpenWrt'nin çoğu bunu yapar. Ardından `UDP_PORTS`
   yönlendirmesini kendi yönlendiricinizde yapın. ISP kutusunun kendisinde bu adlardan biriyle bir
   ayar varsa açmak yeterli olabilir. Bedeli: tüm ev birkaç dakika çevrimdışı kalır ve ISP'nin
   yardımı gerekebilir.

Başarılı olmadan denenen yöntem: düğümün port kontrolünü atlamak. Düğümün `config-mainnet.toml`
dosyasında `traversal = "holepunching"` ayarlandığında düğüm manual yöntemini ve port kontrolünü
atlar ve hole punching yöntemine döner. Etkilenen bir düğümde 90 dakika çalıştı: her yapılandırma
alışverişi `Method:holepunching Success:true` günlüğü kaydetti, ancak hiçbir alıcı onaylamadı,
hiçbir oturum başlamadı ve izleme failed durumunda kaldı. Denemeler, eşler arasında herhangi bir
paketten önce, düğümün NATS üzerinden gönderdiği yapılandırma yanıtından sonra durdu; bu yüzden nedenin
bir kısmı alıcı tarafında olabilir; henüz tam olarak açıklanamadı. Bunu önermiyoruz.

Değişiklikten sonra kesin testi yeniden çalıştırın. Gelen paket almış bir port numarasını koruduğunda
Mysterium'un izlemesi birkaç saat içinde düğümü yeniden puanlar, sonraki oturumlar veri taşır ve
**Needs fixing** kaydı kendiliğinden kalkar.

### WebUI adresi { #webui-address }

Düğüm, CashPilotClub'ın bariyerli köprüsünde kendi ağ ad alanında çalışır. WebUI'si o ad alanı
içindeki her adresi dinler ve worker 4449 portunu `UI_ADDRESS` içindeki ana makine adreslerinde
yayımlar. Varsayılan olarak bu yalnızca `127.0.0.1` adresidir: makinenin dışından hiçbir şey
ona ulaşamaz ve CashPilotClub'ın buna ihtiyacı yoktur. Worker, düğümün bakiyesini ve tüm
zamanların kazancını konteynerin içinden düğümün kendi Tequila API'sinden okur.

Önüne bir ters proxy koymak için proxy'nin bağlandığı tek adresi ekleyin ve `127.0.0.1` adresini
başta tutun; örneğin `127.0.0.1,172.18.0.1`:

- **Aynı makinedeki Docker içinde proxy:** proxy'nin Docker ağının ağ geçidi
  (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Yalnızca o ağdaki konteynerler ona ulaşabilir. Düğüm dağıtılmadan önce o ağı oluşturun:
  Docker ana makinenin sahip olmadığı bir adreste yayımlamayı reddeder ve dağıtım başarısız olur.
- **Başka bir makinedeki proxy:** bu makinenin LAN adresi. Böylece LAN'daki her şey WebUI'ye
  ulaşabilir. Yayımlanan bir port Docker'ın yönlendirmesinden geçer; bu yüzden ana makinedeki
  `INPUT` kuralı onu sınırlamaz. `DOCKER-USER` zincirindeki bir kuralla sınırlayın veya proxy'yi
  aynı makinede tutun.

Asla `0.0.0.0` kullanmayın: bu, WebUI'yi makinenin her adresinde yayımlar. Tequila API (4050)
hiçbir zaman yayımlanmaz; WebUI ona düğümün içinden ulaşır.

Başka bir makineden sonsuza kadar yüklenen bir WebUI sayfası, yoldaki bir şeyin isteği sessizce
engellediği anlamına gelir: NAT, port yönlendirmesi olmayan bir hipervizör veya güvenlik duvarı.
Tarayıcı zaman aşımına kadar bekler. İki şeyi kontrol edin. Birincisi, 4449 açtığınız adreste
yayımlanıyor mu (`docker ps` bağlamaları gösterir)? Yayımlanmıyorsa yalın bir LAN hemen
"connection refused" (bağlantı reddedildi) gösterir, ancak aradaki bir NAT veya güvenlik duvarı
bunu sonsuz beklemeye dönüştürür. İkincisi, 4449 orada yayımlanıyorsa yoldaki bir güvenlik duvarı
yine onu engelliyordur: `DOCKER-USER` zincirinde izin verin veya hipervizörde yönlendirin. SSH
tüneli (`ssh -L 4449:127.0.0.1:4449 <host>`, ardından `http://127.0.0.1:4449` adresine gidin)
ikisinden de kaçınır.

my.mystnodes.com adresindeki **Node settings** (Düğüm ayarları) düğmesi, düğümün bildirdiği yerel
IP'ye bağlantı verir. CashPilotClub'ın köprüsündeki bir düğüm için bu normalde konteynerin dahili
adresidir; bu yüzden düğme WebUI'yi açamaz. Bunun yerine SSH tünelini kullanın
([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Dağıtım formunda ayarlayın ve o makinenin düğümünü yeniden dağıtın; her worker kendi değerini tutar.
Yalnızca loopback'e dönmek için `localhost` girin: form, önceden doldurulmuş `127.0.0.1` değerini
değiştirilmemiş olarak kabul eder ve o makine için kayıtlı adresi korur.

### Etkinlik sayfası { #activity-page }

Düğümün kendine ait bir ağ ad alanı olduğundan [Etkinlik](../activity.md) sayfası onu diğer
kazanç uygulamaları gibi okur. Düğümün VPN müşterileri için yönlendirdiği trafik, o ad alanı
içinde çekirdek tarafından yönlendirilir ve burada görünmez.

## Sorun giderme { #troubleshooting }

### "Çalışıyor ama kazandırmıyor": izleme failed, kalite 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Belirti.** Konteyner çalışır ve günlükleri sağlıklı görünür. MystNodes size
*"we're temporarily unable to track its status"* (durumunu geçici olarak izleyemiyoruz)
içerikli bir e-posta gönderir. Panoda kalite puanı görünmez ve kazançlar sabit kalır.

**Neden.** Düğüm VPN arayüzünü açamaz. Bunun iki yolu vardır ve dışarıdan aynı görünürler:
düğüm yine başlar, yine kaydolur ve kendini ağa duyurmaya devam eder, ancak trafik taşımaz.

1. **Konteynerde `/dev/net/tun` yoktur.** Mysterium, `wireguard` ve `dvpn` hizmetlerini bunun
   üzerinden verir.
2. **Konteynerde `SETUID` ve `SETGID` yetkileri yoktur.** Düğüm root olarak çalışır ve arayüzü
   ile güvenlik duvarını yine de `sudo ip ...` ve `sudo iptables ...` üzerinden yapılandırır.
   sudo bu sırada uid ve gid değiştirir; `--cap-drop ALL` ile başlatılan bir konteyner, bu iki
   yetki geri eklenmedikçe bunu yapamaz. Aygıt mevcut ve doğru olabilir, düğüm yine de onu kullanamaz.

**Doğrulayın.** Düğümün kendisine sorun. Tequila API'si (4050) ana makinede yayımlanmadığından
konteynerin içinden sorun:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Eksik aygıt (1. neden) şöyle görünür:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Aygıt mevcutken yetkiler eksikse (2. neden) düğüm yalnızca `connect_fail` bildirir:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

Her iki durumda da `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status`
`{"status":"failed"}` döndürür.

Ardından her nedeni kontrol edin. İki komut da konteynerin kendi sınırları içinde çalışır;
bu yüzden tam olarak düğümün başarısız olduğu durumlarda başarısız olurlar:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

2. neden ayrıca başlangıçta ve denenen her oturumda bir kez konteyner günlüğünde görünür:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Çözüm.** Konteyneri CashPilotClub dağıttıysa CashPilotClub v1.36.6 veya daha yenisinde,
worker da aynı sürümdeyken **Mysterium'u panodan yeniden dağıtın**. Pano düğümü **Needs fixing**
altında bir **Redeploy** (Yeniden dağıt) düğmesiyle listeler. Katalog aygıtı ve yetkileri bildirir,
yeniden dağıtım ikisini de uygular ve `mysterium-data` birimi yeniden kullanılır; böylece düğüm
kimliğini korur.

Önce bağlamayı kontrol edin:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
`bind` yazıyorsa konteyner CashPilotClub dışında oluşturulmuş veya değiştirilmiştir ve yeniden
dağıtım onu farklı bir kimlik içeren `mysterium-data` birimine taşır. O konteyner için aşağıdaki
elle adımları kullanın.

CashPilotClub dışında oluşturulan bir konteyneri aygıt ve üç yetkiyle yeniden oluşturun.
Konteynerin şu anda kullandığı **aynı** veri dizinini veya birimini bağlayın
(`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`); farklı biri yeni bir düğüm
kimliği başlatır.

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

Bu düğümün WebUI'sine bir ters proxy ulaşıyorsa bağlandığı her adres için bir `-p <address>:4449:4449`
ekleyin. Worker'ın koruması yalnızca CashPilotClub'ın dağıttığı düğümleri kapsar; bu yüzden elle
oluşturulan bu konteyner başlatılmadan oluşturulur ve yeniden başlatma politikası yoktur: worker
bariyeri yerine koymadan Docker onu başlatmamalıdır. Şimdi ve her yeniden başlatmadan sonra yalnızca
bariyerin ana makine kuralı yerindeyken başlatın (nftables arka ucu; `iptables-legacy` arka ucunda
bunun yerine `sudo iptables-legacy -t mangle -S CP-IN | grep -q host` komutuyla test edin):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

Bu, worker'ın yaptığı gibi her kuralı değil, tablonun var olduğunu kontrol eder. Panodan yapılan
yeniden dağıtım bu konteyneri devralmaz: Docker soket proxy'sinin arkasında worker kendisinin
başlatmadığı bir konteyneri durduramaz veya kaldıramaz; bu yüzden siz bunu kaldırana kadar yeniden
dağıtım başarısız olur. Worker'ın dağıttığı bir düğüm kimliğini `mysterium-data` biriminde tutar;
bu yüzden o birimde zaten bu düğümün verileri yoksa yeni bir düğüm olur.

Ayarların uygulandığını doğrulayın:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**Kimliğiniz güvendedir.** Konteynerde değil, bağlanan veri dizininde
(`/var/lib/mysterium-node/keystore/`) bulunur; bu yüzden konteyneri yeniden oluşturmak aynı düğüm
kimliğini ve birikmiş itibarını korur. `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
ile doğrulayın (Tequila API yalnızca düğümün içinde dinler); adres değişmemiş olmalıdır.

**Ana makinede** `/dev/net/tun` bulunmalıdır (`ls -l /dev/net/tun`). Yoksa modülü `modprobe tun`
ile yükleyin.

MystNodes'un kendi izlemesi, düzeltmeden sonra bir düğümü yeniden puanlaması için biraz zaman gerektirir.
Panoya göre karar vermeden önce birkaç saat bekleyin; bu sırada düğümün kendi
`monitoring-agent-statuses` değerine bakın.

> **Katalogda düzeltildi.** Katalog v1.5.1'den beri `/dev/net/tun` aygıtını, v1.36.6'dan beri de
> `SETUID` ve `SETGID` yetkilerini bildirir; bu yüzden CashPilotClub'ın dağıttığı bir konteyner
> hepsini alır. Ondan önce dağıtılan bir konteyner, siz arayüzden yeniden dağıtana kadar eski
> biçimini korur.
