---
source_hash: f89d5b1e3199
---
# Traffmonetizer { #traffmonetizer }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

## Açıklama { #description }

Traffmonetizer, doğrulanmış işletmelerle bant genişliği paylaşarak internet trafiğinizden para kazanmanızı sağlar. [Hizmet koşulları](https://traffmonetizer.io/terms-of-service) yalnızca konut IP'sine izin verir ve sunucuları, VPN'leri ve proxy'leri yasaklar; bu nedenle bir VPS'e kurulmamalıdır. Komut satırı bağımsız değişkenleriyle iletilen basit, belirteç tabanlı bir kimlik doğrulaması kullanır. Raspberry Pi ve benzeri cihazlar için ARM mimarilerini destekler.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Asgari ödeme | $10 |
| Ödeme sıklığı | Talep üzerine |
| Ödeme yöntemleri | Kripto, Banka |

> ABD/AB konumları daha fazla kazandırır. Üzerinde çalıştırdığınız her ev bağlantısı kendi konut IP'sini ekler. Koşullar VPN'leri ve proxy'leri yasakladığından, proxy IP eklemenin bir yolu değildir.

> **Tek bir genel IP trafiği paylaşır.** Birden fazla cihaz aynı konut IP'sini kullandığında Traffmonetizer trafiği aralarında böler. O bağlantıya cihaz eklemek toplam kazancı artırmaz.

## Para çekme { #cashing-out }

Asgari tutar $10'dur. PayPal artık sunulmuyor. Önce profilde tek bir ödeme yöntemi kaydedin: Solana veya TON üzerinde USDT (en düşük ücretler), Arbitrum (düşük ücretler) veya Tron TRC20 (yüksek ağ ücretleri) ya da $1.000'dan başlayan banka havalesi. Kaydettiğiniz ilk adres hemen geçerli olur; sonradan değiştirmek e-posta onayı gerektirir. Pano ilk para çekmeden önce bir mesajlaşma uygulaması iletişim bilgisi (WhatsApp, Telegram veya Skype) isteyebilir. Bir talep tam dolar tutarında ödenir ve sentler bakiyede kalır.

## Alan adı taşıması (Kasım 2026) { #domain-move-to-traffmonetizerio-november-2026 }

2 Kasım 2026'da eski alan adı çözümlenmez oldu: kayıt kuruluşu alan adını askıya aldı. Traffmonetizer web sitesini, panoyu ve API'yi yeni bir alan adına taşıdı, bunu 3 Kasım'da e-postayla duyurdu ve aynı gün yeni bir `traffmonetizer/cli_v2` imajı yayımladı. Eski imajdaki konteynerler `Status: [any ip] - disconnected` kaydetmeye devam eder ve hiçbir şey kazanmaz.

Taşımadan önce Traffmonetizer çalıştırdıysanız:

1. **Konteyneri VPS'lerden ve sunuculardan kaldırın.** Traffmonetizer'ı bir VPS veya sunucuda çalıştırmayın. Zaten orada çalışıyorsa konteyneri CashPilotClub'dan kaldırın.
2. **Yalnızca konut IP'si olan worker'larda yeniden dağıtın.** Konut IP'si olan her worker'da CashPilotClub'daki Traffmonetizer satırını açın ve hiçbir şeyi değiştirmeden yeniden dağıtın. Dağıtım yeni imajı çeker, belirtecinizi ve cihaz adınızı korur. Ardından `docker logs cashpilot-traffmonetizer` `connected` göstermelidir. Mevcut belirteciniz konteyner için çalışmaya devam eder.
3. **Reddedilirse kazanç toplayıcı jetonunu değiştirin.** Eski panodan kopyaladığımız jeton yeni API'den `401 Unauthorized` aldı, yeni panodan alınan yeni bir jeton ise hemen çalıştı. CashPilotClub Traffmonetizer jetonunuzun reddedildiğini bildirirse Traffmonetizer panonuzda oturum açın, kurulumun 2. adımındaki gibi `authToken` değerini kopyalayın ve **Settings → Earnings collection** (Ayarlar → Kazanç toplama) altına yapıştırın.

Hesap, bakiye ve cihazlar değişmeden taşındı. Eski alan adındaki yönlendirme bağlantıları çalışmaz oldu. Kendi Traffmonetizer yönlendirme bağlantınızı paylaşıyorsanız `?aff=<your code>` kısmınızı koruyun ve yalnızca alan adını güncel olanla, aşağıdaki kayıt bağlantısındaki alan adıyla değiştirin.

## Gereksinimler { #requirements }

| Gereksinim | Değer |
|-------------|-------|
| Konut IP'si | Evet (koşullar sunucuları, VPN'leri ve proxy'leri yasaklar) |
| IP başına cihaz | Sınırsız |
| Asgari bant genişliği | Yok |
| GPU gerekli | Hayır |
| Asgari depolama | Yok |
| Desteklenen platformlar | Docker, Windows, macOS, Android |

## Kurulum talimatları { #setup-instructions }

### 1. Hesap oluşturun { #1-create-an-account }

[Traffmonetizer](https://traffmonetizer.io/?aff=2111758) üzerinden kaydolun.

<small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

### 2. Kimlik bilgilerinizi alın { #2-get-your-credentials }

Traffmonetizer panonuzda oturum açın, F12'ye basın, **Application → Local Storage → Traffmonetizer panosu girdisi** yolunu açın ve `authToken` değerini kopyalayın. CashPilotClub'ın kazanç toplayıcısı aynı jetonu **Settings → Earnings collection** (Ayarlar → Kazanç toplama) altında kullanır.

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilotclub }

Konut IP'si olan bir worker seçin. CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **Traffmonetizer** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. Belirtecinizi yapıştırın, ardından **Deploy Traffmonetizer** düğmesine tıklayın.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `traffmonetizer/cli_v2`
- **Platformlar:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub, gerçek ARM derlemeleri de dahil olmak üzere bu imajın her etiketini `linux/amd64` olarak işaretler; bu yüzden Docker bunları kendisi seçemez. CashPilotClub, worker'ın bildirdiği mimariye göre 64 bit ARM worker'da `arm64v8`, 32 bit worker'da `arm32v7` dağıtır. Raspberry Pi üzerinde elle çalıştırırken açıkça `arm64v8` (veya `arm32v7`) etiketini kullanın.

### Ortam değişkenleri { #environment-variables }

| Değişken | Etiket | Gerekli | Gizli | Açıklama |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Evet | Evet | Tarayıcınızın güncel panodaki Local Storage alanında bulunan `authToken` değeri |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | Hayır | Hayır | Cihaz yönetimi için panoda gösterilen ad (varsayılan: `cashpilot-{hostname}`) |
| `HOME` | Data folder | Hayır | Hayır | Ajanın cihaz kimliğini veri biriminin içinde tuttuğu yer. Olduğu gibi bırakın (varsayılan: `/var/lib/tm`) |

### Cihaz kimliği { #device-id }

Ajan cihaz kimliğini `$HOME/.config/traffmonetizer/cli_device_ids.json` içinde tutar. CashPilotClub, Traffmonetizer'ın kendi [Docker Hub sayfasının](https://hub.docker.com/r/traffmonetizer/cli_v2) yaptığı gibi `HOME=/var/lib/tm` ayarlar ve `traffmonetizer-data` birimini oraya bağlar; böylece cihaz, imaj güncellemelerinde ve yeniden dağıtımlarda kimliğini korur. Bir worker üzerindeki her ek kopya kendi birimini (`traffmonetizer-data-2`, `-3`, ...) ve kendi cihaz kimliğini alır. Bir kopyayı kaldırmak birimini de kaldırır.

Birim var olmadan önce dağıtılan kopyalar kimliği konteynerin kendisinde tutuyordu, bu yüzden her güncelleme yeni bir cihaz kaydediyordu. Yükseltmeden sonraki ilk yeniden dağıtım birimleri oluşturur ve her kopya bir kez yeni cihaz olarak kaydolur. Bundan sonra kimliğini korur. Düzenli bir liste istiyorsanız eski çevrimdışı cihazları Traffmonetizer panosundan kaldırın.
