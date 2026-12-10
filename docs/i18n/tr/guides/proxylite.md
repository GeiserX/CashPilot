---
source_hash: b9821f4054b3
---
# ProxyLite { #proxylite }

> **Kategori:** Bant Genişliği Paylaşımı | **Durum:** Etkin
>
> **Web sitesi:** [proxylite.ru](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

## Açıklama { #description }

ProxyLite, doğrulanmış kuruluşlarla bant genişliği paylaşarak internet trafiğinizden para kazanmanızı sağlar. Hem konut hem de VPS/veri merkezi bağlantılarında çalışır. Panodan yalnızca bir kullanıcı kimliği gerektiren basit bir kurulumu vardır. Cömert, ömür boyu %15 referans komisyonu sunar.

## Kazanç tahminleri { #earning-estimates }

| Ölçüt | Değer |
|--------|-------|
| Aylık aralık | $0 - $3 (tahmin) |
| Başına | cihaz |
| Asgari ödeme | $5 |
| Ödeme sıklığı | Talep üzerine |
| Ödeme yöntemleri | Kripto, PayPal |

> Konut IP'leri daha fazla kazandırır. VPS/veri merkezi bağlantıları daha düşük ücretlerle kabul edilir.

## Gereksinimler { #requirements }

| Gereksinim | Değer |
|-------------|-------|
| Konut IP'si | Hayır |
| Asgari bant genişliği | Yok |
| GPU gerekli | Hayır |
| Asgari depolama | Yok |
| Desteklenen platformlar | Docker, Windows, Linux |

## Kurulum talimatları { #setup-instructions }

### 1. Hesap oluşturun { #1-create-an-account }

[ProxyLite](https://proxylite.ru/?r=KMUPRZIZ) üzerinden kaydolun. Bağlantıyı açın, ardından uygulamayı kurmadan önce aynı tarayıcı penceresindeki sitede Google veya VK ile oturum açın; böylece referans korunur.

<small>Referans bağlantısı: CashPilotClub'ın bakımını yapan kişi bundan komisyon kazanabilir.</small>

### 2. Kimlik bilgilerinizi alın { #2-get-your-credentials }

1. adımda kaydolduktan sonra User ID'niz `lk.proxylite.ru` adresindeki panoda görünür. Sayısal bir kimliktir (ör. `521465`).

### 3. CashPilotClub ile dağıtın { #3-deploy-with-cashpilot }

CashPilotClub web arayüzünde **Catalog** (Katalog) sayfasını açın ve **ProxyLite** satırında **Add** (Ekle) düğmesine tıklayın ya da üst çubuktaki **+ Add service** (Hizmet ekle) düğmesine tıklayıp hizmeti oradan seçin. User ID'nizi yapıştırın, ardından **Deploy ProxyLite** düğmesine tıklayın.

## Docker yapılandırması { #docker-configuration }

- **İmaj:** `proxylite/proxyservice`
- **Platformlar:** linux/amd64

### Ortam değişkenleri { #environment-variables }

| Değişken | Etiket | Gerekli | Gizli | Açıklama |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Evet | Hayır | ProxyLite hesap kimliğiniz (kayıttan sonra lk.proxylite.ru adresindeki panoda bulunur) |
