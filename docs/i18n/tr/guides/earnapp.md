---
source_hash: ea0673c5d2ac
---
# EarnApp { #earnapp }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [EarnApp](https://earnapp.com/i/TSMD9wSm)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

!!! danger "EarnApp, CashPilotClub'ın çalıştırma biçimini yasaklar: önce bunu okuyun"

    EarnApp'in yardım merkezi şunu belirtir: **"EarnApp'in Sanal Makinelere
    (VM), Docker konteynerlerine veya barındırma hizmetlerine kurulması kesinlikle yasaktır."**
    **Kişisel veya ev sunucularını** ve **"iş veya para kazanma amacıyla kullanılan herhangi bir cihazı"**
    yasaklı ortamlar arasında sayar ve cezanın **hesabınızın önceden bildirimde bulunulmadan kapatılması**
    ve **bekleyen ödemelerin iptal edilmesi** olduğunu söyler.

    CashPilotClub her hizmeti genellikle bir ev sunucusunda Docker konteyneri olarak dağıtır.
    **EarnApp'i CashPilotClub üzerinden dağıtmak, bu riski bilerek kabul etmek anlamına gelir.**
    Bu rehber, kararın bilinçli verilmesi için tutulur; riskin bir kayıt bağlantısının
    arkasına gizlenmesi için değil.

    EarnApp, kendi yükleyicisi aracılığıyla normal masaüstlerini, dizüstü bilgisayarları,
    telefonları ve Raspberry Pi'yi destekler. Bununla kazanmak istiyorsanız hesabınızı ve
    bakiyenizi riske atmayan yol budur ve CashPilotClub bunu yönetemez.

## Açıklama { #description }

Bright Data'nın EarnApp'i, kullanmadığınız bant genişliğini satarak pasif gelir elde etmenizi sağlar. Bright Data, Fortune 500 şirketlerinin veri toplamasını sağlayan dünyanın en büyük proxy ağıdır.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Asgari ödeme | $10 |
| Ödeme sıklığı | Talep üzerine (otomatik kullanım mevcuttur: PayPal asgari $10, Wise asgari $10, Amazon asgari $50) |
| Ödeme yöntemleri | PayPal, Amazon Hediye Kartı, Wise |

> Büyük ölçüde konuma bağlıdır. ABD/AB IP'leri en çok kazandırır. Kazançlar tüketilen bant genişliğiyle ölçeklenir.

## Para çekme { #cashing-out }

Otomatik kullanımı bir kez açın; bakiye yöntemin asgari tutarına her ulaştığında EarnApp kendiliğinden ödeme yapar: PayPal $10, Wise $10, Amazon $50. PayPal ödemeleri Bright Data Ltd.'den gelir. Ekim 2026'da bir PayPal ödemesi, kullanılan bakiyenin yaklaşık %2 altında ulaştı.

## Gereksinimler { #requirements }

| Gereksinim | Değer |
|-------------|-------|
| Konut IP'si | Evet |
| Hesap başına cihaz | 15 |
| Asgari bant genişliği | Yok |
| GPU gerekli | Hayır |
| Asgari depolama | Yok |
| Desteklenen platformlar | Docker, Windows, macOS, Linux, Android |

## Kurulum talimatları { #setup-instructions }

### 1. Hesap oluşturun { #1-create-an-account }

[EarnApp](https://earnapp.com/i/TSMD9wSm) üzerinden kaydolun.

<small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

### 2. Bir düğüm UUID'si oluşturun { #2-make-a-node-uuid }

Her cihazın kendi UUID'si gerekir: `sdk-node-` ve ardından 32 küçük harfli onaltılık karakter. Şununla bir tane oluşturun:

```sh
echo sdk-node-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')
```

Her makinede yeni bir UUID kullanın. Aynı UUID'ye sahip iki konteyner tek cihaz olarak sayılır.

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilotclub }

CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **EarnApp** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. UUID'yi **Node UUID** alanına yapıştırın ve **Deploy EarnApp** düğmesine tıklayın.

### 4. Cihazı hesabınıza bağlayın { #4-link-the-device-to-your-account }

Bu adımı gözden kaçırmak kolaydır ve kaçırırsanız size para kaybettirir. Hiç bağlanmayan bir düğüm
yine çalışır ve trafik taşır, ancak EarnApp kazandığını size değil cihaza yazar. Bakiyeniz
değişmez; bu yüzden düğüm hiçbir şey kazandırmıyormuş gibi görünür.

Dağıtımdan sonra CashPilotClub cihaz bağlantısını dağıtım sonucunda gösterir.
Bağlantıyı konteyner günlüğünde de bulabilirsiniz (`docker logs cashpilot-earnapp`).
Proxy'li bir kopyanın kendi UUID'si vardır ve `cashpilot-earnapp-p<proxy id>` olarak çalışır; bu yüzden
onun bağlantısı o konteynerin günlüğündedir (`docker logs cashpilot-earnapp-p<proxy id>`).
Docker her günlüğü konteynerin başlangıcından itibaren tutar, bu yüzden dağıtım sonucu
kaybolduktan sonra da bağlantı oradadır.
EarnApp oturumunuz açıkken bağlantıyı her cihaz için bir kez açın. Sayfada
"Device successfully linked" (Cihaz başarıyla bağlandı) yazmalıdır.

Kontrol etmek için EarnApp panosunda **Passive income** (Pasif gelir) sayfasını açın. Çalıştırdığınız
her cihaz listede olmalıdır. Biri eksikse henüz bağlı değildir. Sonradan bağlamak sorun değildir:
bağlı değilken kazandığı tutar, bağladığınızda bakiyenize taşınır. Kendi düğümlerimizden biri
95 gün boyunca bağlı olmadan çalıştı ve bağlamak, o dönemin kazancının tamamını tek seferde ekledi.

Yeni bir UUID ile her yeniden dağıttığınızda yeniden bağlayın. UUID'yi koruyan bir yeniden dağıtım başka bir şey gerektirmez.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `drumsergio/cashpilot-earnapp:1.665.73-r3`, CashPilotClub'ın kendi imajı
- **Platformlar:** linux/amd64, linux/arm64, linux/arm/v7

İmaj Bright Data kodu içermez. İlk başlatmada sabitlenmiş EarnApp derlemesini Bright Data'nın
CDN'sinden indirir, sha256 değerini kontrol eder ve `earnapp-data` biriminde önbelleğe alır; bu yüzden
ilk başlatmada o CDN'ye ulaşılabilmesi gerekir. `EARNAPP_UUID`, `earnapp showid` komutunun yazdırdığı
gibi `sdk-node-` ve ardından 32 küçük harfli onaltılık karakterden oluşmalıdır. `earnapp run` çıkarsa
imaj onu aynı konteynerin içinde yeniden başlatır ve bunu günlükte belirtir: konteynerin kendisi
çalışmaya devam eder. EarnApp belleği hiç geri vermez ve trafiğiyle birlikte büyür; bu yüzden imaj,
konteynerin bellek sınırının dörtte üçünü kullandığında da `earnapp run` işlemini yeniden başlatır:
CashPilotClub'ın belirlediği 256 MB sınırının altında 192 MB. `fazalfarhan01/earnapp:lite` imajından
taşınan bir cihaz UUID'sini ve birimini korur.

Sabitlemenin bir istisnası vardır: Bright Data'nın CDN'si yalnızca yükleyicisinin o gün sunduğu derlemeyi tutar.
Sabitlenmiş derleme kalkmışsa ve birimde önbelleğe alınmış kopya yoksa imaj bunun yerine yükleyicinin
adlandırdığı derlemeyi çalıştırır; bunu yalnızca CDN'nin kendi imzasız `.sha256` dosyasına karşı kontrol eder
ve her başlatmada bunu yaptığını günlüğe kaydeder. Sabitlenmiş derlemenin önbelleğe alınmış bir kopyası her başlatmada sabitlenmiş değere karşı kontrol edilir.
https://github.com/GeiserX/CashPilot/blob/main/images/earnapp/README.md
adresindeki Upgrades (Yükseltmeler) bölümüne bakın.

Başka bir imaj gerekiyorsa dağıtım formunun **Advanced** (Gelişmiş) kutusuna yazın. `venatum/earnapp`
için yalnızca `lite` etiketi çalışır: `venatum/earnapp` (`latest`) ve `venatum/earnapp:debian` systemd
başlatır ve ayrıcalıklı konteyner gerektirir; bu yüzden CashPilotClub, bir init sistemi başlatan her imajı
reddettiği gibi bunları da reddeder.

### Ortam değişkenleri { #environment-variables }

| Değişken | Etiket | Gerekli | Gizli | Açıklama |
|----------|-------|:--------:|:------:|-------------|
| `EARNAPP_UUID` | Node UUID | Evet | Hayır | EarnApp düğüm kimliğiniz: 'earnapp showid' çıktısındaki gibi sdk-node- ve ardından 32 küçük harfli onaltılık karakter |
