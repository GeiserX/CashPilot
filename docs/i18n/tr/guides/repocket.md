---
source_hash: 6ecd980dc2a9
---
# Repocket { #repocket }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

## Açıklama { #description }

Repocket, kullanmadığınız internet bant genişliğini paylaşarak pasif gelir elde etmenizi sağlar. Konut IP'leri en çok kazandırır; VPS/veri merkezi IP'leri daha düşük ücretlerle kabul edilir. Docker konteyneri, hesabınızın e-postası ve Repocket panosundan alınan bir API anahtarıyla (parolanızla değil) kimlik doğrular.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Aylık aralık | $0 - $4 (tahmin) |
| Başına | cihaz |
| Asgari ödeme | $4 (ilk ödemeden sonra $2) |
| Ödeme sıklığı | Talep üzerine |
| Ödeme yöntemleri | Hediye kartı (Tremendous), Kripto (Polygon üzerinde USDT) |

> Konut IP'leri daha fazla kazandırır. VPS/veri merkezi IP'leri kabul edilir, ancak daha düşük ücretlerle.

## Para çekme { #cashing-out }

Repocket asgari tutarı hesap başına belirler: Ekim 2026'da ilk ödemeden önce $4 ve sonrasında $2; eskiden duyurduğu $20'nin çok altında. Yöntemler: Tremendous (e-postanıza) veya Polygon üzerinde USDT. Her talep, e-postayla gönderilen bir bağlantıdan 2 saat içinde onaylanır ve aynı anda yalnızca bir talep beklemede olabilir. Ekim 2026'da Repocket bir Tremendous talebini "Please, message support" (Lütfen desteğe mesaj gönderin) mesajıyla reddederken Polygon üzerindeki USDT işlemi tamamlandı.

## Gereksinimler { #requirements }

| Gereksinim | Değer |
|-------------|-------|
| Konut IP'si | Evet |
| Hesap başına cihaz | Repocket sınırlar koyabilir. Koşulları sabit bir üst sınır belirtmez. |
| Asgari bant genişliği | Yok |
| GPU gerekli | Hayır |
| Asgari depolama | Yok |
| Desteklenen platformlar | Docker, Windows, macOS, Linux, Android |

## Kurulum talimatları { #setup-instructions }

### 1. Hesap oluşturun { #1-create-an-account }

[Repocket](https://link.repocket.com/b1zM) üzerinden kaydolun.

<small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

### 2. API anahtarınızı alın { #2-get-your-api-key }

Oturum açın ve [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet) (Bant genişliği paylaşımı) sayfasını açın. **Use this API key with Docker** (Bu API anahtarını Docker ile kullanın) altında gösterilen **API key** değerini kopyalayın. Docker konteynerinin kimlik doğrulaması için kullandığı, hesap parolanız değil bu API anahtarıdır.

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilot }

CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **Repocket** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. Hesap e-postanızı ve API anahtarını girin, ardından **Deploy Repocket** düğmesine tıklayın. Anahtar bir sürüm 4 UUID'sidir: tirelerle ayrılmış sekiz onaltılık karakter, ardından dörder karakterli üç grup ve son olarak on iki karakter. CashPilotClub worker'a ulaşmadan önce başka her şeyi reddeder; böylece yanlışlıkla yapıştırılan bir parola konteynere asla ulaşmaz. **Settings → Earnings collection** (Ayarlar → Kazanç toplama) altındaki kazanç toplayıcı, hesap e-postanız ve parolanızla yapılan ayrı bir oturum açmadır; konteyneri yapılandırmaz.

### Sürekli yeniden başlayan bir konteyneri kurtarma { #recover-a-container-that-keeps-restarting }

`RP_API_KEY` içinde parolayla veya başka bir yanlış değerle başlatılan bir Repocket konteyneri, 403 `Access denined.` hatasını günlüğe kaydeder (yazım Repocket'e aittir), çıkar ve Docker onu yeniden başlatır. CashPilotClub imajını değiştirmek veya konteyneri yeniden başlatmak ortamını değiştirmez; bu yüzden tek çıkış yolu yeni bir konteynerdir:

1. Panoda Repocket'i açın ve **Remove** (Kaldır) düğmesine tıklayın. Hiçbir şey kaybolmaz: Repocket bakiyenizi ve cihazlarınızı kendi tarafında tutar.
2. Repocket'i yeniden dağıtın ve [Bandwidth sharing sayfasındaki](https://app.repocket.com/dashboard/share-internet) API anahtarını girin. CashPilotClub artık kayıtlı eski değeri reddeder; bu yüzden yeniden dağıtım onu geri getiremez.
3. Bağlandığını doğrulamak için bir dakika sonra konteynerin günlüklerini ve yeniden başlatma sayısını kontrol edin.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `repocket/repocket`
- **Platformlar:** linux/amd64, linux/arm64

### Ortam değişkenleri { #environment-variables }

| Değişken | Etiket | Gerekli | Gizli | Açıklama |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Evet | Hayır | Repocket hesabınızın e-postası |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | Evet | Evet | Panonun Bandwidth sharing sayfasından alınan Repocket API anahtarınız (hesap parolanız değil) |
