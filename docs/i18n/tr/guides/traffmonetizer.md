---
source_hash: d1a9cc40119b
---
# Traffmonetizer { #traffmonetizer }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [traffmonetizer.io](https://traffmonetizer.io/?aff=2111758)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

## Açıklama { #description }

Traffmonetizer, doğrulanmış işletmelerle bant genişliği paylaşarak internet trafiğinizden para kazanmanızı sağlar. [Hizmet koşulları](https://traffmonetizer.io/terms-of-service) yalnızca konut IP'sine izin verir ve sunucuları, VPN'leri ve proxy'leri yasaklar; bu nedenle bir VPS'e kurulmamalıdır. Komut satırı bağımsız değişkenleriyle iletilen basit, belirteç tabanlı bir kimlik doğrulaması kullanır. Raspberry Pi ve benzeri cihazlar için ARM mimarilerini destekler.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Aylık aralık | $0 - $4 (tahmin) |
| Başına | cihaz |
| Asgari ödeme | $10 |
| Ödeme sıklığı | Talep üzerine |
| Ödeme yöntemleri | Kripto, Banka |

> ABD/AB konumları daha fazla kazandırır. Üzerinde çalıştırdığınız her ev bağlantısı kendi konut IP'sini ekler. Koşullar VPN'leri ve proxy'leri yasakladığından, proxy IP eklemenin bir yolu değildir.

> **Tek bir genel IP trafiği paylaşır.** Birden fazla cihaz aynı konut IP'sini kullandığında Traffmonetizer trafiği aralarında böler. O bağlantıya cihaz eklemek toplam kazancı artırmaz.

## Para çekme { #cashing-out }

Asgari tutar $10'dur. PayPal artık sunulmuyor. Önce profilde tek bir ödeme yöntemi kaydedin: Solana veya TON üzerinde USDT (en düşük ücretler), Arbitrum (düşük ücretler) veya Tron TRC20 (yüksek ağ ücretleri) ya da $1.000'dan başlayan banka havalesi. Kaydettiğiniz ilk adres hemen geçerli olur; sonradan değiştirmek e-posta onayı gerektirir. Pano ilk para çekmeden önce bir mesajlaşma uygulaması iletişim bilgisi (WhatsApp, Telegram veya Skype) isteyebilir. Bir talep tam dolar tutarında ödenir ve sentler bakiyede kalır.

## Kasım 2026'da alan adının traffmonetizer.io'ya taşınması { #domain-move-to-traffmonetizerio-november-2026 }

2 Kasım 2026'da traffmonetizer.com alan adı çözümlenmeyi bıraktı: kayıt kuruluşu alan adını askıya aldı. Traffmonetizer web sitesini, panoyu ve API'yi traffmonetizer.io'ya taşıdı, 3 Kasım'da e-postayla duyurdu ve aynı gün yeni bir `traffmonetizer/cli_v2` imajı yayımladı. Eski imajdaki konteynerler `Status: [any ip] - disconnected` günlüğü kaydetmeye devam eder ve hiçbir şey kazandırmaz.

Taşımadan önce Traffmonetizer çalıştırdıysanız:

1. **Konteyneri VPS'lerden ve sunuculardan kaldırın.** Traffmonetizer'ı bir VPS veya sunucuda çalıştırmayın. Zaten orada çalışıyorsa konteyneri CashPilotClub'dan kaldırın.
2. **Yalnızca konut IP'si olan worker'larda yeniden dağıtın.** Konut IP'si olan her worker'da CashPilotClub'daki Traffmonetizer satırını açın ve hiçbir şeyi değiştirmeden yeniden dağıtın. Dağıtım yeni imajı çeker, belirtecinizi ve cihaz adınızı korur. Ardından `docker logs cashpilot-traffmonetizer` `connected` göstermelidir. Mevcut belirteciniz konteyner için çalışmaya devam eder.
3. **Reddedilirse kazanç toplayıcı belirtecini değiştirin.** app.traffmonetizer.com'dan kopyaladığımız belirteç yeni API'den `401 Unauthorized` aldı; yeni panodan alınan yeni bir belirteç hemen çalıştı. CashPilotClub Traffmonetizer belirtecinizin reddedildiğini bildirirse [app.traffmonetizer.io](https://app.traffmonetizer.io) adresinde oturum açın, kurulumun 2. adımındaki gibi `authToken` değerini kopyalayın ve **Settings → Earnings collection** (Ayarlar → Kazanç toplama) altına yapıştırın.

Hesap, bakiye ve cihazlar değişmeden taşındı. Eski referans bağlantılarınız eski alan adıyla çalışmayı bırakır; `https://traffmonetizer.io/?aff=<your code>` aynı şekilde çalışır.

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

[app.traffmonetizer.io](https://app.traffmonetizer.io) adresinde oturum açın, F12'ye basın, **Application → Local Storage → https://app.traffmonetizer.io** yolunu açın ve `authToken` değerini kopyalayın. CashPilotClub'ın kazanç toplayıcısı aynı belirteci **Settings → Earnings collection** (Ayarlar → Kazanç toplama) altında kullanır.

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilot }

Konut IP'si olan bir worker seçin. CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **Traffmonetizer** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. Belirtecinizi yapıştırın, ardından **Deploy Traffmonetizer** düğmesine tıklayın.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `traffmonetizer/cli_v2`
- **Platformlar:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub, gerçek ARM derlemeleri de dahil olmak üzere bu imajın her etiketini `linux/amd64` olarak işaretler; bu yüzden Docker bunları kendisi seçemez. CashPilotClub, worker'ın bildirdiği mimariye göre 64 bit ARM worker'da `arm64v8`, 32 bit worker'da `arm32v7` dağıtır. Raspberry Pi üzerinde elle çalıştırırken açıkça `arm64v8` (veya `arm32v7`) etiketini kullanın.

### Ortam değişkenleri { #environment-variables }

| Değişken | Etiket | Gerekli | Gizli | Açıklama |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Evet | Evet | Tarayıcınızın app.traffmonetizer.io Local Storage alanındaki `authToken` değeri |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | Hayır | Hayır | Cihaz yönetimi için panoda gösterilen ad (varsayılan: `cashpilot-{hostname}`) |
